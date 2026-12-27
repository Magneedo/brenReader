//! Places for feeds, for an empty server and for each new account, and the
//! password for apps.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

use super::conf::{Conf, SYSTEM, USER};
use super::{Rss, User, crypt, is_name};
use crate::http::Status;
use crate::util;

/// Feeds and articles of one account.
const TABLES: &str = "
CREATE TABLE category (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, name VARCHAR(191) NOT NULL, kind SMALLINT DEFAULT 0,
    lastUpdate BIGINT DEFAULT 0, error BIGINT DEFAULT 0, attributes TEXT, UNIQUE (name));
CREATE TABLE feed (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, url VARCHAR(32768) NOT NULL, kind SMALLINT DEFAULT 0,
    category INTEGER DEFAULT 0, name VARCHAR(191) NOT NULL, website VARCHAR(32768), description TEXT,
    lastUpdate BIGINT DEFAULT 0, priority TINYINT(2) NOT NULL DEFAULT 10, pathEntries VARCHAR(4096) DEFAULT NULL,
    httpAuth VARCHAR(1024) DEFAULT NULL, error BIGINT DEFAULT 0, ttl INT NOT NULL DEFAULT 0, attributes TEXT,
    cache_nbEntries INT DEFAULT 0, cache_nbUnreads INT DEFAULT 0,
    FOREIGN KEY (category) REFERENCES category(id) ON DELETE SET NULL ON UPDATE CASCADE);
CREATE INDEX feed_name_index ON feed(name);
CREATE INDEX feed_priority_index ON feed(priority);
CREATE TABLE entry (
    id BIGINT NOT NULL, guid VARCHAR(767) NOT NULL, title VARCHAR(8192) NOT NULL, author VARCHAR(1024),
    content TEXT, link VARCHAR(16383) NOT NULL, date BIGINT, lastSeen BIGINT DEFAULT 0, lastModified BIGINT,
    lastUserModified BIGINT, hash BINARY(16), is_read BOOLEAN NOT NULL DEFAULT 0,
    is_favorite BOOLEAN NOT NULL DEFAULT 0, id_feed INTEGER, tags VARCHAR(2048), attributes TEXT,
    PRIMARY KEY (id), UNIQUE (id_feed, guid),
    FOREIGN KEY (id_feed) REFERENCES feed(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE INDEX entry_is_favorite_index ON entry(is_favorite);
CREATE INDEX entry_is_read_index ON entry(is_read);
CREATE INDEX entry_lastSeen_index ON entry(lastSeen);
CREATE INDEX entry_last_modified_index ON entry(lastModified);
CREATE INDEX entry_last_user_modified_index ON entry(lastUserModified);
CREATE INDEX entry_feed_read_index ON entry(id_feed, is_read);
CREATE TABLE entrytmp (
    id BIGINT NOT NULL, guid VARCHAR(767) NOT NULL, title VARCHAR(8192) NOT NULL, author VARCHAR(1024),
    content TEXT, link VARCHAR(16383) NOT NULL, date BIGINT, lastSeen BIGINT DEFAULT 0, hash BINARY(16),
    is_read BOOLEAN NOT NULL DEFAULT 0, is_favorite BOOLEAN NOT NULL DEFAULT 0, id_feed INTEGER,
    tags VARCHAR(2048), attributes TEXT, PRIMARY KEY (id), UNIQUE (id_feed, guid),
    FOREIGN KEY (id_feed) REFERENCES feed(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE INDEX entrytmp_date_index ON entrytmp(date);
CREATE TABLE tag (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, name VARCHAR(191) NOT NULL, attributes TEXT, UNIQUE (name));
CREATE TABLE entrytag (
    id_tag INTEGER, id_entry BIGINT, PRIMARY KEY (id_tag, id_entry),
    FOREIGN KEY (id_tag) REFERENCES tag(id) ON DELETE CASCADE ON UPDATE CASCADE,
    FOREIGN KEY (id_entry) REFERENCES entry(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE INDEX entrytag_id_entry_index ON entrytag(id_entry);
INSERT INTO category (id, name) VALUES (1, 'Uncategorized');";

/// Fills a folder in which nothing is yet.
pub fn begin(data: &Path) -> Result<()> {
    if ["config.json", "config.json.bak", "users"].iter().any(|f| data.join(f).exists()) {
        return Ok(());
    }
    let users = data.join("users");
    fs::create_dir_all(&users).with_context(|| format!("cannot make {}", users.display()))?;
    let mut system = Conf::new(&data.join("config.json"), SYSTEM)?;
    system.all.put("salt", util::token(40));
    system.all.put("title", "brenReader".to_string());
    system.all.put("api_enabled", true);
    system.save()
}

/// A place for somebody new, whose folder is called like them as far as a
/// folder can be.
pub fn add(app: &Rss, name: &str) -> Result<String> {
    let mut plain: String = name.chars().map(|c| if is_name(&format!("a{c}")) { c } else { '_' }).collect();
    plain.truncate(30);
    let plain = plain.trim_start_matches(['.', '-', '@', '_']);
    let plain = if plain.is_empty() { "reader" } else { plain };
    let users = app.data.join("users");
    // Two names must differ on every file system and for every app.
    let taken: Vec<String> = fs::read_dir(&users)?
        .filter_map(|f| Some(f.ok()?.file_name().to_string_lossy().to_lowercase()))
        .collect();
    let name = (1..1000)
        .map(|n| if n == 1 { plain.to_string() } else { format!("{plain}{n}") })
        .find(|n| !taken.contains(&n.to_lowercase()))
        .context("no name is left")?;
    // Made aside, so that nobody finds half of it.
    let new = users.join(format!(".{name}.new"));
    match fs::remove_dir_all(&new) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
        _ => fs::create_dir(&new)?,
    }
    let db = Connection::open(new.join("db.sqlite"))?;
    db.execute_batch(&format!("BEGIN; {TABLES} COMMIT;"))?;
    db.close().map_err(|e| e.1)?;
    Conf::new(&new.join("config.json"), USER)?.save()?;
    fs::rename(&new, users.join(&name))?;
    if app.names()?.len() == 1 {
        app.change(|all| all.put("default_user", name.clone()))?;
    }
    Ok(name)
}

/// Deletes somebody's feeds with all that belongs to them.
pub fn remove(app: &Rss, name: &str) -> Result<()> {
    let Some(user) = app.user(name)? else { return Ok(()) };
    // First out of sight: a round of feeds may still hold the files.
    let gone = user.dir.with_file_name(format!(".{name}.gone"));
    fs::rename(&user.dir, &gone)?;
    super::lock(&app.users).remove(name);
    if app.system()?.get("default_user").str() == name {
        let next = app.names()?.into_iter().next().unwrap_or("_".into());
        app.change(|all| all.put("default_user", next))?;
    }
    Ok(fs::remove_dir_all(gone)?)
}

/// Sets the password for apps that speak Google Reader or Fever; "" for none.
pub fn app_word(user: &User, word: &str) -> Result<()> {
    if !word.is_empty() && (word.chars().count() < 8 || word.len() > 72 || word.trim() != word) {
        bail!(Status(400));
    }
    let (mut hash, mut key) = (String::new(), String::new());
    if !word.is_empty() {
        hash = crypt::hash(word).context("the password cannot be stored")?;
        key = util::md5(format!("{}:{word}", user.name).as_bytes());
    }
    user.change(|all| {
        all.put("apiPasswordHash", hash);
        all.put("feverKey", key);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_nothing() {
        let data = std::env::temp_dir().join(format!("brenreader-{}", util::token(8)));
        begin(&data).unwrap();
        let app = Rss::load(&data).unwrap();
        let salt = app.system().unwrap().get("salt").text();
        begin(&data).unwrap();
        assert_eq!((salt.len(), app.system().unwrap().get("salt").text()), (40, salt));
        for (name, to) in [("Ann", "Ann"), ("ann", "ann2"), ("Jörg W.", "J_rg_W."), ("../..", "reader")] {
            assert_eq!(add(&app, name).unwrap(), to);
        }
        assert_eq!(app.system().unwrap().get("default_user").str(), "Ann");
        let ann = app.user("Ann").unwrap().unwrap();
        let n: i64 = ann.db().query_row("SELECT count(*) FROM category", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        app_word(&ann, "for apps only").unwrap();
        let key = util::md5(b"Ann:for apps only");
        assert_eq!(app.fever(&key).unwrap().unwrap().name, "Ann");
        assert!(app_word(&ann, "short").is_err() && app.fever("").unwrap().is_none());
        remove(&app, "Ann").unwrap();
        assert!(app.fever(&key).unwrap().is_none() && app.names().unwrap().len() == 3);
        assert_ne!(app.system().unwrap().get("default_user").str(), "Ann");
        fs::remove_dir_all(data).unwrap();
    }
}
