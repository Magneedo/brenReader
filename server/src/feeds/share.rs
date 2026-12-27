//! Lists of articles and feeds for other programs: JSON and OPML.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use rusqlite::Connection;

use super::conf::Val;
use super::greader::item;
use super::store::{self, Category, Entry, Feed};
use super::{User, plain};
use crate::http::Res;
use crate::{add, time};

/// Articles that are read from the database and sent in one go.
const BATCH: usize = 50;

/// Feeds by number, with the names of their categories.
pub type Shelf = HashMap<i64, (Feed, String)>;

pub fn shelf(db: &Connection) -> Result<Shelf> {
    let all = store::tree(db)?.into_iter();
    Ok(all.flat_map(|c| c.feeds.into_iter().map(move |f| (f.id, (f, c.name.clone())))).collect())
}

/// Sends articles in batches: nothing waits for a slow visitor, and nothing big
/// is ever in memory. `each` writes one and learns whether it is the first.
pub fn stream(
    user: Arc<User>,
    mime: &'static str,
    ids: Vec<i64>,
    head: String,
    tail: String,
    each: impl Fn(&mut String, bool, &Entry, &Feed, &str) + Send + 'static,
) -> Result<Res> {
    let shelf = shelf(&user.db())?;
    let write = move |to: &mut dyn std::io::Write| {
        let (mut out, mut first) = (head, true);
        for ids in ids.chunks(BATCH) {
            let entries = store::entries(&user.db(), ids, "content").map_err(std::io::Error::other)?;
            for entry in &entries {
                if let Some((feed, category)) = shelf.get(&entry.feed) {
                    each(&mut out, first, entry, feed, category);
                    first = false;
                }
            }
            to.write_all(out.as_bytes())?;
            out.clear();
        }
        out.push_str(&tail);
        to.write_all(out.as_bytes())
    };
    Ok(Res::stream(mime, Box::new(write)))
}

/// A stored text for XML, which allows fewer letters than HTML.
fn xml(stored: &str) -> String {
    super::escape(&plain(stored)).replace(|c: char| !fit(c), "\u{fffd}")
}

fn fit(c: char) -> bool {
    !matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')
}

/// Articles as another reader can import them. `kind` says where they are from:
/// "starred" or "feed/4".
pub fn json(user: Arc<User>, ids: Vec<i64>, kind: &str, title: &str) -> Result<Res> {
    let id = format!("user/{}/state/com.google/{kind}", user.name);
    let head =
        Val::from([("id", id.into()), ("title", title.into()), ("author", (&*user.name).into())]).json();
    let head = format!("{},\"items\":[\n", &head[..head.len() - 1]);
    let each = move |out: &mut String, first: bool, e: &Entry, feed: &Feed, category: &str| {
        out.push_str(if first { "" } else { ",\n" });
        item(out, e, feed, category, true);
    };
    stream(user, "application/json; charset=utf-8", ids, head, "\n]}\n".into(), each)
}

// -------------------------------------------------------------------- OPML

/// The names of feed kinds in OPML files.
pub const KINDS: [(i64, &str); 6] = [
    (0, "rss"),
    (10, "HTML+XPath"),
    (15, "XML+XPath"),
    (25, "JSONFeed"),
    (30, "JSON+DotNotation"),
    (35, "HTML+XPath+JSON+DotNotation"),
];
pub const PRIORITIES: [(i64, &str); 5] = [
    (store::IMPORTANT, "important"),
    (store::MAIN, "main"),
    (store::CATEGORY, "category"),
    (store::ALONE, "feed"),
    (store::HIDDEN, "hidden"),
];
/// Where scraping settings are kept, and which ones go into files.
pub const FIELDS: [&str; 10] = [
    "item",
    "itemTitle",
    "itemContent",
    "itemUri",
    "itemAuthor",
    "itemTimestamp",
    "itemTimeFormat",
    "itemThumbnail",
    "itemCategories",
    "itemUid",
];
/// Fetch options that go into files: curl's names and numbers.
pub const CURL: [(&str, &str); 10] = [
    ("COOKIE", "10022"),
    ("COOKIEFILE", "10031"),
    ("FOLLOWLOCATION", "52"),
    ("MAXREDIRS", "68"),
    ("POST", "47"),
    ("POSTFIELDS", "10015"),
    ("PROXY", "10004"),
    ("PROXYTYPE", "101"),
    ("USERAGENT", "10018"),
    ("HTTPHEADER", "10023"),
];

/// Searches that make an action happen, one per line.
pub fn filters(attrs: &Val, action: &str) -> String {
    let all = attrs.get("filters").items();
    let some = all.filter(|f| f.get("actions").items().any(|a| a.str() == action));
    some.map(|f| f.get("search").str()).collect::<Vec<_>>().join("\n")
}

fn outline(out: &mut String, feed: &Feed) {
    let name = |list: &[(i64, &'static str)], n: i64| list.iter().find(|p| p.0 == n).map_or("", |p| p.1);
    let kind = Some(name(&KINDS, feed.kind)).filter(|k| !k.is_empty()).unwrap_or("rss");
    let get = |name: &str| feed.attrs.get(name).str().to_string();
    let mut all: Vec<(String, String)> = vec![
        ("text".into(), plain(feed.title())),
        ("type".into(), kind.into()),
        ("xmlUrl".into(), plain(&feed.url)),
        ("htmlUrl".into(), plain(&feed.site)),
        ("description".into(), plain(&feed.about)),
    ];
    let mut own = |name: &str, value: String| all.push((format!("b:{name}"), value));
    if feed.priority != store::MAIN {
        own("priority", name(&PRIORITIES, feed.priority).into());
    }
    let criterion = get("unicityCriteria");
    own("unicityCriteria", if criterion == "id" { String::new() } else { criterion });
    if feed.attrs.get("unicityCriteriaForced").bool() == Some(true) {
        own("unicityCriteriaForced", "true".into());
    }
    if feed.ttl != 0 {
        own("ttl", feed.ttl.to_string());
    }
    let (source, start) =
        if matches!(feed.kind, 30 | 35) { ("json_dotnotation", "json") } else { ("xpath", "xPath") };
    if matches!(feed.kind, 10 | 15 | 30 | 35) {
        for field in FIELDS {
            let value = feed.attrs.get(source).get(field).text();
            own(&format!("{start}{}{}", field[..1].to_uppercase(), &field[1..]), value);
        }
    }
    if feed.kind == 35 {
        own("xPathToJson", get("xPathToJson"));
    }
    own("filtersActionRead", filters(&feed.attrs, "read"));
    own("cssFullContent", plain(&feed.path));
    let conditions: Vec<&str> = feed.attrs.get("path_entries_conditions").items().map(Val::str).collect();
    own("cssFullContentConditions", conditions.join("\n").trim().into());
    own("cssContentFilter", get("path_entries_filter"));
    for (name, number) in CURL {
        let value = feed.attrs.get("curl_params").get(number);
        let lines: Vec<&str> = value.items().map(Val::str).collect();
        let text = match value {
            Val::Bool(b) => b.to_string(),
            Val::Map(_) => lines.join("\n"),
            value => value.text(),
        };
        own(&format!("CURLOPT_{name}"), text);
    }
    out.push_str("<outline");
    for (name, value) in all.iter().filter(|a| !a.1.is_empty()) {
        // Line breaks in an attribute turn into spaces unless they are written like this.
        add!(out, " {name}=\"{}\"", xml(&super::escape(value)).replace('\n', "&#10;"));
    }
    out.push_str("/>\n");
}

/// A list of feeds that other readers can import, with how to fetch them, keys
/// in addresses too: only for the owner.
pub fn opml(title: &str, tree: &[Category]) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml xmlns:b=\"https://github.com/Magneedo/brenReader\" version=\"2.0\">\n\
         <head>\n<title>{}</title>\n<dateCreated>{}</dateCreated>\n</head>\n<body>\n",
        xml(title),
        time::mail(time::now(), 0)
    );
    for category in tree {
        add!(out, "<outline text=\"{}\"", xml(&category.name));
        if category.kind == 2 {
            add!(out, " b:opmlUrl=\"{}\"", xml(&super::escape(category.attrs.get("opml_url").str())));
        }
        out.push_str(">\n");
        category.feeds.iter().for_each(|f| outline(&mut out, f));
        out.push_str("</outline>\n");
    }
    out.push_str("</body>\n</opml>\n");
    out
}
