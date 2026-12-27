//! A choice of articles: which ones, in which order, and what that is called.

use anyhow::{Result, bail};

use super::conf::Val;
use super::query::{Query, Reader};
use super::store::{self, Category, Feed, Label, Of, Pick};
use super::{Args, Site};
use crate::http::Status;
use crate::time;

pub struct View {
    pub of: Of,
    /// The name as it is stored; empty for the usual view.
    pub name: String,
    pub unread: i64,
    pub state: i64,
    pub search: String,
    pub query: Query,
    pub sort: String,
    pub up: bool,
    pub then: (String, bool),
    pub count: i64,
    pub skip: i64,
    /// The first article wanted, and the limits of their numbers.
    pub from: i64,
    pub min: i64,
    pub max: i64,
}

/// Orders that an address may ask for.
pub const SORTS: [&str; 10] =
    ["id", "date", "lastModified", "lastUserModified", "title", "link", "length", "f.name", "c.name", "rand"];

impl Of {
    /// "a", "s", "c_4"…
    pub fn parse(code: &str) -> Option<Of> {
        let (kind, id) = code.split_once('_').unwrap_or((code, ""));
        Some(match (kind, id.parse().ok()) {
            ("a", _) => Of::Main,
            ("A", _) => Of::All,
            ("Z", _) => Of::Every,
            ("i", _) => Of::Important,
            ("s", _) => Of::Star,
            ("T", _) => Of::AnyLabel,
            ("c", Some(id)) => Of::Category(id),
            ("f", Some(id)) => Of::Feed(id),
            ("t", Some(id)) => Of::Label(id),
            _ => return None,
        })
    }

    pub fn code(&self) -> String {
        match self {
            Of::Category(id) => format!("c_{id}"),
            Of::Feed(id) => format!("f_{id}"),
            Of::Label(id) => format!("t_{id}"),
            Of::All => "A".into(),
            Of::Every | Of::Shown => "Z".into(),
            Of::Important => "i".into(),
            Of::Star => "s".into(),
            Of::AnyLabel => "T".into(),
            Of::Main | Of::Kept => "a".into(),
        }
    }
}

pub fn find(tree: &[Category], id: i64) -> Option<(&Category, &Feed)> {
    tree.iter().find_map(|c| Some((c, c.feeds.iter().find(|f| f.id == id)?)))
}

/// Unread articles of the feeds that show up at least there.
pub fn unread(tree: &[Category], least: i64) -> i64 {
    tree.iter().flat_map(|c| &c.feeds).filter(|f| f.priority >= least).map(|f| f.unread).sum()
}

/// Reads a search in the language of the search field.
pub fn search(site: &Site, text: &str, saved: bool) -> Result<Query> {
    let limit = |name: &str| site.system.get("limits").get(name).int().unwrap_or(0).max(1) as usize;
    let reader = Reader {
        zone: &site.zone,
        now: time::now(),
        saved: saved.then(|| site.conf.get("queries")),
        longest: limit("max_search_length"),
        // Deeper ones could fill the stack.
        deepest: limit("max_search_parentheses_depth").min(100),
    };
    reader.read(text)
}

impl View {
    /// What an address asks for, completed by the settings.
    pub fn of(site: &Site, args: &Args, tree: &[Category], labels: &[Label]) -> Result<View> {
        let conf = &site.conf;
        let get = args.get("get");
        let Some(of) = Of::parse(if get.is_empty() { "a" } else { get }) else { bail!(Status(404)) };
        let main = unread(tree, store::MAIN);
        let mut usual = &Val::Null;
        let (name, unread) = match of {
            Of::Category(id) => {
                let Some(c) = tree.iter().find(|c| c.id == id) else { bail!(Status(404)) };
                usual = &c.attrs;
                (c.name.clone(), unread(std::slice::from_ref(c), store::ALONE))
            }
            Of::Feed(id) => {
                let Some((_, f)) = find(tree, id) else { bail!(Status(404)) };
                usual = &f.attrs;
                (f.title().to_string(), f.unread)
            }
            Of::Label(id) => {
                let Some(l) = labels.iter().find(|l| l.id == id) else { bail!(Status(404)) };
                (l.name.clone(), l.unread)
            }
            Of::AnyLabel => ("Labels".into(), labels.iter().map(|l| l.unread).sum()),
            Of::Star => ("Starred".into(), main),
            Of::Important => ("Important".into(), unread(tree, store::IMPORTANT)),
            Of::Every => ("All, hidden ones too".into(), main),
            _ => (String::new(), main),
        };
        let text = |name: &str| conf.get(name).str();
        let (chosen, both) = (!args.get("state").is_empty(), store::READ | store::UNREAD);
        let marked = matches!(of, Of::Star | Of::AnyLabel | Of::Label(_));
        let state = match args.int("state") {
            0 => conf.get("default_state").int().unwrap_or(store::UNREAD),
            state => state,
        };
        let state = match text("default_view") {
            _ if chosen => state,
            _ if conf.get("show_fav_unread").yes() && marked => both,
            "all" => both,
            "unread_or_favorite" => store::OR_UNREAD | store::OR_STAR,
            "adaptive" if unread <= 0 => both,
            _ => state,
        };
        let state = if of == Of::Star { state | store::STAR } else { state };

        // The feed's or the category's own order, or else the usual one.
        let pick = |wanted: &'static str, own: &str, all: &str| {
            let own = usual.get(own).str();
            let all = if own.is_empty() { all } else { own };
            let wanted = args.get(wanted);
            (
                if wanted.is_empty() { all.to_string() } else { wanted.to_string() },
                wanted.is_empty() || wanted == all,
            )
        };
        // Accounts from before 0.4.0 have "id" written down, which nobody chose.
        let by = Some(text("sort")).filter(|by| *by != "id").unwrap_or("date");
        let (sort, _) = pick("sort", "defaultSort", by);
        let sort = if SORTS.contains(&&*sort) { sort } else { "date".into() };
        let (order, as_usual) = pick("order", "defaultOrder", text("sort_order"));
        let then_up = (text("secondary_sort_order") == "ASC") == as_usual;

        let most = conf.get("max_posts_per_rss").int().unwrap_or(400);
        let page = conf.get("posts_per_page").int().unwrap_or(20).max(1);
        let count = if args.int("nb") > 0 { args.int("nb") } else { page };
        let hours = args.int("hours");
        let search = args.get("search").to_string();
        Ok(View {
            of,
            name,
            unread,
            state,
            query: self::search(site, &search, true)?,
            search,
            sort,
            up: order == "ASC",
            then: (text("secondary_sort").to_string(), then_up),
            count: count.min(most.max(page)),
            skip: args.int("offset").max(0),
            from: args.int("cid").max(0),
            min: if hours > 0 { (time::now() - hours.min(1 << 30) * 3600).max(1) * 1_000_000 } else { 0 },
            max: args.int("idMax").max(0),
        })
    }

    pub fn pick(&self) -> Pick<'_> {
        Pick {
            of: self.of,
            state: self.state,
            query: Some(&self.query),
            sort: (&self.sort, self.up),
            then: (&self.then.0, self.then.1),
            from: self.from,
            min: self.min,
            max: self.max,
            limit: self.count,
            skip: self.skip,
            since: 0,
        }
    }
}
