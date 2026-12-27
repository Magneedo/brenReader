//! Feeds through Google Reader's interface. The server stays the source
//! of truth; read and star changes made here are queued and sent on the next push.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;

use crate::address;
use crate::book::words;
use crate::db::{self, db, view};
use crate::markup::{self, Chapter, Resolve, plain};
use crate::net::{self, Request};

const READ: &str = "user/-/state/com.google/read";
const STARRED: &str = "user/-/state/com.google/starred";
const READING_LIST: &str = "user/-/state/com.google/reading-list";
/// Read, unstarred articles are dropped this long after publication.
const KEEP_READ: i64 = 30 * 86400;

/// One sync or push at a time.
static BUSY: Mutex<()> = Mutex::new(());
/// One full-text pass at a time, outside `BUSY`.
static FULL_TEXT: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub struct Feed {
    pub id: String,
    pub title: String,
    pub category: String,
    pub site: String,
    pub icon: String,
    pub unread: usize,
}

#[derive(Default)]
pub struct Feeds {
    pub feeds: Vec<Feed>,
    pub unread: usize,
    pub starred: usize,
    /// Changes not yet sent to the server.
    pub pending: usize,
}

/// An article as the list shows it.
#[derive(Clone)]
pub struct Row {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub published: i64,
    pub read: bool,
    pub starred: bool,
    pub feed: String,
    pub feed_title: String,
    pub excerpt: String,
    pub thumb: String,
}

pub struct Article {
    pub row: Row,
    pub url: String,
    pub chapter: Chapter,
    /// Why the full text could not be shown.
    pub error: Option<String>,
    /// Where reading stopped, as the reader saved it.
    pub position: Value,
}

#[derive(Clone, PartialEq, Default, Debug)]
pub enum Scope {
    #[default]
    All,
    Feed(String),
    Category(String),
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Show {
    #[default]
    Unread,
    All,
    Starred,
}

/// What the API's refusals mean to the person signing in or syncing.
fn api_error(e: anyhow::Error, refused: &str) -> anyhow::Error {
    match e.downcast_ref::<net::Refused>() {
        Some(net::Refused(300..=399)) => {
            anyhow::anyhow!("the server redirected the request; enter its final address")
        }
        Some(net::Refused(401 | 403)) => anyhow::anyhow!("{refused}"),
        Some(net::Refused(503)) => {
            anyhow::anyhow!("the server lets no apps in at the moment")
        }
        _ => e,
    }
}

fn account() -> Result<(String, String)> {
    match (db::setting("feeds_url"), db::setting("feeds_auth")) {
        (Some(url), Some(auth)) => Ok((url, auth)),
        _ => bail!("not signed in to a feed server"),
    }
}

fn api_base(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.split("/api/greader.php").next().unwrap_or(url);
    let url = if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    format!("{url}/api/greader.php")
}

pub fn login(url: &str, user: &str, password: &str) -> Result<()> {
    let refused = "wrong user name or API password";
    sign_in(url, user, password, false).map_err(|e| api_error(e, refused))
}

/// The same for a brenReader Server, whose feeds may be the ones that are here
/// already: then the articles and their marks stay.
pub fn login_with(url: &str, user: &str, token: &str) -> Result<()> {
    if account().is_ok() {
        let _ = push();
    }
    sign_in(url, user, token, true)
}

fn sign_in(url: &str, user: &str, password: &str, may_keep: bool) -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let base = api_base(url);
    let request = Request {
        url: &format!("{base}/accounts/ClientLogin"),
        form: Some(net::pairs([("Email", user), ("Passwd", password)])),
        limit: 1 << 20,
        // A 307 or 308 can resend the password to a different server.
        follow: false,
        ..Default::default()
    };
    let (_, body) = net::fetch(&request)?;
    let body = String::from_utf8_lossy(&body);
    let auth = body
        .lines()
        .find_map(|l| l.strip_prefix("Auth="))
        .context("the server did not sign in; is its API enabled?")?;
    let same = db::setting("feeds_url").as_deref() == Some(&base)
        && db::setting("feeds_user").as_deref() == Some(user);
    if !same && !(may_keep && knows_ours(&base, auth)?) {
        logout_locked()?;
    }
    db::set_setting("feeds_url", &base)?;
    db::set_setting("feeds_user", user)?;
    db::set_setting("feeds_auth", auth)
}

/// Whether a server has the articles that are here, with the same numbers.
fn knows_ours(base: &str, auth: &str) -> Result<bool> {
    let ours: HashMap<i64, String> = {
        let view = view();
        let mut stmt = view.prepare("SELECT id, url FROM articles ORDER BY id DESC LIMIT 50")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    if ours.is_empty() {
        return Ok(false);
    }
    let ids: Vec<String> = ours.keys().map(i64::to_string).collect();
    let form = net::pairs(ids.iter().map(|id| ("i", &**id)));
    let list = call_with(base, auth, "stream/items/contents", &[], Some(form))?;
    let list: Value = serde_json::from_slice(&list).context("invalid articles")?;
    let theirs = list["items"].as_array().into_iter().flatten();
    let mut urls = theirs.filter_map(|item| item["canonical"][0]["href"].as_str());
    Ok(urls.any(|url| ours.values().any(|our| !our.is_empty() && our == url)))
}

pub fn logout() -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    logout_locked()
}

fn logout_locked() -> Result<()> {
    let mut db = db();
    let tx = db.transaction()?;
    let prefix: String = tx.query_row(
        "SELECT 'saved-' || lower(hex(randomblob(8))) || '-'",
        [],
        |r| r.get(0),
    )?;
    // Retain annotations with their metadata, isolated from a future account
    // whose article ids may overlap this one's.
    tx.execute("INSERT INTO mark_documents SELECT ?1 || m.doc, coalesce(a.title,'Saved article'), coalesce(a.author,''), coalesce(a.url,'')
        FROM (SELECT DISTINCT doc FROM marks WHERE doc LIKE 'a%') m
        LEFT JOIN articles a ON m.doc = 'a' || a.id", [&prefix])?;
    tx.execute(
        "UPDATE marks SET doc = ? || doc WHERE doc LIKE 'a%'",
        [&prefix],
    )?;
    tx.execute_batch(
        "DELETE FROM settings WHERE key IN ('feeds_url', 'feeds_user', 'feeds_auth', 'feeds_synced');
         DELETE FROM settings WHERE key GLOB 'fulltext:*';
         DELETE FROM search_rows WHERE doc LIKE 'a%';
         DELETE FROM feeds; DELETE FROM articles; DELETE FROM actions;",
    )?;
    Ok(tx.commit()?)
}

const SIGN_IN_AGAIN: &str = "the server refused the sign-in; sign in again in Settings";

/// One API call: a GET with `query`, or a POST when there is a `form`.
fn call(path: &str, query: &[(&str, &str)], form: Option<String>) -> Result<Vec<u8>> {
    let (base, auth) = account()?;
    call_with(&base, &auth, path, query, form)
}

fn call_with(
    base: &str,
    auth: &str,
    path: &str,
    query: &[(&str, &str)],
    form: Option<String>,
) -> Result<Vec<u8>> {
    let mut url = format!("{base}/reader/api/0/{path}");
    if !query.is_empty() {
        url += "?";
        url += &net::pairs(query.iter().copied());
    }
    let request = Request {
        url: &url,
        headers: &[("Authorization", &format!("GoogleLogin auth={auth}"))],
        follow: form.is_none(),
        form,
        limit: 256 << 20,
        ..Default::default()
    };
    match net::fetch(&request) {
        Ok((_, body)) => Ok(body),
        Err(e) => Err(api_error(e, SIGN_IN_AGAIN)),
    }
}

fn post(path: &str, form: &[(&str, &str)]) -> Result<Vec<u8>> {
    call(path, &[], Some(net::pairs(form.iter().copied())))
}

/// Every item id in `stream`, leaving out those tagged `exclude`.
fn ids(stream: &str, exclude: Option<&str>) -> Result<HashSet<i64>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct List<'a> {
        #[serde(borrow)]
        item_refs: Vec<Ref<'a>>,
        continuation: Option<String>,
    }
    #[derive(Deserialize)]
    struct Ref<'a> {
        #[serde(borrow)]
        id: Cow<'a, str>,
    }
    let mut out = HashSet::new();
    let mut continuation = String::new();
    let mut seen = HashSet::new();
    for _ in 0..50 {
        let mut query = vec![("output", "json"), ("s", stream), ("n", "10000")];
        query.extend(exclude.map(|x| ("xt", x)));
        if !continuation.is_empty() {
            query.push(("c", &continuation));
        }
        let body = call("stream/items/ids", &query, None)?;
        // Missing ids are treated as read or unstarred. Never reconcile a partial list.
        let list: List = serde_json::from_slice(&body).context("invalid article list")?;
        for item in list.item_refs {
            out.insert(item.id.parse().context("invalid article id")?);
        }
        match list.continuation {
            None => return Ok(out),
            Some(c) if c.is_empty() => return Ok(out),
            Some(c) if seen.insert(c.clone()) => continuation = c,
            _ => bail!("invalid article list continuation"),
        }
    }
    bail!("too many article pages to sync safely")
}

/// Sends queued changes. Later changes to the same article and tag win.
pub fn push() -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    push_locked()
}

fn push_locked() -> Result<()> {
    let mut last = 0;
    let mut latest: HashMap<(i64, String), bool> = HashMap::new();
    {
        let db = db();
        let mut stmt = db.prepare("SELECT seq, article, tag, set_ FROM actions ORDER BY seq")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            last = r.get(0)?;
            latest.insert((r.get(1)?, r.get(2)?), r.get(3)?);
        }
    }
    if latest.is_empty() {
        return Ok(());
    }
    let mut groups: HashMap<(String, bool), Vec<String>> = HashMap::new();
    for ((article, tag), set) in latest {
        let group = groups.entry((tag, set)).or_default();
        group.push(article.to_string());
    }
    let token = token()?;
    for ((tag, set), articles) in groups {
        for chunk in articles.chunks(200) {
            let mut form = vec![("T", &*token), (if set { "a" } else { "r" }, &*tag)];
            form.extend(chunk.iter().map(|id| ("i", &**id)));
            if post("edit-tag", &form)?.trim_ascii() != b"OK" {
                bail!("the server did not confirm the article changes");
            }
        }
    }
    db().execute("DELETE FROM actions WHERE seq <= ?", [last])?;
    Ok(())
}

/// The value of a tag's attribute, as written (only `&amp;` decoded).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let start = from + found;
        from = start + name.len();
        if !lower[..start].ends_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        let Some(rest) = tag[from..].trim_start().strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => rest[1..].split(quote).next(),
            _ => rest
                .split(|c: char| c.is_ascii_whitespace() || c == '>')
                .next(),
        };
        return value.map(|v| v.replace("&amp;", "&"));
    }
    None
}

/// The first picture in an article worth showing beside it in a list:
/// not inline data and not a one-pixel tracker.
fn first_picture(html: &str, base: &str) -> String {
    let mut rest = html;
    while let Some(at) = rest.find("<img") {
        // A tag cut off by the excerpt's end is left alone.
        let Some(end) = rest[at..].find('>').map(|e| at + e) else {
            break;
        };
        let tag = &rest[at..end];
        rest = &rest[end..];
        let tiny = ["width", "height"].iter().any(|a| {
            attribute(tag, a).is_some_and(|v| v.trim().parse::<f64>().is_ok_and(|n| n < 32.0))
        });
        if let Some(src) = attribute(tag, "src").filter(|_| !tiny)
            && let Some(url) = address::join(base, src.trim())
                .or_else(|| Some(src.trim().to_string()))
                .filter(|u| u.starts_with("http"))
        {
            return url;
        }
    }
    String::new()
}

/// What the list shows of an article: its first words and a picture, from
/// the feed's text or else from the full text fetched from the site.
pub fn list_line(content: &str, full: &str, url: &str) -> (String, String) {
    let mut end = content.len().min(1500);
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    let mut excerpt = words(&plain(&content[..end]));
    if let Some((at, _)) = excerpt.char_indices().nth(200) {
        excerpt.truncate(excerpt[..at].rfind(' ').unwrap_or(at));
        excerpt.push('…');
    }
    let thumb = [content, full]
        .iter()
        .map(|html| first_picture(html, url))
        .find(|u| !u.is_empty());
    (excerpt, thumb.unwrap_or_default())
}

/// Servers with Google Reader's interface send some signs as their wide forms:
/// "＆" in "R＆D". Chinese, Japanese and Korean have wide marks of their own.
fn narrow(name: &str) -> String {
    let own = name.contains(|c| matches!(c, '\u{2e80}'..='\u{ff00}'));
    let sign = |c| match c {
        '＆' | '＜' | '＞' => true,
        '？' | '＼' | '／' | '，' | '；' => !own,
        _ => false,
    };
    // Both forms lie in the same order.
    let all = name.chars().map(|c| match sign(c) {
        true => (c as u32 - 0xfee0) as u8 as char,
        false => c,
    });
    all.collect()
}

/// The server's write token.
fn token() -> Result<String> {
    let token = call("token", &[], None)?;
    Ok(String::from_utf8_lossy(&token).trim().to_string())
}

/// Subscribes to a feed, or to the feed a site's page names, and files it
/// under `category` when one is given. Returns the feed's id.
pub fn subscribe(url: &str, category: &str) -> Result<String> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let url = url.trim();
    if url.is_empty() {
        bail!("enter the address of a feed or a website");
    }
    let url = match url.contains("://") {
        true => url.to_string(),
        false => format!("https://{url}"),
    };
    let token = token()?;
    let answer = post(
        "subscription/quickadd",
        &[("T", &token), ("quickadd", &url)],
    )?;
    let v: Value =
        serde_json::from_slice(&answer).context("the server did not answer as expected")?;
    let Some(stream) = v["streamId"].as_str() else {
        match v["error"].as_str() {
            Some(e) if !e.trim().is_empty() => bail!("{}", e.trim()),
            _ => bail!("no feed found at that address"),
        }
    };
    if !category.trim().is_empty() {
        let label = format!("user/-/label/{}", category.trim());
        let form = [("T", &*token), ("ac", "edit"), ("s", stream), ("a", &label)];
        post("subscription/edit", &form)?;
    }
    Ok(stream.to_string())
}

/// Renames a feed or moves it to another category, on the server and here.
pub fn edit(id: &str, title: &str, category: &str) -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let (title, category) = (title.trim(), category.trim());
    let (token, label) = (token()?, format!("user/-/label/{category}"));
    let mut form = vec![("T", &*token), ("ac", "edit"), ("s", id)];
    if !title.is_empty() {
        form.push(("t", title));
    }
    if !category.is_empty() {
        form.push(("a", &label));
    }
    post("subscription/edit", &form)?;
    let db = db();
    if !title.is_empty() {
        db.execute("UPDATE feeds SET title = ? WHERE id = ?", [title, id])?;
    }
    if !category.is_empty() {
        db.execute("UPDATE feeds SET category = ? WHERE id = ?", [category, id])?;
    }
    Ok(())
}

/// Unsubscribes on the server, which deletes the feed's articles there. Here
/// they go too, except those with highlights or notes.
pub fn unsubscribe(id: &str) -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let form = [("T", &*token()?), ("ac", "unsubscribe"), ("s", id)];
    post("subscription/edit", &form)?;
    let mut db = db();
    let tx = db.transaction()?;
    let gone = "SELECT id FROM articles WHERE feed = ?1 AND NOT EXISTS (SELECT 1 FROM marks WHERE doc = 'a' || articles.id)";
    tx.execute(
        &format!("DELETE FROM search_rows WHERE doc IN (SELECT 'a' || id FROM ({gone}))"),
        [id],
    )?;
    tx.execute(
        &format!("DELETE FROM actions WHERE article IN ({gone})"),
        [id],
    )?;
    tx.execute(&format!("DELETE FROM articles WHERE id IN ({gone})"), [id])?;
    tx.execute("DELETE FROM feeds WHERE id = ?", [id])?;
    Ok(tx.commit()?)
}

#[derive(Deserialize)]
struct Contents<'a> {
    #[serde(borrow)]
    items: Vec<Item<'a>>,
}

#[derive(Deserialize)]
struct Item<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
    title: Option<String>,
    author: Option<String>,
    published: Option<i64>,
    #[serde(borrow)]
    summary: Option<Body<'a>>,
    #[serde(borrow)]
    content: Option<Body<'a>>,
    canonical: Option<Vec<Link>>,
    alternate: Option<Vec<Link>>,
    origin: Option<Origin>,
}

#[derive(Deserialize)]
struct Body<'a> {
    #[serde(borrow, default)]
    content: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Link {
    href: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Origin {
    stream_id: Option<String>,
}

/// An article ready to be stored.
struct Fresh {
    id: i64,
    feed: String,
    title: String,
    author: String,
    url: String,
    published: i64,
    content: String,
    body: String,
    line: (String, String),
}

/// Downloads the articles in `chunk` and prepares them.
fn fetch_articles(chunk: &[i64]) -> Result<Vec<Fresh>> {
    let names: Vec<String> = chunk.iter().map(i64::to_string).collect();
    let form = net::pairs(names.iter().map(|id| ("i", &**id)));
    let answer = call("stream/items/contents", &[("output", "json")], Some(form))?;
    let contents: Contents = serde_json::from_slice(&answer).context("invalid article contents")?;
    let mut requested: HashSet<_> = chunk.iter().copied().collect();
    let items = contents.items.into_iter().map(|item| {
        let hex = item.id.rsplit('/').next().unwrap_or("");
        let id = i64::from_str_radix(hex, 16).context("invalid article content id")?;
        if !requested.remove(&id) {
            bail!("unexpected or duplicate article");
        }
        let content = item.summary.or(item.content);
        let content = content.map_or(String::new(), |c| c.content.into_owned());
        let href = |links: Option<Vec<Link>>| links?.into_iter().next()?.href;
        let url = href(item.canonical).or_else(|| href(item.alternate));
        let url = url.unwrap_or_default();
        Ok(Fresh {
            id,
            feed: item.origin.and_then(|o| o.stream_id).unwrap_or_default(),
            title: narrow(plain(&item.title.unwrap_or_default()).trim()),
            author: narrow(&item.author.unwrap_or_default()),
            published: item.published.unwrap_or(0),
            body: plain(&content),
            line: list_line(&content, "", &url),
            content,
            url,
        })
    });
    items.collect()
}

/// Brings feeds, articles and their states up to date. Returns how many
/// articles are new.
pub fn sync() -> Result<usize> {
    let busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    push_locked()?;
    let list = |a: &'static str, b: Option<&'static str>| move || ids(a, b);
    let (subscriptions, unread, starred) = std::thread::scope(|s| {
        let unread = s.spawn(list(READING_LIST, Some(READ)));
        let starred = s.spawn(list(STARRED, None));
        let subscriptions = call("subscription/list", &[("output", "json")], None);
        let ended = |_| Err(anyhow::anyhow!("the sync stopped"));
        let unread = unread.join().unwrap_or_else(ended);
        (subscriptions, unread, starred.join().unwrap_or_else(ended))
    });
    let (subscriptions, unread, starred) = (subscriptions?, unread?, starred?);
    let subscriptions: Value = serde_json::from_slice(&subscriptions)?;
    let subscriptions = subscriptions["subscriptions"]
        .as_array()
        .context("invalid feed list")?;
    if subscriptions
        .iter()
        .any(|s| s["id"].as_str().is_none_or(str::is_empty))
    {
        bail!("invalid feed id");
    }

    let have: HashMap<i64, (bool, bool)> = {
        let db = db();
        let mut stmt = db.prepare("SELECT id, read, starred FROM articles")?;
        stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?
    };
    let missing: Vec<i64> = unread
        .union(&starred)
        .filter(|id| !have.contains_key(id))
        .copied()
        .collect();
    let added = store(&missing, &unread, &starred)?;
    reconcile(subscriptions, &have, &unread, &starred)?;
    crate::sync::come_home("article:*", &mut vec![])?;
    db::set_setting("feeds_synced", &db::now().to_string())?;
    drop(busy);

    // Feeds set to "always full text": fetch what is new, so it reads offline.
    // Website requests can take minutes; the sync answers first.
    let full_text: bool = db()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key LIKE 'fulltext:%' AND value = '1')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(true);
    if full_text && !FULL_TEXT.swap(true, Ordering::AcqRel) {
        crate::jobs::run(crate::jobs::Kind::Action, || {
            struct Done;
            impl Drop for Done {
                fn drop(&mut self) {
                    FULL_TEXT.store(false, Ordering::Release);
                }
            }
            let _done = Done;
            let _ = fetch_wanted();
        });
    }
    Ok(added)
}

/// Downloads the articles in `missing`, several requests at a time, and
/// writes them as they arrive.
fn store(missing: &[i64], unread: &HashSet<i64>, starred: &HashSet<i64>) -> Result<usize> {
    let chunks: Vec<&[i64]> = missing.chunks(200).collect();
    let next = AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<Fresh>>>(2);
    std::thread::scope(|s| {
        for _ in 0..chunks.len().min(4) {
            let (tx, chunks, next) = (tx.clone(), &chunks, &next);
            s.spawn(move || {
                while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = fetch_articles(chunk);
                    let failed = result.is_err();
                    if tx.send(result).is_err() || failed {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut added = 0;
        for batch in rx {
            let batch = batch?;
            let mut db = db();
            let tx = db.transaction()?;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO articles(id, feed, title, author, url, published, content, read, starred, excerpt, thumb)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )?;
                for a in &batch {
                    insert.execute(params![
                        a.id,
                        a.feed,
                        a.title,
                        a.author,
                        a.url,
                        a.published,
                        a.content,
                        !unread.contains(&a.id),
                        starred.contains(&a.id),
                        a.line.0,
                        a.line.1
                    ])?;
                    db::index(&tx, &format!("a{}", a.id), "", &a.title, &a.body)?;
                }
            }
            tx.commit()?;
            added += batch.len();
        }
        Ok(added)
    })
}

/// Takes over the server's feed list and article states.
fn reconcile(
    subscriptions: &[Value],
    have: &HashMap<i64, (bool, bool)>,
    unread: &HashSet<i64>,
    starred: &HashSet<i64>,
) -> Result<()> {
    let mut db = db();
    let tx = db.transaction()?;
    tx.execute("DELETE FROM feeds", [])?;
    for s in subscriptions {
        tx.execute(
            "INSERT OR REPLACE INTO feeds(id, title, url, site, category, icon) VALUES (?, ?, ?, ?, ?, ?)",
            params![
                s["id"].as_str().unwrap_or(""),
                narrow(plain(s["title"].as_str().unwrap_or("")).trim()),
                s["url"].as_str().unwrap_or(""),
                s["htmlUrl"].as_str().unwrap_or(""),
                s["categories"][0]["label"].as_str().unwrap_or(""),
                s["iconUrl"].as_str().filter(|u| u.starts_with("http")).unwrap_or("")
            ],
        )?;
    }
    let mut update = tx.prepare_cached("UPDATE articles SET read = ?, starred = ? WHERE id = ?")?;
    for (id, (was_read, was_starred)) in have {
        let (read, star) = (!unread.contains(id), starred.contains(id));
        if read != *was_read || star != *was_starred {
            update.execute(params![read, star, id])?;
        }
    }
    drop(update);
    // Changes made during HTTP requests are newer than this snapshot.
    // Keep them visible and queued until a later push acknowledges them.
    apply_pending(&tx)?;
    let cutoff = db::now() - KEEP_READ;
    tx.execute("DELETE FROM search_rows WHERE doc IN (SELECT 'a' || id FROM articles WHERE read AND NOT starred AND published < ? AND NOT EXISTS (SELECT 1 FROM marks WHERE doc = 'a' || articles.id))", [cutoff])?;
    tx.execute("DELETE FROM articles WHERE read AND NOT starred AND published < ? AND NOT EXISTS (SELECT 1 FROM marks WHERE doc = 'a' || articles.id)", [cutoff])?;
    Ok(tx.commit()?)
}

/// Start with the queue, usually empty, instead of visiting every article twice.
fn apply_pending(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    let pending: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM actions)", [], |r| r.get(0))?;
    if !pending {
        return Ok(());
    }
    for (column, tag) in [("read", READ), ("starred", STARRED)] {
        db.prepare_cached(&format!(
            "UPDATE articles SET {column} = set_ FROM actions
             WHERE seq IN (SELECT max(seq) FROM actions WHERE tag = ?1 GROUP BY article)
             AND article = articles.id AND {column} != set_"
        ))?
        .execute([tag])?;
    }
    Ok(())
}

/// Full text for up to 40 new unread articles of "always full text" feeds.
/// A page that fails waits an hour before the next try.
fn fetch_wanted() -> Result<()> {
    let wanted: Vec<(i64, String)> = {
        let db = db();
        let mut stmt = db.prepare(
            "SELECT id, url FROM articles WHERE NOT read AND full IS NULL AND url != '' AND full_retry < ?
             AND feed IN (SELECT substr(key, 10) FROM settings WHERE key LIKE 'fulltext:%' AND value = '1')
             ORDER BY published DESC LIMIT 40",
        )?;
        stmt.query_map([db::now()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, url) in wanted {
        if fetch_full(id, &url).is_err() {
            db().execute(
                "UPDATE articles SET full_retry = ? WHERE id = ? AND url = ?",
                params![db::now() + 3600, id, url],
            )?;
        }
    }
    Ok(())
}

/// Downloads the article's page and keeps its readable part.
fn fetch_full(id: i64, url: &str) -> Result<String> {
    let page = crate::book::decode(&net::get(url)?);
    let content = crate::readable::extract(&page).context("no readable text found")?;
    let thumb = first_picture(&content, url);
    db().execute(
        "UPDATE articles SET full = ?1, full_retry = 0, thumb = iif(thumb = '', ?2, thumb)
         WHERE id = ?3 AND url = ?4",
        params![content, thumb, id, url],
    )?;
    Ok(content)
}

pub fn list() -> Result<Feeds> {
    let view = view();
    let mut unread: HashMap<String, usize> = HashMap::new();
    // From the index alone; left to itself SQLite would visit every article.
    let mut stmt = view.prepare_cached(
        "SELECT feed, count(*) FROM articles INDEXED BY articles_unread WHERE NOT read GROUP BY feed",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        unread.insert(r.get(0)?, r.get::<_, i64>(1)? as usize);
    }
    let mut stmt = view.prepare_cached(
        "SELECT id, title, category, site, icon FROM feeds
         ORDER BY category COLLATE NOCASE, title COLLATE NOCASE",
    )?;
    let feeds = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        Ok(Feed {
            unread: unread.get(&id).copied().unwrap_or(0),
            id,
            title: r.get(1)?,
            category: r.get(2)?,
            site: r.get(3)?,
            icon: r.get(4)?,
        })
    })?;
    let feeds = feeds.collect::<rusqlite::Result<_>>()?;
    let count = |sql: &str| -> rusqlite::Result<usize> {
        let count: i64 = view.prepare_cached(sql)?.query_row([], |r| r.get(0))?;
        Ok(count as usize)
    };
    Ok(Feeds {
        feeds,
        unread: unread.values().sum(),
        starred: count("SELECT count(*) FROM articles WHERE starred")?,
        pending: count("SELECT count(*) FROM actions")?,
    })
}

impl Scope {
    /// The condition on `articles` and its value.
    fn filter(&self) -> (&'static str, Option<&str>) {
        match self {
            Scope::All => ("1", None),
            Scope::Feed(id) => ("a.feed = ?", Some(id)),
            Scope::Category(name) => (
                "a.feed IN (SELECT id FROM feeds WHERE category = ?)",
                Some(name),
            ),
        }
    }
}

/// The condition for the articles of a list, and its values.
fn listed(scope: &Scope, show: Show, q: &str) -> (String, Vec<rusqlite::types::Value>) {
    let (filter, value) = scope.filter();
    let mut filter = filter.to_string();
    let mut values: Vec<rusqlite::types::Value> = vec![];
    values.extend(value.map(|v| v.to_string().into()));
    match show {
        Show::Unread => filter += " AND NOT a.read",
        Show::Starred => filter += " AND a.starred",
        Show::All => {}
    }
    let query = db::fts_query(q);
    if !query.is_empty() {
        filter += " AND a.id IN (SELECT CAST(substr(r.doc, 2) AS INTEGER) FROM search s
                    JOIN search_rows r ON r.id = s.rowid WHERE s.search MATCH ? AND r.doc GLOB 'a*')";
        values.push(query.into());
    }
    (filter, values)
}

/// Up to `limit` articles, newest first, older than `before` (published, id).
pub fn articles(
    scope: &Scope,
    show: Show,
    q: &str,
    before: Option<(i64, i64)>,
    limit: usize,
) -> Result<Vec<Row>> {
    let (mut filter, mut values) = listed(scope, show, q);
    if let Some((published, id)) = before {
        filter += " AND (a.published, a.id) < (?, ?)";
        values.extend([published.into(), id.into()]);
    }
    let view = view();
    let mut stmt = view.prepare_cached(&format!(
        "SELECT a.id, a.title, a.author, a.published, a.read, a.starred, a.feed, coalesce(f.title, ''), a.excerpt, a.thumb
         FROM articles a LEFT JOIN feeds f ON f.id = a.feed WHERE {filter}
         ORDER BY a.published DESC, a.id DESC LIMIT {limit}"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values), row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        title: r.get(1)?,
        author: r.get(2)?,
        published: r.get(3)?,
        read: r.get(4)?,
        starred: r.get(5)?,
        feed: r.get(6)?,
        feed_title: r.get(7)?,
        excerpt: r.get(8)?,
        thumb: r.get(9)?,
    })
}

/// Whether a feed's articles are read with their whole text.
pub fn is_full(feed: &str) -> bool {
    db::setting(&format!("fulltext:{feed}")).as_deref() == Some("1")
}

/// One article as reader blocks. `full` asks for the whole page's text,
/// fetched once and kept.
pub fn article(id: i64, full: bool) -> Result<Article> {
    let (row, url, content, stored) = {
        let view = view();
        let mut stmt = view.prepare_cached(
            "SELECT a.id, a.title, a.author, a.published, a.read, a.starred, a.feed, coalesce(f.title, ''), a.excerpt, a.thumb,
                    a.url, a.content, a.full
             FROM articles a LEFT JOIN feeds f ON f.id = a.feed WHERE a.id = ?",
        )?;
        stmt.query_row([id], |r| Ok((row(r)?, r.get(10)?, r.get(11)?, r.get(12)?)))?
    };
    let (url, content, stored): (String, String, Option<String>) = (url, content, stored);
    let mut error = None;
    let body = match (full, stored) {
        (true, Some(text)) => text,
        (true, None) => fetch_full(id, &url).unwrap_or_else(|e| {
            error = Some(format!("{e:#}"));
            content
        }),
        _ => content,
    };
    let chapter = markup::parse(
        &body,
        &Resolve {
            image: &|src| address::join(&url, src).unwrap_or_else(|| src.to_string()),
            link: &|href| address::join(&url, href).filter(|u| u.starts_with("http")),
        },
    );
    Ok(Article {
        row,
        url,
        chapter,
        error,
        // It may have changed while the text was on its way.
        position: position(&format!("a{id}")),
    })
}

/// Where reading the article 'a34' stopped.
pub fn position(doc: &str) -> Value {
    let sql = "SELECT position FROM articles WHERE id = substr(?1, 2) AND ?1 GLOB 'a*'";
    let place: Option<String> = view().query_row(sql, [doc], |r| r.get(0)).ok().flatten();
    place
        .and_then(|place| serde_json::from_str(&place).ok())
        .unwrap_or_default()
}

/// Keeps where reading stopped; null at the start and once it was read.
pub fn set_position(id: i64, position: &Value) -> Result<()> {
    let position = (!position.is_null()).then(|| position.to_string());
    db().prepare_cached("UPDATE articles SET position = ? WHERE id = ?")?
        .execute(params![position, id])?;
    Ok(())
}

/// Whether the article's full text is already here.
pub fn has_full(id: i64) -> bool {
    let sql = "SELECT full IS NOT NULL FROM articles WHERE id = ?";
    view().query_row(sql, [id], |r| r.get(0)).unwrap_or(false)
}

fn set_tags(
    db: &rusqlite::Connection,
    ids: &[i64],
    read: Option<bool>,
    starred: Option<bool>,
) -> Result<()> {
    let mut set_read = db.prepare_cached("UPDATE articles SET read = ? WHERE id = ?")?;
    let mut set_star = db.prepare_cached("UPDATE articles SET starred = ? WHERE id = ?")?;
    let mut queue =
        db.prepare_cached("INSERT INTO actions(article, tag, set_) VALUES (?, ?, ?)")?;
    for id in ids {
        if let Some(read) = read {
            set_read.execute(params![read, id])?;
            queue.execute(params![id, READ, read])?;
        }
        if let Some(starred) = starred {
            set_star.execute(params![starred, id])?;
            queue.execute(params![id, STARRED, starred])?;
        }
    }
    Ok(())
}

pub fn mark(ids: &[i64], read: Option<bool>, starred: Option<bool>) -> Result<()> {
    let mut db = db();
    let tx = db.transaction()?;
    set_tags(&tx, ids, read, starred)?;
    Ok(tx.commit()?)
}

/// Marks every unread article of a list as read, and returns which ones they
/// were.
pub fn read_all(scope: &Scope, show: Show, q: &str) -> Result<Vec<i64>> {
    let (filter, values) = listed(scope, show, q);
    let mut db = db();
    let tx = db.transaction()?;
    let ids: Vec<i64> = {
        let sql = format!("SELECT a.id FROM articles a WHERE NOT a.read AND {filter}");
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    set_tags(&tx, &ids, Some(true), None)?;
    tx.commit()?;
    Ok(ids)
}

#[test]
fn newest_pending_change_wins_per_article_and_tag() -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE articles(id INTEGER PRIMARY KEY, read INTEGER, starred INTEGER);
         CREATE TABLE actions(seq INTEGER PRIMARY KEY, article INTEGER, tag TEXT, set_ INTEGER);
         INSERT INTO articles VALUES (1,0,1),(2,1,0),(3,0,0);",
    )?;
    let before = db.total_changes();
    apply_pending(&db)?;
    assert_eq!(db.total_changes(), before);
    db.execute(
        "INSERT INTO actions(article,tag,set_) VALUES (1,?1,0),(2,?2,1),(1,?1,1),(1,?2,0),(99,?1,1)",
        [READ, STARRED],
    )?;
    apply_pending(&db)?;
    let rows = db
        .prepare("SELECT read, starred FROM articles ORDER BY id")?
        .query_map([], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i32>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(rows, [(1, 0), (1, 1), (0, 0)]);
    assert_eq!(
        db.query_row("SELECT count(*) FROM actions", [], |r| r.get::<_, i32>(0))?,
        5
    );
    Ok(())
}

#[test]
fn signs_get_their_usual_form() {
    assert_eq!(narrow("R＆D ＜3： why？ a／b"), "R&D <3： why? a/b");
    assert_eq!(narrow("何故？ A＆B，"), "何故？ A&B，");
}
