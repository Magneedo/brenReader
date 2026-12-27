//! One article, on the paper and in the letters its reader chose, with its
//! highlights, bookmarks and notes.

use anyhow::Result;
use serde_json::{Value, json};

use super::ask::Web;
use super::store::{self, Entry, Feed, Pick};
use super::web::{Here, Way, ago, loads_full, text};
use super::{Args, pure};
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::reading::Reading;
use crate::sync::Change;
use crate::web::{self, At, act, icon, icon_link, menu};
use crate::{add, server, util};

pub const FILES: [(&str, &str, &[u8]); 3] = [
    ("/reading.css", "text/css; charset=utf-8", crate::packed!("reading.css")),
    ("/marks.js", "text/javascript; charset=utf-8", crate::packed!("marks.js")),
    ("/feeds/article.js", "text/javascript; charset=utf-8", crate::packed!("article.js")),
];

/// Articles show pictures, sounds and films from elsewhere, and players in
/// frames of their own; scripts only ever come from here.
fn policy(nonce: &str) -> String {
    format!(
        "default-src 'none'; script-src 'self'; style-src 'self' 'nonce-{nonce}'; img-src * data:; media-src *; \
         frame-src https:; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
    )
}

pub fn page(here: &Here, req: &Req, id: i64) -> Result<Res> {
    let args = Args(req.args());
    let way = Way::of(&args);
    let (mut e, feed, labels, before, after) = {
        let db = here.site.user.db();
        let e = store::entries(&db, &[id], "content")?.pop().ok_or(Status(404))?;
        let feed = store::feed_by_id(&db, e.feed)?.ok_or(Status(404))?;
        let (tree, labels) = (store::tree(&db)?, store::labels(&db)?);
        let view = way.view(here, &args, &tree, &labels)?;
        let near = |back: bool| -> Result<Option<i64>> {
            let pick = view.pick();
            let turned = |by: (&'static str, bool)| (by.0, by.1 != back);
            let sort = super::view::SORTS.iter().find(|s| **s == view.sort).unwrap_or(&"id");
            let then = super::view::SORTS.iter().find(|s| **s == view.then.0).unwrap_or(&"id");
            let pick = Pick {
                sort: turned((sort, view.up)),
                then: turned((then, view.then.1)),
                from: id,
                limit: 2,
                skip: 0,
                since: args.int("t"),
                ..pick
            };
            Ok(pick.ids(&db)?.into_iter().find(|n| *n != id))
        };
        (e, feed, labels, near(true)?, near(false)?)
    };
    let link = super::plain(e.link());
    let link = if store::web(&link) { link } else { String::new() };
    // Opening it is reading it, unless the browser only looks ahead.
    let ahead = ["sec-purpose", "purpose"].iter().any(|h| req.header(h).is_some());
    if req.own() && !ahead {
        if !e.read && here.site.conf.get("mark_when").get("article").yes() {
            store::mark_read(&here.site.user.db(), &[id], true)?;
            e.read = true;
        }
        server().apply(here.me, &[Change::new(&format!("article:{id}"), "opened", "", json!(true))])?;
    }

    // From the site when asked to, or always for this feed, unless its text
    // came that way already.
    let always = loads_full(here, &feed)?;
    let whole = !e.attrs.get("full_content_delimiter").is_null();
    let full = match args.get("full") {
        "1" => true,
        "0" => false,
        _ => always && !whole,
    } && !link.is_empty();
    let mut trouble = "";
    let mut body = pure::shown(&e.content, &link) + &attached(&e);
    if full {
        match fetched(here, &feed, &link) {
            Ok(text) => body = pure::shown(&text, ""),
            Err(err) => {
                eprintln!("<6>full text: {err:#}");
                trouble = "The full text could not be found on the site.";
            }
        }
    }

    let t = args.get("t").to_string();
    let own = |more: &[(&str, &str)]| way.at(&format!("/feeds/{id}"), &[more, &[("t", &t)]].concat());
    let to = |id: i64| way.at(&format!("/feeds/{id}"), &[("t", &t)]);
    let list = format!("{}#a{id}", way.to());
    let look = Reading::of(Some(here.me));
    let title = super::plain(&e.title());

    let mut out = String::with_capacity(body.len() + 8192);
    add!(
        out,
        "<header class=\"bar top\" id=\"bar\">{}<b class=\"grow line\" id=\"name\" aria-hidden=\"true\">{}</b>",
        icon_link(&list, "arrow-back", "Back"),
        esc(&title)
    );
    for (id, name, drawing, words) in [
        (before, "before", "keyboard-arrow-up", "Previous article"),
        (after, "after", "keyboard-arrow-down", "Next article"),
    ] {
        if let Some(n) = id {
            add!(
                out,
                "<a class=\"icon\" id=\"{name}\" href=\"{}\" aria-label=\"{words}\" title=\"{words}\">{}</a>",
                esc(&to(n)),
                icon(drawing)
            );
        }
    }
    let mark = |what: &str, back: &str| format!("/feeds/mark?do={what}&id={id}&back={}", util::encode(back));
    let this = own(&[]);
    out += &match e.star {
        true => act(&mark("unstar", &this), "icon", "star", "Star", ""),
        false => act(&mark("star", &this), "icon", "star-border", "Star", ""),
    };
    if !link.is_empty() {
        let (drawing, on, to) = match full {
            true => ("article", " on", own(&[("full", "0")])),
            false => ("article-outlined", "", own(&[("full", "1")])),
        };
        let words = "Full text from the site";
        add!(
            out,
            "<a class=\"icon{on}\" id=\"full\" href=\"{}\" aria-label=\"{words}\" title=\"{words}\">{}</a>",
            esc(&to),
            icon(drawing)
        );
    }
    if !link.is_empty() {
        add!(
            out,
            "<a class=\"icon\" id=\"site\" href=\"{}\" target=\"_blank\" rel=\"noreferrer\" \
             aria-label=\"Open in the browser\" title=\"Open the site\">{}</a>",
            esc(&link),
            icon("open-in-browser")
        );
    }
    // Shown by the script that makes them work.
    for (name, drawing, words) in
        [("bookmark", "bookmark-add", "Bookmark"), ("marks", "bookmarks", "Highlights and bookmarks")]
    {
        add!(
            out,
            "<button class=\"icon\" id=\"{name}\" aria-label=\"{words}\" title=\"{words}\" hidden>{}</button>",
            icon(drawing)
        );
    }
    let kept = format!(
        "<form method=\"post\" class=\"always\" action=\"{}&amp;feed={}\">\
         <button aria-pressed=\"{always}\"><span>Always load the full text<small>For feeds that only send a summary.</small>\
         </span><i></i></button></form>",
        esc(&mark(if always { "short" } else { "full" }, &own(&[]))),
        feed.id
    );
    out += &menu("text-format", "Reading settings", &(look.form(&own(&[]), false) + &kept));
    let mut more = String::new();
    for l in &labels {
        let on = !e.labels.get(&l.id.to_string()).is_null();
        add!(
            more,
            "<button name=\"{}\" value=\"{}\"{}>{}{}</button>",
            if on { "off" } else { "name" },
            if on { l.id.to_string() } else { text(&l.name) },
            if on { " aria-pressed=\"true\"" } else { "" },
            icon(if on { "check" } else { "label" }),
            text(&l.name)
        );
    }
    let back = util::encode(&own(&[])).to_string();
    let unread = act(&mark("unread", &way.to()), "", "mark-email-unread", "Keep unread and close", "");
    let browser = match link.is_empty() {
        true => String::new(),
        false => format!(
            "<a id=\"browser\" href=\"{}\" target=\"_blank\" rel=\"noreferrer\">{}Open in the browser</a>",
            esc(&link),
            icon("open-in-browser")
        ),
    };
    let more = format!(
        "{browser}<button id=\"copy\" hidden>{}Copy the link</button>{unread}\
         <form method=\"post\" action=\"/feeds/label?id={id}&amp;back={}\"><h2>Labels</h2>{more}</form>\
         <form method=\"post\" class=\"new\" action=\"/feeds/label?id={id}&amp;back={}\">\
         <input name=\"name\" placeholder=\"New label\" aria-label=\"New label\" maxlength=\"191\" required>\
         <button class=\"icon\" aria-label=\"Add the label\">{}</button></form>",
        icon("link"),
        esc(&back),
        esc(&back),
        icon("add")
    );
    out += &menu("more-vert", "More", &more);
    out += "</header>";

    let all = server().sync.of(here.me, &format!("article:{id}"))?;
    let place = all.iter().find(|c| c.kind == "place").map(Change::json);
    let all: Vec<Value> = all.iter().filter(|c| c.kind == "mark").map(Change::json).collect();
    let marks = format!(
        " data-doc=\"article:{id}\" data-now=\"{}\" data-color=\"{}\" data-marks=\"{}\" data-place=\"{}\"",
        server().sync.now(here.me)?,
        look.color,
        esc(&Value::from(all).to_string()),
        esc(&json!(place).to_string())
    );
    let mut by = vec![format!("<a href=\"/feeds?get=f_{}\">{}</a>", feed.id, text(feed.title()))];
    by.extend(Some(e.authors().join(", ")).filter(|a| !a.is_empty()).map(|a| text(&a)));
    by.push(format!("<time>{}</time>", ago(&here.site, e.date)));
    add!(
        out,
        "<article{marks} id=\"article\" data-id=\"{id}\" data-star=\"{}\"><h1 dir=\"auto\">{}</h1><p class=\"by\">{}</p>{}\
         <div id=\"text\" dir=\"auto\">{body}</div>",
        e.star,
        esc(&title),
        by.join(" · "),
        web::wrong(trouble),
    );
    let tags: Vec<String> = e
        .tags()
        .iter()
        .take(30)
        .map(|tag| {
            let search = format!("#{}", super::plain(tag).replace(' ', "+"));
            format!("<a href=\"/feeds?{}\">#{}</a>", esc(&util::query([("search", &*search)])), text(tag))
        })
        .collect();
    if !tags.is_empty() {
        add!(out, "<p class=\"tags\">{}</p>", tags.join(" "));
    }
    if let Some(next) = after {
        add!(out, "<p class=\"middle\"><a class=\"button\" href=\"{}\">Next article</a></p>", esc(&to(next)));
    }
    let words = body.split('<').map(|p| p.split_once('>').map_or(p, |p| p.1).split_whitespace().count());
    add!(out, "</article><p id=\"left\" data-words=\"{}\"></p>", words.sum::<usize>());
    for (name, drawing) in [
        ("Highlight", "border-color"),
        ("Note", "edit-note"),
        ("Copy", "copy"),
        ("Lookup", "travel-explore"),
        ("Cancel", "close"),
    ] {
        add!(out, "<template id=\"icon-{name}\">{}</template>", icon(drawing));
    }
    out += &web::keys(&[
        ("n  p", "Next / previous article"),
        ("f", "Full text from the site"),
        ("o", "Open in the browser"),
        ("a", "Star"),
        ("u", "Keep unread and close"),
        ("y", "Copy the link"),
        ("b", "Bookmark this place"),
        ("m", "Bookmarks and highlights"),
        ("h  c", "Highlight / copy the selection"),
        ("+  -", "Text size"),
        ("s", "Reading settings"),
        ("Esc  q", "Close"),
    ]);
    let nonce = util::token(20);
    add!(out, "<style nonce=\"{nonce}\">{}</style>", look.style());
    let class = format!("reading {}", look.class());
    let res = web::page_with(Some(here.me), At::Alone, &title, &out, &class, &FILES);
    Ok(res.with("Content-Security-Policy", policy(&nonce)))
}

/// The article on its own page: the part its feed names, or what looks like it.
fn fetched(here: &Here, feed: &Feed, link: &str) -> Result<String> {
    let web = Web::new(here.app)?;
    let commas = [',', ' '];
    let (path, filter) = (super::plain(&feed.path), feed.attrs.get("path_entries_filter").text());
    super::scrape::text(&web, feed, link, path.trim_matches(commas), filter.trim_matches(commas))
}

/// What came along with an article and is not in its text already.
fn attached(e: &Entry) -> String {
    let mut out = String::new();
    let new = |url: &str| store::web(url) && !e.content.contains(url);
    let first = e.attrs.get("thumbnail").get("url").str();
    if new(first) && !e.content.contains("<img") {
        add!(out, "<p><img src=\"{}\" alt=\"\" loading=\"lazy\"></p>", text(first));
    }
    for media in e.attrs.get("enclosures").items() {
        let get = |name: &str| media.get(name).str();
        let (url, mime, medium) = (get("url"), get("type"), get("medium"));
        if !new(url) || url == first {
            continue;
        }
        let url = text(url);
        let name = Some(get("title")).filter(|t| !t.is_empty()).map(text);
        let plays = ["audio", "video"].into_iter().find(|m| medium == *m || mime.starts_with(m));
        match plays {
            _ if store::is_image(media) => add!(out, "<p><img src=\"{url}\" alt=\"\" loading=\"lazy\"></p>"),
            Some(tag) => add!(
                out,
                "<figure><{tag} src=\"{url}\" controls preload=\"none\"></{tag}>\
                 <figcaption><a href=\"{url}\" download>{}</a></figcaption></figure>",
                name.unwrap_or("Download".into())
            ),
            None => add!(
                out,
                "<p><a href=\"{url}\" download>{}</a></p>",
                name.unwrap_or_else(|| url.rsplit('/').find(|p| !p.is_empty()).unwrap_or("File").to_string())
            ),
        }
    }
    out
}
