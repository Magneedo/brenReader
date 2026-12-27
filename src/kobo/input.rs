//! Fingers, buttons, the cover and the way the reader is held, as the
//! kernel tells them.

use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

use brenreader::ui::Event;
use libc::c_long;

use super::path;

#[derive(Clone, Debug)]
pub enum Input {
    Touch(Event),
    /// A page button went down: on or back, and whether it is being held.
    Turn(isize, bool),
    /// A page button was let go.
    Rest,
    Power(bool),
    /// The cover was closed or opened.
    Cover(bool),
    /// Held another way: the rotation of the screen that suits it.
    Held(u8),
}

/// A finger: its number, where it is, and whether that is news.
struct Finger {
    id: i32,
    at: [i32; 2],
    down: bool,
    news: bool,
}

struct Device {
    file: File,
    /// Whether it says which finger it goes on about.
    slots: bool,
    now: i32,
    fingers: Vec<Finger>,
}

pub struct Inputs {
    devices: Vec<Device>,
    /// How the screen lies, and its size and the points of the interface.
    pub rotation: u8,
    pub size: (usize, usize),
    pub scale: f32,
}

const KEY: u16 = 1;
const ABS: u16 = 3;
const MISC: u16 = 4;

/// Fingers seen, for the interface; 0 is a mouse there.
fn number(id: i32) -> u64 {
    id as u64 + 1
}

/// Where a finger is on the screen. The digitizer lies across it.
fn place([x, y]: [i32; 2], rotation: u8, (w, h): (usize, usize)) -> (f32, f32) {
    let (w, h) = (w as i32 - 1, h as i32 - 1);
    let (x, y) = match rotation {
        0 => (x, y),
        1 => (y, h - x),
        2 => (w - x, h - y),
        _ => (w - y, x),
    };
    (x as f32, y as f32)
}

impl Device {
    fn finger(&mut self) -> &mut Finger {
        let id = self.now;
        let at = self.fingers.iter().position(|f| f.id == id);
        let at = at.unwrap_or_else(|| {
            self.fingers.push(Finger {
                id,
                at: [0; 2],
                down: false,
                news: false,
            });
            self.fingers.len() - 1
        });
        &mut self.fingers[at]
    }

    /// Takes one message in.
    fn take(&mut self, kind: u16, code: u16, value: i32, all: &mut Vec<Input>, view: &View) {
        match (kind, code) {
            (ABS, 0x2f) => self.now = value,
            (ABS, 0x39) if value < 0 => self.lift(all, |f, now| f.id == now),
            (ABS, 0x39) => {
                if !self.slots {
                    self.now = value;
                }
                self.finger().news = true;
            }
            (ABS, 0x35 | 0x36) => {
                let finger = self.finger();
                finger.at[code as usize - 0x35] = value;
                finger.news = true;
            }
            (KEY, 330) if value == 0 => self.lift(all, |_, _| true),
            (KEY, 193 | 194) => all.push(match value {
                0 => Input::Rest,
                _ => {
                    // The upper button, or the left one, goes back.
                    let turned = matches!(view.rotation, 0 | 3);
                    let on = (code == 194) != turned;
                    Input::Turn(if on { 1 } else { -1 }, value == 2)
                }
            }),
            (KEY, 116) if value < 2 => all.push(Input::Power(value == 1)),
            (KEY, 35 | 59) if value < 2 => all.push(Input::Cover(value == 1)),
            (MISC, 3) => {
                let rotation = match value {
                    0x17 => 3,
                    0x18 => 1,
                    0x19 => 0,
                    0x1a => 2,
                    _ => return,
                };
                all.push(Input::Held(rotation));
            }
            // The end of a message.
            (0, 0) => {
                if !self.slots {
                    // Tells about every finger every time.
                    self.lift(all, |f, _| !f.news);
                }
                for f in self.fingers.iter_mut().filter(|f| f.news) {
                    let (x, y) = place(f.at, view.rotation, view.size);
                    let (id, at) = (number(f.id), (x / view.scale, y / view.scale));
                    all.push(Input::Touch(match f.down {
                        true => Event::Move(id, at),
                        false => Event::Down(id, at),
                    }));
                    (f.down, f.news) = (true, false);
                }
            }
            _ => {}
        }
    }

    fn lift(&mut self, all: &mut Vec<Input>, which: impl Fn(&Finger, i32) -> bool) {
        let now = self.now;
        self.fingers.retain(|f| {
            let gone = which(f, now);
            if gone && f.down {
                all.push(Input::Touch(Event::Up(number(f.id))));
            }
            !gone
        });
    }
}

struct View {
    rotation: u8,
    size: (usize, usize),
    scale: f32,
}

/// Whether a device numbers its fingers.
fn slots(file: &File) -> bool {
    // EVIOCGABS: value, least, most and three more.
    let mut about = [0i32; 6];
    let ask: u32 = 0x8018_4540 + 0x2f;
    let told = unsafe { libc::ioctl(file.as_raw_fd(), ask as _, &mut about) };
    told >= 0 && about[2] > 0
}

impl Inputs {
    pub fn open() -> Inputs {
        let entries = std::fs::read_dir(path("/dev/input"));
        let mut names: Vec<_> = entries.into_iter().flatten().flatten().collect();
        names.retain(|n| n.file_name().to_string_lossy().starts_with("event"));
        names.sort_by_key(|n| n.file_name());
        let open = |name: std::fs::DirEntry| {
            let mut how = std::fs::OpenOptions::new();
            // Writing too: a pipe in a test then never ends.
            how.read(true).write(true).custom_flags(libc::O_NONBLOCK);
            let file = how.open(name.path()).ok()?;
            Some(Device {
                slots: slots(&file),
                file,
                now: 0,
                fingers: vec![],
            })
        };
        Inputs {
            devices: names.into_iter().filter_map(open).collect(),
            rotation: 1,
            size: (0, 0),
            scale: 1.0,
        }
    }

    pub fn files(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.devices.iter().map(|d| d.file.as_raw_fd())
    }

    /// Everything that happened since the last time.
    pub fn read(&mut self) -> Vec<Input> {
        const TIME: usize = 2 * size_of::<c_long>();
        const SIZE: usize = TIME + 8;
        let view = View {
            rotation: self.rotation,
            size: self.size,
            scale: self.scale,
        };
        let mut all = vec![];
        let mut bytes = [0; SIZE * 64];
        for device in &mut self.devices {
            while let Ok(count) = device.file.read(&mut bytes)
                && count >= SIZE
            {
                for one in bytes[..count].as_chunks::<SIZE>().0 {
                    let one = &one[TIME..];
                    let kind = u16::from_ne_bytes([one[0], one[1]]);
                    let code = u16::from_ne_bytes([one[2], one[3]]);
                    let value = i32::from_ne_bytes([one[4], one[5], one[6], one[7]]);
                    device.take(kind, code, value, &mut all, &view);
                }
            }
        }
        all
    }

    /// Forgets fingers that were there: the screen turned, or slept.
    pub fn reset(&mut self) {
        self.devices.iter_mut().for_each(|d| d.fingers.clear());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(slots: bool, messages: &[(u16, u16, i32)]) -> Vec<String> {
        let mut device = Device {
            file: File::open("/dev/null").unwrap(),
            slots,
            now: 0,
            fingers: vec![],
        };
        let view = View {
            rotation: 1,
            size: (1264, 1680),
            scale: 2.0,
        };
        let mut all = vec![];
        for (kind, code, value) in messages {
            device.take(*kind, *code, *value, &mut all, &view);
        }
        all.iter().map(|i| format!("{i:?}")).collect()
    }

    #[test]
    fn follows_fingers() {
        let end = (0, 0, 0);
        // One finger, by its number each time, gone when nothing is said.
        let one = [(ABS, 0x39, 0), (ABS, 0x35, 1679), (ABS, 0x36, 100), end];
        let two = [(ABS, 0x39, 0), (ABS, 0x35, 1479), (ABS, 0x36, 100), end];
        let all = told(false, &[&one[..], &two, &[end]].concat());
        let down = "Touch(Down(1, (50.0, 0.0)))";
        let moved = "Touch(Move(1, (50.0, 100.0)))";
        assert_eq!(all, [down, moved, "Touch(Up(1))"]);
        // Two of them in slots; what did not change is not said again.
        let all = told(
            true,
            &[
                &one[..],
                &[(ABS, 0x2f, 1), (ABS, 0x39, 8), (ABS, 0x35, 679)],
                &[(ABS, 0x36, 0), end, (ABS, 0x2f, 0), (ABS, 0x39, -1), end],
                &[(ABS, 0x2f, 1), (ABS, 0x36, 20), end, (KEY, 330, 0), end],
            ]
            .concat(),
        );
        let second = "Touch(Down(2, (0.0, 500.0)))";
        let moved = "Touch(Move(2, (10.0, 500.0)))";
        assert_eq!(all, [down, second, "Touch(Up(1))", moved, "Touch(Up(2))"]);
    }

    #[test]
    fn turns_with_the_screen() {
        // The corner that is at the top left when upright.
        let corner = [1679, 0];
        assert_eq!(place(corner, 1, (1264, 1680)), (0.0, 0.0));
        assert_eq!(place(corner, 3, (1264, 1680)), (1263.0, 1679.0));
        assert_eq!(place(corner, 0, (1680, 1264)), (1679.0, 0.0));
        assert_eq!(place(corner, 2, (1680, 1264)), (0.0, 1263.0));
    }
}
