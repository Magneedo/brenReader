//! One sign-in for a brenReader Server, which keeps places, marks, favorites,
//! finished and opened books and some settings the same on every device
//! (`server/docs/sync.md`).
//! While somebody is signed in, triggers in the database note what changes and
//! when; [`run`] sends that and takes over what other devices did.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};

use crate::db::{self, db, view};
use crate::markup::{Block, Chapter};
use crate::net::{self, Refused, Request};
use crate::{address, feeds, opds};

/// The most changes and text in one request; the server takes four times that.
const MOST: usize = 500;
const LARGEST: usize = 1 << 20;
/// The server takes 16 KB for one mark.
const LONGEST: usize = 6000;
/// Letters that find a place again.
const LETTERS: usize = 64;
/// Whose exact places we can read. The app was called that once; places that
/// are already on servers and devices still say so.
const US: &str = "b-reader";

/// What a change of the settings that go with the account is called here.
pub const APP: &str = "app";

/// One sync, sign-in or sign-out at a time.
static BUSY: Mutex<()> = Mutex::new(());

/// Name and server of who is signed in.
pub fn account() -> Option<(String, String)> {
    db::setting("sync_token")?;
    Some((db::setting("sync_user")?, db::setting("sync_url")?))
}

struct Change {
    doc: String,
    kind: String,
    id: String,
    at: i64,
    value: Value,
}

impl Change {
    fn read(one: &Value) -> Option<Change> {
        let text = |name: &str| one[name].as_str().unwrap_or_default().to_string();
        Some(Change {
            doc: text("doc"),
            kind: text("kind"),
            id: text("id"),
            at: one["at"].as_i64()?,
            value: one["value"].clone(),
        })
    }
}

fn post(url: &str, token: &str, body: Value) -> Result<Vec<u8>> {
    let request = Request {
        url,
        headers: &[
            ("Authorization", &format!("Bearer {token}")),
            ("Content-Type", "application/json"),
        ],
        form: Some(body.to_string()),
        limit: 64 << 20,
        // A password or token must not follow to another server.
        follow: false,
        ..Default::default()
    };
    let answer = net::fetch(&request)?;
    #[cfg(feature = "kobo")]
    if let Some(date) = answer.0.header("date") {
        crate::web::set_clock(date);
    }
    Ok(answer.1)
}

// ------------------------------------------------------------------ sign-in

/// Signs in to feeds, books and sync at once. The password is not kept, only
/// the token the server gives for it. Says what there is.
pub fn sign_in(address: &str, name: &str, password: &str) -> Result<String> {
    let address = address.trim();
    let address = match address.contains("://") {
        true => address.to_string(),
        false => format!("https://{address}"),
    };
    let (https, host, port) = address::origin(&address).context("this is no web address")?;
    if !https && !address::is_near(&host) {
        bail!("without https:// anybody on the way could read the password");
    }
    let base = match (https, port) {
        (true, 443) => format!("https://{host}"),
        (false, 80) => format!("http://{host}"),
        _ => format!("http{}://{host}:{port}", if https { "s" } else { "" }),
    };
    let body = json!({"name": name, "password": password, "device": device()});
    let answer = post(&format!("{base}/sync/sign-in"), "", body).map_err(|e| {
        let status = e.downcast_ref::<Refused>().map(|r| r.0);
        match status {
            Some(300..=399) => anyhow::anyhow!("the server redirects; enter its final address"),
            Some(401 | 403) => anyhow::anyhow!("wrong name or password"),
            Some(404 | 405) => anyhow::anyhow!("there is no brenReader Server at this address"),
            Some(429) => anyhow::anyhow!("too many tries; wait ten minutes"),
            _ => e,
        }
    })?;
    let answer: Value = serde_json::from_slice(&answer).unwrap_or_default();
    let token = answer["token"]
        .as_str()
        .context("there is no brenReader Server at this address")?;
    if let Err(e) = keep(&base, name, token, answer["feeds"].as_str()) {
        let _ = post(&format!("{base}/sync/sign-out"), token, json!({}));
        return Err(e);
    }
    if answer["books"] != true {
        return Ok("Signed in".into());
    }
    let books = opds::save_and_sync(&[
        ("opds_url", format!("{base}/opds")),
        ("opds_user", name.to_string()),
        ("opds_password", token.to_string()),
    ]);
    Ok(match books {
        Ok(books) => format!("Signed in. {books} books on the server"),
        Err(e) => format!("Signed in, but the list of books did not come: {e}"),
    })
}

/// Makes the account this device's own. Until that is sure, nothing here
/// changes. `feeds`: what the account is called there, if it has any.
fn keep(base: &str, name: &str, token: &str, feeds: Option<&str>) -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let same = account().is_some_and(|a| a.0.eq_ignore_ascii_case(name) && a.1 == base);
    if let Some(feeds) = feeds {
        // This can put marks of other feeds aside.
        feeds::login_with(base, feeds, token)?;
    }
    if !same {
        forget()?;
    }
    let mut db = db();
    let tx = db.transaction()?;
    for (key, value) in [
        ("sync_url", base),
        ("sync_user", name),
        ("sync_token", token),
    ] {
        let sql = "INSERT OR REPLACE INTO settings VALUES (?, ?)";
        tx.execute(sql, [key, value])?;
    }
    if !same {
        // What this device knows already, as old as it is.
        tx.execute_batch(
            "INSERT OR IGNORE INTO sync SELECT 'b' || id, 'place', '', max(opened, added) * 1000, 1
                    FROM books WHERE position IS NOT NULL;
                 INSERT OR IGNORE INTO sync SELECT 'b' || id, 'opened', '', opened * 1000, 1 FROM books WHERE opened > 0;
                 INSERT OR IGNORE INTO sync SELECT 'b' || id, 'finished', '', max(opened, added) * 1000, 1
                    FROM books WHERE finished;
                 INSERT OR IGNORE INTO sync SELECT 'b' || id, 'favorite', '', max(opened, added) * 1000, 1
                    FROM books WHERE favorite;
                 INSERT OR IGNORE INTO sync SELECT doc, 'mark', uid, created * 1000, 1 FROM marks;",
        )?;
        tx.execute_batch(&db::settings_known())?;
    }
    Ok(tx.commit()?)
}

/// Signs out everywhere. Books, marks and places stay on this device.
pub fn sign_out() -> Result<()> {
    let _ = run();
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(url), Some(token)) = (db::setting("sync_url"), db::setting("sync_token")) {
        let _ = post(&format!("{url}/sync/sign-out"), &token, json!({}));
    }
    forget()?;
    db().execute(
        "DELETE FROM settings WHERE key IN ('opds_url', 'opds_user', 'opds_password')",
        [],
    )?;
    feeds::logout()
}

fn forget() -> Result<()> {
    Ok(db().execute_batch(
        "BEGIN;
         DELETE FROM settings WHERE key IN ('sync_url', 'sync_user', 'sync_token', 'sync_since', 'sync_device', 'sync_devices', 'synced')
            OR key GLOB 'sent:*' OR key GLOB 'loaded:*' OR key GLOB 'send:*' OR key GLOB 'waits:*';
         DELETE FROM sync; DELETE FROM away; COMMIT;",
    )?)
}

/// What people see in the list of their devices.
fn device() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    match name.trim() {
        "" if cfg!(target_os = "ios") => "brenReader on iPhone or iPad".into(),
        "" => "brenReader".into(),
        name => format!("brenReader on {name}"),
    }
}

// --------------------------------------------------------------------- sync

/// Sends what waits and takes over what is new. Returns the documents ('b12',
/// 'a34') that others changed. What fails is sent again the next time: twice
/// is the same as once.
pub fn run() -> Result<Vec<String>> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let (Some(url), Some(token)) = (db::setting("sync_url"), db::setting("sync_token")) else {
        return Ok(vec![]);
    };
    let mut changed = vec![];
    sums()?;
    come_home("*", &mut changed)?;
    let mut sends = sends()?;
    loop {
        let since = db::setting("sync_since").and_then(|s| s.parse().ok());
        let since: i64 = since.unwrap_or(0);
        let (sent, mut changes, rest) = waiting()?;
        let told: Vec<_> = sends.drain(..sends.len().min(MOST)).collect();
        changes.extend(told.iter().map(|one| one.0.clone()));
        let rest = rest || !sends.is_empty();
        let body = json!({
            "since": since, "clock": clock(), "changes": changes, "takes": ["send"],
        });
        let answer = post(&format!("{url}/sync"), &token, body)?;
        let answer: Value = serde_json::from_slice(&answer).context("invalid answer")?;
        let now = answer["now"].as_i64().context("invalid answer")?;
        let (more, again) = (answer["more"] == true, answer["again"] == true);
        let news = answer["changes"].as_array().map_or(&[][..], |all| all);
        let mut db = db();
        let tx = db.transaction()?;
        for one in &sent {
            // What changed again in the meantime goes on waiting.
            tx.prepare_cached(
                "UPDATE sync SET waiting = 0 WHERE doc = ? AND kind = ? AND id = ? AND at = ?",
            )?
            .execute(params![one.doc, one.kind, one.id, one.at])?;
        }
        if let Some(device) = answer["device"].as_str() {
            let set = "INSERT OR REPLACE INTO settings VALUES ('sync_device', ?)";
            tx.execute(set, [device])?;
        }
        if answer["devices"].is_array() {
            let set = "INSERT OR REPLACE INTO settings VALUES ('sync_devices', ?)";
            tx.execute(set, [answer["devices"].to_string()])?;
        }
        for change in news.iter().filter_map(Change::read) {
            match &*change.kind {
                "send" => was_sent(&tx, &change)?,
                _ => take(&tx, &change, again, &mut changed)?,
            }
        }
        for (_, key, at) in told {
            // Changed once more in the meantime: for the next time.
            let sql = "DELETE FROM settings WHERE key = ? AND CAST(value AS INTEGER) = ?";
            tx.prepare_cached(sql)?.execute(params![key, at])?;
        }
        if again {
            // Also what was deleted, unless the mark only moved.
            tx.execute(
                "UPDATE sync SET waiting = CASE WHEN kind = 'mark'
                    AND NOT EXISTS (SELECT 1 FROM marks WHERE uid = sync.id) THEN 4 ELSE 3 END
                 WHERE NOT waiting",
                [],
            )?;
        }
        let set = "INSERT OR REPLACE INTO settings VALUES (?, ?)";
        tx.execute(set, ["sync_since", &now.to_string()])?;
        tx.execute(set, ["synced", &db::now().to_string()])?;
        tx.commit()?;
        let on = now != since || rest || !sent.is_empty();
        if !on || !(more || again || rest) {
            break;
        }
    }
    changed.sort();
    changed.dedup();
    Ok(changed)
}

// ------------------------------------------------------ books that were sent

/// Notes a book that somebody sent to this device, or took back. The settings
/// have it as "sent:" and its id on the server, and once it was loaded as
/// "loaded:", until the server knows. One for another device is "waits:", the
/// device and the book there, with the time; below zero once it is over.
fn was_sent(tx: &Transaction, new: &Change) -> Result<()> {
    let sql = "SELECT 1 FROM settings WHERE key = 'sync_device' AND value = ?";
    let here = tx.prepare_cached(sql)?.exists([&new.id])?;
    let Some(book) = new.doc.strip_prefix("book:") else {
        return Ok(());
    };
    if !here {
        let at = if new.value.is_null() { -new.at } else { new.at };
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES (?, ?)",
            params![format!("waits:{}:{book}", new.id), at],
        )?;
        return Ok(());
    }
    if new.value.is_null() {
        let sql = "DELETE FROM settings WHERE key = 'sent:' || ?";
        tx.execute(sql, [book])?;
        return Ok(());
    }
    tx.execute(
        "INSERT OR REPLACE INTO settings SELECT 'sent:' || ?1, ?2 WHERE NOT EXISTS
            (SELECT 1 FROM settings WHERE key = 'loaded:' || ?1 AND CAST(value AS INTEGER) >= ?2)",
        params![book, new.at],
    )?;
    Ok(())
}

/// The settings whose names begin so: the rest of the name, and the time.
fn noted(what: &str) -> Result<Vec<(String, i64)>> {
    let view = view();
    let sql = "SELECT substr(key, length(?1) + 1), CAST(value AS INTEGER) FROM settings
               WHERE key GLOB ?1 || '*' ORDER BY 2";
    let mut stmt = view.prepare_cached(sql)?;
    let all = stmt.query_map([what], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(all.collect::<rusqlite::Result<_>>()?)
}

/// What to tell the server about books that were loaded here or sent from here,
/// and the setting that is done with then, with its value.
fn sends() -> Result<Vec<(Value, String, i64)>> {
    let change = |book: &str, device: &str, at: i64, value: Value| {
        let doc = format!("book:{book}");
        json!({"doc": doc, "kind": "send", "id": device, "at": at, "value": value})
    };
    let device = db::setting("sync_device").unwrap_or_default();
    let mut all = vec![];
    for (book, at) in noted("loaded:")? {
        let told = change(&book, &device, at, Value::Null);
        all.push((told, format!("loaded:{book}"), at));
    }
    for (to, at) in noted("send:")? {
        let Some((device, book)) = to.split_once(':') else {
            continue;
        };
        let value = if at > 0 { json!(true) } else { Value::Null };
        let told = change(book, device, at.abs(), value);
        all.push((told, format!("send:{to}"), at));
    }
    Ok(all)
}

/// A device of the account that books can be sent to.
pub struct Device {
    pub id: String,
    pub name: String,
    /// The book in question was sent there, and is not there yet.
    pub waits: bool,
}

/// Where else this book can be sent.
pub fn devices(book: i64) -> Result<Vec<Device>> {
    let Some(book) = known_as(&view(), book)? else {
        return Ok(vec![]);
    };
    let own = db::setting("sync_device").unwrap_or_default();
    let all = db::setting("sync_devices").unwrap_or_default();
    let all: Vec<(String, String)> = serde_json::from_str(&all).unwrap_or_default();
    let others = all.into_iter().filter(|(id, _)| *id != own);
    let device = |(id, name)| {
        let last = db::setting(&format!("send:{id}:{book}"))
            .or_else(|| db::setting(&format!("waits:{id}:{book}")));
        let waits = last.is_some_and(|at| !at.starts_with('-'));
        Device { id, name, waits }
    };
    Ok(others.map(device).collect())
}

/// Has a device load a book with the next [`run`], or no longer. The settings
/// have it as "send:", the device and the book until the server knows, with the
/// time; below zero to take it back.
pub fn send(book: i64, device: &str, on: bool) -> Result<()> {
    let mut db = db();
    let tx = db.transaction()?;
    let book = known_as(&tx, book)?.context("this book is only here")?;
    let to = format!("{device}:{book}");
    let sql = "SELECT max(abs(CAST(value AS INTEGER))) FROM settings
               WHERE key IN ('send:' || ?1, 'waits:' || ?1)";
    let last: Option<i64> = tx.query_row(sql, [&to], |r| r.get(0))?;
    let at = clock().max(last.unwrap_or(0) + 1);
    let set = "INSERT OR REPLACE INTO settings VALUES ('send:' || ?, ?)";
    tx.execute(set, params![to, if on { at } else { -at }])?;
    Ok(tx.commit()?)
}

/// A book's id on the server.
fn known_as(db: &rusqlite::Connection, book: i64) -> Result<Option<String>> {
    let sql = "SELECT substr(remote, 10) FROM books WHERE id = ? AND remote GLOB 'urn:uuid:*'";
    Ok(db.query_row(sql, [book], |r| r.get(0)).optional()?)
}

/// Whether books wait to be loaded.
pub fn expects() -> bool {
    account().is_some() && noted("sent:").is_ok_and(|all| !all.is_empty())
}

/// Loads the books that were sent here, and gives their titles. What fails is
/// tried again after the next sync.
pub fn load_sent() -> Result<Vec<String>> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let find = |book: &str| -> Result<Option<(i64, String, bool)>> {
        let sql = "SELECT id, title, path IS NOT NULL FROM books WHERE remote = ?";
        let remote = format!("urn:uuid:{book}");
        let row = view().query_row(sql, [remote], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        Ok(row.optional()?)
    };
    let all = noted("sent:")?;
    let new = all
        .iter()
        .any(|(book, _)| !matches!(find(book), Ok(Some(_))));
    if new {
        opds::sync()?;
    }
    let mut titles = vec![];
    for (book, at) in &all {
        // One the catalog does not have is not for this reader.
        if let Some((id, title, here)) = find(book)? {
            if !here && opds::download(id).is_err() {
                continue;
            }
            titles.push(title);
        }
        let mut db = db();
        let tx = db.transaction()?;
        let sql = "DELETE FROM settings WHERE key = ?";
        tx.execute(sql, [format!("sent:{book}")])?;
        let at = clock().max(at + 1).to_string();
        let sql = "INSERT OR REPLACE INTO settings VALUES (?, ?)";
        tx.execute(sql, [format!("loaded:{book}"), at])?;
        tx.commit()?;
    }
    if !noted("loaded:")?.is_empty() {
        run()?;
    }
    Ok(titles)
}

/// Whether there is something to send.
pub fn waits() -> bool {
    let any = || -> Result<bool> {
        Ok(view().prepare_cached(WAITING)?.exists([])? || !noted("send:")?.is_empty())
    };
    account().is_some() && any().unwrap_or(false)
}

/// Sends the last changes when the app ends, for a few seconds at most.
pub fn last() {
    if !waits() {
        return;
    }
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(run().is_ok()));
    let _ = wait.recv_timeout(Duration::from_secs(4));
}

fn clock() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |t| t.as_millis() as i64)
}

/// Something as the table `sync` names it.
struct Key {
    doc: String,
    kind: String,
    id: String,
    at: i64,
}

/// All that waits and has a name that others understand. Books are found by
/// their number; without it every change would look through all of them.
const WAITING: &str = "SELECT s.doc, s.kind, s.id, s.at, s.waiting,
        CASE WHEN s.doc GLOB 'a[0-9]*' THEN 'article:' || substr(s.doc, 2)
             WHEN s.doc = 'app' THEN 'app:settings'
             WHEN b.remote GLOB 'urn:uuid:*' THEN 'book:' || substr(b.remote, 10)
             WHEN b.remote IS NULL AND length(b.sum) = 64 THEN 'file:' || b.sum END name
     FROM sync s LEFT JOIN books b
         ON b.id = CAST(substr(s.doc, 2) AS INTEGER) AND s.doc = 'b' || b.id
     WHERE s.waiting AND name IS NOT NULL";

/// What still has to be sent, as this device and as the server calls it, and
/// whether that is not all.
fn waiting() -> Result<(Vec<Key>, Vec<Value>, bool)> {
    let mut db = db();
    let tx = db.transaction()?;
    let (mut keys, mut out, mut size, mut rest) = (vec![], vec![], 0, false);
    {
        let mut stmt = tx.prepare_cached(WAITING)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            if keys.len() == MOST {
                rest = true;
                break;
            }
            let (doc, kind, id): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let (at, how, name): (i64, i64, String) = (r.get(3)?, r.get(4)?, r.get(5)?);
            // Only what was deleted here is deleted elsewhere.
            let value = match (value(&tx, &doc, &kind, &id)?, how) {
                (Some(value), _) => value,
                (None, 2 | 4) => Value::Null,
                (None, _) => {
                    tx.execute(
                        "DELETE FROM sync WHERE doc = ? AND kind = ? AND id = ?",
                        [&doc, &kind, &id],
                    )?;
                    continue;
                }
            };
            size += value.to_string().len();
            if size > LARGEST && !out.is_empty() {
                rest = true;
                break;
            }
            out.push(json!({"doc": name, "kind": kind, "id": id, "at": at, "value": value}));
            keys.push(Key { doc, kind, id, at });
        }
    }
    tx.commit()?;
    Ok((keys, out, rest))
}

/// What the server would be told now.
#[cfg(all(test, feature = "kobo"))]
pub fn untold() -> Vec<Value> {
    waiting().unwrap().1
}

/// How something is now; None when a mark, article or setting is not there.
fn value(tx: &Transaction, doc: &str, kind: &str, id: &str) -> Result<Option<Value>> {
    if kind == "mark" {
        let sql = "SELECT kind, pos, text, note FROM marks WHERE uid = ? AND doc = ?";
        let row = tx.prepare_cached(sql)?.query_row([id, doc], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        });
        let row: Option<(String, String, String, String)> = row.optional()?;
        return Ok(row.map(|(kind, pos, text, note)| {
            let pos = serde_json::from_str(&pos).unwrap_or_default();
            let mut out = share(pos);
            if let Some(color) = out["own"].as_object_mut().and_then(|o| o.remove("color")) {
                out["color"] = color;
            }
            out["type"] = kind.into();
            out["text"] = cut(&text).into();
            if !note.is_empty() {
                out["note"] = cut(&note).into();
            }
            out
        }));
    }
    if kind == "setting" {
        let sql = "SELECT value FROM settings WHERE key = ?";
        let row = tx.prepare_cached(sql)?.query_row([id], |r| r.get(0));
        return Ok(row.optional()?.map(Value::String));
    }
    if let Some(article) = doc.strip_prefix('a') {
        let sql = "SELECT position FROM articles WHERE id = ?";
        let row = tx.prepare_cached(sql)?.query_row([article], |r| {
            let place: Option<String> = r.get(0)?;
            let place = place.and_then(|place| serde_json::from_str(&place).ok());
            Ok(place.map_or(Value::Null, share))
        });
        return Ok(row.optional()?);
    }
    let sql = "SELECT position, progress, opened > 0, finished, favorite FROM books WHERE id = ?";
    let row = tx.prepare_cached(sql)?.query_row([&doc[1..]], |r| {
        let (place, all): (Option<String>, f64) = (r.get(0)?, r.get(1)?);
        let on = |on: bool| if on { json!(true) } else { Value::Null };
        Ok(match kind {
            "place" => place.map_or(Value::Null, |place| {
                let mut out = share(serde_json::from_str(&place).unwrap_or_default());
                out["all"] = json!(all);
                out
            }),
            "opened" => on(r.get(2)?),
            "finished" => on(r.get(3)?),
            _ => on(r.get(4)?),
        })
    });
    Ok(row.optional()?)
}

fn cut(text: &str) -> &str {
    &text[..text.floor_char_boundary(LONGEST)]
}

/// A place in this device's words, as every program can find it.
fn share(mut pos: Value) -> Value {
    if let Some(far) = pos.get_mut("far") {
        return far.take();
    }
    let mut out = json!({"by": US});
    if let Some(own) = pos.as_object_mut() {
        for (ours, theirs) in [("s", "c"), ("f", "f"), ("q", "q")] {
            if let Some(value) = own.remove(ours) {
                out[theirs] = value;
            }
        }
        if let Some(page) = own.get("p") {
            out["p"] = page.clone();
        }
    }
    out["own"] = pos;
    out
}

/// The way back. What another program wrote waits as "far" until the text is
/// at hand to find it: see [`settle`].
fn receive(value: &Value) -> Value {
    let mut pos = match (value["by"] == US, value["own"].as_object()) {
        (true, Some(own)) => {
            let mut own = own.clone();
            for (ours, theirs) in [("s", "c"), ("f", "f"), ("q", "q")] {
                if let Some(value) = value.get(theirs) {
                    own.insert(ours.into(), value.clone());
                }
            }
            own
        }
        _ => {
            let mut far = value.as_object().cloned().unwrap_or_default();
            for name in ["type", "text", "note", "color"] {
                far.remove(name);
            }
            let mut pos = Map::new();
            let label = match (value["p"].as_u64(), value["all"].as_f64()) {
                (Some(page), _) => format!("Page {}", page.saturating_add(1)),
                (_, Some(all)) => format!("{:.0}%", all * 100.0),
                _ => String::new(),
            };
            pos.insert("label".into(), label.into());
            if let Some(page) = value["p"].as_u64() {
                pos.insert("p".into(), page.into());
            }
            pos.insert("far".into(), far.into());
            pos
        }
    };
    if let Some(color) = value["color"].as_str() {
        pos.insert("color".into(), color.into());
    }
    pos.into()
}

/// The document on this device that the server calls `name`.
fn home(tx: &Transaction, name: &str) -> Result<Option<String>> {
    let Some((kind, id)) = name.split_once(':') else {
        return Ok(None);
    };
    let (sql, id) = match kind {
        "article" => return Ok(id.parse::<i64>().ok().map(|id| format!("a{id}"))),
        "app" => return Ok((id == "settings").then(|| APP.to_string())),
        "book" => (
            "SELECT 'b' || id FROM books WHERE remote = ?",
            format!("urn:uuid:{id}"),
        ),
        _ => (
            // Of two copies, the one that has its file.
            "SELECT 'b' || id FROM books WHERE sum = ? AND remote IS NULL ORDER BY path IS NULL, id",
            id.to_string(),
        ),
    };
    let found = tx.prepare_cached(sql)?.query_row([id], |r| r.get(0));
    Ok(found.optional()?)
}

/// Keeps a change of something that is not here and may come later.
fn park(tx: &Transaction, new: &Change) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO away VALUES (?, ?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET at = excluded.at, value = excluded.value WHERE excluded.at >= at",
    )?
    .execute(params![new.doc, new.kind, new.id, new.at, new.value.to_string()])?;
    Ok(())
}

/// Takes over one change of another device.
fn take(tx: &Transaction, new: &Change, again: bool, changed: &mut Vec<String>) -> Result<()> {
    let Change {
        doc: name,
        kind,
        id,
        at,
        value: new_value,
    } = new;
    if match name.split_once(':') {
        Some(("article", _)) => !matches!(&**kind, "mark" | "place"),
        Some(("app", _)) => kind != "setting" || !db::is_ours(id),
        _ => false,
    } {
        return Ok(());
    }
    let Some(doc) = home(tx, name)? else {
        return park(tx, new);
    };
    let sql = "SELECT at, waiting FROM sync WHERE doc = ? AND kind = ? AND id = ?";
    let row = tx.prepare_cached(sql)?.query_row([&doc, kind, id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    });
    match row.optional()? {
        // It changed here since we asked, whatever this device's clock says.
        Some((_, 1 | 2)) => {
            let sql = "UPDATE sync SET at = max(at, ? + 1) WHERE doc = ? AND kind = ? AND id = ?";
            tx.execute(sql, params![at, doc, kind, id])?;
            return Ok(());
        }
        // The server lost what it knew, and gets the newer of both.
        Some((ours, how)) if (again || how > 2) && ours > *at => return Ok(()),
        Some((ours, _))
            if ours == *at && value(tx, &doc, kind, id)?.unwrap_or_default() == *new_value =>
        {
            return Ok(());
        }
        _ => {}
    }
    let on = !new_value.is_null();
    match &**kind {
        "mark" if !on => {
            tx.execute("DELETE FROM marks WHERE uid = ? AND doc = ?", [id, &doc])?;
        }
        "mark" => {
            let text = |name: &str| new_value[name].as_str().unwrap_or_default();
            let kind = match text("type") {
                "bookmark" => "bookmark",
                _ => "highlight",
            };
            let pos = receive(new_value).to_string();
            // One that was put aside with another account comes back.
            let known = tx.execute(
                "UPDATE marks SET doc = ?1, kind = ?2, pos = ?3, text = ?4, note = ?5
                 WHERE uid = ?6 AND (doc = ?1 OR doc GLOB 'saved-*')",
                params![doc, kind, pos, text("text"), text("note"), id],
            )?;
            if known == 0 {
                tx.execute(
                    "INSERT INTO marks(doc, kind, pos, text, note, created, uid) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![doc, kind, pos, text("text"), text("note"), at / 1000, id],
                )?;
            }
        }
        "place" if doc.starts_with('a') => {
            let place = on.then(|| receive(new_value).to_string());
            let sql = "UPDATE articles SET position = ? WHERE id = ?";
            if tx.execute(sql, params![place, &doc[1..]])? == 0 {
                return park(tx, new);
            }
        }
        "setting" => {
            match new_value.as_str() {
                Some(value) => {
                    let sql = "INSERT OR REPLACE INTO settings VALUES (?, ?)";
                    tx.execute(sql, [id, value])?
                }
                None => tx.execute("DELETE FROM settings WHERE key = ?", [id])?,
            };
        }
        "place" => {
            let place = on.then(|| receive(new_value).to_string());
            let all = match on {
                true => new_value["all"].as_f64().map(|all| all.clamp(0.0, 1.0)),
                false => Some(0.0),
            };
            tx.execute(
                "UPDATE books SET position = ?, progress = coalesce(?, progress) WHERE id = ?",
                params![place, all, &doc[1..]],
            )?;
        }
        "opened" => {
            let at = if on { at / 1000 } else { 0 };
            tx.execute(
                "UPDATE books SET opened = ? WHERE id = ?",
                params![at, &doc[1..]],
            )?;
        }
        "finished" | "favorite" => {
            let sql = format!("UPDATE books SET {kind} = ? WHERE id = ?");
            tx.execute(&sql, params![on, &doc[1..]])?;
        }
        _ => return Ok(()),
    }
    // Instead of what the triggers noted.
    let sql = "INSERT OR REPLACE INTO sync VALUES (?, ?, ?, ?, 0)";
    tx.prepare_cached(sql)?
        .execute(params![doc, kind, id, at])?;
    changed.push(doc);
    Ok(())
}

/// Hands books and articles that arrived what was kept for them; `what` they
/// are called like.
pub fn come_home(what: &str, changed: &mut Vec<String>) -> Result<()> {
    let mut db = db();
    let tx = db.transaction()?;
    let found: Vec<Change> = {
        let mut stmt = tx.prepare_cached(
            "SELECT doc, kind, id, at, value FROM away a WHERE doc GLOB ? AND (
                EXISTS (SELECT 1 FROM books WHERE remote = 'urn:uuid:' || substr(a.doc, 6)) OR a.doc GLOB 'file:*'
                AND EXISTS (SELECT 1 FROM books WHERE remote IS NULL AND sum = substr(a.doc, 6)) OR
                a.doc GLOB 'article:*'
                AND EXISTS (SELECT 1 FROM articles WHERE id = CAST(substr(a.doc, 9) AS INTEGER)))",
        )?;
        let rows = stmt.query_map([what], |r| {
            Ok(Change {
                doc: r.get(0)?,
                kind: r.get(1)?,
                id: r.get(2)?,
                at: r.get(3)?,
                value: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
            })
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for one in &found {
        let known = "SELECT 1 FROM sync WHERE doc = ? AND kind = ? AND id = ? AND at >= ?";
        let doc = home(&tx, &one.doc)?.unwrap_or_default();
        let here = tx
            .prepare_cached(known)?
            .exists(params![doc, one.kind, one.id, one.at])?;
        if !here {
            // Whatever happened here before was older.
            tx.execute(
                "UPDATE sync SET waiting = 0 WHERE doc = ? AND kind = ? AND id = ?",
                [&doc, &one.kind, &one.id],
            )?;
            take(&tx, one, false, changed)?;
        }
        tx.execute(
            "DELETE FROM away WHERE doc = ? AND kind = ? AND id = ?",
            [&one.doc, &one.kind, &one.id],
        )?;
    }
    Ok(tx.commit()?)
}

/// Files that are in no catalog are known by their content.
fn sums() -> Result<()> {
    let files: Vec<(i64, String)> = {
        let view = view();
        let sql =
            "SELECT id, path FROM books WHERE remote IS NULL AND sum = '' AND path IS NOT NULL";
        let mut stmt = view.prepare_cached(sql)?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, path) in files {
        let path = db::from_stored(&path);
        let sum = match path.is_dir() {
            true => "folder".to_string(),
            // It may be on a disk that is not there now.
            false => match sha256(&path) {
                Ok(sum) => sum,
                Err(_) => continue,
            },
        };
        db().execute("UPDATE books SET sum = ? WHERE id = ?", params![sum, id])?;
    }
    Ok(())
}

pub fn sha256(path: &std::path::Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut part = vec![0u8; 256 << 10];
    let mut state = std::mem::MaybeUninit::uninit();
    // SAFETY: `state` is made by the first call, and only read and written here.
    unsafe {
        mupdf_sys::fz_sha256_init(state.as_mut_ptr());
        loop {
            match file.read(&mut part)? {
                0 => break,
                n => mupdf_sys::fz_sha256_update(state.as_mut_ptr(), part.as_ptr(), n),
            }
        }
        let mut sum = [0u8; 32];
        mupdf_sys::fz_sha256_final(state.as_mut_ptr(), sum.as_mut_ptr());
        Ok(sum.iter().map(|b| format!("{b:02x}")).collect())
    }
}

// ------------------------------------------------------------------- places

/// The text of a document that places are in.
pub struct Text<'a> {
    /// Bytes of text in each chapter.
    pub lens: &'a [usize],
    /// The first chapter of each file of an EPUB, else nothing.
    pub firsts: &'a [usize],
    pub chapter: Box<dyn Fn(usize) -> Option<Arc<Chapter>> + 'a>,
}

impl Text<'_> {
    /// The chapters of a file, by its number in the reading order.
    fn part(&self, c: usize) -> std::ops::Range<usize> {
        match self.firsts.get(c) {
            Some(first) => {
                *first
                    ..*self
                        .firsts
                        .get(c + 1)
                        .unwrap_or(&self.lens.len())
                        .max(first)
            }
            None if self.firsts.is_empty() && c < self.lens.len() => c..c + 1,
            None => 0..0,
        }
    }

    fn size(&self, part: std::ops::Range<usize>) -> usize {
        self.lens
            .get(part)
            .map_or(0, |lens| lens.iter().sum::<usize>())
    }

    /// What finds a place again in any program: file, part of it, letters.
    /// `o` counts in UTF-16 units.
    pub fn spot(&self, chapter: &Chapter, c: usize, b: usize, o: usize) -> Value {
        let s = match self.firsts.is_empty() {
            true => c,
            false => self.firsts.partition_point(|f| *f <= c).max(1) - 1,
        };
        let part = self.part(s);
        let blocks = chapter.blocks.iter().take(b).map(|b| b.text().len() + 1);
        let mut skip = o;
        let mut before = self.size(part.start..c) + blocks.sum::<usize>();
        let mut q = String::new();
        let mut letters = 0;
        'all: for (i, block) in chapter.blocks.iter().enumerate().skip(b) {
            for letter in block.text().chars() {
                if i == b && skip > 0 {
                    skip = skip.saturating_sub(letter.len_utf16());
                    before += letter.len_utf8();
                } else if !letter.is_whitespace() {
                    q.push(letter);
                    letters += 1;
                    if letters == LETTERS {
                        break 'all;
                    }
                }
            }
        }
        let f = before as f64 / self.size(part).max(1) as f64;
        json!({"s": s, "f": (f.min(1.0) * 1e5).round() / 1e5, "q": q})
    }

    /// Where a place of another program is, and where `words` end there.
    pub fn find(&self, far: &Value, words: &str) -> Option<Value> {
        let bare = |text: &str| -> Vec<char> {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .take(20_000)
                .collect()
        };
        let words = bare(words);
        let q = bare(far["q"].as_str().unwrap_or_default());
        let wanted = if words.is_empty() { &q } else { &words };
        let wanted = &wanted[..wanted.len().min(400)];
        let c = far["c"].as_u64().map(|c| self.part(c as usize));
        let part = c.filter(|part| !part.is_empty());
        let share = |name: &str| far[name].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
        let (range, goal) = match &part {
            Some(part) => (part.clone(), share("f")),
            None => (0..self.lens.len(), share("all")),
        };
        // The chapter and how far into it that would be.
        let mut left = (goal * self.size(range.clone()) as f64) as usize;
        let mut at = range.start;
        while at + 1 < range.end && left >= self.lens[at] {
            left -= self.lens[at];
            at += 1;
        }
        let into = left as f64 / (*self.lens.get(at)?).max(1) as f64;
        // From there outwards; a few letters only count where they should be.
        let everywhere = wanted.len() >= 12;
        let mut order: Vec<usize> = (0..self.lens.len())
            .filter(|c| range.contains(c) || everywhere)
            .collect();
        order.sort_by_key(|c| (!range.contains(c), c.abs_diff(at)));
        let place = |letters: &[Letter], c: usize, from: usize| {
            let first = letters.get(from)?;
            let last = letters
                .get((from + words.len()).max(1) - 1)
                .or(letters.last())?;
            Some(json!({"c": c, "b": first.1, "o": first.2, "eb": last.1,
                "eo": last.2 + last.0.len_utf16()}))
        };
        if !wanted.is_empty() {
            for c in order {
                let Some(chapter) = (self.chapter)(c) else {
                    continue;
                };
                let letters = letters(&chapter);
                let near = match c.cmp(&at) {
                    std::cmp::Ordering::Less => letters.len(),
                    std::cmp::Ordering::Equal => (into * letters.len() as f64) as usize,
                    std::cmp::Ordering::Greater => 0,
                };
                let found = letters
                    .windows(wanted.len())
                    .enumerate()
                    .filter(|(_, w)| w.iter().zip(wanted).all(|(a, b)| a.0 == *b))
                    .min_by_key(|(i, _)| i.abs_diff(near));
                if let Some((from, _)) = found {
                    return place(&letters, c, from);
                }
            }
        }
        let letters = letters(&*(self.chapter)(at)?);
        let near = (into * letters.len() as f64) as usize;
        place(&letters, at, near.min(letters.len().max(1) - 1))
            .or_else(|| Some(json!({"c": at, "b": 0, "o": 0, "eb": 0, "eo": 0})))
    }
}

/// A letter with its block and its place there in UTF-16 units.
type Letter = (char, usize, usize);

fn letters(chapter: &Chapter) -> Vec<Letter> {
    let mut out = vec![];
    for (b, text) in chapter.blocks.iter().map(Block::text).enumerate() {
        let mut o = 0;
        for c in text.chars() {
            if !c.is_whitespace() {
                out.push((c, b, o));
            }
            o += c.len_utf16();
        }
    }
    out
}

/// Changes something without telling the others, or as a later word on the
/// same thing (`tell`). `change` says how many rows it found.
fn quietly(
    tx: &Transaction,
    (doc, kind, id): (&str, &str, &str),
    tell: bool,
    change: impl FnOnce() -> rusqlite::Result<usize>,
) -> Result<()> {
    let row = tx.query_row(
        "SELECT at, waiting FROM sync WHERE doc = ? AND kind = ? AND id = ?",
        [doc, kind, id],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    );
    let row = row.optional()?;
    if change()? == 0 {
        return Ok(());
    }
    let (at, waiting) = row.unwrap_or((0, 0));
    tx.execute(
        "UPDATE sync SET at = ?, waiting = ? WHERE doc = ? AND kind = ? AND id = ?",
        params![at + tell as i64, waiting.max(tell as i64), doc, kind, id],
    )?;
    Ok(())
}

/// Finds the places that other programs left in a document, now that its text
/// is open, and gives the marks from before sync what others need to find them.
pub fn settle(doc: &str, text: &Text) -> Result<()> {
    if account().is_none() && !has_far(doc)? {
        return Ok(());
    }
    // Looking for places takes long, so nobody has to wait for it: what
    // changes meanwhile stays as it is.
    let near = |pos: &str, words: &str| -> Option<(Value, bool)> {
        let mut pos: Value = serde_json::from_str(pos).ok()?;
        let far = pos.as_object_mut()?.remove("far");
        if far.is_none() && (!pos["s"].is_null() || pos["b"].is_null()) {
            return None;
        }
        if let Some(far) = &far {
            let found = text.find(far, words)?;
            pos.as_object_mut()?.extend(found.as_object()?.clone());
        }
        let number = |name: &str| pos[name].as_u64().unwrap_or(0) as usize;
        let (c, b, o) = (number("c"), number("b"), number("o"));
        let spot = text.spot(&*(text.chapter)(c)?, c, b, o);
        pos.as_object_mut()?.extend(spot.as_object()?.clone());
        Some((pos, far.is_none()))
    };
    if let Some(id) = doc.strip_prefix('b') {
        let sql = "SELECT position FROM books WHERE id = ?";
        let was: Option<String> = view().query_row(sql, [id], |r| r.get(0))?;
        if let Some((mut place, false)) = was.as_ref().and_then(|p| near(p, "")) {
            for name in ["eb", "eo", "label"] {
                place.as_object_mut().map(|p| p.remove(name));
            }
            let mut db = db();
            let tx = db.transaction()?;
            quietly(&tx, (doc, "place", ""), false, || {
                let sql = "UPDATE books SET position = ? WHERE id = ? AND position = ?";
                tx.execute(sql, params![place.to_string(), id, was])
            })?;
            tx.commit()?;
        }
    }
    let marks: Vec<(i64, String, String, String, bool)> = {
        let view = view();
        let sql = "SELECT id, uid, pos, text, kind = 'bookmark' FROM marks WHERE doc = ?";
        let mut stmt = view.prepare_cached(sql)?;
        stmt.query_map([doc], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    for (id, uid, was, words, bookmark) in marks {
        let words = if bookmark { "" } else { &*words };
        if let Some((pos, tell)) = near(&was, words) {
            let mut db = db();
            let tx = db.transaction()?;
            quietly(&tx, (doc, "mark", &uid), tell, || {
                let sql = "UPDATE marks SET pos = ? WHERE id = ? AND pos = ?";
                tx.execute(sql, params![pos.to_string(), id, was])
            })?;
            tx.commit()?;
        }
    }
    Ok(())
}

fn has_far(doc: &str) -> Result<bool> {
    let sql = "SELECT 1 FROM marks WHERE doc = ?1 AND instr(pos, '\"far\":')
               UNION ALL SELECT 1 FROM books WHERE 'b' || id = ?1 AND instr(position, '\"far\":')";
    Ok(view().prepare_cached(sql)?.exists([doc])?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markup::{Resolve, parse};

    fn chapters(texts: &[&str]) -> Vec<Arc<Chapter>> {
        let resolve = Resolve {
            image: &|s| s.into(),
            link: &|_| None,
        };
        let parse = |t: &&str| Arc::new(parse(t, &resolve));
        texts.iter().map(parse).collect()
    }

    #[test]
    fn places_are_found_again() {
        let all = chapters(&[
            "<p>Once upon a time</p>",
            "<p>there was a wörd 😀 in a line</p><p>and a second paragraph of it</p>",
            "<p>the end of the first file</p>",
            "<p>there was a wörd 😀 in a line</p><p>in the other file, longer than that</p>",
        ]);
        let lens: Vec<usize> = all.iter().map(|c| c.text().len()).collect();
        // Two files: the first has three chapters here.
        let text = Text {
            lens: &lens,
            firsts: &[0, 3],
            chapter: Box::new(|c| all.get(c).cloned()),
        };
        for (c, b, o) in [
            (0, 0, 0),
            (1, 0, 12),
            (1, 1, 6),
            (2, 0, 4),
            (3, 0, 12),
            (3, 1, 7),
        ] {
            let spot = text.spot(&all[c], c, b, o);
            assert_eq!(spot["s"], json!(if c == 3 { 1 } else { 0 }));
            let far = json!({"c": spot["s"], "f": spot["f"], "q": spot["q"]});
            let found = text.find(&far, "").unwrap();
            assert_eq!(
                (&found["c"], &found["b"], &found["o"]),
                (&json!(c), &json!(b), &json!(o)),
                "{far}"
            );
        }
        // Marked words over two paragraphs, spelled without spaces by others.
        let far = json!({"c": 0, "f": 0.5, "q": "wörd😀"});
        let found = text.find(&far, "wörd 😀 in a line\n\nand a").unwrap();
        assert_eq!(found, json!({"c": 1, "b": 0, "o": 12, "eb": 1, "eo": 5}));
        // Without letters by the part, without a chapter by the whole.
        let found = text.find(&json!({"c": 1, "f": 0.99}), "").unwrap();
        assert_eq!((&found["c"], &found["b"]), (&json!(3), &json!(1)));
        let found = text.find(&json!({"all": 0.01}), "").unwrap();
        assert_eq!((&found["c"], &found["b"]), (&json!(0), &json!(0)));
        // Nonsense finds something or nothing, and never fails.
        for far in [
            json!({"c": 1e300, "f": -5, "q": ["x"]}),
            json!({"c": 99, "f": 7}),
            json!([]),
            json!({"c": 0, "f": 1, "q": "zz"}),
        ] {
            text.find(&far, "nowhere");
        }
        let none = Text {
            lens: &[],
            firsts: &[],
            chapter: Box::new(|_| None),
        };
        assert!(none.find(&json!({"q": "a"}), "").is_none());
    }

    #[test]
    fn places_travel() {
        let ours = json!({"c": 5, "b": 2, "o": 7, "s": 1, "f": 0.5, "q": "abc", "label": "L"});
        let sent = share(ours.clone());
        assert_eq!(
            (&sent["c"], &sent["f"], &sent["q"]),
            (&json!(1), &json!(0.5), &json!("abc"))
        );
        assert_eq!(receive(&sent), ours);
        let page = json!({"p": 3, "rtl": true});
        assert_eq!(share(page.clone())["p"], 3);
        assert_eq!(receive(&share(page.clone())), page);
        // Another program's place goes back as it came until it was found.
        let web = json!({"c": 1, "f": 0.2, "q": "x", "all": 0.4, "own": {"o": 3}, "by": "web"});
        assert_eq!(share(receive(&web)), web);
        assert_eq!(receive(&json!("odd"))["label"], "");
    }

    #[test]
    fn books_that_wait_are_found_by_their_number() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE books(id INTEGER PRIMARY KEY, remote TEXT, sum TEXT);
             CREATE TABLE sync(doc TEXT, kind TEXT, id TEXT, at INTEGER, waiting INTEGER,
                PRIMARY KEY(doc, kind, id)) WITHOUT ROWID;
             INSERT INTO books VALUES (1, 'urn:uuid:one', ''), (2, NULL, printf('%064d', 2)),
                (3, 'http://else', ''), (4, 'urn:uuid:four', ''), (12, 'urn:uuid:twelve', '');
             INSERT INTO sync SELECT value, 'place', '', 5, value <> 'b4' FROM json_each(
                '[\"b1\",\"b2\",\"b3\",\"b4\",\"b12\",\"b99\",\"a1\",\"a77\",\"b\",\"b01\",\"b1x\",\"b 1\",\"b1.0\",\"x1\",\"1\"]');",
        )
        .unwrap();
        let mut stmt = db.prepare(WAITING).unwrap();
        let found = stmt.query_map([], |r| Ok((r.get(0)?, r.get(5)?))).unwrap();
        let mut found: Vec<(String, String)> = found.map(|r| r.unwrap()).collect();
        found.sort();
        let two = format!("file:{:064}", 2);
        let all = [
            ("a1", "article:1"),
            ("a77", "article:77"),
            ("b1", "book:one"),
            ("b12", "book:twelve"),
            ("b2", &two),
        ];
        assert_eq!(found, all.map(|(a, b)| (a.to_string(), b.to_string())));
        let plan = format!("EXPLAIN QUERY PLAN {WAITING}");
        let mut plan = db.prepare(&plan).unwrap();
        let plan = plan.query_map([], |r| r.get::<_, String>(3)).unwrap();
        let plan: Vec<String> = plan.map(|r| r.unwrap()).collect();
        let direct = |l: &String| l.starts_with("SEARCH b USING INTEGER PRIMARY KEY");
        assert!(plan.iter().any(direct), "{plan:?}");
    }
}
