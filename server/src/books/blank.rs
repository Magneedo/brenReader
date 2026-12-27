//! What an empty data folder starts with: a library without books, and the file
//! of what people do with it.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};

use super::Settings;
use super::people::{self, SWITCHES};
use crate::add;
use crate::util;

/// Makes the files that are missing. A users' file without its library is a disk
/// that is not there, and nothing to start over with.
pub fn make(library: &Path, config: &Path) -> Result<()> {
    let (books, users) = (library.join("metadata.db"), config.join("app.db"));
    match (books.exists(), users.exists()) {
        (true, true) => return Ok(()),
        (false, true) => bail!("{} is not there, though {} knows it", books.display(), users.display()),
        _ => {}
    }
    if !books.exists() {
        file(&books, &tables(), |_| Ok(()))?;
    }
    file(&users, USERS, |db| {
        // Popular, authors, series and so on in the lists of apps, all of them.
        let sees: i64 = SWITCHES.iter().map(|s| s.0).sum();
        db.execute(
            "INSERT INTO settings (config_title, config_books_per_page,
                config_random_books, config_authors_max, config_title_regex, config_uploading,
                config_anonbrowse, config_public_reg, config_kobo_sync, config_kobo_proxy, config_default_role,
                config_default_show, config_default_language, config_upload_formats, config_embed_metadata,
                config_password_policy, config_password_min_length)
             VALUES ('brenReader', 60, 4, 0, ?, 1, 0, 0, 0, 0, ?, ?, 'all', ?, 1, 1, 8)",
            params![
                Settings::rule("A,An,The,Der,Die,Das,Ein,Eine,Le,La,Les,Un,Une"),
                people::DOWNLOAD | people::VIEW | people::PASSWORD,
                sees,
                "epub,kepub,pdf,cbz,cbt,cbr,cb7,azw,azw3,mobi,prc,lit,fb2,djvu,djv,doc,docx,odt,rtf,html,txt,\
                 mp3,mp4,m4a,m4b,ogg,opus,flac,wav",
            ],
        )?;
        db.execute("INSERT INTO registration (domain, allow) VALUES ('%.%', 1)", []).map(|_| ())
    })
}

/// A new file, whole or not at all.
fn file(path: &Path, tables: &str, fill: impl FnOnce(&Connection) -> rusqlite::Result<()>) -> Result<()> {
    let folder = path.parent().context("odd path")?;
    std::fs::create_dir_all(folder).with_context(|| format!("cannot make {}", folder.display()))?;
    let new = path.with_extension(format!("new-{}", util::hex(&util::random::<4>())));
    let make = || -> Result<()> {
        let db = Connection::open(&new)?;
        db.execute_batch(&format!("BEGIN;{tables}"))?;
        fill(&db)?;
        db.execute_batch("COMMIT")?;
        Ok(())
    };
    make().inspect_err(|_| drop(std::fs::remove_file(&new)))?;
    std::fs::rename(&new, path)?;
    println!("made {}", path.display());
    Ok(())
}

/// What books have several of: table, the column that links to it, the columns
/// of its own.
const LISTS: [(&str, &str, &str); 6] = [
    ("authors", "author", "name TEXT NOT NULL COLLATE NOCASE, sort TEXT COLLATE NOCASE"),
    ("publishers", "publisher", "name TEXT NOT NULL COLLATE NOCASE"),
    ("ratings", "rating", "rating INTEGER CHECK(rating > -1 AND rating < 11)"),
    ("series", "series", "name TEXT NOT NULL COLLATE NOCASE, sort TEXT COLLATE NOCASE"),
    ("tags", "tag", "name TEXT NOT NULL COLLATE NOCASE"),
    ("languages", "lang_code", "lang_code TEXT NOT NULL COLLATE NOCASE"),
];

/// The tables of a library.
fn tables() -> String {
    let mut out = String::from(LIBRARY);
    for (table, column, own) in LISTS {
        let link = format!("books_{table}_link");
        let name = own.split(' ').next().unwrap_or("");
        let order = if table == "languages" { "item_order INTEGER NOT NULL DEFAULT 0, " } else { "" };
        add!(
            out,
            "CREATE TABLE {table} (id INTEGER PRIMARY KEY, {own}, UNIQUE ({name}));
             CREATE TABLE {link} (id INTEGER PRIMARY KEY, book INTEGER NOT NULL REFERENCES books (id) ON DELETE CASCADE,
                 {column} INTEGER NOT NULL REFERENCES {table} (id), {order}UNIQUE (book, {column}));
             CREATE INDEX {link}_idx ON {link} ({column});"
        );
    }
    for (when, what) in [("insert", "INSERT"), ("update", "UPDATE")] {
        add!(
            out,
            "CREATE TRIGGER series_{when} AFTER {what} ON series BEGIN
                 UPDATE series SET sort = title_sort(NEW.name) WHERE id = NEW.id; END;"
        );
    }
    out
}

const LIBRARY: &str = "
CREATE TABLE books (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL DEFAULT 'Unknown' COLLATE NOCASE,
    sort TEXT COLLATE NOCASE, timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP, pubdate TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    series_index REAL NOT NULL DEFAULT 1.0, author_sort TEXT COLLATE NOCASE, path TEXT NOT NULL DEFAULT '', uuid TEXT,
    has_cover BOOL DEFAULT 0, last_modified TIMESTAMP NOT NULL DEFAULT '2000-01-01 00:00:00+00:00');
CREATE TABLE data (id INTEGER PRIMARY KEY, book INTEGER NOT NULL REFERENCES books (id) ON DELETE CASCADE,
    format TEXT NOT NULL COLLATE NOCASE, uncompressed_size INTEGER NOT NULL, name TEXT NOT NULL, UNIQUE (book, format));
CREATE TABLE comments (id INTEGER PRIMARY KEY, book INTEGER NOT NULL REFERENCES books (id) ON DELETE CASCADE,
    text TEXT NOT NULL COLLATE NOCASE, UNIQUE (book));
CREATE TABLE identifiers (id INTEGER PRIMARY KEY, book INTEGER NOT NULL REFERENCES books (id) ON DELETE CASCADE,
    type TEXT NOT NULL DEFAULT 'isbn' COLLATE NOCASE, val TEXT NOT NULL COLLATE NOCASE, UNIQUE (book, type));
CREATE INDEX books_idx ON books (sort COLLATE NOCASE);
CREATE INDEX authors_idx ON books (author_sort COLLATE NOCASE);
CREATE INDEX formats_idx ON data (format);
CREATE TRIGGER books_insert AFTER INSERT ON books BEGIN
    UPDATE books SET sort = title_sort(NEW.title), uuid = uuid4() WHERE id = NEW.id; END;
CREATE TRIGGER books_update AFTER UPDATE ON books BEGIN
    UPDATE books SET sort = title_sort(NEW.title) WHERE id = NEW.id AND OLD.title <> NEW.title; END;";

/// What people do with the library, and its settings.
const USERS: &str = "
CREATE TABLE user (id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, name VARCHAR(64), email VARCHAR(120), role SMALLINT,
    sidebar_view INTEGER, default_language VARCHAR(3),
    denied_tags VARCHAR, allowed_tags VARCHAR, view_settings JSON, kobo_only_shelves_sync INTEGER, UNIQUE (name), UNIQUE (email));
CREATE TABLE shelf (id INTEGER NOT NULL PRIMARY KEY, uuid VARCHAR, name VARCHAR, is_public INTEGER,
    user_id INTEGER REFERENCES user (id), kobo_sync BOOLEAN, created DATETIME, last_modified DATETIME);
CREATE TABLE book_shelf_link (id INTEGER NOT NULL PRIMARY KEY, book_id INTEGER, \"order\" INTEGER,
    shelf INTEGER REFERENCES shelf (id), date_added DATETIME);
CREATE TABLE shelf_archive (id INTEGER NOT NULL PRIMARY KEY, uuid VARCHAR, user_id INTEGER REFERENCES user (id),
    last_modified DATETIME);
CREATE TABLE book_read_link (id INTEGER NOT NULL PRIMARY KEY, book_id INTEGER, user_id INTEGER REFERENCES user (id),
    read_status INTEGER NOT NULL, last_modified DATETIME, last_time_started_reading DATETIME,
    times_started_reading INTEGER NOT NULL);
CREATE TABLE bookmark (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER,
    format VARCHAR COLLATE NOCASE, bookmark_key VARCHAR);
CREATE TABLE archived_book (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER,
    is_archived BOOLEAN, last_modified DATETIME);
CREATE TABLE downloads (id INTEGER NOT NULL PRIMARY KEY, book_id INTEGER, user_id INTEGER REFERENCES user (id));
CREATE TABLE kobo_reading_state (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER,
    last_modified DATETIME, priority_timestamp DATETIME);
CREATE TABLE kobo_bookmark (id INTEGER NOT NULL PRIMARY KEY,
    kobo_reading_state_id INTEGER REFERENCES kobo_reading_state (id), last_modified DATETIME, location_source VARCHAR,
    location_type VARCHAR, location_value VARCHAR, progress_percent FLOAT, content_source_progress_percent FLOAT);
CREATE TABLE kobo_statistics (id INTEGER NOT NULL PRIMARY KEY,
    kobo_reading_state_id INTEGER REFERENCES kobo_reading_state (id), last_modified DATETIME,
    remaining_time_minutes INTEGER, spent_reading_minutes INTEGER);
CREATE TABLE kobo_synced_books (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER);
CREATE TABLE remote_auth_token (id INTEGER NOT NULL PRIMARY KEY, auth_token VARCHAR, user_id INTEGER REFERENCES user (id),
    verified BOOLEAN, expiration DATETIME, token_type INTEGER, UNIQUE (auth_token));
CREATE TABLE registration (id INTEGER NOT NULL PRIMARY KEY, domain VARCHAR, allow INTEGER);
CREATE TABLE settings (id INTEGER NOT NULL PRIMARY KEY, config_title VARCHAR,
    config_books_per_page INTEGER, config_random_books INTEGER, config_authors_max INTEGER,
    config_title_regex VARCHAR, config_uploading SMALLINT, config_anonbrowse SMALLINT, config_public_reg SMALLINT,
    config_kobo_sync BOOLEAN, config_kobo_proxy BOOLEAN, config_default_role SMALLINT, config_default_show SMALLINT,
    config_default_language VARCHAR(3), config_denied_tags VARCHAR,
    config_allowed_tags VARCHAR, config_upload_formats VARCHAR, config_unicode_filename BOOLEAN,
    config_embed_metadata BOOLEAN, config_password_policy BOOLEAN, config_password_min_length INTEGER,
    config_password_number BOOLEAN, config_password_lower BOOLEAN, config_password_upper BOOLEAN,
    config_password_character BOOLEAN, config_password_special BOOLEAN, config_googlebooks_api_key VARCHAR DEFAULT '');";
