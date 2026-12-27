//! A user's database: categories, feeds, articles and labels. Titles, names and
//! addresses are stored escaped for HTML.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use super::conf::Val;
use super::query::{self, Query};
use crate::{add, clean, db, time};

/// Priorities: where a feed's articles show up.
pub const HIDDEN: i64 = -10;
pub const ALONE: i64 = -5;
pub const CATEGORY: i64 = 0;
pub const MAIN: i64 = 10;
pub const IMPORTANT: i64 = 20;

/// The category that always exists.
pub const DEFAULT: i64 = 1;
pub const DEFAULT_NAME: &str = "Uncategorized";

/// Bits of a wanted state. A pair of bits both set asks for nothing.
pub const READ: i64 = 1;
pub const UNREAD: i64 = 2;
pub const STAR: i64 = 4;
pub const NO_STAR: i64 = 8;
pub const OR_UNREAD: i64 = 32;
pub const OR_STAR: i64 = 64;

/// Names may have this many bytes.
const NAME: usize = 191;

#[derive(Clone, Debug, Default)]
pub struct Category {
    pub id: i64,
    pub name: String,
    /// 2 when its feeds come from a list elsewhere.
    pub kind: i64,
    pub updated: i64,
    pub error: i64,
    pub attrs: Val,
    pub feeds: Vec<Feed>,
}

#[derive(Clone, Debug, Default)]
pub struct Feed {
    pub id: i64,
    pub url: String,
    pub kind: i64,
    pub category: i64,
    pub name: String,
    pub site: String,
    pub about: String,
    pub updated: i64,
    pub priority: i64,
    /// Where the full text stands on a page.
    pub path: String,
    /// "user:password"
    pub auth: String,
    /// Since when it fails.
    pub error: i64,
    /// Seconds between refreshes, 0 for the usual; negative for never.
    pub ttl: i64,
    pub attrs: Val,
    pub total: i64,
    pub unread: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Label {
    pub id: i64,
    pub name: String,
    pub attrs: Val,
    pub total: i64,
    pub unread: i64,
    /// Its newest article.
    pub newest: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Entry {
    /// Microseconds of its arrival.
    pub id: i64,
    pub guid: String,
    pub title: String,
    /// ";A; B"
    pub author: String,
    pub content: String,
    pub link: String,
    pub date: i64,
    pub read: bool,
    pub star: bool,
    pub feed: i64,
    /// "#a #b"
    pub tags: String,
    pub attrs: Val,
    /// Names by number.
    pub labels: Val,
}

impl Feed {
    /// Its name, or where it is, without what may be secret in its address.
    pub fn title(&self) -> &str {
        if !self.name.is_empty() {
            return &self.name;
        }
        let bare = self.url.split_once("://").map_or(&*self.url, |u| u.1);
        let bare = bare.split(['?', '#']).next().unwrap_or("");
        let host = bare.find('/').unwrap_or(bare.len());
        let bare = bare[..host].rfind('@').map_or(bare, |at| &bare[at + 1..]);
        bare.trim_start_matches("www.")
    }

    /// The page it belongs to, or else its own address.
    pub fn home(&self) -> &str {
        if web(&self.site) { &self.site } else { &self.url }
    }

    /// Whether somebody chose its picture.
    pub fn own_icon(&self) -> bool {
        self.attrs.get("customFavicon").yes() && self.attrs.get("customFaviconExt").is_null()
    }
}

pub fn open(path: &Path) -> Result<Connection> {
    let db = db::open(path)?;
    query::install(&db)?;
    Ok(db)
}

pub fn text(row: &Row, i: usize) -> String {
    match row.get_ref(i) {
        Ok(ValueRef::Text(t) | ValueRef::Blob(t)) => String::from_utf8_lossy(t).into_owned(),
        Ok(ValueRef::Integer(n)) => n.to_string(),
        Ok(ValueRef::Real(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn int(row: &Row, i: usize) -> i64 {
    match row.get_ref(i) {
        Ok(ValueRef::Integer(n)) => n,
        Ok(ValueRef::Real(n)) => n as i64,
        Ok(ValueRef::Text(t)) => std::str::from_utf8(t).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0),
        _ => 0,
    }
}

fn attrs(row: &Row, i: usize) -> Val {
    Val::from_json(&text(row, i)).unwrap_or_default()
}

pub fn number(db: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<i64> {
    Ok(db.prepare_cached(sql)?.query_row(args, |r| Ok(int(r, 0))).optional()?.unwrap_or(0))
}

/// The first `most` bytes, without half a letter at the end.
pub fn head(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

// ------------------------------------------------------ categories and feeds

const FEED: &str = "id,url,kind,category,name,website,description,lastUpdate,priority,pathEntries,httpAuth,\
    error,ttl,attributes,cache_nbEntries,cache_nbUnreads";

fn feed(r: &Row) -> rusqlite::Result<Feed> {
    let auth = crate::util::unb64(text(r, 10)).unwrap_or_default();
    Ok(Feed {
        id: int(r, 0),
        url: text(r, 1),
        kind: int(r, 2),
        category: int(r, 3).max(DEFAULT),
        name: text(r, 4),
        site: text(r, 5),
        about: text(r, 6),
        updated: int(r, 7),
        priority: int(r, 8),
        path: text(r, 9),
        auth: String::from_utf8_lossy(&auth).into_owned(),
        error: int(r, 11),
        ttl: int(r, 12),
        attrs: attrs(r, 13),
        total: int(r, 14),
        unread: int(r, 15),
    })
}

fn category(r: &Row) -> rusqlite::Result<Category> {
    let id = int(r, 0);
    let name = if id == DEFAULT { DEFAULT_NAME.to_string() } else { text(r, 1) };
    let (kind, updated, error) = (int(r, 2), int(r, 3), int(r, 4));
    Ok(Category { id, name, kind, updated, error, attrs: attrs(r, 5), feeds: vec![] })
}

/// All categories with their feeds, in the order people see them.
pub fn tree(db: &Connection) -> Result<Vec<Category>> {
    let mut all = categories(db)?;
    let mut stm = db.prepare_cached(&format!("SELECT {FEED} FROM feed"))?;
    for found in stm.query_map([], feed)? {
        let found = found?;
        let at = all.iter().position(|c| c.id == found.category).unwrap_or(0);
        if let Some(category) = all.get_mut(at) {
            category.feeds.push(found);
        }
    }
    all.iter_mut().for_each(|c| c.feeds.sort_by_cached_key(|f| order(f.title())));
    Ok(all)
}

pub fn categories(db: &Connection) -> Result<Vec<Category>> {
    let mut stm = db.prepare_cached("SELECT id,name,kind,lastUpdate,error,attributes FROM category")?;
    let mut all = stm.query_map([], category)?.collect::<rusqlite::Result<Vec<_>>>()?;
    all.sort_by_cached_key(|c| (c.attrs.get("position").int().unwrap_or(i64::MAX), order(&c.name)));
    Ok(all)
}

/// Sorts names the way people do: small and capital letters together, accents
/// after their letters, numbers by value.
pub fn order(name: &str) -> (Vec<u32>, String) {
    const MARKS: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    const LETTERS: [&str; 13] = [
        "aàáâãäåāăą",
        "cçćĉċč",
        "dďđ",
        "eèéêëēĕėęě",
        "gĝğġģ",
        "iìíîïĩīĭįı",
        "lĺļľŀł",
        "nñńņň",
        "oòóôõöøōŏő",
        "rŕŗř",
        "sśŝşšș",
        "tţťŧț",
        "uùúûüũūŭůűų",
    ];
    let mut key = Vec::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(mut digit) = c.to_digit(10) {
            // The number of digits comes first, so that 9 < 10.
            let at = key.len();
            key.push(0x100);
            loop {
                if digit > 0 || key.len() > at + 1 {
                    key.push(digit);
                }
                match chars.next_if(char::is_ascii_digit) {
                    Some(c) => digit = c as u32 - '0' as u32,
                    None => break,
                }
            }
            key[at] += (key.len() - at) as u32;
            continue;
        }
        let small = c.to_lowercase().next().unwrap_or(c);
        let plain = LETTERS.iter().find(|l| !small.is_ascii() && l.contains(small));
        key.push(match plain.and_then(|l| l.chars().next()).unwrap_or(small) {
            c if c.is_whitespace() => 1,
            c => MARKS.find(c).map_or(c as u32 + 0x10_0000, |at| at as u32 + 2),
        });
    }
    let swapped = |c: char| if c.is_lowercase() { c.to_uppercase().next() } else { c.to_lowercase().next() };
    (key, name.chars().filter_map(swapped).collect())
}

pub fn feed_by_id(db: &Connection, id: i64) -> Result<Option<Feed>> {
    let mut stm = db.prepare_cached(&format!("SELECT {FEED} FROM feed WHERE id=?"))?;
    Ok(stm.query_row([id], feed).optional()?)
}

pub fn feed_by_url(db: &Connection, url: &str) -> Result<Option<Feed>> {
    let mut stm = db.prepare_cached(&format!("SELECT {FEED} FROM feed WHERE url=? ORDER BY id LIMIT 1"))?;
    Ok(stm.query_row([url], feed).optional()?)
}

pub fn feeds(db: &Connection) -> Result<Vec<Feed>> {
    let mut stm = db.prepare_cached(&format!("SELECT {FEED} FROM feed ORDER BY id"))?;
    Ok(stm.query_map([], feed)?.collect::<rusqlite::Result<_>>()?)
}

/// Stores a feed: a new one when its number is 0. Its state (last refresh,
/// counts) is not touched.
pub fn save_feed(db: &Connection, f: &mut Feed) -> Result<()> {
    f.name = head(f.name.trim(), NAME).to_string();
    f.path = head(&f.path, 4096).to_string();
    let (auth, attrs) = (crate::util::b64(f.auth.as_bytes()), f.attrs.json());
    let attrs = if f.attrs.is_null() { "[]".to_string() } else { attrs };
    let args = params![
        f.url, f.kind, f.category, f.name, f.site, f.about, f.priority, f.path, auth, f.ttl, attrs, f.id
    ];
    if f.id == 0 {
        db.prepare_cached(
            "INSERT INTO feed(url,kind,category,name,website,description,priority,pathEntries,httpAuth,ttl,\
             attributes,lastUpdate,error) SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,0,0 WHERE ?12=0",
        )?
        .execute(args)?;
        f.id = db.last_insert_rowid();
    } else {
        db.prepare_cached(
            "UPDATE feed SET url=?1,kind=?2,category=?3,name=?4,website=?5,description=?6,priority=?7,\
             pathEntries=?8,httpAuth=?9,ttl=?10,attributes=?11 WHERE id=?12",
        )?
        .execute(args)?;
    }
    Ok(())
}

pub fn delete_feed(db: &Connection, id: i64) -> Result<bool> {
    let all = db.unchecked_transaction()?;
    db.execute("DELETE FROM entrytmp WHERE id_feed=?", [id])?;
    let gone = db.execute("DELETE FROM feed WHERE id=?", [id])? > 0;
    all.commit()?;
    Ok(gone)
}

/// Deletes a feed's articles and forgets when it was fetched.
pub fn empty_feed(db: &Connection, id: i64) -> Result<()> {
    let all = db.unchecked_transaction()?;
    db.execute("DELETE FROM entry WHERE id_feed=?", [id])?;
    db.execute("DELETE FROM entrytmp WHERE id_feed=?", [id])?;
    db.execute("UPDATE feed SET cache_nbEntries=0,cache_nbUnreads=0,lastUpdate=0 WHERE id=?", [id])?;
    Ok(all.commit()?)
}

/// Counts anew what the feeds hold.
pub fn recount(db: &Connection) -> Result<()> {
    let sql = "UPDATE feed SET cache_nbEntries=n, cache_nbUnreads=u FROM (SELECT f.id AS i,\
        (SELECT count(*) FROM entry e WHERE e.id_feed=f.id) AS n,\
        (SELECT count(*) FROM entry e WHERE e.id_feed=f.id AND e.is_read=0) AS u FROM feed f)\
        WHERE id=i AND (cache_nbEntries IS NOT n OR cache_nbUnreads IS NOT u)";
    db.prepare_cached(sql)?.execute([])?;
    Ok(())
}

pub fn category_by_name(db: &Connection, name: &str) -> Result<Option<Category>> {
    let sql = "SELECT id,name,kind,lastUpdate,error,attributes FROM category WHERE CASE WHEN ?1=?2 THEN id=?3 ELSE name=?1 END";
    Ok(db.prepare_cached(sql)?.query_row(params![name, DEFAULT_NAME, DEFAULT], category).optional()?)
}

/// Stores a category: a new one when its number is 0. False when the name is
/// taken, by another one or by a label.
pub fn save_category(db: &Connection, c: &mut Category) -> Result<bool> {
    c.name = head(c.name.trim(), NAME).to_string();
    let attrs = if c.attrs.is_null() { "[]".to_string() } else { c.attrs.json() };
    let taken = "SELECT count(*) FROM (SELECT 1 FROM tag WHERE name=?1 UNION ALL SELECT 1 FROM category WHERE name=?1 AND id<>?2)";
    if c.name.is_empty() || number(db, taken, params![c.name, c.id])? > 0 {
        return Ok(false);
    }
    if c.id == 0 {
        let sql = "INSERT INTO category(name,kind,attributes) VALUES(?,?,?)";
        db.execute(sql, params![c.name, c.kind, attrs])?;
        c.id = db.last_insert_rowid();
    } else {
        let sql = "UPDATE category SET name=?,kind=?,attributes=? WHERE id=?";
        db.execute(sql, params![c.name, c.kind, attrs, c.id])?;
    }
    Ok(true)
}

/// Deletes a category; its feeds move to the one that always exists.
pub fn delete_category(db: &Connection, id: i64) -> Result<()> {
    let all = db.unchecked_transaction()?;
    db.execute("UPDATE feed SET category=? WHERE category=?", [DEFAULT, id])?;
    db.execute("DELETE FROM category WHERE id=? AND id<>?", [id, DEFAULT])?;
    Ok(all.commit()?)
}

// ------------------------------------------------------------------- labels

pub fn labels(db: &Connection) -> Result<Vec<Label>> {
    let sql = "SELECT t.id,t.name,t.attributes,count(e.id),count(CASE WHEN e.is_read=0 THEN 1 END),max(e.id) FROM tag t \
        LEFT JOIN entrytag et ON et.id_tag=t.id LEFT JOIN entry e ON e.id=et.id_entry GROUP BY t.id ORDER BY t.name";
    let one = |r: &Row| {
        let (total, unread, newest) = (int(r, 3), int(r, 4), int(r, 5));
        Ok(Label { id: int(r, 0), name: text(r, 1), attrs: attrs(r, 2), total, unread, newest })
    };
    let mut all = db.prepare_cached(sql)?.query_map([], one)?.collect::<rusqlite::Result<Vec<_>>>()?;
    all.sort_by_cached_key(|l| order(&l.name));
    Ok(all)
}

pub fn label_by_name(db: &Connection, name: &str) -> Result<Option<i64>> {
    let mut stm = db.prepare_cached("SELECT id FROM tag WHERE name=?")?;
    Ok(stm.query_row([name], |r| r.get(0)).optional()?)
}

/// The label of that name, made when there is none; none when a category has it.
pub fn make_label(db: &Connection, name: &str) -> Result<Option<i64>> {
    let name = head(name.trim(), NAME);
    let sql = "INSERT INTO tag(name,attributes) SELECT ?1,'[]' WHERE ?1<>'' \
        AND NOT EXISTS (SELECT 1 FROM tag WHERE name=?1) AND NOT EXISTS (SELECT 1 FROM category WHERE name=?1)";
    db.execute(sql, [name])?;
    label_by_name(db, name)
}

/// Renames a label. When another one has the name already, both become one.
pub fn rename_label(db: &Connection, id: i64, name: &str) -> Result<bool> {
    let name = head(name.trim(), NAME);
    let all = db.unchecked_transaction()?;
    match label_by_name(db, name)? {
        Some(other) if other != id => {
            db.execute("UPDATE OR IGNORE entrytag SET id_tag=? WHERE id_tag=?", [other, id])?;
            db.execute("DELETE FROM tag WHERE id=?", [id])?;
        }
        _ if name.is_empty() || number(db, "SELECT count(*) FROM category WHERE name=?", [name])? > 0 => {
            return Ok(false);
        }
        _ => _ = db.execute("UPDATE tag SET name=? WHERE id=?", params![name, id])?,
    }
    all.commit()?;
    Ok(true)
}

pub fn delete_label(db: &Connection, id: i64) -> Result<()> {
    let all = db.unchecked_transaction()?;
    db.execute("DELETE FROM entrytag WHERE id_tag=?", [id])?;
    db.execute("DELETE FROM tag WHERE id=?", [id])?;
    Ok(all.commit()?)
}

/// Puts a label on articles or takes it off.
pub fn label_entries(db: &Connection, label: i64, ids: &[i64], on: bool) -> Result<()> {
    let sql = match on {
        true => {
            "INSERT OR IGNORE INTO entrytag(id_tag,id_entry) SELECT ?,id FROM entry WHERE id IN (SELECT value FROM json_each(?))"
        }
        false => "DELETE FROM entrytag WHERE id_tag=? AND id_entry IN (SELECT value FROM json_each(?))",
    };
    db.prepare_cached(sql)?.execute(params![label, format!("[{}]", list(ids))])?;
    Ok(())
}

// ----------------------------------------------------------------- articles

/// Which articles.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Of {
    #[default]
    Main,
    Important,
    /// Also from feeds that only show up in their category.
    All,
    /// Also from feeds that only show up on their own.
    Shown,
    /// Hidden feeds too.
    Every,
    Star,
    Category(i64),
    Feed(i64),
    Label(i64),
    AnyLabel,
    /// Favorites and everything with a label.
    Kept,
}

#[derive(Clone, Debug)]
pub struct Pick<'a> {
    pub of: Of,
    pub state: i64,
    pub query: Option<&'a Query>,
    /// A column and whether it goes up; for categories and feeds a second one.
    pub sort: (&'a str, bool),
    pub then: (&'a str, bool),
    /// The first article wanted, which the page before found out.
    pub from: i64,
    /// Numbers from and to, 0 for no limit.
    pub min: i64,
    pub max: i64,
    pub limit: i64,
    pub skip: i64,
    /// Articles read since this second still count as unread, 0 for none.
    pub since: i64,
}

impl Default for Pick<'_> {
    fn default() -> Self {
        let sort = ("id", false);
        let (of, state, query, from, min, max) = (Of::Main, 0, None, 0, 0, 0);
        let (limit, skip, since) = (-1, 0, 0);
        Pick { of, state, query, sort, then: sort, from, min, max, limit, skip, since }
    }
}

impl Pick<'_> {
    /// Tables and conditions, for reading and for marking alike.
    fn conditions(&self, sql: &mut String, values: &mut Vec<Value>) {
        // A search that names a feed or category shows it although it is hidden.
        let shown = self.query.and_then(Query::reveals).unwrap_or(IMPORTANT);
        let least = |priority: i64| format!("f.priority>={}", priority.min(shown));
        sql.push_str(" FROM entry e JOIN feed f ON f.id=e.id_feed");
        if self.sort.0 == "c.name" {
            sql.push_str(" JOIN category c ON c.id=f.category");
        }
        if let Of::Label(_) = self.of {
            sql.push_str(" JOIN entrytag et ON et.id_entry=e.id");
        }
        sql.push_str(" WHERE ");
        match self.of {
            Of::Main => sql.push_str(&least(MAIN)),
            Of::Important => sql.push_str(&least(IMPORTANT)),
            Of::All => sql.push_str(&least(CATEGORY)),
            Of::Shown => sql.push_str(&least(HIDDEN + 1)),
            Of::Every => sql.push('1'),
            Of::Star => add!(sql, "e.is_favorite=1 AND {}", least(HIDDEN + 1)),
            Of::Category(id) => add!(sql, "f.category={id} AND {}", least(CATEGORY)),
            Of::Feed(id) => add!(sql, "e.id_feed={id}"),
            Of::Label(id) => add!(sql, "et.id_tag={id}"),
            Of::AnyLabel => sql.push_str("EXISTS (SELECT 1 FROM entrytag WHERE id_entry=e.id)"),
            Of::Kept => {
                sql.push_str("(e.is_favorite=1 OR EXISTS (SELECT 1 FROM entrytag WHERE id_entry=e.id))")
            }
        }
        let mut state = vec![];
        let mut wants = |yes: i64, no: i64, column: &str| match (self.state & yes != 0, self.state & no != 0)
        {
            (true, false) => state.push(format!("e.{column}=1")),
            (false, true) if self.since > 0 && column == "is_read" => {
                state.push(format!("(e.is_read=0 OR e.lastUserModified>={})", self.since));
            }
            (false, true) => state.push(format!("e.{column}=0")),
            _ => {}
        };
        wants(READ, UNREAD, "is_read");
        wants(STAR, NO_STAR, "is_favorite");
        let mut state = state.join(" AND ");
        for (bit, test) in [(OR_UNREAD, "e.is_read=0"), (OR_STAR, "e.is_favorite=1")] {
            if self.state & bit != 0 {
                add!(state, "{}{test}", if state.is_empty() { "" } else { " OR " });
            }
        }
        if !state.is_empty() {
            add!(sql, " AND ({state})");
        }
        if self.min > 0 {
            add!(sql, " AND e.id>={}", self.min);
        }
        if self.max > 0 {
            add!(sql, " AND e.id<={}", self.max);
        }
        if let Some(query) = self.query.filter(|q| **q != Query::All(vec![])) {
            sql.push_str(" AND ");
            query.sql(sql, values);
        }
    }

    /// The columns to sort by, and whether they go up.
    fn keys(&self) -> Vec<(&'static str, bool)> {
        let column = |name: &str| match name {
            "date" => "e.date",
            "lastModified" => "ifnull(e.lastModified,0)",
            "lastUserModified" => "ifnull(e.lastUserModified,0)",
            "length" => "length(e.content)",
            "link" => "e.link",
            "title" => "e.title COLLATE NOCASE",
            "f.name" => "f.name COLLATE NOCASE",
            "c.name" => "c.name COLLATE NOCASE",
            "rand" => "random()",
            _ => "e.id",
        };
        let (first, up) = (column(self.sort.0), self.sort.1);
        let mut keys = vec![(first, up)];
        if self.sort.0 == "c.name" {
            keys.push((column("f.name"), up));
        }
        if keys[0].0.contains("name") {
            keys.push((column(self.then.0), self.then.1));
        }
        if keys.iter().all(|k| k.0 != "e.id") {
            keys.push(("e.id", up));
        }
        keys
    }

    /// The numbers of the articles, in order.
    pub fn ids(&self, db: &Connection) -> Result<Vec<i64>> {
        let (mut sql, mut values) = (String::from("SELECT e.id"), vec![]);
        self.conditions(&mut sql, &mut values);
        if self.sort.0.starts_with("last") {
            add!(sql, " AND e.{} IS NOT NULL", self.sort.0);
        }
        let keys = self.keys();
        if self.from > 0 && self.sort.0 != "rand" {
            // Behind the first article wanted, or that one itself.
            let mut start = String::new();
            for (i, (key, up)) in keys.iter().enumerate().rev() {
                let sign = if *up { ">" } else { "<" };
                let at = format!(
                    "(SELECT {key} FROM entry e JOIN feed f ON f.id=e.id_feed JOIN category c ON c.id=f.category WHERE e.id={})",
                    self.from
                );
                start = match (*key == "e.id", i + 1 == keys.len()) {
                    (true, true) => format!("e.id{sign}={}", self.from),
                    (true, false) => format!("(e.id{sign}{0} OR (e.id={0} AND {start}))", self.from),
                    _ => format!("({key}{sign}{at} OR ({key}={at} AND {start}))"),
                };
            }
            add!(sql, " AND {start}");
        }
        let by = keys.iter().map(|(key, up)| format!("{key} {}", if *up { "ASC" } else { "DESC" }));
        add!(sql, " ORDER BY {}", by.collect::<Vec<_>>().join(","));
        if self.limit >= 0 || self.skip > 0 {
            add!(sql, " LIMIT {} OFFSET {}", self.limit, self.skip.max(0));
        }
        query::refill();
        let mut stm = db.prepare_cached(&sql)?;
        Ok(stm.query_map(params_from_iter(values), |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Marks them all as read or unread and says how many that changed.
    /// Articles from important feeds can be left alone.
    pub fn mark(&self, db: &Connection, read: bool, below: i64) -> Result<usize> {
        let mut values = vec![Value::Integer(read as i64), Value::Integer(time::now())];
        let mut sql = String::from(
            "UPDATE entry SET is_read=?1,lastUserModified=?2 WHERE is_read<>?1 AND id IN (SELECT e.id",
        );
        self.conditions(&mut sql, &mut values);
        add!(sql, " AND f.priority<{below})");
        query::refill();
        let changed = db.prepare_cached(&sql)?.execute(params_from_iter(values))?;
        if changed > 0 {
            recount(db)?;
        }
        Ok(changed)
    }
}

/// Takes back what `mark` did at that second.
pub fn unmark(db: &Connection, at: i64, read: bool) -> Result<usize> {
    let sql = "UPDATE entry SET is_read=1-is_read,lastUserModified=? WHERE lastUserModified=? AND is_read=?";
    let changed = db.execute(sql, params![time::now(), at, read])?;
    recount(db)?;
    Ok(changed)
}

/// Marks articles as read or unread and says how many that changed.
pub fn mark_read(db: &Connection, ids: &[i64], read: bool) -> Result<usize> {
    let all = db.unchecked_transaction()?;
    let sql = "UPDATE entry SET is_read=?1,lastUserModified=?2 WHERE id=?3 AND is_read<>?1 RETURNING id_feed";
    let (now, mut changed) = (time::now(), HashMap::<i64, i64>::new());
    {
        let mut stm = db.prepare_cached(sql)?;
        for id in ids {
            let feed = stm.query_row(params![read, now, id], |r| Ok(int(r, 0))).optional()?;
            feed.into_iter().for_each(|f| *changed.entry(f).or_default() += 1);
        }
        let mut stm =
            db.prepare_cached("UPDATE feed SET cache_nbUnreads=max(0,cache_nbUnreads+?) WHERE id=?")?;
        for (feed, n) in &changed {
            stm.execute([if read { -n } else { *n }, *feed])?;
        }
    }
    all.commit()?;
    Ok(changed.values().sum::<i64>() as usize)
}

pub fn mark_star(db: &Connection, ids: &[i64], star: bool) -> Result<()> {
    let sql =
        "UPDATE entry SET is_favorite=?,lastUserModified=? WHERE id IN (SELECT value FROM json_each(?))";
    db.prepare_cached(sql)?.execute(params![star, time::now(), format!("[{}]", list(ids))])?;
    Ok(())
}

fn entry(r: &Row) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: int(r, 0),
        guid: text(r, 1),
        title: text(r, 2),
        author: text(r, 3),
        link: text(r, 4),
        date: int(r, 5),
        read: int(r, 6) != 0,
        star: int(r, 7) != 0,
        feed: int(r, 8),
        tags: text(r, 9),
        attrs: attrs(r, 10),
        labels: attrs(r, 11),
        content: text(r, 12),
    })
}

/// Reads articles in the order of these numbers. `text` is what to read of the
/// text: "content", "''" or a part of it.
pub fn entries(db: &Connection, ids: &[i64], text: &str) -> Result<Vec<Entry>> {
    let mut stm = db.prepare_cached(&format!(
        "SELECT e.id,guid,title,author,link,date,is_read,is_favorite,\
         id_feed,tags,attributes,(SELECT json_group_object(t.id,t.name) FROM entrytag et JOIN tag t \
         ON t.id=et.id_tag WHERE et.id_entry=e.id),{text} FROM json_each(?) n JOIN entry e ON e.id=n.value ORDER BY n.key"
    ))?;
    let ids = format!("[{}]", list(ids));
    Ok(stm.query_map([ids], entry)?.collect::<rusqlite::Result<_>>()?)
}

pub fn list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// The newest article of each feed.
pub fn newest(db: &Connection) -> Result<HashMap<i64, i64>> {
    let mut stm = db.prepare_cached("SELECT id_feed,max(id) FROM entry GROUP BY id_feed")?;
    Ok(stm.query_map([], |r| Ok((int(r, 0), int(r, 1))))?.collect::<rusqlite::Result<_>>()?)
}

impl Entry {
    /// The names of the authors.
    pub fn authors(&self) -> Vec<String> {
        if !self.author.contains(';') {
            return parts(&self.author, &[',']).map(str::to_string).collect();
        }
        // These were split first and escaped then.
        parts(&super::plain(&self.author), &[';']).map(super::escape).collect()
    }

    pub fn tags(&self) -> Vec<&str> {
        parts(&self.tags, &['#', ',']).collect()
    }

    /// The title, or what stands in for it.
    pub fn title(&self) -> String {
        titled(&self.title, &self.guid, &self.content)
    }

    /// Its address, or its guid when that is one.
    pub fn link(&self) -> &str {
        if self.link.is_empty() && web(&self.guid) { &self.guid } else { &self.link }
    }

    /// The text with everything attached to it, as other programs get it.
    pub fn full(&self) -> String {
        let mut out = self.content.clone();
        // What the text shows already is not added again.
        let new = |out: &str, url: &str| {
            web(url) && !out.contains(&format!("\"{url}\"")) && !out.contains(&format!("'{url}'"))
        };
        let url = self.attrs.get("thumbnail").get("url").str();
        if new(&out, url) {
            add!(
                out,
                "<figure class=\"enclosure\">\n\t<p class=\"enclosure-content\">\n\t\t\
                 <img class=\"enclosure-thumbnail\" src=\"{url}\" alt=\"\" />\n\t</p>\n</figure>"
            );
        }
        for media in self.attrs.get("enclosures").items() {
            let get = |name: &str| media.get(name).str();
            let (url, title, mime, medium) = (get("url"), get("title"), get("type"), get("medium"));
            if !new(&out, url) {
                continue;
            }
            out.push_str("\n<figure class=\"enclosure\">");
            for small in media.get("thumbnails").items().map(Val::str).filter(|t| web(t)) {
                let img = "img class=\"enclosure-thumbnail\"";
                add!(out, "<p><{img} src=\"{small}\" alt=\"\" title=\"{title}\" /></p>");
            }
            out.push_str("<p class=\"enclosure-content\">");
            let kind = if mime.is_empty() { String::new() } else { super::escape(mime) };
            let kind = if kind.is_empty() { kind } else { format!(" data-type=\"{kind}\"") };
            let plays = ["audio", "video"].into_iter().find(|m| medium == *m || mime.starts_with(m));
            let save = format!("<a download=\"\" href=\"{url}\"");
            if is_image(media) {
                add!(out, "<img src=\"{url}\" alt=\"\" title=\"{title}\" />");
            } else if let Some(tag) = plays {
                let length = media.get("length").int().filter(|n| *n != 0);
                let length = length.map_or(String::new(), |n| format!(" data-length=\"{n}\""));
                add!(out, "<{tag} preload=\"none\" src=\"{url}\"{length}{kind} controls=\"controls\"");
                add!(out, " title=\"{title}\"></{tag}> {save}>💾</a>");
            } else {
                let medium = super::escape(medium);
                let medium = if medium.is_empty() { medium } else { format!(" data-medium=\"{medium}\"") };
                add!(out, "{save}{kind}{medium} title=\"{title}\">💾</a>");
            }
            out.push_str("</p>");
            let credit = media.get("credit");
            for name in credit.items().chain([credit]).map(Val::str).filter(|n| !n.is_empty()) {
                add!(out, "<p class=\"enclosure-credits\">© {name}</p>");
            }
            let about = get("description").replace('\n', "<br />\n").replace("\r<br />\n", "<br />\r\n");
            if !about.is_empty() {
                add!(out, "<figcaption class=\"enclosure-description\">{about}</figcaption>");
            }
            out.push_str("</figure>\n");
        }
        out
    }
}

/// The title of an article, or the first words of its text, or else its guid.
pub fn titled(title: &str, guid: &str, content: &str) -> String {
    if !title.is_empty() && title != guid {
        return title.to_string();
    }
    let words = if title.is_empty() { String::new() } else { clean::words(content) };
    let cut = match words.char_indices().nth(75) {
        Some((at, _)) => format!("{}…", words[..at].trim()),
        None => words,
    };
    if cut.is_empty() { guid.to_string() } else { super::escape(&cut) }
}

fn parts<'a>(text: &'a str, marks: &'a [char]) -> impl Iterator<Item = &'a str> {
    text.split(marks).map(str::trim).filter(|p| !p.is_empty())
}

pub fn web(url: &str) -> bool {
    let start = |s: &str| url.get(..s.len()).is_some_and(|u| u.eq_ignore_ascii_case(s));
    start("https://") || start("http://")
}

/// Whether something attached is a picture.
pub fn is_image(media: &Val) -> bool {
    let (mime, url) = (media.get("type").str(), media.get("url").str());
    let name = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let ending = name.rsplit_once('.').map_or("", |n| n.1);
    media.get("medium").str() == "image"
        || mime.starts_with("image")
        || (mime.is_empty()
            && media.get("length").int().unwrap_or(0) == 0
            && matches!(ending, "avif" | "gif" | "jpg" | "jpeg" | "png" | "svg" | "webp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_order() {
        let mut names = ["b", "a10", "a9", "Ä", "A", "a", "_x", "Z", "a 1", "é", "f", "a09b"];
        names.sort_by_cached_key(|n| order(n));
        assert_eq!(names, ["_x", "a", "A", "Ä", "a 1", "a9", "a09b", "a10", "b", "é", "f", "Z"]);
    }
}
