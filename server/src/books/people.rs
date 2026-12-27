//! Who is asking: accounts, passwords, what each may do and see.

use std::num::NonZeroU32;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use ring::pbkdf2;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::json;

use super::{Me, Settings};
use crate::util;

// What a user may do.
pub const ADMIN: i64 = 1;
pub const DOWNLOAD: i64 = 2;
pub const UPLOAD: i64 = 4;
pub const EDIT: i64 = 8;
pub const PASSWORD: i64 = 16;
pub const PUBLIC_SHELVES: i64 = 64;
pub const DELETE: i64 = 128;
pub const VIEW: i64 = 256;
/// Role, form field, words.
pub const ROLES: [(i64, &str, &str); 8] = [
    (ADMIN, "admin_role", "Administer everything"),
    (DOWNLOAD, "download_role", "Download books"),
    (VIEW, "viewer_role", "Read in the browser"),
    (UPLOAD, "upload_role", "Upload books"),
    (EDIT, "edit_role", "Edit books"),
    (DELETE, "delete_role", "Delete books"),
    (PASSWORD, "passwd_role", "Change the own password"),
    (PUBLIC_SHELVES, "edit_shelf_role", "Edit public shelves"),
];

// What a user sees.
pub const RANDOM_ROW: i64 = 1;
pub const LANGUAGE: i64 = 2;
pub const SERIES: i64 = 4;
pub const CATEGORY: i64 = 8;
pub const HOT: i64 = 16;
pub const RANDOM: i64 = 32;
pub const AUTHOR: i64 = 64;
pub const RATED: i64 = 128;
pub const READ: i64 = 256;
pub const RECENT: i64 = 512;
pub const PUBLISHER: i64 = 4096;
pub const RATING: i64 = 8192;
pub const FORMAT: i64 = 16384;
pub const ARCHIVED: i64 = 32768;
pub const DOWNLOADED: i64 = 65536;
pub const TABLE: i64 = 131072;

/// The lists a user can switch on and off.
pub const SWITCHES: [(i64, &str); 15] = [
    (HOT, "Popular"),
    (RATED, "Top rated"),
    (RANDOM, "Discover"),
    (READ, "Read and unread"),
    (ARCHIVED, "Archived"),
    (DOWNLOADED, "Downloaded"),
    (AUTHOR, "Authors"),
    (SERIES, "Series"),
    (CATEGORY, "Categories"),
    (PUBLISHER, "Publishers"),
    (LANGUAGE, "Languages"),
    (RATING, "Ratings"),
    (FORMAT, "File types"),
    (TABLE, "Table"),
    (RANDOM_ROW, "Random books on the first page"),
];

#[derive(Clone, Default)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub role: i64,
    pub sees: i64,
    pub language: String,
    pub denied_tags: String,
    pub allowed_tags: String,
    /// What the pages remember, as JSON: {"newest": {"stored": "abc"}}.
    pub views: serde_json::Value,
    /// The Kobo gets only the shelves marked for it.
    pub only_shelves: bool,
}

const FIELDS: &str = "id, name, email, role, sidebar_view, default_language, denied_tags, allowed_tags,
    view_settings, kobo_only_shelves_sync";

impl User {
    fn row(r: &Row) -> rusqlite::Result<User> {
        let text = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
        let number = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<i64>>(i)?.unwrap_or(0));
        Ok(User {
            id: r.get(0)?,
            name: text(1)?,
            email: text(2)?,
            role: number(3)?,
            sees: number(4)?,
            language: text(5)?,
            denied_tags: text(6)?,
            allowed_tags: text(7)?,
            views: serde_json::from_str(&text(8)?).unwrap_or(json!({})),
            only_shelves: number(9)? != 0,
        })
    }

    pub fn may(&self, role: i64) -> bool {
        self.role & role == role
    }

    /// New books are for everybody, whatever the switch says.
    pub fn sees(&self, bit: i64) -> bool {
        bit == RECENT || self.sees & bit == bit
    }

    /// What a page remembers for this user.
    pub fn view(&self, page: &str, what: &str) -> &str {
        self.views[page][what].as_str().unwrap_or("")
    }
}

pub fn user(db: &Connection, id: i64) -> Result<Option<User>> {
    let sql = format!("SELECT {FIELDS} FROM user WHERE id = ?");
    Ok(db.prepare_cached(&sql)?.query_row([id], User::row).optional()?)
}

pub fn users(db: &Connection) -> Result<Vec<User>> {
    let mut stmt = db.prepare_cached(&format!("SELECT {FIELDS} FROM user ORDER BY id"))?;
    Ok(stmt.query_map([], User::row)?.collect::<rusqlite::Result<_>>()?)
}

// --------------------------------------------------------------- passwords

/// One at a time: a check needs 32 MB.
static CHECKING: Mutex<()> = Mutex::new(());

/// Checks a password against what is stored: "scrypt:32768:8:1$salt$hex".
pub fn fits(stored: &str, password: &str) -> bool {
    let mut parts = stored.splitn(3, '$');
    let (Some(method), Some(salt), Some(sum)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let words: Vec<&str> = method.split(':').collect();
    let number = |i: usize| words.get(i).and_then(|w: &&str| w.parse::<usize>().ok());
    let ("scrypt", Some(n), Some(r), Some(p)) = (words[0], number(1), number(2), number(3)) else {
        return false;
    };
    let _one = CHECKING.lock().unwrap_or_else(|e| e.into_inner());
    let key = scrypt(password.as_bytes(), salt.as_bytes(), n, r, p);
    key.is_some_and(|k| util::same(&util::hex(&k), sum))
}

/// A new password as it is stored.
pub fn hashed(password: &str) -> Result<String> {
    let salt = util::token(16);
    let _one = CHECKING.lock().unwrap_or_else(|e| e.into_inner());
    let key = scrypt(password.as_bytes(), salt.as_bytes(), 32768, 8, 1).context("no scrypt")?;
    Ok(format!("scrypt:32768:8:1${salt}${}", util::hex(&key)))
}

/// PBKDF2 with SHA-256 and one round.
fn stretch(password: &[u8], salt: &[u8], len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, NonZeroU32::MIN, salt, password, &mut out);
    out
}

/// RFC 7914, for 64 bytes. None for costs no sane server stored.
fn scrypt(password: &[u8], salt: &[u8], n: usize, r: usize, p: usize) -> Option<Vec<u8>> {
    if !n.is_power_of_two() || n < 2 || r == 0 || p == 0 || p > 16 || n.checked_mul(r)? > 1 << 20 {
        return None;
    }
    let mut blocks = stretch(password, salt, 128 * r * p);
    let words = 32 * r;
    for block in blocks.chunks_exact_mut(128 * r) {
        let mut x: Vec<u32> = block.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
        let mut y = vec![0u32; words];
        let mut table = vec![0u32; words * n];
        for row in table.chunks_exact_mut(words) {
            row.copy_from_slice(&x);
            mix(&mut x, &mut y);
        }
        for _ in 0..n {
            let j = x[words - 16] as usize & (n - 1);
            for (a, b) in x.iter_mut().zip(&table[j * words..]) {
                *a ^= b;
            }
            mix(&mut x, &mut y);
        }
        for (to, word) in block.as_chunks_mut::<4>().0.iter_mut().zip(&x) {
            to.copy_from_slice(&word.to_le_bytes());
        }
    }
    Some(stretch(password, &blocks, 64))
}

/// scryptBlockMix with Salsa20/8.
fn mix(x: &mut [u32], y: &mut [u32]) {
    let count = x.len() / 16;
    let mut last: [u32; 16] = x[x.len() - 16..].try_into().expect("16 words");
    for (i, block) in x.as_chunks::<16>().0.iter().enumerate() {
        for (a, b) in last.iter_mut().zip(block) {
            *a ^= b;
        }
        let from = last;
        let l = &mut last;
        for _ in 0..4 {
            for [a, b, c, d] in [
                [0, 4, 8, 12],
                [5, 9, 13, 1],
                [10, 14, 2, 6],
                [15, 3, 7, 11],
                [0, 1, 2, 3],
                [5, 6, 7, 4],
                [10, 11, 8, 9],
                [15, 12, 13, 14],
            ] {
                l[b] ^= l[a].wrapping_add(l[d]).rotate_left(7);
                l[c] ^= l[b].wrapping_add(l[a]).rotate_left(9);
                l[d] ^= l[c].wrapping_add(l[b]).rotate_left(13);
                l[a] ^= l[d].wrapping_add(l[c]).rotate_left(18);
            }
        }
        for (a, b) in last.iter_mut().zip(from) {
            *a = a.wrapping_add(b);
        }
        let to = i / 2 + if i % 2 == 1 { count / 2 } else { 0 };
        y[to * 16..][..16].copy_from_slice(&last);
    }
    x.copy_from_slice(y);
}

/// The rules an administrator set for new passwords.
pub fn acceptable(set: &Settings, password: &str) -> Result<(), String> {
    if !set.policy {
        return if password.is_empty() { Err("The password is empty.".into()) } else { Ok(()) };
    }
    let any = |f: fn(char) -> bool| password.chars().any(f);
    let mut missing = vec![];
    if password.chars().count() < set.password_length as usize {
        missing.push(format!("{} characters", set.password_length));
    }
    let special = |c: char| !c.is_alphabetic() && !c.is_whitespace() && !c.is_ascii_digit();
    for (wanted, there, what) in [
        (set.password_digit, any(|c| c.is_ascii_digit()), "a digit"),
        (set.password_lower, any(char::is_lowercase), "a small letter"),
        (set.password_upper, any(char::is_uppercase), "a capital letter"),
        (set.password_letter, any(char::is_alphabetic), "a letter"),
        (set.password_special, any(special), "a special character"),
    ] {
        if wanted && !there {
            missing.push(what.into());
        }
    }
    if missing.is_empty() { Ok(()) } else { Err(format!("The password needs {}.", missing.join(", "))) }
}

/// One or more addresses, separated by commas.
pub fn mail_address(text: &str) -> Result<String, String> {
    let good = |a: &str| {
        let Some((name, host)) = a.split_once('@') else { return false };
        let label = |l: &str| {
            !l.is_empty() && l.len() < 64 && l.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        };
        let odd = |c: char| c.is_alphanumeric() || ".!#$%&'*+\\/=?^_`{|}~-".contains(c);
        !name.is_empty() && name.chars().all(odd) && host.split('.').all(label)
    };
    let all: Vec<&str> = text.split(',').map(str::trim).filter(|a| !a.is_empty()).collect();
    match all.iter().find(|a| !good(a)) {
        Some(a) => Err(format!("“{a}” is no mail address.")),
        None => Ok(all.join(",")),
    }
}

// ------------------------------------------------------------- the visitor

impl Me {
    pub fn new(user: User, set: std::sync::Arc<Settings>) -> Me {
        let list = |text: &str| {
            let all: Vec<&str> = text.split(',').collect();
            Value::Text(json!(all).to_string())
        };
        let values = vec![
            (":me", Value::Integer(user.id)),
            (":lang", Value::Text(user.language.clone())),
            (":deny", list(&user.denied_tags)),
            (":allow", list(&user.allowed_tags)),
        ];
        Me { user, account: None, set, values, token: String::new() }
    }

    /// The same as part of an account.
    pub fn with(mut self, account: &crate::accounts::Me) -> Me {
        self.values.push((":own", Value::Integer(account.id)));
        self.account = Some(account.clone());
        self
    }

    /// For what the server does by itself: sees every book and may nothing.
    pub fn nobody(set: std::sync::Arc<Settings>) -> Me {
        Me::new(User { language: "all".into(), ..User::default() }, set)
    }

    /// Which books this visitor may see, as a condition on `b`.
    pub fn scope(&self, archived: bool) -> String {
        let (u, mut out) = (&self.user, String::from("1"));
        if !archived {
            out += " AND b.id NOT IN (SELECT book_id FROM archived_book
                WHERE user_id = :me AND is_archived = 1 AND book_id NOT NULL)";
        }
        if !matches!(u.language.as_str(), "all" | "") {
            out += " AND b.id IN (SELECT l.book FROM books_languages_link l
                JOIN languages g ON g.id = l.lang_code WHERE g.lang_code = :lang)";
        }
        let tagged = "(SELECT l.book FROM books_tags_link l JOIN tags t ON t.id = l.tag
            WHERE t.name IN (SELECT value FROM json_each(";
        if !u.denied_tags.is_empty() {
            out += &format!(" AND b.id NOT IN {tagged}:deny)))");
        }
        if !u.allowed_tags.is_empty() {
            out += &format!(" AND b.id IN {tagged}:allow)))");
        }
        out
    }

    pub fn need(&self, role: i64) -> Result<()> {
        if !self.user.may(role) {
            bail!(crate::http::Status(403));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords() {
        // RFC 7914, section 12.
        let want = "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b373162\
                    2eaf30d92e22a3886ff109279d9830dac727afb94a83ee6d8360cbdfa2cc0640";
        assert_eq!(util::hex(&scrypt(b"password", b"NaCl", 1024, 8, 16).unwrap()), want);
        assert_eq!(scrypt(b"", b"", 3, 1, 1), None);
        let stored = hashed("Grüße 1!").unwrap();
        assert!(fits(&stored, "Grüße 1!") && !fits(&stored, "Grüße 2!"));
        assert!(!fits("", "") && !fits("plain", "plain") && !fits("scrypt:9:9:9$a$b", ""));
        assert_eq!(mail_address(" a@b.org , c@d ").unwrap(), "a@b.org,c@d");
        assert!(mail_address("a b@c").is_err());
    }
}
