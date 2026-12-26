//! How reading looks, and the sheet to change it.

use serde::{Deserialize, Serialize};

use super::feeds::dialog_id;
use super::*;

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    theme: String,
    font: String,
    pub size: f32,
    pub line_height: f32,
    pub margin: f32,
    pub justify: bool,
    /// Books turn pages; off means one scrolling column per chapter.
    pub paged: bool,
    /// Articles turn pages, too.
    pub article_pages: bool,
    /// Fixed pages: "page" shows the whole page, "width" fills the width.
    fit: String,
    /// 0 single page, 1 two-page spread, 2 continuous scroll.
    pub layout: usize,
    /// Draw PDF pages in the reading theme's colors.
    pub recolor: bool,
    /// The color new highlights get.
    pub highlight: String,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            theme: THEMES[0].0.into(),
            font: "Serif".into(),
            size: 18.0,
            line_height: 1.5,
            margin: 24.0,
            justify: true,
            paged: true,
            article_pages: PAPER,
            fit: "page".into(),
            layout: 0,
            recolor: false,
            highlight: "blue".into(),
        }
    }
}

/// Name, paper, ink and dimmed ink.
const PAPERS: [(&str, &str, [u32; 3]); 2] = [
    ("light", "Light", [BACK, TEXT, DIM]),
    ("dark", "Dark", [TEXT, BACK, LINE]),
];

const THEMES: &[(&str, &str, [u32; 3])] = if PAPER { &PAPERS } else { &SCREENS };

const SCREENS: [(&str, &str, [u32; 3]); 4] = [
    ("dark", "Dark", [BACK, TEXT, DIM]),
    // For OLED screens at night: true black, softer text.
    ("black", "Black", [0xff000000, DIM, 0xff888888]),
    ("light", "Light", [TEXT, BACK, 0xff555555]),
    ("sepia", "Sepia", [0xfff4ecd8, 0xff5b4636, 0xff8a7560]),
];

pub const HIGHLIGHTS: [(&str, u32); 4] = [
    ("blue", if PAPER { 0xff5599dd } else { ACCENT }),
    ("yellow", 0xffe8b100),
    ("green", 0xff2e9e44),
    ("pink", 0xffd9367a),
];

const FONTS: [&str; 3] = ["Serif", "Sans", "Mono"];

impl Prefs {
    pub fn load() -> Prefs {
        let stored = db::setting("reader").unwrap_or_default();
        let mut prefs: Prefs = serde_json::from_str(&stored).unwrap_or_default();
        prefs.layout = prefs.layout.min(2);
        prefs.size = prefs.size.clamp(12.0, 36.0);
        prefs.line_height = prefs.line_height.clamp(1.0, 2.2);
        prefs.margin = prefs.margin.clamp(8.0, 96.0);
        prefs
    }

    pub fn save(&self) {
        save("reader", serde_json::to_string(self).unwrap_or_default());
    }

    fn colors(&self) -> [u32; 3] {
        let known = THEMES.iter().find(|t| t.0 == self.theme);
        known.unwrap_or(&THEMES[0]).2
    }
    pub fn paper(&self) -> u32 {
        self.colors()[0]
    }
    pub fn ink(&self) -> u32 {
        self.colors()[1]
    }
    pub fn dim(&self) -> u32 {
        self.colors()[2]
    }
    /// Lines drawn on the paper: rules, quote bars.
    pub fn line(&self) -> u32 {
        blend(self.paper(), self.ink(), 0.25)
    }
    pub fn is_light(&self) -> bool {
        self.paper() >> 8 & 255 > 0x80
    }

    pub fn fits_page(&self) -> bool {
        self.fit != "width"
    }
    pub fn set_fit(&mut self, page: bool) {
        self.fit = if page { "page" } else { "width" }.into();
    }

    /// The family to lay text out in.
    pub fn family(&self, ui: &mut Ui) -> u8 {
        match self.font.as_str() {
            "Serif" => SERIF,
            "Sans" => SANS,
            "Mono" => MONO,
            other => {
                ui.fonts.choose(other);
                CHOSEN
            }
        }
    }
}

/// What the settings are for.
#[derive(Clone, PartialEq)]
pub enum What {
    Books,
    /// The feed of the one that is open, and whether it loads the full text.
    Articles(Option<(String, bool)>),
    /// PDF files and comics.
    Pages,
}

/// What the settings sheet shows.
pub struct Sheet {
    what: What,
    /// The fonts to pick from, while they are listed.
    fonts: Option<Vec<String>>,
}

impl App {
    pub fn reading_settings(&mut self, what: What) {
        self.reading = Some(Sheet { what, fonts: None });
    }

    pub(super) fn reading_sheet(&mut self, ui: &mut Ui) {
        let Some(mut sheet) = self.reading.take() else {
            return;
        };
        let before = self.prefs.clone();
        let prefs = &mut self.prefs;
        let (mut pick, mut full) = (false, None);
        let closed = ui.sheet(dialog_id("reading"), 560.0, |ui, r| {
            let mut c = Column::new(r);
            let on = THEMES.iter().position(|t| t.0 == prefs.theme);
            let themes: Vec<&str> = THEMES.iter().map(|t| t.1).collect();
            if let Some(i) = choose(ui, &mut c, "Theme", &themes, on.unwrap_or(0)) {
                prefs.theme = THEMES[i].0.into();
            }
            if sheet.what != What::Pages {
                let family = Style {
                    family: prefs.family(ui),
                    ..Style::new(15.0)
                };
                let mut place = c.take(52.0);
                ui.label(place.cut_left(110.0), "Font", Style::new(14.0), TEXT);
                place = place.inset(0.0, 6.0);
                place.w = (ui.fonts.width(family, &prefs.font) + 48.0).min(place.w);
                let tap = ui.tap(ui.id("font"), place);
                if tap.over {
                    ui.fill(place, 20.0, PRESSED);
                }
                let edge = if tap.focused { ACCENT } else { LINE };
                ui.border(place, 20.0, edge, BORDER);
                ui.label_at(
                    place.inset(12.0, 0.0),
                    &prefs.font,
                    family,
                    TEXT,
                    Align::Center,
                );
                pick = tap.clicked;
                let size = prefs.size;
                slide(
                    ui,
                    &mut c,
                    "Text size",
                    &mut prefs.size,
                    (12.0, 36.0),
                    24,
                    size.round().to_string(),
                );
                let height = format!("{:.1}", prefs.line_height);
                slide(
                    ui,
                    &mut c,
                    "Line spacing",
                    &mut prefs.line_height,
                    (1.0, 2.2),
                    12,
                    height,
                );
                let margin = prefs.margin.round().to_string();
                slide(
                    ui,
                    &mut c,
                    "Margins",
                    &mut prefs.margin,
                    (8.0, 96.0),
                    22,
                    margin,
                );
                let paged = match sheet.what {
                    What::Articles(_) => &mut prefs.article_pages,
                    _ => &mut prefs.paged,
                };
                let ways = ["Pages", "Scroll"];
                if let Some(i) = choose(ui, &mut c, "Reading", &ways, !*paged as usize) {
                    *paged = i == 0;
                }
                let on = !prefs.justify as usize;
                if let Some(i) = choose(ui, &mut c, "Alignment", &["Justified", "Left"], on) {
                    prefs.justify = i == 0;
                }
                if let What::Articles(Some((feed, on))) = &mut sheet.what {
                    c.y += 4.0;
                    let place = c.take(64.0).inset(-16.0, 0.0);
                    if super::feeds::full_switch(ui, place, *on) {
                        *on = !*on;
                        full = Some(*on);
                        save(&format!("fulltext:{feed}"), if *on { "1" } else { "0" });
                        ui.again();
                    }
                }
            } else {
                let options = ["Single", "Spread", "Scroll"];
                if let Some(i) = choose(ui, &mut c, "Layout", &options, prefs.layout) {
                    prefs.layout = i;
                }
                let on = !prefs.fits_page() as usize;
                if let Some(i) = choose(ui, &mut c, "Fit", &["Page", "Width"], on) {
                    prefs.set_fit(i == 0);
                }
                let on = prefs.recolor as usize;
                if let Some(i) = choose(ui, &mut c, "Page colors", &["Original", "Theme"], on) {
                    prefs.recolor = i == 1;
                }
            }
            c.height()
        });
        if pick {
            let mut fonts: Vec<String> = FONTS.iter().map(|f| f.to_string()).collect();
            fonts.extend(families());
            let at = fonts.iter().position(|f| *f == self.prefs.font);
            let list = ui.id("fonts");
            ui.set_offset(list, (at.unwrap_or(0) as f32 - 4.0) * 48.0);
            sheet.fonts = Some(fonts);
        }
        if let Some(fonts) = sheet.fonts.take()
            && !ui.above(|ui| self.font_list(ui, &fonts))
        {
            sheet.fonts = Some(fonts);
        }
        if self.prefs != before {
            self.prefs.save();
            ui.again();
        }
        if let Some(full) = full {
            self.read_full(full);
        }
        if closed {
            ui.again();
        } else {
            self.reading = Some(sheet);
        }
    }

    /// True when it should close.
    fn font_list(&mut self, ui: &mut Ui, fonts: &[String]) -> bool {
        let list = ui.id("fonts");
        let mut close = false;
        let height = fonts.len() as f32 * 48.0;
        close |= ui.tall_sheet(dialog_id("fonts"), 560.0, height + 84.0, |ui, r| {
            let mut r = r.inset(8.0, 12.0);
            ui.label(
                r.cut_top(44.0).inset(12.0, 0.0),
                "Font",
                Style::new(22.0),
                TEXT,
            );
            let chosen = self.prefs.font.clone();
            ui.rows(list, 48.0);
            ui.scroll(list, r, height, |ui, all| {
                for (i, name) in fonts.iter().enumerate() {
                    let place = rect(all.x, all.y + i as f32 * 48.0, all.w, 48.0);
                    let tap = ui.row(ui.id(("font", i)), place, *name == chosen);
                    if ui.sees(place) {
                        ui.label(place.inset(12.0, 0.0), name, Style::new(18.0), TEXT);
                    }
                    if tap.clicked {
                        self.prefs.font = name.clone();
                        close = true;
                    }
                }
            });
        });
        close
    }
}

/// A label and buttons, below it when they don't fit beside.
fn choose(ui: &mut Ui, c: &mut Column, label: &str, options: &[&str], on: usize) -> Option<usize> {
    let style = Style::new(14.0);
    let widths = options.iter().map(|o| ui.fonts.width(style, o));
    let width = (widths.fold(0.0, f32::max) + 32.0) * options.len() as f32;
    let mut place = c.take(52.0);
    ui.label(place.cut_left(110.0), label, style, TEXT);
    if place.w < width {
        place = c.take(46.0);
    }
    let options: Vec<(char, &str)> = options.iter().map(|o| ('\0', *o)).collect();
    let place = rect(place.x, place.y + 6.0, width.min(place.w), 40.0);
    ui.scoped(label, |ui| ui.segments(place, &options, on))
}

fn slide(
    ui: &mut Ui,
    c: &mut Column,
    label: &str,
    value: &mut f32,
    range: (f32, f32),
    steps: usize,
    shown: String,
) {
    let mut place = c.take(48.0);
    ui.label(place.cut_left(110.0), label, Style::new(14.0), TEXT);
    ui.label_at(
        place.cut_right(36.0),
        &shown,
        Style::new(14.0),
        DIM,
        Align::Center,
    );
    if let Some(next) = ui.slider(ui.id(("slider", label)), place, *value, range, steps) {
        *value = next;
        ui.again();
    }
}
