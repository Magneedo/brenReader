//! The feeds in the web app: the list of articles beside the feeds, and what
//! one can do from there. An article itself is in `article.rs`, everything
//! about managing feeds in `edit.rs`.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Result, bail};

use super::conf::Val;
use super::fetch::{self, Which};
use super::store::{self, Category, Entry, Feed, Label, Of, Pick};
use super::view::{self, View};
use super::{Args, Rss, Site, article, edit, icons, place, plain};
use crate::accounts::Me;
use crate::add;
use crate::html::esc;
use crate::http::{self, Form, Req, Res, Status};
use crate::sync::Change;
use crate::time::{self, Date};
use crate::util;
use crate::web::{self, At, act, empty, icon, icon_link, menu, said, segments};

pub const FILES: [(&str, &str, &[u8]); 2] = [
    ("/feeds/feeds.css", "text/css; charset=utf-8", crate::packed!("feeds.css")),
    ("/feeds/feeds.js", "text/javascript; charset=utf-8", crate::packed!("feeds.js")),
];

pub use super::article::FILES as SHARED;

/// The most a form may send, but for files.
const MOST: u64 = 1 << 20;
/// Letters of a text that a list looks at, for a picture and the first words.
const START: usize = 4000;
/// How long somebody waits for new articles before the page goes on without.
const PATIENCE: Duration = Duration::from_secs(25);

/// Whose feeds these are, and who looks at them: nobody known when everybody
/// may read.
pub struct Here<'a> {
    pub app: &'static Rss,
    pub me: &'a Me,
    pub site: Site,
}

impl<'a> Here<'a> {
    fn of(me: &'a Me) -> Result<Here<'a>> {
        let app = crate::server().feeds;
        let user = app.user(&me.feeds)?.ok_or(Status(404))?;
        Ok(Here { app, me, site: app.site(user)? })
    }

    pub fn page(&self, title: &str, body: &str) -> Res {
        web::page_with(Some(self.me), At::Feeds, title, body, "feeds", &FILES)
    }

    /// The address of a feed's picture.
    pub fn picture(&self, feed: &Feed) -> String {
        format!(
            "<img class=\"mark\" src=\"/icon/{}\" alt=\"\" width=\"16\" height=\"16\" loading=\"lazy\">",
            icons::icon(&self.site.user, feed, &self.site.system)
        )
    }
}

/// "/feeds…"
pub fn serve(req: &mut Req, me: &Me) -> Result<Res> {
    if let Some(res) = http::asset(req, &FILES).or_else(|| http::asset(req, &SHARED)) {
        return Ok(res);
    }
    let parts = req.parts();
    let path: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
    let here = Here::of(me)?;
    if !req.is_post() {
        return match path.as_slice() {
            [] => list(&here, req),
            [id] if id.bytes().all(|b| b.is_ascii_digit()) => {
                article::page(&here, req, id.parse().map_err(|_| Status(404))?)
            }
            // For the key that opens an article's own page.
            [id, "site"] => {
                let id = id.parse().map_err(|_| Status(404))?;
                let entry = store::entries(&here.site.user.db(), &[id], "''")?.pop().ok_or(Status(404))?;
                let link = plain(entry.link());
                if store::web(&link) { Ok(Res::redirect(link)) } else { bail!(Status(404)) }
            }
            _ => edit::pages(&here, req, &path),
        };
    }
    match path.as_slice() {
        ["read"] => read(&here, req),
        ["undo"] => {
            let args = Args(req.args());
            let n = store::unmark(&here.site.user.db(), args.int("at"), true)?;
            Ok(said(Way::of(&args).to(), &format!("{} unread again.", articles(n as i64))))
        }
        ["mark"] => mark(&here, req),
        ["label"] => label(&here, req),
        ["refresh"] => refresh(&here, req),
        _ => edit::act(&here, req, &path),
    }
}

pub fn form(req: &mut Req) -> Result<Form> {
    req.form(MOST, None)
}

/// Text that is stored escaped, as text for a page.
pub fn text(stored: &str) -> String {
    esc(&plain(stored)).to_string()
}

pub fn articles(n: i64) -> String {
    if n == 1 { "1 article".into() } else { format!("{n} articles") }
}

/// "5m", "3h", "2d", "12 Nov" or "12 Nov 2023".
pub fn ago(site: &Site, at: i64) -> String {
    let minutes = (time::now() - at).max(0) / 60;
    match minutes {
        0..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..43200 => format!("{}d", minutes / 1440),
        _ => {
            let (then, now) = (site.zone.date(at), site.zone.date(time::now()));
            date(&then, then.year != now.year)
        }
    }
}

pub fn date(d: &Date, year: bool) -> String {
    let day = format!("{} {}", d.day, d.month_name().get(..3).unwrap_or(""));
    if year { format!("{day} {}", d.year) } else { day }
}

// ------------------------------------------------------------ which articles

/// The part of an address that says which articles, the same for the list,
/// for what is done with it and for an article opened from it.
pub struct Way(Vec<(&'static str, String)>);

impl Way {
    const NAMES: [&str; 5] = ["get", "show", "search", "sort", "order"];

    pub fn of(args: &Args) -> Way {
        let known = Way::NAMES.map(|n| (n, args.get(n).to_string()));
        Way(known.into_iter().filter(|p| !p.1.is_empty()).collect())
    }

    /// With something changed; "" takes it out.
    pub fn with(&self, name: &'static str, value: &str) -> Way {
        let mut all: Vec<_> = self.0.iter().filter(|p| p.0 != name).cloned().collect();
        if !value.is_empty() {
            all.push((name, value.to_string()));
        }
        Way(all)
    }

    pub fn at(&self, path: &str, more: &[(&str, &str)]) -> String {
        let all = self.0.iter().map(|p| (p.0, p.1.as_str())).chain(more.iter().copied());
        let query = util::query(all);
        if query.is_empty() { path.to_string() } else { format!("{path}?{query}") }
    }

    pub fn to(&self) -> String {
        self.at("/feeds", &[])
    }

    fn hidden(&self, but: &str) -> String {
        let mut out = String::new();
        for (name, value) in self.0.iter().filter(|p| p.0 != but) {
            add!(out, "<input type=\"hidden\" name=\"{name}\" value=\"{}\">", esc(value));
        }
        out
    }

    /// What the address asks for, completed by the reader's settings.
    pub fn view(&self, here: &Here, args: &Args, tree: &[Category], labels: &[Label]) -> Result<View> {
        let mut args = args.clone();
        match args.get("show") {
            "unread" => args.set("state", "2"),
            "all" => args.set("state", "3"),
            _ => {}
        }
        let mut view = View::of(&here.site, &args, tree, labels)?;
        // What somebody starred or searches for they may have read already.
        if (view.of == Of::Star || !view.search.is_empty()) && args.get("show").is_empty() {
            view.state |= store::READ | store::UNREAD;
        }
        Ok(view)
    }
}

/// Articles of important feeds stay unread when everything is marked.
fn below(of: Of) -> i64 {
    if matches!(of, Of::Feed(_) | Of::Important) { i64::MAX } else { store::IMPORTANT }
}

// ---------------------------------------------------------------- the list

fn list(here: &Here, req: &Req) -> Result<Res> {
    let args = Args(req.args());
    let way = Way::of(&args);
    let since = Some(args.int("t")).filter(|t| *t > 0).unwrap_or(time::now());
    let db = here.site.user.db();
    let (tree, labels) = (store::tree(&db)?, store::labels(&db)?);
    let view = way.view(here, &args, &tree, &labels)?;
    let mut ids = Pick { limit: view.count + 1, since, ..view.pick() }.ids(&db)?;
    let more = if ids.len() as i64 > view.count { ids.pop() } else { None };
    let texts = format!("substr(content,1,{START})");
    let entries = store::entries(&db, &ids, &texts)?;
    let newest = store::number(&db, "SELECT max(id) FROM entry", [])?;
    drop(db);

    let mut out = String::with_capacity(64 << 10);
    side(&mut out, here, &way, &view, &tree, &labels);
    out += "<div class=\"list\">";
    bar(&mut out, &way, &view, newest);
    if args.int("undo") > 0 {
        let to = way.at("/feeds/undo", &[("at", args.get("undo"))]);
        let words = format!("{} marked as read.", articles(args.int("n")));
        add!(out, "<div class=\"note\" role=\"status\">{words} {}</div>", act(&to, "", "undo", "Undo", ""));
    }
    if entries.is_empty() {
        let feeds = tree.iter().any(|c| !c.feeds.is_empty());
        out += &match () {
            _ if !feeds => empty("rss-feed", "No feeds yet."),
            _ if !view.search.is_empty() => empty("search", "No matches."),
            _ if unread_only(&view) => empty("done-all", "Nothing unread."),
            _ => empty("inbox", "No articles."),
        };
        if !feeds {
            out += "<p class=\"middle\"><a class=\"button main\" href=\"/feeds/add\">Add a feed</a> \
                    <a class=\"button\" href=\"/feeds/settings\">Import a list</a></p>";
        }
    } else {
        let mut known = HashMap::new();
        out += "<ul class=\"items\" id=\"items\">";
        let t = since.to_string();
        for e in &entries {
            let feed = known.entry(e.feed).or_insert_with(|| {
                let feed = view::find(&tree, e.feed).map(|f| f.1);
                (feed.map_or(String::new(), |f| here.picture(f)), feed.map_or("", Feed::title))
            });
            row(&mut out, here, e, &way.at(&format!("/feeds/{}", e.id), &[("t", &t)]), feed);
        }
        out += "</ul>";
        if let Some(next) = more {
            let to = way.at("/feeds", &[("t", &t), ("cid", &next.to_string())]);
            add!(
                out,
                "<p class=\"middle\"><a class=\"button\" id=\"more\" href=\"{}\">More</a></p>",
                esc(&to)
            );
        }
    }
    out += "</div>";
    out += &web::keys(&[
        ("j  k  ↓  ↑", "Next / previous article"),
        ("Enter  o", "Open"),
        ("m", "Read / unread"),
        ("s", "Star"),
        ("v", "Open in the browser"),
        ("r", "Sync"),
        ("Shift+A", "Mark all read"),
        ("u  a  f", "Show unread / all / starred"),
        ("e", "This feed: full text, rename, move, unsubscribe"),
    ]);
    let title = title(&view);
    let title = if view.unread > 0 { format!("({}) {title}", view.unread) } else { title };
    Ok(here.page(&title, &out))
}

fn title(view: &View) -> String {
    match view.of {
        Of::Main if view.name.is_empty() => "All articles".into(),
        Of::Star => "Starred".into(),
        _ => plain(&view.name),
    }
}

fn unread_only(view: &View) -> bool {
    view.state & (store::READ | store::UNREAD) == store::UNREAD
}

fn bar(out: &mut String, way: &Way, view: &View, newest: i64) {
    let name = title(view);
    add!(
        out,
        "<header class=\"bar top\"><a class=\"icon small\" id=\"open\" href=\"#places\" aria-label=\"Feeds\">{}</a>",
        icon("menu")
    );
    let about = match view.of {
        Of::Feed(id) => format!("/feeds/edit/{id}"),
        Of::Category(id) => format!("/feeds/category/{id}"),
        Of::Label(id) => format!("/feeds/labels/{id}"),
        _ => String::new(),
    };
    match !about.is_empty() {
        true => add!(
            out,
            "<h1 class=\"grow\"><a id=\"about\" href=\"{about}\"><span class=\"line\">{}</span>{}</a></h1>",
            esc(&name),
            icon("expand-more")
        ),
        false => add!(out, "<h1 class=\"grow line\">{}</h1>", esc(&name)),
    }
    if view.of != Of::Star {
        let only = unread_only(view);
        let to = |show: &str| way.with("show", show).to();
        out.push_str(&segments("Show", &[("Unread", to("unread"), only), ("All", to("all"), !only)]));
    }
    let what = match view.of {
        _ if !view.search.is_empty() => "that match".into(),
        Of::Feed(_) => "in this feed".to_string(),
        Of::Main => "in every feed".into(),
        _ => format!("in “{name}”"),
    };
    let ask = format!("Mark all articles {what} as read?");
    let to = way.at("/feeds/read", &[("max", &newest.to_string())]);
    out.push_str(&act(&to, "icon", "done-all", "Mark all read (Shift+A)", &ask));
    out.push_str(&act(&way.at("/feeds/refresh", &[]), "icon", "sync", "Sync (r)", ""));
    let order = |up: &str, on: bool, words: &str| {
        let on = if on { " aria-current=\"true\"" } else { "" };
        format!("<a href=\"{}\"{on}>{words}</a>", esc(&way.with("sort", "").with("order", up).to()))
    };
    let mut more = order("DESC", !view.up, "Newest first") + &order("ASC", view.up, "Oldest first");
    let save = way.at("/feeds/searches/new", &[]);
    add!(more, "<a href=\"{}\">Keep this view</a><a href=\"/feeds/manage\">Manage feeds</a>", esc(&save));
    out.push_str(&menu("more-vert", "More", &more));
    add!(
        out,
        "</header><form class=\"find\" role=\"search\" action=\"/feeds\">{}<label class=\"search\">{}\
         <input type=\"search\" name=\"search\" value=\"{}\" placeholder=\"Search articles\" \
         aria-label=\"Search articles\" maxlength=\"4096\"></label></form>",
        way.hidden("search"),
        icon("search"),
        esc(&view.search)
    );
}

/// The feeds and everything else that is a list of articles.
fn side(out: &mut String, here: &Here, way: &Way, view: &View, tree: &[Category], labels: &[Label]) {
    let now = view.of.code();
    let state = |get: &str| {
        // Another list keeps what is shown and starts without a search; the
        // starred ones are all shown.
        let show = way.0.iter().find(|p| p.0 == "show" && get != "s").map_or("", |p| p.1.as_str());
        Way(vec![]).with("get", get).with("show", show).to()
    };
    let shown = |f: &&Feed| f.priority > store::HIDDEN;
    let all = view::unread(tree, store::MAIN);
    let mut rows: Vec<(String, String, String, i64, &str)> = vec![];
    rows.push(("a".into(), icon("inbox"), "All articles".into(), all, ""));
    if tree.iter().flat_map(|c| &c.feeds).any(|f| f.priority >= store::IMPORTANT) {
        let n = view::unread(tree, store::IMPORTANT);
        rows.push(("i".into(), icon("bookmark"), "Important".into(), n, ""));
    }
    let stars = {
        let db = here.site.user.db();
        store::number(&db, "SELECT count(*) FROM entry WHERE is_favorite=1", []).unwrap_or(0)
    };
    rows.push(("s".into(), icon("star-border"), "Starred".into(), stars, ""));
    for l in labels {
        rows.push((format!("t_{}", l.id), icon("label"), text(&l.name), l.unread, ""));
    }
    for c in tree.iter().filter(|c| c.feeds.iter().any(|f| shown(&f))) {
        let n = view::unread(std::slice::from_ref(c), store::CATEGORY);
        rows.push((format!("c_{}", c.id), icon("folder"), text(&c.name), n, ""));
        for f in c.feeds.iter().filter(shown) {
            let class = if f.error > 0 && f.ttl >= 0 { "in bad" } else { "in" };
            rows.push((format!("f_{}", f.id), here.picture(f), text(f.title()), f.unread, class));
        }
    }
    add!(
        out,
        "<nav class=\"side\" id=\"places\" aria-label=\"Feeds\">\
         <a class=\"icon small close\" href=\"#\" aria-label=\"Close\">{}</a><ul>",
        icon("close")
    );
    for (get, picture, name, n, class) in &rows {
        let on = if now == *get && view.search.is_empty() { " aria-current=\"page\"" } else { "" };
        let to = state(if get == "a" { "" } else { get });
        let n = if *n > 0 { n.to_string() } else { String::new() };
        add!(
            out,
            "<li><a class=\"{class}\" href=\"{}\"{on}>{picture}<span class=\"line\">{name}</span>\
             <span class=\"count\" data-of=\"{get}\">{n}</span></a></li>",
            esc(&to)
        );
    }
    let searches: Vec<&Val> = here.site.conf.get("queries").items().collect();
    for (i, q) in searches.iter().enumerate() {
        add!(
            out,
            "<li><a href=\"/feeds/searches/{i}/open\">{}<span class=\"line\">{}</span></a></li>",
            icon("filter"),
            text(q.get("name").str())
        );
    }
    add!(
        out,
        "<li><a href=\"/feeds/add\">{}<span class=\"line\">Add a feed</span></a></li>\
         <li><a href=\"/feeds/manage\">{}<span class=\"line\">Manage feeds</span></a></li>",
        icon("add"),
        icon("tune")
    );
    out.push_str("</ul></nav>");
}

fn row(out: &mut String, here: &Here, e: &Entry, to: &str, feed: &(String, &str)) {
    let (words, mut thumb) = gist(&e.content);
    let named = e.attrs.get("thumbnail").get("url").str();
    if store::web(named) {
        thumb = plain(named);
    } else if thumb.is_empty() {
        let images = e.attrs.get("enclosures").items().find(|m| store::is_image(m));
        thumb = images.map_or(String::new(), |m| plain(m.get("url").str()));
    }
    let class = match (e.read, e.star) {
        (false, true) => " class=\"new star\"",
        (false, false) => " class=\"new\"",
        (true, true) => " class=\"star\"",
        _ => "",
    };
    add!(
        out,
        "<li id=\"a{}\"{class} data-feed=\"{}\"><a href=\"{}\"><b class=\"name\">{}{}</b><span class=\"by\">{}{} · {}{}</span>\
         <span class=\"gist\">{}</span></a>",
        e.id,
        e.feed,
        esc(to),
        if e.read { "" } else { "<i class=\"off\">Unread: </i>" },
        text(&e.title()),
        feed.0,
        text(feed.1),
        ago(&here.site, e.date),
        icon("star"),
        esc(&words)
    );
    // Pages may only load what comes over a safe connection.
    let thumb = thumb.strip_prefix("http://").map_or(thumb.clone(), |rest| format!("https://{rest}"));
    if thumb.starts_with("https://") {
        add!(
            out,
            "<img class=\"thumb\" src=\"{}\" alt=\"\" width=\"68\" height=\"68\" loading=\"lazy\" decoding=\"async\">",
            esc(&thumb)
        );
    }
    out.push_str("</li>");
}

/// The first words of a text and the address of its first picture.
pub fn gist(html: &str) -> (String, String) {
    const LONGEST: usize = 260;
    let (mut words, mut image) = (String::new(), String::new());
    let mut rest = html;
    while !rest.is_empty() && (words.len() < LONGEST || image.is_empty()) {
        let at = rest.find('<').unwrap_or(rest.len());
        if words.len() < LONGEST {
            let part = util::cut(&rest[..at], 2 * LONGEST);
            let part = crate::dom::unescape(&part, false);
            for c in part.chars() {
                match c.is_whitespace() {
                    false => words.push(c),
                    true if !words.is_empty() && !words.ends_with(' ') => words.push(' '),
                    _ => {}
                }
            }
        }
        rest = &rest[at..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let (open, tag_name) = (!tag.starts_with("</"), tag[1..].trim_start_matches('/'));
        let name = tag_name.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        match name {
            "script" | "style" if open => {
                rest = rest.find("</").map_or("", |at| &rest[at..]);
            }
            "img" if image.is_empty() && !tag.contains("width=\"1\"") => {
                if let Some(src) = util::between(tag, " src=\"", "\"") {
                    image = plain(src);
                }
            }
            "a" | "b" | "i" | "em" | "strong" | "span" | "sup" | "sub" | "code" => {}
            _ if !words.is_empty() && !words.ends_with(' ') => words.push(' '),
            _ => {}
        }
    }
    let mut words = words.trim_end().to_string();
    if words.len() > LONGEST {
        let end = words.floor_char_boundary(LONGEST);
        let end = words[..end].rfind(' ').unwrap_or(end);
        words.truncate(end);
        words.push('…');
    }
    (words, image)
}

// ------------------------------------------------------------- what one can do

/// Where a form came from, or the list.
fn back(args: &Args) -> &str {
    Some(web::local(args.get("back"))).filter(|b| *b != "/").unwrap_or("/feeds")
}

/// Marks all articles of a list as read.
fn read(here: &Here, req: &Req) -> Result<Res> {
    let args = Args(req.args());
    let way = Way::of(&args);
    let db = here.site.user.db();
    let (tree, labels) = (store::tree(&db)?, store::labels(&db)?);
    let view = way.view(here, &args, &tree, &labels)?;
    let state = view.state & !(store::READ | store::UNREAD);
    let pick = Pick { state, max: args.int("max").max(0), from: 0, ..view.pick() };
    let n = pick.mark(&db, true, below(view.of))?;
    if n == 0 {
        return Ok(said(way.to(), "Nothing was unread."));
    }
    let at = store::number(&db, "SELECT max(lastUserModified) FROM entry", [])?;
    Ok(Res::redirect(way.at("/feeds", &[("undo", &at.to_string()), ("n", &n.to_string())])))
}

/// What the setting is called that shows a feed's articles with the text from
/// their own pages, here and in the apps.
const FULL: &str = "fulltext:feed/";

/// Whether a feed's articles are shown so. Without the setting it counts
/// whether the texts are fetched along with the feed.
pub fn loads_full(here: &Here, feed: &Feed) -> Result<bool> {
    let kept = crate::server().sync.setting(here.me, &format!("{FULL}{}", feed.id))?;
    Ok(kept.map_or(feed.attrs.get("readable").yes(), |on| on == "1"))
}

pub fn load_full(me: &Me, feed: i64, on: bool) -> Result<()> {
    let (name, value) = (format!("{FULL}{feed}"), if on { "1" } else { "0" });
    match crate::server().sync.setting(me, &name)?.as_deref() == Some(value) {
        true => Ok(()),
        false => crate::server().set(me, &name, value),
    }
}

/// Who no longer wants a feed's full texts, on any device, does not get them
/// along with the feed either.
pub fn told(me: &Me, news: &[Change]) -> Result<()> {
    let off = news.iter().filter(|n| n.kind == "setting" && n.value != "1");
    let off: Vec<i64> = off.filter_map(|n| n.id.strip_prefix(FULL)?.parse().ok()).collect();
    if off.is_empty() {
        return Ok(());
    }
    let Some(user) = crate::server().feeds.user(&me.feeds)? else { return Ok(()) };
    let db = user.db();
    for id in off {
        let feed = store::feed_by_id(&db, id)?.filter(|f| f.attrs.get("readable").yes());
        if let Some(mut feed) = feed {
            feed.attrs.put("readable", Val::Null);
            store::save_feed(&db, &mut feed)?;
        }
    }
    Ok(())
}

/// Read, unread, star or unstar, for one article or several.
fn mark(here: &Here, req: &Req) -> Result<Res> {
    let args = Args(req.args());
    let ids: Vec<i64> = args.all("id").iter().take(1000).filter_map(|id| id.parse().ok()).collect();
    if let what @ ("full" | "short") = args.get("do") {
        load_full(here.me, args.int("feed"), what == "full")?;
        return Ok(Res::redirect(back(&args)));
    }
    let db = here.site.user.db();
    match args.get("do") {
        what @ ("read" | "unread") => _ = store::mark_read(&db, &ids, what == "read")?,
        what @ ("star" | "unstar") => {
            store::mark_star(&db, &ids, what == "star")?;
            let when = here.site.conf.get("mark_when");
            if what == "star" && when.get("favorite").yes() {
                store::mark_read(&db, &ids, true)?;
            }
        }
        _ => bail!(Status(400)),
    }
    // The page's script needs no page.
    Ok(if args.get("quiet").is_empty() { Res::redirect(back(&args)) } else { Res::empty(204) })
}

/// Puts a label on an article, a new one too, or takes it off.
fn label(here: &Here, req: &mut Req) -> Result<Res> {
    let args = Args(req.args());
    let form = form(req)?;
    let id = args.int("id");
    let db = here.site.user.db();
    let (name, off) = (form.get("name"), form.get("off"));
    if !off.is_empty() {
        store::label_entries(&db, off.parse().map_err(|_| Status(400))?, &[id], false)?;
    } else if !name.trim().is_empty() {
        let Some(label) = store::make_label(&db, &super::escape(&util::squeeze(name)))? else {
            return Ok(said(back(&args), "A category has that name already."));
        };
        store::label_entries(&db, label, &[id], true)?;
    }
    Ok(Res::redirect(back(&args)))
}

/// Fetches the feeds of a list now. Whoever has many does not wait for all.
fn refresh(here: &Here, req: &Req) -> Result<Res> {
    let args = Args(req.args());
    let which = match Of::parse(args.get("get")) {
        Some(Of::Feed(id)) => Which::Feed(id),
        Some(Of::Category(id)) => Which::Category(id),
        _ => Which::All,
    };
    Ok(said(back(&Args(vec![("back".into(), Way::of(&args).to())])), &fetched(here, which)?))
}

/// Fetches feeds and says how that went.
pub fn fetched(here: &Here, which: Which) -> Result<String> {
    let (tell, hear) = mpsc::channel();
    let (app, user) = (here.app, here.site.user.clone());
    http::thread(move || {
        let done = fetch::refresh(app, &user, which);
        if let Err(e) = &done {
            eprintln!("<4>refreshing feeds: {e:#}");
        }
        _ = tell.send(done);
    })?;
    Ok(match hear.recv_timeout(PATIENCE) {
        Ok(Ok(Some(done))) => {
            let news = match done.new {
                0 => "Nothing new".to_string(),
                1 => "1 new article".into(),
                n => format!("{n} new articles"),
            };
            match done.failed {
                0 => format!("{news}."),
                1 => format!("{news}. One feed did not answer."),
                n => format!("{news}. {n} feeds did not answer."),
            }
        }
        Ok(Ok(None)) => "The feeds are being fetched already.".into(),
        Ok(Err(_)) => "Not synced. The log says why.".into(),
        Err(_) => "Still fetching. New articles come in the next minutes.".into(),
    })
}

// ------------------------------------------------ for the rest of the program

/// The feeds' part of the settings: sections as `<section class="box">`.
pub fn section(me: &Me) -> Result<String> {
    match Here::of(me) {
        Ok(_) => Ok(edit::section()),
        Err(e) if e.downcast_ref::<Status>().is_some() => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Articles for the search page, as `<li>` in its list.
pub fn found(me: &Me, words: &str, most: i64) -> Result<String> {
    let here = match Here::of(me) {
        Ok(here) => here,
        Err(e) if e.downcast_ref::<Status>().is_none() => return Err(e),
        _ => return Ok(String::new()),
    };
    let query = view::search(&here.site, words, false)?;
    let db = here.site.user.db();
    let pick = Pick { of: Of::Shown, query: Some(&query), limit: most, ..Pick::default() };
    let ids = pick.ids(&db)?;
    let entries = store::entries(&db, &ids, "''")?;
    let feeds = store::feeds(&db)?;
    let mut out = String::new();
    for e in entries {
        let feed = feeds.iter().find(|f| f.id == e.feed);
        add!(
            out,
            "<li>{}<a href=\"/feeds/{}\"><span>{}</span><br><small>{} · {}</small></a></li>",
            feed.map_or(String::new(), |f| here.picture(f)),
            e.id,
            text(&e.title()),
            feed.map_or(String::new(), |f| text(f.title())),
            ago(&here.site, e.date)
        );
    }
    Ok(out)
}

/// Makes a place for the feeds of a new account and tells its folder.
pub fn add(name: &str) -> Result<String> {
    place::add(crate::server().feeds, name)
}

/// Deletes the feeds of an account that goes.
pub fn remove(folder: &str) -> Result<()> {
    place::remove(crate::server().feeds, folder)
}

/// A page's head: back and its name.
pub fn head(to: &str, name: &str) -> String {
    format!("<div class=\"title\">{}<h1>{}</h1></div>", icon_link(to, "arrow-back", "Back"), esc(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gists() {
        for (html, words, image) in [
            ("<p>One <b>t</b>wo</p><p>three &amp; four</p>", "One two three & four", ""),
            (
                "a<img width=\"1\" src=\"http://x/1\"><img alt=\"\" src=\"https://x/?a&amp;b\">b",
                "a b",
                "https://x/?a&b",
            ),
            ("<style>p { }</style>x <", "x", ""),
            ("", "", ""),
        ] {
            assert_eq!(gist(html), (words.to_string(), image.to_string()), "{html}");
        }
        assert!(gist(&"wörter ".repeat(200)).0.len() < 270);
    }
}
