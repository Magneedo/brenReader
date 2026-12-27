//! The one SQLite database, the app's folders and the settings table.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use anyhow::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

struct State {
    db: Mutex<Connection>,
    view: Mutex<Connection>,
    data: PathBuf,
    cache: PathBuf,
}

static STATE: OnceLock<State> = OnceLock::new();

const SCHEMA: &str = "
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE feeds(
    id TEXT PRIMARY KEY, title TEXT NOT NULL, url TEXT NOT NULL, site TEXT NOT NULL,
    category TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE articles(
    id INTEGER PRIMARY KEY, feed TEXT NOT NULL, title TEXT NOT NULL, author TEXT NOT NULL,
    url TEXT NOT NULL, published INTEGER NOT NULL, content TEXT NOT NULL, full TEXT,
    read INTEGER NOT NULL, starred INTEGER NOT NULL);
CREATE INDEX articles_feed ON articles(feed, published);
CREATE INDEX articles_read ON articles(read, published);
-- Read/star changes not yet sent to the server, oldest first.
CREATE TABLE actions(
    seq INTEGER PRIMARY KEY, article INTEGER NOT NULL, tag TEXT NOT NULL, set_ INTEGER NOT NULL);
-- remote: the catalog entry id (NULL for a local file). path: the file, relative to
-- the data folder when inside it (NULL until downloaded).
CREATE TABLE books(
    id INTEGER PRIMARY KEY, remote TEXT UNIQUE, title TEXT NOT NULL, author TEXT NOT NULL,
    description TEXT NOT NULL, series TEXT NOT NULL, links TEXT NOT NULL, cover TEXT NOT NULL,
    path TEXT, added INTEGER NOT NULL, opened INTEGER NOT NULL DEFAULT 0,
    progress REAL NOT NULL DEFAULT 0, position TEXT);
-- Highlights, notes and bookmarks. doc is 'b<book id>' or 'a<article id>'.
CREATE TABLE marks(
    id INTEGER PRIMARY KEY, doc TEXT NOT NULL, kind TEXT NOT NULL, pos TEXT NOT NULL,
    text TEXT NOT NULL, note TEXT NOT NULL, created INTEGER NOT NULL);
CREATE INDEX marks_doc ON marks(doc);
CREATE VIRTUAL TABLE search USING fts5(title, body, doc UNINDEXED, part UNINDEXED);
";

/// Version 5: articles with their list line (excerpt, picture) stored ahead
/// of the text, so lists never read whole articles, and outlines of EPUBs.
const LISTS: &str = "
CREATE TABLE articles_v5(
    id INTEGER PRIMARY KEY, feed TEXT NOT NULL, title TEXT NOT NULL, author TEXT NOT NULL,
    url TEXT NOT NULL, published INTEGER NOT NULL, read INTEGER NOT NULL, starred INTEGER NOT NULL,
    full_retry INTEGER NOT NULL DEFAULT 0, excerpt TEXT NOT NULL DEFAULT '', thumb TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL, full TEXT);
INSERT INTO articles_v5(id, feed, title, author, url, published, read, starred, full_retry, content, full)
    SELECT id, feed, title, author, url, published, read, starred, full_retry, content, full FROM articles;
DROP TABLE articles;
ALTER TABLE articles_v5 RENAME TO articles;
CREATE INDEX articles_feed ON articles(feed, published DESC, id DESC);
CREATE INDEX articles_published ON articles(published DESC, id DESC);
CREATE INDEX articles_unread ON articles(published DESC, id DESC, feed) WHERE NOT read;
CREATE INDEX articles_starred ON articles(published DESC, id DESC) WHERE starred;
CREATE TABLE outlines(book INTEGER PRIMARY KEY, stamp TEXT NOT NULL, data TEXT NOT NULL);
";

/// Version 6: what a brenReader Server keeps in step (see `sync.rs`). `sync` says
/// when something last changed and whether that waits to be sent (1: changed,
/// 2: deleted, 3 and 4: the same once more, for a server that lost it); `away` keeps what others did to books that are not here. The
/// triggers only act while somebody is signed in to such a server.
const SYNC: &str = "
ALTER TABLE books ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
-- The SHA-256 of a file that is in no catalog.
ALTER TABLE books ADD COLUMN sum TEXT NOT NULL DEFAULT '';
-- What a mark is called on every device.
ALTER TABLE marks ADD COLUMN uid TEXT NOT NULL DEFAULT '';
UPDATE marks SET uid = lower(hex(randomblob(11)));
CREATE INDEX marks_uid ON marks(uid);
CREATE TABLE sync(doc TEXT NOT NULL, kind TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
    waiting INTEGER NOT NULL, PRIMARY KEY(doc, kind, id)) WITHOUT ROWID;
CREATE INDEX sync_waiting ON sync(doc) WHERE waiting;
CREATE TABLE away(doc TEXT NOT NULL, kind TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
    value TEXT NOT NULL, PRIMARY KEY(doc, kind, id)) WITHOUT ROWID;
CREATE TRIGGER mark_named AFTER INSERT ON marks WHEN new.uid = '' BEGIN
    UPDATE marks SET uid = lower(hex(randomblob(11))) WHERE id = new.id; END;
-- What happened to a book that comes back later is asked for once more.
CREATE TRIGGER book_gone AFTER DELETE ON books BEGIN
    DELETE FROM sync WHERE doc = 'b' || old.id;
    UPDATE settings SET value = '0' WHERE key = 'sync_since'; END;
";

/// The settings that go with the account: how the menu and the library are
/// arranged, and which feeds load the full text. `new` is a row of settings.
const OURS: &str = "(new.key IN ('menu', 'library') OR new.key GLOB 'fulltext:*')";

/// Whether a setting may come from another device.
pub fn is_ours(key: &str) -> bool {
    matches!(key, "menu" | "library") || key.starts_with("fulltext:")
}

/// A trigger that notes a change, never earlier than what is known of it.
fn note(name: &str, on: &str, when: &str, key: &str, waiting: i64) -> String {
    format!(
        "CREATE TRIGGER sync_{name} AFTER {on} WHEN {when}
            AND EXISTS (SELECT 1 FROM settings WHERE key = 'sync_token') BEGIN
         INSERT INTO sync VALUES ({key}, CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER), {waiting})
            ON CONFLICT DO UPDATE SET at = max(at + 1, excluded.at), waiting = excluded.waiting; END;"
    )
}

/// Opens the database in `data`, bringing it up to date first.
pub fn init(data: &str, cache: &str) -> Result<()> {
    if STATE.get().is_some() {
        return Ok(());
    }
    std::fs::create_dir_all(data)?;
    std::fs::create_dir_all(cache)?;
    let path = Path::new(data).join("breader.sqlite");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o700))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let mut db = Connection::open(&path)?;
    db.pragma_update(None, "busy_timeout", 10_000)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    // Nothing is corrupted by a power cut, though the last change may be lost.
    db.pragma_update(None, "synchronous", "NORMAL")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 {
        db.execute_batch(&format!("BEGIN;{SCHEMA}PRAGMA user_version = 1;COMMIT;"))?;
    }
    if version < 2 {
        db.execute_batch("BEGIN;
            CREATE TABLE search_rows(id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL,
                doc TEXT NOT NULL, part TEXT NOT NULL, UNIQUE(doc, part));
            INSERT OR REPLACE INTO search_rows(title, body, doc, part) SELECT title, body, doc, part FROM search;
            DROP TABLE search;
            CREATE VIRTUAL TABLE search USING fts5(title, body, doc UNINDEXED, part UNINDEXED,
                content='search_rows', content_rowid='id');
            CREATE TRIGGER search_insert AFTER INSERT ON search_rows BEGIN
                INSERT INTO search(rowid,title,body,doc,part) VALUES(new.id,new.title,new.body,new.doc,new.part); END;
            CREATE TRIGGER search_delete AFTER DELETE ON search_rows BEGIN
                INSERT INTO search(search,rowid,title,body,doc,part) VALUES('delete',old.id,old.title,old.body,old.doc,old.part); END;
            CREATE TRIGGER search_update AFTER UPDATE ON search_rows BEGIN
                INSERT INTO search(search,rowid,title,body,doc,part) VALUES('delete',old.id,old.title,old.body,old.doc,old.part);
                INSERT INTO search(rowid,title,body,doc,part) VALUES(new.id,new.title,new.body,new.doc,new.part); END;
            INSERT INTO search(search) VALUES('rebuild');
            CREATE TABLE mark_documents(doc TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL, url TEXT NOT NULL);
            ALTER TABLE articles ADD COLUMN full_retry INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX actions_article ON actions(article, tag, seq);
            CREATE INDEX articles_published ON articles(published DESC, id DESC);
            PRAGMA user_version=2; COMMIT;")?;
    }
    if version < 3 {
        // Highlights, covers and downloads are keyed by book id, so an id is
        // never handed out twice, not even one an older version deleted.
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE books_v3(
                id INTEGER PRIMARY KEY AUTOINCREMENT, remote TEXT UNIQUE, title TEXT NOT NULL, author TEXT NOT NULL,
                description TEXT NOT NULL, series TEXT NOT NULL, links TEXT NOT NULL, cover TEXT NOT NULL,
                path TEXT, added INTEGER NOT NULL, opened INTEGER NOT NULL DEFAULT 0,
                progress REAL NOT NULL DEFAULT 0, position TEXT);
             INSERT INTO books_v3 SELECT id, remote, title, author, description, series, links, cover,
                path, added, opened, progress, position FROM books;
             DROP TABLE books;
             ALTER TABLE books_v3 RENAME TO books;
             DELETE FROM sqlite_sequence WHERE name = 'books';",
        )?;
        tx.execute(
            "INSERT INTO sqlite_sequence(name, seq) SELECT 'books', max(
                (SELECT coalesce(max(id), 0) FROM books),
                (SELECT coalesce(max(CAST(substr(doc, 2) AS INTEGER)), 0) FROM marks WHERE doc GLOB 'b[0-9]*'),
                (SELECT coalesce(max(CAST(substr(doc, 2) AS INTEGER)), 0) FROM mark_documents WHERE doc GLOB 'b[0-9]*'),
                ?1)",
            [max_file_id(Path::new(data))],
        )?;
        tx.pragma_update(None, "user_version", 3)?;
        tx.commit()?;
    }
    if version < 4 {
        db.execute_batch(
            "BEGIN;
             ALTER TABLE feeds ADD COLUMN icon TEXT NOT NULL DEFAULT '';
             ALTER TABLE books ADD COLUMN finished INTEGER NOT NULL DEFAULT 0;
             PRAGMA user_version = 4; COMMIT;",
        )?;
    }
    if version < 5 {
        let tx = db.transaction()?;
        tx.execute_batch(LISTS)?;
        {
            let mut all =
                tx.prepare("SELECT id, url, content, coalesce(full, '') FROM articles")?;
            let mut set = tx.prepare("UPDATE articles SET excerpt = ?, thumb = ? WHERE id = ?")?;
            let mut rows = all.query([])?;
            while let Some(r) = rows.next()? {
                let (id, url): (i64, String) = (r.get(0)?, r.get(1)?);
                let (content, full) = (r.get_ref(2)?.as_str()?, r.get_ref(3)?.as_str()?);
                let (excerpt, thumb) = crate::feeds::list_line(content, full, &url);
                set.execute(params![excerpt, thumb, id])?;
            }
        }
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }
    if version < 5 {
        db.execute(
            "INSERT OR IGNORE INTO settings VALUES ('export_owner', lower(hex(randomblob(16))))",
            [],
        )?;
    }
    if version < 6 {
        let mut sql = format!("BEGIN;{SYNC}");
        for (kind, column) in [
            ("place", "position"),
            ("opened", "opened"),
            ("finished", "finished"),
            ("favorite", "favorite"),
        ] {
            sql += &note(
                kind,
                &format!("UPDATE OF {column} ON books"),
                &format!("new.{column} IS NOT old.{column}"),
                &format!("'b' || new.id, '{kind}', ''"),
                1,
            );
        }
        let mark = "new.doc, 'mark', new.uid";
        // A new mark gets its name by an update.
        let on = "UPDATE OF uid, pos, note ON marks";
        sql += &note("mark", on, "new.uid != ''", mark, 1);
        let mark = "old.doc, 'mark', old.uid";
        sql += &note("unmark", "DELETE ON marks", "1", mark, 2);
        db.execute_batch(&format!("{sql}PRAGMA user_version = 6; COMMIT;"))?;
    }
    if version < 7 {
        // Places in articles, and settings that go with the account. What the
        // server has of them already is asked for from the start.
        let mut sql = String::from(
            "BEGIN;
             ALTER TABLE articles ADD COLUMN position TEXT;
             DELETE FROM away WHERE doc GLOB 'app:*';
             UPDATE settings SET value = '0' WHERE key = 'sync_since';",
        );
        let on = "UPDATE OF position ON articles";
        let when = "new.position IS NOT old.position";
        sql += &note("spot", on, when, "'a' || new.id, 'place', ''", 1);
        let setting = "'app', 'setting', new.key";
        sql += &note("setting", "INSERT ON settings", OURS, setting, 1);
        let on = "UPDATE OF value ON settings";
        sql += &note("reset", on, OURS, setting, 1);
        sql += &settings_known();
        db.execute_batch(&format!("{sql}PRAGMA user_version = 7; COMMIT;"))?;
    }
    let view = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    view.pragma_update(None, "busy_timeout", 10_000)?;
    let _ = STATE.set(State {
        db: Mutex::new(db),
        view: Mutex::new(view),
        data: data.into(),
        cache: cache.into(),
    });
    Ok(())
}

/// Has the settings that go with the account sent, unless the server knows
/// them: nobody remembers when they were made.
pub fn settings_known() -> String {
    format!(
        "INSERT OR IGNORE INTO sync SELECT 'app', 'setting', new.key, 1, 1 FROM settings new
            WHERE {OURS} AND EXISTS (SELECT 1 FROM settings WHERE key = 'sync_token');"
    )
}

/// The largest book id named by a cover or download file left on disk.
fn max_file_id(data: &Path) -> i64 {
    ["covers", "books"]
        .iter()
        .filter_map(|dir| std::fs::read_dir(data.join(dir)).ok())
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.trim_start_matches('.')
                .split('.')
                .next()?
                .parse::<i64>()
                .ok()
        })
        .max()
        .unwrap_or(0)
}

fn state() -> &'static State {
    STATE.get().expect("init was not called")
}

/// The connection that writes.
pub fn db() -> MutexGuard<'static, Connection> {
    state().db.lock().unwrap_or_else(|e| e.into_inner())
}

/// A second connection for reading, which never waits for a writer.
pub fn view() -> MutexGuard<'static, Connection> {
    state().view.lock().unwrap_or_else(|e| e.into_inner())
}

/// Puts everything into the one file before the app ends, so the next start
/// need not go through the log beside it.
pub fn tidy() {
    if STATE.get().is_some() {
        let _ = db().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }
}

pub fn data_dir() -> &'static Path {
    &state().data
}

/// A folder under the cache folder, created on demand.
pub fn cache_dir(name: &str) -> Result<PathBuf> {
    let dir = state().cache.join(name);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Stored paths are relative when inside the data folder: iOS moves the
/// app's container between launches.
pub fn to_stored(path: &Path) -> String {
    path.strip_prefix(data_dir())
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

pub fn from_stored(path: &str) -> PathBuf {
    data_dir().join(path)
}

pub fn setting(key: &str) -> Option<String> {
    let view = view();
    let mut stmt = view
        .prepare_cached("SELECT value FROM settings WHERE key = ?")
        .ok()?;
    stmt.query_row([key], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

pub fn set_setting(key: &str, value: &str) -> Result<()> {
    db().execute(
        "INSERT OR REPLACE INTO settings VALUES (?, ?)",
        [key, value],
    )?;
    Ok(())
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Replaces what is indexed for one document part.
pub fn index(db: &Connection, doc: &str, part: &str, title: &str, body: &str) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO search_rows(title, body, doc, part) VALUES (?, ?, ?, ?)
         ON CONFLICT(doc, part) DO UPDATE SET title=excluded.title, body=excluded.body
         WHERE title != excluded.title OR body != excluded.body",
    )?
    .execute([title, body, doc, part])?;
    Ok(())
}

/// Turns typed words into an FTS5 query: every word must match, the last as a prefix.
pub fn fts_query(q: &str) -> String {
    let words: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect();
    if words.is_empty() {
        String::new()
    } else {
        words.join(" ") + "*"
    }
}

pub struct Hit {
    /// 'a<article id>' or 'b<book id>'.
    pub doc: String,
    /// The chapter counted from 1, or empty for title, author and description.
    pub part: String,
    pub title: String,
    pub row: i64,
}

/// Articles and books matching `q`, best first.
pub fn search(q: &str) -> Result<Vec<Hit>> {
    let query = fts_query(q);
    if query.is_empty() {
        return Ok(vec![]);
    }
    let view = view();
    let mut stmt = view.prepare_cached(
        "SELECT r.doc, r.part, r.title, r.id FROM
            (SELECT rowid, bm25(search, 8.0, 1.0) AS rank FROM search WHERE search MATCH ? ORDER BY rank LIMIT 100) s
         JOIN search_rows r ON r.id = s.rowid
         -- Not a book without a file: see `take_in` in library.rs.
         WHERE NOT EXISTS (SELECT 1 FROM books b WHERE b.id = CAST(substr(r.doc, 2) AS INTEGER)
            AND r.doc = 'b' || b.id AND b.path IS NULL AND b.remote IS NULL)
         ORDER BY s.rank",
    )?;
    let rows = stmt.query_map([query], |r| {
        Ok(Hit {
            doc: r.get(0)?,
            part: r.get(1)?,
            title: r.get(2)?,
            row: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The words around a hit. Asked for only when the hit comes on screen.
pub fn snippet(q: &str, row: i64) -> Result<String> {
    let view = view();
    let mut stmt = view.prepare_cached("SELECT body FROM search_rows WHERE id = ?")?;
    let around: Option<String> =
        stmt.query_row([row], |r| Ok(around(q, r.get_ref(0)?.as_str()?)))?;
    if let Some(around) = around {
        return Ok(around);
    }
    // Matched some other way: without its accents, or in the title only.
    let mut stmt = view.prepare_cached(
        "SELECT snippet(search, 1, '', '', '…', 16) FROM search WHERE search MATCH ? AND rowid = ?",
    )?;
    Ok(stmt.query_row(params![fts_query(q), row], |r| r.get(0))?)
}

/// Some words of `body` from shortly before the first word of `q` on.
fn around(q: &str, body: &str) -> Option<String> {
    let mut words = q.split(|c: char| !c.is_alphanumeric());
    let word = words.find(|w| !w.is_empty())?.to_ascii_lowercase();
    let part = words.all(str::is_empty); // the last word may still be growing
    let lower = body.to_ascii_lowercase();
    let whole = |at: &usize| {
        let after = &lower[at + word.len()..];
        !lower[..*at].ends_with(char::is_alphanumeric)
            && (part || !after.starts_with(char::is_alphanumeric))
    };
    let at = lower.match_indices(&word).map(|m| m.0).find(whole)?;
    let before = body[..at].rmatch_indices(char::is_whitespace);
    let from = before.map(|m| m.0 + m.1.len()).nth(4).unwrap_or(0);
    let mut out = String::from(if from > 0 { "…" } else { "" });
    let mut words = body[from..].split_whitespace();
    for word in words.by_ref().take(16) {
        out.push_str(word);
        out.push(' ');
    }
    out.pop();
    out.push_str(if words.next().is_some() { "…" } else { "" });
    Some(out)
}
