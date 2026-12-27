//! Managing feeds in the web app: subscribing, a feed's and a category's
//! settings, labels, kept views, lists in and out, numbers.

use std::io::{Read, Seek};

use anyhow::{Result, bail};

use super::conf::Val;
use super::fetch::Which;
use super::store::{self, Category, Feed, Of, Pick};
use super::web::{Here, Way, ago, articles, date, fetched, form, gist, head, load_full, loads_full, text};
use super::{Args, escape, manage, place, plain, share};
use crate::add;
use crate::html::esc;
use crate::http::{Form, Req, Res, Status};
use crate::time;
use crate::util;
use crate::web::{act as button, check, field, icon_link, said, select, wrong};

/// The longest file with feeds or articles.
const FILE: u64 = 64 << 20;
/// What an archive may hold in all.
const UNPACKED: u64 = 256 << 20;

pub fn pages(here: &Here, req: &mut Req, path: &[&str]) -> Result<Res> {
    match path {
        ["add"] => subscribe(here, req, ""),
        ["manage"] => overview(here),
        ["numbers"] => numbers(here),
        ["log"] => log(here),
        ["settings"] => Ok(settings_page(here)),
        ["edit", id] => edit(here, number(id)?, ""),
        ["category", id] => category(here, id, ""),
        ["labels", id] => label(here, number(id)?),
        ["searches", "new"] => search(here, req, None),
        ["searches", n] => search(here, req, Some(number(n)? as usize)),
        ["searches", n, "open"] => {
            let q = kept(here, number(n)? as usize)?;
            let show = match q.get("state").int().unwrap_or(0) & 3 {
                0 => "",
                store::UNREAD => "unread",
                _ => "all",
            };
            let get = |name: &str| q.get(name).text();
            let way = Way::of(&Args(
                ["get", "search", "order", "sort"].map(|n| (n.to_string(), plain(&get(n)))).to_vec(),
            ));
            Ok(Res::redirect(way.with("show", show).to()))
        }
        ["export", what] => export(here, what),
        _ => bail!(Status(404)),
    }
}

pub fn act(here: &Here, req: &mut Req, path: &[&str]) -> Result<Res> {
    let user = &here.site.user;
    match path {
        ["add"] => {
            let form = form(req)?;
            let found = manage::look(here.app, user, form.get("url"));
            let mut feed = match found {
                Ok(found) => found.feed,
                Err(e) => return subscribe(here, req, &format!("Could not add the feed: {e}")),
            };
            if !form.get("name").trim().is_empty() {
                feed.name = escape(form.get("name").trim());
            }
            feed.category = home(here, &form)?;
            let full = form.has("readable");
            feed.attrs.put("readable", full.then_some(true));
            match manage::subscribe(here.app, user, feed) {
                Ok(id) => {
                    load_full(here.me, id, full)?;
                    Ok(said(format!("/feeds?get=f_{id}&show=all"), "Added."))
                }
                Err(e) => subscribe(here, req, &format!("{e}")),
            }
        }
        ["edit", id] => {
            let id = number(id)?;
            match keep_feed(here, id, &form(req)?)? {
                "" => Ok(said(format!("/feeds?get=f_{id}"), "Saved.")),
                why => edit(here, id, why),
            }
        }
        ["edit", id, "move"] => {
            // From dragging a feed to another category.
            let mut feed = feed(here, number(id)?)?;
            feed.category = home(here, &form(req)?)?;
            store::save_feed(&user.db(), &mut feed)?;
            Ok(Res::empty(204))
        }
        ["edit", id, "leave"] => {
            manage::unsubscribe(here.app, user, number(id)?)?;
            Ok(said("/feeds", "Unsubscribed."))
        }
        ["edit", id, "empty"] => {
            let id = number(id)?;
            store::empty_feed(&user.db(), id)?;
            forget(here, id)?;
            Ok(said(format!("/feeds/edit/{id}"), "Its articles are deleted."))
        }
        ["edit", id, "again"] => {
            let id = number(id)?;
            forget(here, id)?;
            Ok(said(format!("/feeds/edit/{id}"), &fetched(here, Which::Feed(id))?))
        }
        ["category", id] => {
            let form = form(req)?;
            match keep_category(here, id, &form)? {
                "" => Ok(said("/feeds/manage", "Saved.")),
                why => category(here, id, why),
            }
        }
        ["category", id, "delete"] => {
            let id = number(id)?;
            store::delete_category(&user.db(), id)?;
            manage::without_searches(user, &format!("c_{id}"))?;
            Ok(said("/feeds/manage", "Deleted. Its feeds are without a category now."))
        }
        ["labels", id] => {
            let (id, form) = (number(id)?, form(req)?);
            let db = user.db();
            if !store::rename_label(&db, id, &escape(&util::squeeze(form.get("name"))))? {
                return Ok(said(format!("/feeds/labels/{id}"), "That name is taken."));
            }
            if let Some(mut attrs) = store::labels(&db)?.into_iter().find(|l| l.id == id).map(|l| l.attrs) {
                manage::filter(&mut attrs, "label", form.get("label"));
                db.execute("UPDATE tag SET attributes=? WHERE id=?", (attrs.json(), id))?;
            }
            Ok(said("/feeds/manage", "Saved."))
        }
        ["labels", id, "delete"] => {
            let id = number(id)?;
            store::delete_label(&user.db(), id)?;
            manage::without_searches(user, &format!("t_{id}"))?;
            Ok(said("/feeds/manage", "Deleted."))
        }
        ["searches", n] => keep_search(here, n, &form(req)?),
        ["searches", n, "delete"] => {
            let n = number(n)? as usize;
            kept(here, n)?;
            change_list(here, |all| _ = all.remove(n))?;
            Ok(said("/feeds/manage", "Deleted."))
        }
        ["settings"] => {
            let form = form(req)?;
            settings(here, &form)?;
            Ok(said("/feeds/settings", "Saved."))
        }
        ["word"] => {
            let form = form(req)?;
            let word = form.get("password");
            let words = match place::app_word(user, word) {
                Ok(()) if word.is_empty() => "Apps need a token now.",
                Ok(()) => "Saved.",
                Err(e) if e.downcast_ref::<Status>().is_some() => {
                    "Between 8 and 72 letters, without spaces at the ends."
                }
                Err(e) => return Err(e),
            };
            Ok(said("/feeds/settings", words))
        }
        ["import"] => import(here, req),
        _ => bail!(Status(404)),
    }
}

fn number(text: &str) -> Result<i64> {
    text.parse().ok().filter(|n| *n >= 0).ok_or(Status(404).into())
}

fn feed(here: &Here, id: i64) -> Result<Feed> {
    store::feed_by_id(&here.site.user.db(), id)?.ok_or(Status(404).into())
}

/// Lets the next refresh take everything, also what the server says is old.
fn forget(here: &Here, id: i64) -> Result<()> {
    let db = here.site.user.db();
    db.execute("UPDATE feed SET lastUpdate=0 WHERE id=?", [id])?;
    let mut feed = store::feed_by_id(&db, id)?.ok_or(Status(404))?;
    feed.attrs.put("bodyHash", Val::Null);
    store::save_feed(&db, &mut feed)
}

/// The category a form names: one that is there, or a new one.
fn home(here: &Here, form: &Form) -> Result<i64> {
    let db = here.site.user.db();
    let new = util::squeeze(form.get("new"));
    if !new.is_empty()
        && let Some(id) = manage::category(&db, &here.site, &escape(&new))?
    {
        return Ok(id);
    }
    let id = form.get("category").parse().unwrap_or(store::DEFAULT);
    Ok(if store::categories(&db)?.iter().any(|c| c.id == id) { id } else { store::DEFAULT })
}

fn pick_home(here: &Here, now: i64) -> Result<String> {
    let all = store::categories(&here.site.user.db())?;
    let all: Vec<_> = all.iter().map(|c| (c.id.to_string(), plain(&c.name))).collect();
    Ok(format!(
        "<div class=\"fields\">{}{}</div>",
        select("category", "Category", &now.to_string(), &all),
        field("new", "Or a new one", "", " maxlength=\"191\"")
    ))
}

fn page(here: &Here, title: &str, body: &str) -> Res {
    here.page(title, &format!("<div class=\"page\">{body}</div>"))
}

fn send(words: &str) -> String {
    format!("<div class=\"ends\"><button class=\"main\">{words}</button></div>")
}

// ------------------------------------------------------------------ options

enum Kind {
    Line,
    Lines,
    Number,
    /// Yes, no, or as usual.
    Maybe,
    One(&'static [(&'static str, &'static str)]),
}
use Kind::{Line, Lines, Maybe, Number, One};

/// A setting in a feed's attributes: where it is, its words, what it is.
type Opt = (&'static str, &'static str, Kind);

const MARKING: [Opt; 6] = [
    ("read_upon_reception", "Mark new articles as read at once", Maybe),
    ("mark_updated_article_unread", "Articles that change become unread again", Maybe),
    ("read_upon_gone", "Mark as read what the feed drops", Maybe),
    ("read_when_same_title_in_feed", "Mark as read when the title is among the last … ones", Number),
    ("keep_max_n_unread", "Most unread articles", Number),
    (
        "unicityCriteria",
        "What makes an article the same one",
        One(&[
            ("", "Its id"),
            ("link", "Its address"),
            ("sha1:link_published", "Address and date"),
            ("sha1:link_published_title", "Address, date and title"),
            ("sha1:link_published_title_content", "Address, date, title and text"),
        ]),
    ),
];
const FETCHING: [Opt; 9] = [
    ("curl_params.10018", "Name of the browser (User-Agent)", Line),
    ("curl_params.10022", "Cookies", Line),
    ("curl_params.10023", "More headers, one per line", Lines),
    ("curl_params.10015", "Data to send with POST", Line),
    ("curl_params.10004", "Proxy, as host:port", Line),
    (
        "curl_params.101",
        "Kind of proxy",
        One(&[
            ("", "As usual"),
            ("0", "HTTP"),
            ("2", "HTTPS"),
            ("4", "SOCKS4"),
            ("6", "SOCKS4a"),
            ("5", "SOCKS5"),
            ("7", "SOCKS5h"),
            ("-1", "None"),
        ]),
    ),
    ("curl_params.68", "Most redirects", Number),
    ("timeout", "Seconds to wait", Number),
    ("ssl_verify", "Check the server's certificate", Maybe),
];
const FIELDS: [(&str, &str); 10] = [
    ("item", "Every article"),
    ("itemTitle", "Title"),
    ("itemContent", "Text"),
    ("itemUri", "Address"),
    ("itemAuthor", "Author"),
    ("itemTimestamp", "Date"),
    ("itemTimeFormat", "Format of the date"),
    ("itemThumbnail", "Picture"),
    ("itemCategories", "Tags"),
    ("itemUid", "Id"),
];
const KINDS: [(&str, &str); 6] = [
    ("0", "RSS or Atom"),
    ("25", "JSON Feed"),
    ("10", "Web page, by XPath"),
    ("15", "XML, by XPath"),
    ("30", "JSON, by paths"),
    ("35", "JSON inside a web page"),
];
const PRIORITIES: [(&str, &str); 5] = [
    ("20", "Important"),
    ("10", "All articles"),
    ("0", "Its category"),
    ("-5", "Only on its own"),
    ("-10", "Nowhere"),
];
const TIMES: [(&str, &str); 12] = [
    ("0", "As usual"),
    ("900", "15 minutes"),
    ("1800", "30 minutes"),
    ("3600", "Hour"),
    ("7200", "2 hours"),
    ("14400", "4 hours"),
    ("28800", "8 hours"),
    ("43200", "12 hours"),
    ("86400", "Day"),
    ("172800", "2 days"),
    ("604800", "Week"),
    ("2592000", "30 days"),
];
const LENGTHS: [(&str, &str); 9] = [
    ("", "For ever"),
    ("P1D", "1 day"),
    ("P7D", "7 days"),
    ("P14D", "14 days"),
    ("P1M", "1 month"),
    ("P3M", "3 months"),
    ("P6M", "6 months"),
    ("P1Y", "1 year"),
    ("P2Y", "2 years"),
];

fn deep<'v>(all: &'v Val, path: &str) -> &'v Val {
    path.split('.').fold(all, |v, key| v.get(key))
}

/// A choice from a list; what is set already is always among them.
fn choose(name: &str, words: &str, now: &str, all: &[(&str, &str)]) -> String {
    let mut all: Vec<_> = all.iter().map(|a| (a.0.to_string(), a.1.to_string())).collect();
    if !all.iter().any(|a| a.0 == now) {
        all.push((now.into(), now.into()));
    }
    select(name, words, now, &all)
}

fn lines(name: &str, words: &str, value: &str) -> String {
    format!(
        "<label><span>{}</span><textarea name=\"{name}\" rows=\"3\" spellcheck=\"false\">\n{}</textarea></label>",
        esc(words),
        esc(value)
    )
}

fn options(attrs: &Val, all: &[Opt]) -> String {
    let mut out = String::new();
    for (path, words, kind) in all {
        let now = deep(attrs, path);
        out += &match kind {
            Line => field(path, words, &now.text(), " spellcheck=\"false\""),
            Lines => lines(path, words, &now.items().map(Val::text).collect::<Vec<_>>().join("\n")),
            Number => field(path, words, &now.text(), " type=\"number\" min=\"0\" placeholder=\"As usual\""),
            Maybe => {
                let now = now.bool().map_or("", |b| if b { "1" } else { "0" });
                choose(path, words, now, &[("", "As usual"), ("1", "Yes"), ("0", "No")])
            }
            One(list) => choose(path, words, &now.text(), list),
        };
    }
    out
}

/// Takes these settings from a form; what is empty is as usual.
fn take(attrs: &mut Val, form: &Form, all: &[Opt]) {
    for (path, _, kind) in all.iter().filter(|o| form.has(o.0)) {
        let text = form.get(path).trim();
        let value = match kind {
            _ if text.is_empty() => Val::Null,
            Number => text.parse::<i64>().map_or(Val::Null, Val::from),
            Maybe => (text == "1").into(),
            Lines => text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().into(),
            Line => text.into(),
            One(_) => text.parse::<i64>().map_or(text.into(), Val::from),
        };
        match path.split_once('.') {
            Some((outer, key)) => {
                let mut inner = attrs.get(outer).clone();
                inner.put(key, value);
                attrs.put(outer, Some(inner).filter(|i| !i.map().is_empty()));
            }
            None => attrs.put(path, value),
        }
    }
}

/// How long articles stay. `own`: whether it may also be as usual.
fn keeping(rules: &Val, own: Option<bool>) -> String {
    let mut out = String::new();
    if let Some(own) = own {
        out += &check("own_rules", "Other rules than usual", own);
    }
    out += "<div class=\"fields\">";
    out += &choose("keep_period", "Keep for", rules.get("keep_period").str(), &LENGTHS);
    let count = |name: &str, words: &str| {
        field(name, words, &rules.get(name).text(), " type=\"number\" min=\"0\" placeholder=\"No limit\"")
    };
    out += &count("keep_max", "Most articles");
    out += &count("keep_min", "But always the newest");
    out += "</div>";
    for (name, words) in [
        ("keep_favourites", "Keep starred"),
        ("keep_labels", "Keep with a label"),
        ("keep_unreads", "Keep unread"),
    ] {
        out += &check(name, words, rules.get(name).yes());
    }
    out
}

fn kept_rules(form: &Form) -> Val {
    let count = |name: &str| form.get(name).trim().parse::<i64>().ok().filter(|n| *n > 0);
    let period = form.get("keep_period");
    let length = period.len() < 20 && period.starts_with('P') && period.is_ascii();
    // False is no limit.
    let or_not = |v: Option<i64>| v.map_or(Val::from(false), Val::from);
    Val::from([
        ("keep_period", if length { period.into() } else { Val::from(false) }),
        ("keep_max", or_not(count("keep_max"))),
        ("keep_min", or_not(count("keep_min"))),
        ("keep_favourites", form.has("keep_favourites").into()),
        ("keep_labels", form.has("keep_labels").into()),
        ("keep_unreads", form.has("keep_unreads").into()),
    ])
}

fn details(words: &str, open: bool, inside: &str) -> String {
    let open = if open { " open" } else { "" };
    format!("<details class=\"box\"{open}><summary><h2>{words}</h2></summary>{inside}</details>")
}

// -------------------------------------------------------------- subscribing

fn subscribe(here: &Here, req: &mut Req, trouble: &str) -> Result<Res> {
    let url = if req.is_post() { String::new() } else { req.arg("url").unwrap_or_default() };
    let mut out = head("/feeds", "Add a feed");
    out += &wrong(trouble);
    add!(
        out,
        "<form class=\"box\">{}<div class=\"ends\"><button{}>Look</button></div></form>",
        field(
            "url",
            "Feed or website address",
            &url,
            " type=\"text\" inputmode=\"url\" autocapitalize=\"none\" spellcheck=\"false\" maxlength=\"4096\" required autofocus"
        ),
        if url.is_empty() { " class=\"main\"" } else { "" }
    );
    // Another site must not make us ask around.
    if !url.trim().is_empty() && req.own() {
        match manage::look(here.app, &here.site.user, &url) {
            Err(e) => out += &wrong(&format!("Nothing to read there: {e}")),
            Ok(found) => {
                let f = &found.feed;
                let name = if f.name.is_empty() { &found.found.title } else { &f.name };
                add!(out, "<form class=\"box\" method=\"post\"><h2>{}</h2>", text(name));
                add!(out, "<p class=\"dim\">{}</p>", text(&f.url));
                let about = gist(&found.found.about).0;
                if !about.is_empty() {
                    add!(out, "<p>{}</p>", esc(&about));
                }
                add!(out, "<ul class=\"plain\">");
                for item in found.found.items.iter().take(5) {
                    let when = if item.date > 0 { ago(&here.site, item.date) } else { String::new() };
                    add!(out, "<li>{} <small>{when}</small></li>", text(&item.title));
                }
                out += "</ul>";
                add!(out, "<input type=\"hidden\" name=\"url\" value=\"{}\">", text(&f.url));
                out += &field("name", "Name", &plain(name), " maxlength=\"191\"");
                out += &pick_home(here, store::DEFAULT)?;
                out += &check("readable", "Always load the full text", false);
                out += &(send("Add") + "</form>");
                if !found.others.is_empty() {
                    out += "<section class=\"box\"><h2>Others there</h2><ul class=\"plain\">";
                    for (name, url) in found.others.iter().take(20) {
                        let to = format!("/feeds/add?{}", util::query([("url", &**url)]));
                        add!(out, "<li><a href=\"{}\">{}</a></li>", esc(&to), esc(name));
                    }
                    out += "</ul></section>";
                }
            }
        }
    }
    Ok(page(here, "Add a feed", &out))
}

// ------------------------------------------------------------- one feed

fn edit(here: &Here, id: i64, trouble: &str) -> Result<Res> {
    let f = feed(here, id)?;
    let (name, a) = (plain(f.title()), &f.attrs);
    let mut out = head(&format!("/feeds?get=f_{id}"), &name);
    out += &wrong(trouble);
    if f.error > 0 {
        let since = ago(&here.site, f.error);
        add!(
            out,
            "<p class=\"wrong\">It could not be fetched the last time ({since}). <a href=\"/feeds/log\">The log</a> says why.</p>"
        );
    }
    let last = if f.updated > 0 { ago(&here.site, f.updated) } else { "never".into() };
    add!(
        out,
        "<section class=\"box\"><p class=\"dim\">{}, {} unread. Fetched: {last}.</p>{}<div class=\"row\">{}{}{}</div></section>",
        articles(f.total),
        f.unread,
        days(here, &format!("id_feed={id}"))?,
        button(&format!("/feeds/edit/{id}/again"), "", "sync", "Fetch all again", ""),
        button(
            &format!("/feeds/edit/{id}/empty"),
            "danger",
            "delete",
            "Delete its articles",
            &format!("Delete all articles of “{name}”?")
        ),
        button(
            &format!("/feeds/edit/{id}/leave"),
            "danger",
            "close",
            "Unsubscribe",
            &format!("Unsubscribe from “{name}”? Its articles are deleted. Highlights and notes are kept.")
        )
    );
    out += "<form method=\"post\"><section class=\"box\">";
    out += &field("name", "Name", &plain(&f.name), " maxlength=\"191\"");
    out += &field("url", "Address of the feed", &plain(&f.url), " required spellcheck=\"false\"");
    out += &field("site", "Website", &plain(&f.site), " spellcheck=\"false\"");
    out += &field("about", "Description", &gist(&f.about).0, "");
    out += &pick_home(here, f.category)?;
    out += "<div class=\"fields\">";
    out += &choose("priority", "Its articles are in", &f.priority.to_string(), &PRIORITIES);
    out += &choose("ttl", "Fetch every", &f.ttl.abs().to_string(), &TIMES);
    out += "</div>";
    out += &check("silent", "Pause: do not fetch it", f.ttl < 0);
    out += "</section>";

    let mut full = check("readable", "Always load the full text", loads_full(here, &f)?);
    full += "<p class=\"dim\">For feeds that only send a summary. brenReader finds the text on the page, or takes what these CSS selectors name.</p>";
    full += &field("path", "Selector of the text", &plain(&f.path), " spellcheck=\"false\"");
    full += &field(
        "path_entries_filter",
        "Selector of what to leave out",
        &a.get("path_entries_filter").text(),
        " spellcheck=\"false\"",
    );
    full += &choose(
        "content_action",
        "The full text",
        a.get("content_action").str(),
        &[("", "Replaces the feed's text"), ("prepend", "Goes before it"), ("append", "Goes after it")],
    );
    let only: Vec<String> = a.get("path_entries_conditions").items().map(Val::text).collect();
    full += &lines("conditions", "Only for articles that match, one search per line", &only.join("\n"));
    out += &details("Full text", true, &full);

    let mut rules =
        lines("filter_read", "Mark as read what matches, one search per line", &share::filters(a, "read"));
    rules += &lines("filter_star", "Star what matches", &share::filters(a, "star"));
    rules += &options(a, &MARKING);
    out += &details("Rules", false, &rules);

    let own = a.get("archiving");
    let usual = if own.is_null() { here.site.conf.get("archiving") } else { own };
    out += &details("Keeping articles", false, &keeping(usual, Some(!own.is_null())));

    let (user, word) = f.auth.split_once(':').unwrap_or((&f.auth, ""));
    let mut ask = String::from("<div class=\"fields\">");
    ask += &field("user", "User name", user, " autocomplete=\"off\"");
    let set = if word.is_empty() { "" } else { " placeholder=\"Set\"" };
    ask += &field("word", "Password", "", &format!(" type=\"password\" autocomplete=\"new-password\"{set}"));
    ask += "</div>";
    ask += &options(a, &FETCHING);
    let jar = !deep(a, "curl_params.10031").is_null();
    ask += &check("jar", "Keep cookies while following redirects", jar);
    out += &details("Fetching", false, &ask);

    let kind = f.kind.to_string();
    let mut parts = choose("kind", "What is at the address", &kind, &KINDS);
    let from = if matches!(f.kind, 30 | 35) { "json_dotnotation" } else { "xpath" };
    parts += &field(
        "xPathToJson",
        "XPath to the JSON in the page",
        &a.get("xPathToJson").text(),
        " spellcheck=\"false\"",
    );
    for (name, words) in FIELDS {
        parts += &field(name, words, &a.get(from).get(name).text(), " spellcheck=\"false\"");
    }
    out += &details("Making a feed from a page", matches!(f.kind, 10 | 15 | 30 | 35), &parts);
    out += &(send("Save") + "</form>");
    Ok(page(here, &name, &out))
}

/// Stores a feed's settings, or says why not.
fn keep_feed(here: &Here, id: i64, form: &Form) -> Result<&'static str> {
    let mut f = feed(here, id)?;
    let Some(url) = super::ask::address(form.get("url")) else {
        return Ok("The address of the feed is wrong.");
    };
    let url = escape(&url);
    {
        let db = here.site.user.db();
        if store::feed_by_url(&db, &url)?.is_some_and(|other| other.id != id) {
            return Ok("Another feed has this address already.");
        }
    }
    f.category = home(here, form)?;
    let moved = f.url != url;
    f.url = url;
    f.name = escape(form.get("name").trim());
    let site = form.get("site").trim();
    f.site = if store::web(site) { escape(site) } else { String::new() };
    if form.get("about") != gist(&f.about).0 {
        f.about = escape(form.get("about").trim());
    }
    f.priority = form.get("priority").parse().unwrap_or(store::MAIN);
    let ttl = form.get("ttl").parse::<i64>().unwrap_or(0).clamp(0, 1 << 30);
    let usual = here.site.conf.get("ttl_default").int().unwrap_or(3600);
    f.ttl = if form.has("silent") { manage::pause(ttl, usual, true) } else { ttl };
    f.path = escape(form.get("path").trim());
    let word = if form.get("word").is_empty() && !form.get("user").is_empty() {
        f.auth.split_once(':').map_or("", |a| a.1).to_string()
    } else {
        form.get("word").to_string()
    };
    let user = form.get("user").trim();
    f.auth = if user.is_empty() { String::new() } else { format!("{user}:{word}") };

    let full = form.has("readable");
    load_full(here.me, id, full)?;
    let a = &mut f.attrs;
    a.put("readable", full.then_some(true));
    for name in ["path_entries_filter", "content_action"] {
        let new = form.get(name).trim();
        if new != a.get(name).str() {
            a.put(name, Some(new).filter(|v| !v.is_empty()));
        }
    }
    let list = |name: &str| -> Option<Vec<String>> {
        let all: Vec<String> =
            form.get(name).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        Some(all).filter(|a| !a.is_empty())
    };
    a.put("path_entries_conditions", list("conditions"));
    manage::filter(a, "read", form.get("filter_read"));
    manage::filter(a, "star", form.get("filter_star"));
    let before = a.get("unicityCriteria").text();
    take(a, form, &MARKING);
    if a.get("unicityCriteria").text() != before {
        a.put("hasBadGuids", Val::Null);
    }
    take(a, form, &FETCHING);
    let mut curl = a.get("curl_params").clone();
    curl.put("10031", form.has("jar").then_some(""));
    curl.put("47", (!curl.get("10015").is_null()).then_some(true));
    a.put("curl_params", Some(curl).filter(|c| !c.map().is_empty()));
    a.put("archiving", form.has("own_rules").then(|| kept_rules(form)));

    let kind = form.get("kind").parse().unwrap_or(0);
    let same = f.kind == kind;
    f.kind = kind;
    let mut parts = Val::Map(vec![]);
    for (name, _) in FIELDS {
        parts.put(name, Some(form.get(name).trim()).filter(|v| !v.is_empty()));
    }
    let parts = Some(parts).filter(|p| !p.map().is_empty());
    let json = matches!(kind, 30 | 35);
    f.attrs.put("xpath", parts.clone().filter(|_| matches!(kind, 10 | 15)));
    f.attrs.put("json_dotnotation", parts.filter(|_| json));
    f.attrs.put("xPathToJson", Some(form.get("xPathToJson").trim()).filter(|x| kind == 35 && !x.is_empty()));
    store::save_feed(&here.site.user.db(), &mut f)?;
    if moved || !same {
        forget(here, id)?;
        super::fetch::soon(here.app);
    }
    Ok("")
}

/// How many articles came on each of the last thirty days, as small bars.
fn days(here: &Here, which: &str) -> Result<String> {
    const DAYS: i64 = 30;
    let zone = &here.site.zone;
    let now = time::now();
    let today = (now + zone.at(now).0 as i64) / 86_400;
    let first = (today - DAYS + 1) * 86_400 - zone.at(now).0 as i64;
    let mut count = [0i64; DAYS as usize];
    {
        // Arrival numbers are microseconds; the index on them finds the days.
        let db = here.site.user.db();
        let sql = format!(
            "SELECT (id/1000000-?1)/86400, count(*) FROM entry WHERE id>=?1*1000000 AND {which} GROUP BY 1"
        );
        let mut stm = db.prepare_cached(&sql)?;
        let mut rows = stm.query([first])?;
        while let Some(r) = rows.next()? {
            let (day, n): (i64, i64) = (r.get(0)?, r.get(1)?);
            if let Some(slot) = usize::try_from(day).ok().and_then(|d| count.get_mut(d)) {
                *slot = n;
            }
        }
    }
    let most = count.iter().copied().max().unwrap_or(0).max(1);
    let all: i64 = count.iter().sum();
    let mut out = format!(
        "<figure class=\"days\"><svg viewBox=\"0 0 300 48\" role=\"img\" aria-label=\"{all} in 30 days, {most} on the busiest\">"
    );
    for (i, n) in count.iter().enumerate() {
        let height = if *n == 0 { 1.0 } else { (*n as f64 / most as f64 * 46.0).max(2.0) };
        let day = zone.date(first + i as i64 * 86_400 + 43_200);
        add!(
            out,
            "<rect x=\"{}\" y=\"{:.1}\" width=\"8\" height=\"{height:.1}\" rx=\"1\"><title>{}: {n}</title></rect>",
            i * 10 + 1,
            48.0 - height,
            date(&day, false)
        );
    }
    add!(out, "</svg><figcaption>{} in 30 days</figcaption></figure>", articles(all));
    Ok(out)
}

// ------------------------------------------ categories, labels, kept views

fn overview(here: &Here) -> Result<Res> {
    let (tree, labels) = {
        let db = here.site.user.db();
        (store::tree(&db)?, store::labels(&db)?)
    };
    let mut out = format!(
        "<div class=\"title\">{}<h1>Manage feeds</h1>{}{}</div>",
        icon_link("/feeds", "arrow-back", "Back"),
        icon_link("/feeds/numbers", "tune", "Numbers"),
        icon_link("/feeds/add", "add", "Add a feed")
    );
    let plural = |n: usize| if n == 1 { "1 feed".into() } else { format!("{n} feeds") };
    for c in &tree {
        add!(
            out,
            "<section class=\"box folder\" data-category=\"{0}\"><div class=\"title\"><h2 class=\"grow\">{1}</h2><small>{2}</small>{3}</div><ul class=\"rows\">",
            c.id,
            text(&c.name),
            plural(c.feeds.len()),
            icon_link(&format!("/feeds/category/{}", c.id), "edit", &format!("Edit {}", plain(&c.name)))
        );
        for f in &c.feeds {
            let state = match () {
                _ if f.ttl < 0 => "Paused".to_string(),
                _ if f.error > 0 => format!("Fails since {}", ago(&here.site, f.error)),
                _ => articles(f.total),
            };
            add!(
                out,
                "<li data-feed=\"{}\">{}<a href=\"/feeds/edit/{}\"><span class=\"line\">{}</span></a><small{}>{state}</small></li>",
                f.id,
                here.picture(f),
                f.id,
                text(f.title()),
                if f.error > 0 && f.ttl >= 0 { " class=\"red\"" } else { "" }
            );
        }
        out += "</ul></section>";
    }
    out += "<p><a class=\"button\" href=\"/feeds/category/new\">New category</a></p>";
    let more = |out: &mut String, name: &str, none: &str, all: Vec<(String, String, String)>| {
        add!(out, "<section class=\"box\"><h2>{name}</h2>");
        if all.is_empty() {
            add!(out, "<p class=\"dim\">{none}</p>");
        }
        out.push_str("<ul class=\"rows\">");
        for (to, name, note) in all {
            add!(
                out,
                "<li><a href=\"{to}\"><span class=\"line\">{name}</span></a><small>{note}</small></li>"
            );
        }
        out.push_str("</ul></section>");
    };
    let all = labels.iter().map(|l| (format!("/feeds/labels/{}", l.id), text(&l.name), articles(l.total)));
    more(&mut out, "Labels", "Labels are made in an article's menu.", all.collect());
    let views = here.site.conf.get("queries").items().enumerate();
    let views =
        views.map(|(i, q)| (format!("/feeds/searches/{i}"), text(q.get("name").str()), String::new()));
    more(
        &mut out,
        "Kept views",
        "“Keep this view” in a list's menu remembers a search or a feed.",
        views.collect(),
    );
    Ok(page(here, "Manage feeds", &out))
}

fn category(here: &Here, id: &str, trouble: &str) -> Result<Res> {
    let c = match id {
        "new" => Category::default(),
        id => {
            let id = number(id)?;
            let all = store::categories(&here.site.user.db())?;
            all.into_iter().find(|c| c.id == id).ok_or(Status(404))?
        }
    };
    let name = if c.id == 0 { "New category".to_string() } else { plain(&c.name) };
    let mut out =
        head("/feeds/manage", &name) + &wrong(trouble) + "<form method=\"post\"><section class=\"box\">";
    let fixed = if c.id == store::DEFAULT { " readonly" } else { "" };
    out += &field("name", "Name", &plain(&c.name), &format!(" maxlength=\"191\" required{fixed}"));
    out += &field(
        "position",
        "Place in the list",
        &c.attrs.get("position").text(),
        " type=\"number\" min=\"1\" placeholder=\"By name\"",
    );
    out += &field(
        "opml",
        "List of feeds to follow (address of an OPML file)",
        c.attrs.get("opml_url").str(),
        " spellcheck=\"false\"",
    );
    out += "<p class=\"dim\">The feeds of this category then come and go with that list.</p></section>";
    let mut rules = lines(
        "filter_read",
        "Mark as read what matches, one search per line",
        &share::filters(&c.attrs, "read"),
    );
    rules += &lines("filter_star", "Star what matches", &share::filters(&c.attrs, "star"));
    out += &details("Rules", false, &rules);
    let own = c.attrs.get("archiving");
    let usual = if own.is_null() { here.site.conf.get("archiving") } else { own };
    out += &details("Keeping articles", false, &keeping(usual, Some(!own.is_null())));
    out += &(send("Save") + "</form>");
    if c.id > store::DEFAULT {
        let ask = format!("Delete “{name}”? Its feeds stay, without a category.");
        out += &button(
            &format!("/feeds/category/{}/delete", c.id),
            "danger",
            "delete",
            "Delete the category",
            &ask,
        );
    }
    Ok(page(here, &name, &out))
}

fn keep_category(here: &Here, id: &str, form: &Form) -> Result<&'static str> {
    let mut c = Category::default();
    if id != "new" {
        let id = number(id)?;
        let all = store::categories(&here.site.user.db())?;
        c = all.into_iter().find(|c| c.id == id).ok_or(Status(404))?;
    }
    if c.id != store::DEFAULT {
        c.name = escape(&util::squeeze(form.get("name")));
    }
    let list = form.get("opml").trim();
    let list = if list.is_empty() { None } else { super::ask::address(list) };
    if list.is_none() && !form.get("opml").trim().is_empty() {
        return Ok("The address of the list is wrong.");
    }
    let followed = c.attrs.get("opml_url").str().to_string();
    c.kind = if list.is_some() { 2 } else { 0 };
    let new = list.clone().is_some_and(|l| l != followed);
    c.attrs.put("opml_url", list);
    c.attrs.put("position", form.get("position").trim().parse::<i64>().ok());
    manage::filter(&mut c.attrs, "read", form.get("filter_read"));
    manage::filter(&mut c.attrs, "star", form.get("filter_star"));
    c.attrs.put("archiving", form.has("own_rules").then(|| kept_rules(form)));
    // The first one is called differently in every language, but always there.
    if c.id == store::DEFAULT {
        let db = here.site.user.db();
        db.execute("UPDATE category SET kind=?,attributes=? WHERE id=?", (c.kind, c.attrs.json(), c.id))?;
    } else if !store::save_category(&here.site.user.db(), &mut c)? {
        return Ok("A category or a label has that name already.");
    }
    if new {
        manage::follow(here.app, &here.site.user, Some(c.id))?;
        super::fetch::soon(here.app);
    }
    Ok("")
}

fn label(here: &Here, id: i64) -> Result<Res> {
    let all = store::labels(&here.site.user.db())?;
    let l = all.into_iter().find(|l| l.id == id).ok_or(Status(404))?;
    let name = plain(&l.name);
    let mut out = head(&format!("/feeds?get=t_{id}"), &name) + "<form class=\"box\" method=\"post\">";
    out += &field("name", "Name", &name, " maxlength=\"191\" required");
    out += &lines(
        "label",
        "Put it on new articles that match, one search per line",
        &share::filters(&l.attrs, "label"),
    );
    out += &(send("Save") + "</form>");
    let ask = format!("Delete “{name}”? The articles stay.");
    out += &button(&format!("/feeds/labels/{id}/delete"), "danger", "delete", "Delete the label", &ask);
    Ok(page(here, &name, &out))
}

fn kept<'v>(here: &'v Here, n: usize) -> Result<&'v Val> {
    here.site.conf.get("queries").items().nth(n).ok_or(Status(404).into())
}

fn change_list(here: &Here, how: impl FnOnce(&mut Vec<Val>)) -> Result<()> {
    here.site.user.change(|conf| {
        let mut all: Vec<Val> = conf.get("queries").items().cloned().collect();
        how(&mut all);
        *conf.at("queries") = Val::from(all);
    })
}

/// A kept view: a list with a name.
fn search(here: &Here, req: &Req, n: Option<usize>) -> Result<Res> {
    let none = Val::Null;
    let q = n.map_or(Ok(&none), |n| kept(here, n))?;
    let args = Args(req.args());
    let get = |name: &str| if n.is_some() { plain(&q.get(name).text()) } else { args.get(name).to_string() };
    let name = if n.is_some() { get("name") } else { "Keep this view".into() };
    let mut out = head("/feeds/manage", &name) + "<form class=\"box\" method=\"post\">";
    let called = if n.is_some() { name.clone() } else { get("search") };
    out += &field("name", "Name", &called, " maxlength=\"191\" required autofocus");
    out += &field("search", "Search", &get("search"), " maxlength=\"4096\" spellcheck=\"false\"");
    let mut lists = vec![("".to_string(), "All articles".to_string()), ("s".into(), "Starred".into())];
    {
        let db = here.site.user.db();
        lists.extend(store::labels(&db)?.iter().map(|l| (format!("t_{}", l.id), plain(&l.name))));
        for c in store::tree(&db)? {
            lists.push((format!("c_{}", c.id), plain(&c.name)));
            lists
                .extend(c.feeds.iter().map(|f| (format!("f_{}", f.id), format!("    {}", plain(f.title())))));
        }
    }
    let list = Some(get("get")).filter(|g| g != "a").unwrap_or_default();
    out += &select("get", "In", &list, &lists);
    let state = match (n, args.get("show")) {
        (Some(_), _) => (q.get("state").int().unwrap_or(0) & 3).to_string(),
        (_, "unread") => "2".into(),
        (_, "all") => "3".into(),
        _ => "0".into(),
    };
    out += "<div class=\"fields\">";
    out +=
        &choose("state", "Shows", &state, &[("0", "As usual"), ("2", "Unread"), ("3", "All"), ("1", "Read")]);
    out += &choose(
        "order",
        "Order",
        &get("order"),
        &[("", "As usual"), ("DESC", "Newest first"), ("ASC", "Oldest first")],
    );
    out += "</div>";
    out += &(send("Save") + "</form>");
    if let Some(n) = n {
        let ask = format!("Delete “{name}”?");
        out += &button(&format!("/feeds/searches/{n}/delete"), "danger", "delete", "Delete", &ask);
    }
    Ok(page(here, &name, &out))
}

fn keep_search(here: &Here, n: &str, form: &Form) -> Result<Res> {
    let n = if n == "new" { None } else { Some(number(n)? as usize) };
    let mut q = n.map_or(Ok(Val::Map(vec![])), |n| kept(here, n).cloned())?;
    let get = |name: &str| form.get(name).trim();
    let some = |name: &str| Some(escape(get(name))).filter(|v| !v.is_empty());
    let list = Of::parse(get("get")).map(|of| of.code());
    q.put("name", some("name").unwrap_or("View".into()));
    q.put("search", Some(get("search")).filter(|s| !s.is_empty()).map(escape));
    q.put("get", list.clone());
    q.put("order", Some(get("order")).filter(|o| matches!(*o, "ASC" | "DESC")));
    q.put("state", get("state").parse::<i64>().ok().filter(|s| (1..=3).contains(s)));
    let at = n.unwrap_or(here.site.conf.get("queries").items().count());
    change_list(here, |all| match all.get_mut(at) {
        Some(one) => *one = q,
        None => all.push(q),
    })?;
    Ok(said("/feeds/manage", "Saved."))
}

// ---------------------------------------------------------- numbers and log

fn numbers(here: &Here) -> Result<Res> {
    let mut out = head("/feeds/manage", "Numbers");
    let bars = days(here, "1")?;
    let db = here.site.user.db();
    let tree = store::tree(&db)?;
    let newest = store::newest(&db)?;
    let count = |sql: &str| store::number(&db, sql, []);
    let (all, unread, stars) = (
        count("SELECT count(*) FROM entry")?,
        count("SELECT count(*) FROM entry WHERE is_read=0")?,
        count("SELECT count(*) FROM entry WHERE is_favorite=1")?,
    );
    let size = count("SELECT page_count*page_size FROM pragma_page_count(),pragma_page_size()")?;
    drop(db);
    let feeds: Vec<&Feed> = tree.iter().flat_map(|c| &c.feeds).collect();
    add!(
        out,
        "<section class=\"box\"><dl><dt>Feeds</dt><dd>{}</dd><dt>Articles</dt><dd>{all}</dd><dt>Unread</dt><dd>{unread}</dd>\
         <dt>Starred</dt><dd>{stars}</dd><dt>Size</dt><dd>{}</dd></dl>{bars}</section>",
        feeds.len(),
        util::size(size as u64)
    );
    let mut list = |name: &str, all: Vec<(&&Feed, String)>| {
        if all.is_empty() {
            return;
        }
        add!(out, "<section class=\"box\"><h2>{name}</h2><ul class=\"rows\">");
        for (f, note) in all {
            add!(
                out,
                "<li>{}<a href=\"/feeds/edit/{}\"><span class=\"line\">{}</span></a><small>{note}</small></li>",
                here.picture(f),
                f.id,
                text(f.title())
            );
        }
        out.push_str("</ul></section>");
    };
    let failing = feeds.iter().filter(|f| f.error > 0 && f.ttl >= 0);
    list("Failing", failing.map(|f| (f, format!("since {}", ago(&here.site, f.error)))).collect());
    let old = time::now() - 90 * 86_400;
    let last = |f: &Feed| newest.get(&f.id).map_or(0, |id| id / 1_000_000);
    let mut quiet: Vec<_> = feeds.iter().filter(|f| last(f) < old).collect();
    quiet.sort_by_key(|f| last(f));
    let note = |f: &Feed| match last(f) {
        0 => "no articles".into(),
        at => format!("last {}", ago(&here.site, at)),
    };
    list("Silent for three months", quiet.into_iter().map(|f| (f, note(f))).collect());
    let mut most: Vec<_> = feeds.iter().filter(|f| f.total > 0).collect();
    most.sort_by_key(|f| -f.total);
    list("Most articles", most.into_iter().take(10).map(|f| (f, f.total.to_string())).collect());
    out += "<p><a class=\"button\" href=\"/feeds/log\">Log</a></p>";
    Ok(page(here, "Numbers", &out))
}

fn log(here: &Here) -> Result<Res> {
    let mut end = String::new();
    if let Ok(mut file) = std::fs::File::open(here.site.user.dir.join("log.txt")) {
        let size = file.metadata()?.len();
        file.seek(std::io::SeekFrom::Start(size.saturating_sub(64 << 10)))?;
        let mut bytes = vec![];
        file.take(64 << 10).read_to_end(&mut bytes)?;
        end = String::from_utf8_lossy(&bytes).into_owned();
    }
    let lines: Vec<&str> = end.lines().rev().take(200).collect();
    let mut out = head("/feeds/numbers", "Log");
    add!(out, "<pre class=\"wrap\">{}</pre>", esc(&lines.join("\n")));
    Ok(page(here, "Log", &out))
}

// ------------------------------------------------------- lists in and out

fn export(here: &Here, what: &str) -> Result<Res> {
    let user = &here.site.user;
    let db = user.db();
    if what == "feeds.opml" {
        let tree = store::tree(&db)?;
        drop(db);
        let opml = share::opml(&user.name, &tree);
        return Ok(Res::xml("text/x-opml; charset=utf-8", opml).attach("feeds.opml"));
    }
    let (of, kind, title) = match what {
        "starred.json" => (Of::Kept, "starred".to_string(), "Starred and labelled articles".to_string()),
        what => {
            let id = what.strip_prefix("feed-").and_then(|w| w.strip_suffix(".json"));
            let id = number(id.ok_or(Status(404))?)?;
            let feed = store::feed_by_id(&db, id)?.ok_or(Status(404))?;
            (Of::Feed(id), format!("feed/{id}"), plain(feed.title()))
        }
    };
    let ids = Pick { of, ..Pick::default() }.ids(&db)?;
    drop(db);
    Ok(share::json(user.clone(), ids, &kind, &title)?.attach(what))
}

/// A list of feeds, articles as JSON, or an archive with both.
fn import(here: &Here, req: &mut Req) -> Result<Res> {
    let form = req.form(FILE, Some(&here.app.data))?;
    let (mut feeds, mut news, mut known) = (0, 0, false);
    let mut take = |name: &str, data: Vec<u8>| -> Result<()> {
        let text = String::from_utf8_lossy(&data);
        let user = &here.site.user;
        let json = text.trim_start_matches('\u{feff}').trim_start().starts_with(['{', '[']);
        let done = match json {
            true => manage::articles(here.app, user, &text, name.contains("starred"))?.map(|n| news += n),
            false => manage::import(here.app, user, &text)?.map(|n| feeds += n),
        };
        known |= done.is_some();
        Ok(())
    };
    for file in form.files {
        let mut data = vec![];
        let mut from = file.file;
        from.by_ref().take(4).read_to_end(&mut data)?;
        from.rewind()?;
        if data.starts_with(b"PK") {
            let zip = crate::zip::Zip::of(from)?;
            // Feeds first, then the articles that belong to them.
            let mut order: Vec<usize> = (0..zip.entries.len().min(1000)).collect();
            order.sort_by_key(|i| !zip.entries[*i].name.ends_with("ml"));
            let mut left = UNPACKED;
            for i in order {
                left = left.checked_sub(zip.entries[i].size).ok_or(Status(413))?;
                take(&zip.entries[i].name.clone(), zip.entry(i)?)?;
            }
        } else {
            data.clear();
            from.read_to_end(&mut data)?;
            take(&file.name, data)?;
        }
    }
    if feeds > 0 {
        super::fetch::soon(here.app);
    }
    let words = match (known, feeds, news) {
        (false, ..) => "This is no list of feeds and no list of articles.".to_string(),
        (_, 0, 0) => "Nothing in it is new.".into(),
        (_, f, 0) => format!("New feeds: {f}. Their articles are on the way."),
        (_, f, n) => format!("New feeds: {f}, new articles: {n}."),
    };
    Ok(said(if known { "/feeds" } else { "/feeds/settings" }, &words))
}

// ----------------------------------------------------------------- settings

const USUAL: [(&str, &str); 5] = [
    ("article", "Mark articles as read when they are opened"),
    ("favorite", "Mark articles as read when they are starred"),
    ("reception", "Mark new articles as read at once"),
    ("gone", "Mark as read what a feed drops"),
    ("updated", "Articles that change become unread again"),
];

/// The feeds' part of the settings page.
pub fn section() -> String {
    let mut out = String::from("<section class=\"box\" id=\"feeds\"><h2>Feeds</h2><div class=\"row\">");
    for (to, words) in [
        ("/feeds/add", "Add a feed"),
        ("/feeds/manage", "Manage feeds"),
        ("/feeds/settings", "Rules, import and export"),
        ("/feeds/numbers", "Numbers"),
    ] {
        add!(out, "<a class=\"button\" href=\"{to}\">{words}</a>");
    }
    out + "</div></section>"
}

fn settings_page(here: &Here) -> Res {
    let conf = &here.site.conf;
    let mut out = head("/settings#feeds", "Feeds");
    let get = |name: &str| conf.get(name).text();
    let views = [
        ("adaptive", "Unread, or all when nothing is"),
        ("unread", "Unread"),
        ("all", "All"),
        ("unread_or_favorite", "Unread and starred"),
    ];
    let count = |name: &str, words: &str, now: String, none: &str| {
        field(name, words, &now, &format!(" type=\"number\" min=\"0\" placeholder=\"{none}\""))
    };
    let twins =
        conf.get("mark_when").get("same_title_in_feed").int().map_or(String::new(), |n| n.to_string());
    out += "<form method=\"post\"><section class=\"box\"><h2>Reading</h2><div class=\"fields\">";
    out += &choose("default_view", "Lists show", &get("default_view"), &views);
    out += &choose(
        "sort_order",
        "Order",
        &get("sort_order"),
        &[("DESC", "Newest first"), ("ASC", "Oldest first")],
    );
    out += &count("posts_per_page", "Articles at a time", get("posts_per_page"), "20");
    out += &choose("ttl_default", "Fetch every", &get("ttl_default"), &TIMES[1..]);
    out += &field("timezone", "Time zone", &get("timezone"), " placeholder=\"UTC\" spellcheck=\"false\"");
    out +=
        &count("same_title_in_feed", "Mark as read when the title is among the last … ones", twins, "Never");
    out += "</div>";
    for (name, words) in USUAL {
        out += &check(name, words, usual(conf, name).yes());
    }
    add!(
        out,
        "</section><section class=\"box\"><h2>Keeping articles</h2>{}</section>",
        keeping(conf.get("archiving"), None)
    );
    out += "<section class=\"box\"><h2>Rules for all feeds</h2>";
    let filters = |action: &str| share::filters(conf, action);
    out += &lines("filter_read", "Mark as read what matches, one search per line", &filters("read"));
    out += &lines("filter_star", "Star what matches", &filters("star"));
    out += &(send("Save") + "</section></form>");
    add!(
        out,
        "<section class=\"box\"><h2>Import and export</h2><form method=\"post\" action=\"/feeds/import\" enctype=\"multipart/form-data\">\
         <label><span>Feeds (OPML) or articles (JSON, ZIP)</span><input type=\"file\" name=\"file\" accept=\".opml,.xml,.json,.zip\" required></label>{}</form>\
         <div class=\"row\"><a class=\"button\" href=\"/feeds/export/feeds.opml\">Export feeds</a>\
         <a class=\"button\" href=\"/feeds/export/starred.json\">Export starred articles</a></div></section>",
        send("Import")
    );
    let set = !conf.get("apiPasswordHash").str().is_empty();
    let words = if set { "New password; empty takes it back" } else { "Password" };
    add!(
        out,
        "<section class=\"box\"><h2>Password for other apps</h2><p class=\"dim\">For apps that read feeds by Google Reader or Fever, \
         with the name {}.{} A password of its own for each app is under <a href=\"/settings#devices\">Devices</a>.</p>\
         <form method=\"post\" action=\"/feeds/word\">{}{}</form></section>",
        esc(&here.site.user.name),
        if set { " One is set." } else { "" },
        field("password", words, "", " type=\"password\" autocomplete=\"new-password\" maxlength=\"72\""),
        send("Save")
    );
    page(here, "Feeds", &out)
}

/// What `USUAL` names is in two places.
fn usual<'v>(conf: &'v Val, name: &str) -> &'v Val {
    match name {
        "updated" => conf.get("mark_updated_article_unread"),
        name => conf.get("mark_when").get(name),
    }
}

fn settings(here: &Here, form: &Form) -> Result<()> {
    let number = |name: &str| form.get(name).trim().parse::<i64>().ok();
    here.site.user.change(|conf| {
        for (name, known) in [
            ("default_view", &["adaptive", "unread", "all", "unread_or_favorite"][..]),
            ("sort_order", &["DESC", "ASC"]),
        ] {
            if known.contains(&form.get(name)) {
                conf.put(name, form.get(name));
            }
        }
        if form.get("default_view") != "all" {
            conf.put("default_state", store::UNREAD);
        }
        if let Some(n) = number("posts_per_page") {
            conf.put("posts_per_page", n.clamp(5, 500));
        }
        if let Some(n) = number("ttl_default") {
            conf.put("ttl_default", n.clamp(900, 1 << 30));
        }
        let zone = form.get("timezone").trim();
        if zone.is_empty() || time::Zone::load(zone).is_some() {
            conf.put("timezone", zone);
        }
        for (name, _) in USUAL {
            match name {
                "updated" => conf.put("mark_updated_article_unread", form.has(name)),
                name if usual(conf, name).yes() != form.has(name) => {
                    conf.at("mark_when").put(name, form.has(name));
                }
                _ => {}
            }
        }
        let same = number("same_title_in_feed").filter(|n| *n > 0).map_or(Val::from(false), Val::from);
        conf.at("mark_when").put("same_title_in_feed", same);
        conf.put("archiving", kept_rules(form));
        for (action, name) in [("read", "filter_read"), ("star", "filter_star")] {
            let text = form.get(name).replace('\r', "");
            if text.trim() != share::filters(conf, action) {
                manage::filter(conf, action, &text);
            }
        }
    })
}
