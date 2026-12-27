//! Values as they are kept: settings are JSON files, and columns called
//! `attributes` hold the same. Both keep the order of their keys, and keys this
//! program does not know stay.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Nested arrays deeper than this are refused.
const DEPTH: usize = 200;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Val {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// An array; a list has the keys "0", "1", "2"…
    Map(Vec<(String, Val)>),
}

static NULL: Val = Val::Null;

impl Val {
    pub fn get(&self, key: &str) -> &Val {
        self.map().iter().rev().find(|p| p.0 == key).map_or(&NULL, |p| &p.1)
    }

    pub fn map(&self) -> &[(String, Val)] {
        match self {
            Val::Map(m) => m,
            _ => &[],
        }
    }

    pub fn items(&self) -> impl Iterator<Item = &Val> {
        self.map().iter().map(|p| &p.1)
    }

    /// Sets a key; Null removes it.
    pub fn put(&mut self, key: &str, value: impl Into<Val>) {
        *self.at(key) = value.into();
        if let Val::Map(m) = self {
            m.retain(|p| p.1 != Val::Null);
        }
    }

    /// The place of a key, made when there is none.
    pub fn at(&mut self, key: &str) -> &mut Val {
        if !matches!(self, Val::Map(_)) {
            *self = Val::Map(vec![]);
        }
        let Val::Map(m) = self else { unreachable!() };
        let i = m.iter().rposition(|p| p.0 == key).unwrap_or_else(|| {
            m.push((key.to_string(), Val::Null));
            m.len() - 1
        });
        &mut m[i].1
    }

    /// "" for everything that is not text.
    pub fn str(&self) -> &str {
        match self {
            Val::Str(s) => s,
            _ => "",
        }
    }

    /// Text and numbers as text.
    pub fn text(&self) -> String {
        match self {
            Val::Str(s) => s.clone(),
            Val::Int(n) => n.to_string(),
            Val::Float(f) => float(*f),
            Val::Bool(true) => "1".into(),
            _ => String::new(),
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Val::Int(n) => Some(*n),
            Val::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn bool(&self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Everything but nothing, zero and "".
    pub fn yes(&self) -> bool {
        match self {
            Val::Null => false,
            Val::Bool(b) => *b,
            Val::Int(n) => *n != 0,
            Val::Float(f) => *f != 0.0,
            Val::Str(s) => !s.is_empty() && s != "0",
            Val::Map(m) => !m.is_empty(),
        }
    }

    pub fn is_null(&self) -> bool {
        *self == Val::Null
    }

    fn is_list(&self) -> bool {
        self.map().iter().enumerate().all(|(i, p)| p.0.parse() == Ok(i))
    }

    /// Lays `over` on top: arrays are merged key by key, the rest is replaced.
    fn merge(&mut self, over: Val) {
        match over {
            Val::Map(m) if matches!(self, Val::Map(_)) => {
                m.into_iter().for_each(|(key, value)| self.at(&key).merge(value))
            }
            over => *self = over,
        }
    }

    // ------------------------------------------------------------------ JSON

    pub fn from_json(text: &str) -> Option<Val> {
        let mut from = Reader { text, at: 0 };
        let value = from.json(0)?;
        from.space();
        (from.at == text.len()).then_some(value)
    }

    /// Compact, with letters and slashes as they are.
    pub fn json(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, None);
        out
    }

    /// With line breaks and four spaces per level.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, Some(0));
        out
    }

    fn write(&self, out: &mut String, level: Option<usize>) {
        let line = |out: &mut String, more: usize| {
            if let Some(level) = level {
                out.push('\n');
                (0..level + more).for_each(|_| out.push_str("    "));
            }
        };
        match self {
            Val::Null => out.push_str("null"),
            Val::Bool(b) => _ = write!(out, "{b}"),
            Val::Int(n) => _ = write!(out, "{n}"),
            Val::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => _ = write!(out, "{f}"),
            Val::Float(f) => out.push_str(&float(*f)),
            Val::Str(s) => quote(out, s),
            Val::Map(m) => {
                let list = self.is_list();
                out.push(if list { '[' } else { '{' });
                for (i, (key, value)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, 1);
                    if !list {
                        quote(out, key);
                        out.push_str(if level.is_some() { ": " } else { ":" });
                    }
                    value.write(out, level.map(|l| l + 1));
                }
                if !m.is_empty() {
                    line(out, 0);
                }
                out.push(if list { ']' } else { '}' });
            }
        }
    }
}

fn float(f: f64) -> String {
    match format!("{f:?}") {
        text if text.contains('e') && !text.contains("e-") => text.replace('e', "E+"),
        text => text,
    }
}

impl From<bool> for Val {
    fn from(b: bool) -> Val {
        Val::Bool(b)
    }
}
impl From<i64> for Val {
    fn from(n: i64) -> Val {
        Val::Int(n)
    }
}
impl From<i32> for Val {
    fn from(n: i32) -> Val {
        Val::Int(n.into())
    }
}
impl From<&str> for Val {
    fn from(s: &str) -> Val {
        Val::Str(s.to_string())
    }
}
impl From<String> for Val {
    fn from(s: String) -> Val {
        Val::Str(s)
    }
}
impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(v: Option<T>) -> Val {
        v.map_or(Val::Null, T::into)
    }
}
impl<T: Into<Val>> From<Vec<T>> for Val {
    fn from(v: Vec<T>) -> Val {
        Val::Map(v.into_iter().enumerate().map(|(i, v)| (i.to_string(), v.into())).collect())
    }
}
impl<const N: usize> From<[(&str, Val); N]> for Val {
    fn from(pairs: [(&str, Val); N]) -> Val {
        Val::Map(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }
}

/// Appends a JSON string, with letters and slashes as they are.
pub fn quote(out: &mut String, text: &str) {
    out.push('"');
    let mut rest = text;
    // Line separators would end a line of JavaScript.
    let special = |c: char| c < ' ' || matches!(c, '"' | '\\' | '\u{2028}' | '\u{2029}');
    while let Some(at) = rest.find(special) {
        let c = rest[at..].chars().next().unwrap_or(' ');
        out.push_str(&rest[..at]);
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c => _ = write!(out, "\\u{:04x}", c as u32),
        }
        rest = &rest[at + c.len_utf8()..];
    }
    out.push_str(rest);
    out.push('"');
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> u8 {
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn space(&mut self) {
        let rest = self.rest();
        self.at += rest.len() - rest.trim_ascii_start().len();
    }

    /// Takes `mark` when it comes next, after white space.
    fn eat(&mut self, mark: &str) -> bool {
        self.space();
        let found = self.rest().starts_with(mark);
        self.at += if found { mark.len() } else { 0 };
        found
    }

    fn take(&mut self, part: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let end = rest.find(|c| !part(c)).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    fn number(text: &str) -> Option<Val> {
        text.parse().map(Val::Int).or_else(|_| text.parse().map(Val::Float)).ok()
    }

    fn json(&mut self, depth: usize) -> Option<Val> {
        self.space();
        match self.peek() {
            b'{' | b'[' if depth > DEPTH => None,
            b'{' | b'[' => {
                let list = self.peek() == b'[';
                let end = if list { "]" } else { "}" };
                self.at += 1;
                let mut out = vec![];
                if self.eat(end) {
                    return Some(Val::Map(out));
                }
                loop {
                    self.space();
                    let key = if list { out.len().to_string() } else { self.string()? };
                    if !list && !self.eat(":") {
                        return None;
                    }
                    out.push((key, self.json(depth + 1)?));
                    if self.eat(end) {
                        return Some(Val::Map(out));
                    }
                    if !self.eat(",") {
                        return None;
                    }
                }
            }
            b'"' => self.string().map(Val::Str),
            b'-' | b'0'..=b'9' => {
                Self::number(self.take(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')))
            }
            _ => match self.take(|c| c.is_ascii_alphabetic()) {
                "true" => Some(Val::Bool(true)),
                "false" => Some(Val::Bool(false)),
                "null" => Some(Val::Null),
                _ => None,
            },
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.peek() != b'"' {
            return None;
        }
        self.at += 1;
        let mut out = String::new();
        loop {
            out.push_str(self.take(|c| c != '"' && c != '\\'));
            let mark = self.peek();
            self.at += 2;
            let next = self.text.as_bytes().get(self.at - 1).copied().unwrap_or(0);
            match (mark, next) {
                (b'"', _) => {
                    self.at -= 1;
                    return Some(out);
                }
                (b'\\', b'u') => {
                    let mut code = self.hex()?;
                    if (0xd800..0xdc00).contains(&code) && self.rest().starts_with("\\u") {
                        let back = self.at;
                        self.at += 2;
                        match self.hex()? {
                            low @ 0xdc00..0xe000 => code = 0x10000 + ((code - 0xd800) << 10) + low - 0xdc00,
                            _ => self.at = back,
                        }
                    }
                    out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                }
                (b'\\', c) => out.push(match c {
                    b'"' | b'\\' | b'/' => c as char,
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    _ => return None,
                }),
                _ => return None,
            }
        }
    }

    fn hex(&mut self) -> Option<u32> {
        let digits = self.rest().get(..4)?;
        self.at += 4;
        u32::from_str_radix(digits, 16).ok()
    }
}

// ------------------------------------------------------------------- files

/// A settings file, with what it leaves out filled in.
#[derive(Clone, Default)]
pub struct Conf {
    path: PathBuf,
    /// Changes when somebody writes the file.
    pub stamp: (i64, i64, u64),
    pub all: Val,
}

impl std::ops::Deref for Conf {
    type Target = Val;
    fn deref(&self) -> &Val {
        &self.all
    }
}

impl Conf {
    pub fn load(path: &Path, usual: &str) -> Result<Conf> {
        let backup = path.with_extension("json.bak");
        if !path.exists() && backup.exists() {
            std::fs::copy(&backup, path)?;
        }
        let stamp = stamp(path);
        let text = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        let own = Val::from_json(&String::from_utf8_lossy(&text));
        let own = own.with_context(|| format!("{} is no JSON", path.display()))?;
        let mut all = Val::from_json(usual).context("bad defaults")?;
        all.merge(own);
        Ok(Conf { path: path.to_path_buf(), stamp, all })
    }

    /// The settings of a file that is not there yet.
    pub fn new(path: &Path, usual: &str) -> Result<Conf> {
        let all = Val::from_json(usual).context("bad defaults")?;
        Ok(Conf { path: path.to_path_buf(), stamp: Default::default(), all })
    }

    /// Writes the file whole or not at all and keeps the one before.
    pub fn save(&self) -> Result<()> {
        let new = self.path.with_extension("json.new");
        // Hashes of passwords are in there.
        let mut how = std::fs::File::options();
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o640);
        how.write(true).create(true).truncate(true).open(&new)?.write_all(self.all.pretty().as_bytes())?;
        if let Ok(old) = std::fs::metadata(&self.path) {
            std::fs::set_permissions(&new, old.permissions())?;
            std::fs::copy(&self.path, self.path.with_extension("json.bak"))?;
        }
        std::fs::rename(&new, &self.path).context("cannot save the settings")
    }
}

pub fn stamp(path: &Path) -> (i64, i64, u64) {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map_or((0, 0, 0), |m| (m.mtime(), m.mtime_nsec(), m.ino()))
}

/// What a user's file may leave out.
pub const USER: &str = r#"{
"timezone": "",
"archiving": {"keep_period": "P3M", "keep_max": 200, "keep_min": 50, "keep_favourites": true, "keep_labels": true, "keep_unreads": false},
"ttl_default": 3600, "dynamic_opml_ttl_default": 43200, "mail_login": "", "apiPasswordHash": "", "feverKey": "",
"posts_per_page": 20, "max_posts_per_rss": 400, "default_view": "adaptive", "default_state": 2, "show_fav_unread": false,
"mark_updated_article_unread": false, "sort": "date", "sort_order": "DESC", "secondary_sort": "id", "secondary_sort_order": "DESC",
"mark_when": {"article": true, "gone": false, "max_n_unread": false, "reception": false, "same_title_in_feed": false, "site": true},
"filters": [], "queries": []}"#;

/// What the system's file may leave out.
pub const SYSTEM: &str = r#"{
"salt": "", "title": "Feeds", "default_user": "_", "api_enabled": false,
"limits": {"retry_after_default": 1500, "retry_after_max": 172800, "timeout": 20, "max_inactivity": 9223372036854775807, "max_feeds": 131072,
"max_categories": 16384, "max_search_length": 16384, "max_search_parentheses_depth": 32},
"curl_options": [], "internal_host_allowlist": []}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_both_ways() {
        let text = r#"{"a/b":"\"\\\n\u2028ü😀","n":[1,-2.5,true,null,{}],"1":{"0":"x"}}"#;
        let value = Val::from_json(text).unwrap();
        assert_eq!(value.json(), r#"{"a/b":"\"\\\n\u2028ü😀","n":[1,-2.5,true,null,[]],"1":["x"]}"#);
        assert_eq!(Val::from_json(r#" "\ud83d\ude00\u00e9\/" "#).unwrap().str(), "😀é/");
        for bad in ["", "{", "[1,]", "{\"a\"}", "\"\\x\"", "\"abc", "\"\\u12", "1 2", "nope", "\"\\"] {
            assert_eq!(Val::from_json(bad), None, "{bad}");
        }
        assert_eq!(Val::from_json(&"[".repeat(100_000)), None);
        assert_eq!(
            Val::from_json(r#"{"a":[],"b":[1]}"#).unwrap().pretty(),
            "{\n    \"a\": [],\n    \"b\": [\n        1\n    ]\n}"
        );
    }
}
