//! The book server, through its OPDS catalog: the whole catalog is copied
//! into the books table so the library lists and searches offline.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};

use crate::address;
use crate::book::words;
use crate::db::{self, db};
use crate::dom::{self, Dom};
use crate::net::{self, Request};

/// Catalog feeds fetched per sync at most.
const MAX_FEEDS: usize = 400;
/// brenReader Server's link to a list of every book. Only that link says that
/// going on is safe while books come and go; any other catalog is walked.
const ALL: &str = "urn:brenreader:books-by-id";

/// Formats in the order we prefer to download them, by media type.
const FORMATS: &[(&str, &str)] = &[
    ("application/epub+zip", "epub"),
    ("application/x-mobi8-ebook", "azw3"),
    ("application/vnd.amazon.ebook", "azw3"),
    ("application/x-mobipocket-ebook", "mobi"),
    ("application/x-fictionbook+xml", "fb2"),
    ("text/fb2+xml", "fb2"),
    ("application/pdf", "pdf"),
    ("application/vnd.comicbook+zip", "cbz"),
    ("application/x-cbz", "cbz"),
    ("application/vnd.comicbook-rar", "cbr"),
    ("application/x-cbr", "cbr"),
    ("application/x-cb7", "cb7"),
    ("application/oxps", "xps"),
    ("application/vnd.ms-xpsdocument", "xps"),
    ("text/markdown", "md"),
    ("text/html", "html"),
    ("text/plain", "txt"),
];

/// Bytes received and expected for each running download.
static PROGRESS: Mutex<Option<HashMap<i64, (u64, u64)>>> = Mutex::new(None);

fn complete(typed: &str) -> String {
    match typed.contains("://") {
        true => typed.trim().to_string(),
        false => format!("https://{}", typed.trim()),
    }
}

/// The sign-in for `url`, only when it is on the catalog's own server.
fn authorization(url: &str) -> Option<String> {
    // Read one snapshot even if Settings changes accounts during a download.
    let (server, user, password): (String, String, String) = db::view().query_row(
        "SELECT url.value, user.value, password.value FROM settings url, settings user, settings password
         WHERE url.key='opds_url' AND user.key='opds_user' AND password.key='opds_password'",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).ok()?;
    if user.is_empty() || address::origin(url)? != address::origin(&complete(&server))? {
        return None;
    }
    Some(format!(
        "Basic {}",
        base64(format!("{user}:{password}").as_bytes())
    ))
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let bits = (0..3).fold(0, |n, i| n << 8 | *part.get(i).unwrap_or(&0) as usize);
        for i in 0..4 {
            out.push(match i <= part.len() {
                true => LETTERS[bits >> (18 - 6 * i) & 63] as char,
                false => '=',
            });
        }
    }
    out
}

/// Catalog pages and pictures use the same origin-scoped sign-in as downloads.
pub fn get(url: &str) -> Result<(net::Answer, Vec<u8>)> {
    let sign_in = authorization(url);
    let headers: Vec<_> = sign_in.iter().map(|a| ("Authorization", &**a)).collect();
    let request = Request {
        url,
        headers: &headers,
        limit: 64 << 20,
        follow: true,
        ..Default::default()
    };
    net::fetch(&request)
}

struct Entry {
    id: String,
    title: String,
    author: String,
    description: String,
    series: String,
    cover: String,
    /// When the server got it, as it writes that; or nothing.
    added: String,
    /// Downloadable files: (media type, address).
    files: Vec<(String, String)>,
}

/// One catalog feed: its books, the feeds it leads to, and the list of every
/// book if the server has one.
type Page = (Vec<Entry>, Vec<String>, Option<String>);

fn parse(base: &str, text: &str) -> Result<Page> {
    let doc = &dom::complete_xml(text).context("incomplete catalog page")?;
    let root = doc.child(0, "feed").context("not an OPDS catalog")?;
    let named = |top: u32, name: &'static str| {
        let children = doc.children(top);
        children.filter(move |&n| doc.name(n) == name)
    };
    let is_feed = |kind: &str| kind.contains("atom+xml") && !kind.contains("type=entry");
    let (mut entries, mut feeds, mut all) = (vec![], vec![], None);
    for link in named(root, "link") {
        if doc.attr(link, "rel") == Some("next") {
            let next = doc
                .attr(link, "href")
                .filter(|h| !h.trim().is_empty())
                .and_then(|h| address::join(base, h))
                .context("invalid next catalog page")?;
            feeds.push(next);
        } else if doc.attr(link, "rel") == Some(ALL) {
            all = doc.attr(link, "href").and_then(|h| address::join(base, h));
        }
    }
    for entry in named(root, "entry") {
        let (mut files, mut cover, mut thumbnail) = (vec![], String::new(), String::new());
        for link in named(entry, "link") {
            let Some(href) = doc.attr(link, "href").and_then(|h| address::join(base, h)) else {
                continue;
            };
            let attr = |name| doc.attr(link, name).unwrap_or("");
            let (rel, kind) = (attr("rel"), attr("type"));
            if rel.starts_with("http://opds-spec.org/acquisition") {
                // brenReader Server also offers Kobo's EPUB variant under the same type.
                let kind = match attr("title") {
                    "KEPUB" => "application/kepub+zip",
                    _ => kind,
                };
                files.push((kind.to_string(), href));
            } else if rel == "http://opds-spec.org/image" {
                cover = href;
            } else if rel == "http://opds-spec.org/image/thumbnail" {
                thumbnail = href;
            } else if is_feed(kind)
                && !matches!(rel, "self" | "start" | "up" | "search" | "alternate")
            {
                feeds.push(href);
            }
        }
        if files.is_empty() {
            continue;
        }
        let first = |name| named(entry, name).next().map(|n| spaced(doc, n));
        let body = first("content").or(first("summary")).unwrap_or_default();
        // brenReader Server writes the series as a "SERIES: name [n]" line of the description.
        let (mut series, mut description) = (String::new(), vec![]);
        for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
            match line.strip_prefix("SERIES:") {
                Some(s) => series = s.trim().to_string(),
                None if line.starts_with("TAGS:") || line.starts_with("RATING:") => {}
                None => description.push(line),
            }
        }
        let id = first("id").unwrap_or_default().trim().to_string();
        let authors = named(entry, "author").map(|a| words(&spaced(doc, a)));
        entries.push(Entry {
            id: if id.is_empty() {
                files[0].1.clone()
            } else {
                id
            },
            title: words(&first("title").unwrap_or_default()),
            author: authors
                .filter(|a| !a.is_empty())
                .collect::<Vec<_>>()
                .join(", "),
            description: description.join("\n"),
            series,
            added: first("available").unwrap_or_default().trim().to_string(),
            cover: if cover.is_empty() { thumbnail } else { cover },
            files,
        });
    }
    Ok((entries, feeds, all))
}

/// A node's text, with a space where elements meet.
fn spaced(doc: &Dom, top: u32) -> String {
    let texts = doc.descendants(top).map(|n| &*doc.node(n).text);
    let texts: Vec<&str> = texts.filter(|t| !t.is_empty()).collect();
    texts.join(" ")
}

/// Reads the list of every book, or else follows all feeds from the root.
/// Returns the books, and whether feeds were left out.
fn walk(
    root: String,
    mut page: Page,
    read: impl Fn(&str) -> Result<Page>,
) -> Result<(HashMap<String, Entry>, bool)> {
    let all = page.2.take();
    if let Some(all) = &all {
        page = read(all)?;
    }
    let whole = all.is_some();
    let mut seen_feeds = HashSet::from([all.unwrap_or(root)]);
    let mut queue = VecDeque::new();
    let mut books = HashMap::new();
    let mut partial = false;
    loop {
        let (entries, feeds, _) = page;
        for entry in entries {
            books.entry(entry.id.clone()).or_insert(entry);
        }
        for feed in feeds {
            if seen_feeds.contains(&feed) {
                // Every part goes on after the last one, or the end is missing.
                if whole {
                    bail!("the list of books leads back to itself");
                }
            } else if seen_feeds.len() < MAX_FEEDS {
                seen_feeds.insert(feed.clone());
                queue.push_back(feed);
            } else {
                partial = true;
            }
        }
        let Some(url) = queue.pop_front() else { break };
        page = read(&url)?;
    }
    Ok((books, partial))
}

/// One catalog sync at a time: each prunes the books its own walk missed.
static SYNC: Mutex<()> = Mutex::new(());

/// Mirrors every book of the catalog into the table. Returns their number; if
/// some did not come, those that did are kept, none is removed, and it fails.
pub fn sync() -> Result<usize> {
    save_and_sync(&[])
}

pub fn save_and_sync(settings: &[(&str, String)]) -> Result<usize> {
    let _sync = SYNC.lock().unwrap_or_else(|e| e.into_inner());
    if !settings.is_empty() {
        let mut db = db();
        let tx = db.transaction()?;
        for (key, value) in settings {
            tx.execute(
                "INSERT OR REPLACE INTO settings VALUES (?, ?)",
                [*key, value],
            )?;
        }
        tx.commit()?;
    }
    let root = db::setting("opds_url")
        .filter(|u| !u.trim().is_empty())
        .context("no book server set")?;
    let root = complete(&root);
    // People type the site's address; the catalog is usually at /opds.
    let read = |url: &str| {
        let (answer, body) = get(url)?;
        parse(&answer.url, &crate::book::decode(&body))
    };
    let (root, first) = match read(&root) {
        Ok(page) => (root, page),
        Err(e) => {
            let guess = format!("{}/opds", root.trim_end_matches('/'));
            let page = read(&guess).map_err(|_| e)?;
            (guess, page)
        }
    };
    let (books, partial) = walk(root, first, read)?;
    let entries: Vec<_> = books.values().collect();
    for batch in entries.chunks(200) {
        let mut db = db();
        let tx = db.transaction()?;
        // An upsert consumes an autoincrement id even for an unchanged row.
        for book in batch {
            let links = serde_json::to_string(&book.files)?;
            let fields = params![
                book.id,
                book.title,
                book.author,
                book.description,
                book.series,
                links,
                book.cover,
                book.added
            ];
            let found: Option<(i64, bool)> = tx
                .prepare_cached(
                    "SELECT id, (title,author,description,series,links,cover,added)
                        = (?2,?3,?4,?5,?6,?7,coalesce(CAST(strftime('%s', ?8) AS INTEGER), added))
                 FROM books WHERE remote = ?1",
                )?
                .query_row(fields, |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let id = match found {
                Some((_, true)) => continue,
                Some((id, false)) => {
                    tx.prepare_cached(
                        "UPDATE books SET title = ?2, author = ?3, description = ?4, series = ?5, links = ?6, cover = ?7,
                            added = coalesce(CAST(strftime('%s', ?8) AS INTEGER), added)
                         WHERE remote = ?1",
                    )?.execute(fields)?;
                    id
                }
                None => {
                    tx.prepare_cached(
                        "INSERT INTO books(remote, title, author, description, series, links, cover, added)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                            CAST(coalesce(strftime('%s', ?8), strftime('%s', 'now')) AS INTEGER))",
                    )?.insert(fields)?
                }
            };
            db::index(
                &tx,
                &format!("b{id}"),
                "",
                &book.title,
                &format!("{} {} {}", book.author, book.series, book.description),
            )?;
        }
        tx.commit()?;
        drop(db);
        std::thread::yield_now();
    }
    if !partial {
        let mut db = db();
        let tx = db.transaction()?;
        // Books gone from the server stay only if they were downloaded.
        let gone: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, remote FROM books WHERE remote IS NOT NULL AND path IS NULL",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut removed = vec![];
        for (id, _) in gone
            .iter()
            .filter(|(_, remote)| !books.contains_key(remote))
        {
            // Highlights stay, with the title for export; ids are never reused.
            tx.execute(
                "INSERT OR REPLACE INTO mark_documents SELECT 'b' || id, title, author, '' FROM books
                 WHERE id = ?1 AND EXISTS (SELECT 1 FROM marks WHERE doc = 'b' || ?1)",
                [id],
            )?;
            tx.execute("DELETE FROM books WHERE id = ?", [id])?;
            tx.execute("DELETE FROM search_rows WHERE doc = ?", [format!("b{id}")])?;
            removed.push(*id);
        }
        tx.commit()?;
        drop(db);
        for id in removed {
            let _ = std::fs::remove_file(crate::library::cover_path(id)?);
        }
    }
    // Another device may have read what only came now.
    crate::sync::come_home("book:*", &mut vec![])?;
    if partial {
        bail!("the catalog is too large, only {} books came", books.len());
    }
    Ok(books.len())
}

/// The extension we would save a media type as, and how much we prefer it.
fn format(kind: &str) -> Option<(usize, &'static str)> {
    let kind = kind.split(';').next().unwrap_or("").trim();
    FORMATS
        .iter()
        .position(|(mime, _)| *mime == kind)
        .map(|i| (i, FORMATS[i].1))
}

/// Downloads the best available file of a catalog book; returns when it is saved.
pub fn download(id: i64) -> Result<()> {
    let (links, remote): (String, Option<String>) =
        db().query_row("SELECT links, remote FROM books WHERE id = ?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let files: Vec<(String, String)> = serde_json::from_str(&links)?;
    let (_, extension, url) = files
        .iter()
        .filter_map(|(kind, url)| format(kind).map(|(rank, ext)| (rank, ext, url)))
        .min()
        .context("the server offers no format this app reads")?;
    #[cfg(feature = "kobo")]
    let url = &fitted(url, extension);
    let dir = db::data_dir().join("books");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.{extension}"));
    sweep_parts(&dir);
    // Each attempt (in this or another app process) owns its own file and
    // publishes it whole with one rename.
    static ATTEMPT: AtomicU64 = AtomicU64::new(0);
    let part = dir.join(format!(
        ".{id}.{}.{}.part",
        std::process::id(),
        ATTEMPT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let mut file = std::fs::File::create_new(&part)?;
        let sign_in = authorization(url);
        let headers: Vec<_> = sign_in.iter().map(|a| ("Authorization", &**a)).collect();
        let got = AtomicU64::new(0);
        let request = Request {
            url,
            headers: &headers,
            limit: 4 << 30,
            follow: true,
            progress: Some(&|now, total| {
                got.store(now, Ordering::Relaxed);
                let mut all = PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
                all.get_or_insert_default().insert(id, (now, total));
                drop(all);
                crate::jobs::wake();
            }),
            ..Default::default()
        };
        let answer = net::send(&request, &mut |part| Ok(file.write_all(part)?))?;
        if !(200..300).contains(&answer.status) {
            return Err(net::Refused(answer.status).into());
        }
        if got.into_inner() == 0 {
            bail!("the download was cut short");
        }
        file.sync_all()?;
        Ok(())
    })();
    PROGRESS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .remove(&id);
    // Publish under the database lock, and only if the row is still the
    // catalog entry this download started for (a sync may have pruned it).
    let published = result.and_then(|()| {
        let db = db();
        let same = db
            .query_row(
                "SELECT 1 FROM books WHERE id = ? AND remote IS ?",
                params![id, remote],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !same {
            bail!("the book left the catalog during the download");
        }
        std::fs::rename(&part, &path)?;
        db.execute(
            "UPDATE books SET path = ? WHERE id = ?",
            params![db::to_stored(&path), id],
        )?;
        Ok(())
    });
    if let Err(e) = published {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    Ok(())
}

/// A brenReader Server makes the pages of comics as large as this screen.
#[cfg(feature = "kobo")]
fn fitted(url: &str, extension: &str) -> String {
    let server = db::setting("sync_url").and_then(|s| address::origin(&s));
    let ours = server.is_some() && server == address::origin(url);
    match matches!(extension, "cbz" | "cbr") && ours && !url.contains('?') {
        true => format!("{url}?fit=1264x1680"),
        false => url.into(),
    }
}

/// Removes download files a crashed attempt left behind (older than a day).
fn sweep_parts(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 86400);
        if old && e.file_name().to_string_lossy().ends_with(".part") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Bytes received and expected of a running download.
pub fn progress(id: i64) -> Option<(u64, u64)> {
    let all = PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
    all.as_ref()?.get(&id).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_catalog_cannot_prune_books() {
        let url = "https://example.org/opds";
        for xml in ["<feed>", "<feed><entry></feed>", "<feed></feed"] {
            assert!(parse(url, xml).is_err());
        }
        assert!(parse(url, "<atom:feed></atom:feed>").is_ok());
    }

    /// Walks made-up feeds (address, links, books). Returns the ids that came,
    /// whether feeds were left out, and what was read.
    fn walked(feeds: &[(&str, &str, &[&str])]) -> (Result<(Vec<String>, bool)>, Vec<String>) {
        let read = std::cell::RefCell::new(vec![]);
        let page = |url: &str| {
            read.borrow_mut().push(url.to_string());
            let feed = feeds.iter().find(|f| url == format!("http://x{}", f.0));
            let (_, links, books) = feed.context("no such feed")?;
            let books: String = books
                .iter()
                .map(|b| {
                    let file = "http://opds-spec.org/acquisition";
                    format!("<entry><id>{b}</id><link rel=\"{file}\" href=\"/{b}\"/></entry>")
                })
                .collect();
            parse(url, &format!("<feed>{links}{books}</feed>"))
        };
        let root = "http://x/opds".to_string();
        let result = page(&root).and_then(|first| walk(root, first, page));
        let result = result.map(|(books, partial)| {
            let mut ids: Vec<_> = books.into_keys().collect();
            ids.sort();
            (ids, partial)
        });
        (result, read.into_inner())
    }

    const ROOT: &str = r#"<link rel="urn:brenreader:books-by-id" href="/all"/>
        <entry><link href="/new" type="application/atom+xml"/></entry>"#;

    #[test]
    fn list_of_all_books_replaces_the_walk() {
        let (result, read) = walked(&[
            ("/opds", ROOT, &[]),
            (
                "/all",
                r#"<link rel="next" href="/all?after=2"/>"#,
                &["a", "b"],
            ),
            ("/all?after=2", "", &["c"]),
        ]);
        assert_eq!(
            result.unwrap(),
            (["a", "b", "c"].map(String::from).to_vec(), false)
        );
        assert_eq!(
            read,
            ["http://x/opds", "http://x/all", "http://x/all?after=2"]
        );
    }

    #[test]
    fn broken_list_of_all_books_is_an_error() {
        // A part is missing, and a list that never ends.
        let next = r#"<link rel="next" href="/all?after=2"/>"#;
        let (result, _) = walked(&[("/opds", ROOT, &[]), ("/all", next, &["a"])]);
        assert!(result.is_err());
        let again = r#"<link rel="next" href="/all"/>"#;
        let (result, _) = walked(&[("/opds", ROOT, &[]), ("/all", again, &["a"])]);
        assert!(result.is_err());
    }

    #[test]
    fn other_catalogs_are_walked() {
        // The standard's own link promises no order that is safe to page by.
        let root = r#"<link rel="http://opds-spec.org/crawlable" href="/all"/>
            <entry><link href="/new" type="application/atom+xml"/></entry>"#;
        let back = r#"<link rel="next" href="/new"/>"#;
        let (result, read) = walked(&[("/opds", root, &["a"]), ("/new", back, &["a", "b"])]);
        assert_eq!(
            result.unwrap(),
            (["a", "b"].map(String::from).to_vec(), false)
        );
        assert_eq!(read, ["http://x/opds", "http://x/new"]);

        let links: String = (0..MAX_FEEDS)
            .map(|i| format!(r#"<entry><link href="/{i}" type="application/atom+xml"/></entry>"#))
            .collect();
        let feeds: Vec<_> = (0..MAX_FEEDS).map(|i| format!("/{i}")).collect();
        let mut feeds: Vec<(&str, &str, &[&str])> =
            feeds.iter().map(|f| (&**f, "", &["a"][..])).collect();
        feeds.push(("/opds", &links, &[]));
        let (result, read) = walked(&feeds);
        assert_eq!(result.unwrap(), (vec!["a".to_string()], true));
        assert_eq!(read.len(), MAX_FEEDS);
    }

    #[test]
    fn parses_a_catalog() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <link rel="start" href="/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>
  <link rel="next" href="/opds/new?offset=60" type="application/atom+xml;profile=opds-catalog"/>
  <entry><title>Recently added</title><link href="/opds/new" type="application/atom+xml;profile=opds-catalog"/><id>/opds/new</id></entry>
  <entry><title>Chapterhouse:  Dune</title><id>urn:uuid:6fe5</id><author><name>Frank Herbert</name></author>
    <dcterms:available xmlns:dcterms="http://purl.org/dc/terms/">2026-01-02T03:04:05+00:00</dcterms:available>
    <content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml">
    SERIES: Dune [6]<br/>
    <p>The last one.</p></div></content>
    <link type="image/jpeg" href="/opds/cover/24" rel="http://opds-spec.org/image"/>
    <link rel="http://opds-spec.org/acquisition" href="/opds/download/24/kepub/" title="KEPUB" type="application/epub+zip"/>
    <link rel="http://opds-spec.org/acquisition" href="/opds/download/24/epub/" title="EPUB" type="application/epub+zip"/>
  </entry></feed>"#;
        let (entries, feeds, all) = parse("https://books.example/opds", feed).unwrap();
        assert_eq!(all, None);
        assert_eq!(
            feeds,
            [
                "https://books.example/opds/new?offset=60",
                "https://books.example/opds/new"
            ]
        );
        let e = &entries[0];
        assert_eq!(
            (
                e.title.as_str(),
                e.author.as_str(),
                e.series.as_str(),
                e.description.as_str()
            ),
            (
                "Chapterhouse: Dune",
                "Frank Herbert",
                "Dune [6]",
                "The last one."
            )
        );
        assert_eq!(e.cover, "https://books.example/opds/cover/24");
        assert_eq!(e.added, "2026-01-02T03:04:05+00:00");
        let best = e
            .files
            .iter()
            .filter_map(|(k, u)| format(k).map(|(r, x)| (r, x, u)))
            .min()
            .unwrap();
        assert_eq!(
            (best.1, best.2.as_str()),
            ("epub", "https://books.example/opds/download/24/epub/")
        );
    }
}
