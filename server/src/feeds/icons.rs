//! The small pictures of feeds.

use std::fs;

use anyhow::Result;

use super::ask::{self, Web};
use super::conf::{self, Conf, Val};
use super::store::Feed;
use super::{Args, Rss, Site, User, plain};
use crate::http::{Req, Res};
use crate::util::{self, Url};
use crate::{dom, time};

/// What stands in for a feed that has no picture.
const NONE: &[u8] = include_bytes!("../web/rss.svg");
/// Pictures are looked for again after so many days.
const GOOD: i64 = 20;
/// Larger ones are no icons.
const LARGEST: usize = 1 << 20;

/// A feed's picture. Apps ask for it without signing in; its name says nothing
/// and cannot be guessed, it is only in what somebody with an account sees.
pub fn serve(app: &Rss, req: &Req) -> Result<Res> {
    let args = Args(req.args());
    let name = req.path.strip_prefix("/icon/").unwrap_or("");
    let fits = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    let known = (1..12).contains(&name.len()) && name.bytes().all(fits);
    let data = if known { std::fs::read(app.data.join(format!("favicons/{name}.ico"))).ok() } else { None };
    let data = data.and_then(|d| Some((picture(&d)?, d)));
    let days = match &data {
        Some(_) if args.find("t").is_some() => 365,
        Some(_) => 14,
        None => 0,
    };
    let (mime, data) = data.unwrap_or(("image/svg+xml", NONE.to_vec()));
    let tag = util::sha256(&data)[..16].to_string();
    let age = match days {
        365 => "private, max-age=31536000, immutable".into(),
        _ => format!("private, max-age={}", days * 86_400 + 1800),
    };
    Ok(super::greader::guarded(Res::new(200, mime, data)).with("Cache-Control", age).tagged(&tag, req))
}

/// The name of a feed's picture in the folder `favicons`.
pub fn icon(user: &User, feed: &Feed, system: &Conf) -> String {
    let from = feed.attrs.get("feedIconUrl").str();
    let text = match feed.own_icon() {
        true => format!("{}{}", feed.id, user.name),
        false => format!("{}{}", if from.is_empty() { feed.home() } else { from }, proxy(feed, system)),
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, system.get("salt").str().as_bytes());
    util::b64url(&ring::hmac::sign(&key, text.as_bytes()).as_ref()[..8])
}

/// The type of a picture by its first bytes, if it is one that browsers show.
pub fn picture(data: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(&data[..data.len().min(1024)]);
    Some(match data {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [0, 0, 1 | 2, 0, ..] => "image/vnd.microsoft.icon",
        [b'B', b'M', ..] => "image/bmp",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', ..] => "image/avif",
        _ if text.contains("<svg") => "image/svg+xml",
        _ => return None,
    })
}

/// The proxy that a feed is fetched through, or "".
pub fn proxy(feed: &Feed, system: &Conf) -> String {
    // Options have the numbers that curl gives them.
    let option = |number: &str| match feed.attrs.get("curl_params").get(number) {
        Val::Null => system.get("curl_options").get(number).clone(),
        own => own.clone(),
    };
    let none = option("101").int().is_some_and(|kind| kind < 0 || kind == 3);
    if none { String::new() } else { option("10004").str().to_string() }
}

/// Looks for the picture of a feed when there is none or an old one.
pub fn renew(app: &Rss, web: &Web, site: &Site, feed: &Feed) -> Result<()> {
    if feed.own_icon() {
        return Ok(());
    }
    let name = icon(&site.user, feed, &site.system);
    let folder = app.data.join("favicons");
    let (file, from) = (folder.join(format!("{name}.ico")), folder.join(format!("{name}.txt")));
    let direct = feed.attrs.get("feedIconUrl").str();
    let page = plain(feed.home());
    let old = conf::stamp(&file).0;
    if old > time::now() - GOOD * 86_400 {
        return Ok(());
    }
    fs::create_dir_all(&folder)?;
    super::write(&from, if direct.is_empty() { &page } else { direct }.as_bytes())?;
    let found = match direct {
        "" => None,
        direct => load(web, feed, direct, &page),
    };
    match found.or_else(|| search(web, feed, &page)) {
        Some(data) => super::write(&file, &data)?,
        // So that nobody looks again every hour.
        None if old > 0 => fs::File::open(&file)?.set_modified(std::time::SystemTime::now())?,
        None => super::write(&file, NONE)?,
    }
    Ok(())
}

fn load(web: &Web, feed: &Feed, url: &str, from: &str) -> Option<Vec<u8>> {
    let reply = web.ask(feed, url, ask::PICTURE, vec![("Referer", from.to_string())]).ok()?;
    let fine = reply.status == 200 && reply.body.len() <= LARGEST && picture(&reply.body).is_some();
    fine.then_some(reply.body)
}

/// Looks for a picture where pages name one and where it usually is.
fn search(web: &Web, feed: &Feed, page: &str) -> Option<Vec<u8>> {
    let root = Url::parse(page).ok()?.join("/").ok()?;
    let mut tried = vec![];
    for page in [page.to_string(), root.to_string()] {
        if tried.contains(&page) {
            continue;
        }
        tried.push(page.clone());
        let Ok(reply) = web.get(feed, &page, ask::PAGE) else { continue };
        let html = reply.text();
        let dom = dom::parse(&html);
        let base = dom.value(0, "base[href]", "href");
        let base = reply.url.join(base).unwrap_or_else(|_| reply.url.clone());
        for link in dom.all(0, "link[href][rel]").into_iter().take(50) {
            let kinds = dom.attr(link, "rel").unwrap_or("").to_ascii_lowercase();
            let to = base.join(dom.attr(link, "href").unwrap_or("").trim());
            let Some(to) = to.ok().filter(|_| kinds.split_whitespace().any(|k| k == "icon")) else {
                continue;
            };
            let to = to.to_string();
            if tried.len() < 8 && !tried.contains(&to) {
                tried.push(to.clone());
                if let Some(data) = load(web, feed, &to, &page) {
                    return Some(data);
                }
            }
        }
    }
    load(web, feed, &root.join("/favicon.ico").ok()?.to_string(), &root.to_string())
}
