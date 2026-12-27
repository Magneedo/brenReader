//! The part of the Kobo store that a reader asks for its library, played by us.
//! Everything else goes on to the real store when the settings say so.
//!
//! A reader's key is the first part of its address: /kobo/<key>/v1/library/sync.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::library::{self, Book, NEVER, moment, now, stamp};
use super::{Books, Db, Me, files, shelves, uuid, uuid4};
use crate::accounts;
use crate::add;
use crate::client::{Call, Reply};
use crate::http::{Req, Res, Status};
use crate::sync::Change;
use crate::util::{self, Url};

const PICTURES: &str = "https://cdn.kobo.com/book-images";
/// Rows of one answer; the reader asks on while there are more.
const PAGE: i64 = 100;
/// The store's addresses as a reader learns them: name and value, "/x" for
/// https://storeapi.kobo.com/v1/x. Only used when the store does not answer. Its
/// live chat is left out because that address holds a key; readers know it anyway.
const ADDRESSES: &str = include_str!("kobo.txt");

/// The real store; tests name another.
fn shop() -> String {
    std::env::var("KOBO_STORE").unwrap_or_else(|_| "https://storeapi.kobo.com".into())
}

/// What the reader has seen so far. It keeps this for us between syncs.
#[derive(Debug, PartialEq)]
struct Seen {
    /// The real store's own note.
    store: String,
    created: i64,
    modified: i64,
    archived: i64,
    states: i64,
    tags: i64,
}

impl Seen {
    fn read(header: &str) -> Seen {
        let new = |store: &str| Seen {
            store: store.into(),
            created: NEVER,
            modified: NEVER,
            archived: NEVER,
            states: NEVER,
            tags: NEVER,
        };
        // A note with a dot is the real store's, from before we came.
        if header.is_empty() || header.contains('.') {
            return new(header);
        }
        let note: Value =
            util::unb64(header).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let data = &note["data"];
        if note["version"].as_str().is_none_or(|v| v < "1-0-0") || !data.is_object() {
            return new("");
        }
        let mut seen = new(data["raw_kobo_store_token"].as_str().unwrap_or(""));
        for (name, at) in [
            ("books_last_created", &mut seen.created),
            ("books_last_modified", &mut seen.modified),
            ("archive_last_modified", &mut seen.archived),
            ("reading_state_last_modified", &mut seen.states),
            ("tags_last_modified", &mut seen.tags),
        ] {
            let micros = data[name].as_f64().map(|x| (x * 1e6).round() as i64);
            *at = micros.unwrap_or(NEVER).clamp(NEVER, -NEVER * 4);
        }
        seen
    }

    fn write(&self) -> String {
        let seconds = |at: i64| at as f64 / 1e6;
        let note = json!({"version": "1-1-0", "data": {
            "raw_kobo_store_token": self.store,
            "books_last_created": seconds(self.created),
            "books_last_modified": seconds(self.modified),
            "archive_last_modified": seconds(self.archived),
            "reading_state_last_modified": seconds(self.states),
            "tags_last_modified": seconds(self.tags),
        }});
        util::b64(note.to_string().as_bytes())
    }
}

/// "2025-07-31T12:34:56Z"
fn time(at: i64) -> String {
    let text = stamp(at);
    format!("{}T{}Z", text[..10].trim_start_matches('0'), &text[11..19])
}

/// JSON in ASCII, as readers got it so far.
fn answer(value: &Value) -> Res {
    let text = value.to_string();
    let mut body = String::with_capacity(text.len());
    for c in text.chars() {
        match c.is_ascii() {
            true => body.push(c),
            false => c.encode_utf16(&mut [0; 2]).iter().for_each(|unit| add!(body, "\\u{unit:04x}")),
        }
    }
    Res::new(200, "application/json", body.into_bytes())
}

/// A reader's request with all it sent.
struct Ask<'a> {
    req: &'a Req<'a>,
    me: Me,
    body: Vec<u8>,
}

impl Ask<'_> {
    fn sent(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).map_err(|_| Status(400).into())
    }
}

impl Books {
    pub fn kobo(self: &Arc<Self>, req: &mut Req, key: &str, path: &[&str]) -> Result<Res> {
        let set = self.settings();
        if !set.kobo {
            return Err(Status(404).into());
        }
        let me = self.device(key)?;
        let body = req.body(8 << 20)?;
        let ask = &Ask { req, me, body };
        let method = if req.method == "HEAD" { "GET" } else { &req.method };
        match (method, path) {
            ("GET", []) => Ok(answer(&json!({}))),
            ("GET", ["v1", "initialization"]) => self.welcome(ask),
            ("GET", ["v1", "library", "sync"]) => self.sync(ask),
            ("DELETE", ["v1", "library", "tags"]) => Err(Status(405).into()),
            ("POST", ["v1", "library", "tags"]) => self.new_tag(ask),
            ("PUT" | "DELETE", ["v1", "library", "tags", id]) => self.tag(ask, id),
            ("POST", ["v1", "library", "tags", id, "items"]) => self.tag_items(ask, id, true),
            ("POST", ["v1", "library", "tags", id, "items", "delete"]) => self.tag_items(ask, id, false),
            ("GET", ["v1", "library", id, "metadata"]) => self.metadata(ask, id),
            ("GET" | "PUT", ["v1", "library", id, "state"]) => self.state(ask, id),
            ("DELETE", ["v1", "library", id]) => self.archive_from_reader(ask, id),
            ("POST", ["v1", "auth", "device" | "refresh"]) => self.sign_in(ask),
            ("GET" | "POST", ["v1", "analytics", "gettests"]) if !set.store => {
                let user = req.header("x-kobo-userkey").unwrap_or("");
                Ok(answer(&json!({"Result": "Success", "TestKey": user, "Tests": {}})))
            }
            ("GET", ["v1", "user", "loyalty", "benefits"]) if !set.store => {
                Ok(answer(&json!({"Benefits": {}})))
            }
            ("GET", ["download", id, format]) => {
                self.download(req, &ask.me, super::number(id)?, format, files::Client::Kobo)
            }
            ("GET", [id, width, height, .., "image.jpg"]) if matches!(path.len(), 5 | 6) => {
                match self.cover(req, &ask.me, files::Which::Uuid(id), "og") {
                    Err(e) if set.store && e.is::<Status>() => {
                        let part = |p: &str| p.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "");
                        let (id, width, height) = (part(id), part(width), part(height));
                        let to = format!("{PICTURES}/{id}/{width}/{height}/false/image.jpg");
                        Ok(Res::empty(307).with("Location", to))
                    }
                    other => other,
                }
            }
            (_, ["v1", ..]) => self.store(ask),
            _ => Err(Status(404).into()),
        }
    }

    // --------------------------------------------------------- the real store

    /// Where this request would have gone.
    fn aisle(&self, req: &Req) -> String {
        let path = req.path.splitn(4, '/').nth(3).unwrap_or("");
        let keep = |c: char| c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@/{}".contains(c);
        let path: String =
            path.chars().map(|c| if keep(c) { c.into() } else { util::encode(&c.to_string()) }).collect();
        let query = if req.query.is_empty() { String::new() } else { format!("?{}", req.query) };
        format!("{}/{path}{query}", shop())
    }

    /// Asks the store in the reader's name. What our own server put into the
    /// request stays here.
    fn forward(&self, ask: &Ask, note: Option<&str>) -> Result<Reply> {
        let own = |name: &str| {
            let ours =
                ["host", "connection", "content-length", "transfer-encoding", "accept-encoding", "expect"];
            ours.contains(&name)
                || name.starts_with("x-forwarded-")
                || matches!(name, "x-real-ip" | "x-scheme")
        };
        let mut call = Call::get(Url::parse(&self.aisle(ask.req))?).wait(12.0);
        call.method = &ask.req.method;
        call.body = ask.body.clone();
        call.follow = false;
        for (name, value) in &ask.req.head {
            // The store gave the reader its token; a browser's sign-in is ours.
            let ours = name == "cookie" || name == "authorization" && !value.starts_with("Bearer ");
            if !own(name) && !ours && !(note.is_some() && name == "x-kobo-synctoken") {
                call = call.with(name, value.as_str());
            }
        }
        if let Some(note) = note {
            call = call.with("x-kobo-synctoken", note);
        }
        call.send()
    }

    /// Hands a request on. Readers follow a redirect only for what they read.
    fn store(&self, ask: &Ask) -> Result<Res> {
        if !ask.me.set.store {
            return Ok(answer(&json!({})));
        }
        if matches!(ask.req.method.as_str(), "GET" | "HEAD") {
            return Ok(Res::empty(307).with("Location", self.aisle(ask.req)));
        }
        match self.forward(ask, None) {
            Ok(reply) => Ok(handed(reply)),
            Err(e) => {
                eprintln!("<4>Kobo store: {e:#}");
                Ok(answer(&json!({})))
            }
        }
    }

    /// A reader introduces itself. Our key in the address is all we need, but
    /// it wants an answer of this form.
    fn sign_in(&self, ask: &Ask) -> Result<Res> {
        if ask.me.set.store {
            match self.forward(ask, None) {
                Ok(reply) => return Ok(handed(reply)),
                Err(e) => eprintln!("<4>Kobo store: {e:#}"),
            }
        }
        Ok(answer(&json!({
            "AccessToken": util::b64(&util::random::<24>()),
            "RefreshToken": util::b64(&util::random::<24>()),
            "TokenType": "Bearer",
            "TrackingId": uuid4(),
            "UserKey": ask.sent().unwrap_or_default()["UserKey"].as_str().unwrap_or(""),
        })))
    }

    /// The first thing a reader asks: where to find everything.
    fn welcome(&self, ask: &Ask) -> Result<Res> {
        let mut places = Value::Null;
        if ask.me.set.store {
            match self.forward(ask, None).and_then(|r| r.json()) {
                Ok(mut reply) => places = reply["Resources"].take(),
                Err(e) => eprintln!("<4>Kobo store: {e:#}"),
            }
        }
        if !places.is_object() {
            places = json!({});
            for line in ADDRESSES.lines() {
                let Some((name, value)) = line.split_once(' ') else { continue };
                places[name] = match value.as_bytes() {
                    [b'/', ..] => format!("https://storeapi.kobo.com/v1{value}").into(),
                    [b'{', ..] => serde_json::from_str(value).unwrap_or_default(),
                    _ => value.into(),
                };
            }
        }
        let (home, key) = (ask.req.origin(), &ask.me.token);
        let picture = format!("{home}/kobo/{key}/{{ImageId}}/{{width}}/{{height}}");
        places["image_host"] = home.as_str().into();
        places["image_url_quality_template"] = format!("{picture}/{{Quality}}/isGreyscale/image.jpg").into();
        places["image_url_template"] = format!("{picture}/false/image.jpg").into();
        places["library_sync"] = format!("{home}/kobo/{key}/v1/library/sync").into();
        Ok(answer(&json!({"Resources": places})).with("x-kobo-apitoken", "e30="))
    }

    // ------------------------------------------------------------------ sync

    fn sync(self: &Arc<Self>, ask: &Ask) -> Result<Res> {
        let me = &ask.me;
        me.need(super::people::DOWNLOAD)?;
        let mut seen = Seen::read(ask.req.header("x-kobo-synctoken").unwrap_or(""));
        let (mut out, more, unread) = {
            let db = self.db()?;
            let found = changes(&db, self, me, &mut seen, &ask.req.origin())?;
            db.commit()?;
            found
        };
        self.convert(unread);
        let mut head = vec![];
        if more {
            head.push(("x-kobo-sync", "continue".to_string()));
        } else if me.set.store {
            // Our books first, then what the store has to say.
            let theirs = self.forward(ask, Some(&seen.store)).and_then(|r| Ok((r.json()?, r)));
            match theirs {
                Ok((Value::Array(items), reply)) => {
                    out.extend(items);
                    for name in ["x-kobo-sync", "x-kobo-sync-mode", "x-kobo-recent-reads"] {
                        head.extend(reply.header(name).map(|v| (name, v.to_string())));
                    }
                    seen.store = reply.header("x-kobo-synctoken").unwrap_or("").to_string();
                }
                Ok((_, reply)) => eprintln!("<4>Kobo store: sync answered {}", reply.status),
                Err(e) => eprintln!("<4>Kobo store: {e:#}"),
            }
        }
        let mut res = answer(&Value::Array(out))
            .with("Content-Type", "application/json; charset=utf-8")
            .with("x-kobo-synctoken", seen.write());
        for (name, value) in head {
            res = res.with(name, value);
        }
        Ok(res)
    }

    fn metadata(&self, ask: &Ask, id: &str) -> Result<Res> {
        let me = &ask.me;
        let book = library::one(&*self.db()?, me, "b.uuid = :x", &id, false)?;
        me.need(super::people::DOWNLOAD)?;
        match book.filter(|b| !b.formats.is_empty()) {
            Some(b) => Ok(Res::json(&json!([about(self, me, &b, &ask.req.origin())]))),
            None => self.store(ask),
        }
    }

    // --------------------------------------------------------- reading states

    fn state(&self, ask: &Ask, id: &str) -> Result<Res> {
        let me = &ask.me;
        let db = self.db()?;
        let book = library::one(&db, me, "b.uuid = :x", &id, false)?;
        let Some(book) = book.filter(|b| !b.formats.is_empty()) else {
            drop(db);
            return self.store(ask);
        };
        let state = states(&db, me, &[book.id])?.remove(&book.id).ok_or(Status(500))?;
        if ask.req.method != "PUT" {
            db.commit()?;
            return Ok(answer(&json!([shown(&book, &state)])));
        }
        let sent = ask.sent()?;
        let results = learn(&db, &state, &sent["ReadingStates"][0]).ok_or(Status(400))??;
        db.commit()?;
        let state = states(&db, me, &[book.id])?.remove(&book.id).ok_or(Status(500))?;
        drop(db);
        if let Some(account) = crate::server().accounts.of_books(me.user.id)? {
            crate::server().sync.apply(&account, &self.news(&account, Some(book.id))?)?;
        }
        let mut result = json!({
            "EntitlementId": id,
            "LastModified": time(state.changed),
            "PriorityTimestamp": time(state.priority),
        });
        for name in results {
            result[name] = json!({"Result": "Success"});
        }
        Ok(answer(&json!({"RequestResult": "Success", "UpdateResults": [result]})))
    }

    /// What the library knows better than the other devices of this account:
    /// finished books, and where a Kobo is.
    pub fn news(&self, account: &accounts::Me, only: Option<i64>) -> Result<Vec<Change>> {
        let Some(me) = &self.who(account)? else { return Ok(vec![]) };
        let sql = "SELECT 'book:' || lower(b.uuid) AS doc, r.read_status, r.last_modified, m.last_modified,
                m.progress_percent, m.content_source_progress_percent, m.location_value, m.location_type,
                m.location_source, f.value, f.at, p.at, b.id, m.progress_percent NOT NULL
            FROM book_read_link r JOIN lib.books b ON b.id = r.book_id
            LEFT JOIN kobo_reading_state s ON s.user_id = r.user_id AND s.book_id = r.book_id
            LEFT JOIN kobo_bookmark m ON m.kobo_reading_state_id = s.id
            LEFT JOIN own.sync f ON f.me = ?1 AND f.kind = 'finished' AND f.id = '' AND f.doc = 'book:' || lower(b.uuid)
            LEFT JOIN own.sync p ON p.me = ?1 AND p.kind = 'place' AND p.id = '' AND p.doc = 'book:' || lower(b.uuid)
            WHERE r.user_id = ?2 AND (?3 IS NULL OR r.book_id = ?3)";
        let db = self.db()?;
        let mut stmt = db.prepare_cached(sql)?;
        let mut rows = stmt.query(params![account.id, account.books, only])?;
        let (mut out, mut places) = (vec![], vec![]);
        while let Some(r) = rows.next()? {
            let doc: String = r.get(0)?;
            // In ms, as the devices count.
            let at = |i: usize| {
                Ok::<_, rusqlite::Error>(moment(&r.get::<_, Option<String>>(i)?.unwrap_or_default()) / 1000)
            };
            let mut change = |kind: &str, at: i64, value: Value| {
                out.push(Change { at, ..Change::new(&doc, kind, "", value) });
                out.len() - 1
            };
            let (done, known) = (r.get::<_, i64>(1)? == 1, r.get::<_, Option<String>>(9)?.is_some());
            if done != known && at(2)? > r.get::<_, Option<i64>>(10)?.unwrap_or(0) {
                change("finished", at(2)?, if done { true.into() } else { Value::Null });
            }
            if r.get(13)? && at(3)? > r.get::<_, Option<i64>>(11)?.unwrap_or(0) {
                let part = |i: usize| {
                    Ok::<_, rusqlite::Error>(
                        (r.get::<_, Option<f64>>(i)?.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0),
                    )
                };
                let text = |i: usize| r.get::<_, Option<String>>(i);
                let own = json!({"value": text(6)?, "type": text(7)?, "source": text(8)?});
                let place = json!({"all": part(4)?, "f": part(5)?, "by": "kobo", "own": own});
                places.push((
                    change("place", at(3)?, place),
                    r.get::<_, i64>(12)?,
                    text(8)?.unwrap_or_default(),
                ));
            }
        }
        drop(rows);
        drop(stmt);
        // Which chapter that is, only the book can tell.
        for (i, id, source) in places {
            let book = library::by_id(&db, me, id)?;
            let file =
                book.as_ref().and_then(|b| Some(self.file(b, b.format("KEPUB").or(b.format("EPUB"))?)));
            let value = &mut out[i].value;
            match file.and_then(|f| super::reader::chapter_of(&f, &source).ok()?) {
                Some(c) => value["c"] = c.into(),
                None => drop(value.as_object_mut().and_then(|v| v.remove("f"))),
            }
        }
        Ok(out)
    }

    /// Deleting on the reader archives here.
    fn archive_from_reader(&self, ask: &Ask, id: &str) -> Result<Res> {
        let me = &ask.me;
        let db = self.db()?;
        let Some(book) = library::one(&db, me, "b.uuid = :x", &id, false)? else {
            drop(db);
            return self.store(ask);
        };
        archive(&db, me.user.id, book.id, true)?;
        db.commit()?;
        Ok(Res::empty(204))
    }

    // ------------------------------------------------------ collections ("tags")

    fn new_tag(&self, ask: &Ask) -> Result<Res> {
        let (me, sent) = (&ask.me, ask.sent()?);
        let name = sent["Name"].as_str().filter(|n| !n.is_empty()).ok_or(Status(400))?;
        let items = sent["Items"].as_array().ok_or(Status(400))?;
        let db = self.db()?;
        let same = "SELECT id FROM shelf WHERE name = ? AND user_id = ?";
        let known: Option<i64> =
            db.prepare_cached(same)?.query_row(params![name, me.user.id], |r| r.get(0)).optional()?;
        let shelf = match known {
            Some(id) => shelves::get(&db, id)?.filter(|s| s.editable(me)).ok_or(Status(401))?,
            None => shelves::create(&db, me, name, false, false)?,
        };
        shelve(&db, me, &shelf, items)?;
        db.commit()?;
        Ok(answer(&json!(shelf.uuid)).code(201))
    }

    fn tag(&self, ask: &Ask, id: &str) -> Result<Res> {
        let me = &ask.me;
        let db = self.db()?;
        let Some(shelf) = own_shelf(&db, me, id)? else {
            drop(db);
            return if me.set.store { self.store(ask) } else { Err(Status(404).into()) };
        };
        if !shelf.editable(me) {
            return Err(Status(401).into());
        }
        if ask.req.method == "DELETE" {
            shelves::delete(&db, &shelf)?;
        } else {
            let sent = ask.sent()?;
            let name = sent["Name"].as_str().ok_or(Status(400))?;
            db.execute(
                "UPDATE shelf SET name = ?, last_modified = ? WHERE id = ?",
                params![name, stamp(now()), shelf.id],
            )?;
        }
        db.commit()?;
        Ok(Res::new(200, "text/html; charset=utf-8", " ".as_bytes()))
    }

    fn tag_items(&self, ask: &Ask, id: &str, add: bool) -> Result<Res> {
        let (me, sent) = (&ask.me, ask.sent()?);
        let items = sent["Items"].as_array().ok_or(Status(400))?;
        let db = self.db()?;
        let shelf = own_shelf(&db, me, id)?.ok_or(Status(404))?;
        if !shelf.editable(me) {
            return Err(Status(401).into());
        }
        if add {
            shelve(&db, me, &shelf, items)?;
        } else {
            for book in named_books(&db, me, items)? {
                db.execute("DELETE FROM book_shelf_link WHERE shelf = ? AND book_id = ?", [shelf.id, book])?;
            }
        }
        db.commit()?;
        Ok(Res::new(if add { 201 } else { 200 }, "text/html; charset=utf-8", "".as_bytes()))
    }
}

/// The store's answer for the reader, without what belongs to our connection.
fn handed(reply: Reply) -> Res {
    let mut res = Res::empty(reply.status);
    for (name, value) in reply.head {
        if !matches!(&*name, "connection" | "content-encoding" | "content-length" | "transfer-encoding") {
            res.head.push((name.into(), value.into()));
        }
    }
    res.body = crate::http::Out::Bytes(reply.body.into());
    res
}

/// All that changed since the reader last asked: the items for its answer,
/// whether there is more, and books that still need a file it reads well.
fn changes(
    db: &Db,
    app: &Books,
    me: &Me,
    seen: &mut Seen,
    origin: &str,
) -> Result<(Vec<Value>, bool, Vec<i64>)> {
    let synced = "SELECT count(*) FROM kobo_synced_books WHERE user_id = :me";
    if library::number(db, synced, me, &[])? == 0 {
        // Nothing is on the reader yet, whatever its note says.
        (seen.modified, seen.created, seen.states) = (NEVER, NEVER, NEVER);
    }
    let only = me.user.only_shelves;
    let (extra, join, order) = match only {
        true => (
            ", k.date_added",
            "JOIN book_shelf_link k ON k.book_id = b.id JOIN shelf h ON h.id = k.shelf
                AND h.user_id = :me AND h.kobo_sync AND k.date_added > :modified",
            "b.id, a.last_modified",
        ),
        false => ("", "", "b.last_modified, b.id"),
    };
    let from = format!(
        "FROM books b JOIN data d ON d.book = b.id AND d.format IN ('KEPUB', 'EPUB')
         LEFT JOIN archived_book a ON a.book_id = b.id AND a.user_id = :me {join}
         WHERE b.id NOT IN (SELECT book_id FROM kobo_synced_books WHERE user_id = :me AND book_id NOT NULL)
         AND {}",
        me.scope(true)
    );
    // A page is so many files, not books: that is how readers know it.
    let distinct = if only { "DISTINCT" } else { "" };
    let sql = format!(
        "SELECT {distinct} b.id, ifnull(a.is_archived, 0){extra} {from} ORDER BY {order} LIMIT {PAGE}"
    );
    let since = stamp(seen.modified);
    let mut found = library::rows(db, &sql, me, &[(":modified", &since)], |r| {
        let added = if only { r.get::<_, Option<String>>(2)?.map(|t| moment(&t)) } else { None };
        Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, added))
    })?;
    let mut once = HashSet::new();
    found.retain(|f| once.insert((f.0, f.2)));

    let ids: Vec<i64> = found.iter().map(|f| f.0).collect();
    let list = json!(ids).to_string();
    let what = library::What {
        filter: "b.id IN (SELECT value FROM json_each(:ids))",
        args: &[(":ids", &list)],
        archived: true,
        ..library::ALL
    };
    let books = library::list(db, me, &what, "b.id", -1, 0, true)?;
    let books: HashMap<i64, Book> = books.into_iter().map(|b| (b.id, b)).collect();
    let states = states(db, me, &ids)?;
    let (mut out, mut told, mut unread) = (vec![], vec![], vec![]);
    let (mut created, mut modified, mut read) = (seen.created, seen.modified, seen.states);
    for (id, archived, added) in found {
        let (Some(book), Some(state)) = (books.get(&id), states.get(&id)) else { continue };
        if book.format("KEPUB").is_none() {
            unread.push(id);
        }
        let mut item = json!({
            "BookEntitlement": {
                "Accessibility": "Full",
                "ActivePeriod": {"From": time(now())},
                "Created": time(book.added),
                "CrossRevisionId": book.uuid,
                "Id": book.uuid,
                "IsRemoved": archived,
                "IsHiddenFromArchive": false,
                "IsLocked": false,
                "LastModified": time(book.changed),
                "OriginCategory": "Imported",
                "RevisionId": book.uuid,
                "Status": "Active",
            },
            "BookMetadata": about(app, me, book, origin),
        });
        if state.changed > seen.states {
            item["ReadingState"] = shown(book, state);
            read = read.max(state.changed);
            told.push(id);
        }
        let since = book.added.max(added.unwrap_or(i64::MIN));
        let kind = if since > seen.created { "NewEntitlement" } else { "ChangedEntitlement" };
        out.push(json!({kind: item}));
        modified = modified.max(book.changed).max(added.unwrap_or(i64::MIN));
        created = created.max(since);
        let known = "SELECT 1 FROM kobo_synced_books WHERE user_id = ? AND book_id = ?";
        if !db.prepare_cached(known)?.exists([me.user.id, id])? {
            let add = "INSERT INTO kobo_synced_books (user_id, book_id) VALUES (?, ?)";
            db.prepare_cached(add)?.execute([me.user.id, id])?;
        }
    }

    // Of what is left, the first archived book.
    let sql = format!("SELECT a.last_modified {from} AND a.is_archived ORDER BY {order} LIMIT 1");
    let left = library::rows(db, &sql, me, &[(":modified", &since)], |r| r.get::<_, String>(0))?;
    seen.archived = left.first().map_or(NEVER, |t| moment(t));
    let sql = format!("SELECT count(*) {from}");
    let mut more = library::number(db, &sql, me, &[(":modified", &since)])? > 0;

    // Books read somewhere else.
    let told = json!(told).to_string();
    let join = match only {
        true => {
            "JOIN book_shelf_link k ON k.book_id = s.book_id JOIN shelf h ON h.id = k.shelf
             WHERE h.user_id = :me AND h.kobo_sync AND (s.last_modified > :states OR datetime(k.date_added) > :modified)"
        }
        false => "WHERE s.last_modified > :states",
    };
    let from = format!(
        "FROM kobo_reading_state s {join} AND s.user_id = :me
         AND s.book_id NOT IN (SELECT value FROM json_each(:told))"
    );
    let states_since = stamp(seen.states);
    let args: [(&str, &dyn rusqlite::ToSql); 3] =
        [(":states", &states_since), (":modified", &since), (":told", &told)];
    more |= library::number(db, &format!("SELECT count(DISTINCT s.id) {from}"), me, &args)? > PAGE;
    let sql =
        format!("SELECT DISTINCT s.book_id, s.last_modified {from} ORDER BY s.last_modified LIMIT {PAGE}");
    let changed = library::rows(db, &sql, me, &args, |r| r.get::<_, i64>(0))?;
    let states = self::states(db, me, &changed)?;
    for id in changed {
        let sql = "SELECT uuid, timestamp FROM books WHERE id = ?";
        let row = |r: &rusqlite::Row| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?));
        let Some((uuid, added)) = db.prepare_cached(sql)?.query_row([id], row).optional()? else { continue };
        let added = moment(&added.unwrap_or_default());
        let book = Book { uuid: uuid.unwrap_or_default(), added, ..Book::default() };
        if let Some(state) = states.get(&id) {
            out.push(json!({"ChangedReadingState": {"ReadingState": shown(&book, state)}}));
            read = read.max(state.changed);
        }
    }

    collections(db, me, seen, &mut out)?;
    if !more {
        seen.created = created;
    }
    (seen.modified, seen.states) = (modified, read);
    Ok((out, more, unread))
}

/// A book as the store would describe it.
fn about(app: &Books, me: &Me, b: &Book, origin: &str) -> Value {
    let mut urls = vec![];
    let best = if b.format("KEPUB").is_some() { "KEPUB" } else { "EPUB" };
    for f in b.formats.iter().filter(|f| f.kind.eq_ignore_ascii_case(best)) {
        let Ok(fixed) = super::opf::fixed_layout(&app.file(b, f)) else { continue };
        for kind in if best == "KEPUB" { &["KEPUB"][..] } else { &["EPUB3", "EPUB"] } {
            urls.push(json!({
                "Format": if fixed { "EPUB3FL" } else { kind },
                "Size": f.size,
                "Url": format!("{origin}/kobo/{}/download/{}/{}", me.token, b.id, f.kind.to_lowercase()),
                "Platform": "Generic",
            }));
        }
    }
    let shelf = "00000000-0000-0000-0000-000000000001";
    let language = b.languages.first().map_or("en", |l| super::languages::two(l));
    let mut out = json!({
        "Categories": [shelf],
        "Contributors": null,
        "CoverImageId": b.uuid,
        "CrossRevisionId": b.uuid,
        "CurrentDisplayPrice": {"CurrencyCode": "USD", "TotalAmount": 0},
        "CurrentLoveDisplayPrice": {"TotalAmount": 0},
        "Description": b.comment,
        "DownloadUrls": urls,
        "EntitlementId": b.uuid,
        "ExternalIds": [],
        "Genre": shelf,
        "IsEligibleForKoboLove": false,
        "IsInternetArchive": false,
        "IsPreOrder": false,
        "IsSocialEnabled": true,
        "Language": if language.is_empty() { Value::Null } else { language.into() },
        "PhoneticPronunciations": {},
        "PublicationDate": time(b.published),
        "Publisher": {"Imprint": "", "Name": b.publishers.first().map(|p| &p.name)},
        "RevisionId": b.uuid,
        "Title": b.title,
        "WorkId": b.uuid,
    });
    if !b.authors.is_empty() {
        let names: Vec<&str> = b.authors.iter().map(|a| a.name.as_str()).collect();
        out["ContributorRoles"] = names.iter().map(|n| json!({"Name": n})).collect();
        out["Contributors"] = json!(names);
    }
    if let Some(s) = b.series.as_ref().filter(|s| !s.name.is_empty()) {
        out["Series"] =
            json!({"Name": s.name, "Number": b.index, "NumberFloat": b.index, "Id": series_id(&s.name)});
    }
    out
}

/// The same id for the same name everywhere: a version 3 UUID, "DNS" kind.
fn series_id(name: &str) -> String {
    let space = util::unhex("6ba7b8109dad11d180b400c04fd430c8").unwrap_or_default();
    let mut b = util::unhex(&util::md5(&[&space, name.as_bytes()].concat())).unwrap_or(vec![0; 16]);
    b[6] = b[6] & 15 | 48;
    b[8] = b[8] & 63 | 128;
    uuid(&b)
}

/// How far somebody is in a book: the rows of four tables.
struct State {
    id: i64,
    book: i64,
    user: i64,
    changed: i64,
    priority: i64,
    read: (i64, i64, i64, Option<i64>),
    statistics: (i64, Option<i64>, Option<i64>),
    bookmark: (i64, Option<f64>, Option<f64>, Option<String>, Option<String>, Option<String>),
}

/// The reading states of these books. Those that have none get one.
fn states(db: &Connection, me: &Me, books: &[i64]) -> Result<HashMap<i64, State>> {
    let list = json!(books).to_string();
    let sql = "SELECT s.book_id, s.id, s.last_modified, s.priority_timestamp,
            r.last_modified, r.read_status, r.times_started_reading, r.last_time_started_reading,
            t.last_modified, t.spent_reading_minutes, t.remaining_time_minutes,
            m.last_modified, m.progress_percent, m.content_source_progress_percent,
            m.location_value, m.location_type, m.location_source
        FROM kobo_reading_state s
        JOIN book_read_link r ON r.user_id = s.user_id AND r.book_id = s.book_id
        JOIN kobo_statistics t ON t.kobo_reading_state_id = s.id
        JOIN kobo_bookmark m ON m.kobo_reading_state_id = s.id
        WHERE s.user_id = :me AND s.book_id IN (SELECT value FROM json_each(:ids))";
    let read = || {
        library::rows(db, sql, me, &[(":ids", &list)], |r| {
            let at = |i: usize| {
                Ok::<_, rusqlite::Error>(moment(&r.get::<_, Option<String>>(i)?.unwrap_or_default()))
            };
            let started: Option<String> = r.get(7)?;
            Ok(State {
                book: r.get(0)?,
                id: r.get(1)?,
                user: me.user.id,
                changed: at(2)?,
                priority: at(3)?,
                read: (at(4)?, r.get(5)?, r.get(6)?, started.map(|t| moment(&t))),
                statistics: (at(8)?, r.get(9)?, r.get(10)?),
                bookmark: (at(11)?, r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?),
            })
        })
    };
    let mut all: HashMap<i64, State> = read()?.into_iter().map(|s| (s.book, s)).collect();
    let mut made = false;
    for book in books.iter().filter(|b| !all.contains_key(b)) {
        begin(db, me.user.id, *book)?;
        made = true;
    }
    if made {
        all = read()?.into_iter().map(|s| (s.book, s)).collect();
    }
    Ok(all)
}

/// Makes the rows of a reading state that are missing.
pub fn begin(db: &Connection, user: i64, book: i64) -> Result<()> {
    let at = stamp(now());
    let known = "SELECT 1 FROM book_read_link WHERE user_id = ? AND book_id = ?";
    if !db.prepare_cached(known)?.exists([user, book])? {
        db.prepare_cached(
            "INSERT INTO book_read_link (book_id, user_id, read_status, last_modified, times_started_reading)
             VALUES (?, ?, 0, ?, 0)",
        )?
        .execute(params![book, user, at])?;
    }
    let state = "SELECT id FROM kobo_reading_state WHERE user_id = ? AND book_id = ?";
    let state: Option<i64> = db.prepare_cached(state)?.query_row([user, book], |r| r.get(0)).optional()?;
    let state = match state {
        Some(id) => id,
        None => db
            .prepare_cached(
                "INSERT INTO kobo_reading_state (user_id, book_id, last_modified, priority_timestamp)
                 VALUES (?, ?, ?, ?)",
            )?
            .insert(params![user, book, at, at])?,
    };
    for table in ["kobo_bookmark", "kobo_statistics"] {
        db.prepare_cached(&format!(
            "INSERT INTO {table} (kobo_reading_state_id, last_modified) SELECT ?1, ?2
             WHERE NOT EXISTS (SELECT 1 FROM {table} WHERE kobo_reading_state_id = ?1)"
        ))?
        .execute(params![state, at])?;
    }
    Ok(())
}

/// Marks a book as read or not; None turns it round. The reader hears of it at
/// its next sync.
pub fn read(db: &Connection, me: &Me, book: i64, read: Option<bool>) -> Result<()> {
    begin(db, me.user.id, book)?;
    let at = stamp(now());
    db.execute(
        "UPDATE book_read_link SET read_status = ifnull(?, read_status <> 1), last_modified = ?
         WHERE user_id = ? AND book_id = ?",
        params![read, at, me.user.id, book],
    )?;
    let sql = "UPDATE kobo_reading_state SET last_modified = ? WHERE user_id = ? AND book_id = ?";
    db.execute(sql, params![at, me.user.id, book])?;
    Ok(())
}

/// From now on a reader gets nothing but the shelves marked for it. What it has
/// besides goes to the archive, which takes it off the reader.
pub fn only_shelves(db: &Connection, user: i64) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT book_id FROM kobo_synced_books WHERE user_id = ?1 AND book_id NOT IN
         (SELECT l.book_id FROM book_shelf_link l JOIN shelf h ON h.id = l.shelf
          WHERE h.user_id = ?1 AND h.kobo_sync = 1 AND l.book_id NOT NULL)",
    )?;
    let books: Vec<i64> = stmt.query_map([user], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for book in books {
        archive(db, user, book, true)?;
    }
    db.execute(
        "INSERT INTO shelf_archive (uuid, user_id, last_modified)
         SELECT uuid, user_id, ? FROM shelf WHERE user_id = ? AND ifnull(kobo_sync, 0) = 0",
        params![stamp(now()), user],
    )?;
    Ok(())
}

fn shown(book: &Book, s: &State) -> Value {
    let whole = |x: f64| if x == x.trunc() && x.abs() < 1e15 { json!(x as i64) } else { json!(x) };
    let (at, status, times, started) = &s.read;
    let status = match status {
        1 => "Finished",
        2 => "Reading",
        _ => "ReadyToRead",
    };
    let mut info = json!({"LastModified": time(*at), "Status": status, "TimesStartedReading": times});
    if let Some(at) = started {
        info["LastTimeStartedReading"] = time(*at).into();
    }
    let mut statistics = json!({"LastModified": time(s.statistics.0)});
    for (name, minutes) in [("SpentReadingMinutes", s.statistics.1), ("RemainingTimeMinutes", s.statistics.2)]
    {
        if let Some(n) = minutes.filter(|n| *n != 0) {
            statistics[name] = n.into();
        }
    }
    let (at, percent, part, value, kind, source) = &s.bookmark;
    let mut bookmark = json!({"LastModified": time(*at)});
    for (name, percent) in [("ProgressPercent", percent), ("ContentSourceProgressPercent", part)] {
        if let Some(x) = percent {
            bookmark[name] = whole(*x);
        }
    }
    if value.as_ref().is_some_and(|v| !v.is_empty()) {
        bookmark["Location"] = json!({"Value": value, "Type": kind, "Source": source});
    }
    json!({
        "EntitlementId": book.uuid,
        "Created": time(book.added),
        "LastModified": time(s.changed),
        "PriorityTimestamp": time(s.priority),
        "StatusInfo": info,
        "Statistics": statistics,
        "CurrentBookmark": bookmark,
    })
}

/// Stores what the reader tells about a book and names what was understood.
/// None when the message lacks something.
fn learn(db: &Connection, s: &State, sent: &Value) -> Option<Result<Vec<&'static str>>> {
    // A key must be there, though it may hold null.
    let part = |of: &Value, name: &str| of.as_object()?.get(name).cloned();
    let empty = |v: &Value| v.is_null() || v.as_object().is_some_and(|o| o.is_empty());
    let number = |v: Value| match v {
        Value::Null => Some(Sql::Null),
        v => v.as_f64().map(Sql::Real),
    };
    let text = |v: Value| match v {
        Value::Null => Some(Sql::Null),
        Value::String(s) => Some(Sql::Text(s)),
        _ => None,
    };
    let minutes = |v: Value| match &v {
        Value::String(s) => s.trim().parse().ok(),
        v => v.as_i64().or(v.as_f64().map(|x| x as i64)),
    };
    let at = stamp(now());
    let mut results = vec![];
    let mut todo: Vec<(String, Vec<Sql>)> = vec![];
    let bookmark = part(sent, "CurrentBookmark")?;
    if !empty(&bookmark) {
        let mut names = vec!["progress_percent", "content_source_progress_percent"];
        let mut values = vec![
            number(part(&bookmark, "ProgressPercent")?)?,
            number(part(&bookmark, "ContentSourceProgressPercent")?)?,
        ];
        let place = part(&bookmark, "Location")?;
        if !empty(&place) {
            names.extend(["location_value", "location_type", "location_source"]);
            for name in ["Value", "Type", "Source"] {
                values.push(text(part(&place, name)?)?);
            }
        }
        todo.push((update("kobo_bookmark", &names, "kobo_reading_state_id = ?"), values));
        results.push("CurrentBookmarkResult");
    }
    let statistics = part(sent, "Statistics")?;
    if !empty(&statistics) {
        let values = vec![
            Sql::Integer(minutes(part(&statistics, "SpentReadingMinutes")?)?),
            Sql::Integer(minutes(part(&statistics, "RemainingTimeMinutes")?)?),
        ];
        let names = ["spent_reading_minutes", "remaining_time_minutes"];
        todo.push((update("kobo_statistics", &names, "kobo_reading_state_id = ?"), values));
        results.push("StatisticsResult");
    }
    for (_, values) in &mut todo {
        values.push(Sql::Text(at.clone()));
        values.push(Sql::Integer(s.id));
    }
    let info = part(sent, "StatusInfo")?;
    if !empty(&info) {
        let status = match part(&info, "Status")?.as_str()? {
            "ReadyToRead" => 0,
            "Finished" => 1,
            "Reading" => 2,
            _ => return None,
        };
        let (mut names, mut values) = (vec!["read_status"], vec![Sql::Integer(status)]);
        if status == 2 && s.read.1 != 2 {
            names.extend(["times_started_reading", "last_time_started_reading"]);
            values.extend([Sql::Integer(s.read.2 + 1), Sql::Text(at.clone())]);
        }
        values.extend([Sql::Text(at.clone()), Sql::Integer(s.book), Sql::Integer(s.user)]);
        todo.push((update("book_read_link", &names, "book_id = ? AND user_id = ?"), values));
        results.push("StatusInfoResult");
    }
    if !results.is_empty() {
        let sql = "UPDATE kobo_reading_state SET last_modified = ?, priority_timestamp = ? WHERE id = ?";
        todo.push((sql.into(), vec![Sql::Text(at.clone()), Sql::Text(at), Sql::Integer(s.id)]));
    }
    for (sql, values) in todo {
        if let Err(e) = db.execute(&sql, rusqlite::params_from_iter(values)) {
            return Some(Err(e.into()));
        }
    }
    Some(Ok(results))
}

/// An update that touches the row, and its date, only when a value changes.
fn update(table: &str, names: &[&str], which: &str) -> String {
    let set: Vec<String> = names.iter().enumerate().map(|(i, n)| format!("{n} = ?{}", i + 1)).collect();
    let differ: Vec<String> =
        names.iter().enumerate().map(|(i, n)| format!("{n} IS NOT ?{}", i + 1)).collect();
    let mut next = names.len() + 1;
    let which: String = which
        .split('?')
        .enumerate()
        .map(|(i, part)| {
            let mark = if i == 0 {
                String::new()
            } else {
                format!("?{}", {
                    next += 1;
                    next
                })
            };
            mark + part
        })
        .collect();
    format!(
        "UPDATE {table} SET {}, last_modified = ?{} WHERE {which} AND ({})",
        set.join(", "),
        names.len() + 1,
        differ.join(" OR ")
    )
}

/// Archives a book for somebody, or takes it back. An archived one leaves the
/// reader at its next sync.
pub fn archive(db: &Connection, user: i64, book: i64, archived: bool) -> Result<()> {
    let at = stamp(now());
    let known = db.execute(
        "UPDATE archived_book SET is_archived = ?, last_modified = ? WHERE user_id = ? AND book_id = ?",
        params![archived, at, user, book],
    )?;
    if known == 0 {
        db.execute(
            "INSERT INTO archived_book (user_id, book_id, is_archived, last_modified) VALUES (?, ?, ?, ?)",
            params![user, book, archived, at],
        )?;
    }
    db.execute("DELETE FROM kobo_synced_books WHERE user_id = ? AND book_id = ?", [user, book])?;
    Ok(())
}

// ----------------------------------------------------------- collections

/// Shelves that are new, changed or gone.
fn collections(db: &Connection, me: &Me, seen: &mut Seen, out: &mut Vec<Value>) -> Result<()> {
    let mut last = seen.tags;
    let sql = "SELECT uuid, last_modified FROM shelf_archive WHERE user_id = :me ORDER BY id";
    let row = |r: &rusqlite::Row| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?));
    for (id, at) in library::rows(db, sql, me, &[], row)? {
        let at = moment(&at.unwrap_or_default());
        last = last.max(at);
        out.push(json!({"DeletedTag": {"Tag": {"Id": id, "LastModified": time(at)}}}));
    }
    db.execute("DELETE FROM shelf_archive WHERE user_id = ?", [me.user.id])?;
    let synced = if me.user.only_shelves { "AND h.kobo_sync" } else { "" };
    let sql = format!(
        "SELECT h.id FROM shelf h WHERE h.user_id = :me {synced} AND (datetime(h.last_modified) > :tags
            OR EXISTS (SELECT 1 FROM book_shelf_link k WHERE k.shelf = h.id AND datetime(k.date_added) > :tags))
         ORDER BY datetime(h.last_modified), h.id"
    );
    let since = stamp(seen.tags);
    for id in library::rows(db, &sql, me, &[(":tags", &since)], |r| r.get::<_, i64>(0))? {
        let Some(shelf) = shelves::get(db, id)? else { continue };
        let sql = "SELECT b.uuid FROM book_shelf_link k JOIN books b ON b.id = k.book_id
                   WHERE k.shelf = :shelf ORDER BY k.id";
        let items = library::rows(db, sql, me, &[(":shelf", &id)], |r| {
            Ok(json!({"RevisionId": r.get::<_, Option<String>>(0)?, "Type": "ProductRevisionTagItem"}))
        })?;
        last = last.max(shelf.changed);
        let kind = if shelf.created > seen.tags { "NewTag" } else { "ChangedTag" };
        out.push(json!({kind: {"Tag": {
            "Created": time(shelf.created),
            "Id": shelf.uuid,
            "Items": items,
            "LastModified": time(shelf.changed),
            "Name": shelf.name,
            "Type": "UserTag",
        }}}));
    }
    seen.tags = last;
    Ok(())
}

fn own_shelf(db: &Connection, me: &Me, uuid: &str) -> Result<Option<shelves::Shelf>> {
    let sql = "SELECT id FROM shelf WHERE uuid = ? AND user_id = ?";
    let id: Option<i64> =
        db.prepare_cached(sql)?.query_row(params![uuid, me.user.id], |r| r.get(0)).optional()?;
    Ok(id.map(|id| shelves::get(db, id)).transpose()?.flatten())
}

/// The books a reader names in a list of items; those that are not ours are
/// left out.
fn named_books(db: &Connection, me: &Me, items: &[Value]) -> Result<Vec<i64>> {
    let mut out = vec![];
    for item in items.iter().filter(|i| i["Type"] == "ProductRevisionTagItem") {
        if let Some(book) = library::one(db, me, "b.uuid = :x", &item["RevisionId"].as_str(), false)? {
            out.push(book.id);
        }
    }
    Ok(out)
}

fn shelve(db: &Connection, me: &Me, shelf: &shelves::Shelf, items: &[Value]) -> Result<()> {
    for book in named_books(db, me, items)? {
        shelves::add(db, shelf.id, book)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes() {
        let note = "eyJ2ZXJzaW9uIjogIjEtMS0wIiwgImRhdGEiOiB7InJhd19rb2JvX3N0b3JlX3Rva2VuIjogImEuYiIsICJib29rc19sYXN0X2NyZWF0ZWQiOiAxNzYyNzAwNDAwLjM2MDY5MywgImJvb2tzX2xhc3RfbW9kaWZpZWQiOiAtNjIxMzU1OTY4MDAuMH19";
        let seen = Seen::read(note);
        assert_eq!((seen.store.as_str(), seen.created, seen.modified), ("a.b", 1762700400360693, NEVER));
        assert_eq!(Seen::read(&seen.write()), seen);
        assert_eq!(Seen::read("abc.def").store, "abc.def");
        for odd in ["", "%%%", "e30=", "bnVsbA==", "eyJ2ZXJzaW9uIjoiMC05IiwiZGF0YSI6e319"] {
            assert_eq!(Seen::read(odd).modified, NEVER);
        }
        assert_eq!(series_id("Emma"), "c5db9a87-974d-38db-a122-0162505fe150");
    }

    #[test]
    fn answers() {
        let crate::http::Out::Bytes(b) = answer(&json!({"a": "é\"😀"})).body else { panic!() };
        assert_eq!(std::str::from_utf8(&b).unwrap(), r#"{"a":"\u00e9\"\ud83d\ude00"}"#);
        assert_eq!(
            update("t", &["a", "b"], "c = ?"),
            "UPDATE t SET a = ?1, b = ?2, last_modified = ?3 WHERE c = ?4 AND (a IS NOT ?1 OR b IS NOT ?2)"
        );
    }
}
