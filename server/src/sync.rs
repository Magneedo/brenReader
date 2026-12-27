//! What a reader's devices know about books and articles: places, marks,
//! favorites, what is finished and what was opened, and how the apps are set.
//! `docs/sync.md` describes how apps talk to it. Read and starred articles are
//! not here: they belong to the feeds and travel through the Google Reader
//! interface.

use std::fs::File;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};

use crate::accounts::{Accounts, Me, bearer};
use crate::http::{Req, Res, Status};
use crate::{db, time};

/// The longest request, and what fits into one answer.
const BODY: u64 = 4 << 20;
const PAGE: usize = 2000;
const PAGE_BYTES: usize = 2 << 20;
/// Changes in one request, letters in one value, rows of one account.
const MOST: usize = 2000;
const LONGEST: usize = 16 << 10;
const ROWS: i64 = 200_000;
/// A clock may be this wrong before we mind (ms).
const SKEW: i64 = 60_000;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS sync(
        me INTEGER NOT NULL REFERENCES account ON DELETE CASCADE, doc TEXT NOT NULL, kind TEXT NOT NULL, id TEXT NOT NULL,
        at INTEGER NOT NULL, n INTEGER NOT NULL, value TEXT,
        PRIMARY KEY(me, doc, kind, id)) WITHOUT ROWID;
    CREATE UNIQUE INDEX IF NOT EXISTS sync_n ON sync(me, n);
    CREATE INDEX IF NOT EXISTS sync_kind ON sync(me, kind, at) WHERE value IS NOT NULL;";
const COLUMNS: &str = "doc, kind, id, at, value, n";

pub struct Sync {
    db: Mutex<Connection>,
}

/// One thing about one book or article, or a setting. Null as a value means it
/// is gone.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub doc: String,
    pub kind: String,
    /// Which mark or setting; "" for everything of which there is one.
    pub id: String,
    /// When, in ms.
    pub at: i64,
    pub value: Value,
}

/// What became of changes.
#[derive(Default)]
pub struct Applied {
    /// What is new to this server.
    pub taken: Vec<Change>,
    /// What stands where something sent was too old to count.
    pub stands: Vec<Change>,
    /// The places in the list of what can never be taken.
    pub refused: Vec<usize>,
}

/// What happened since a moment: the counter to ask with next time, whether
/// there is more, and the changes.
pub struct News {
    pub now: i64,
    pub more: bool,
    pub changes: Vec<Change>,
}

impl Change {
    pub fn new(doc: &str, kind: &str, id: &str, value: Value) -> Change {
        let at = (time::micros() / 1000) as i64;
        Change { doc: doc.into(), kind: kind.into(), id: id.into(), at, value }
    }

    fn read(from: &Value) -> Option<Change> {
        let text = |name: &str| from.get(name).map_or(Some(""), Value::as_str).map(str::to_string);
        let (doc, kind, id) = (text("doc")?, text("kind")?, text("id")?);
        let one = Change { doc, kind, id, at: whole(from.get("at")?)?, value: from.get("value")?.clone() };
        one.sound().then_some(one)
    }

    pub fn json(&self) -> Value {
        json!({ "doc": self.doc, "kind": self.kind, "id": self.id, "at": self.at, "value": self.value })
    }

    fn of(row: &Row) -> rusqlite::Result<Change> {
        let value: Option<String> = row.get(4)?;
        let value = value.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or(Value::Null);
        Ok(Change { doc: row.get(0)?, kind: row.get(1)?, id: row.get(2)?, at: row.get(3)?, value })
    }

    /// Whether it is something that other devices can make sense of.
    fn sound(&self) -> bool {
        let hex = |s: &str| s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let doc = match self.doc.split_once(':') {
            Some(("book", id)) => {
                let parts: Vec<&str> = id.split('-').collect();
                parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12]) && parts.iter().all(|p| hex(p))
            }
            Some(("file", id)) => id.len() == 64 && hex(id),
            Some(("article", id)) => {
                (1..=19).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) && !id.starts_with('0')
            }
            Some(("app", id)) => id == "settings" && self.kind == "setting",
            _ => false,
        };
        let part = |name: &str| self.value.get(name).is_none_or(share);
        let text = |name: &str| self.value.get(name).is_none_or(Value::is_string);
        let count = |name: &str| {
            self.value.get(name).is_none_or(|v| whole(v).is_some_and(|n| (0..1 << 31).contains(&n)))
        };
        let place = self.value.is_object()
            && count("c")
            && count("p")
            && part("f")
            && part("all")
            && text("q")
            && text("by");
        let word = |name: &str| self.value.get(name).and_then(Value::as_str).unwrap_or("");
        let fits = match self.kind.as_str() {
            "place" => place && self.id.is_empty(),
            "mark" => {
                let id = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
                let colour = matches!(word("color"), "" | "blue" | "yellow" | "green" | "pink");
                let known = matches!(word("type"), "bookmark" | "highlight") && colour;
                (1..=64).contains(&self.id.len())
                    && self.id.bytes().all(id)
                    && (self.value.is_null() || place && known && text("text") && text("note"))
            }
            "setting" => {
                let name =
                    (1..=200).contains(&self.id.len()) && self.id.bytes().all(|b| b.is_ascii_graphic());
                return doc
                    && self.doc.starts_with("app:")
                    && name
                    && self.at >= 0
                    && (self.value.is_null() || self.value.is_string());
            }
            "favorite" | "finished" | "opened" => self.id.is_empty() && self.value == json!(true),
            "send" => {
                let device = self.id.len() == 16 && hex(&self.id);
                device && self.doc.starts_with("book:") && (self.value.is_null() || self.value == json!(true))
            }
            _ => return false,
        };
        let alone = self.kind == "mark" || self.id.is_empty() && self.kind != "send";
        let gone = self.value.is_null() && alone;
        doc && self.at >= 0 && (fits || gone)
    }
}

/// A whole number, also when it was written with a point.
fn whole(value: &Value) -> Option<i64> {
    let exact = value.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15);
    value.as_i64().or(exact.map(|f| f as i64))
}

/// From 0 to 1.
fn share(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n))
}

/// What settings are changes of.
const SETTINGS: &str = "app:settings";

impl Sync {
    /// Its table lives in the server's own database.
    pub fn load(path: &Path) -> Result<Sync> {
        File::options().create(true).append(true).mode(0o600).open(path)?;
        let db = db::open(path)?;
        db.execute_batch(TABLES)?;
        Ok(Sync { db: Mutex::new(db) })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes changes in. The newest one counts for each thing, whatever the
    /// order in which they come, and the same one twice is no news.
    pub fn apply(&self, me: &Me, changes: &[Change]) -> Result<Applied> {
        let now = (time::micros() / 1000) as i64;
        let mut db = self.db();
        let all = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut done = Applied::default();
        {
            let mut get = all.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM sync WHERE me=? AND doc=? AND kind=? AND id=?"
            ))?;
            let mut put = all.prepare_cached(
                "INSERT OR REPLACE INTO sync(me,doc,kind,id,at,n,value) VALUES(?,?,?,?,?,?,?)",
            )?;
            let most = "SELECT coalesce(max(n),0) FROM sync WHERE me=?";
            let mut n: i64 = all.prepare_cached(most)?.query_row([me.id], |r| r.get(0))?;
            let count = "SELECT count(*) FROM sync WHERE me=?";
            let mut rows: i64 = all.prepare_cached(count)?.query_row([me.id], |r| r.get(0))?;
            for (i, one) in changes.iter().enumerate() {
                let text = one.value.to_string();
                if !one.sound() || text.len() > LONGEST {
                    done.refused.push(i);
                    continue;
                }
                let at = if one.at > now + 2 * SKEW { now } else { one.at };
                let old = get.query_row(params![me.id, one.doc, one.kind, one.id], Change::of).optional()?;
                match old {
                    Some(old) if old.value == one.value && old.at >= at => continue,
                    // At the same moment the greater text wins, on every device.
                    Some(old) if (old.at, old.value.to_string()) > (at, text.clone()) => {
                        done.stands.push(old);
                        continue;
                    }
                    None if rows >= ROWS => {
                        done.refused.push(i);
                        continue;
                    }
                    None => rows += 1,
                    _ => {}
                }
                n += 1;
                let value = (!one.value.is_null()).then_some(text);
                put.execute(params![me.id, one.doc, one.kind, one.id, at, n, value])?;
                done.taken.push(Change { at, ..one.clone() });
            }
        }
        all.commit()?;
        Ok(done)
    }

    /// What is new after `since`, as much as fits into one answer.
    pub fn since(&self, me: &Me, since: i64) -> Result<News> {
        let db = self.db();
        let sql = format!("SELECT {COLUMNS} FROM sync WHERE me=? AND n>? ORDER BY n LIMIT {}", PAGE + 1);
        let mut stm = db.prepare_cached(&sql)?;
        let mut rows = stm.query([me.id, since])?;
        let (mut news, mut size) = (News { now: since, more: false, changes: vec![] }, 0);
        while let Some(row) = rows.next()? {
            if news.changes.len() == PAGE || size > PAGE_BYTES {
                news.more = true;
                break;
            }
            size += row.get_ref(4)?.as_str_or_null()?.map_or(0, str::len);
            news.changes.push(Change::of(row)?);
            news.now = row.get(5)?;
        }
        Ok(news)
    }

    /// The counter to ask with for what is new from now on.
    pub fn now(&self, me: &Me) -> Result<i64> {
        let sql = "SELECT coalesce(max(n),0) FROM sync WHERE me=?";
        Ok(self.db().prepare_cached(sql)?.query_row([me.id], |r| r.get(0))?)
    }

    /// Everything that is there about one book or article.
    pub fn of(&self, me: &Me, doc: &str) -> Result<Vec<Change>> {
        let sql = format!("SELECT {COLUMNS} FROM sync WHERE me=? AND doc=? AND value IS NOT NULL");
        self.list(&sql, params![me.id, doc])
    }

    /// A change made here and now: later than all there is about the same
    /// thing, also when that came from a clock that is ahead of ours.
    pub fn change(&self, me: &Me, doc: &str, kind: &str, id: &str, value: Value) -> Result<Change> {
        let new = Change::new(doc, kind, id, value);
        let sql = "SELECT at FROM sync WHERE me=? AND doc=? AND kind=? AND id=?";
        let old: Option<i64> = self
            .db()
            .prepare_cached(sql)?
            .query_row(params![me.id, doc, kind, id], |r| r.get(0))
            .optional()?;
        Ok(Change { at: new.at.max(old.map_or(0, |at| at + 1)), ..new })
    }

    /// A setting that goes with the account on all its devices.
    pub fn setting(&self, me: &Me, id: &str) -> Result<Option<String>> {
        let sql = "SELECT value FROM sync WHERE me=? AND doc=? AND kind='setting' AND id=?";
        let value: Option<Option<String>> = self
            .db()
            .prepare_cached(sql)?
            .query_row(params![me.id, SETTINGS, id], |r| r.get(0))
            .optional()?;
        Ok(value.flatten().and_then(|v| serde_json::from_str(&v).ok()))
    }

    /// Such a setting with a new value.
    pub fn reset(&self, me: &Me, id: &str, value: &str) -> Result<Change> {
        self.change(me, SETTINGS, "setting", id, json!(value))
    }

    /// Everything of one kind, the newest first.
    pub fn kind(&self, me: &Me, kind: &str) -> Result<Vec<Change>> {
        let sql = format!(
            "SELECT {COLUMNS} FROM sync WHERE me=? AND kind=? AND value IS NOT NULL ORDER BY at DESC"
        );
        self.list(&sql, params![me.id, kind])
    }

    fn list(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Change>> {
        let db = self.db();
        let mut stm = db.prepare_cached(sql)?;
        let all = stm.query_map(args, Change::of)?.collect::<rusqlite::Result<_>>()?;
        Ok(all)
    }

    /// "/sync" and "/sync/sign-in", for apps and for our own pages.
    pub fn serve(&self, req: &mut Req, accounts: &Accounts) -> Result<Res> {
        let door = match req.parts().get(1..) {
            Some([]) => false,
            Some([door]) if door == "sign-in" => true,
            Some([door]) if door == "sign-out" && req.is_post() => {
                accounts.end_device(bearer(req).ok_or(Status(401))?)?;
                return Ok(Res::json(&json!({})));
            }
            _ => bail!(Status(404)),
        };
        if !req.is_post() {
            bail!(Status(405));
        }
        if door {
            return sign_in(req, accounts);
        }
        let me = match accounts.device(req)? {
            None if req.own() => accounts.visitor(req)?,
            me => me,
        };
        let Some(me) = me else { bail!(Status(401)) };
        let asked: Value = serde_json::from_slice(&req.body(BODY)?).map_err(|_| Status(400))?;
        let (mut out, taken) = self.answer(&me, &asked)?;
        let takes = asked["takes"].as_array().is_some_and(|all| all.contains(&json!("send")));
        if takes && let Some(device) = accounts.takes(req)? {
            out["device"] = device.into();
            out["devices"] = json!(accounts.takers(&me)?);
        }
        crate::server().told(&me, &taken)?;
        Ok(Res::json(&out))
    }

    /// Answers a request; also gives what is new to this server, so that others
    /// can hear of it.
    pub fn answer(&self, me: &Me, asked: &Value) -> Result<(Value, Vec<Change>)> {
        let none = vec![];
        let since = asked.get("since").map_or(Some(0), whole);
        let list = asked.get("changes").map_or(Some(&none), Value::as_array);
        let (Some(since), Some(list)) = (since, list) else { bail!(Status(400)) };
        if list.len() > MOST {
            bail!(Status(413));
        }
        // A clock that is wrong is wrong by the same minutes for all it says.
        let now = (time::micros() / 1000) as i64;
        let off = asked.get("clock").and_then(whole).map_or(0, |clock| now.saturating_sub(clock));
        let off = if off.abs() > SKEW { (off as f64 / 1000.0).round() as i64 * 1000 } else { 0 };
        let (mut changes, mut places, mut refused) = (vec![], vec![], vec![]);
        for (i, one) in list.iter().enumerate() {
            match Change::read(one) {
                Some(one) => {
                    // A slow clock is put right up to now at most: a change that
                    // follows one from here has our time already.
                    let at = match one.at.saturating_add(off).max(0) {
                        at if off > 0 => at.min(now).max(one.at),
                        at => at,
                    };
                    changes.push(Change { at, ..one });
                    places.push(i);
                }
                None => refused.push(i),
            }
        }
        let done = if changes.is_empty() { Applied::default() } else { self.apply(me, &changes)? };
        refused.extend(done.refused.iter().map(|i| places[*i]));
        // A counter ahead of ours comes from before a backup was put back.
        let mut news = self.since(me, 0.max(since))?;
        let again = since > self.now(me)?;
        if again {
            news = self.since(me, 0)?;
        }
        let known = |one: &Change| {
            news.changes.iter().any(|n| (&n.doc, &n.kind, &n.id) == (&one.doc, &one.kind, &one.id))
        };
        let stands: Vec<Change> = done.stands.into_iter().filter(|s| !known(s)).collect();
        let changes: Vec<Value> = stands.iter().chain(&news.changes).map(Change::json).collect();
        let mut out = json!({ "now": news.now, "more": news.more, "changes": changes });
        if !refused.is_empty() {
            out["refused"] = json!(refused);
        }
        if again {
            out["again"] = json!(true);
        }
        Ok((out, done.taken))
    }
}

/// A name and password for a token.
fn sign_in(req: &mut Req, accounts: &Accounts) -> Result<Res> {
    let asked: Value = serde_json::from_slice(&req.body(64 << 10)?).map_err(|_| Status(400))?;
    let text = |name: &str| asked[name].as_str().unwrap_or("");
    let (name, word) = (text("name"), text("password"));
    let Some(me) = accounts.app(req, name, word)? else { bail!(Status(401)) };
    // A token makes no others, or taking it back would not end it.
    let token = match accounts.token(word)? {
        Some(_) => word.to_string(),
        None => {
            let device = Some(text("device").trim()).filter(|d| !d.is_empty()).unwrap_or("brenReader");
            accounts.new_device(&me, device)?
        }
    };
    let open = crate::server().feeds.system()?.get("api_enabled").yes();
    let feeds = open.then_some(me.feeds);
    let out = json!({ "token": token, "books": true, "feeds": feeds });
    Ok(Res::json(&out).with("Cache-Control", "no-store"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;

    const BOOK: &str = "book:00000000-1111-2222-3333-444444444444";

    fn me(id: i64) -> Me {
        Me { id, ..Me::default() }
    }

    fn with(test: impl FnOnce(&Sync)) {
        let path = std::env::temp_dir().join(format!("brenreader-{}.db", util::token(8)));
        let sync = Sync::load(&path).unwrap();
        let accounts = "CREATE TABLE account(id INTEGER PRIMARY KEY); \
             WITH RECURSIVE n(i) AS (SELECT 0 UNION SELECT i+1 FROM n WHERE i<20) INSERT INTO account SELECT i FROM n;";
        sync.db().execute_batch(accounts).unwrap();
        test(&sync);
        for end in ["", "-wal", "-shm"] {
            _ = std::fs::remove_file(format!("{}{end}", path.display()));
        }
    }

    fn at(at: i64, kind: &str, id: &str, value: Value) -> Value {
        json!({ "doc": BOOK, "kind": kind, "id": id, "at": at, "value": value })
    }

    fn mark(note: &str) -> Value {
        json!({ "type": "highlight", "c": 3, "f": 0.5, "text": "words", "note": note, "color": "pink" })
    }

    /// What a device has after it kept asking.
    fn all(sync: &Sync, me: &Me) -> Vec<Value> {
        let (mut since, mut out) = (0, vec![]);
        loop {
            let news = sync.answer(me, &json!({ "since": since })).unwrap().0;
            out.extend(news["changes"].as_array().unwrap().iter().cloned());
            since = news["now"].as_i64().unwrap();
            if news["more"] == json!(false) {
                out.sort_by_key(Value::to_string);
                return out;
            }
        }
    }

    #[test]
    fn devices_agree_whatever_the_order() {
        let sent = [
            at(1000, "place", "", json!({ "c": 1, "f": 0.1, "all": 0.1 })),
            at(2000, "place", "", json!({ "c": 2, "f": 0.2, "all": 0.2 })),
            at(2000, "place", "", json!({ "c": 9, "f": 0.9, "all": 0.9 })),
            at(1500, "mark", "m1", mark("one")),
            at(1700, "mark", "m1", Value::Null),
            at(1600, "mark", "m1", mark("late")),
            at(1600, "mark", "m2", mark("ü \u{1F600}")),
            at(1, "favorite", "", json!(true)),
        ];
        with(|sync| {
            let mut ends = vec![];
            for turn in 0..sent.len() {
                let who = me(turn as i64);
                for i in 0..sent.len() * 2 {
                    let one = &sent[(i * if turn % 2 == 0 { 1 } else { 5 } + turn) % sent.len()];
                    sync.answer(&who, &json!({ "changes": [one] })).unwrap();
                }
                let before = all(sync, &who);
                let now = sync.answer(&who, &json!({ "since": 0, "changes": sent })).unwrap();
                assert!(now.1.is_empty(), "sending again is no news");
                assert_eq!(all(sync, &who), before);
                ends.push(before);
            }
            assert_eq!(ends[0].len(), 4);
            assert!(ends.iter().all(|e| *e == ends[0]), "{ends:#?}");
            let gone = ends[0].iter().find(|c| c["id"] == "m1").unwrap();
            assert_eq!((&gone["value"], &gone["at"]), (&Value::Null, &json!(1700)));
        });
    }

    #[test]
    fn two_devices_with_wrong_clocks() {
        with(|sync| {
            let (who, now) = (me(1), (time::micros() / 1000) as i64);
            let place = |c: i64| json!({ "c": c, "f": 0.0 });
            // One is a day ahead and says so, the other a year behind.
            let day = 86_400_000;
            let ahead =
                json!({ "clock": now + day, "changes": [at(now + day - 5000, "place", "", place(1))] });
            let first = sync.answer(&who, &ahead).unwrap().0;
            assert!((first["changes"][0]["at"].as_i64().unwrap() - now + 5000).abs() < 1000);
            let year = 365 * day;
            let behind = json!({ "clock": now - year, "since": first["now"], "changes": [at(now - year - 1000, "place", "", place(2))] });
            let second = sync.answer(&who, &behind).unwrap().0;
            assert_eq!(second["changes"][0]["value"]["c"], 2);
            // A clock that is ahead and does not say so cannot win for ever.
            sync.answer(&who, &json!({ "changes": [at(now + year, "place", "", place(3))] })).unwrap();
            assert!(sync.of(&who, BOOK).unwrap()[0].at < now + 5000);
            // A clock a little slow, on a device that changes what it just heard of.
            let slow = now - 100_000;
            for c in 5..9 {
                let last = sync.of(&who, BOOK).unwrap()[0].at;
                let next = json!({ "clock": slow, "changes": [at(last + 1, "place", "", place(c))] });
                sync.answer(&who, &next).unwrap();
                let now = &sync.of(&who, BOOK).unwrap()[0];
                assert_eq!(now.value["c"], c);
                assert!(now.at <= last + 1000);
            }
            // One that is ahead, by no whole minutes, answers within seconds.
            let seen = sync.of(&who, BOOK).unwrap()[0].at;
            let ahead = (seen + 1).max((time::micros() / 1000) as i64) + 3_036_000;
            let next = json!({ "clock": ahead, "changes": [at(ahead, "place", "", place(9))] });
            sync.answer(&who, &next).unwrap();
            assert_eq!(sync.of(&who, BOOK).unwrap()[0].value["c"], 9);
            // Who comes too late hears what counts, though it is no news.
            let since = sync.answer(&who, &json!({ "since": 0 })).unwrap().0["now"].clone();
            let late = json!({ "since": since, "changes": [at(now - day, "place", "", place(4))] });
            let late = sync.answer(&who, &late).unwrap().0;
            assert_eq!(late["changes"][0]["value"]["c"], 9);
        });
    }

    #[test]
    fn everybody_has_their_own() {
        with(|sync| {
            let (a, b) = (me(1), me(2));
            sync.answer(&a, &json!({ "changes": [at(5, "mark", "m", mark("a"))] })).unwrap();
            assert!(all(sync, &b).is_empty() && sync.of(&b, BOOK).unwrap().is_empty());
            sync.answer(&b, &json!({ "changes": [at(9, "mark", "m", Value::Null)] })).unwrap();
            assert_eq!(sync.of(&a, BOOK).unwrap()[0].value["note"], "a");
            assert_eq!(sync.kind(&a, "mark").unwrap().len(), 1);
            sync.db().execute("DELETE FROM account WHERE id = 1", []).unwrap();
            assert_eq!((all(sync, &a).len(), all(sync, &b).len()), (0, 1));
        });
    }

    #[test]
    fn a_book_goes_to_a_device_once() {
        with(|sync| {
            let (who, device) = (me(1), "0123456789abcdef");
            let send = |time: i64, value: Value| json!({ "changes": [at(time, "send", device, value)] });
            let waits = || sync.of(&who, BOOK).unwrap().iter().any(|c| c.kind == "send");
            sync.answer(&who, &send(5, json!(true))).unwrap();
            assert!(waits());
            sync.answer(&who, &send(6, Value::Null)).unwrap();
            assert!(!waits(), "it was loaded");
            sync.answer(&who, &send(5, json!(true))).unwrap();
            assert!(!waits(), "and is not loaded again");
            sync.answer(&who, &send(7, json!(true))).unwrap();
            assert!(waits(), "unless somebody sends it again");
        });
    }

    #[test]
    fn a_change_made_here_counts_after_a_fast_clock() {
        with(|sync| {
            let (who, device) = (me(1), "0123456789abcdef");
            let ahead = (time::micros() / 1000) as i64 + 30_000;
            let made = |value: Value| sync.change(&who, BOOK, "send", device, value).unwrap();
            sync.answer(&who, &json!({ "changes": [at(ahead, "send", device, Value::Null)] })).unwrap();
            assert_eq!(made(json!(true)).at, ahead + 1);
            assert_eq!(sync.apply(&who, &[made(json!(true))]).unwrap().taken.len(), 1);
            assert_eq!(sync.apply(&who, &[made(Value::Null)]).unwrap().taken.len(), 1);
        });
    }

    #[test]
    fn settings_travel() {
        with(|sync| {
            let who = me(1);
            let set = |at: i64, value: Value| {
                let id = "fulltext:feed/12";
                let one =
                    json!({ "doc": "app:settings", "kind": "setting", "id": id, "at": at, "value": value });
                sync.answer(&who, &json!({ "changes": [one] })).unwrap().0
            };
            assert!(set(1, json!("0")).get("refused").is_none());
            // Two that nobody knows the time of: the same one wins everywhere.
            set(1, json!("1"));
            let out = set(1, json!("0"));
            assert_eq!(out["changes"][0]["value"], json!("1"));
            set(2, Value::Null);
            assert_eq!(all(sync, &who)[0]["value"], Value::Null);
        });
    }

    #[test]
    fn limits() {
        with(|sync| {
            let who = me(1);
            let long = "x".repeat(LONGEST);
            let wrong = [
                json!(7),
                at(-1, "favorite", "", json!(true)),
                at(1, "favorite", "", json!("yes")),
                at(1, "favorite", "x", json!(true)),
                at(1, "colour", "", json!(true)),
                at(1, "place", "", json!({ "f": 1.5 })),
                at(1, "place", "", json!({ "c": 0.5 })),
                at(1, "send", "", Value::Null),
                at(1, "send", "0123456789abcdeX", json!(true)),
                at(1, "send", "0123456789abcdef", json!("yes")),
                json!({ "doc": "article:7", "kind": "send", "id": "0123456789abcdef", "at": 1, "value": true }),
                at(1, "mark", "", mark("")),
                at(1, "mark", "a/b", mark("")),
                at(1, "mark", "a", mark(&long)),
                json!({ "doc": "book:../../x", "kind": "favorite", "at": 1, "value": true }),
                json!({ "doc": "article:007", "kind": "favorite", "at": 1, "value": true }),
                json!({ "doc": BOOK, "kind": "favorite", "at": 1 }),
                at(1, "setting", "menu", json!("[]")),
                json!({ "doc": "app:settings", "kind": "favorite", "at": 1, "value": true }),
                json!({ "doc": "app:settings", "kind": "favorite", "at": 1, "value": null }),
                json!({ "doc": "app:other", "kind": "setting", "id": "menu", "at": 1, "value": "[]" }),
                json!({ "doc": "app:settings", "kind": "setting", "id": "", "at": 1, "value": "[]" }),
                json!({ "doc": "app:settings", "kind": "setting", "id": "a b", "at": 1, "value": "[]" }),
                json!({ "doc": "app:settings", "kind": "setting", "id": "menu", "at": 1, "value": ["library"] }),
            ];
            let mut sent = wrong.to_vec();
            sent.push(at(1, "finished", "", json!(true)));
            let out = sync.answer(&who, &json!({ "changes": sent })).unwrap().0;
            assert_eq!(out["refused"].as_array().unwrap().len(), wrong.len());
            assert_eq!(out["changes"].as_array().unwrap().len(), 1);
            assert!(sync.answer(&who, &json!({ "changes": vec![1; MOST + 1] })).is_err());
            for odd in [json!({ "since": "x" }), json!({ "changes": 5 })] {
                assert!(sync.answer(&who, &odd).is_err());
            }
            let many = |from: usize| {
                (from..from + MOST).map(|i| at(1, "mark", &i.to_string(), mark(""))).collect::<Vec<_>>()
            };
            for i in 0..3 {
                sync.answer(&who, &json!({ "changes": many(i * MOST) })).unwrap();
            }
            assert_eq!(all(sync, &who).len(), 3 * MOST + 1);
            let ahead = sync.answer(&who, &json!({ "since": 1_000_000 })).unwrap().0;
            assert_eq!((&ahead["again"], &ahead["more"]), (&json!(true), &json!(true)));
        });
    }
}
