//! Feeds: reading, fetching and the interfaces that apps sync with.

mod article;
mod ask;
mod conf;
mod edit;
mod fetch;
mod fever;
mod greader;
mod icons;
mod manage;
mod parse;
mod place;
mod pure;
pub mod query;
mod regex;
mod scrape;
mod share;
mod store;
mod view;
pub mod web;
mod xpath;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};
use rusqlite::Connection;

use crate::http::{self, App, Req, Res, Status};
use crate::session::Keeper;
use crate::time::Zone;
use crate::util;
use conf::{Conf, Val};

pub struct Rss {
    data: PathBuf,
    keeper: Keeper,
    system: Mutex<Arc<Conf>>,
    users: Mutex<HashMap<String, Arc<User>>>,
    /// Whether feeds should be fetched now, and what wakes the one who does.
    hurry: (Mutex<bool>, Condvar),
}

pub struct User {
    pub name: String,
    pub dir: PathBuf,
    conf: Mutex<Arc<Conf>>,
    zone: Mutex<(String, Arc<Zone>)>,
    db: Mutex<Connection>,
}

/// A user's place with the settings of this moment.
pub struct Site {
    pub user: Arc<User>,
    pub conf: Arc<Conf>,
    pub system: Arc<Conf>,
    pub zone: Arc<Zone>,
}

/// Parameters; when one is there twice the last one counts.
#[derive(Clone, Default)]
pub struct Args(pub Vec<(String, String)>);

impl Args {
    pub fn find(&self, name: &str) -> Option<&str> {
        self.0.iter().rev().find(|p| p.0 == name).map(|p| p.1.trim())
    }

    pub fn get(&self, name: &str) -> &str {
        self.find(name).unwrap_or("")
    }

    /// 0 for everything that is not a number.
    pub fn int(&self, name: &str) -> i64 {
        self.get(name).parse().unwrap_or(0)
    }

    pub fn all(&self, name: &str) -> Vec<String> {
        self.0.iter().filter(|p| p.0 == name).map(|p| p.1.clone()).collect()
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.0.retain(|p| p.0 != name);
        self.0.push((name.to_string(), value.to_string()));
    }
}

/// Opens the feeds and keeps fetching them. They live as long as the program.
pub fn start(data: &Path) -> Result<&'static Rss> {
    place::begin(data)?;
    let app = Rss::load(data)?;
    if let Ok(list) = std::fs::read_to_string(app.data.join("force-https.txt")) {
        _ = pure::ALSO_SECURE.set(list);
    }
    let app: &'static Rss = Box::leak(app.into());
    http::thread(|| fetch::rounds(app))?;
    Ok(app)
}

/// Writes a file whole or not at all.
pub fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(".new");
    std::fs::write(&new, data)?;
    std::fs::rename(new, path)
}

/// A lock that a panic elsewhere does not spoil: what it guards is always whole.
fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Settings, read again when somebody changed the file.
fn current(held: &Mutex<Arc<Conf>>, path: &Path, usual: &str) -> Result<Arc<Conf>> {
    let mut held = lock(held);
    let stamp = conf::stamp(path);
    if held.stamp != stamp || stamp.2 == 0 {
        *held = Arc::new(Conf::load(path, usual)?);
    }
    Ok(held.clone())
}

fn change(held: &Mutex<Arc<Conf>>, path: &Path, usual: &str, how: impl FnOnce(&mut Val)) -> Result<()> {
    let mut held = lock(held);
    let mut new = Conf::load(path, usual)?;
    how(&mut new.all);
    new.save()?;
    new.stamp = conf::stamp(path);
    *held = Arc::new(new);
    Ok(())
}

impl Rss {
    fn load(data: &Path) -> Result<Rss> {
        let app = Rss {
            data: data.to_path_buf(),
            keeper: Keeper::default(),
            system: Mutex::default(),
            users: Mutex::default(),
            hurry: Default::default(),
        };
        app.system()?;
        Ok(app)
    }

    pub fn system(&self) -> Result<Arc<Conf>> {
        current(&self.system, &self.data.join("config.json"), conf::SYSTEM)
    }

    pub fn change(&self, how: impl FnOnce(&mut Val)) -> Result<()> {
        change(&self.system, &self.data.join("config.json"), conf::SYSTEM, how)
    }

    /// Everybody who has a place here, the usual user first.
    pub fn names(&self) -> Result<Vec<String>> {
        let usual = self.system()?.get("default_user").text();
        let mut names = vec![];
        for entry in std::fs::read_dir(self.data.join("users"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if is_name(&name) && self.user(&name)?.is_some() {
                names.push(name);
            }
        }
        names.sort_by_cached_key(|n| (*n != usual, n.to_lowercase()));
        Ok(names)
    }

    /// A user by name, if there is one.
    pub fn user(&self, name: &str) -> Result<Option<Arc<User>>> {
        if !is_name(name) {
            return Ok(None);
        }
        let mut users = lock(&self.users);
        let dir = self.data.join("users").join(name);
        if !dir.join("config.json").exists() && !dir.join("config.json.bak").exists() {
            users.remove(name);
            return Ok(None);
        }
        if let Some(user) = users.get(name) {
            return Ok(Some(user.clone()));
        }
        let db = Mutex::new(store::open(&dir.join("db.sqlite"))?);
        let user = User { name: name.to_string(), dir, conf: Mutex::default(), zone: Mutex::default(), db };
        let user = Arc::new(user);
        users.insert(name.to_string(), user.clone());
        Ok(Some(user))
    }

    pub fn site(&self, user: Arc<User>) -> Result<Site> {
        let (conf, system) = (user.conf()?, self.system()?);
        let name = conf.get("timezone").str();
        let zone = {
            let mut held = lock(&user.zone);
            if held.0 != name {
                *held = (name.to_string(), Arc::new(Zone::load(name).unwrap_or_default()));
            }
            held.1.clone()
        };
        Ok(Site { user, conf, system, zone })
    }

    /// Whose key for the Fever interface this is.
    pub fn fever(&self, key: &str) -> Result<Option<Arc<User>>> {
        for name in self.names()?.iter().filter(|_| !key.is_empty()) {
            if let Some(user) = self.user(name)?
                && util::same(user.conf()?.get("feverKey").str(), key)
            {
                return Ok(Some(user));
            }
        }
        Ok(None)
    }
}

impl User {
    pub fn conf(&self) -> Result<Arc<Conf>> {
        current(&self.conf, &self.dir.join("config.json"), conf::USER)
    }

    pub fn change(&self, how: impl FnOnce(&mut Val)) -> Result<()> {
        change(&self.conf, &self.dir.join("config.json"), conf::USER, how)
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        lock(&self.db)
    }
}

impl App for &'static Rss {
    fn serve(&self, req: &mut Req) -> Result<Res> {
        match req.path.as_str() {
            path if path.starts_with("/api/greader.php") => greader::serve(self, req),
            "/api/fever.php" => fever::serve(self, req),
            path if path.starts_with("/icon/") => icons::serve(self, req),
            _ => bail!(Status(404)),
        }
    }

    /// The feeds want their rounds.
    fn may_rest(&self) -> bool {
        false
    }
}

// -------------------------------------------------------------------- texts

/// Escapes text the way titles, names and addresses are stored.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Takes that back, and quotes that others escaped too.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let mark = rest.bytes().take(10).position(|b| b == b';').map(|end| &rest[1..end]);
        let c = match mark {
            Some("amp") => Some('&'),
            Some("lt") => Some('<'),
            Some("gt") => Some('>'),
            Some("quot") => Some('"'),
            Some(code) if code.starts_with('#') => {
                let number = match code[1..].strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => code[1..].parse().ok(),
                };
                number.and_then(char::from_u32).filter(|c| "&<>\"'".contains(*c))
            }
            _ => None,
        };
        out.push(c.unwrap_or('&'));
        rest = &rest[if c.is_some() { mark.map_or(1, |m| m.len() + 2) } else { 1 }..];
    }
    out.push_str(rest);
    out
}

/// An address for others: without a name and password in it, and without what
/// looks like a key behind the "?".
pub fn public(url: &str) -> String {
    const KEYS: [&str; 8] = ["auth", "key", "pass", "private", "pwd", "secret", "sig", "token"];
    let url = greader::without_login(url);
    let (rest, mark) = url.find('#').map_or((&*url, ""), |at| url.split_at(at));
    let Some((path, query)) = rest.split_once('?') else { return url };
    let secret = |part: &&str| {
        let name = util::decode(part.split('=').next().unwrap_or("")).to_ascii_lowercase();
        KEYS.iter().any(|k| name.contains(k))
    };
    let left: Vec<&str> = query.split('&').filter(|p| !secret(p)).collect();
    format!("{path}{}{}{mark}", if left.is_empty() { "" } else { "?" }, left.join("&"))
}

// ---------------------------------------------------------------- passwords

pub fn is_name(name: &str) -> bool {
    let first = name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
    let fine = |b: u8| b.is_ascii_alphanumeric() || b"_.@-".contains(&b);
    first && name.len() < 40 && name.bytes().all(fine) && name != "_"
}

pub mod crypt {
    use bcrypt::Version::TwoY;

    /// Whether `word` belongs to `hash`. Takes as long when there is no hash.
    pub fn fits(word: &str, hash: &str) -> bool {
        let kind = ["$2y$", "$2a$", "$2b$"].iter().any(|k| hash.starts_with(k));
        let cost = hash.get(4..6).and_then(|c| c.parse::<u8>().ok()).unwrap_or(0);
        if hash.len() != 60 || !kind || !(4..=12).contains(&cost) || word.trim().is_empty() {
            _ = bcrypt::hash("nobody", 9);
            return false;
        }
        bcrypt::verify(word, hash).unwrap_or(false)
    }

    pub fn hash(word: &str) -> Option<String> {
        Some(bcrypt::hash_with_result(word, 9).ok()?.format_for_version(TwoY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords() {
        let hash = crypt::hash("päss word").unwrap();
        assert!(
            hash.starts_with("$2y$09$") && crypt::fits("päss word", &hash) && !crypt::fits("päss", &hash)
        );
        // Made elsewhere.
        let known = "$2y$07$BCryptRequires22Chrcte/VlQH0piJtjXl.0t1XkA8pw9dMXTpOq";
        for kind in ["$2y$", "$2a$", "$2b$"] {
            assert!(crypt::fits("rasmuslerdorf", &known.replace("$2y$", kind)), "{kind}");
        }
        assert!(!crypt::fits("", "") && !crypt::fits("x", "x") && !crypt::fits("a\0b", known));
    }

    #[test]
    fn addresses_for_others() {
        for (own, others) in [
            ("https://a:b@x.org/f?channel_id=1&n=2#m", "https://x.org/f?channel_id=1&n=2#m"),
            ("https://x.org/f?api_key=s&page=1&Access%54oken=s", "https://x.org/f?page=1"),
            ("https://x.org/f?password=s", "https://x.org/f"),
            ("https://x.org/a@b", "https://x.org/a@b"),
        ] {
            assert_eq!(public(own), others);
        }
        let feed = store::Feed { url: "https://me:word@www.x.org/f?key=s".into(), ..Default::default() };
        assert_eq!(feed.title(), "x.org/f");
    }

    #[test]
    fn names_and_texts() {
        for good in ["a", "Ann", "_x", "a.b@c-d"] {
            assert!(is_name(good), "{good}");
        }
        for bad in ["", "_", "..", ".a", "a/b", "ä", "a b", &"a".repeat(40)] {
            assert!(!is_name(bad), "{bad}");
        }
        let text = "a & b <c> \"d\" 'e' &amp;";
        assert_eq!(plain(&escape(text)), text);
        assert_eq!(plain("&#39;&#x27;&#039;&apos;&#65;&lt&;&#;&"), "'''&apos;&#65;&lt&;&#;&");
    }
}
