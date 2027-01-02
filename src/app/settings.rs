//! The Settings page.

use std::path::Path;

use super::feeds::{dialog_id, host};
use super::prefs::What;
use super::*;
use crate::{library as core, opds};

#[derive(Default)]
pub struct Page {
    loaded: bool,
    /// User and address of the feed server.
    account: Option<(String, String)>,
    url: Field,
    user: Field,
    password: Field,
    export: String,
    syncing: bool,
    server: SignIn,
    /// The licenses of everything built in, while they are shown.
    licenses: Option<Vec<String>>,
}

/// Address, name and password for a brenReader Server.
#[derive(Default)]
struct SignIn {
    url: Field,
    name: Field,
    password: Field,
    busy: bool,
    error: String,
}

impl Page {
    /// The account can change on the Feeds page, so it is read again every
    /// time. Book server fields stay as typed.
    pub fn load_account(&mut self) {
        let get = |key| db::setting(key).unwrap_or_default();
        self.account = db::setting("feeds_auth").map(|_| (get("feeds_user"), get("feeds_url")));
        if !std::mem::replace(&mut self.loaded, true) {
            self.url.set(&get("opds_url"));
            self.user.set(&get("opds_user"));
            self.password.set(&get("opds_password"));
            self.export = get("export_dir");
        }
    }
}

impl Page {
    /// Fills in who was signed in, for the password to be typed once more.
    pub fn sign_in_again(&mut self) {
        if let Some((user, url)) = crate::sync::account() {
            self.server.url.set(&url);
            self.server.name.set(&user);
        }
    }
}

const BODY: Style = Style::new(14.0);

/// A label with its controls beside it, or below when there is no room.
/// Returns where the controls go.
fn setting(ui: &mut Ui, c: &mut Column, label: &str, more: &str, width: f32) -> Rect {
    let beside = c.r.w >= 440.0;
    let mut r = c.rest();
    if beside {
        r.w -= width + 12.0;
    }
    let from = c.y;
    if beside && more.is_empty() && ui.fonts.width(BODY, label) <= r.w {
        r = c.take(40.0);
        ui.label(r, label, BODY, TEXT);
        return rect(r.right() - width, r.y, width, r.h);
    }
    let mut h = ui.paragraph(r, label, BODY, TEXT, 3);
    if !more.is_empty() {
        r.y += h;
        h += ui.paragraph(r, more, Style::new(12.0), DIM, 2);
    }
    if beside {
        let height = h.max(40.0);
        c.y += height;
        return rect(
            c.r.right() - width,
            from + (height - 40.0) / 2.0,
            width,
            40.0,
        );
    }
    c.y += h + 8.0;
    let mut place = c.take(40.0);
    place.w = width.min(place.w);
    place
}

impl App {
    pub(super) fn settings_page(&mut self, ui: &mut Ui, mut r: Rect) {
        page_title(ui, r.cut_top(BAR).inset(16.0, 4.0), "Settings", false);
        ui.line(r.cut_top(1.0));
        ui.scroll_free(ui.id("settings"), r, |ui, r| {
            let mut c = Column::new(middle(r, 640.0).inset(16.0, 0.0));
            c.y += 16.0;
            self.section(ui, &mut c, "brenReader Server", Self::sync_section);
            if self.sync.account.is_none() {
                self.section(ui, &mut c, "Feeds", Self::feeds_section);
                self.section(ui, &mut c, "Book server", Self::server_section);
            }
            self.section(ui, &mut c, "Appearance", Self::appearance_section);
            self.section(ui, &mut c, "Menu", Self::menu_section);
            if !ui.phone && !PAPER {
                self.section(ui, &mut c, "Highlights", Self::export_section);
            }
            #[cfg(feature = "kobo")]
            self.section(ui, &mut c, "Kobo", Self::leave_section);
            self.section(ui, &mut c, "About", Self::about_section);
            c.height()
        });
        self.licenses(ui);
    }

    fn section(
        &mut self,
        ui: &mut Ui,
        c: &mut Column,
        title: &str,
        body: fn(&mut App, &mut Ui, &mut Column),
    ) {
        let from = c.y;
        let height = ui.id(("height", title));
        let known = ui.known_height(height, 100.0);
        ui.fill(rect(c.r.x, from, c.r.w, known), 12.0, CARD);
        let under = std::mem::replace(&mut ui.surface, CARD);
        let mut inner = Column {
            r: c.r.inset(18.0, 0.0),
            y: c.y + 18.0,
        };
        let style = Style::new(16.0).bold();
        inner.y += ui.paragraph(inner.rest(), title, style, TEXT, 1) + 12.0;
        ui.scoped(title, |ui| body(self, ui, &mut inner));
        c.y = inner.y + 18.0;
        ui.surface = under;
        ui.set_height(height, c.y - from);
        ui.edge(rect(c.r.x, from, c.r.w, c.y - from), 12.0, false);
        c.y += 16.0;
    }

    fn sync_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let Some((user, url)) = &self.sync.account else {
            let text = "Feeds, books, reading places, highlights and favorites in one, the same on every device. Your password is not kept.";
            c.y += ui.paragraph(c.rest(), text, BODY, DIM, 5) + 18.0;
            return self.server_form(ui, c);
        };
        let when = db::setting("synced").and_then(|s| s.parse().ok());
        let text = format!(
            "Signed in as {user} at {}. {}",
            host(url),
            match (&self.sync.error, when) {
                _ if self.sync.refused =>
                    "The server does not know this device any more. Changes are kept: sign in again to send them.".into(),
                (Some(e), _) => format!("Not synced: {e}. Changes are kept and sent later."),
                (None, Some(when)) => match super::feeds::ago(when) {
                    now if now == "0m" => "Synced just now.".into(),
                    ago => format!("Last synced: {ago}."),
                },
                _ => String::new(),
            }
        );
        c.y += ui.paragraph(c.rest(), &text, BODY, TEXT, 5) + 12.0;
        if self.sync.refused {
            c.y += 6.0;
            self.server_form(ui, c);
            c.y += 12.0;
        }
        let mut wrap = Wrap::new(c.rest(), 40.0);
        match wrap.buttons(ui, &["Sync now", "Sign out"], Kind_::Outlined) {
            Some(0) => {
                self.sync_in(0.0);
                self.feeds.sync();
                self.sync_library(false);
                ui.again();
            }
            Some(_) => {
                let text = "Sign out? Feeds are removed from this device. Books, places, highlights and notes stay.";
                ui.ask(dialog_id("leave"), text, "Sign out");
            }
            None => {}
        }
        if ui.chosen(dialog_id("leave")).is_some() {
            action(crate::sync::sign_out, |app, result| {
                if let Err(e) = result {
                    app.say(e);
                }
                app.account_changed();
            });
        }
        c.y = wrap.bottom();
    }

    pub(super) fn server_form(&mut self, ui: &mut Ui, c: &mut Column) {
        let form = &mut self.settings.server;
        let look = FieldLook::default();
        let address = FieldLook {
            label: "Server address",
            address: true,
            ..look
        };
        ui.field(ui.id("url"), c.take(52.0), &mut form.url, address);
        c.y += 14.0;
        let mut row = c.take(52.0);
        let left = row.cut_left((row.w - 12.0) / 2.0);
        row.cut_left(12.0);
        let name = FieldLook {
            label: "Name",
            address: true,
            ..look
        };
        ui.field(ui.id("user"), left, &mut form.name, name);
        let password = FieldLook {
            label: "Password",
            secret: true,
            ..look
        };
        let typed = ui.field(ui.id("password"), row, &mut form.password, password);
        c.y += 14.0;
        if !form.error.is_empty() {
            c.y += ui.paragraph(c.rest(), &form.error, BODY, URGENT, 5) + 12.0;
        }
        let label = if form.busy {
            "Signing in…"
        } else {
            "Sign in"
        };
        let width = ui.button_width(None, label);
        let mut place = c.take(40.0);
        place.w = width;
        let clicked = ui.button_if(place, Kind_::Filled, None, label, !form.busy);
        if (clicked || typed == Some(Typed::Submitted)) && !form.busy {
            form.busy = true;
            form.error.clear();
            let (url, name) = (form.url.text.clone(), form.name.text.trim().to_string());
            let password = std::mem::take(&mut form.password).text;
            action(
                move || crate::sync::sign_in(&url, &name, &password),
                |app, result| {
                    let form = &mut app.settings.server;
                    form.busy = false;
                    match result {
                        Ok(text) => {
                            *form = SignIn::default();
                            app.say(text);
                            app.account_changed();
                        }
                        Err(e) => form.error = format!("{e:#}"),
                    }
                },
            );
            ui.again();
        }
    }

    /// Shows what a sign-in or sign-out left.
    fn account_changed(&mut self) {
        self.sync.account = crate::sync::account();
        (self.sync.error, self.sync.refused) = (None, false);
        self.sync_in(0.0);
        self.settings.loaded = false;
        self.settings.load_account();
        self.feeds = super::feeds::Page::new();
        self.search = super::search::Page::default();
        self.library.load();
    }

    fn feeds_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let Some((user, url)) = &self.settings.account else {
            c.y += self.sign_in_form(ui, c.rest());
            return;
        };
        let text = format!("Signed in as {user} at {}.", host(url));
        c.y += ui.paragraph(c.rest(), &text, BODY, TEXT, 3) + 12.0;
        let mut wrap = Wrap::new(c.rest(), 40.0);
        if wrap.buttons(ui, &["Sign out"], Kind_::Outlined).is_some() {
            let text = "Sign out of the feed server? Cached articles, full-text preferences and unsent changes are removed. Highlights and notes are kept for export.";
            ui.ask(dialog_id("sign out"), text, "Sign out");
        }
        if ui.chosen(dialog_id("sign out")).is_some() {
            action(crate::feeds::logout, |app, result| {
                if let Err(e) = result {
                    return app.say(e);
                }
                app.settings.load_account();
                app.feeds = super::feeds::Page::new();
                app.search = super::search::Page::default();
            });
        }
        c.y = wrap.bottom();
    }

    fn server_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let text = "The address of an OPDS catalog.";
        c.y += ui.paragraph(c.rest(), text, BODY, DIM, 3) + 18.0;
        let page = &mut self.settings;
        let look = FieldLook::default();
        let address = FieldLook {
            label: "Server address",
            address: true,
            ..look
        };
        let mut typed = ui.field(ui.id("url"), c.take(52.0), &mut page.url, address);
        c.y += 14.0;
        let mut row = c.take(52.0);
        let left = row.cut_left((row.w - 12.0) / 2.0);
        row.cut_left(12.0);
        let user = FieldLook {
            label: "User name (if needed)",
            address: true,
            ..look
        };
        typed = ui
            .field(ui.id("user"), left, &mut page.user, user)
            .or(typed);
        let password = FieldLook {
            label: "Password",
            secret: true,
            ..look
        };
        typed = ui
            .field(ui.id("password"), row, &mut page.password, password)
            .or(typed);
        c.y += 14.0;
        let label = if page.syncing {
            "Syncing…"
        } else {
            "Save and sync"
        };
        let width = ui.button_width(None, label);
        let mut place = c.take(40.0);
        place.w = width;
        let clicked = ui.button_if(place, Kind_::Filled, None, label, !page.syncing);
        if (clicked || typed == Some(Typed::Submitted)) && !page.syncing {
            page.syncing = true;
            let values = [
                ("opds_url", page.url.text.trim().to_string()),
                ("opds_user", page.user.text.trim().to_string()),
                ("opds_password", page.password.text.clone()),
            ];
            let work = move || opds::save_and_sync(&values);
            action(work, |app, result| {
                app.settings.syncing = false;
                match result {
                    Ok(_) => app.say(super::library::synced(result)),
                    Err(e) => app.say(format!("Could not read the catalog: {e}")),
                }
                app.library.load();
            });
            ui.again();
        }
    }

    fn appearance_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let keys = if ui.phone || PAPER {
            ""
        } else {
            "Ctrl+=  Ctrl+-  Ctrl+0"
        };
        let place = setting(ui, c, "UI scale", keys, 96.0);
        let id = ui.id("zoom");
        if ui.button(place, Kind_::Outlined, None, &format!("{}%", self.zoom)) {
            let items = ZOOMS.iter().enumerate().map(|(value, z)| MenuItem {
                icon: '\0',
                label: format!("{z}%"),
                value,
            });
            let on = ZOOMS.iter().position(|z| *z == self.zoom);
            ui.menu(id, place, items.collect(), on);
        }
        if let Some(i) = ui.chosen(id) {
            self.set_zoom(ui, ZOOMS[i]);
        }
        c.y += 12.0;
        let place = setting(ui, c, "Corners", "", 196.0);
        let options = [('\0', "Rounded"), ('\0', "Square")];
        if let Some(i) = ui.segments(place, &options, ui.square as usize) {
            ui.square = i == 1;
            save("square", if ui.square { "1" } else { "0" });
            ui.again();
        }
        c.y += 12.0;
        let label = "Reading: theme, font, spacing and layout";
        c.y += ui.paragraph(c.rest(), label, BODY, TEXT, 3) + 8.0;
        let mut wrap = Wrap::new(c.rest(), 40.0);
        let kinds = ["Books", "Articles", "PDF and comics"];
        if let Some(i) = wrap.buttons(ui, &kinds, Kind_::Outlined) {
            self.reading_settings([What::Books, What::Articles(None), What::Pages][i].clone());
        }
        c.y = wrap.bottom();
    }

    fn export_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let dir = self.settings.export.clone();
        let text = match dir.is_empty() {
            true => "Choose a folder to keep one Markdown note per book with its highlights, notes and bookmarks. The notes are rewritten whenever a highlight changes.".to_string(),
            false => format!("Highlights are written to {dir}."),
        };
        c.y += ui.paragraph(c.rest(), &text, BODY, DIM, 9) + 12.0;
        let mut wrap = Wrap::new(c.rest(), 40.0);
        let label = if dir.is_empty() {
            "Choose folder"
        } else {
            "Change folder"
        };
        if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
            self.pick_export();
            ui.again();
        }
        if !dir.is_empty() {
            match wrap.buttons(ui, &["Export now", "Stop exporting"], Kind_::Outlined) {
                Some(0) => self.export(&dir),
                Some(_) => {
                    self.settings.export.clear();
                    save("export_dir", "");
                    ui.again();
                }
                None => {}
            }
        }
        c.y = wrap.bottom();
    }

    pub(super) fn set_export(&mut self, dir: &Path) {
        self.settings.export = dir.to_string_lossy().into_owned();
        save("export_dir", &*self.settings.export);
        self.export(&self.settings.export.clone());
    }

    fn export(&mut self, dir: &str) {
        let to = dir.to_string();
        action(
            move || (core::export(Path::new(&to)), to),
            |app, (result, dir)| match result {
                Ok(count) => app.say(format!("{count} notes written to {dir}")),
                Err(e) => app.say(format!("Export failed: {e}")),
            },
        );
    }

    fn about_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let text = format!(
            "{NAME} {}. Feeds, books, PDFs and comics.",
            env!("CARGO_PKG_VERSION")
        );
        c.y += ui.paragraph(c.rest(), &text, BODY, TEXT, 3) + 4.0;
        if !ui.phone && !PAPER {
            let text = "Press ? on any page for its keyboard shortcuts.";
            c.y += ui.paragraph(c.rest(), text, BODY, DIM, 3);
        }
        c.y += 12.0;
        let mut wrap = Wrap::new(c.rest(), 40.0);
        if wrap.buttons(ui, &["Licenses"], Kind_::Outlined).is_some() {
            self.settings.licenses = Some(licenses());
            ui.again();
        }
        c.y = wrap.bottom();
    }

    fn licenses(&mut self, ui: &mut Ui) {
        let Some(texts) = self.settings.licenses.take() else {
            return;
        };
        let mut close = false;
        close |= ui.tall_sheet(dialog_id("licenses"), 760.0, 900.0, |ui, r| {
            let mut r = r.inset(20.0, 16.0);
            let mut head = r.cut_top(44.0);
            close = ui.icon_button(head.cut_right(40.0), icons::CLOSE, "Close");
            ui.label(head, "Licenses", Style::new(22.0), TEXT);
            ui.scroll_free(ui.id("texts"), r, |ui, r| {
                let mut c = Column::new(r);
                for text in &texts {
                    c.y += ui.paragraph(c.rest(), text, Style::new(12.0), DIM, usize::MAX) + 12.0;
                }
                c.height()
            });
        });
        if close {
            ui.again();
        } else {
            self.settings.licenses = Some(texts);
        }
    }
}

/// The text shipped next to the program.
fn licenses() -> Vec<String> {
    let program = std::env::current_exe().and_then(|p| p.canonicalize());
    let file = program.map(|p| p.with_file_name("licenses.txt"));
    let text = file.and_then(std::fs::read_to_string);
    let text =
        text.unwrap_or_else(|_| "brenReader is free software under the AGPL 3.0 or later.".into());
    text.split("\n\n").map(str::to_string).collect()
}
