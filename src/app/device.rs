//! The reader the app runs on: its light, battery and Wi-Fi, and how it
//! sleeps. The Kobo's shell does what is asked here.

use serde::{Deserialize, Serialize};

use super::feeds::dialog_id;
use super::*;

/// What the person has set.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Kept {
    /// Percent; without any the screen is black, so there is always some.
    pub light: u8,
    /// Of ten.
    pub warmth: u8,
    /// Warmer by itself in the evening, up to `warmth`.
    pub evenings: bool,
    pub wifi: bool,
    /// Turns the page the way it is held.
    pub turns: bool,
}

impl Default for Kept {
    fn default() -> Kept {
        Kept {
            light: 20,
            warmth: 8,
            evenings: true,
            wifi: true,
            turns: true,
        }
    }
}

#[derive(Clone, PartialEq, Default)]
pub enum Link {
    /// Off to save power; comes on when something is wanted.
    #[default]
    Resting,
    Joining,
    On(String),
    Failed(String),
}

#[derive(Clone, PartialEq)]
pub struct Network {
    pub name: String,
    /// Percent.
    pub strength: u8,
    pub locked: bool,
    /// Joined before, so its password is there.
    pub known: bool,
}

/// What the shell is to do next.
#[derive(Clone, PartialEq)]
pub enum Ask {
    Sleep,
    Scan,
    /// Name and password; None for a network that is known.
    Join(String, Option<String>),
    Leave(Leave),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Leave {
    Off,
    Restart,
    /// `kobo/start` shares the drive over USB then.
    Computer,
}

#[derive(Default)]
pub struct Device {
    pub kept: Kept,
    /// Percent, and whether it is being charged.
    pub battery: Option<(u8, bool)>,
    pub link: Link,
    pub ask: Option<Ask>,
    /// How far the first start has come.
    pub(super) setup: Option<usize>,
    open: bool,
    networks: Option<Vec<Network>>,
    joining: Option<(String, Field)>,
    /// The password is typed next.
    typing: bool,
}

impl Device {
    pub fn load() -> Device {
        let kept = db::setting("device").unwrap_or_default();
        let mut kept: Kept = serde_json::from_str(&kept).unwrap_or_default();
        kept.light = kept.light.max(1);
        let new = db::setting("welcomed").is_none() && crate::sync::account().is_none();
        Device {
            kept,
            setup: new.then_some(0),
            ..Default::default()
        }
    }

    fn keep(&self) {
        save(
            "device",
            serde_json::to_string(&self.kept).unwrap_or_default(),
        );
    }

    /// Opens or closes what can be set.
    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn is_open(&self) -> bool {
        self.open || self.networks.is_some()
    }

    pub fn found(&mut self, networks: Vec<Network>) {
        if self.networks.is_some() {
            self.networks = Some(networks);
        }
    }

    /// A network was chosen and works.
    pub fn joined(&mut self) {
        if self.setup == Some(0) {
            self.setup = Some(1);
        }
    }

    /// Asks for the password of a network.
    pub fn ask_password(&mut self, name: String) {
        let mut field = Field::default();
        field.shown = true;
        self.joining = Some((name, field));
        self.typing = true;
    }

    /// Whether somebody looks at networks, which needs Wi-Fi.
    pub fn is_choosing(&self) -> bool {
        self.networks.is_some() || self.joining.is_some()
    }

    /// How warm the light should be, of ten: all of it from ten at night to
    /// six, growing from seven in the evening.
    pub fn warmth(&self, minute: i32) -> u8 {
        let part = match minute {
            0..360 | 1320.. => 1.0,
            360..420 => (420 - minute) as f32 / 60.0,
            420..1140 => 0.0,
            _ => (minute - 1140) as f32 / 180.0,
        };
        let part = if self.kept.evenings { part } else { 1.0 };
        (self.kept.warmth as f32 * part).round() as u8
    }
}

/// Minutes since midnight, where the person is.
pub fn minute() -> i32 {
    let t = local(db::now());
    t[2] * 60 + t[1]
}

fn clock() -> String {
    let now = minute();
    format!("{}:{:02}", now / 60, now % 60)
}

pub const STRIP: f32 = 32.0;

/// What the first start shows, one after the other.
const SETUP: [(&str, &str); 3] = [
    (
        "Welcome",
        "First a network. Wi-Fi comes on for some seconds when there is something to fetch, and is off while you read. Networks that this Kobo knew are still there.",
    ),
    (
        "Your server",
        "Your brenReader Server sends books and articles here, and keeps your place on every device. Your password is not kept.",
    ),
    ("Good to know", ""),
];

const TIPS: [(char, &str, &str); 5] = [
    (
        icons::CHEVRON_RIGHT,
        "Turn the page",
        "With the buttons, or a tap at the left or right",
    ),
    (
        icons::TOC,
        "Contents, search, text size",
        "A tap in the middle of the page",
    ),
    (
        icons::FORMAT_QUOTE,
        "Look up, highlight, take notes",
        "Hold a word",
    ),
    (
        icons::LIGHT_MODE,
        "Light, warmth, Wi-Fi",
        "A tap at the very top of a list, or the lamp above a page",
    ),
    (
        icons::MENU_BOOK,
        "Sleep",
        "Close the cover, or press the power button",
    ),
];

impl App {
    /// Time, Wi-Fi and battery above the pages; opens the rest.
    pub(super) fn device_strip(&mut self, ui: &mut Ui, r: Rect) {
        let tap = ui.tap(ui.id("strip"), r);
        let mut inside = r.inset(14.0, 0.0);
        let style = Style::new(13.0).bold();
        if let Some((percent, charging)) = self.device.battery {
            let text = format!("{percent}%{}", if charging { " +" } else { "" });
            let width = ui.fonts.width(style, &text) + 2.0;
            ui.label(inside.cut_right(width), &text, style, TEXT);
            ui.icon(inside.cut_right(20.0), icons::BATTERY_FULL, 16.0, TEXT);
            inside.cut_right(8.0);
        }
        let (icon, color) = match self.device.link {
            Link::On(_) | Link::Joining => (icons::WIFI, TEXT),
            _ if !self.device.kept.wifi => (icons::WIFI_OFF, TEXT),
            // It rests.
            _ => (icons::WIFI, LINE),
        };
        ui.icon(inside.cut_right(24.0), icon, 16.0, color);
        ui.icon(inside.cut_right(24.0), icons::LIGHT_MODE, 16.0, TEXT);
        ui.label(inside, &clock(), style, TEXT);
        ui.wake_at(ui.now + (60 - db::now() % 60) as f64);
        if tap.clicked {
            self.device.open();
            ui.again();
        }
    }

    /// Leads through the first start.
    pub(super) fn setup_page(&mut self, ui: &mut Ui) {
        let step = self.device.setup.unwrap_or_default();
        ui.fill(ui.window(), 0.0, BACK);
        let mut r = ui.window();
        self.device_strip(ui, r.cut_top(STRIP));
        let mut c = Column::new(middle(r, 500.0).inset(16.0, 24.0));
        let (title, text) = SETUP[step];
        c.y += ui.title(c.rest(), title) + 12.0;
        if !text.is_empty() {
            c.y += ui.paragraph(c.rest(), text, Style::new(15.0), TEXT, 6) + 24.0;
        }
        let mut next = "Next";
        match step {
            0 => {
                let how = match &self.device.link {
                    Link::Resting => String::new(),
                    Link::Joining => "Connecting…".into(),
                    Link::On(name) => format!("Connected to {name}."),
                    Link::Failed(why) => why.clone(),
                };
                if !how.is_empty() {
                    c.y += ui.paragraph(c.rest(), &how, Style::new(15.0).bold(), TEXT, 3) + 16.0;
                }
                let mut wrap = Wrap::new(c.rest(), 40.0);
                let choose = wrap.buttons(ui, &["Choose a network"], Kind_::Outlined);
                if choose.is_some() {
                    self.choose_network();
                    ui.again();
                }
                c.y = wrap.bottom() + 32.0;
            }
            1 => {
                ui.scoped("server", |ui| self.server_form(ui, &mut c));
                c.y += 32.0;
                next = "Later";
            }
            _ => {
                for (icon, what, how) in TIPS {
                    let mut place = c.take(64.0);
                    ui.icon(place.cut_left(40.0), icon, 24.0, TEXT);
                    ui.two_lines(place.inset(8.0, 0.0), what, how);
                }
                c.y += 24.0;
                next = "Start";
            }
        }
        let labels: &[&str] = if step == 0 { &[next] } else { &["Back", next] };
        let chosen = ui.actions(c.take(40.0), labels).map(|i| labels[i]);
        // Signed in: on to the end.
        let done = step == 1 && self.sync.account.is_some();
        self.device.setup = match chosen {
            Some("Back") => Some(step - 1),
            Some("Start") => {
                save("welcomed", "1");
                self.go(1);
                None
            }
            None if !done => return,
            _ => Some(step + 1),
        };
        ui.unfocus();
        ui.again();
    }

    pub(super) fn device_sheets(&mut self, ui: &mut Ui) {
        if self.device.open {
            self.device_sheet(ui);
        }
        if self.device.networks.is_some() {
            self.network_list(ui);
        }
        if self.device.joining.is_some() {
            self.join_dialog(ui);
        }
    }

    fn device_sheet(&mut self, ui: &mut Ui) {
        let before = self.device.kept.clone();
        let device = &mut self.device;
        let mut wifi = false;
        let mut sleep = false;
        let closed = ui.modal(dialog_id("device"), 520.0, |ui, r| {
            let mut c = Column::new(r);
            let mut head = c.take(40.0);
            sleep = ui.button(head.cut_right(90.0), Kind_::Outlined, None, "Sleep");
            let mut title = clock();
            if let Some((percent, charging)) = device.battery {
                let how = if charging { ", charging" } else { "" };
                title += &format!("  ·  {percent}%{how}");
            }
            ui.label(head, &title, Style::new(20.0), TEXT);
            c.y += 12.0;
            let mut dial = |ui: &mut Ui, label: &str, value: &mut u8, least: u8, most: u8| {
                let mut place = c.take(52.0);
                ui.label(place.cut_left(76.0), label, Style::new(15.0), TEXT);
                let shown = value.to_string();
                let right = place.cut_right(36.0);
                ui.label_at(right, &shown, Style::new(14.0), DIM, Align::Center);
                let id = ui.id(("dial", label));
                let range = (least as f32, most as f32);
                let steps = (most - least) as usize;
                if let Some(next) = ui.slider(id, place, *value as f32, range, steps) {
                    *value = next.round() as u8;
                    ui.again();
                }
            };
            let kept = &mut device.kept;
            dial(ui, "Light", &mut kept.light, 1, 100);
            dial(ui, "Warmth", &mut kept.warmth, 0, 10);
            c.y += 4.0;
            let wide = |c: &mut Column| c.take(60.0).inset(-16.0, 0.0);
            let place = wide(&mut c);
            let more = "All of the warmth from ten, none by day";
            let id = ui.id("evenings");
            if ui.switch(id, place, kept.evenings, "Warmer in the evening", more) {
                kept.evenings ^= true;
                ui.again();
            }
            let place = wide(&mut c);
            let id = ui.id("turns");
            let more = "Follows the hand that holds it";
            if ui.switch(id, place, kept.turns, "Turn by itself", more) {
                kept.turns ^= true;
                ui.again();
            }
            let place = wide(&mut c);
            let more = match &device.link {
                _ if !kept.wifi => "Off".to_string(),
                Link::Resting => "Comes on when it is needed".into(),
                Link::Joining => "Connecting…".into(),
                Link::On(name) => format!("Connected to {name}"),
                Link::Failed(why) => why.clone(),
            };
            if ui.switch(ui.id("wifi"), place, kept.wifi, "Wi-Fi", &more) {
                kept.wifi ^= true;
                ui.again();
            }
            c.y += 8.0;
            let mut wrap = Wrap::new(c.rest(), 40.0);
            wifi = wrap
                .buttons(ui, &["Choose a network"], Kind_::Outlined)
                .is_some();
            wrap.bottom() - r.y
        });
        if sleep {
            device.ask = Some(Ask::Sleep);
        }
        if wifi {
            self.choose_network();
        }
        if self.device.kept != before {
            self.device.keep();
        }
        if closed || wifi || sleep {
            self.device.open = false;
            ui.again();
        }
    }

    /// The ways out of here, in Settings.
    pub(super) fn leave_section(&mut self, ui: &mut Ui, c: &mut Column) {
        let mut wrap = Wrap::new(c.rest(), 40.0);
        let all = ["Connect to a computer", "Restart", "Switch off"];
        match wrap.buttons(ui, &all, Kind_::Outlined) {
            Some(0) => {
                let text = "Books, fonts and new versions of brenReader come onto the Kobo that way. Until you eject it on the computer, you cannot read here.";
                ui.ask(dialog_id("computer"), text, "Connect");
            }
            Some(1) => self.device.ask = Some(Ask::Leave(Leave::Restart)),
            Some(_) => self.device.ask = Some(Ask::Leave(Leave::Off)),
            None => {}
        }
        if ui.chosen(dialog_id("computer")).is_some() {
            self.device.ask = Some(Ask::Leave(Leave::Computer));
        }
        c.y = wrap.bottom();
    }

    /// Lists the networks around.
    pub fn choose_network(&mut self) {
        if !self.device.kept.wifi {
            self.device.kept.wifi = true;
            self.device.keep();
        }
        self.device.networks = Some(vec![]);
        self.device.ask = Some(Ask::Scan);
    }

    fn network_list(&mut self, ui: &mut Ui) {
        let networks = self.device.networks.take().unwrap_or_default();
        let height = networks.len().max(2) as f32 * 56.0;
        let mut chosen = None;
        let closed = ui.tall_sheet(dialog_id("networks"), 520.0, height + 80.0, |ui, r| {
            let mut r = r.inset(8.0, 12.0);
            let title = r.cut_top(48.0).inset(12.0, 0.0);
            ui.label(title, "Wi-Fi networks", Style::new(22.0), TEXT);
            if networks.is_empty() {
                return ui.empty(r, icons::WIFI, "Looking around…");
            }
            ui.rows(ui.id("networks"), 56.0);
            ui.scroll(ui.id("networks"), r, height, |ui, all| {
                for (i, network) in networks.iter().enumerate() {
                    let place = rect(all.x, all.y + i as f32 * 56.0, all.w, 56.0);
                    let how = match (network.known, network.locked) {
                        (true, _) => " · saved",
                        (false, true) => "",
                        (false, false) => " · open",
                    };
                    let more = format!("{}%{how}", network.strength);
                    let id = ui.id(("network", i));
                    if ui
                        .tile(id, place, icons::WIFI, &network.name, &more)
                        .clicked
                    {
                        chosen = Some(network.clone());
                    }
                }
            });
        });
        match chosen {
            Some(network) if network.known => {
                self.device.ask = Some(Ask::Join(network.name, None));
            }
            Some(network) if network.locked => {
                self.device.ask_password(network.name);
            }
            Some(network) => {
                self.device.ask = Some(Ask::Join(network.name, Some(String::new())));
            }
            None if !closed => {
                self.device.networks = Some(networks);
                return;
            }
            None => {}
        }
        ui.again();
    }

    fn join_dialog(&mut self, ui: &mut Ui) {
        let Some((name, mut field)) = self.device.joining.take() else {
            return;
        };
        if std::mem::take(&mut self.device.typing) {
            ui.focus_on(dialog_id("password"));
        }
        let mut answer = None;
        let closed = ui.modal(dialog_id("join"), 440.0, |ui, r| {
            let mut c = Column::new(r);
            c.y += ui.title(c.rest(), &name) + 20.0;
            let look = FieldLook {
                label: "Password",
                secret: true,
                ..Default::default()
            };
            let typed = ui.field(dialog_id("password"), c.take(52.0), &mut field, look);
            if typed == Some(Typed::Submitted) {
                answer = Some(1);
            }
            c.y += 16.0;
            answer = answer.or(ui.actions(c.take(40.0), &["Cancel", "Connect"]));
            c.height()
        });
        if answer == Some(1) {
            self.device.ask = Some(Ask::Join(name, Some(field.text)));
        } else if !closed && answer.is_none() {
            self.device.joining = Some((name, field));
            return;
        }
        ui.again();
    }
}
