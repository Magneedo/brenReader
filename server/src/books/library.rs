//! What the library holds: books with everything around them, read with as few
//! queries as a page has lists.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::types::Value;
use rusqlite::{Connection, Row, ToSql};

use super::people::{AUTHOR, CATEGORY, FORMAT, LANGUAGE, PUBLISHER, RATING, SERIES};
use super::{Me, languages};
use crate::{add, time};

/// Where "no date" begins to be one: the empty value is the year 101.
pub const DATED: i64 = -58_000_000_000_000_000;
/// The empty value itself: 0101-01-01.
pub const UNDATED: i64 = -58_979_923_200_000_000;
/// The first moment of the year 1: before everything.
pub const NEVER: i64 = -62_135_596_800_000_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Named {
    pub id: i64,
    pub name: String,
    pub sort: String,
}

#[derive(Clone, Debug, Default)]
pub struct Format {
    /// In capitals.
    pub kind: String,
    pub size: i64,
    /// The file's name without its extension.
    pub name: String,
}

/// Moments are microseconds since 1970.
#[derive(Clone, Debug, Default)]
pub struct Book {
    pub id: i64,
    pub uuid: String,
    pub title: String,
    pub sort: String,
    pub author_sort: String,
    /// The folder below the library.
    pub path: String,
    pub cover: bool,
    pub index: f64,
    pub added: i64,
    pub published: i64,
    pub changed: i64,
    pub series: Option<Named>,
    pub authors: Vec<Named>,
    /// Half stars, 0 to 10.
    pub rating: Option<i64>,
    // The rest is only read for `Extent::Full`.
    pub tags: Vec<Named>,
    pub publishers: Vec<Named>,
    pub languages: Vec<String>,
    pub identifiers: Vec<(String, String)>,
    pub formats: Vec<Format>,
    pub comment: Option<String>,
    // From `mark`.
    pub read: i64,
    pub archived: bool,
    pub favorite: bool,
    /// How far this reader is, 0 to 1, and when they last had it open (ms).
    pub place: Option<f64>,
    pub opened: i64,
}

/// Which books: more tables, a condition, its values.
#[derive(Default)]
pub struct What<'a> {
    pub join: &'a str,
    pub filter: &'a str,
    pub args: &'a [(&'a str, &'a dyn ToSql)],
    /// Those the reader archived, too.
    pub archived: bool,
}

/// All books that pass the visitor's own limits.
pub const ALL: What = What { join: "", filter: "", args: &[], archived: false };

const BASE: &str = "b.id, b.uuid, b.title, b.sort, b.author_sort, b.path, b.has_cover, b.series_index,
    b.timestamp, b.pubdate, b.last_modified, s.id, s.name,
    (SELECT group_concat(a.id || char(31) || a.name || char(31) || ifnull(a.sort, ''), char(30))
     FROM books_authors_link l JOIN authors a ON a.id = l.author WHERE l.book = b.id),
    (SELECT r.rating FROM books_ratings_link l JOIN ratings r ON r.id = l.rating WHERE l.book = b.id)";

const REST: &str = "(SELECT group_concat(t.id || char(31) || t.name, char(30))
     FROM books_tags_link l JOIN tags t ON t.id = l.tag WHERE l.book = b.id),
    (SELECT group_concat(p.id || char(31) || p.name, char(30))
     FROM books_publishers_link l JOIN publishers p ON p.id = l.publisher WHERE l.book = b.id),
    (SELECT group_concat(g.lang_code, char(30))
     FROM books_languages_link l JOIN languages g ON g.id = l.lang_code WHERE l.book = b.id),
    (SELECT group_concat(type || char(31) || val, char(30)) FROM identifiers WHERE book = b.id),
    (SELECT group_concat(format || char(31) || uncompressed_size || char(31) || name, char(30))
     FROM data WHERE book = b.id),
    (SELECT text FROM comments WHERE book = b.id)";

const TABLES: &str =
    "books b LEFT JOIN books_series_link sl ON sl.book = b.id LEFT JOIN series s ON s.id = sl.series";

/// The condition for books with five stars.
pub const BEST: &str =
    "b.id IN (SELECT l.book FROM books_ratings_link l JOIN ratings r ON r.id = l.rating WHERE r.rating > 9)";
/// How often books were downloaded, `d.n`; only those that were.
pub const DOWNLOADS: &str =
    "JOIN (SELECT book_id, count(*) AS n FROM downloads GROUP BY book_id) d ON d.book_id = b.id";

/// The orders a list can have: name in addresses, words on the page, SQL.
pub const ORDERS: [(&str, &str, &str); 12] = [
    ("new", "Newest first", "b.timestamp DESC"),
    ("old", "Oldest first", "b.timestamp"),
    ("abc", "Title A–Z", "b.sort"),
    ("zyx", "Title Z–A", "b.sort DESC"),
    ("authaz", "Author A–Z", "b.author_sort, s.name, b.series_index"),
    ("authza", "Author Z–A", "b.author_sort DESC, s.name DESC, b.series_index DESC"),
    ("pubnew", "Published last", "b.pubdate DESC"),
    ("pubold", "Published first", "b.pubdate"),
    ("seriesasc", "Series in order", "b.series_index"),
    ("seriesdesc", "Series backwards", "b.series_index DESC"),
    ("hotdesc", "Most downloaded", "d.n DESC"),
    ("hotasc", "Least downloaded", "d.n"),
];

/// Runs a query with the visitor's values and some more; a statement takes the
/// ones it names.
pub fn rows<T>(
    db: &Connection,
    sql: &str,
    me: &Me,
    more: &[(&str, &dyn ToSql)],
    mut f: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = db.prepare_cached(sql)?;
    for (name, value) in me.values.iter().map(|(n, v)| (*n, v as &dyn ToSql)).chain(more.iter().copied()) {
        if let Some(i) = stmt.parameter_index(name)? {
            stmt.raw_bind_parameter(i, value)?;
        }
    }
    let mut out = vec![];
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        out.push(f(row)?);
    }
    Ok(out)
}

/// A single number, 0 when there is none.
pub fn number(db: &Connection, sql: &str, me: &Me, more: &[(&str, &dyn ToSql)]) -> Result<i64> {
    let all = rows(db, sql, me, more, |r| r.get::<_, Option<i64>>(0))?;
    Ok(all.first().copied().flatten().unwrap_or(0))
}

fn condition(me: &Me, what: &What) -> String {
    let and = if what.filter.is_empty() { "" } else { " AND " };
    format!("{}{and}{}", me.scope(what.archived), what.filter)
}

/// The books of a page, light (title, authors, series, rating) or full.
pub fn list(
    db: &Connection,
    me: &Me,
    what: &What,
    order: &str,
    limit: i64,
    offset: i64,
    full: bool,
) -> Result<Vec<Book>> {
    let more = if full { format!(", {REST}") } else { String::new() };
    let sql = format!(
        "SELECT {BASE}{more} FROM {TABLES} {} WHERE {} ORDER BY {order}, b.id LIMIT :limit OFFSET :offset",
        what.join,
        condition(me, what)
    );
    let mut args = what.args.to_vec();
    args.push((":limit", &limit));
    args.push((":offset", &offset));
    rows(db, &sql, me, &args, |r| book(r, full))
}

pub fn count(db: &Connection, me: &Me, what: &What) -> Result<i64> {
    // The series tables only matter to conditions that name them.
    let sql = format!("SELECT count(*) FROM {TABLES} {} WHERE {}", what.join, condition(me, what));
    number(db, &sql, me, what.args)
}

/// One book with everything, if the visitor may see it.
pub fn one(
    db: &Connection,
    me: &Me,
    filter: &str,
    value: &dyn ToSql,
    archived: bool,
) -> Result<Option<Book>> {
    let what = What { filter, args: &[(":x", value)], archived, ..ALL };
    Ok(list(db, me, &what, "b.id", 1, 0, true)?.pop())
}

pub fn by_id(db: &Connection, me: &Me, id: i64) -> Result<Option<Book>> {
    one(db, me, "b.id = :x", &id, true)
}

/// What books can be grouped by.
pub struct Group {
    /// In addresses.
    pub key: &'static str,
    pub title: &'static str,
    /// Who may see the list.
    pub bit: i64,
    /// The table of names, their column and how to sort them.
    names: &'static str,
    name: &'static str,
    sort: &'static str,
    /// The table that ties them to books, and its column for them.
    link: &'static str,
    to: &'static str,
}

const fn group([key, title, names, name, sort, link, to]: [&'static str; 7], bit: i64) -> Group {
    Group { key, title, bit, names, name, sort, link, to }
}

pub const GROUPS: [Group; 7] = [
    group(["author", "Authors", "authors", "name", "sort", "books_authors_link", "author"], AUTHOR),
    group(["series", "Series", "series", "name", "sort", "books_series_link", "series"], SERIES),
    group(["category", "Categories", "tags", "name", "name", "books_tags_link", "tag"], CATEGORY),
    group(
        ["publisher", "Publishers", "publishers", "name", "name", "books_publishers_link", "publisher"],
        PUBLISHER,
    ),
    group(
        ["language", "Languages", "languages", "lang_code", "lang_code", "books_languages_link", "lang_code"],
        LANGUAGE,
    ),
    group(["ratings", "Ratings", "ratings", "rating", "rating", "books_ratings_link", "rating"], RATING),
    group(["formats", "File types", "data", "format", "format", "data", "format"], FORMAT),
];

/// One author, series, tag …
#[derive(Clone, Debug, Default)]
pub struct Member {
    /// In addresses.
    pub id: String,
    pub name: String,
    pub sort: String,
    /// How many books the visitor sees there.
    pub books: i64,
}

impl Group {
    pub fn of(key: &str) -> Option<&'static Group> {
        GROUPS.iter().find(|g| g.key == key)
    }

    /// Everything of this kind that has books, by name.
    pub fn members(&self, db: &Connection, me: &Me, archived: bool) -> Result<Vec<Member>> {
        let Group { names, name, sort, link, to, .. } = self;
        let scope = me.scope(archived);
        let sql = match names == link {
            true => format!(
                "SELECT x.{name}, x.{name}, '', count(*) FROM {names} x JOIN books b ON b.id = x.book
                 WHERE {scope} GROUP BY x.{name} ORDER BY x.{name}"
            ),
            false => format!(
                "SELECT x.id, x.{name}, ifnull(x.{sort}, x.{name}), count(*) FROM {names} x
                 JOIN {link} l ON l.{to} = x.id JOIN books b ON b.id = l.book
                 WHERE {scope} GROUP BY x.id ORDER BY x.{sort}"
            ),
        };
        let text = |r: &Row, i: usize| -> rusqlite::Result<String> {
            Ok(match r.get(i)? {
                Value::Integer(n) => n.to_string(),
                Value::Text(t) => t,
                _ => String::new(),
            })
        };
        let mut all = rows(db, &sql, me, &[], |r| {
            Ok(Member { id: text(r, 0)?, name: text(r, 1)?, sort: text(r, 2)?, books: r.get(3)? })
        })?;
        for m in &mut all {
            m.name = self.label(&m.name);
        }
        if self.key == "language" {
            all.sort_by(|a, b| a.name.cmp(&b.name));
        }
        Ok(all)
    }

    /// A member's name for people.
    pub fn label(&self, name: &str) -> String {
        match self.key {
            "author" => shown(name),
            "language" => languages::name(name).into(),
            "ratings" => name.parse().map_or(String::new(), |n: f64| format!("{} Stars", float(n / 2.0))),
            _ => name.into(),
        }
    }

    /// The name of one member, if it has books this person may see; languages
    /// also go by their code.
    pub fn name(&self, db: &Connection, me: &Me, id: &str) -> Result<Option<String>> {
        let (names, name, key) =
            (self.names, self.name, if self.names == self.link { "format" } else { "id" });
        let (books, scope) = (self.books(id), me.scope(true));
        let sql = format!(
            "SELECT CAST({name} AS TEXT) FROM {names} WHERE ({key} = :x OR {name} = :x)
             AND EXISTS (SELECT 1 FROM books b WHERE {books} AND {scope}) LIMIT 1"
        );
        let found = rows(db, &sql, me, &[(":x", &id)], |r| r.get::<_, String>(0))?;
        Ok(found.first().map(|n| self.label(n)))
    }

    /// The condition for the books of one member, `:x`; "-1" and "none" stand
    /// for the books that have nothing of this kind.
    pub fn books(&self, id: &str) -> String {
        let Group { names, name, link, to, .. } = self;
        match id {
            "-1" | "none" => format!("b.id NOT IN (SELECT book FROM {link})"),
            _ if names == link => format!("b.id IN (SELECT book FROM {link} WHERE {to} = :x COLLATE NOCASE)"),
            _ if self.key == "language" => format!(
                "b.id IN (SELECT book FROM {link} WHERE {to} IN (SELECT id FROM {names} WHERE id = :x OR {name} = :x))"
            ),
            _ => format!("b.id IN (SELECT book FROM {link} WHERE {to} = :x)"),
        }
    }
}

/// The condition for books that fit all words somewhere: title, authors,
/// series, tags or publisher. The words come as `:words`.
pub fn found() -> String {
    let mut any = String::from("instr(plain(b.title), w.value)");
    for g in GROUPS.iter().filter(|g| g.name == "name") {
        let Group { names, link, to, .. } = g;
        add!(
            any,
            " OR EXISTS (SELECT 1 FROM {link} l JOIN {names} x ON x.id = l.{to}
              WHERE l.book = b.id AND instr(plain(x.name), w.value))"
        );
    }
    format!("NOT EXISTS (SELECT 1 FROM json_each(:words) w WHERE NOT ifnull({any}, 0))")
}

/// The words of a search as `found` takes them, or none.
pub fn words(term: &str) -> Option<String> {
    let term = plain(term);
    let cut = |c: char| c.is_whitespace() || matches!(c, ',' | '|' | '&');
    let words: Vec<&str> = term.split(cut).filter(|w| !w.is_empty()).take(8).collect();
    (!words.is_empty()).then(|| serde_json::json!(words).to_string())
}

fn split(text: &Option<String>) -> impl Iterator<Item = Vec<&str>> {
    let all = text.as_deref().filter(|t| !t.is_empty()).into_iter().flat_map(|t| t.split('\x1e'));
    all.map(|one| one.splitn(3, '\x1f').collect())
}

fn named(text: Option<String>) -> Vec<Named> {
    let part = |p: &Vec<&str>, i: usize| p.get(i).unwrap_or(&"").to_string();
    split(&text)
        .map(|p| Named { id: p[0].parse().unwrap_or(0), name: part(&p, 1), sort: part(&p, 2) })
        .collect()
}

fn book(r: &Row, full: bool) -> rusqlite::Result<Book> {
    let text = |i: usize| r.get::<_, Option<String>>(i);
    let mut b = Book {
        id: r.get(0)?,
        uuid: text(1)?.unwrap_or_default(),
        title: text(2)?.unwrap_or_default(),
        sort: text(3)?.unwrap_or_default(),
        author_sort: text(4)?.unwrap_or_default(),
        path: text(5)?.unwrap_or_default(),
        cover: r.get::<_, Option<bool>>(6)?.unwrap_or(false),
        index: r.get::<_, Option<f64>>(7)?.unwrap_or(1.0),
        added: moment(&text(8)?.unwrap_or_default()),
        published: moment(&text(9)?.unwrap_or_default()),
        changed: moment(&text(10)?.unwrap_or_default()),
        authors: named(text(13)?),
        rating: r.get(14)?,
        ..Book::default()
    };
    if let (Some(id), Some(name)) = (r.get(11)?, text(12)?) {
        b.series = Some(Named { id, name, ..Named::default() });
    }
    b.authors.sort_by_key(|a| a.id);
    if full {
        b.tags = named(text(15)?);
        b.publishers = named(text(16)?);
        b.languages = split(&text(17)?).map(|p| p[0].to_string()).collect();
        let pair = |p: Vec<&str>| (p[0].to_string(), p.get(1).unwrap_or(&"").to_string());
        b.identifiers = split(&text(18)?).map(pair).collect();
        let format = |p: Vec<&str>| Format {
            kind: p[0].to_string(),
            size: p.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
            name: p.get(2).unwrap_or(&"").to_string(),
        };
        b.formats = split(&text(19)?).map(format).collect();
        b.comment = text(20)?;
    }
    Ok(b)
}

impl Book {
    /// The name of this book for all devices.
    pub fn doc(&self) -> String {
        format!("book:{}", self.uuid.to_lowercase())
    }

    /// The authors in the order of `author_sort`; those it does not name last.
    pub fn ordered(&self) -> Vec<&Named> {
        let mut left: Vec<&Named> = self.authors.iter().collect();
        let mut out = vec![];
        for part in self.author_sort.split('&') {
            if let Some(i) = left.iter().rposition(|a| a.sort == part.trim()) {
                out.push(left.remove(i));
            }
        }
        out.extend(left);
        out
    }

    /// "Jane Austen & Mary Shelley"
    pub fn by(&self) -> String {
        let names: Vec<String> = self.ordered().iter().map(|a| shown(&a.name)).collect();
        names.join(" & ")
    }

    pub fn format(&self, kind: &str) -> Option<&Format> {
        self.formats.iter().find(|f| f.kind.eq_ignore_ascii_case(kind))
    }

    pub fn dated(&self) -> bool {
        self.published > DATED
    }
}

/// Names have their commas as "|" in the library.
pub fn shown(name: &str) -> String {
    name.replace('|', ",")
}

/// Fills in what this reader did with the books: read, archived.
pub fn mark(db: &Connection, me: &Me, books: &mut [Book]) -> Result<()> {
    let ids = ids(books);
    let read: HashMap<i64, i64> = rows(
        db,
        "SELECT book_id, read_status FROM book_read_link
         WHERE user_id = :me AND book_id IN (SELECT value FROM json_each(:ids))",
        me,
        &[(":ids", &ids)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?
    .into_iter()
    .collect();
    let archived: HashSet<i64> = rows(
        db,
        "SELECT book_id FROM archived_book
         WHERE user_id = :me AND is_archived = 1 AND book_id IN (SELECT value FROM json_each(:ids))",
        me,
        &[(":ids", &ids)],
        |r| r.get(0),
    )?
    .into_iter()
    .collect();
    for b in books.iter_mut() {
        b.read = read.get(&b.id).copied().unwrap_or(0);
        b.archived = archived.contains(&b.id);
    }
    if me.account.is_none() {
        return Ok(());
    }
    let sql = "SELECT value ->> 'all', at FROM own.sync
               WHERE me = :own AND doc = :doc AND kind = :kind AND id = '' AND value NOT NULL";
    for b in books {
        let doc = b.doc();
        let get = |kind: &str| {
            let row = |r: &Row| Ok((r.get::<_, Option<f64>>(0)?, r.get::<_, i64>(1)?));
            rows(db, sql, me, &[(":doc", &doc), (":kind", &kind)], row).map(|all| all.first().copied())
        };
        let (place, opened) = (get("place")?, get("opened")?);
        b.place = place.map(|p| p.0.unwrap_or(0.0));
        b.opened = place.map_or(0, |p| p.1).max(opened.map_or(0, |p| p.1));
        b.favorite = get("favorite")?.is_some();
    }
    Ok(())
}

/// Books this account had open, `r.at` is when; for lists that ask for it. Only
/// as text by type can SQLite look the names up instead of trying them all.
pub const OPENED: &str = "LEFT JOIN (SELECT CAST(substr(doc, 6) AS TEXT) AS uuid, max(at) AS at FROM own.sync
    WHERE me = :own AND doc >= 'book:' AND doc < 'book;' AND kind IN ('place', 'opened') AND value NOT NULL
    GROUP BY doc) r ON r.uuid = b.uuid";

/// The condition for books with something of this kind in the account.
pub fn has(kind: &str) -> String {
    known(&format!("kind = '{kind}' AND value NOT NULL"))
}

fn known(what: &str) -> String {
    format!("b.uuid IN (SELECT substr(doc, 6) FROM own.sync WHERE me = :own AND {what})")
}

/// The condition for books that were opened, here or on a device.
pub fn begun() -> String {
    known("kind IN ('place', 'opened') AND value NOT NULL")
}

/// The condition for books that were read to their end.
pub fn over() -> String {
    known("kind = 'place' AND value ->> '$.all' >= 0.99")
}

fn ids(books: &[Book]) -> String {
    let ids: Vec<String> = books.iter().map(|b| b.id.to_string()).collect();
    format!("[{}]", ids.join(","))
}

/// The condition for books this reader finished (1 is "finished").
pub const FINISHED: &str = "b.id IN (SELECT book_id FROM book_read_link
    WHERE user_id = :me AND read_status = 1 AND book_id NOT NULL)";

// ------------------------------------------------------- numbers and dates

/// 2.5 → "2.5", 3.0 → "3".
pub fn float(x: f64) -> String {
    let text = format!("{x:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// "2025-07-31 12:34:56.123456+00:00" as microseconds since 1970, in the zone
/// it was written. What is no date counts as the year 1.
pub fn moment(text: &str) -> i64 {
    let mut n = [1i64, 1, 1, 0, 0, 0];
    let (date, rest) = text.split_once([' ', 'T']).unwrap_or((text, ""));
    let clock = rest.split(['+', '-', 'Z']).next().unwrap_or("");
    let (clock, part) = clock.split_once('.').unwrap_or((clock, ""));
    for (i, word) in
        date.splitn(3, '-').enumerate().chain(clock.splitn(3, ':').enumerate().map(|c| (c.0 + 3, c.1)))
    {
        match word.trim().parse() {
            Ok(x) => n[i] = x,
            Err(_) if word.is_empty() && i > 2 => {}
            Err(_) => return NEVER,
        }
    }
    let ok = (0..=9999).contains(&n[0]) && (1..=12).contains(&n[1]) && (1..=31).contains(&n[2]);
    if !ok {
        return NEVER;
    }
    let micros: String =
        part.chars().take_while(char::is_ascii_digit).chain("000000".chars()).take(6).collect();
    let seconds = time::day(n[0], n[1] as u32, n[2] as u32) * 86_400 + n[3] * 3600 + n[4] * 60 + n[5];
    seconds * 1_000_000 + micros.parse::<i64>().unwrap_or(0)
}

/// The same back, as both databases hold it.
pub fn stamp(at: i64) -> String {
    let d = time::Date::of(at.div_euclid(1_000_000));
    let micros = at.rem_euclid(1_000_000);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{micros:06}",
        d.year, d.month, d.day, d.hour, d.minute, d.second
    )
}

pub fn now() -> i64 {
    std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_micros() as i64)
}

/// "Mar 5, 2024"
pub fn date(at: i64) -> String {
    let d = time::Date::of(at.div_euclid(1_000_000));
    format!("{} {}, {}", &d.month_name()[..3], d.day, d.year)
}

/// "2024-03-05", or nothing for "no date".
pub fn day(at: i64) -> String {
    if at < DATED { String::new() } else { stamp(at)[..10].to_string() }
}

// ----------------------------------------------------------------- letters

/// Letters that are a plain one with something added; the first of each group
/// is the plain one.
const LETTERS: &str = "aàáâãåāăąǎȁȃạảấầẩẫậắằẳẵặ cçćĉċč dďđḍ eèéêëēĕėęěȅȇẹẻẽếềểễệ gĝğġģǧ hĥħḥ iìíîïĩīĭįıǐỉị jĵ \
    kķǩ lĺļľŀłḷ nñńņňŉṇ oòóôõøōŏőǒơọỏốồổỗộớờởỡợ rŕŗřṛ sśŝşšșṣ tţťŧțṭ uùúûũūŭůűųǔưụủứừửữự wŵẁẃẅ yýÿŷỳỵỷỹ zźżžẓ";
/// And those that need more than one.
const PAIRS: [(char, &str); 78] = [
    ('ä', "a"),
    ('ö', "o"),
    ('ü', "u"),
    ('ß', "ss"),
    ('æ', "ae"),
    ('œ', "oe"),
    ('þ', "th"),
    ('ð', "d"),
    ('ﬁ', "fi"),
    ('ﬂ', "fl"),
    ('ĳ', "ij"),
    ('–', "-"),
    ('—', "--"),
    ('‘', "'"),
    ('’', "'"),
    ('“', "\""),
    ('”', "\""),
    ('„', "\""),
    ('«', "<<"),
    ('»', ">>"),
    ('…', "..."),
    ('\u{a0}', " "),
    ('·', "*"),
    ('×', "x"),
    ('а', "a"),
    ('б', "b"),
    ('в', "v"),
    ('г', "g"),
    ('д', "d"),
    ('е', "e"),
    ('ё', "io"),
    ('ж', "zh"),
    ('з', "z"),
    ('и', "i"),
    ('й', "i"),
    ('к', "k"),
    ('л', "l"),
    ('м', "m"),
    ('н', "n"),
    ('о', "o"),
    ('п', "p"),
    ('р', "r"),
    ('с', "s"),
    ('т', "t"),
    ('у', "u"),
    ('ф', "f"),
    ('х', "kh"),
    ('ц', "ts"),
    ('ч', "ch"),
    ('ш', "sh"),
    ('щ', "shch"),
    ('ъ', "'"),
    ('ы', "y"),
    ('ь', "'"),
    ('э', "e"),
    ('ю', "iu"),
    ('я', "ia"),
    ('α', "a"),
    ('β', "b"),
    ('γ', "g"),
    ('δ', "d"),
    ('ε', "e"),
    ('ζ', "z"),
    ('η', "e"),
    ('θ', "th"),
    ('ι', "i"),
    ('κ', "k"),
    ('λ', "l"),
    ('μ', "m"),
    ('ν', "n"),
    ('ξ', "x"),
    ('ο', "o"),
    ('π', "p"),
    ('ρ', "r"),
    ('σ', "s"),
    ('τ', "t"),
    ('φ', "ph"),
    ('ω', "o"),
];

/// A letter of another alphabet in plain ones, if it is known.
fn plainly(c: char) -> Option<&'static str> {
    if let Some(p) = PAIRS.iter().find(|p| p.0 == c) {
        return Some(p.1);
    }
    LETTERS.split_whitespace().find(|g| g.chars().skip(1).any(|l| l == c)).map(|g| &g[..1])
}

/// Text to compare by: small letters without accents.
pub fn plain(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            _ if c.is_ascii() => out.push(c),
            // Accents that stand alone behind their letter.
            '\u{300}'..='\u{36f}' => {}
            _ => match plainly(c) {
                Some(p) => out.push_str(p),
                None => out.push(c),
            },
        }
    }
    out
}

/// Text in ASCII, for file names in old headers. Unknown letters vanish.
pub fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        let small: Vec<char> = c.to_lowercase().collect();
        let Some(p) = small.first().and_then(|s| plainly(*s)) else {
            continue;
        };
        match small[0] != c {
            true => {
                let mut p = p.chars();
                out.extend(p.next().map(|f| f.to_ascii_uppercase()));
                out.extend(p);
            }
            false => out.push_str(p),
        }
    }
    out
}

/// "The Tempest" → "Tempest, The", with the articles from the settings.
pub fn title_sort(title: &str, articles: &[String]) -> String {
    for a in articles {
        let Some((head, rest)) = title.split_at_checked(a.len()) else { continue };
        let ends = rest.starts_with(char::is_whitespace) || (a.ends_with('\'') && !rest.is_empty());
        if ends && head.eq_ignore_ascii_case(a) {
            return format!("{}, {head}", rest.trim());
        }
    }
    title.trim().to_string()
}

/// "Jane Austen" → "Austen, Jane". Names with a comma are sorted already.
pub fn author_sort(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let suffix = |w: &str| {
        let w = w.trim_end_matches('.').to_ascii_lowercase();
        matches!(w.as_str(), "jr" | "sr" | "i" | "ii" | "iii" | "iv")
    };
    match words.as_slice() {
        _ if name.contains([',', '|']) => shown(&words.join(" ")),
        [first @ .., last, end] if suffix(end) && !first.is_empty() => {
            format!("{last}, {} {end}", first.join(" "))
        }
        [first @ .., last] if !first.is_empty() => format!("{last}, {}", first.join(" ")),
        _ => words.join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_go_there_and_back() {
        let at = moment("2025-07-31 12:34:56.5+00:00");
        assert_eq!(stamp(at), "2025-07-31 12:34:56.500000");
        assert_eq!(moment(&stamp(at)), at);
        assert_eq!(moment("2024-02-29"), 1_709_164_800_000_000);
        assert_eq!((moment("nonsense"), moment(""), moment("0001-01-01")), (NEVER, NEVER, NEVER));
        assert_eq!(stamp(moment("0101-01-01 00:00:00")), "0101-01-01 00:00:00.000000");
        assert!(moment("0101-01-01 00:00:00") < DATED && moment("1450-01-01") > DATED);
        assert_eq!(moment("0101-01-01"), UNDATED);
        assert_eq!((date(at).as_str(), day(at).as_str()), ("Jul 31, 2025", "2025-07-31"));
    }

    #[test]
    fn names_and_titles() {
        let articles: Vec<String> = ["A", "The", "L'"].iter().map(|a| a.to_string()).collect();
        assert_eq!(title_sort("The Tempest", &articles), "Tempest, The");
        assert_eq!(title_sort("Theory", &articles), "Theory");
        assert_eq!(title_sort("L'Étranger", &articles), "Étranger, L'");
        assert_eq!(title_sort(" ä ", &articles), "ä");
        assert_eq!(author_sort("Jane Austen"), "Austen, Jane");
        assert_eq!(author_sort("Martin Luther King Jr."), "King, Martin Luther Jr.");
        assert_eq!(author_sort("Austen| Jane"), "Austen, Jane");
        assert_eq!(author_sort("Plato"), "Plato");
        assert_eq!(plain("ÉTÉ Größe Čapek ﬁ"), "ete grosse capek fi");
        assert_eq!(plain("e\u{301}"), "e");
        assert_eq!(ascii("Ünïcödé Straße 三 Толстой"), "Unicode Strasse  Tolstoi");
        assert_eq!(words(" King, \"Élan\" & Söhne "), Some(r#"["king","\"elan\"","sohne"]"#.into()));
        assert_eq!(words(" ,& "), None);
        assert_eq!((float(3.0), float(2.25), float(0.5)), ("3".into(), "2.25".into(), "0.5".into()));
    }
}
