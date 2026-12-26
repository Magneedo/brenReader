//! Light, battery, clock and sleep.

use std::fs;
use std::process::Command;

use anyhow::{Context, Result};

use super::{path, trace};

const LIGHT: &str = "/sys/class/backlight/mxc_msp430.0/brightness";
/// Beside the power button. The kernel has it blink from the start until
/// somebody says otherwise.
const LAMPS: [&str; 2] = ["LED", "bd71828-green-led"];
/// 10 is the coldest here.
const COLOR: &str = "/sys/class/backlight/lm3630a_led/color";
/// Kobo's version 6 gave it another name.
const BATTERIES: [&str; 2] = ["battery", "bd71827_bat"];
const ALARM: &str = "/sys/class/rtc/rtc0/wakealarm";
/// How often something wanted the reader awake.
const WAKES: &str = "/sys/power/wakeup_count";

fn write(name: &str, value: &str) -> Result<()> {
    trace(|| format!("{name} = {value}"));
    fs::write(path(name), value).with_context(|| name.to_string())
}

/// Has the lamp beside the power button stop blinking.
pub fn settle() {
    for lamp in LAMPS {
        let name = format!("/sys/class/leds/{lamp}/brightness");
        if fs::exists(path(&name)).unwrap_or(false) {
            let _ = write(&name, "0");
        }
    }
}

/// The light as it was last set: percent, and warmth of ten, which only
/// takes hold while there is light.
#[derive(Default)]
pub struct Light {
    percent: Option<u8>,
    warmth: Option<u8>,
}

impl Light {
    pub fn set(&mut self, percent: u8, warmth: u8) {
        let (percent, warmth) = (percent.min(100), warmth.min(10));
        if percent > 0 && self.warmth.replace(warmth) != Some(warmth) {
            let _ = write(COLOR, &(10 - warmth).to_string());
        }
        if self.percent.replace(percent) != Some(percent) {
            let _ = write(LIGHT, &percent.to_string());
        }
    }
}

/// Percent, and whether it is plugged in.
pub fn battery() -> Option<(u8, bool)> {
    BATTERIES.iter().find_map(|name| {
        let read = |what: &str| {
            let name = path(&format!("/sys/class/power_supply/{name}/{what}"));
            fs::read_to_string(name).ok()
        };
        let percent = read("capacity")?.trim().parse().ok()?;
        // Full and still plugged in is no less a way to hang the kernel.
        let plugged = read("status").is_some_and(|s| s.trim() != "Discharging");
        Some((percent, plugged))
    })
}

/// Has the kernel put its parts to sleep, or wake them; between that and
/// [`suspend`] it needs two seconds.
pub fn prepare(sleep: bool) -> Result<()> {
    write("/sys/power/state-extended", if sleep { "1" } else { "0" })
}

/// To be asked before the last look at the buttons and the cover.
pub fn wakes() -> Option<String> {
    let count = fs::read_to_string(path(WAKES)).ok()?;
    Some(count.trim().to_string())
}

/// Sleeps until a button, the cover or the clock wakes the reader; not when
/// one of them did since `wakes`. Never while it is plugged in: the kernel
/// would hang.
pub fn suspend(alarm: Option<i64>, wakes: Option<String>) -> Result<()> {
    let _ = write(ALARM, "0");
    if let Some(at) = alarm {
        let _ = write(ALARM, &at.to_string());
    }
    unsafe { libc::sync() };
    if let Some(wakes) = wakes {
        write(WAKES, &wakes)?;
    }
    write("/sys/power/state", "mem")
}

/// Sets the clock, and the one that runs on while the reader is off.
pub fn set_clock(at: i64) {
    trace(|| format!("the clock should say {at}"));
    let time = libc::timespec {
        tv_sec: at as _,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &time) } == 0 {
        let _ = Command::new("hwclock").args(["-w", "-u"]).status();
    }
}
