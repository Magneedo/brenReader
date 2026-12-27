//! The app on a Kobo Libra Colour, as the only thing on its screen.

mod input;
mod power;
mod screen;
mod wifi;

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use brenreader::app::device::{Ask, Leave, minute};
use brenreader::app::{App, Shell};
use brenreader::image::{self, Fit};
use brenreader::ui::draw::{Area, Canvas};
use brenreader::ui::text::Style;
use brenreader::ui::{Event, Key, System, TEXT, Ui};
use brenreader::{db, jobs, library, sync, web};
use input::{Input, Inputs};
use screen::{Kind, Screen, Wave};

/// Where a file of the reader is; elsewhere in tests.
fn path(name: &str) -> String {
    static ROOT: OnceLock<String> = OnceLock::new();
    let root = ROOT.get_or_init(|| std::env::var("KOBO_ROOT").unwrap_or_default());
    format!("{root}{name}")
}

/// Tells what is done and when, with `KOBO_TRACE` set.
fn trace(what: impl FnOnce() -> String) {
    static START: OnceLock<Option<Instant>> = OnceLock::new();
    let on = || std::env::var_os("KOBO_TRACE").map(|_| Instant::now());
    if let Some(start) = START.get_or_init(on) {
        eprintln!("{:9.1} {}", start.elapsed().as_secs_f64() * 1e3, what());
    }
}

const DATA: &str = "/mnt/onboard/.adds/brenreader";
/// Pixels to a point: 300 to the inch, held like a book.
const SCALE: f32 = 2.0;
/// Without a finger or a button for this long it sleeps.
const IDLE: Duration = Duration::from_secs(600);
/// Wi-Fi goes when nothing used it for this long.
const QUIET: Duration = Duration::from_secs(10);
/// What the kernel needs between getting ready to sleep and sleeping.
const SETTLE: Duration = Duration::from_secs(2);
/// After it woke without anybody wanting it to.
const AGAIN: Duration = Duration::from_secs(15);
/// Work that goes on for longer than this under the cover is cut off.
const LONG: Duration = Duration::from_secs(600);
const SOON: Duration = Duration::from_millis(200);
/// The light stays this long on the cover of the book, to see it.
const LIT: Duration = Duration::from_secs(2);
/// Something is shown without its pictures when they take longer than this;
/// each time more of it is shown costs a flash.
const PATIENCE: Duration = Duration::from_millis(700);
/// News that nobody waits for is shown this often at most.
const NEWS: Duration = Duration::from_millis(300);
/// Once it ran for this long it works: `kobo/start` counts the tries.
const PROVEN: Duration = Duration::from_secs(60);
/// Ending with this has `kobo/start` share the drive over USB.
const ASKED: i32 = 9;
/// At night, what the server has for the reader is fetched.
const NIGHT: i64 = 4 * 60;

struct Kobo {
    copied: Option<String>,
}

impl System for Kobo {
    fn copy(&mut self, text: &str) {
        self.copied = Some(text.into());
    }

    fn paste(&mut self) -> Option<String> {
        self.copied.clone()
    }

    /// There is no browser.
    fn open(&mut self, _: &str) {}
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sleep {
    Awake,
    /// Since then the cover is shown, and what goes on comes to its end.
    Closing(Instant),
    /// The kernel is ready to sleep at this time.
    Ready(Instant),
    /// It sleeps again, or tries to, at this time.
    Later(Instant),
}

/// A page painted before anybody asked for it.
#[derive(Default)]
struct Spare {
    canvas: Canvas,
    page: Vec<u32>,
}

struct Reader {
    shell: Shell,
    screen: Screen,
    inputs: Inputs,
    light: power::Light,
    /// What the interface painted.
    page: Vec<u32>,
    /// The next page and the one before.
    spares: [Spare; 2],
    /// Which of them are still to be painted, the first one last.
    ahead: Vec<usize>,
    /// Something in them has not been loaded yet.
    stuck: bool,
    /// The one that was turned to last.
    way: usize,
    kind: Kind,
    /// Since when there is something to show that is not complete.
    waits: Option<Instant>,
    /// When something was shown last.
    shown: Instant,
    sleep: Sleep,
    /// The light goes off at this time.
    lit: Option<Instant>,
    /// When somebody last did something.
    used: Instant,
    /// Battery and Wi-Fi are looked at from time to time.
    looked: Option<Instant>,
    /// The power button went down while it was awake.
    pressed: bool,
    /// When the button or finger came that is being answered.
    since: Option<Instant>,
    /// The night's work is due at this time.
    night: Option<i64>,
    /// When it has shown that it works.
    proven: Option<Instant>,
}

impl Reader {
    fn new(files: Vec<PathBuf>) -> Result<Reader> {
        let mut screen = Screen::open()?;
        let system = Box::new(Kobo { copied: None });
        let data = path(DATA);
        let mut shell = Shell::new(system, &data, &format!("{data}/cache"))
            .with_context(|| format!("cannot open the library in {data}"))?;
        let rotation = db::setting("rotation").and_then(|r| r.parse().ok());
        if let Some(rotation) = rotation.filter(|r| *r < 4 && *r != 1) {
            screen.turn(rotation)?;
        }
        if files.is_empty() {
            shell.app.resume();
            shell.app.find_files(path("/mnt/onboard").into());
        } else {
            shell.app.add_files(files);
        }
        let mut reader = Reader {
            shell,
            screen,
            inputs: Inputs::open(),
            light: power::Light::default(),
            page: vec![],
            spares: Default::default(),
            ahead: vec![],
            stuck: false,
            way: 0,
            kind: Kind::Clean,
            waits: None,
            shown: Instant::now(),
            sleep: Sleep::Awake,
            lit: None,
            used: Instant::now(),
            looked: None,
            pressed: false,
            since: None,
            night: None,
            proven: Some(Instant::now() + PROVEN),
        };
        reader.fit();
        Ok(reader)
    }

    /// Takes over how large the screen is and how it lies.
    fn fit(&mut self) {
        let (w, h) = (self.screen.width, self.screen.height);
        self.page = vec![0xffffffff; w * h];
        for spare in &mut self.spares {
            spare.page.clone_from(&self.page);
            spare.canvas.forget();
        }
        self.ahead.clear();
        let ui = &mut self.shell.ui;
        ui.resize(w as i32, h as i32, SCALE);
        ui.canvas.forget();
        self.inputs.rotation = self.screen.rotation;
        self.inputs.size = (w, h);
        self.inputs.scale = ui.canvas.scale;
        self.inputs.reset();
        self.shell.news();
    }

    fn turn(&mut self, rotation: u8) {
        let kept = &self.shell.app.device.kept;
        if !kept.turns || rotation == self.screen.rotation || self.shell.ui.typing() {
            return;
        }
        self.shell.ui.event(Event::Cancel);
        if let Err(e) = self.screen.turn(rotation) {
            eprintln!("brenreader: {e:#}");
            return;
        }
        let _ = db::set_setting("rotation", &rotation.to_string());
        self.kind = Kind::Clean;
        self.fit();
    }

    fn input(&mut self, input: Input) {
        self.used = Instant::now();
        let awake = self.sleep == Sleep::Awake;
        match input {
            Input::Cover(true) if awake => {
                self.close();
                // Nobody sees it.
                self.lit = Some(self.used);
            }
            Input::Cover(false) if !awake => self.wake(),
            Input::Power(true) if awake => self.pressed = true,
            Input::Power(true) => self.wake(),
            // Only once it is let go, which would wake it again.
            Input::Power(false) if awake && self.pressed => self.close(),
            _ if !awake => {}
            Input::Held(rotation) => self.turn(rotation),
            Input::Turn(step, held) => {
                self.since = Some(self.used);
                self.kind = if held { Kind::Quick } else { Kind::Page };
                self.way = (step < 0) as usize;
                let key = if step > 0 { Key::PageDown } else { Key::PageUp };
                self.shell.event(Event::Key(key, String::new()));
                self.paint();
            }
            // What flew by gets its greys now.
            Input::Rest if self.kind == Kind::Quick => self.again(Kind::Page),
            Input::Touch(event) => {
                // Most of it happens when the finger is lifted.
                if matches!(event, Event::Down(..)) {
                    self.screen.rouse();
                }
                if !matches!(event, Event::Move(..)) {
                    self.since = Some(self.used);
                }
                self.shell.event(event);
            }
            _ => {}
        }
    }

    /// Shows all of the page once more.
    fn again(&mut self, kind: Kind) {
        self.kind = Kind::Part;
        self.screen.show(&self.page, self.screen.whole(), kind);
    }

    /// Paints what changed and shows it; tells when to look again if it
    /// waits for more.
    fn paint(&mut self) -> Option<Instant> {
        if self.since.is_some() {
            trace(|| "looks".into());
        }
        self.shell.settle();
        self.stuck = false;
        let ui = &mut self.shell.ui;
        // The zoom may have been changed.
        self.inputs.scale = ui.canvas.scale;
        if ui.canvas.changed().is_empty() {
            (self.since, self.waits) = (None, None);
            return None;
        }
        let now = Instant::now();
        let until = match self.since {
            _ if ui.coming => *self.waits.get_or_insert(now) + PATIENCE,
            Some(_) => now,
            None => self.shown + NEWS,
        };
        if until > now {
            // What it waits for may be waiting for the first page.
            jobs::begin();
            return Some(until);
        }
        self.waits = None;
        let area = self.take().unwrap_or_else(|| self.repaint());
        let whole = self.screen.whole();
        let size = |a: Area| (a.x1 - a.x0) as i64 * (a.y1 - a.y0) as i64;
        // Letters that change on every key are no reason to flash.
        let typing = self.shell.ui.typing();
        if self.kind == Kind::Part && !typing && size(area) * 2 > size(whole) {
            self.kind = Kind::Page;
        }
        self.screen.show(&self.page, area, self.kind);
        if self.kind != Kind::Quick {
            self.kind = Kind::Part;
        }
        if let Some(since) = self.since.take() {
            trace(|| format!("answered in {:.1} ms", since.elapsed().as_secs_f64() * 1e3));
        }
        self.shown = Instant::now();
        jobs::begin();
        None
    }

    fn repaint(&mut self) -> Area {
        self.ahead = vec![1 - self.way, self.way];
        let ui = &mut self.shell.ui;
        let wide = self.screen.width;
        ui.canvas.paint(&mut ui.fonts, &mut self.page, wide, 1)
    }

    /// Takes the page that is wanted from the spares; the one it replaces
    /// becomes the page on the other side.
    fn take(&mut self) -> Option<Area> {
        let canvas = &mut self.shell.ui.canvas;
        for (i, spare) in self.spares.iter_mut().enumerate() {
            if let Some(area) = canvas.trade(&mut spare.canvas) {
                std::mem::swap(&mut self.page, &mut spare.page);
                self.spares.swap(0, 1);
                self.ahead = vec![i];
                trace(|| "had it ready".into());
                return Some(area);
            }
        }
        None
    }

    /// Whether painting ahead can go on.
    fn has_time(&self) -> bool {
        !self.stuck && self.waits.is_none()
    }

    /// Paints a page that may be wanted next.
    fn look_ahead(&mut self) {
        let Some(i) = self.ahead.last().copied().filter(|_| self.has_time()) else {
            return;
        };
        let start = Instant::now();
        let ui = &self.shell.ui.canvas;
        let spare = &mut self.spares[i];
        spare.canvas.resize(ui.width, ui.height, ui.scale);
        let step = if i == 0 { 1 } else { -1 };
        match self.shell.peek(step, &mut spare.canvas) {
            Some(false) => return self.stuck = true,
            Some(true) => {
                let fonts = &mut self.shell.ui.fonts;
                spare
                    .canvas
                    .paint(fonts, &mut spare.page, self.screen.width, 1);
                if i == self.way {
                    self.screen.lay(&spare.page);
                }
                trace(|| {
                    let took = start.elapsed().as_secs_f64() * 1e3;
                    format!("painted page {step:+} ahead in {took:.1} ms")
                });
            }
            None => {}
        }
        self.ahead.pop();
    }

    // --- Sleep ---

    /// Shows the cover of the book and lets the last changes go out.
    fn close(&mut self) {
        trace(|| "closing".into());
        (self.sleep, self.pressed) = (Sleep::Closing(Instant::now()), false);
        self.shell.ui.event(Event::Cancel);
        self.shell.close();
        jobs::finish();
        let (w, h) = (self.screen.width, self.screen.height);
        let book = self.shell.app.reading();
        let picture = book.and_then(|id| {
            let picture = library::cover(id).ok()?;
            image::decode(&picture, Fit::Inside(w, h)).ok()
        });
        trace(|| format!("cover of {book:?}, there: {}", picture.is_some()));
        // Without one the page stays.
        if let Some(picture) = picture {
            let mut cover = vec![0xffffffff; w * h];
            let (left, top) = ((w - picture.width) / 2, (h - picture.height) / 2);
            for (y, row) in picture.pixels.chunks_exact(picture.width).enumerate() {
                let to = &mut cover[(top + y) * w + left..][..picture.width];
                to.copy_from_slice(row);
            }
            self.screen.show(&cover, self.screen.whole(), Kind::Clean);
        }
        // The page lies there for when it wakes.
        self.screen.hide(&self.page);
        self.lit = Some(Instant::now() + LIT);
        if self.shell.app.device.kept.wifi && sync::waits() {
            self.shell.app.sync_in(0.0);
        }
    }

    fn wake(&mut self) {
        let start = Instant::now();
        if matches!(self.sleep, Sleep::Ready(_) | Sleep::Later(_)) {
            let _ = power::prepare(false);
        }
        self.screen.uncover(true);
        trace(|| format!("woke in {:.1} ms", start.elapsed().as_secs_f64() * 1e3));
        (self.sleep, self.lit) = (Sleep::Awake, None);
        (self.used, self.looked) = (Instant::now(), None);
        self.inputs.reset();
        self.lights();
        self.shell.app.sync_in(0.0);
        self.shell.news();
    }

    /// Goes on with falling asleep; tells when to look again.
    fn fall(&mut self) -> Option<Instant> {
        let now = Instant::now();
        if let Some(at) = self.lit {
            if at > now {
                return Some(at);
            }
            self.lit = None;
            self.light.set(0, 0);
        }
        let plugged = || power::battery().is_some_and(|b| b.1);
        match self.sleep {
            Sleep::Awake => None,
            Sleep::Closing(since) => {
                self.shell.news();
                self.shell.settle();
                if jobs::busy() && since.elapsed() < LONG {
                    return Some(now + SOON);
                }
                wifi::off();
                // What came under the cover is there when it wakes.
                if !self.shell.ui.canvas.changed().is_empty() {
                    self.repaint();
                    self.screen.hide(&self.page);
                }
                self.sleep = match !plugged() && power::prepare(true).is_ok() {
                    true => Sleep::Ready(now + SETTLE),
                    false => Sleep::Later(now + AGAIN),
                };
                self.fall()
            }
            Sleep::Ready(at) | Sleep::Later(at) if at > now => Some(at),
            Sleep::Ready(_) if !plugged() => {
                self.suspend();
                Some(now)
            }
            _ => {
                if self.next_night().is_some_and(|at| db::now() >= at) {
                    self.night = None;
                    let _ = power::prepare(false);
                    self.shell.app.fetch();
                }
                self.sleep = Sleep::Closing(now);
                Some(now)
            }
        }
    }

    /// When to fetch what the server has, if it is to.
    fn next_night(&mut self) -> Option<i64> {
        let now = db::now();
        let next = || {
            let minutes = (NIGHT - minute() as i64 - 1).rem_euclid(24 * 60) + 1;
            now - now % 60 + minutes * 60
        };
        let fetches = self.shell.app.device.kept.wifi && sync::account().is_some();
        // Further off than a day: the clock was set.
        let known = self.night.filter(|at| at - now <= 24 * 60 * 60);
        self.night = fetches.then(|| known.unwrap_or_else(next));
        self.night
    }

    fn suspend(&mut self) {
        let wakes = power::wakes();
        for input in self.inputs.read() {
            self.input(input);
        }
        if self.sleep == Sleep::Awake {
            return;
        }
        let night = self.next_night();
        if let Err(e) = power::suspend(night, wakes) {
            trace(|| format!("stays awake: {e:#}"));
        }
        trace(|| "back".into());
        // A button or the cover says so in a moment; anything else did not
        // mean to wake it. The night's work can begin at once.
        let due = night.is_some_and(|at| db::now() >= at);
        let wait = if due { Duration::ZERO } else { AGAIN };
        self.sleep = Sleep::Later(Instant::now() + wait);
    }

    // --- What the reader itself has ---

    fn lights(&mut self) {
        let device = &self.shell.app.device;
        self.light.set(device.kept.light, device.warmth(minute()));
    }

    /// Battery and Wi-Fi, now and then; tells when next.
    fn look(&mut self) -> Instant {
        const EVERY: Duration = Duration::from_secs(30);
        if let Some(at) = self.looked
            && at.elapsed() < EVERY
        {
            return at + EVERY;
        }
        self.looked = Some(Instant::now());
        let battery = power::battery();
        if battery != self.shell.app.device.battery {
            self.shell.app.device.battery = battery;
            self.shell.news();
        }
        Instant::now() + EVERY
    }

    /// Does what the app asks for.
    fn serve(&mut self) {
        match self.shell.app.device.ask.take() {
            Some(Ask::Sleep) => self.close(),
            // As jobs: the reader waits for them before it falls asleep.
            Some(Ask::Scan) => {
                jobs::run(jobs::Kind::Action, || {
                    let found = wifi::scan();
                    jobs::reply(move |app: &mut App| match found {
                        Ok(all) => app.device.found(all),
                        Err(e) => app.say(e),
                    });
                });
            }
            Some(Ask::Join(name, password)) => {
                jobs::run(jobs::Kind::Action, move || {
                    let joined = wifi::join(&name, password.as_deref());
                    jobs::reply(move |app: &mut App| match joined {
                        Ok(()) => {
                            app.say(format!("Connected to {name}"));
                            app.device.joined();
                            app.sync_in(0.0);
                        }
                        Err(e) => {
                            app.say(e);
                            if password.is_none() {
                                // It may have another one now.
                                app.device.ask_password(name);
                            }
                        }
                    });
                });
            }
            // The main loop does that.
            leave @ Some(Ask::Leave(_)) => self.shell.app.device.ask = leave,
            None => {}
        }
    }

    /// Tells `kobo/start` that this program works.
    fn prove(&mut self) {
        self.proven = None;
        let _ = std::fs::remove_file(path(&format!("{DATA}/tries")));
    }

    /// Ends everything for a restart or to switch off.
    fn leave(&mut self, how: Leave) -> Result<()> {
        self.close();
        self.prove();
        let since = Instant::now();
        loop {
            self.shell.news();
            self.shell.settle();
            if !jobs::busy() || since.elapsed() >= PATIENCE * 10 {
                break;
            }
            std::thread::sleep(SOON);
        }
        if how != Leave::Computer {
            self.light.set(0, 0);
        }
        wifi::off();
        unsafe { libc::sync() };
        if how == Leave::Computer {
            trace(|| "drive".into());
            std::process::exit(ASKED);
        }
        let program = if how == Leave::Off {
            "poweroff"
        } else {
            "reboot"
        };
        trace(|| program.into());
        let done = std::process::Command::new(program).status();
        if done.is_ok_and(|status| status.success()) {
            return Ok(());
        }
        // `kobo/start` then starts the reader again.
        bail!("{program} did not work")
    }

    /// Switches Wi-Fi off when nobody needs it; tells when to look again.
    fn save_power(&mut self) -> Option<Instant> {
        let kept = self.shell.app.device.kept.wifi;
        wifi::allow(kept);
        if !wifi::is_on() {
            return None;
        }
        let unused = if kept { QUIET } else { Duration::ZERO };
        if web::quiet() >= unused && !self.shell.app.device.is_choosing() {
            std::thread::spawn(move || wifi::rest(unused));
        }
        Some(Instant::now() + QUIET)
    }

    fn run(&mut self, news: &mut File) -> Result<()> {
        loop {
            if let Some(Ask::Leave(how)) = self.shell.app.device.ask {
                return self.leave(how);
            }
            if self.proven.is_some_and(|at| at <= Instant::now()) {
                self.prove();
            }
            let mut next: Vec<Instant> = vec![];
            next.extend(self.proven);
            if self.sleep == Sleep::Awake {
                self.serve();
            }
            if self.sleep == Sleep::Awake {
                self.lights();
                next.push(self.look());
                next.extend(self.paint());
                next.extend(self.shell.next());
                if !self.ahead.is_empty() && self.has_time() {
                    next.push(Instant::now());
                }
                next.push(self.used + IDLE);
                next.extend(self.save_power());
            }
            next.extend(self.fall());
            let now = Instant::now();
            let wait = next.iter().min().map(|t| t.saturating_duration_since(now));
            // Rounded up, or it would spin for the last part of it.
            let wait = wait.map_or(-1, |w| w.as_micros().div_ceil(1000) as i32);
            if !self.poll(news, wait)? && self.sleep == Sleep::Awake {
                self.look_ahead();
            }
            for input in self.inputs.read() {
                self.input(input);
            }
            if self.sleep != Sleep::Awake {
                continue;
            }
            if self.shell.next().is_some_and(|t| t <= Instant::now()) {
                self.shell.tick();
            }
            if self.used.elapsed() >= IDLE {
                self.close();
            }
        }
    }

    /// Waits for something to happen; false when nothing did.
    fn poll(&mut self, news: &mut File, wait: i32) -> Result<bool> {
        let files = self.inputs.files().chain([news.as_raw_fd()]);
        let mut all: Vec<_> = files
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let told = unsafe { libc::poll(all.as_mut_ptr(), all.len() as _, wait) };
        if told < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e.into());
            }
        }
        if told > 0 && all.last().is_some_and(|n| n.revents != 0) {
            let _ = news.read(&mut [0; 8]);
            self.shell.news();
        }
        Ok(told > 0)
    }
}

/// How long the screen takes, each way it knows.
fn measure() -> Result<()> {
    let mut screen = Screen::open()?;
    let whole = screen.whole();
    let count = screen.width * screen.height;
    let blank = vec![0xffffffff; count];
    let bars = |inks: &[u32]| -> Vec<u32> {
        let wide = screen.width;
        (0..count)
            .map(|i| match (i / wide / 24) % 3 {
                0 => inks[(i % wide) / 40 % inks.len()],
                _ => 0xffffffff,
            })
            .collect()
    };
    let grey = bars(&[0xff000000, 0xff555555, 0xffaaaaaa]);
    let color = bars(&[0xffcc2222, 0xff22aa22, 0xff2222cc, 0xff000000]);
    let ways = [
        (Wave::A2, false),
        (Wave::Du, false),
        (Wave::Gl16, false),
        (Wave::Glr16, true),
        (Wave::Gc16, true),
        (Wave::Glrc16, true),
        (Wave::Gcc16, true),
    ];
    println!("copy, order, seen (ms)");
    for (wave, full) in ways {
        let colored = matches!(wave, Wave::Gcc16 | Wave::Glrc16);
        let page = if colored { &color } else { &grey };
        let mut all = vec![];
        for _ in 0..5 {
            screen.show(&blank, whole, Kind::Clean);
            screen.wait();
            let start = Instant::now();
            screen.hide(page);
            let copied = start.elapsed();
            screen.send(whole, wave, full);
            let sent = start.elapsed();
            screen.wait();
            all.push([copied, sent - copied, start.elapsed()]);
        }
        all.sort_by_key(|a| a[2]);
        let [copied, sent, seen] = all[2].map(|t| t.as_secs_f64() * 1e3);
        println!("{wave:?}: {copied:.1}, {sent:.1}, {seen:.0}");
    }
    screen.show(&blank, whole, Kind::Clean);
    Ok(())
}

/// What `kobo/start` shows while a computer may have the drive.
fn share(asked: bool) -> Result<()> {
    let mut screen = Screen::open()?;
    let (w, h) = (screen.width, screen.height);
    let mut ui = Ui::new(Box::new(Kobo { copied: None }));
    ui.resize(w as i32, h as i32, SCALE);
    ui.begin();
    let r = ui.window().inset(60.0, 260.0);
    let text = match asked {
        true => {
            "Connect the Kobo to a computer now. brenReader starts again when you eject it there."
        }
        false => {
            "brenReader did not start. Connect the Kobo to a computer to put its files right; it starts again when you eject it there."
        }
    };
    ui.paragraph(r, text, Style::new(18.0), TEXT, 9);
    ui.end();
    let mut page = vec![0xffffffff; w * h];
    ui.canvas.paint(&mut ui.fonts, &mut page, w, 1);
    screen.show(&page, screen.whole(), Kind::Clean);
    screen.wait();
    Ok(())
}

fn start(files: Vec<PathBuf>) -> Result<()> {
    let news = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    let mut news = unsafe { File::from_raw_fd(news) };
    let waker = news.try_clone()?;
    let _ = jobs::WAKE.set(Box::new(move || {
        let _ = (&waker).write(&1u64.to_ne_bytes());
    }));
    let _ = web::ONLINE.set(Box::new(wifi::online));
    let _ = web::CLOCK.set(power::set_clock);
    power::settle();
    let mut reader = Reader::new(files)?;
    wifi::allow(reader.shell.app.device.kept.wifi);
    reader.run(&mut news)
}

fn main() {
    let done = match std::env::args().nth(1).as_deref() {
        Some("--version") => return println!("brenReader {}", env!("CARGO_PKG_VERSION")),
        Some("--measure") => measure(),
        Some("--drive") => share(std::env::args().nth(2).is_some()),
        _ => start(std::env::args_os().skip(1).map(PathBuf::from).collect()),
    };
    if let Err(e) = done {
        eprintln!("brenreader: {e:#}");
        std::process::exit(1);
    }
}
