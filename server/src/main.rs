//! brenReader Server: books and feeds in one place, for browsers, the brenReader
//! apps, Kobo readers and whatever speaks OPDS, Google Reader or Fever.
//!
//!     brenreader-server <data folder> [<address>]
//!
//! Without an address the socket comes from systemd, or else it is
//! 127.0.0.1:8087. In the data folder are
//!
//!     server.db   accounts, signed-in devices and what these share
//!     library/    the books: metadata.db, and a folder for each author
//!     books/      app.db: shelves, reading states, settings
//!     feeds/      feeds and articles
//!     cache/      small covers and the like; may be deleted

mod accounts;
mod books;
mod clean;
mod client;
mod db;
mod dom;
mod feeds;
mod html;
mod http;
// The same file as the apps'; CI compares them.
#[rustfmt::skip]
mod readable;
mod reading;
mod select;
mod session;
mod settings;
mod sync;
mod text;
mod time;
mod util;
mod web;
mod zip;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};

use crate::accounts::{Accounts, Me};
use crate::http::{App, Req, Res, Status};
use crate::sync::{Change, Sync};

/// The whole program, for its parts to find each other.
pub struct Server {
    pub accounts: Accounts,
    pub books: Arc<books::Books>,
    pub feeds: &'static feeds::Rss,
    pub sync: Sync,
}

static SERVER: OnceLock<Server> = OnceLock::new();

pub fn server() -> &'static Server {
    SERVER.get().expect("set before the first request")
}

const FILES: [(&str, &str, &[u8]); 4] = [
    ("/icon.svg", "image/svg+xml", include_bytes!("web/icon.svg")),
    ("/favicon.ico", "image/x-icon", include_bytes!("web/books.ico")),
    ("/robots.txt", "text/plain; charset=utf-8", b"User-agent: *\nDisallow: /\n"),
    ("/app.webmanifest", "application/manifest+json", web::MANIFEST.as_bytes()),
];

impl Server {
    fn answer(&self, req: &mut Req) -> Result<Res> {
        if let Some(res) = http::asset(req, &html::SHARED).or_else(|| http::asset(req, &FILES)) {
            return Ok(res);
        }
        let parts = req.parts();
        let first = parts.first().map_or("", String::as_str);
        // What apps ask for; each of these knows who asks by itself.
        match first {
            "api" | "icon" => return self.feeds.serve(req),
            "kobo" | "opds" => return self.books.apps(req),
            "sync" => return self.sync.serve(req, &self.accounts),
            _ => {}
        }
        // A form on another site must not act for our visitors.
        if req.is_post() && !req.own() {
            bail!(Status(403));
        }
        let me = match self.accounts.visitor(req)? {
            // Apps get files here and nothing else, so that a token that was
            // taken back leaves nothing behind.
            None if matches!(first, "cover" | "download") && !req.is_post() => self.accounts.device(req)?,
            me => me,
        };
        if matches!(first, "sign-in" | "sign-out" | "sign-up") {
            return web::doors(req, me.as_ref());
        }
        // Everything else is only for people with an account.
        let Some(me) = me else { return Ok(web::sign_in_first(req)) };
        let wrong = match self.pages(req, &me, first) {
            Err(e) => e,
            done => return done,
        };
        match wrong.downcast_ref::<Status>().map(|s| s.0) {
            Some(status) if status < 500 => Ok(web::failed(Some(&me), status)),
            _ => Err(wrong),
        }
    }

    fn pages(&self, req: &mut Req, me: &Me, first: &str) -> Result<Res> {
        match first {
            "" => Ok(Res::redirect(web::Menu::of(Some(me))?.start())),
            "feeds" => feeds::web::serve(req, me).map_err(|e| {
                match format!("{e:#}").contains(feeds::query::COSTLY) {
                    true => Status(400).into(),
                    false => e,
                }
            }),
            "search" => self.search(req, me),
            "settings" => settings::serve(req, me),
            "reading" if req.is_post() => reading::save(req, me),
            "reading.css" | "marks.js" => http::asset(req, &feeds::web::SHARED).ok_or(Status(404).into()),
            _ => self.books.pages(req, me),
        }
    }

    /// Books and articles with the same words.
    fn search(&self, req: &Req, me: &Me) -> Result<Res> {
        let words = req.arg("q").or(req.arg("query")).unwrap_or_default();
        let words = words.trim();
        let mut out = format!(
            "<header class=\"bar top\"><h1>Search</h1></header>\
             <form role=\"search\" class=\"find\"><label class=\"search\">{}<input type=\"search\" name=\"q\" value=\"{}\" \
             placeholder=\"Search articles and books\" aria-label=\"Search articles and books\" maxlength=\"200\"{}></label></form>",
            web::icon("search"),
            html::esc(words),
            if words.is_empty() { " autofocus" } else { "" }
        );
        if words.is_empty() {
            out += &web::empty("search", "Find a book or an article.");
        } else {
            let (books, articles) = (self.books.found(me, words)?, feeds::web::found(me, words, 30)?);
            if books.is_empty() && articles.is_empty() {
                out += &web::empty("search", "No matches.");
            }
            out += &books;
            if !articles.is_empty() {
                out += "<section aria-labelledby=\"articles\"><div class=\"bar\"><h2 id=\"articles\">Articles</h2></div><ul class=\"rows\">";
                out += &articles;
                out += "</ul></section>";
            }
        }
        Ok(web::page_with(Some(me), web::At::Search, "Search", &out, "", &books::pages::FILES))
    }

    /// Takes in what happened here, for all devices of this account.
    pub fn apply(&self, me: &Me, changes: &[Change]) -> Result<()> {
        let news = self.sync.apply(me, changes)?.taken;
        self.told(me, &news)
    }

    /// What else follows from changes.
    pub fn told(&self, me: &Me, news: &[Change]) -> Result<()> {
        self.books.told(me, news)?;
        feeds::web::told(me, news)
    }

    /// Changes a setting that goes with the account.
    pub fn set(&self, me: &Me, id: &str, value: &str) -> Result<()> {
        self.apply(me, &[self.sync.reset(me, id, value)?])
    }

    /// Makes an account with a place on both sides, or says why not.
    pub fn settle(&self, name: &str, mail: &str, word: &str, admin: bool) -> Result<Result<Me, String>> {
        if !self.accounts.is_free(name, 0)? {
            return Ok(Err("There is an account of that name already.".into()));
        }
        let books = match self.books.newcomer(name, mail, word, admin)? {
            Ok(books) => books,
            Err(why) => return Ok(Err(why)),
        };
        let feeds = feeds::web::add(name)?;
        self.accounts.add(name, word, admin, books, &feeds).map(Ok)
    }
}

impl App for &'static Server {
    fn serve(&self, req: &mut Req) -> Result<Res> {
        web::begin(req);
        self.answer(req).map(web::end)
    }

    fn failed(&self, status: u16) -> Res {
        web::failed(None, status)
    }

    /// The feeds want their rounds.
    fn may_rest(&self) -> bool {
        false
    }
}

fn run(args: &[String]) -> Result<()> {
    let data = Path::new(args.first().context("usage: brenreader-server <data folder> [<address>]")?);
    util::step_down(data)?;
    let own = data.join("server.db");
    let sync = Sync::load(&own)?;
    let books = books::Books::load(&data.join("library"), &data.join("books"), &data.join("cache"), &own)?;
    let feeds = feeds::start(&data.join("feeds"))?;
    let accounts = Accounts::load(data)?;
    let app = SERVER.get_or_init(|| Server { accounts, books: Arc::new(books), feeds, sync });
    // What a Kobo wrote while nobody told the other devices.
    for me in app.accounts.all()? {
        app.sync.apply(&me, &app.books.news(&me, None)?)?;
    }
    let given = args.get(1).map(String::as_str);
    let usual = std::env::var_os("LISTEN_FDS").is_none().then_some("127.0.0.1:8087");
    http::run(app, given.or(usual))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("<3>{e:#}");
        std::process::exit(1);
    }
}
