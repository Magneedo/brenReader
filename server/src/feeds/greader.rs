//! The Google Reader interface, which most apps sync with.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

use super::conf::{Val, quote};
use super::icons::icon;
use super::query::Query;
use super::store::{self, Category, Entry, Feed, Of, Pick};
use super::{Args, Rss, User, crypt, escape, fetch, is_name, manage, plain, share};
use crate::http::{Req, Res, Status};
use crate::{add, time, util};

/// Streams, and marks on articles.
const LIST: &str = "user/-/state/com.google/reading-list";
const STARRED: &str = "user/-/state/com.google/starred";
const READ: &str = "user/-/state/com.google/read";
const UNREAD: &str = "user/-/state/com.google/unread";
const LABEL: &str = "user/-/label/";

/// Longer texts are cut for apps.
const LONGEST: usize = 500_000;

pub fn serve(app: &Rss, req: &mut Req) -> Result<Res> {
    let res = answer(app, req).unwrap_or_else(|e| refusal(&e));
    Ok(guarded(res)
        .with("Access-Control-Allow-Headers", "Authorization")
        .with("Access-Control-Allow-Methods", "GET, POST")
        .with("Access-Control-Allow-Origin", "*")
        .with("Access-Control-Max-Age", "600"))
}

/// Answers for programs must do nothing when a browser shows them.
pub fn guarded(res: Res) -> Res {
    res.with("Content-Security-Policy", "default-src 'none'; frame-ancestors 'none'; sandbox")
        .with("X-Content-Type-Options", "nosniff")
}

pub fn refusal(e: &anyhow::Error) -> Res {
    let status = e.downcast_ref::<Status>().map_or(500, |s| s.0);
    if status == 500 {
        eprintln!("<3>api failed: {e:#}");
    }
    let res = Res::new(
        status,
        "text/plain; charset=UTF-8",
        format!("{}!", crate::http::reason(status)).into_bytes(),
    );
    if status == 401 { res.with("Google-Bad-Token", "true") } else { res }
}

struct Ask {
    args: Args,
    form: Args,
}

impl Ask {
    /// From the form, or else from the address.
    fn any(&self, name: &str) -> Option<&str> {
        self.form.find(name).or_else(|| self.args.find(name))
    }

    fn number(&self, name: &str) -> Option<i64> {
        let text = self.args.find(name)?;
        text.parse().ok().or_else(|| text.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f as i64))
    }
}

fn plain_ok() -> Result<Res> {
    Ok(Res::new(200, "text/html; charset=UTF-8", &b"OK"[..]))
}

fn json(body: String) -> Result<Res> {
    Ok(Res::new(200, "application/json; charset=UTF-8", body.into_bytes()))
}

fn answer(app: &Rss, req: &mut Req) -> Result<Res> {
    if req.method == "OPTIONS" {
        return Ok(Res::empty(204));
    }
    let mut path = req.path.strip_prefix("/api/greader.php").unwrap_or("").to_string();
    // Some apps put the beginning there twice.
    for twice in ["/api", "/greader.php"] {
        path = path.strip_prefix(twice).unwrap_or(&path).to_string();
    }
    if path.is_empty() && req.query.is_empty() {
        return plain_ok();
    }
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    if parts.len() < 2 {
        bail!(Status(400));
    }
    if !app.system()?.get("api_enabled").yes() {
        bail!(Status(503));
    }
    if parts[..2] == ["check", "compatibility"] {
        let fine = authorization(req).is_some();
        let bad = "FAIL The server in front of this one drops the Authorization header.";
        return Ok(Res::new(200, "text/plain; charset=UTF-8", if fine { "PASS" } else { bad }.as_bytes()));
    }
    let args = Args(req.args());
    if parts[0] == "accounts" {
        let ask = Ask { args, form: form(req, 64 << 10)? };
        return match (parts[1], ask.any("Email"), ask.any("Passwd")) {
            ("ClientLogin", Some(name), Some(word)) => login(app, req, name, word),
            _ => bail!(Status(400)),
        };
    }
    let user = authorized(app, req)?;
    if parts.len() < 4 || parts[..3] != ["reader", "api", "0"] {
        bail!(Status(400));
    }
    let Some((user, login)) = user else { bail!(Status(401)) };
    let what = (parts[3], parts.get(4).copied().unwrap_or(""));
    if what == ("subscription", "import") && req.is_post() {
        let list = req.body(16 << 20)?;
        return import(app, &user, &list);
    }
    let ask = Ask { args, form: form(req, 8 << 20)? };
    let wants_json = ask.args.find("output") == Some("json");
    match what {
        ("stream", "contents") => {
            let mut path: Vec<&str> = parts[5..].to_vec();
            if path.is_empty() {
                path = ask.args.find("s").map_or(vec![], |s| s.split('/').collect());
            }
            contents(user, &ask, stream_of(&path)?)
        }
        ("stream", "items") => match parts.get(5) {
            Some(&"ids") => ids(&user, &ask),
            Some(&"contents") if ask.form.find("i").is_some() => items(user, &ask),
            _ => bail!(Status(400)),
        },
        ("tag", "list") | ("subscription", "list") | ("unread-count", _) if !wants_json => {
            bail!(Status(501))
        }
        ("tag", "list") => tags(&user),
        ("subscription", "list") => subscriptions(app, req, &user),
        ("unread-count", _) => counts(&user),
        ("subscription", "export") => export(app, &user),
        ("subscription", "edit") => edit(app, &user, &ask),
        ("subscription", "quickadd") => match ask.any("quickadd") {
            Some(url) => add(app, &user, url),
            None => bail!(Status(400)),
        },
        ("edit-tag", _) => {
            allowed(&login, &ask)?;
            mark(&user, &ask)
        }
        ("rename-tag", _) => {
            allowed(&login, &ask)?;
            rename(&user, ask.form.get("s"), ask.form.get("dest"))
        }
        ("disable-tag", _) => {
            allowed(&login, &ask)?;
            disable(&user, ask.form.all("s").first().map_or("", String::as_str))
        }
        ("mark-all-as-read", _) => {
            allowed(&login, &ask)?;
            mark_all(
                &user,
                ask.form.get("s"),
                if ask.form.find("ts").is_some() { ask.form.get("ts") } else { "0" },
            )
        }
        ("token", _) => {
            Ok(Res::new(200, "text/html; charset=UTF-8", format!("{}\n", token(&login)).into_bytes()))
        }
        ("user-info", _) => {
            let (name, conf) = (Val::from(&*user.name), user.conf()?);
            json(
                Val::from([
                    ("userId", name.clone()),
                    ("userName", name.clone()),
                    ("userProfileId", name),
                    ("userEmail", conf.get("mail_login").str().into()),
                ])
                .json(),
            )
        }
        _ => bail!(Status(400)),
    }
}

fn form(req: &mut Req, limit: u64) -> Result<Args> {
    Ok(Args(if req.is_post() { req.form(limit, None)?.fields } else { vec![] }))
}

// ----------------------------------------------------------------- sign-in

/// What the header "Authorization: GoogleLogin auth=…" says.
fn authorization(req: &Req) -> Option<String> {
    let (kind, rest) = req.header("authorization")?.trim().split_once(' ')?;
    let value = util::pairs(rest.trim_start()).into_iter().find(|p| p.0 == "auth")?.1;
    (kind.eq_ignore_ascii_case("GoogleLogin") && !value.is_empty()).then_some(value)
}

/// Stays the same until the password for apps changes.
fn secret(app: &Rss, user: &User) -> Result<String> {
    let (system, conf) = (app.system()?, user.conf()?);
    let (salt, hash) = (system.get("salt").str(), conf.get("apiPasswordHash").str());
    Ok(util::sha1(format!("{salt}{}{hash}", user.name).as_bytes()))
}

/// Who asks, and with what.
fn authorized(app: &Rss, req: &Req) -> Result<Option<(Arc<User>, String)>> {
    let Some(login) = authorization(req) else { return Ok(None) };
    let Some((name, given)) = login.split_once('/') else { return Ok(None) };
    if !is_name(name) {
        bail!(Status(400));
    }
    let Some(user) = app.user(name)? else { bail!(Status(401)) };
    let conf = user.conf()?;
    // Without a password for apps the secret would be the same for ever.
    let known = !conf.get("apiPasswordHash").str().is_empty() && util::same(&secret(app, &user)?, given);
    if !known && device(name, given)?.as_ref() != Some(&user.name) {
        bail!(Status(401));
    }
    Ok(Some((user, given.to_string())))
}

/// Whose feeds an app may read with a token of `/sync/sign-in`, that belongs to
/// this account or folder.
fn device(name: &str, token: &str) -> Result<Option<String>> {
    let me = crate::server().accounts.token(token)?;
    let same = |other: &str| other.to_lowercase() == name.trim().to_lowercase();
    Ok(me.filter(|me| same(&me.name) || same(&me.feeds)).map(|me| me.feeds))
}

fn login(app: &Rss, req: &Req, name: &str, word: &str) -> Result<Res> {
    // The token itself is the login, so that it ends when it is taken back.
    if let Some(feeds) = device(name, word)? {
        return Ok(entered(&format!("{feeds}/{word}")));
    }
    if !is_name(name) {
        bail!(Status(400));
    }
    let _turn = app.keeper.may_try(req.from())?;
    let user = app.user(name)?;
    let hash = match &user {
        Some(user) => user.conf()?.get("apiPasswordHash").str().to_string(),
        None => String::new(),
    };
    let (true, Some(user)) = (crypt::fits(word, &hash), user) else {
        app.keeper.refused(req.from());
        bail!(Status(401));
    };
    app.keeper.welcome(req.from());
    Ok(entered(&format!("{name}/{}", secret(app, &user)?)))
}

fn entered(auth: &str) -> Res {
    let body = format!("SID={auth}\nLSID=null\nAuth={auth}\n");
    Res::new(200, "text/plain; charset=UTF-8", body.into_bytes())
}

/// What changes must carry: the app's own login, as long as Google's was.
fn token(login: &str) -> String {
    format!("{login:Z<57}")
}

/// Some apps send no token with a change, or only an "x". The header with the
/// login came along anyway, and no foreign page can send that.
fn allowed(login: &str, ask: &Ask) -> Result<()> {
    match ask.form.get("T") {
        "" | "x" => Ok(()),
        given if util::same(given, &token(login)) => Ok(()),
        _ => bail!(Status(401)),
    }
}

// -------------------------------------------------------------- lists

/// Google's rules for names: some letters have to look different.
pub fn wide(text: &str, name: bool) -> String {
    let text = plain(text);
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        out.push(match c {
            '&' => '＆',
            '<' => '＜',
            '>' => '＞',
            '?' if name => '？',
            '\\' if name => '＼',
            '/' if name => '／',
            ',' if name => '，',
            ';' if name => '；',
            c => c,
        });
    }
    out.trim_matches([' ', '\t', '\n', '\r', '\0', '\u{b}']).to_string()
}

fn label(name: &str) -> String {
    format!("{LABEL}{}", plain(name))
}

/// Categories in the order of their bare names, as apps got them before.
fn tree(db: &Connection) -> Result<Vec<Category>> {
    let mut all = store::tree(db)?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn labels(db: &Connection) -> Result<Vec<store::Label>> {
    let mut all = store::labels(db)?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn tags(user: &User) -> Result<Res> {
    let db = user.db();
    let mut all = [STARRED, LIST].map(|id| Val::from([("id", id.into())])).to_vec();
    for category in tree(&db)? {
        all.push(Val::from([("id", label(&category.name).into()), ("type", "folder".into())]));
    }
    for tag in labels(&db)? {
        let unread = ("unread_count", tag.unread.into());
        all.push(Val::from([("id", label(&tag.name).into()), ("type", "tag".into()), unread]));
    }
    json(Val::from([("tags", all.into())]).json() + "\n")
}

fn subscriptions(app: &Rss, req: &Req, user: &User) -> Result<Res> {
    let (system, base) = (app.system()?, req.origin());
    let mut all = vec![];
    for category in tree(&user.db())? {
        for feed in category.feeds.iter().filter(|f| f.priority > store::HIDDEN) {
            let folder = [("id", label(&category.name).into()), ("label", plain(&category.name).into())];
            let icon = icon(user, feed, &system);
            let mut address = format!("{base}/icon/{icon}");
            if feed.own_icon() {
                let file = app.data.join("favicons").join(format!("{icon}.ico"));
                add!(address, "?t={}", super::conf::stamp(&file).0);
            }
            all.push(Val::from([
                ("id", format!("feed/{}", feed.id).into()),
                ("title", wide(feed.title(), true).into()),
                ("categories", vec![Val::from(folder)].into()),
                ("url", plain(&feed.url).into()),
                ("htmlUrl", plain(&feed.site).into()),
                ("iconUrl", address.into()),
            ]));
        }
    }
    json(Val::from([("subscriptions", all.into())]).json() + "\n")
}

fn counts(user: &User) -> Result<Res> {
    let db = user.db();
    let (newest, mut all, mut total, mut last) = (store::newest(&db)?, vec![], 0, 0);
    let count = |id: String, count: i64, newest: String| {
        let newest = ("newestItemTimestampUsec", newest.into());
        Val::from([("id", id.into()), ("count", count.into()), newest])
    };
    for category in tree(&db)? {
        let (mut unread, mut latest) = (0, 0);
        for feed in category.feeds.iter().filter(|f| f.priority > store::HIDDEN) {
            let at = newest.get(&feed.id).copied().unwrap_or(0);
            all.push(count(format!("feed/{}", feed.id), feed.unread, at.to_string()));
            (unread, latest) = (unread + feed.unread, latest.max(at));
        }
        all.push(count(label(&category.name), unread, latest.to_string()));
        (total, last) = (total + unread, last.max(latest));
    }
    for tag in labels(&db)? {
        let newest = Some(tag.newest).filter(|n| *n > 0).map_or(String::new(), |n| n.to_string());
        all.push(count(label(&tag.name), tag.unread, newest));
    }
    all.push(count(LIST.into(), total, last.to_string()));
    json(Val::from([("max", total.into()), ("unreadcounts", all.into())]).json() + "\n")
}

// ----------------------------------------------------------------- streams

enum Stream {
    Of(Of),
    Feed(String),
    Label(String),
}

/// What an address like …/contents/user/-/label/Name asks for.
fn stream_of(path: &[&str]) -> Result<Stream> {
    Ok(match path {
        [] | [_] => Stream::Of(Of::All),
        ["feed", rest @ ..] => Stream::Feed(rest.join("/")),
        ["user", _, "state", "com.google", state, ..] => match *state {
            "reading-list" => Stream::Of(Of::All),
            "starred" => Stream::Of(Of::Star),
            _ => bail!(Status(400)),
        },
        ["user", _, "label", rest @ ..] if !rest.is_empty() => Stream::Label(rest.join("/")),
        _ => bail!(Status(400)),
    })
}

/// A category or a label by the name that apps know.
fn named(db: &Connection, name: &str) -> Result<Option<Of>> {
    for name in [escape(name), escape(&name.replace('+', " "))] {
        if let Some(category) = store::category_by_name(db, &name)? {
            return Ok(Some(Of::Category(category.id)));
        }
        if let Some(id) = store::label_by_name(db, &name)? {
            return Ok(Some(Of::Label(id)));
        }
    }
    Ok(None)
}

/// The numbers of the wanted articles, and how many were wanted at most.
fn pick(db: &Connection, ask: &Ask, stream: Stream, only: Option<&str>) -> Result<(Vec<i64>, i64)> {
    let of = match stream {
        Stream::Of(of) => of,
        Stream::Feed(id) => match id.parse() {
            Ok(id) => Of::Feed(id),
            Err(_) => Of::Feed(store::feed_by_url(db, &escape(&id))?.map_or(-1, |f| f.id)),
        },
        Stream::Label(name) => named(db, &name)?.unwrap_or(Of::Feed(-1)),
    };
    let state = match only.or(ask.args.find("it")).unwrap_or("") {
        READ => store::READ,
        UNREAD => store::UNREAD,
        STARRED => store::STAR,
        _ => store::READ | store::UNREAD,
    };
    let state = match ask.args.find("xt").unwrap_or("") {
        READ => state & store::UNREAD,
        UNREAD => state & store::READ,
        STARRED => state & store::NO_STAR,
        _ => state,
    };
    // Since a time: arrived or changed. Until a time: arrived.
    let mut times = vec![];
    if let Some(from) = ask.number("ot").filter(|n| *n != 0) {
        times.extend(["id", "lastModified"].map(|column| Query::When(column, Some(from), None)));
    }
    if let Some(to) = ask.number("nt").filter(|n| *n != 0) {
        times.push(Query::When("id", None, Some(to)));
    }
    let query = Query::Any(times);
    let up = ask.args.find("r") == Some("o");
    let limit = ask.number("n").unwrap_or(20);
    let after: i64 = match ask.args.find("c").map_or("", str::trim) {
        c if c.bytes().all(|b| b.is_ascii_digit()) => c.parse().unwrap_or(0),
        _ => 0,
    };
    let pick = Pick {
        of,
        state,
        query: (query != Query::Any(vec![])).then_some(&query),
        sort: ("id", up),
        min: if up && after > 0 { after + 1 } else { 0 },
        max: if !up && after > 0 { after - 1 } else { 0 },
        limit: if limit > 0 { limit } else { -1 },
        ..Pick::default()
    };
    Ok((pick.ids(db)?, limit))
}

fn ids(user: &User, ask: &Ask) -> Result<Res> {
    let Some(s) = ask.args.find("s") else { bail!(Status(400)) };
    let (stream, only) = match s {
        STARRED => (Stream::Of(Of::Star), None),
        READ | UNREAD => (Stream::Of(Of::All), Some(s)),
        _ => match (s.strip_prefix("feed/"), s.strip_prefix(LABEL)) {
            (Some(feed), _) => (Stream::Feed(feed.into()), None),
            (_, Some(name)) => (Stream::Label(name.into()), None),
            _ => (Stream::Of(Of::All), None),
        },
    };
    let (mut ids, limit) = pick(&user.db(), ask, stream, only)?;
    if ids.is_empty() && ask.args.find("client") == Some("newsplus") {
        // That app does not get along with an empty list.
        ids.push(0);
    }
    let mut out = String::with_capacity(ids.len() * 25 + 64);
    out.push_str("{\"itemRefs\":[");
    for (i, id) in ids.iter().enumerate() {
        add!(out, "{}{{\"id\":\"{id}\"}}", if i > 0 { "," } else { "" });
    }
    out.push(']');
    if let Some(last) = ids.last().filter(|last| **last > 0 && ids.len() as i64 >= limit) {
        add!(out, ",\"continuation\":\"{last}\"");
    }
    out.push_str("}\n");
    json(out)
}

fn contents(user: Arc<User>, ask: &Ask, stream: Stream) -> Result<Res> {
    let (ids, limit) = pick(&user.db(), ask, stream, None)?;
    let more = ids.last().copied().filter(|_| ids.len() as i64 >= limit);
    articles(user, ids, more)
}

/// The number at the end of an item's name. Long ones are hexadecimal.
fn number(id: &str) -> i64 {
    if !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) {
        return id.parse().unwrap_or(0);
    }
    let last = id.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    i64::from_str_radix(last, 16).unwrap_or(0)
}

fn items(user: Arc<User>, ask: &Ask) -> Result<Res> {
    let mut ids: Vec<i64> = ask.form.all("i").iter().map(|i| number(i)).collect();
    ids.sort_unstable();
    ids.dedup();
    if ask.args.find("r") != Some("o") {
        ids.reverse();
    }
    articles(user, ids, None)
}

fn articles(user: Arc<User>, ids: Vec<i64>, more: Option<i64>) -> Result<Res> {
    let head = format!("{{\n\t\"id\": \"{LIST}\",\n\t\"updated\": {},\n\t\"items\": [\n", time::now());
    let more = more.map_or(String::new(), |id| format!(",\n\t\"continuation\": \"{id}\""));
    let each = |out: &mut String, first: bool, e: &Entry, feed: &Feed, category: &str| {
        out.push_str(if first { "" } else { ",\n" });
        item(out, e, feed, category, false);
    };
    share::stream(user, "application/json; charset=UTF-8", ids, head, format!("\n\t]{more}\n}}\n"), each)
}

/// Writes an article for an app, or for a file that another reader can import.
pub fn item(out: &mut String, e: &Entry, feed: &Feed, category: &str, export: bool) {
    let name = |text: &str, name: bool| if export { text.to_string() } else { wide(text, name) };
    let link = plain(e.link());
    out.push('{');
    add!(out, "\"id\":\"tag:google.com,2005:reader/item/{:016x}\"", e.id);
    add!(out, ",\"crawlTimeMsec\":\"{}\",\"timestampUsec\":\"{}\"", e.id / 1000, e.id);
    add!(out, ",\"published\":{},\"title\":", e.date);
    quote(out, &name(&e.title(), false));
    out.push_str(",\"canonical\":[{\"href\":");
    quote(out, &link);
    out.push_str("}],\"alternate\":[{\"href\":");
    quote(out, &link);
    add!(out, "{}}}],\"categories\":[\"{LIST}\"", if export { ",\"type\":\"text/html\"" } else { "" });
    if !export {
        out.push(',');
        quote(out, &label(category));
    }
    for (is, mark) in [(e.read, READ), (!e.read && export, UNREAD), (e.star, STARRED)] {
        if is {
            add!(out, ",\"{mark}\"");
        }
    }
    for name in e.labels.items() {
        out.push(',');
        quote(out, &label(name.str()));
    }
    for tag in e.tags() {
        out.push(',');
        quote(out, &plain(tag));
    }
    add!(out, "],\"origin\":{{\"streamId\":\"feed/{}\",\"htmlUrl\":", feed.id);
    let site = plain(&feed.site);
    quote(out, &if export { super::public(&site) } else { site });
    out.push_str(",\"title\":");
    quote(out, &name(feed.title(), true));
    if export {
        out.push_str(",\"feedUrl\":");
        quote(out, &super::public(&plain(&feed.url)));
    }
    if export {
        out.push_str("},\"content\":{\"content\":");
        quote(out, &e.content);
        out.push_str("},\"guid\":");
        quote(out, &e.guid);
    } else {
        out.push_str("},\"summary\":{\"content\":");
        let bare = feed.attrs.get("display_enclosures").bool() == Some(false);
        let full = if bare { None } else { Some(e.full()) };
        quote(out, store::head(full.as_deref().unwrap_or(&e.content), LONGEST));
        out.push('}');
    }
    let media = |m: &&Val| !m.get("url").str().is_empty();
    for (i, media) in e.attrs.get("enclosures").items().filter(media).enumerate() {
        out.push_str(if i == 0 { ",\"enclosure\":[" } else { "," });
        let kind = match (media.get("type"), media.get("medium")) {
            (Val::Str(kind), _) | (_, Val::Str(kind)) => kind,
            _ if store::is_image(media) => "image",
            _ => "",
        };
        out.push_str("{\"href\":");
        quote(out, media.get("url").str());
        out.push_str(",\"type\":");
        quote(out, kind);
        if let Some(length) = media.get("length").int().filter(|n| *n != 0) {
            add!(out, ",\"length\":{length}");
        }
        out.push('}');
    }
    if e.attrs.get("enclosures").items().any(|m| media(&m)) {
        out.push(']');
    }
    let author = name(&e.authors().join("; "), false);
    if !author.is_empty() {
        out.push_str(",\"author\":");
        quote(out, &author);
    }
    out.push('}');
}

/// An address without the name and password that may stand in it.
pub fn without_login(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let at = rest[..host].rfind('@').map_or(0, |at| at + 1);
    format!("{scheme}://{}", &rest[at..])
}

// ----------------------------------------------------------------- changes

fn mark(user: &User, ask: &Ask) -> Result<Res> {
    let ids: Vec<i64> = ask.form.all("i").iter().map(|i| number(i)).collect();
    let db = user.db();
    let other = format!("user/{}/label/", user.name);
    for (on, marks) in [(true, ask.form.all("a")), (false, ask.form.all("r"))] {
        for mark in marks {
            match mark.as_str() {
                READ => _ = store::mark_read(&db, &ids, on)?,
                STARRED => store::mark_star(&db, &ids, on)?,
                mark => {
                    let name = mark.strip_prefix(LABEL).or(mark.strip_prefix(&other)).unwrap_or("");
                    let name = escape(name.trim());
                    if name.is_empty() {
                        continue;
                    }
                    let id =
                        if on { store::make_label(&db, &name)? } else { store::label_by_name(&db, &name)? };
                    if let Some(id) = id {
                        store::label_entries(&db, id, &ids, on)?;
                    }
                }
            }
        }
    }
    plain_ok()
}

fn rename(user: &User, from: &str, to: &str) -> Result<Res> {
    let (Some(from), Some(to)) = (from.strip_prefix(LABEL), to.strip_prefix(LABEL)) else {
        bail!(Status(400));
    };
    let (db, from, to) = (user.db(), escape(from), escape(to));
    if let Some(mut category) = store::category_by_name(&db, &from)? {
        category.name = to;
        store::save_category(&db, &mut category)?;
    } else if let Some(id) = store::label_by_name(&db, &from)? {
        // Two labels become one only when somebody asks for it on a page.
        if store::label_by_name(&db, &to)?.is_none() {
            store::rename_label(&db, id, &to)?;
        }
    } else {
        bail!(Status(400));
    }
    plain_ok()
}

fn disable(user: &User, name: &str) -> Result<Res> {
    let (db, name) = (user.db(), escape(name.strip_prefix(LABEL).unwrap_or("")));
    if let Some(category) = store::category_by_name(&db, &name)? {
        store::delete_category(&db, category.id)?;
    } else if let Some(id) = store::label_by_name(&db, &name)? {
        store::delete_label(&db, id)?;
    } else {
        bail!(Status(400));
    }
    plain_ok()
}

fn mark_all(user: &User, stream: &str, until: &str) -> Result<Res> {
    if until.is_empty() || !until.bytes().all(|b| b.is_ascii_digit()) {
        bail!(Status(400));
    }
    let db = user.db();
    let mut below = i64::MAX;
    let of = match stream {
        LIST | UNREAD => Of::Shown,
        STARRED => Of::Star,
        READ => return plain_ok(),
        _ => match (stream.strip_prefix("feed/"), stream.strip_prefix(LABEL)) {
            (Some(id), _) => Of::Feed(id.rsplit('/').next().unwrap_or("").parse().map_err(|_| Status(400))?),
            (_, Some(name)) => named(&db, name)?.ok_or(Status(400))?,
            _ => bail!(Status(400)),
        },
    };
    if let Of::Category(_) = of {
        below = store::IMPORTANT;
    }
    let max = until.parse().ok().filter(|n| *n > 0).unwrap_or(time::micros() as i64);
    Pick { of, max, ..Pick::default() }.mark(&db, true, below)?;
    plain_ok()
}

/// Subscribes, leaves, renames or moves feeds. The last one named goes first,
/// and the first thing that fails ends it.
fn edit(app: &Rss, user: &Arc<User>, ask: &Ask) -> Result<Res> {
    let either = |name: &str| match ask.form.all(name) {
        all if all.is_empty() => ask.args.find(name).map(|v| vec![v.to_string()]).unwrap_or_default(),
        all => all,
    };
    let (names, titles, action) = (either("s"), either("t"), ask.any("ac").unwrap_or(""));
    if names.is_empty() || !["subscribe", "unsubscribe", "edit"].contains(&action) {
        bail!(Status(400));
    }
    let site = app.site(user.clone())?;
    let folder = |text: &str| {
        let rest = text.strip_prefix("user/")?;
        let (name, label) = rest.split_once("/label/")?;
        (name == "-" || name == user.name).then(|| escape(label))
    };
    let to = match (folder(ask.any("a").unwrap_or("")), folder(ask.any("r").unwrap_or(""))) {
        (Some(name), _) => Some(manage::category(&user.db(), &site, &name)?.unwrap_or(store::DEFAULT)),
        (None, Some(_)) => Some(store::DEFAULT),
        _ => None,
    };
    for (i, name) in names.iter().enumerate().rev() {
        let mut name = name.as_str();
        if !name.starts_with("feed/") {
            continue;
        }
        while let Some(rest) = name.strip_prefix("feed/") {
            name = rest;
        }
        let title = titles.get(i).map(|t| escape(t.trim())).filter(|t| !t.is_empty());
        if action == "subscribe" {
            let Ok(found) = manage::look(app, user, name) else { bail!(Status(400)) };
            let mut feed = found.feed;
            feed.category = to.unwrap_or(store::DEFAULT);
            feed.name = title.unwrap_or(feed.name);
            if manage::subscribe(app, user, feed).is_err() {
                bail!(Status(400));
            }
            continue;
        }
        let feed = match name.parse::<i64>() {
            Ok(id) => store::feed_by_id(&user.db(), id)?,
            Err(_) => store::feed_by_url(&user.db(), &escape(name))?,
        };
        let Some(mut feed) = feed else {
            // One that is gone already needs no new name.
            if action == "edit" && name.parse::<i64>().is_ok() {
                continue;
            }
            bail!(Status(400))
        };
        if action == "unsubscribe" {
            manage::unsubscribe(app, user, feed.id)?;
            continue;
        }
        feed.category = to.unwrap_or(feed.category);
        feed.name = title.unwrap_or(feed.name);
        store::save_feed(&user.db(), &mut feed)?;
    }
    plain_ok()
}

fn add(app: &Rss, user: &Arc<User>, url: &str) -> Result<Res> {
    let url = url.strip_prefix("feed/").unwrap_or(url);
    let done = manage::look(app, user, url).and_then(|found| {
        let id = manage::subscribe(app, user, found.feed)?;
        store::feed_by_id(&user.db(), id)?.context("the feed is gone again")
    });
    let answer = match done {
        Ok(feed) => Val::from([
            ("numResults", 1.into()),
            ("query", (&*feed.url).into()),
            ("streamId", format!("feed/{}", feed.id).into()),
            ("streamName", feed.title().into()),
        ]),
        Err(e) => Val::from([("numResults", 0.into()), ("error", format!("{e:#}").into())]),
    };
    json(answer.json())
}

fn export(app: &Rss, user: &Arc<User>) -> Result<Res> {
    let site = app.site(user.clone())?;
    let list = share::opml(site.system.get("title").str(), &store::tree(&user.db())?);
    let day = site.zone.date(time::now());
    let name = format!("feeds_{}-{:02}-{:02}.opml.xml", day.year, day.month, day.day);
    Ok(Res::xml("application/xml; charset=UTF-8", list).attach(&name))
}

fn import(app: &Rss, user: &Arc<User>, list: &[u8]) -> Result<Res> {
    if manage::import(app, user, &crate::text::decode(list, None))?.is_none() {
        bail!(Status(400));
    }
    // Many feeds take their time; the app need not wait for them.
    fetch::soon(app);
    plain_ok()
}
