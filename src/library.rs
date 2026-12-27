//! The library: books from the catalog and local files, opening them in the
//! right engine, reading positions, and highlights, notes and bookmarks.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::book::{self, Book};
use crate::comic::{self, Comic};
use crate::db::{self, db, view};
use crate::{jobs, net, pages, sync};

/// A book as the library shows it.
#[derive(Clone)]
pub struct Row {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub series: String,
    pub description: String,
    /// The file's format; empty until it is downloaded.
    pub format: String,
    /// From the catalog, so its file can be downloaded again.
    pub remote: bool,
    pub progress: f64,
    pub opened: i64,
    pub finished: bool,
    pub favorite: bool,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Show {
    #[default]
    All,
    Reading,
    Offline,
    Finished,
    Favorites,
    Unread,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Sort {
    #[default]
    Recent,
    Added,
    Title,
    Author,
    Series,
}

fn is_comic(path: &Path) -> bool {
    path.is_dir()
        || matches!(
            book::extension(path).as_str(),
            "cbz" | "cbr" | "cb7" | "cbt" | "zip" | "rar" | "7z" | "tar"
        )
}

pub(crate) fn cover_path(id: i64) -> Result<PathBuf> {
    let dir = db::data_dir().join("covers");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(id.to_string()))
}

const COLUMNS: &str = "id, title, author, series, description, path, remote IS NOT NULL, progress,
    opened, finished, favorite";

/// Not a local book whose file is gone from the Kobo's drive: see [`take_in`].
const HERE: &str = "(path IS NOT NULL OR remote IS NOT NULL)";

const REPLACED: &str = "a computer put another file in its place";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let path: Option<String> = r.get(5)?;
    Ok(Row {
        id: r.get(0)?,
        title: r.get(1)?,
        author: r.get(2)?,
        series: r.get(3)?,
        description: r.get(4)?,
        format: path.map_or(String::new(), |p| book::extension(Path::new(&p))),
        remote: r.get(6)?,
        progress: r.get(7)?,
        opened: r.get(8)?,
        finished: r.get(9)?,
        favorite: r.get(10)?,
    })
}

pub fn book(id: i64) -> Result<Row> {
    let sql = format!("SELECT {COLUMNS} FROM books WHERE id = ? AND {HERE}");
    Ok(view().prepare_cached(&sql)?.query_row([id], row)?)
}

/// The name of a series and the number in it: the server writes "Name [2]".
pub fn series(text: &str) -> (&str, &str) {
    match text.split_once(" [") {
        Some((name, number)) => (name.trim_end(), number.trim_end_matches(']')),
        None => (text.trim_end(), ""),
    }
}

/// What a name is sorted by: "The Hobbit" is under H.
pub fn filed(name: &str) -> String {
    let name = name.to_lowercase();
    let rest = ["the ", "an ", "a "]
        .iter()
        .find_map(|a| name.strip_prefix(a));
    rest.unwrap_or(&name).to_string()
}

pub fn books(show: Show, sort: Sort, q: &str) -> Result<Vec<Row>> {
    let mut filter = String::from(match show {
        Show::All => "1",
        Show::Offline => "path IS NOT NULL",
        // As `search.rs` of the server.
        Show::Reading => "(opened > 0 OR position NOT NULL) AND progress < 0.99 AND NOT finished",
        Show::Finished => "finished",
        Show::Favorites => "favorite",
        Show::Unread => "opened = 0 AND position IS NULL AND NOT finished",
    });
    let query = db::fts_query(q);
    if !query.is_empty() {
        filter += " AND id IN (SELECT CAST(substr(r.doc, 2) AS INTEGER) FROM search s
                    JOIN search_rows r ON r.id = s.rowid WHERE s.search MATCH ? AND r.doc GLOB 'b*')";
    }
    // The server names a series "Name [2]": by name, then by number.
    let series =
        "series = '', rtrim(substr(series, 1, instr(series || ' [', ' [') - 1)) COLLATE NOCASE,
        CAST(substr(series, instr(series, ' [') + 2) AS REAL), title COLLATE NOCASE";
    // As `filed`.
    let title = "CASE WHEN title LIKE 'the %' THEN substr(title, 5)
                      WHEN title LIKE 'an %' THEN substr(title, 4)
                      WHEN title LIKE 'a %' THEN substr(title, 3) ELSE title END COLLATE NOCASE";
    let order = match sort {
        Sort::Title => title.to_string(),
        Sort::Author => format!("author = '', author COLLATE NOCASE, {series}"),
        Sort::Series => series.to_string(),
        // Books that came in the same second lie in the same order everywhere.
        Sort::Recent => format!("opened DESC, added DESC, {title}"),
        Sort::Added => format!("added DESC, {title}"),
    };
    let view = view();
    let mut stmt = view.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM books WHERE {HERE} AND {filter} ORDER BY {order}"
    ))?;
    let values = (!query.is_empty()).then_some(query);
    let rows = stmt.query_map(rusqlite::params_from_iter(values), row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The book that was read last.
#[cfg(feature = "kobo")]
pub fn last() -> Option<i64> {
    let sql = "SELECT id FROM books WHERE opened > 0 ORDER BY opened DESC LIMIT 1";
    view().query_row(sql, [], |r| r.get(0)).ok()
}

/// Adds a local file (or a folder of pictures) to the library.
pub fn import(path: &Path) -> Result<i64> {
    if cfg!(feature = "kobo") {
        return Ok(take_in(path)?.0);
    }
    let stored = db::to_stored(path);
    let known = db()
        .query_row("SELECT id FROM books WHERE path = ?", [&stored], |r| {
            r.get(0)
        })
        .optional()?;
    match known {
        Some(id) => Ok(id),
        None => Ok(add(path, about(path)?, "", "")?.0),
    }
}

/// What a file says about its book.
struct About {
    title: String,
    author: String,
    description: String,
    cover: Option<Vec<u8>>,
    text: Option<Book>,
}

fn about(path: &Path) -> Result<About> {
    let extension = book::extension(path);
    let mut text = None;
    let (title, author, description, cover) = if is_comic(path) {
        let comic = comic::open(path)?;
        let cover = comic.page(0)?;
        (comic.title, comic.author, String::new(), Some(cover))
    } else if book::is_flow(&extension) {
        let (book, about) = book::load(path)?;
        let names = (book.outline.title.clone(), book.outline.author.clone());
        text = Some(book);
        (names.0, names.1, about.description, about.cover)
    } else {
        let (title, author, cover) =
            pages::describe(path).with_context(|| format!("cannot open .{extension} files"))?;
        (title, author, String::new(), cover)
    };
    let title = match title.trim().is_empty() {
        true => {
            let stem = path.file_stem().unwrap_or_default();
            stem.to_string_lossy().into_owned()
        }
        false => title,
    };
    Ok(About {
        title,
        author,
        description,
        cover,
        text,
    })
}

/// Gives the file a new book, if it has none yet, and says whether it did.
/// `sum` and `was`: its SHA-256 and [`stamp`], on a Kobo.
fn add(path: &Path, about: About, sum: &str, was: &str) -> Result<(i64, bool)> {
    let (title, author, description) = (about.title, about.author, about.description);
    let stored = db::to_stored(path);
    let id = {
        let mut db = db();
        let tx = db.transaction()?;
        let sql = "SELECT id FROM books WHERE path = ?";
        let known = tx.query_row(sql, [&stored], |r| r.get(0)).optional()?;
        if let Some(id) = known {
            return Ok((id, false));
        }
        tx.execute(
            "INSERT INTO books(title, author, description, series, links, cover, path, added, sum) VALUES (?, ?, ?, '', '[]', '', ?, ?, ?)",
            params![title, author, description, stored, db::now(), sum],
        )?;
        let id = tx.last_insert_rowid();
        let body = format!("{author} {description}");
        db::index(&tx, &format!("b{id}"), "", &title, &body)?;
        if !was.is_empty() {
            keep_stamp(&tx, id, was)?;
        }
        tx.commit()?;
        id
    };
    if let Some(cover) = about.cover {
        std::fs::write(cover_path(id)?, cover)?;
    }
    if let Some(book) = about.text {
        remember(id, path, Arc::new(book));
    }
    Ok((id, true))
}

/// The settings have size and time of a book's file on the Kobo as "file:" and
/// the book's number, so that not every start has to read all of them.
fn keep_stamp(db: &rusqlite::Connection, id: i64, was: &str) -> Result<()> {
    let sql = "INSERT OR REPLACE INTO settings VALUES ('file:' || ?, ?)";
    db.execute(sql, params![id, was])?;
    Ok(())
}

/// Finds or makes the book that is in this file on the Kobo now, and says
/// whether it was not there before. A computer may put another file in the place
/// of one. A book is its contents, not its name: the one that was there keeps
/// its place, marks and all that waits to be sent, without a file and out of
/// sight, until a file with the same contents turns up anywhere.
fn take_in(path: &Path) -> Result<(i64, bool)> {
    let (was, sum) = (stamp(path).unwrap_or_default(), sync::sha256(path)?);
    let stored = db::to_stored(path);
    let same: Vec<(i64, Option<String>)> = {
        let view = view();
        let mut stmt = view.prepare(
            "SELECT id, path FROM books WHERE remote IS NULL AND sum = ? AND path IS NOT ?
             ORDER BY path IS NOT NULL, opened DESC, id",
        )?;
        let rows = stmt.query_map([&sum, &stored], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    // Not one of which this is only another copy.
    let lost = same.into_iter().find(|(_, old)| {
        let old = old.as_ref().map(|old| db::from_stored(old));
        old.is_none_or(|old| !old.exists() || sync::sha256(&old).is_ok_and(|now| now != sum))
    });
    let back = {
        let mut db = db();
        let tx = db.transaction()?;
        let sql = "SELECT id, sum IN ('', ?2) FROM books WHERE path = ?1 AND remote IS NULL";
        let here = tx.query_row(sql, [&stored, &sum], |r| Ok((r.get(0)?, r.get(1)?)));
        match here.optional()? {
            Some((id, true)) => {
                tx.execute("UPDATE books SET sum = ? WHERE id = ?", params![sum, id])?;
                keep_stamp(&tx, id, &was)?;
                tx.commit()?;
                return Ok((id, false));
            }
            Some((id, _)) => {
                tx.execute("UPDATE books SET path = NULL WHERE id = ?", [id])?;
            }
            None => {}
        }
        let mut back = None;
        if let Some((id, old)) = lost {
            let sql = "UPDATE books SET path = ? WHERE id = ? AND path IS ?";
            if tx.execute(sql, params![stored, id, old])? > 0 {
                keep_stamp(&tx, id, &was)?;
                back = Some((id, old));
            }
        }
        tx.commit()?;
        back
    };
    let Some((id, old)) = back else {
        return add(path, about(path)?, &sum, &was);
    };
    // The file at its old place is another one now.
    if let Some(old) = old.map(|old| db::from_stored(&old))
        && old.exists()
    {
        let _ = take_in(&old);
    }
    Ok((id, true))
}

/// The file of a local book on the Kobo. Another one in its place may have the
/// same size and time, so it is read before anything is done with it, and taken
/// in as the book that it is.
fn own(id: i64) -> Result<PathBuf> {
    for _ in 0..2 {
        let sql = "SELECT path, sum FROM books WHERE id = ?";
        let row = view().query_row(sql, [id], |r| Ok((r.get(0)?, r.get(1)?)));
        let (Some(path), sum): (Option<String>, String) = row? else {
            break;
        };
        let path = db::from_stored(&path);
        if sync::sha256(&path).context("its file cannot be read")? == sum {
            return Ok(path);
        }
        // Whatever comes of it: the next look at the row tells.
        let _ = take_in(&path);
    }
    bail!(REPLACED)
}

/// Takes in the files a computer put on the Kobo's drive. Says how many books
/// came, and what is wrong with other files, which are left alone from then on.
/// One with the size and time it had is not read, but where it may be a book
/// that lost its file.
#[cfg(feature = "kobo")]
pub fn import_all(drive: &Path) -> Result<(usize, Vec<String>)> {
    use std::collections::{HashMap, HashSet};
    let size = |was: &str| was.split('-').next().unwrap_or_default().to_string();
    let (mut known, mut lost) = (HashMap::new(), HashSet::new());
    {
        let view = view();
        let mut stmt = view.prepare(
            "SELECT path, coalesce(value, '') FROM books LEFT JOIN settings ON key = 'file:' || id
             WHERE remote IS NULL",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (path, was): (Option<String>, String) = (r.get(0)?, r.get(1)?);
            match path {
                Some(path) => {
                    known.insert(path, was);
                }
                None => {
                    lost.insert(size(&was));
                }
            }
        }
    }
    let mut bad = db::setting("unreadable").unwrap_or_default();
    let (mut added, mut wrong) = (0, vec![]);
    let mut folders = vec![drive.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, name) = (file.path(), file.file_name());
            let name = name.to_string_lossy();
            if name.starts_with('.') || path == drive.join("fonts") {
                continue;
            }
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let extension = book::extension(&path);
            // No other archives: an update of brenReader is one too.
            let others = ["pdf", "xps", "oxps", "cbz", "cbr", "cb7", "cbt"];
            if !book::is_flow(&extension) && !others.contains(&&*extension) {
                continue;
            }
            let was = stamp(&path).unwrap_or_default();
            let this = format!("{was} {}\n", path.display());
            let is_bad = bad.contains(&this);
            let seen = is_bad || known.get(&db::to_stored(&path)) == Some(&was);
            if seen && !lost.contains(&size(&was)) {
                continue;
            }
            match take_in(&path) {
                Ok((_, new)) => added += new as usize,
                Err(_) if is_bad => {}
                Err(e) => {
                    wrong.push(format!("{name}: {e}"));
                    bad += &this;
                }
            }
        }
    }
    if !wrong.is_empty() {
        db::set_setting("unreadable", &bad)?;
    }
    Ok((added, wrong))
}

/// Removes a download (the catalog entry stays) or a local book's entry.
/// Files outside the app's folder are never deleted, but on a Kobo, where they
/// would come back; one that a computer put in its place stays there too.
pub fn remove(id: i64) -> Result<()> {
    let (path, remote): (Option<String>, bool) = view().query_row(
        "SELECT path, remote IS NOT NULL FROM books WHERE id = ?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if cfg!(feature = "kobo") && !remote && path.is_none() {
        // Its details were still open. What it has waits for its file.
        bail!(REPLACED);
    }
    let ours = |p: &String| cfg!(feature = "kobo") || Path::new(p).is_relative();
    if let Some(path) = path.filter(ours) {
        let mut path = db::from_stored(&path);
        if cfg!(feature = "kobo") && !remote && path.exists() {
            path = own(id)?;
        }
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).context("its file cannot be deleted");
            }
            _ => {}
        }
    }
    let db = db();
    db.execute(
        "DELETE FROM search_rows WHERE doc = ? AND part != ''",
        [format!("b{id}")],
    )?;
    db.execute("DELETE FROM outlines WHERE book = ?", [id])?;
    if remote {
        db.execute("UPDATE books SET path = NULL WHERE id = ?", [id])?;
    } else {
        // Highlights and notes stay, with the title for export, as when a
        // catalog book disappears; book ids are never reused.
        db.execute(
            "INSERT OR REPLACE INTO mark_documents SELECT 'b' || id, title, author, '' FROM books
             WHERE id = ?1 AND EXISTS (SELECT 1 FROM marks WHERE doc = 'b' || ?1)",
            [id],
        )?;
        db.execute("DELETE FROM books WHERE id = ?", [id])?;
        db.execute("DELETE FROM search_rows WHERE doc = ?", [format!("b{id}")])?;
        db.execute("DELETE FROM settings WHERE key = 'file:' || ?", [id])?;
        let _ = std::fs::remove_file(cover_path(id)?);
    }
    Ok(())
}

pub fn cover(id: i64) -> Result<Vec<u8>> {
    let path = cover_path(id)?;
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let url: String =
        view().query_row("SELECT cover FROM books WHERE id = ?", [id], |r| r.get(0))?;
    if url.is_empty() {
        bail!("no cover");
    }
    let (_, bytes) = crate::opds::get(&url)?;
    std::fs::write(&path, &bytes)?;
    Ok(bytes)
}

/// A picture from the web, kept in the cache so articles read offline.
pub fn image(url: &str) -> Result<Vec<u8>> {
    use std::hash::{Hash, Hasher};
    if !url.starts_with("http") {
        bail!("not a web address");
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let path = db::cache_dir("images")?.join(format!("{:016x}", hasher.finish()));
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let bytes = net::get(url)?;
    std::fs::write(&path, &bytes)?;
    // Trim only this disposable picture cache, never downloaded books/covers.
    static TRIM: std::sync::Mutex<i64> = std::sync::Mutex::new(0);
    if let Ok(mut last) = TRIM.try_lock()
        && db::now() - *last > 60
    {
        *last = db::now();
        let mut files: Vec<_> = std::fs::read_dir(db::cache_dir("images")?)?
            .flatten()
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                m.is_file().then(|| (m.modified().ok(), m.len(), e.path()))
            })
            .collect();
        files.sort_by_key(|f| f.0);
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        for (_, size, file) in files {
            if total <= 512 << 20 {
                break;
            }
            if std::fs::remove_file(file).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
    Ok(bytes)
}

pub fn set_finished(id: i64, finished: bool) -> Result<()> {
    let sql = "UPDATE books SET finished = ? WHERE id = ?";
    db().execute(sql, params![finished, id])?;
    Ok(())
}

pub fn set_favorite(id: i64, favorite: bool) -> Result<()> {
    let sql = "UPDATE books SET favorite = ? WHERE id = ?";
    db().execute(sql, params![favorite, id])?;
    Ok(())
}

pub fn set_position(id: i64, position: &Value, progress: f64) -> Result<()> {
    db().prepare_cached("UPDATE books SET position = ?, progress = ? WHERE id = ?")?
        .execute(params![position.to_string(), progress, id])?;
    Ok(())
}

pub enum Engine {
    Flow(Arc<Book>),
    Comic(Arc<Comic>),
    /// Pages of a set size; an EPUB comes with its outline.
    Pages(pages::Doc, Option<Arc<Book>>),
}

pub struct Opened {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    /// Where reading stopped, as that engine's reader saved it.
    pub position: Value,
    pub engine: Engine,
}

/// Notes that somebody opened a book now.
pub fn opened(id: i64) {
    jobs::run(jobs::Kind::Action, move || {
        let sql = "UPDATE books SET opened = ? WHERE id = ?";
        let _ = db().execute(sql, params![db::now(), id]);
    });
}

/// Opens a book in the engine for its format.
pub fn open(id: i64) -> Result<Opened> {
    let (path, title, remote): (Option<String>, String, bool) = view().query_row(
        "SELECT path, title, remote IS NOT NULL FROM books WHERE id = ?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let why = match remote {
        true => "the book is not downloaded",
        false => REPLACED,
    };
    let mut path = db::from_stored(&path.context(why)?);
    if !path.exists() {
        bail!("the file is gone: {}", path.display());
    }
    if cfg!(feature = "kobo") && !remote {
        path = own(id)?;
    }
    let engine = if is_comic(&path) {
        Engine::Comic(Arc::new(comic::open(&path)?))
    } else if book::is_flow(&book::extension(&path)) {
        let book = match outline(id, &path) {
            Some(book) => Arc::new(book),
            None => {
                let book = Arc::new(book::load(&path)?.0);
                remember(id, &path, book.clone());
                book
            }
        };
        match book.outline.fixed {
            true => Engine::Pages(pages::open_fixed(book.clone())?, Some(book)),
            false => Engine::Flow(book),
        }
    } else {
        Engine::Pages(pages::open(&path)?, None)
    };
    if let Engine::Flow(book) = &engine {
        // A place that cannot be found is no reason to keep a book shut.
        let _ = sync::settle(&format!("b{id}"), &book.text());
    }
    let sql = "SELECT position FROM books WHERE id = ?";
    let position: Option<String> = view().query_row(sql, [id], |r| r.get(0))?;
    Ok(Opened {
        id,
        path,
        title,
        position: position
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or_default(),
        engine,
    })
}

/// Tells one state of a file from another; the number at the end is the
/// outline's own version.
fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let time = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH);
    Some(format!("{}-{}-2", meta.len(), time.ok()?.as_nanos()))
}

/// The EPUB by its kept outline, when the file has not changed since.
fn outline(id: i64, path: &Path) -> Option<Book> {
    let sql = "SELECT data FROM outlines WHERE book = ? AND stamp = ? AND data != ''";
    let data: String = view()
        .prepare_cached(sql)
        .ok()?
        .query_row(params![id, stamp(path)?], |r| r.get(0))
        .ok()?;
    book::reopen(path, serde_json::from_str(&data).ok()?).ok()
}

/// In the background: makes a book's text searchable from the library, once,
/// and keeps an EPUB's outline for the next opening.
fn remember(id: i64, path: &Path, book: Arc<Book>) {
    let path = path.to_path_buf();
    let version = stamp(&path);
    jobs::run(jobs::Kind::Action, move || {
        let _ = (|| -> Result<()> {
            if let Some(version) = &version
                && view()
                    .prepare_cached("SELECT 1 FROM outlines WHERE book = ? AND stamp = ?")?
                    .exists(params![id, version])?
            {
                return Ok(());
            }
            let doc = format!("b{id}");
            let texts = (0..book.outline.lens.len())
                .map(|i| book.chapter(i).map(|c| c.text()))
                .collect::<Option<Vec<_>>>()
                .context("missing chapter")?;
            let mut db = db();
            let tx = db.transaction()?;
            if stamp(&path) != version {
                return Ok(());
            }
            let title: String = tx.query_row(
                "SELECT title FROM books WHERE id = ? AND path = ?",
                params![id, db::to_stored(&path)],
                |r| r.get(0),
            )?;
            tx.execute(
                "DELETE FROM search_rows WHERE doc = ? AND part != ''",
                [&doc],
            )?;
            for (i, text) in texts.iter().enumerate() {
                db::index(&tx, &doc, &(i + 1).to_string(), &title, text.trim_end())?;
            }
            if let Some(version) = version {
                // Other formats need only the file stamp to skip re-indexing.
                let data = if book.is_epub() {
                    serde_json::to_string(&book.outline)?
                } else {
                    String::new()
                };
                tx.execute(
                    "INSERT OR REPLACE INTO outlines VALUES (?, ?, ?)",
                    params![id, version, data],
                )?;
            }
            Ok(tx.commit()?)
        })();
    });
}

/// A highlight, with or without a note, or a bookmark.
#[derive(Clone)]
pub struct Mark {
    pub id: i64,
    /// 'b<book id>' or 'a<article id>'.
    pub doc: String,
    pub bookmark: bool,
    pub pos: Value,
    pub text: String,
    pub note: String,
    pub created: i64,
}

/// The marks of one document, or all of them, oldest first.
pub fn marks(doc: Option<&str>) -> Result<Vec<Mark>> {
    let view = view();
    let mut stmt = view.prepare_cached(
        "SELECT id, doc, kind = 'bookmark', pos, text, note, created FROM marks
         WHERE ?1 IS NULL OR doc = ?1 ORDER BY created, id",
    )?;
    let rows = stmt.query_map([doc], |r| {
        let pos: String = r.get(3)?;
        Ok(Mark {
            id: r.get(0)?,
            doc: r.get(1)?,
            bookmark: r.get(2)?,
            pos: serde_json::from_str(&pos).unwrap_or_default(),
            text: r.get(4)?,
            note: r.get(5)?,
            created: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Stores a new mark and returns its id.
pub fn mark_add(doc: &str, bookmark: bool, pos: &Value, text: &str, note: &str) -> Result<i64> {
    let kind = if bookmark { "bookmark" } else { "highlight" };
    let db = db();
    db.execute(
        "INSERT INTO marks(doc, kind, pos, text, note, created) VALUES (?, ?, ?, ?, ?, ?)",
        params![doc, kind, pos.to_string(), text, note, db::now()],
    )?;
    Ok(db.last_insert_rowid())
}

/// Replaces a mark's place, look and note.
pub fn mark_update(mark: &Mark) -> Result<()> {
    db().execute(
        "UPDATE marks SET pos = ?, note = ? WHERE id = ?",
        params![mark.pos.to_string(), mark.note, mark.id],
    )?;
    Ok(())
}

pub fn mark_delete(id: i64) -> Result<()> {
    db().execute("DELETE FROM marks WHERE id = ?", [id])?;
    Ok(())
}

/// How the names and first lines of our notes call the app, now and before
/// version 0.5.0.
const MADE_BY: [&str; 2] = ["brenReader", "B-Reader"];

/// Writes one Markdown note per book or article that has highlights, notes
/// or bookmarks into `dir`, and returns how many. The files are rewritten
/// whole each time.
pub fn export(dir: &Path) -> Result<usize> {
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let owner = db::setting("export_owner").context("missing export identity")?;
    let first_line = |by: &str| format!("<!-- {by} export: {owner}:");
    std::fs::create_dir_all(dir)?;
    let db = db();
    let mut stmt =
        db.prepare("SELECT doc, kind, pos, text, note, created FROM marks ORDER BY doc, created")?;
    let rows: Vec<(String, String, String, String, String, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut written = 0;
    let mut managed = std::collections::HashSet::new();
    for group in rows.chunk_by(|a, b| a.0 == b.0) {
        let doc = &group[0].0;
        let id = doc.get(1..).and_then(|id| id.parse::<i64>().ok());
        let found = if doc.starts_with('b') && id.is_some() {
            // A book gone from the catalog keeps its title in mark_documents.
            db.query_row(
                "SELECT title, author, url FROM (
                    SELECT 0 o, title, author, '' url FROM books WHERE id = ?1
                    UNION ALL SELECT 1, title, author, url FROM mark_documents WHERE doc = 'b' || ?1)
                 ORDER BY o LIMIT 1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        } else if doc.starts_with('a') && id.is_some() {
            db.query_row(
                "SELECT title, author, url FROM articles WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT title, author, url FROM mark_documents WHERE doc = ?",
                [doc],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        let Some((title, author, url)) = found else {
            continue;
        };
        let marker = format!("{}{doc} -->\n", first_line(MADE_BY[0]));
        let mut out = format!("{marker}# {title}\n\n");
        if !author.is_empty() {
            out += &format!("{author}\n\n");
        }
        if !url.is_empty() {
            out += &format!("<{url}>\n\n");
        }
        for (_, kind, pos, text, note, _) in group {
            let place = serde_json::from_str::<Value>(pos)
                .ok()
                .and_then(|p| p["label"].as_str().map(str::to_string))
                .unwrap_or_default();
            if kind == "bookmark" {
                out += &format!("- Bookmark: {place}\n\n");
                if !note.is_empty() {
                    out += &format!("{note}\n\n");
                }
                continue;
            }
            out += &format!("> {}\n\n", text.trim().replace('\n', "\n> "));
            if !note.is_empty() {
                out += &format!("{note}\n\n");
            }
            if !place.is_empty() {
                out += &format!("*{place}*\n\n");
            }
        }
        let mut name = String::new();
        for c in title.chars() {
            let c = if c.is_control() || "/\\:*?\"<>|".contains(c) {
                ' '
            } else {
                c
            };
            if name.len() + c.len_utf8() > 80 {
                break;
            }
            name.push(c);
        }
        let path = dir.join(format!("{} - {} {owner}-{doc}.md", name.trim(), MADE_BY[0]));
        managed.insert(path.clone());
        let old = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if old.as_ref().is_some_and(|text| !text.starts_with(&marker)) {
            bail!("export would replace an existing note: {}", path.display());
        }
        if old.as_deref() != Some(&out) {
            use std::io::Write;
            let part = path.with_extension(format!("{}.part", std::process::id()));
            let mut file = std::fs::File::create_new(&part)?;
            if let Err(e) = file
                .write_all(out.as_bytes())
                .and_then(|_| std::fs::rename(&part, &path))
            {
                let _ = std::fs::remove_file(part);
                return Err(e.into());
            }
        }
        written += 1;
    }
    // Legacy exports and other installations' files are never ours to remove.
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if managed.contains(&entry.path())
            || !entry.file_type()?.is_file()
            || entry.path().extension().is_none_or(|ext| ext != "md")
        {
            continue;
        }
        let file = entry.file_name().to_string_lossy().into_owned();
        let made_by = |by: &&str| file.contains(&format!(" - {by} {owner}-"));
        let Some(by) = MADE_BY.into_iter().find(made_by) else {
            continue;
        };
        use std::io::BufRead;
        let mut first = String::new();
        std::io::BufReader::new(std::fs::File::open(entry.path())?).read_line(&mut first)?;
        if let Some(doc) = first
            .strip_prefix(&first_line(by))
            .and_then(|s| s.strip_suffix(" -->\n"))
            && file.ends_with(&format!(" - {by} {owner}-{doc}.md"))
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Notes from before the app had its present name are replaced, and
    /// nobody else's are touched.
    #[test]
    fn export_replaces_its_older_notes() {
        let home = std::env::temp_dir().join(format!("brenreader-export-{}", std::process::id()));
        let at = |name: &str| home.join(name).to_string_lossy().into_owned();
        db::init(&at("data"), &at("cache")).unwrap();
        db().execute_batch(
            "INSERT INTO mark_documents(doc, title, author, url) VALUES ('b7', 'Dune', '', '');
             INSERT INTO marks(doc, kind, pos, text, note, created) VALUES ('b7', 'highlight', '{}', 'Fear', '', 1);",
        )
        .unwrap();
        let owner = db::setting("export_owner").unwrap();
        let notes = home.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let old = notes.join(format!("Dune - B-Reader {owner}-b7.md"));
        let copy = notes.join(format!("Mine - B-Reader {owner}-b7 copy.md"));
        let other = notes.join("Other - B-Reader 0-b7.md");
        for path in [&old, &copy, &other] {
            std::fs::write(
                path,
                format!("<!-- B-Reader export: {owner}:b7 -->\n# Dune\n"),
            )
            .unwrap();
        }
        assert_eq!(export(&notes).unwrap(), 1);
        let new = notes.join(format!("Dune - brenReader {owner}-b7.md"));
        let text = std::fs::read_to_string(&new).unwrap();
        assert!(text.starts_with(&format!("<!-- brenReader export: {owner}:b7 -->\n# Dune\n")));
        assert!(!old.exists() && copy.exists() && other.exists());
        #[cfg(feature = "kobo")]
        a_computer_changes_files(&home.join("drive"));
        std::fs::remove_dir_all(home).unwrap();
    }

    /// Each book keeps what is its own whatever files a computer puts where,
    /// and only its own file is ever opened or deleted.
    #[cfg(feature = "kobo")]
    fn a_computer_changes_files(drive: &Path) {
        let file = |name: &str| drive.join("Books").join(name);
        std::fs::create_dir_all(file("")).unwrap();
        // All as large as each other when the titles are.
        let put = |name: &str, title: &str, at: u64| {
            let page = format!(
                "<FictionBook><description><title-info><book-title>{title}</book-title></title-info></description>
                 <body><section><p>{title}</p></section></body></FictionBook>"
            );
            std::fs::write(file(name), page).unwrap();
            touch(&file(name), at);
        };
        fn touch(path: &Path, at: u64) {
            let file = std::fs::File::options().append(true).open(path).unwrap();
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at);
            file.set_modified(at).unwrap();
        }
        let scan = || import_all(drive).unwrap();
        let all = |q: &str| -> Vec<(i64, String)> {
            let books = books(Show::All, Sort::Title, q).unwrap();
            books.into_iter().map(|b| (b.id, b.title)).collect()
        };
        let id = |title: &str| all("").into_iter().find(|b| b.1 == title).unwrap().0;
        let place =
            |id| -> (Value, f64) { (open(id).unwrap().position, book(id).unwrap().progress) };
        let sum = |name: &str| sync::sha256(&file(name)).unwrap();
        // What waits to be sent, by the contents it is about.
        let untold = |sum: &str| -> Vec<Value> {
            let mut all = sync::untold();
            all.retain(|one| one["doc"] == format!("file:{sum}"));
            all
        };
        let old = 1_700_000_000;

        db::set_setting("sync_token", "none").unwrap();
        put("a.fb2", "Alpha", old);
        assert_eq!(scan(), (1, vec![]));
        assert_eq!(scan(), (0, vec![]));
        let (alpha, sum_a) = (id("Alpha"), sum("a.fb2"));
        let at = serde_json::json!({"c": 0, "b": 0, "o": 2});
        set_position(alpha, &at, 0.45).unwrap();
        set_favorite(alpha, true).unwrap();
        mark_add(&format!("b{alpha}"), true, &at, "", "mine").unwrap();
        let waits = untold(&sum_a);
        assert_eq!(waits.len(), 3);
        // The same file once more, with another time.
        touch(&file("a.fb2"), old + 10);
        assert_eq!(scan(), (0, vec![]));
        assert_eq!(all(""), [(alpha, "Alpha".into())]);

        // Another one of the same size and time: a scan does not read it, but
        // opening does, as the start does before it scans.
        put("a.fb2", "Bravo", old + 10);
        let sum_b = sum("a.fb2");
        assert_eq!(scan(), (0, vec![]));
        assert!(open(alpha).is_err());
        let bravo = id("Bravo");
        assert_eq!(all(""), [(bravo, "Bravo".into())]);
        assert_eq!(all("alpha"), []);
        assert!(db::search("alpha").unwrap().is_empty());
        assert_eq!(db::search("bravo").unwrap().len(), 1);
        assert_eq!(open(bravo).unwrap().title, "Bravo");
        assert_eq!(place(bravo), (Value::Null, 0.0));
        assert!(open(alpha).is_err() && book(alpha).is_err());
        // Nor does it go by details that were still open.
        assert!(remove(alpha).is_err() && file("a.fb2").exists());
        // What each has to send goes under its own name.
        set_position(bravo, &at, 0.8).unwrap();
        assert_eq!(untold(&sum_a), waits);
        let told = untold(&sum_b);
        assert_eq!((told.len(), &told[0]["value"]["all"]), (1, &0.8.into()));

        // The first contents come back, at the same size and time again.
        put("a.fb2", "Alpha", old + 10);
        assert_eq!(scan(), (1, vec![]));
        assert_eq!(all(""), [(alpha, "Alpha".into())]);
        assert_eq!(place(alpha), (at.clone(), 0.45));
        assert!(book(alpha).unwrap().favorite);
        assert_eq!(marks(Some(&format!("b{alpha}"))).unwrap().len(), 1);
        assert_eq!((untold(&sum_a), untold(&sum_b)), (waits.clone(), told));

        // Deleting reads it too, and leaves the other one alone.
        put("a.fb2", "Bravo", old + 10);
        assert!(remove(alpha).is_err() && file("a.fb2").exists());
        assert_eq!(all(""), [(bravo, "Bravo".into())]);
        assert_eq!(place(bravo).1, 0.8);

        // Something that is no book, in the end with the name, size and time
        // of the one that was there.
        std::fs::write(file("a.fb2"), "x").unwrap();
        assert_eq!(scan().1.len(), 1);
        assert_eq!((all(""), scan()), (vec![], (0, vec![])));
        put("a.fb2", "Bravo", old);
        let page = std::fs::read(file("a.fb2")).unwrap();
        std::fs::write(file("a.fb2"), vec![b'x'; page.len()]).unwrap();
        touch(&file("a.fb2"), old);
        assert_eq!(scan().1.len(), 1);
        assert_eq!(scan(), (0, vec![]));
        put("a.fb2", "Bravo", old);
        assert_eq!(scan(), (1, vec![]));
        assert_eq!(all(""), [(bravo, "Bravo".into())]);

        // Alpha under another name, then both files change places unseen.
        put("b.fb2", "Alpha", old);
        assert_eq!(scan(), (1, vec![]));
        assert_eq!(place(alpha), (at.clone(), 0.45));
        put("a.fb2", "Alpha", old);
        put("b.fb2", "Bravo", old);
        assert_eq!(place(alpha), (at.clone(), 0.45));
        assert_eq!(open(alpha).unwrap().path, file("a.fb2"));
        assert_eq!(open(bravo).unwrap().path, file("b.fb2"));
        assert_eq!(all("").len(), 2);
        // A file that only moved takes its book along; a copy is another one.
        std::fs::rename(file("a.fb2"), file("c.fb2")).unwrap();
        assert_eq!(scan(), (1, vec![]));
        assert_eq!(open(alpha).unwrap().path, file("c.fb2"));
        std::fs::copy(file("c.fb2"), file("d.fb2")).unwrap();
        assert_eq!(scan(), (1, vec![]));
        assert_eq!(open(alpha).unwrap().path, file("c.fb2"));
        assert_eq!(all("").len(), 3);
        assert_eq!(untold(&sum_a), waits);

        // Its own file does go.
        remove(alpha).unwrap();
        assert!(!file("c.fb2").exists() && file("d.fb2").exists() && file("b.fb2").exists());
        assert_eq!(db::setting(&format!("file:{alpha}")), None);
        assert_eq!(scan(), (0, vec![]));
        db().execute("DELETE FROM settings WHERE key = 'sync_token'", [])
            .unwrap();
    }
}
