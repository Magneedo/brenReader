//! The settings: one page for everybody, and a few for administrators.

use anyhow::{Result, bail};

use crate::accounts::Me;
use crate::books::people::{ADMIN, PASSWORD, User};
use crate::html::esc;
use crate::http::{Form, Req, Res, Status};
use crate::web::{self, At, act, check, field, icon, icon_link, said, wrong};
use crate::{add, feeds, server, time};

/// The most a form here may send.
const MOST: u64 = 256 << 10;

/// "/settings…"
pub fn serve(req: &mut Req, me: &Me) -> Result<Res> {
    let parts = req.parts();
    let path: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
    let post = req.is_post();
    let admin = || if me.admin { Ok(()) } else { Err(Status(403)) };
    let app = server();
    match path.as_slice() {
        [] => own(req, me),
        ["devices", "new"] if post => {
            let form = req.form(MOST, None)?;
            let label = Some(form.get("label").trim()).filter(|l| !l.is_empty()).unwrap_or("App");
            let token = app.accounts.new_device(me, label)?;
            let body = format!(
                "{}<section class=\"box\"><p>This is the password for “{}”. It is shown only now:</p><pre>{token}</pre>\
                 <p class=\"dim\">Use it with your name, {}, in any app that reads books by OPDS or feeds by the Google Reader interface.</p>\
                 <a class=\"button main\" href=\"/settings#devices\">Done</a></section>",
                title("Password for an app", "/settings#devices"),
                esc(label),
                esc(&me.name)
            );
            Ok(page(me, "Password for an app", &body).with("Cache-Control", "no-store"))
        }
        ["devices", "others"] if post => {
            app.accounts.end_others(Some(req), me, true)?;
            Ok(said("/settings#devices", "Everything else is signed out."))
        }
        ["devices", key, "end"] if post => {
            app.accounts.end(me, key)?;
            Ok(said("/settings#devices", "Signed out."))
        }
        ["kobo", what] if post => Ok(said("/settings#kobo", app.books.tie(me.books, what)?)),
        ["corners", what @ ("rounded" | "square")] if post => {
            app.accounts.remember(me, "square", *what == "square")?;
            Ok(Res::redirect("/settings#look"))
        }
        ["menu", name, what] if post => web::change_menu(me, name, what),
        ["licenses"] => {
            let body = title("Licenses", "/settings#about")
                + &format!(
                    "<pre class=\"wrap\">{}</pre>",
                    esc(&String::from_utf8_lossy(&crate::http::unpacked(crate::packed!("licenses.txt"))))
                );
            Ok(page(me, "Licenses", &body))
        }
        ["accounts"] => {
            admin()?;
            accounts(me)
        }
        ["accounts", id] => {
            admin()?;
            match *id {
                "new" => new_account(req, me),
                id => account(req, me, id.parse().map_err(|_| Status(404))?),
            }
        }
        ["accounts", id, "delete"] if post => {
            admin()?;
            delete(me, id.parse().map_err(|_| Status(404))?)
        }
        ["library"] => {
            admin()?;
            if post {
                app.books.set_rules(&req.form(MOST, None)?)?;
                return Ok(said("/settings/library", "Saved."));
            }
            let body = title("Library", "/settings#server") + &app.books.rules_form()?;
            Ok(page(me, "Library", &body))
        }
        ["numbers"] => {
            admin()?;
            Ok(page(me, "Numbers", &(title("Numbers", "/settings#server") + &app.books.numbers()?)))
        }
        _ => bail!(Status(404)),
    }
}

fn page(me: &Me, title: &str, body: &str) -> Res {
    let files = &crate::books::pages::FILES;
    web::page_with(Some(me), At::Settings, title, &format!("<div class=\"page\">{body}</div>"), "", files)
}

fn title(name: &str, back: &str) -> String {
    format!("<div class=\"title\">{}<h1>{}</h1></div>", icon_link(back, "arrow-back", "Back"), esc(name))
}

/// "2026-01-31"
fn day(at: i64) -> String {
    let now = time::now();
    match (now - at) / 86_400 {
        i64::MIN..=0 => "today".into(),
        1 => "yesterday".into(),
        days @ 2..30 => format!("{days} days ago"),
        _ => time::http(at).get(5..16).unwrap_or("").into(),
    }
}

/// The settings of the account that asks.
fn own(req: &mut Req, me: &Me) -> Result<Res> {
    let app = server();
    let mut user = app.books.user(me.books)?.ok_or(Status(404))?;
    let mut trouble = String::new();
    if req.is_post() {
        let form = req.form(MOST, None)?;
        trouble = keep(req, me, &mut user, &form)?;
        if trouble.is_empty() {
            return Ok(said("/settings", "Saved."));
        }
    }
    let mut out = format!(
        "<section class=\"box\"><h2>Account</h2>{}<div class=\"setting\"><span>Signed in as {}.</span>{}</div><form method=\"post\">",
        wrong(&trouble),
        esc(&me.name),
        act("/sign-out", "", "", "Sign out", "")
    );
    out += &field("email", "Mail address", &user.email, " type=\"email\" multiple autocomplete=\"email\"");
    if user.may(PASSWORD) || user.may(ADMIN) {
        out += "<div class=\"fields\">";
        out += &field(
            "current",
            "Current password, to change it",
            "",
            " type=\"password\" autocomplete=\"current-password\"",
        );
        out += &field("password", "New password", "", " type=\"password\" autocomplete=\"new-password\"");
        out += "</div>";
    }
    out += "<h3>Books</h3>";
    out += &app.books.form(&user, true)?;
    out += "<button class=\"main\">Save</button></form></section>";

    out += "<section class=\"box\" id=\"devices\"><h2>Devices and sign-ins</h2><ul class=\"rows\">";
    for s in app.accounts.sessions(req, me)? {
        let what = match (s.this, s.device) {
            (true, _) => "this browser".to_string(),
            (_, true) => format!("app, last used {}", day(s.seen)),
            _ => format!("last used {}", day(s.seen)),
        };
        add!(
            out,
            "<li title=\"Since {}\"><span class=\"grow\">{} <small>{what}</small></span>",
            day(s.made),
            esc(&s.label)
        );
        if !s.this {
            out += &act(
                &format!("/settings/devices/{}/end", s.key),
                "icon",
                "logout",
                &format!("Sign out {}", s.label),
                "",
            );
        }
        out += "</li>";
    }
    out += "</ul>";
    add!(
        out,
        "<p class=\"dim\">Give each app a password of its own, so that you can take it back here. brenReader's own apps get one by signing in.</p>\
         <form method=\"post\" action=\"/settings/devices/new\" class=\"row\"><label class=\"grow\"><span>App or device</span>\
         <input name=\"label\" maxlength=\"80\" required></label><button>New password</button></form>{}</section>",
        act(
            "/settings/devices/others",
            "",
            "",
            "Sign out everything else",
            "Sign out all other browsers and apps?"
        )
    );

    out += &app.books.kobo_box(req, me.books)?;
    out += &feeds::web::section(me)?;
    let origin = esc(&req.origin()).to_string();
    add!(
        out,
        "<section class=\"box\"><h2>Other apps</h2><dl><dt>Books (OPDS)</dt><dd><code>{origin}/opds</code></dd>\
         <dt>Feeds (Google Reader)</dt><dd><code>{origin}/api/greader.php</code></dd>\
         <dt>Feeds (Fever)</dt><dd><code>{origin}/api/fever.php</code></dd></dl></section>"
    );

    let square = me.look("square") == true;
    let corner = |what: &str, words: &str, on: bool| {
        let on = if on { " aria-pressed=\"true\"" } else { "" };
        format!("<button formaction=\"/settings/corners/{what}\"{on}>{words}</button>")
    };
    add!(
        out,
        "<section class=\"box\" id=\"look\"><h2>Appearance</h2><div class=\"setting\"><span>Corners</span>\
         <form method=\"post\" class=\"segments\">{}{}</form></div>\
         <p class=\"dim\">Theme, font and spacing for reading are in the reader itself, behind its “Reading settings” button.</p></section>",
        corner("rounded", "Rounded", !square),
        corner("square", "Square", square)
    );
    add!(
        out,
        "<section class=\"box\" id=\"menu\"><h2>Menu</h2>\
         <p class=\"dim\">The first one is shown when brenReader starts. It is the same in the apps.</p>{}</section>",
        web::Menu::of(Some(me))?.rows()
    );
    if me.admin {
        out += "<section class=\"box\" id=\"server\"><h2>Server</h2><ul class=\"rows\">";
        for (to, name, words) in [
            ("accounts", "people", "Accounts"),
            ("library", "menu-book", "Library and new accounts"),
            ("numbers", "inbox", "Numbers and background work"),
        ] {
            add!(out, "<li>{}<a href=\"/settings/{to}\">{words}</a></li>", icon(name));
        }
        out += "</ul></section>";
    }
    add!(
        out,
        "<section class=\"box\" id=\"about\"><h2>About</h2><p>brenReader Server {}. Feeds, books, PDFs and comics.</p>\
         <p class=\"dim\">Press ? on any page for its keyboard shortcuts.</p>\
         <div class=\"row\"><a class=\"button\" href=\"/settings/licenses\">Licenses</a>\
         <a class=\"button\" href=\"https://github.com/Magneedo/brenReader\" rel=\"noreferrer\">Source code</a></div></section>",
        env!("CARGO_PKG_VERSION")
    );
    let body = format!("<header class=\"bar top\"><h1>Settings</h1></header><div class=\"page\">{out}</div>");
    let files = &crate::books::pages::FILES;
    Ok(web::page_with(Some(me), At::Settings, "Settings", &body, "", files))
}

/// Takes over the own account's form; gives what is wrong.
fn keep(req: &Req, me: &Me, user: &mut User, form: &Form) -> Result<String> {
    let app = server();
    let new = form.get("password");
    if !new.is_empty() {
        if !user.may(PASSWORD) && !user.may(ADMIN) {
            bail!(Status(403));
        }
        if app.accounts.check(req, &me.name, form.get("current"))?.is_none_or(|m| m.id != me.id) {
            return Ok("The current password is wrong.".into());
        }
        if let Err(why) = app.books.good(new) {
            return Ok(why);
        }
    }
    if let Some(why) = app.books.take(user, form, true)? {
        return Ok(why);
    }
    if !new.is_empty() {
        app.accounts.set_password(me, new)?;
        app.accounts.end_others(Some(req), me, false)?;
    }
    Ok(String::new())
}

// --------------------------------------------------- for administrators

fn accounts(me: &Me) -> Result<Res> {
    let app = server();
    let mut out = format!(
        "<div class=\"title\">{}<h1>Accounts</h1>{}</div><ul class=\"rows\">",
        icon_link("/settings#server", "arrow-back", "Back"),
        icon_link("/settings/accounts/new", "add", "New account")
    );
    for a in app.accounts.all()? {
        add!(
            out,
            "<li><a class=\"line\" href=\"/settings/accounts/{}\">{}</a><small>{}</small></li>",
            a.id,
            esc(&a.name),
            if a.admin { "administrator" } else { "" }
        );
    }
    out += "</ul>";
    Ok(page(me, "Accounts", &out))
}

fn new_account(req: &mut Req, me: &Me) -> Result<Res> {
    let app = server();
    let (mut name, mut mail, mut trouble) = (String::new(), String::new(), String::new());
    if req.is_post() {
        let form = req.form(MOST, None)?;
        (name, mail) = (form.get("name").trim().to_string(), form.get("email").trim().to_string());
        match app.settle(&name, &mail, form.get("password"), form.has("admin"))? {
            Ok(new) => return Ok(said(format!("/settings/accounts/{}", new.id), "The account is ready.")),
            Err(why) => trouble = why,
        }
    }
    let mut out = title("New account", "/settings/accounts")
        + &wrong(&trouble)
        + "<form method=\"post\" class=\"box\">";
    out += &field(
        "name",
        "Name",
        &name,
        " maxlength=\"64\" autocomplete=\"off\" autocapitalize=\"none\" required autofocus",
    );
    out += &field("email", "Mail address (optional)", &mail, " type=\"email\" autocomplete=\"off\"");
    out += &field("password", "Password", "", " type=\"password\" autocomplete=\"new-password\" required");
    out += &check("admin", "Administer everything", false);
    out += "<button class=\"main\">Make account</button></form>";
    Ok(page(me, "New account", &out))
}

/// One account, seen by an administrator.
fn account(req: &mut Req, me: &Me, id: i64) -> Result<Res> {
    let app = server();
    let mut it = app.accounts.get(id)?.ok_or(Status(404))?;
    let mut user = app.books.user(it.books)?.ok_or(Status(404))?;
    let mut trouble = String::new();
    if req.is_post() {
        let form = req.form(MOST, None)?;
        let (name, new) = (form.get("name").trim().to_string(), form.get("password"));
        let others = app.accounts.all()?.iter().any(|a| a.id != id && a.admin);
        let admin = form.has("admin_role");
        trouble = if name.is_empty() || name.chars().count() > 64 || !app.accounts.is_free(&name, id)? {
            "That name does not work: it is empty, too long or taken.".into()
        } else if it.admin && !admin && !others {
            "Somebody has to stay administrator.".into()
        } else if let Some(why) = app.books.good(new).err().filter(|_| !new.is_empty()) {
            why
        } else {
            app.books.take(&mut user, &form, false)?.unwrap_or_default()
        };
        if trouble.is_empty() {
            (it.name, it.admin) = (name, admin);
            app.accounts.save(&it)?;
            if !new.is_empty() {
                app.accounts.set_password(&it, new)?;
                app.accounts.end_others((id == me.id).then_some(&*req), &it, true)?;
            }
            return Ok(said(format!("/settings/accounts/{id}"), "Saved."));
        }
    }
    let mut out =
        title(&it.name, "/settings/accounts") + &wrong(&trouble) + "<form method=\"post\" class=\"box\">";
    out += &field(
        "name",
        "Name",
        &it.name,
        " maxlength=\"64\" autocomplete=\"off\" autocapitalize=\"none\" required",
    );
    out += &field("email", "Mail address", &user.email, " type=\"email\" multiple autocomplete=\"off\"");
    out += &field("password", "New password", "", " type=\"password\" autocomplete=\"new-password\"");
    out += &app.books.form(&user, false)?;
    out += "<button class=\"main\">Save</button></form>";
    if id != me.id {
        let ask = format!("Delete {} with all shelves, reading positions and feeds?", it.name);
        out += &act(&format!("/settings/accounts/{id}/delete"), "danger", "delete", "Delete account", &ask);
    }
    Ok(page(me, &it.name, &out))
}

fn delete(me: &Me, id: i64) -> Result<Res> {
    let app = server();
    let it = app.accounts.get(id)?.filter(|a| a.id != me.id).ok_or(Status(403))?;
    feeds::web::remove(&it.feeds)?;
    app.books.delete_user(it.books)?;
    app.accounts.remove(id)?;
    Ok(said("/settings/accounts", &format!("The account {} is gone.", it.name)))
}
