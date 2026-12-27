//! What the library knows about people: rights, what they see, and the key that
//! ties a Kobo to an account.

use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use super::people::{self, ADMIN, ROLES, SWITCHES, User};
use super::{Books, Me, Settings, kobo, languages, library};
use crate::html::esc;
use crate::http::{Form, Req, Status};
use crate::web::{act, check, field, select};
use crate::{add, util};

impl Books {
    /// Whether the owner's rules let this mail address have an account.
    pub fn may_join(&self, mail: &str) -> Result<bool> {
        let sql = "SELECT ifnull(sum(allow = 1), 0) > 0 AND ifnull(sum(allow = 0), 0) = 0
                   FROM registration WHERE ? LIKE domain";
        let good = people::mail_address(mail).is_ok_and(|m| !m.is_empty() && !m.contains(','));
        Ok(good && self.db()?.query_row(sql, [mail.trim()], |r| r.get(0))?)
    }

    /// Makes a user for a new account, or says why not.
    pub fn newcomer(&self, name: &str, mail: &str, word: &str, admin: bool) -> Result<Result<i64, String>> {
        let mut user = fresh(&self.settings());
        user.name = name.trim().to_string();
        match people::mail_address(mail) {
            Ok(mail) => user.email = mail,
            Err(why) => return Ok(Err(why)),
        }
        if admin {
            user.role = ROLES.iter().fold(0, |all, r| all | r.0);
        }
        if let Err(why) = self.good(word) {
            return Ok(Err(why));
        }
        let db = self.db()?;
        if let Some(why) = save(&db, &mut user)? {
            return Ok(Err(why));
        }
        db.commit()?;
        Ok(Ok(user.id))
    }

    /// Whether a password is a good one, or why it is not.
    pub fn good(&self, word: &str) -> Result<(), String> {
        people::acceptable(&self.settings(), word)
    }

    /// The user behind an account.
    pub fn user(&self, id: i64) -> Result<Option<User>> {
        people::user(&*self.db()?, id)
    }

    pub fn delete_user(&self, id: i64) -> Result<()> {
        let db = self.db()?;
        for sql in [
            "DELETE FROM book_shelf_link WHERE shelf IN (SELECT id FROM shelf WHERE user_id = ?)",
            "DELETE FROM kobo_bookmark WHERE kobo_reading_state_id IN (SELECT id FROM kobo_reading_state WHERE user_id = ?)",
            "DELETE FROM kobo_statistics WHERE kobo_reading_state_id IN (SELECT id FROM kobo_reading_state WHERE user_id = ?)",
        ] {
            db.execute(sql, [id])?;
        }
        for table in [
            "shelf",
            "shelf_archive",
            "kobo_reading_state",
            "kobo_synced_books",
            "book_read_link",
            "archived_book",
            "bookmark",
            "downloads",
            "remote_auth_token",
        ] {
            db.execute(&format!("DELETE FROM {table} WHERE user_id = ?"), [id])?;
        }
        db.execute("DELETE FROM user WHERE id = ?", [id])?;
        db.commit()?;
        Ok(())
    }

    /// Takes over what a form says about an account and keeps it, or says what
    /// is wrong. `own`: somebody's own profile, which has fewer fields.
    pub fn take(&self, user: &mut User, form: &Form, own: bool) -> Result<Option<String>> {
        let get = |n: &str| form.get(n).trim().to_string();
        match people::mail_address(&get("email")) {
            Ok(mail) => user.email = mail,
            Err(wrong) => return Ok(Some(wrong)),
        }
        user.language = match get("default_language") {
            code if languages::name(&code) != code => code,
            _ => "all".into(),
        };
        for (bit, _) in SWITCHES.iter().filter(|_| form.has("lists")) {
            user.sees = if form.has(&format!("show_{bit}")) { user.sees | *bit } else { user.sees & !*bit };
        }
        if !own {
            if !get("name").is_empty() {
                user.name = get("name");
            }
            let was = user.may(ADMIN);
            for (bit, name, _) in ROLES {
                user.role = if form.has(name) { user.role | bit } else { user.role & !bit };
            }
            if was && !user.may(ADMIN) {
                let all = people::users(&*self.db()?)?;
                if !all.iter().any(|u| u.id != user.id && u.may(ADMIN)) {
                    return Ok(Some("Somebody has to stay administrator.".into()));
                }
            }
            for (name, to) in
                [("denied_tags", &mut user.denied_tags), ("allowed_tags", &mut user.allowed_tags)]
            {
                if form.has(name) {
                    *to = names(form.get(name));
                }
            }
        }
        let db = self.db()?;
        let only = form.has("kobo_only_shelves_sync");
        if only && !user.only_shelves && user.id != 0 {
            kobo::only_shelves(&db, user.id)?;
        }
        user.only_shelves = only;
        if let Some(wrong) = save(&db, user)? {
            return Ok(Some(wrong));
        }
        db.commit()?;
        Ok(None)
    }

    /// The fields about books for an account's form.
    pub fn form(&self, user: &User, own: bool) -> Result<String> {
        let set = self.settings();
        let db = self.db()?;
        let me = Me::nobody(set.clone());
        let mut out = String::new();
        let group = library::Group::of("language").expect("one of the groups");
        let codes = library::rows(&db, "SELECT lang_code FROM languages ORDER BY 1", &me, &[], |r| {
            r.get::<_, String>(0)
        })?;
        let mut spoken = vec![("all".to_string(), "All languages".to_string())];
        spoken.extend(codes.into_iter().map(|c| (c.clone(), group.label(&c))));
        out += &select("default_language", "Show books in", &user.language, &spoken);
        if !own {
            out += "<h3>Rights</h3><div class=\"checks\">";
            for (bit, name, words) in ROLES {
                out += &check(name, words, user.may(bit));
            }
            out += "</div><div class=\"fields\">";
            let many = " data-names=\"tags\" data-many";
            out += &field("allowed_tags", "Only books with one of these tags", &user.allowed_tags, many);
            out += &field("denied_tags", "No books with one of these tags", &user.denied_tags, many);
            out += "</div>";
        }
        out += "<input type=\"hidden\" name=\"lists\" value=\"1\"><details><summary>Lists in the OPDS catalog</summary><div class=\"checks\">";
        for (bit, words) in SWITCHES {
            if !matches!(bit, people::TABLE | people::RANDOM_ROW) {
                out += &check(&format!("show_{bit}"), words, user.sees & bit != 0);
            } else if user.sees & bit != 0 {
                add!(out, "<input type=\"hidden\" name=\"show_{bit}\" value=\"on\">");
            }
        }
        out += "</div></details>";
        if set.kobo {
            let words = "The Kobo gets only books on shelves marked for it";
            out += &check("kobo_only_shelves_sync", words, user.only_shelves);
        }
        Ok(out)
    }

    /// Makes, deletes or refreshes the tie between a Kobo and an account.
    /// Gives what to say.
    pub fn tie(self: &Arc<Self>, id: i64, what: &str) -> Result<&'static str> {
        let me = Me::nobody(self.settings());
        let db = self.db()?;
        people::user(&db, id)?.ok_or(Status(404))?;
        let words = match what {
            "make" => {
                if token(&db, id)?.is_none() {
                    db.execute(
                        "INSERT INTO remote_auth_token (auth_token, user_id, verified, expiration, token_type)
                         VALUES (?, ?, 0, '9999-12-31 23:59:59.999999', 1)",
                        params![util::hex(&util::random::<16>()), id],
                    )?;
                }
                let sql = "SELECT book FROM data WHERE format = 'EPUB' AND book NOT IN
                           (SELECT book FROM data WHERE format = 'KEPUB') ORDER BY book";
                let books = library::rows(&db, sql, &me, &[], |r| r.get(0))?;
                db.commit()?;
                drop(db);
                self.convert(books);
                return Ok("The Kobo has an address now.");
            }
            "drop" => {
                db.execute("DELETE FROM remote_auth_token WHERE user_id = ? AND token_type = 1", [id])?;
                "The Kobo is no longer connected."
            }
            "again" => {
                db.execute("DELETE FROM kobo_synced_books WHERE user_id = ?", [id])?;
                "The Kobo gets all books again at its next sync."
            }
            _ => bail!(Status(404)),
        };
        db.commit()?;
        Ok(words)
    }
}

/// An account as the settings want new ones.
fn fresh(set: &Settings) -> User {
    User {
        role: set.role,
        sees: set.sees,
        language: if set.language.is_empty() { "all".into() } else { set.language.clone() },
        denied_tags: set.denied_tags.clone(),
        allowed_tags: set.allowed_tags.clone(),
        views: serde_json::json!({}),
        ..User::default()
    }
}

/// "a, b,,a" → "a,b", as lists are kept.
pub fn names(text: &str) -> String {
    let mut all: Vec<&str> = vec![];
    for n in text.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !all.contains(&n) {
            all.push(n);
        }
    }
    all.join(",")
}

/// No two may have the same address, but many may have none.
fn mail_of(u: &User) -> Option<&str> {
    Some(u.email.as_str()).filter(|m| !m.is_empty())
}

/// Writes an account, a new one too, or says why not.
fn save(db: &Connection, u: &mut User) -> Result<Option<String>> {
    if u.name.is_empty() || u.name.chars().count() > 64 || u.name.chars().any(char::is_control) {
        return Ok(Some("The account needs a name of at most 64 letters.".into()));
    }
    let (name, mail) = (u.name.to_lowercase(), u.email.to_lowercase());
    for other in people::users(db)?.iter().filter(|o| o.id != u.id) {
        if other.name.to_lowercase() == name {
            return Ok(Some("There is an account of that name already.".into()));
        }
        if !mail.is_empty() && other.email.to_lowercase() == mail {
            return Ok(Some("There is an account with that mail address already.".into()));
        }
    }
    if u.id == 0 {
        db.execute(
            "INSERT INTO user (name, email, view_settings) VALUES (?, ?, '{}')",
            params![u.name, mail_of(u)],
        )?;
        u.id = db.last_insert_rowid();
    }
    db.execute(
        "UPDATE user SET name = ?, email = ?, role = ?, sidebar_view = ?, default_language = ?,
             denied_tags = ?, allowed_tags = ?, kobo_only_shelves_sync = ? WHERE id = ?",
        params![
            u.name,
            mail_of(u),
            u.role,
            u.sees,
            u.language,
            u.denied_tags,
            u.allowed_tags,
            u.only_shelves,
            u.id
        ],
    )?;
    Ok(None)
}

fn token(db: &Connection, user: i64) -> Result<Option<String>> {
    let sql = "SELECT auth_token FROM remote_auth_token WHERE user_id = ? AND token_type = 1";
    Ok(db.query_row(sql, [user], |r| r.get(0)).optional()?)
}

impl Books {
    /// How to connect a Kobo, for a user's own settings.
    pub fn kobo_box(&self, req: &Req, id: i64) -> Result<String> {
        if !self.settings().kobo {
            return Ok(String::new());
        }
        let mut out = String::from("<section class=\"box\" id=\"kobo\"><h2>Kobo</h2>");
        match token(&*self.db()?, id)? {
            None => {
                out += "<p>A Kobo can sync with this library: books, shelves and reading positions.</p>";
                out += &act("/settings/kobo/make", "main", "", "Connect a Kobo", "");
            }
            Some(token) => {
                add!(
                    out,
                    "<p>Connect the Kobo to a computer, open <code>.kobo/Kobo/Kobo eReader.conf</code> on it and write \
                     below <code>[OneStoreServices]</code>:</p><pre>api_endpoint={}/kobo/{}</pre>\
                     <p class=\"dim\">Whoever knows this address can read your books. Keep it to yourself.</p><div class=\"row\">",
                    esc(&req.origin()),
                    esc(&token)
                );
                out += &act("/settings/kobo/again", "", "", "Send all books again", "");
                let ask = "Disconnect the Kobo? It stops syncing until you give it a new address.";
                out += &act("/settings/kobo/drop", "danger", "", "Disconnect", ask);
                out += "</div>";
            }
        }
        Ok(out + "</section>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_names() {
        assert_eq!(names(" Fiction, ,Crime,Fiction ,"), "Fiction,Crime");
        assert_eq!(names(""), "");
    }
}
