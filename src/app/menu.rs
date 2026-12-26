//! Which pages the menu shows, and in what order.

use super::*;

/// The pages in the person's order, and whether each is in the menu.
#[derive(Clone, PartialEq, Debug)]
pub struct Menu(Vec<(usize, bool)>);

const NAMES: [&str; 4] = ["feeds", "library", "search", "settings"];
/// Always there: hidden pages come back from it.
const SETTINGS: usize = 3;

impl Menu {
    pub fn load() -> Menu {
        Menu::read(&db::setting("menu").unwrap_or_default())
    }

    /// Names in their order, hidden ones with a "-" in front.
    fn read(kept: &str) -> Menu {
        let names: Vec<String> = serde_json::from_str(kept).unwrap_or_default();
        let mut all: Vec<(usize, bool)> = vec![];
        for name in &names {
            let bare = name.strip_prefix('-');
            let page = NAMES
                .iter()
                .position(|n| *n == bare.unwrap_or(name.as_str()));
            if let Some(page) = page.filter(|p| all.iter().all(|a| a.0 != *p)) {
                all.push((page, bare.is_none() || page == SETTINGS));
            }
        }
        for page in 0..NAMES.len() {
            if all.iter().all(|a| a.0 != page) {
                all.push((page, true));
            }
        }
        Menu(all)
    }

    fn write(&self) -> String {
        let names = self.0.iter().map(|(page, shown)| {
            let hidden = if *shown { "" } else { "-" };
            format!("{hidden}{}", NAMES[*page])
        });
        serde_json::to_string(&names.collect::<Vec<_>>()).unwrap_or_default()
    }

    pub fn shown(&self) -> Vec<usize> {
        let shown = self.0.iter().filter(|p| p.1);
        shown.map(|p| p.0).collect()
    }
}

impl App {
    /// The order of the menu, in Settings.
    pub(super) fn menu_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let text = "The first one is shown when brenReader starts.";
        c.y += ui.paragraph(c.rest(), text, Style::new(14.0), DIM, 3) + 8.0;
        let mut menu = self.menu.clone();
        let last = menu.0.len() - 1;
        for i in 0..=last {
            let (page, shown) = self.menu.0[i];
            let (icon, label) = PAGES[page];
            let mut place = c.take(48.0);
            let color = if shown { TEXT } else { DIM };
            ui.icon(place.cut_left(24.0), icon, 24.0, color);
            place.cut_left(14.0);
            let (eye, tip) = match shown {
                true => (icons::VISIBILITY, "Hide"),
                false => (icons::VISIBILITY_OFF, "Show"),
            };
            let (hide, down) = (place.cut_right(44.0), place.cut_right(44.0));
            let up = place.cut_right(44.0);
            ui.scoped(NAMES[page], |ui| {
                if page != SETTINGS && ui.icon_tap(hide, eye, tip, color).clicked {
                    menu.0[i].1 = !shown;
                }
                if i < last && ui.icon_button(down, icons::KEYBOARD_ARROW_DOWN, "Down") {
                    menu.0.swap(i, i + 1);
                }
                if i > 0 && ui.icon_button(up, icons::KEYBOARD_ARROW_UP, "Up") {
                    menu.0.swap(i, i - 1);
                }
            });
            ui.label(place, label, Style::new(16.0), color);
        }
        if menu != self.menu {
            save("menu", menu.write());
            self.menu = menu;
            ui.again();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_are_kept() {
        assert_eq!(Menu::read("").shown(), [0, 1, 2, 3]);
        let kept = r#"["library","-search","feeds","settings"]"#;
        let menu = Menu::read(kept);
        assert_eq!(menu.shown(), [1, 0, 3]);
        assert_eq!(menu.write(), kept);
        // Settings stay, and what is new or missing comes last.
        let odd = Menu::read(r#"["-settings","library","library","later"]"#);
        assert_eq!(odd.shown(), [3, 1, 0, 2]);
    }
}
