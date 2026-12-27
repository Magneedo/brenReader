//! For administrators: accounts, settings, numbers, and what runs in the
//! background.

use anyhow::Result;
use rusqlite::Connection;
use rusqlite::types::Value;

use super::library;
use super::pages::size;
use super::people::{ROLES, SWITCHES};
use super::users::names;
use super::{Books, Me, Settings};
use crate::add;
use crate::html::esc;
use crate::http::Form;
use crate::web::{check, field};

impl Books {
    /// The library's settings, and what comes back from their form.
    pub fn rules_form(&self) -> Result<String> {
        settings(&*self.db()?, &Me::nobody(self.settings()))
    }

    pub fn set_rules(&self, form: &Form) -> Result<()> {
        {
            let db = self.db()?;
            store(&db, &Me::nobody(self.settings()), form)?;
            db.commit()?;
        }
        self.rules()
    }

    /// How much there is, and what was done in the background since the start.
    pub fn numbers(&self) -> Result<String> {
        let me = Me::nobody(self.settings());
        let db = self.db()?;
        let mut out = String::from("<section class=\"box\"><h2>Library</h2><dl>");
        for (words, table) in [
            ("Books", "books"),
            ("Authors", "authors"),
            ("Series", "series"),
            ("Tags", "tags"),
            ("Publishers", "publishers"),
        ] {
            let n = library::number(&db, &format!("SELECT count(*) FROM lib.{table}"), &me, &[])?;
            add!(out, "<dt>{words}</dt><dd>{n}</dd>");
        }
        let sql =
            "SELECT format, count(*), ifnull(sum(uncompressed_size), 0) FROM data GROUP BY 1 ORDER BY 2 DESC";
        let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?));
        for (kind, n, bytes) in library::rows(&db, sql, &me, &[], row)? {
            add!(out, "<dt>{}</dt><dd>{n} files, {}</dd>", esc(&kind), size(bytes));
        }
        out += "</dl></section>";
        let jobs = self.jobs(|j| j.clone());
        if !jobs.is_empty() {
            out += "<section class=\"box\"><h2>KEPUBs made since the start</h2><ul class=\"rows\">";
            for j in jobs.iter().rev() {
                let title = if j.title.is_empty() { format!("Book {}", j.book) } else { j.title.clone() };
                let state = if j.end.is_empty() { "waiting" } else { &j.end };
                let id = j.book;
                add!(
                    out,
                    "<li><a class=\"line\" href=\"/library/book/{id}\">{}</a><small>{}</small></li>",
                    esc(&title),
                    esc(state)
                );
            }
            out += "</ul></section>";
        }
        Ok(out)
    }
}

/// The settings that are plain numbers: column, words, least, most.
const NUMBERS: [(&str, &str, i64, i64); 4] = [
    ("config_books_per_page", "Books on a page", 1, 500),
    ("config_random_books", "Random books on the first page", 0, 60),
    ("config_authors_max", "Authors shown in lists (0: all)", 0, 99),
    ("config_password_min_length", "Least length of a password", 1, 40),
];

/// Those that are on or off.
const SWITCH: [(&str, &str, &str); 12] = [
    ("Signing up", "config_public_reg", "Make an account oneself (mail addresses are not checked)"),
    ("Books", "config_uploading", "Add books and files"),
    ("Books", "config_embed_metadata", "Write the library's details into downloaded KEPUBs"),
    ("Books", "config_unicode_filename", "Name folders and files with the letters a to z only"),
    ("Kobo", "config_kobo_sync", "Sync Kobos"),
    ("Kobo", "config_kobo_proxy", "Pass on everything else to the Kobo store"),
    ("Passwords", "config_password_policy", "Ask for good passwords, with"),
    ("Passwords", "config_password_number", "a digit"),
    ("Passwords", "config_password_lower", "a small letter"),
    ("Passwords", "config_password_upper", "a capital letter"),
    ("Passwords", "config_password_character", "a letter"),
    ("Passwords", "config_password_special", "a special character"),
];

fn settings(db: &Connection, me: &Me) -> Result<String> {
    let set = &me.set;
    let on = |name: &str| match name {
        "config_public_reg" => set.registration,
        "config_uploading" => set.uploading,
        "config_embed_metadata" => set.embed,
        "config_unicode_filename" => set.plain_files,
        "config_kobo_sync" => set.kobo,
        "config_kobo_proxy" => set.store,
        "config_password_policy" => set.policy,
        "config_password_number" => set.password_digit,
        "config_password_lower" => set.password_lower,
        "config_password_upper" => set.password_upper,
        "config_password_character" => set.password_letter,
        _ => set.password_special,
    };
    let mut out =
        String::from("<form method=\"post\"><div class=\"box\"><h2>Books</h2><div class=\"fields\">");
    out += &field("config_title", "Name of the OPDS catalog", &set.name, " maxlength=\"100\"");
    for ((name, words, least, most), now) in
        NUMBERS[..3].iter().zip([set.per_page, set.random, set.authors_max as i64])
    {
        out += &field(
            name,
            words,
            &now.to_string(),
            &format!(" type=\"number\" min=\"{least}\" max=\"{most}\""),
        );
    }
    out += &field(
        "articles",
        "Words that do not count at the beginning of a title",
        &set.articles.join(", "),
        "",
    );
    out += &field("config_upload_formats", "File types that may be added", &set.formats.join(", "), "");
    out += &field(
        "config_googlebooks_api_key",
        "Google Books key (optional)",
        &set.google_key,
        " autocomplete=\"off\"",
    );
    out += "</div>";
    let part = |title: &str, out: &mut String| {
        *out += "<div class=\"checks\">";
        for (_, name, words) in SWITCH.iter().filter(|s| s.0 == title) {
            *out += &check(name, words, on(name));
        }
        *out += "</div>";
    };
    part("Books", &mut out);
    out += "</div><div class=\"box\"><h2>Kobo</h2>";
    part("Kobo", &mut out);
    out += "</div><div class=\"box\"><h2>Signing up</h2>";
    part("Signing up", &mut out);
    let domains = |allow: i64| -> Result<String> {
        let all = library::rows(
            db,
            "SELECT domain FROM registration WHERE allow = :a ORDER BY id",
            me,
            &[(":a", &allow)],
            |r| r.get::<_, Option<String>>(0),
        )?;
        let all: Vec<String> =
            all.into_iter().flatten().map(|d| d.replace('%', "*").replace('_', "?")).collect();
        Ok(all.join(", "))
    };
    out += "<div class=\"fields\">";
    out +=
        &field("domains_1", "Mail addresses that may have an account, like *@example.org", &domains(1)?, "");
    out += &field("domains_0", "Mail addresses that may not", &domains(0)?, "");
    out += "</div></div><div class=\"box\"><h2>Passwords</h2>";
    part("Passwords", &mut out);
    let (name, words, least, most) = NUMBERS[3];
    let length = format!(" type=\"number\" min=\"{least}\" max=\"{most}\"");
    out += "<div class=\"fields\">";
    out += &field(name, words, &set.password_length.to_string(), &length);
    out += "</div></div><div class=\"box\"><h2>New accounts</h2><h3>Rights</h3><div class=\"checks\">";
    for (bit, name, words) in ROLES {
        out += &check(name, words, set.role & bit != 0);
    }
    out += "</div><h3>Lists in the OPDS catalog</h3><div class=\"checks\">";
    for (bit, words) in SWITCHES {
        out += &check(&format!("show_{bit}"), words, set.sees & bit != 0);
    }
    out += "</div><div class=\"fields\">";
    let many = " data-names=\"tags\" data-many";
    out += &field("config_allowed_tags", "Only books with one of these tags", &set.allowed_tags, many);
    out += &field("config_denied_tags", "No books with one of these tags", &set.denied_tags, many);
    Ok(out + "</div></div><p><button class=\"main\">Save</button></p></form>")
}

/// Writes the settings of a form.
fn store(db: &Connection, me: &Me, form: &Form) -> Result<()> {
    let get = |n: &str| form.get(n).trim().to_string();
    let mut all: Vec<(&str, Value)> = vec![];
    for (name, _, least, most) in NUMBERS {
        if let Ok(n) = get(name).parse::<i64>() {
            all.push((name, n.clamp(least, most).into()));
        }
    }
    for (_, name, _) in SWITCH {
        all.push((name, form.has(name).into()));
    }
    for name in ["config_title", "config_googlebooks_api_key"] {
        all.push((name, get(name).into()));
    }
    for name in ["config_allowed_tags", "config_denied_tags"] {
        all.push((name, names(&get(name)).into()));
    }
    let formats: Vec<String> = names(&get("config_upload_formats").to_lowercase())
        .split(',')
        .filter(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_string)
        .collect();
    all.push(("config_upload_formats", formats.join(",").into()));
    all.push(("config_title_regex", Settings::rule(&names(&get("articles"))).into()));
    let role: i64 = ROLES.iter().filter(|r| form.has(r.1)).map(|r| r.0).sum();
    all.push(("config_default_role", role.into()));
    let known: i64 = SWITCHES.iter().map(|s| s.0).sum();
    let sees: i64 = SWITCHES.iter().filter(|s| form.has(&format!("show_{}", s.0))).map(|s| s.0).sum();
    all.push(("config_default_show", (me.set.sees & !known | sees).into()));
    for (name, value) in all {
        db.execute(&format!("UPDATE settings SET {name} = ?"), [value])?;
    }
    db.execute("DELETE FROM registration", [])?;
    for allow in [1, 0] {
        for d in names(&get(&format!("domains_{allow}"))).split(',').filter(|d| !d.is_empty()) {
            let d = d.replace('*', "%").replace('?', "_");
            db.execute("INSERT INTO registration (domain, allow) VALUES (?, ?)", (d, allow))?;
        }
    }
    Ok(())
}
