//! The web app's frame: the four places, icons, buttons and fields, messages,
//! and signing in. Everything works without JavaScript; `web/app.js` adds keys,
//! menus that close by themselves and questions in dialogs.

use std::cell::RefCell;

use anyhow::{Result, bail};

use crate::accounts::Me;
use crate::html::{self, esc};
use crate::http::{Req, Res, Status};
use crate::{add, server, util};

/// Which of the places a page belongs to. `Alone` has none around it.
#[derive(Clone, Copy, PartialEq)]
pub enum At {
    Feeds,
    Library,
    Search,
    Settings,
    Alone,
}

/// Files of all pages, then those of some: address, type, content.
type Files = &'static [(&'static str, &'static str, &'static [u8])];

const PLACES: [(At, &str, &str, &str); 4] = [
    (At::Feeds, "/feeds", "rss-feed", "Feeds"),
    (At::Library, "/library", "menu-book", "Library"),
    (At::Search, "/search", "search", "Search"),
    (At::Settings, "/settings", "settings", "Settings"),
];

/// What the places are called in the setting "menu".
const NAMES: [&str; 4] = ["feeds", "library", "search", "settings"];
/// Always there: hidden places come back from it.
const LAST: usize = 3;

/// The places in the person's order, and whether each is in the menu. The apps
/// keep it the same way: names in their order, hidden ones with a "-" in front.
#[derive(Debug, PartialEq)]
pub struct Menu(Vec<(usize, bool)>);

impl Menu {
    pub fn of(me: Option<&Me>) -> Result<Menu> {
        let kept = match me {
            Some(me) => server().sync.setting(me, "menu")?,
            None => None,
        };
        Ok(Menu::read(&kept.unwrap_or_default()))
    }

    fn read(kept: &str) -> Menu {
        let names: Vec<String> = serde_json::from_str(kept).unwrap_or_default();
        let mut all: Vec<(usize, bool)> = vec![];
        for name in &names {
            let bare = name.strip_prefix('-');
            let place = NAMES.iter().position(|n| *n == bare.unwrap_or(name.as_str()));
            if let Some(place) = place.filter(|p| all.iter().all(|a| a.0 != *p)) {
                all.push((place, bare.is_none() || place == LAST));
            }
        }
        for place in 0..NAMES.len() {
            if all.iter().all(|a| a.0 != place) {
                all.push((place, true));
            }
        }
        Menu(all)
    }

    fn write(&self) -> String {
        let names =
            self.0.iter().map(|(place, on)| format!("{}{}", if *on { "" } else { "-" }, NAMES[*place]));
        serde_json::to_string(&names.collect::<Vec<_>>()).unwrap_or_default()
    }

    fn shown(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().filter(|p| p.1).map(|p| p.0)
    }

    /// Where the app starts.
    pub fn start(&self) -> &'static str {
        self.shown().next().map_or("/settings", |p| PLACES[p].1)
    }

    /// Changes it as one of the buttons below says; false for any other.
    fn change(&mut self, name: &str, what: &str) -> bool {
        let Some(i) = self.0.iter().position(|p| NAMES[p.0] == name) else { return false };
        match what {
            "up" if i > 0 => self.0.swap(i, i - 1),
            "down" if i + 1 < self.0.len() => self.0.swap(i, i + 1),
            "hide" if self.0[i].0 != LAST => self.0[i].1 = false,
            "show" => self.0[i].1 = true,
            _ => return false,
        }
        true
    }

    /// Its rows in the settings.
    pub fn rows(&self) -> String {
        let mut out = String::from("<ul class=\"rows\">");
        for (i, (place, on)) in self.0.iter().enumerate() {
            let ((_, _, drawing, words), name) = (PLACES[*place], NAMES[*place]);
            let button = |there: bool, what: &str, drawing: &str, does: &str| match there {
                true => act(&format!("/settings/menu/{name}/{what}"), "icon", drawing, does, ""),
                false => "<i class=\"gap\"></i>".into(),
            };
            let dim = if *on { "" } else { " class=\"dim\"" };
            let last = self.0.len() - 1;
            add!(
                out,
                "<li{dim}>{}<span class=\"grow\">{words}</span>{}{}{}</li>",
                icon(drawing),
                button(i > 0, "up", "keyboard-arrow-up", &format!("Move {words} up")),
                button(i < last, "down", "keyboard-arrow-down", &format!("Move {words} down")),
                match on {
                    true => button(*place != LAST, "hide", "visibility", &format!("Hide {words}")),
                    false => button(true, "show", "visibility-off", &format!("Show {words}")),
                }
            );
        }
        out + "</ul>"
    }
}

/// "/settings/menu/NAME/up", "down", "hide" and "show".
pub fn change_menu(me: &Me, name: &str, what: &str) -> Result<Res> {
    let mut menu = Menu::of(Some(me))?;
    if menu.change(name, what) {
        server().set(me, "menu", &menu.write())?;
    }
    Ok(Res::redirect("/settings#menu"))
}

#[derive(Default)]
struct Now {
    /// What the last page wanted said on this one.
    say: String,
    https: bool,
}

thread_local! {
    /// The request this thread answers.
    static NOW: RefCell<Now> = RefCell::default();
}

/// Before a request is answered.
pub fn begin(req: &Req) {
    let say = req.cookie("say").map(util::decode).unwrap_or_default();
    let https = req.header("x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https"));
    NOW.set(Now { say, https });
}

/// After it: cookies are for secure connections only, if there is one.
pub fn end(mut res: Res) -> Res {
    if NOW.with_borrow(|n| n.https) {
        for (_, cookie) in res.head.iter_mut().filter(|h| h.0 == "Set-Cookie") {
            cookie.to_mut().push_str("; Secure");
        }
    }
    res
}

/// After a form: leads to `to`, which says `words` at the bottom.
pub fn said(to: impl Into<String>, words: &str) -> Res {
    Res::redirect(to).cookie("say", &util::encode(&util::cut(words, 300)), None)
}

/// A page inside the frame.
pub fn page(me: Option<&Me>, at: At, title: &str, body: &str) -> Res {
    page_with(me, at, title, body, "", &[])
}

/// The same with files of its own and classes for its `body`.
pub fn page_with(me: Option<&Me>, at: At, title: &str, body: &str, class: &str, files: Files) -> Res {
    let mut out = String::with_capacity(body.len() + 8192);
    let square =
        if me.is_some_and(|m| m.look.contains("\"square\":true")) { " class=\"square\"" } else { "" };
    let title = if title.is_empty() { "brenReader".into() } else { format!("{title} · brenReader") };
    add!(
        out,
        "<!DOCTYPE html><html lang=\"en\"{square}><head><meta charset=\"utf-8\"><title>{}</title>\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
         <meta name=\"referrer\" content=\"same-origin\"><meta name=\"theme-color\" content=\"#222222\">\
         <link rel=\"icon\" href=\"/icon.svg\" type=\"image/svg+xml\">\
         <link rel=\"manifest\" href=\"/app.webmanifest\">{}{}</head><body class=\"{class}{}\">",
        esc(&title),
        links(),
        html::links(files),
        if at == At::Alone { " alone" } else { "" },
    );
    let mut nav = String::new();
    if at != At::Alone {
        nav += "<a class=\"off skip\" href=\"#main\">Skip to the content</a><nav class=\"rail\" aria-label=\"Places\">";
        let menu = Menu::of(me).unwrap_or_else(|_| Menu::read(""));
        for (place, to, icon_name, words) in menu.shown().map(|p| PLACES[p]) {
            let on = if place == at { " aria-current=\"page\"" } else { "" };
            add!(nav, "<a href=\"{to}\"{on}><span>{}</span>{words}</a>", icon(icon_name));
        }
        nav += "</nav>";
    }
    let say = NOW.with_borrow_mut(|n| std::mem::take(&mut n.say));
    let toast = match say.as_str() {
        "" => String::new(),
        say => format!("<p>{}</p>", esc(say)),
    };
    out += &symbols(&[&nav, body]);
    // Screen readers go by headings, also where the page needs none to be seen.
    let heading = match body.contains("<h1") {
        true => String::new(),
        false => format!("<h1 class=\"off\">{}</h1>", esc(&title)),
    };
    add!(
        out,
        "{nav}<main id=\"main\">{heading}{body}</main><div id=\"toast\" role=\"status\">{toast}</div></body></html>"
    );
    let res = Res::html(out);
    if say.is_empty() { res } else { res.cookie("say", "", Some(0)) }
}

fn links() -> &'static str {
    static LINKS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LINKS.get_or_init(|| html::links(&html::SHARED))
}

// ------------------------------------------------------------------- pieces

const ICONS: &str = include_str!("web/icons.txt");

/// An icon by its name in `web/icons.txt`. The frame adds the drawings of those
/// a page uses.
pub fn icon(name: &str) -> String {
    format!("<svg class=\"i\" aria-hidden=\"true\"><use href=\"#i-{name}\"/></svg>")
}

/// The drawings of all icons these pieces refer to, each once.
pub fn symbols(parts: &[&str]) -> String {
    let mut names: Vec<&str> = vec![];
    for part in parts {
        for rest in part.split("#i-").skip(1) {
            let name = rest.split(['"', ' ', '&']).next().unwrap_or("");
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let mut out = String::from("<svg hidden>");
    for name in names {
        let drawing = ICONS.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' '));
        if let Some(d) = drawing {
            add!(out, "<symbol id=\"i-{name}\" viewBox=\"0 0 24 24\"><path d=\"{d}\"/></symbol>");
        }
    }
    out + "</svg>"
}

/// A round button with only an icon, that leads to `to`.
pub fn icon_link(to: &str, name: &str, words: &str) -> String {
    let words = esc(words);
    format!(
        "<a class=\"icon\" href=\"{}\" aria-label=\"{words}\" title=\"{words}\">{}</a>",
        esc(to),
        icon(name)
    )
}

/// A button that does something: a form with one button. `class`: "main" is
/// filled, "danger" red, "icon" round with `words` only as its label. `ask`: a
/// question before it happens.
pub fn act(to: &str, class: &str, icon_name: &str, words: &str, ask: &str) -> String {
    let (words, to) = (esc(words), esc(to));
    let ask = if ask.is_empty() { String::new() } else { format!(" data-ask=\"{}\"", esc(ask)) };
    let drawing = if icon_name.is_empty() { String::new() } else { icon(icon_name) };
    let inside = match class {
        "icon" => format!("<button class=\"icon\" aria-label=\"{words}\" title=\"{words}\">{drawing}"),
        _ => format!("<button class=\"{class}\">{drawing}{words}"),
    };
    format!("<form method=\"post\" action=\"{to}\"{ask}>{inside}</button></form>")
}

/// A form's field with its words above.
pub fn field(name: &str, words: &str, value: &str, more: &str) -> String {
    let value = if value.is_empty() { String::new() } else { format!(" value=\"{}\"", esc(value)) };
    // The script that makes it work shows the button.
    let show = match more.contains("\"password\"") {
        true => format!(
            "<button type=\"button\" class=\"icon show\" aria-label=\"Show the password\" title=\"Show the password\" hidden>{}{}</button>",
            icon("visibility"),
            icon("visibility-off")
        ),
        false => String::new(),
    };
    format!("<label><span>{}</span><input name=\"{name}\"{value}{more}>{show}</label>", esc(words))
}

pub fn check(name: &str, words: &str, on: bool) -> String {
    let on = if on { " checked" } else { "" };
    format!(
        "<label class=\"check\"><input type=\"checkbox\" name=\"{name}\"{on}><span>{}</span></label>",
        esc(words)
    )
}

/// Choices in a list: value and words.
pub fn select(name: &str, words: &str, now: &str, all: &[(String, String)]) -> String {
    let mut out = format!("<label><span>{}</span><select name=\"{name}\">", esc(words));
    for (value, words) in all {
        let on = if value == now { " selected" } else { "" };
        add!(out, "<option value=\"{}\"{on}>{}</option>", esc(value), esc(words));
    }
    out + "</select></label>"
}

/// Two to four choices side by side, one of them on: words and address.
pub fn segments(words: &str, all: &[(&str, String, bool)]) -> String {
    let mut out = format!("<nav class=\"segments\" aria-label=\"{}\">", esc(words));
    for (words, to, on) in all {
        let on = if *on { " aria-current=\"true\"" } else { "" };
        add!(out, "<a href=\"{}\"{on}>{}</a>", esc(to), esc(words));
    }
    out + "</nav>"
}

/// A round button that opens a list of links or buttons below it.
pub fn menu(name: &str, words: &str, inside: &str) -> String {
    let words = esc(words);
    format!(
        "<details class=\"menu\"><summary class=\"icon\" role=\"button\" aria-label=\"{words}\" title=\"{words}\">{}</summary><div>{inside}</div></details>",
        icon(name)
    )
}

/// The page's title, which opens a list below it.
pub fn title_menu(words: &str, inside: &str) -> String {
    format!(
        "<details class=\"menu name\"><summary><h1 class=\"line\">{}</h1>{}</summary><div>{inside}</div></details>",
        esc(words),
        icon("expand-more")
    )
}

/// What a page says when it has nothing to show.
pub fn empty(name: &str, words: &str) -> String {
    format!("<div class=\"empty\">{}<p>{}</p></div>", icon(name), esc(words))
}

/// A page's own keys, for the list behind "?".
pub fn keys(all: &[(&str, &str)]) -> String {
    let mut out = String::from("<dl id=\"keys\" hidden>");
    for (key, words) in all {
        add!(out, "<dt>{}</dt><dd>{}</dd>", esc(key), esc(words));
    }
    out + "</dl>"
}

/// Something that went wrong in a form.
pub fn wrong(words: &str) -> String {
    if words.is_empty() {
        String::new()
    } else {
        format!("<p class=\"wrong\" role=\"alert\">{}</p>", esc(words))
    }
}

/// An address on this very site, or the start page.
pub fn local(to: &str) -> &str {
    let odd = to.starts_with("//") || to.contains(['\\', '\r', '\n', '\t']) || to.starts_with("/sign-");
    if to.starts_with('/') && !odd { to } else { "/" }
}

/// Leads whoever is not signed in to the page for that, and back afterwards.
pub fn sign_in_first(req: &Req) -> Res {
    let next = if req.is_post() { "/".into() } else { format!("{}?{}", req.raw, req.query) };
    Res::redirect(format!("/sign-in?next={}", util::encode(next.trim_end_matches('?'))))
}

/// The page for a request that could not be answered.
pub fn failed(me: Option<&Me>, status: u16) -> Res {
    let (name, words) = match status {
        400 => ("close", "That request makes no sense here, or takes too long."),
        403 => ("lock", "This is not open to you."),
        404 => ("travel-explore", "There is nothing here."),
        405 => ("close", "That only works with the button for it."),
        413 => ("close", "That is too large."),
        422 => ("close", "This file is damaged. Download it and try another app."),
        429 => ("lock", "Too many tries. Wait ten minutes."),
        _ => ("close", "Something went wrong. The log says what."),
    };
    let body = empty(name, words) + "<p class=\"middle\"><a class=\"button\" href=\"/\">Start page</a></p>";
    page(me, At::Alone, words, &body).code(status)
}

// --------------------------------------------------------------- signing in

/// "/sign-in", "/sign-out" and "/sign-up".
pub fn doors(req: &mut Req, me: Option<&Me>) -> Result<Res> {
    let app = server();
    match req.path.as_str() {
        "/sign-out" if req.is_post() => app.accounts.leave(req, Res::redirect("/")),
        "/sign-out" => Ok(Res::redirect("/")),
        "/sign-up" => sign_up(req),
        _ if app.accounts.is_new() => first(req),
        _ => sign_in(req, me),
    }
}

/// The app's name and a form in the middle of the window.
fn alone(title: &str, trouble: &str, form: &str) -> Res {
    let body = format!(
        "<h1><img src=\"/icon.svg\" alt=\"\" width=\"40\" height=\"40\">{}</h1>{}{form}",
        esc(title),
        wrong(trouble)
    );
    page(None, At::Alone, title, &body).with("Cache-Control", "no-store")
}

const NAME: &str =
    " autocomplete=\"username\" autocapitalize=\"none\" spellcheck=\"false\" maxlength=\"64\" required";
const OLD_WORD: &str = " type=\"password\" autocomplete=\"current-password\" required";
const NEW_WORD: &str = " type=\"password\" autocomplete=\"new-password\" required";

fn sign_in(req: &mut Req, me: Option<&Me>) -> Result<Res> {
    let app = server();
    let (mut name, mut trouble, mut code) = (String::new(), "", 200);
    let mut next = local(&req.arg("next").unwrap_or_default()).to_string();
    if req.is_post() {
        let form = req.form(64 << 10, None)?;
        (name, next) = (form.get("name").trim().to_string(), local(form.get("next")).to_string());
        match app.accounts.check(req, &name, form.get("password")) {
            Ok(Some(me)) => return app.accounts.enter(req, Res::redirect(next), &me, form.has("stay")),
            Ok(None) => (trouble, code) = ("Wrong name or password.", 401),
            Err(e) if e.downcast_ref::<Status>().is_some_and(|s| s.0 == 429) => {
                (trouble, code) = ("Too many wrong passwords. Wait ten minutes.", 429);
            }
            Err(e) => return Err(e),
        }
    } else if me.is_some() {
        return Ok(Res::redirect(next));
    }
    let (first, second) = if name.is_empty() { (" autofocus", "") } else { ("", " autofocus") };
    let mut body = format!(
        "<form method=\"post\" action=\"/sign-in\"><input type=\"hidden\" name=\"next\" value=\"{}\">",
        esc(&next)
    );
    body += &field("name", "Name", &name, &format!("{NAME}{first}"));
    body += &field("password", "Password", "", &format!("{OLD_WORD}{second}"));
    body += &check("stay", "Stay signed in", true);
    body += "<button class=\"main\">Sign in</button></form>";
    if app.books.settings().registration {
        body += "<p>No account yet? <a href=\"/sign-up\">Make one</a>.</p>";
    }
    Ok(alone("brenReader", trouble, &body).code(code))
}

/// The first administrator of an empty server.
fn first(req: &mut Req) -> Result<Res> {
    let app = server();
    let (mut name, mut trouble) = (String::new(), String::new());
    if req.is_post() {
        let form = req.form(64 << 10, None)?;
        name = form.get("name").trim().to_string();
        if !app.accounts.knows(req, form.get("code"))? {
            trouble = "That is not the code from the log.".into();
        } else {
            match app.settle(&name, "", form.get("password"), true)? {
                Ok(me) => {
                    app.accounts.settled();
                    return app.accounts.enter(req, said("/", "Welcome to brenReader."), &me, true);
                }
                Err(why) => trouble = why,
            }
        }
    }
    let mut body = String::from(
        "<p>This server is new. Make the account that runs it; the code is in the server's log.</p><form method=\"post\">",
    );
    body += &field("code", "Code from the log", "", " autocomplete=\"off\" required autofocus");
    body += &field("name", "Name", &name, NAME);
    body += &field("password", "Password", "", NEW_WORD);
    body += "<button class=\"main\">Start</button></form>";
    Ok(alone("Welcome", &trouble, &body))
}

/// Visitors make their own account, if the owner lets them.
fn sign_up(req: &mut Req) -> Result<Res> {
    let app = server();
    if !app.books.settings().registration || app.accounts.is_new() {
        bail!(Status(404));
    }
    let (mut name, mut mail, mut trouble) = (String::new(), String::new(), String::new());
    if req.is_post() {
        let form = req.form(64 << 10, None)?;
        (name, mail) = (form.get("name").trim().to_string(), form.get("email").trim().to_string());
        let done = match app.books.may_join(&mail)? {
            true => app.settle(&name, &mail, form.get("password"), false)?,
            false => Err("Accounts are not open to this mail address.".into()),
        };
        match done {
            Ok(me) => return app.accounts.enter(req, said("/", "Welcome to brenReader."), &me, true),
            Err(why) => trouble = why,
        }
    }
    let mut body = String::from("<form method=\"post\">");
    body += &field("name", "Name", &name, &format!("{NAME} autofocus"));
    body += &field("email", "Mail address", &mail, " type=\"email\" autocomplete=\"email\" required");
    body += &field("password", "Password", "", NEW_WORD);
    body +=
        "<button class=\"main\">Make account</button></form><p><a href=\"/sign-in\">Sign in instead</a></p>";
    Ok(alone("New account", &trouble, &body))
}

/// The manifest that lets a phone put the web app on its home screen.
pub const MANIFEST: &str = r##"{"name":"brenReader","short_name":"brenReader","start_url":"/","display":"standalone",
"background_color":"#222222","theme_color":"#222222","icons":[{"src":"/icon.svg","sizes":"any","type":"image/svg+xml"}]}"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_are_kept() {
        assert_eq!(Menu::read("").shown().collect::<Vec<_>>(), [0, 1, 2, 3]);
        let kept = r#"["library","-search","feeds","settings"]"#;
        let mut menu = Menu::read(kept);
        assert_eq!(menu.shown().collect::<Vec<_>>(), [1, 0, 3]);
        assert_eq!((menu.write(), menu.start()), (kept.into(), "/library"));
        assert!(menu.change("search", "show") && menu.change("search", "up") && menu.change("feeds", "down"));
        assert!(!menu.change("settings", "hide") && !menu.change("search", "up") && !menu.change("x", "up"));
        assert_eq!(menu.write(), r#"["search","library","settings","feeds"]"#);
        // Settings stay, and what is new or missing comes last.
        let odd = Menu::read(r#"["-settings","library","library","later"]"#);
        assert_eq!(odd.shown().collect::<Vec<_>>(), [3, 1, 0, 2]);
    }

    #[test]
    fn addresses_and_icons() {
        for (from, to) in
            [("/a?b", "/a?b"), ("//x", "/"), ("http://x", "/"), ("/\\x", "/"), ("", "/"), ("/sign-in", "/")]
        {
            assert_eq!(local(from), to, "{from}");
        }
        let page = icon("star") + &icon("star") + &icon("no-such");
        let all = symbols(&[&page]);
        assert_eq!(all.matches("<symbol").count(), 1);
        assert!(ICONS.lines().all(|l| l.split_once(' ').is_some_and(|l| l.1.starts_with('M'))));
    }
}
