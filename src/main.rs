//! The window on Linux: Wayland or X11, painted by the program itself.

mod dbus;
mod speak;

use std::io::{Read, Write};
use std::num::NonZeroU32;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use brenreader::app::{NAME, Shell};
use brenreader::ui::{Cursor, Event, Key, Mods, System};
use brenreader::{db, jobs, sync};
use softbuffer::Surface;
use speak::{Voice, Wish};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as Pressed, NamedKey};
use winit::platform::{wayland, x11};
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::window::{CursorIcon, UserAttentionType, Window, WindowId};

const APP: &str = "xyz.brendynmarroquin.breader";
/// One notch of a mouse wheel, in points.
const NOTCH: f32 = 53.0;

enum News {
    Replies,
    /// A later start hands its files over.
    Files(Vec<PathBuf>),
    Wish(Wish),
}

enum Clipboard {
    None,
    Wayland(smithay_clipboard::Clipboard),
    X11(Box<x11_clipboard::Clipboard>),
}

struct Desktop(Clipboard);

impl System for Desktop {
    fn copy(&mut self, text: &str) {
        match &self.0 {
            Clipboard::Wayland(c) => c.store(text),
            Clipboard::X11(c) => {
                let atoms = &c.setter.atoms;
                let _ = c.store(atoms.clipboard, atoms.utf8_string, text);
            }
            Clipboard::None => {}
        }
    }

    fn paste(&mut self) -> Option<String> {
        match &self.0 {
            Clipboard::Wayland(c) => c.load().ok(),
            Clipboard::X11(c) => {
                let atoms = &c.getter.atoms;
                let wait = Duration::from_secs(1);
                let text = c.load(atoms.clipboard, atoms.utf8_string, atoms.property, wait);
                String::from_utf8(text.ok()?).ok()
            }
            Clipboard::None => None,
        }
    }

    fn open(&mut self, url: &str) {
        // Web and mail addresses only: a book must not start programs.
        let safe = ["http://", "https://", "mailto:"];
        if !safe.iter().any(|s| url.starts_with(s)) {
            return;
        }
        let started = std::process::Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = started {
            std::thread::spawn(move || child.wait());
        }
    }
}

struct Program {
    proxy: EventLoopProxy<News>,
    files: Vec<PathBuf>,
    /// What [`prepare`] makes ready, and the size it does it for.
    shell: Option<JoinHandle<Result<Shell>>>,
    size: Receiver<Size>,
    open: Option<Open>,
    clipboard: bool,
}

struct Open {
    // Dropped in this order: the clipboard uses the window's connection.
    shell: Shell,
    surface: Surface<Rc<Window>, Rc<Window>>,
    window: Rc<Window>,
    size: PhysicalSize<u32>,
    mouse: PhysicalPosition<f64>,
    cursor: Cursor,
    writing: bool,
    rest: Rest,
    voice: Voice,
}

/// The window has two buffers and needs the second only while it changes.
#[derive(PartialEq)]
enum Rest {
    /// Nothing was painted yet.
    New,
    Painted(Instant),
    /// Quiet for a while: at the next chance the second buffer goes.
    Quiet,
    Resting,
}

const QUIET: Duration = Duration::from_secs(2);

/// Size of the window in pixels, and how many of them make a point.
type Size = (u32, u32, f32);

/// The size the window had last time.
fn last_size() -> Option<Size> {
    let size = db::setting("window")?;
    let mut parts = size.split(' ');
    let mut next = || parts.next()?.parse::<f32>().ok();
    let (w, h, scale) = (next()?, next()?, next()?);
    (w >= 200.0 && h >= 200.0 && scale > 0.0).then_some((w as u32, h as u32, scale))
}

/// Opens the library and makes the first frame ready, while the window is on
/// its way.
fn prepare(size: Sender<Size>) -> Result<Shell> {
    let data = folder("XDG_DATA_HOME", ".local/share");
    let cache = folder("XDG_CACHE_HOME", ".cache");
    let desktop = Box::new(Desktop(Clipboard::None));
    let mut shell = Shell::new(desktop, &data.to_string_lossy(), &cache.to_string_lossy())
        .with_context(|| format!("cannot open the library in {}", data.display()))?;
    let (w, h, scale) = last_size().unwrap_or((1280, 720, 1.0));
    let _ = size.send((w, h, scale));
    shell.ui.resize(w as i32, h as i32, scale);
    shell.settle();
    shell.ui.canvas.prepare(&mut shell.ui.fonts);
    Ok(shell)
}

fn folder(variable: &str, usual: &str) -> PathBuf {
    let set = std::env::var_os(variable).map(PathBuf::from);
    let set = set.filter(|p| p.is_absolute());
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(usual);
    set.unwrap_or_else(home).join(APP)
}

impl Program {
    fn start(&mut self, events: &ActiveEventLoop) -> Result<Open> {
        let (w, h, scale) = self.size.recv().unwrap_or((1280, 720, 1.0));
        let mut look = Window::default_attributes()
            .with_title(NAME)
            .with_inner_size(LogicalSize::new(w as f32 / scale, h as f32 / scale));
        look = match wayland::ActiveEventLoopExtWayland::is_wayland(events) {
            true => wayland::WindowAttributesExtWayland::with_name(look, APP, APP),
            false => x11::WindowAttributesExtX11::with_name(look, APP, APP),
        };
        let window = Rc::new(events.create_window(look)?);
        let context = softbuffer::Context::new(window.clone());
        let context = context.map_err(|e| anyhow::anyhow!("no way to draw: {e}"))?;
        let surface = Surface::new(&context, window.clone());
        let surface = surface.map_err(|e| anyhow::anyhow!("no way to draw: {e}"))?;
        let shell = self.shell.take().and_then(|s| s.join().ok());
        let mut shell = shell.context("the start failed")??;
        let files = std::mem::take(&mut self.files);
        if !files.is_empty() {
            shell.app.add_files(files);
        }
        // What arrived before anybody listened.
        shell.news();
        Ok(Open {
            shell,
            surface,
            size: window.inner_size(),
            window,
            mouse: PhysicalPosition::default(),
            cursor: Cursor::Arrow,
            writing: false,
            rest: Rest::New,
            voice: Voice::start({
                let proxy = self.proxy.clone();
                move |wish| drop(proxy.send_event(News::Wish(wish)))
            }),
        })
    }
}

impl Open {
    fn clipboard(&self) -> Clipboard {
        match self.window.display_handle().map(|d| d.as_raw()) {
            Ok(RawDisplayHandle::Wayland(d)) => {
                // The connection outlives the clipboard; see `Open`.
                Clipboard::Wayland(unsafe { smithay_clipboard::Clipboard::new(d.display.as_ptr()) })
            }
            _ => x11_clipboard::Clipboard::new()
                .map_or(Clipboard::None, |c| Clipboard::X11(Box::new(c))),
        }
    }

    fn close(&mut self) {
        self.shell.close();
        let scale = self.window.scale_factor() as f32;
        let size = (self.size.width, self.size.height, scale);
        if self.rest != Rest::New && last_size() != Some(size) {
            let _ = db::set_setting("window", &format!("{} {} {}", size.0, size.1, size.2));
        }
    }

    fn point(&self, at: PhysicalPosition<f64>) -> (f32, f32) {
        let scale = self.shell.ui.canvas.scale as f64;
        ((at.x / scale) as f32, (at.y / scale) as f32)
    }

    fn event(&mut self, event: Event) {
        if self.shell.event(event) {
            self.window.request_redraw();
        }
        self.show_cursor();
    }

    fn show_cursor(&mut self) {
        if self.shell.ui.cursor != self.cursor {
            self.cursor = self.shell.ui.cursor;
            self.window.set_cursor(match self.cursor {
                Cursor::Arrow => CursorIcon::Default,
                Cursor::Hand => CursorIcon::Pointer,
                Cursor::Beam => CursorIcon::Text,
            });
        }
    }

    fn paint(&mut self) -> Result<(), softbuffer::SoftBufferError> {
        let (Some(w), Some(h)) = (
            NonZeroU32::new(self.size.width),
            NonZeroU32::new(self.size.height),
        ) else {
            return Ok(());
        };
        let ui = &mut self.shell.ui;
        ui.resize(
            w.get() as i32,
            h.get() as i32,
            self.window.scale_factor() as f32,
        );
        self.shell.settle();
        self.show_cursor();
        // Not before everything has come to rest.
        let soon = Instant::now() + Duration::from_millis(50);
        if self.shell.ui.listen && self.shell.next().is_none_or(|t| t > soon) {
            let origin = self.window.inner_position().unwrap_or_default();
            self.voice.show(&self.shell.ui, (origin.x, origin.y));
        }
        let ui = &mut self.shell.ui;
        let changed = !ui.canvas.changed().is_empty();
        if !changed && self.rest != Rest::Quiet {
            return Ok(());
        }
        self.surface.resize(w, h)?;
        let mut buffer = self.surface.buffer_mut()?;
        if !changed {
            give_back(&mut buffer);
            self.rest = Rest::Resting;
            return Ok(());
        }
        let age = match self.rest {
            Rest::Resting => 0,
            _ => buffer.age() as usize,
        };
        if age == 0 {
            advise(&mut buffer, HUGEPAGE);
        }
        let stride = w.get() as usize;
        let area = ui.canvas.paint(&mut ui.fonts, &mut buffer, stride, age);
        let side = |from: i32, to: i32| NonZeroU32::new((to - from).max(1) as u32);
        let (Some(width), Some(height)) = (side(area.x0, area.x1), side(area.y0, area.y1)) else {
            return Ok(());
        };
        self.window.pre_present_notify();
        buffer.present_with_damage(&[softbuffer::Rect {
            x: area.x0 as u32,
            y: area.y0 as u32,
            width,
            height,
        }])?;
        self.rest = Rest::Painted(Instant::now());
        jobs::begin();
        // Input methods are told where the text is.
        let writing = self.shell.ui.writing;
        if writing.is_some() != self.writing {
            self.writing = writing.is_some();
            self.window.set_ime_allowed(self.writing);
        }
        if let Some(r) = writing {
            let s = self.shell.ui.canvas.scale;
            let at = PhysicalPosition::new(r.x * s, r.y * s);
            let size = PhysicalSize::new(r.w * s, r.h * s);
            self.window.set_ime_cursor_area(at, size);
        }
        Ok(())
    }

    fn key(&mut self, key: KeyEvent) {
        if key.state == ElementState::Released {
            return;
        }
        let code = match &key.logical_key {
            Pressed::Character(c) => c.chars().next().map(Key::Char),
            Pressed::Named(named) => match named {
                NamedKey::Enter => Some(Key::Enter),
                NamedKey::Escape => Some(Key::Escape),
                NamedKey::Tab => Some(Key::Tab),
                NamedKey::Space => Some(Key::Char(' ')),
                NamedKey::ArrowLeft => Some(Key::Left),
                NamedKey::ArrowRight => Some(Key::Right),
                NamedKey::ArrowUp => Some(Key::Up),
                NamedKey::ArrowDown => Some(Key::Down),
                NamedKey::PageUp => Some(Key::PageUp),
                NamedKey::PageDown => Some(Key::PageDown),
                NamedKey::Home => Some(Key::Home),
                NamedKey::End => Some(Key::End),
                NamedKey::Backspace => Some(Key::Backspace),
                NamedKey::Delete => Some(Key::Delete),
                NamedKey::ContextMenu => Some(Key::Char('x')),
                _ => None,
            },
            _ => None,
        };
        let text = key.text.map(|t| t.to_string()).unwrap_or_default();
        if let Some(code) = code {
            self.event(Event::Key(code, text));
        } else if !text.is_empty() && !text.contains(char::is_control) {
            self.event(Event::Commit(text));
        }
    }

    fn window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized(size) => {
                self.size = size;
                self.window.request_redraw();
            }
            WindowEvent::Focused(on) => {
                self.voice.active(on);
                if on {
                    self.shell.back();
                    self.window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => self.window.request_redraw(),
            WindowEvent::ModifiersChanged(m) => {
                let m = m.state();
                self.shell.ui.mods = Mods {
                    ctrl: m.control_key(),
                    alt: m.alt_key(),
                    shift: m.shift_key(),
                    logo: m.super_key(),
                };
            }
            WindowEvent::KeyboardInput { event, .. } => self.key(event),
            WindowEvent::Ime(Ime::Commit(text)) => self.event(Event::Commit(text)),
            WindowEvent::Ime(Ime::Preedit(text, _)) => self.event(Event::Preedit(text)),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = position;
                self.event(Event::Move(0, self.point(position)));
            }
            WindowEvent::CursorLeft { .. } => self.event(Event::Leave),
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Left, ElementState::Pressed) => {
                    self.event(Event::Down(0, self.point(self.mouse)));
                }
                (MouseButton::Left, _) => self.event(Event::Up(0)),
                (MouseButton::Right, ElementState::Pressed) => self.event(Event::Secondary),
                // The mouse's Back button leaves what is open.
                (MouseButton::Back, ElementState::Pressed) => {
                    self.event(Event::Key(Key::Escape, String::new()));
                }
                _ => {}
            },
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let (by, resting) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * NOTCH, y * NOTCH), false),
                    MouseScrollDelta::PixelDelta(d) => (self.point(d), true),
                };
                if by != (0.0, 0.0) {
                    self.event(Event::Wheel(by, resting));
                }
                if phase == TouchPhase::Ended {
                    self.event(Event::WheelEnd);
                    self.window.request_redraw();
                }
            }
            WindowEvent::Touch(touch) => {
                let (finger, at) = (touch.id + 1, self.point(touch.location));
                self.event(match touch.phase {
                    TouchPhase::Started => Event::Down(finger, at),
                    TouchPhase::Moved => Event::Move(finger, at),
                    TouchPhase::Ended => Event::Up(finger),
                    TouchPhase::Cancelled => Event::Cancel,
                });
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.paint() {
                    eprintln!("brenreader: cannot draw: {e}");
                }
            }
            _ => {}
        }
    }
}

impl ApplicationHandler<News> for Program {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        let proxy = self.proxy.clone();
        let _ = jobs::WAKE.set(Box::new(move || {
            let _ = proxy.send_event(News::Replies);
        }));
        match self.start(events) {
            Ok(open) => self.open = Some(open),
            Err(e) => {
                eprintln!("brenreader: {e:#}");
                std::process::exit(1);
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let WindowEvent::CloseRequested = event {
            return events.exit();
        }
        if let Some(open) = &mut self.open {
            open.window_event(event);
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, news: News) {
        let Some(open) = &mut self.open else { return };
        match news {
            News::Replies => open.shell.news(),
            News::Files(files) => {
                if !files.is_empty() {
                    open.shell.close();
                    open.shell.app.add_files(files);
                    open.shell.news();
                }
                open.window.focus_window();
                let look = Some(UserAttentionType::Informational);
                open.window.request_user_attention(look);
            }
            News::Wish(Wish::Listen(on)) => {
                open.shell.ui.listen = on;
                open.shell.news();
            }
            News::Wish(Wish::Press(id)) => open.shell.activate(id),
            News::Wish(Wish::Focus(id)) => {
                open.shell.ui.focus_on(id);
                open.shell.news();
            }
        }
        open.window.request_redraw();
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let Some(open) = &mut self.open else { return };
        if open.rest != Rest::New && !self.clipboard {
            // Takes a while, and nobody needs it before the first frame.
            self.clipboard = true;
            open.shell.ui.system = Box::new(Desktop(open.clipboard()));
        }
        let mut next = open.shell.next();
        if let Rest::Painted(at) = open.rest {
            if at.elapsed() >= QUIET {
                open.rest = Rest::Quiet;
                open.window.request_redraw();
            } else {
                next = Some(next.map_or(at + QUIET, |t| t.min(at + QUIET)));
            }
        }
        if open.shell.next().is_some_and(|t| t <= Instant::now()) {
            open.shell.tick();
            open.window.request_redraw();
            return events.set_control_flow(ControlFlow::Wait);
        }
        events.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// Hands the files to a copy that is running, or listens for later ones.
fn single(files: &[PathBuf]) -> Option<UnixListener> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let path = run?.join(format!("{APP}.sock"));
    if let Ok(mut stream) = UnixStream::connect(&path) {
        use std::os::unix::ffi::OsStrExt;
        let names: Vec<&[u8]> = files.iter().map(|f| f.as_os_str().as_bytes()).collect();
        if stream.write_all(&names.join(&0)).is_ok() {
            std::process::exit(0);
        }
    }
    let _ = std::fs::remove_file(&path);
    UnixListener::bind(&path).ok()
}

fn listen(listener: UnixListener, proxy: EventLoopProxy<News>) {
    use std::os::unix::ffi::OsStringExt;
    for stream in listener.incoming().flatten() {
        let mut names = vec![];
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        if stream.take(1 << 20).read_to_end(&mut names).is_err() {
            continue;
        }
        let names = names.split(|b| *b == 0).filter(|n| !n.is_empty());
        let files = names.map(|n| std::ffi::OsString::from_vec(n.to_vec()).into());
        if proxy.send_event(News::Files(files.collect())).is_err() {
            return;
        }
    }
}

unsafe extern "C" {
    fn madvise(start: *mut std::ffi::c_void, length: usize, advice: i32) -> i32;
    fn mallopt(what: i32, value: i32) -> i32;
    fn malloc_trim(keep: usize) -> i32;
}

/// Memory in large pieces: a new window is filled a third faster.
const HUGEPAGE: i32 = 14;
/// The contents are not needed any more, nor the memory.
const REMOVE: i32 = 9;

/// Of no effect on memory that is not shared, as X11 may have it.
fn advise(buffer: &mut [u32], advice: i32) {
    unsafe { madvise(buffer.as_mut_ptr().cast(), size_of_val(buffer), advice) };
}

fn give_back(buffer: &mut [u32]) {
    advise(buffer, REMOVE);
    #[cfg(target_env = "gnu")]
    unsafe {
        malloc_trim(0);
    }
}

/// Has all threads share one heap, and gives large blocks back when they are
/// freed: less memory, and no page by page growth on the threads.
fn save_memory() {
    const ARENA_MAX: i32 = -8;
    const MMAP_THRESHOLD: i32 = -3;
    #[cfg(target_env = "gnu")]
    unsafe {
        mallopt(ARENA_MAX, 4);
        mallopt(MMAP_THRESHOLD, 256 << 10);
    }
}

fn main() {
    save_memory();
    let mut files = vec![];
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("--version") => return println!("{NAME} {}", env!("CARGO_PKG_VERSION")),
            Some("--help") => return println!("Usage: brenreader [FILE]..."),
            _ => files.push(std::path::absolute(&arg).unwrap_or(arg.into())),
        }
    }
    let listener = single(&files);
    let (sender, size) = channel();
    let shell = std::thread::Builder::new()
        .spawn(move || prepare(sender))
        .ok();
    let events = match EventLoop::with_user_event().build() {
        Ok(events) => events,
        Err(e) => {
            eprintln!("brenreader: no Wayland or X11 display: {e}");
            std::process::exit(1);
        }
    };
    let proxy = events.create_proxy();
    if let Some(listener) = listener {
        let proxy = proxy.clone();
        std::thread::spawn(move || listen(listener, proxy));
    }
    let mut program = Program {
        proxy,
        files,
        shell,
        size,
        open: None,
        clipboard: false,
    };
    let end = events.run_app(&mut program);
    // The window was closed, or the desktop went away.
    if let Some(open) = &mut program.open {
        open.close();
    }
    jobs::finish();
    sync::last();
    db::tidy();
    if let Err(e) = end {
        eprintln!("brenreader: {e}");
        std::process::exit(1);
    }
}
