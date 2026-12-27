//! Wi-Fi, on only while something needs it. The driver, wpa_supplicant and
//! dhcpcd are the Kobo's own.

use std::fmt::Write as _;
use std::io::Write as _;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::{fs, thread};

use anyhow::{Context, Result, bail};
use brenreader::app::App;
use brenreader::app::device::{Link, Network};
use brenreader::{db, jobs, web};

use super::{path, trace};

const CARD: &str = "wlan0";
const DRIVERS: &str = "/drivers/mt8113t-ntx/mt66xx";
const MODULES: [&str; 4] = [
    "wmt_drv",
    "wmt_chrdev_wifi",
    "wmt_cdev_bt",
    "wlan_drv_gen4m",
];
const POWER: &str = "/dev/wmtWifi";
/// What Kobo's software tells the chip before it is switched on, and after it
/// was switched off.
const CHIP: &str = "/proc/driver/wmt_dbg";
const UNLOCK: &str = "0xDB9DB9";
const CORE: &str = "/dev/stpwmt";
/// Where wpa_supplicant listens.
const CONTROL: &str = "/var/run/wpa_supplicant";
/// Networks the Kobo knew before.
const OLD: [&str; 2] = [
    "/mnt/onboard/.kobo/wpa_supplicant.conf",
    "/etc/wpa_supplicant/wpa_supplicant.conf",
];

#[derive(Default)]
struct State {
    /// The card has power and wpa_supplicant runs.
    powered: bool,
    online: bool,
    /// How often it came up.
    count: u32,
    /// Not tried again before this, when there was no network.
    pause: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    powered: false,
    online: false,
    count: 0,
    pause: None,
});
/// Whether it may come on by itself.
static ALLOWED: Mutex<bool> = Mutex::new(false);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn allow(yes: bool) {
    *ALLOWED.lock().unwrap_or_else(|e| e.into_inner()) = yes;
}

fn allowed() -> bool {
    *ALLOWED.lock().unwrap_or_else(|e| e.into_inner())
}

fn tell(link: Link) {
    jobs::reply(move |app: &mut App| app.device.link = link);
}

fn networks() -> PathBuf {
    db::data_dir().join("wifi.conf")
}

/// Runs one of the Kobo's programs to its end.
fn run(program: &str, with: &[&str]) -> Result<()> {
    trace(|| format!("{program} {}", with.join(" ")));
    let mut command = Command::new(program);
    command.args(with).stdin(Stdio::null());
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let status = command.status().with_context(|| program.to_string())?;
    if !status.success() {
        bail!("{program}: {status}");
    }
    Ok(())
}

/// Looks at something again and again, for some time at most.
fn until<T>(seconds: u64, mut look: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(found) = look() {
            return Some(found);
        }
        if Instant::now() > end {
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Asks wpa_supplicant for something.
fn ask(what: &str) -> Result<String> {
    static OWN: OnceLock<PathBuf> = OnceLock::new();
    static ASKING: Mutex<()> = Mutex::new(());
    let _asking = ASKING.lock().unwrap_or_else(|e| e.into_inner());
    let own = OWN.get_or_init(|| format!("/tmp/brenreader-{}", std::process::id()).into());
    let _ = fs::remove_file(own);
    let socket = UnixDatagram::bind(own)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.connect(format!("{}/{CARD}", path(CONTROL)))?;
    socket.send(what.as_bytes())?;
    let mut answer = vec![0; 64 << 10];
    let size = socket.recv(&mut answer)?;
    Ok(String::from_utf8_lossy(&answer[..size]).trim().to_string())
}

/// What `status` or a network says about `key`.
fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut lines = text.lines().filter_map(|l| l.trim().split_once('='));
    lines.find(|l| l.0 == key).map(|l| l.1)
}

/// A name with everything but plain letters written as `\xNN`.
fn plain(name: &str) -> Vec<u8> {
    let (mut out, mut rest) = (vec![], name.as_bytes());
    while let [c, after @ ..] = rest {
        rest = after;
        let hex = |d: &[u8]| u8::from_str_radix(std::str::from_utf8(d).ok()?, 16).ok();
        match (c, after) {
            (b'\\', [b'x', a, b, more @ ..]) if hex(&[*a, *b]).is_some() => {
                out.extend(hex(&[*a, *b]));
                rest = more;
            }
            (b'\\', [c, more @ ..]) => {
                out.push(match c {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'e' => 27,
                    c => *c,
                });
                rest = more;
            }
            _ => out.push(*c),
        }
    }
    out
}

/// The networks in an answer to a scan, the strongest first; `known` has those
/// that were joined before.
fn found(answer: &str, known: &str) -> Vec<Network> {
    let mut all: Vec<Network> = vec![];
    for line in answer.lines().skip(1) {
        let parts: Vec<&str> = line.splitn(5, '\t').collect();
        let [_, _, signal, flags, name] = parts[..] else {
            continue;
        };
        let name = String::from_utf8_lossy(&plain(name)).into_owned();
        if name.trim_matches('\0').is_empty() || flags.contains("EAP") {
            continue;
        }
        // From -100 dB, nothing, to -50, as good as it gets.
        let signal: i32 = signal.parse().unwrap_or(-100);
        let strength = ((signal + 100) * 2).clamp(0, 100) as u8;
        let locked = ["WPA", "WEP", "SAE"].iter().any(|k| flags.contains(k));
        match all.iter_mut().find(|n| n.name == name) {
            Some(n) => n.strength = n.strength.max(strength),
            None => all.push(Network {
                known: named(known, &name).is_some(),
                name,
                strength,
                locked,
            }),
        }
    }
    all.sort_by_key(|n| std::cmp::Reverse(n.strength));
    all
}

/// A name as it is written without quotes.
fn hex(name: &str) -> String {
    let mut hex = String::new();
    for b in name.as_bytes() {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// A network as wpa_supplicant reads it.
fn block(name: &str, password: &str) -> Result<String> {
    let hex = hex(name);
    let key = match password.len() {
        0 => "key_mgmt=NONE".to_string(),
        64 if password.bytes().all(|b| b.is_ascii_hexdigit()) => format!("psk={password}"),
        // It looks for the last quote, so one inside does no harm.
        8..=63 if password.bytes().all(|b| (32..127).contains(&b)) => format!("psk=\"{password}\""),
        _ => bail!("A Wi-Fi password has 8 to 63 letters."),
    };
    Ok(format!("network={{\n\tssid={hex}\n\t{key}\n}}\n"))
}

/// The networks in a file, each as it is written there.
fn blocks(file: &str) -> Vec<&str> {
    let mut all = vec![];
    let mut rest = file;
    while let Some(start) = rest.find("network={") {
        let Some(end) = rest[start..].find("\n}") else {
            break;
        };
        all.push(&rest[start..start + end + 2]);
        rest = &rest[start + end + 2..];
    }
    all
}

/// Whether a network in a file is the one of that name.
fn is(block: &str, name: &str) -> bool {
    let id = value(block, "ssid");
    id.is_some_and(|id| id.eq_ignore_ascii_case(&hex(name)) || *id == *format!("\"{name}\""))
}

fn named<'a>(file: &'a str, name: &str) -> Option<&'a str> {
    blocks(file).into_iter().find(|block| is(block, name))
}

/// `file` with a network added, or put in the place of the one of that name.
fn with(file: &str, name: &str, new: &str) -> String {
    let mut out = String::new();
    for old in blocks(file) {
        if !is(old, name) {
            out += old;
            out += "\n";
        }
    }
    out + new
}

/// The file with the networks; the first time with those of the Kobo.
fn prepare() -> Result<PathBuf> {
    let file = networks();
    if !file.exists() {
        let mut known = String::new();
        for old in OLD {
            for one in blocks(&fs::read_to_string(path(old)).unwrap_or_default()) {
                known += one;
                known += "\n";
            }
        }
        fs::write(&file, known)?;
    }
    Ok(file)
}

/// Tells a device something. One that is not there yet must not become a file.
fn write(device: &str, what: &str) -> std::io::Result<()> {
    let mut device = fs::OpenOptions::new().write(true).open(path(device))?;
    device.write_all(what.as_bytes())
}

/// Switches the card on or off, as Kobo's software does.
fn switch(on: bool) -> Result<()> {
    let tell = |what: &str| {
        let _ = write(CHIP, UNLOCK).and_then(|()| write(CHIP, what));
    };
    if on {
        tell("7 9 1");
    }
    write(POWER, if on { "1" } else { "0" }).context("the Wi-Fi chip")?;
    if !on {
        tell("7 9 0");
    }
    Ok(())
}

/// Loads what of the driver is not there yet; some of it may have failed the
/// last time.
fn load() -> Result<()> {
    let loaded = fs::read_to_string(path("/proc/modules")).unwrap_or_default();
    for module in MODULES {
        if !loaded.lines().any(|l| l.split(' ').next() == Some(module)) {
            run("insmod", &[&path(&format!("{DRIVERS}/{module}.ko"))])?;
        }
    }
    // Tells the driver which chip it is, which has it make this device. Then
    // it tries to load what is loaded, and fails.
    if !Path::new(&path(CORE)).exists() {
        let _ = run("wmt_loader", &[]);
    }
    // Gives the chip its firmware whenever that is switched on, also after
    // this program has ended.
    if run("pidof", &["wmt_launcher"]).is_err() {
        run("sh", &["-c", "wmt_launcher -p /lib/firmware &"])?;
    }
    Ok(())
}

/// Gives the card power and has it look for the networks in `file`.
fn power_on(state: &mut State, file: &Path) -> Result<()> {
    if state.powered {
        return Ok(());
    }
    load()?;
    let card = path(&format!("/sys/class/net/{CARD}"));
    // It does not take that while its firmware is on the way.
    until(8, || switch(true).ok()).context("The Wi-Fi chip does not start.")?;
    if until(8, || fs::exists(&card).ok().filter(|e| *e)).is_none() {
        bail!("The Wi-Fi chip does not answer.");
    }
    run("ifconfig", &[CARD, "up"])?;
    let file = file.to_string_lossy();
    let control = path(CONTROL);
    // One left by a reader that ended by itself would keep others out.
    if ask("TERMINATE").is_ok() {
        let _ = run("dhcpcd", &["-k", CARD]);
        let there = || fs::exists(format!("{control}/{CARD}")).unwrap_or(false);
        until(2, || (!there()).then_some(()));
    }
    run(
        "wpa_supplicant",
        &[
            "-B", "-D", "nl80211", "-i", CARD, "-c", &file, "-C", &control,
        ],
    )?;
    state.powered = true;
    Ok(())
}

fn come_up(state: &mut State, file: &Path) -> Result<String> {
    power_on(state, file)?;
    let joined = || {
        let status = ask("STATUS").ok()?;
        let name = value(&status, "ssid")?.to_string();
        (value(&status, "wpa_state") == Some("COMPLETED")).then_some(name)
    };
    let Some(name) = until(15, joined) else {
        bail!("No known network is near.");
    };
    // Goes on by itself once there is an address.
    run("dhcpcd", &["-t", "15", "-w", CARD]).context("The network gives no address.")?;
    Ok(String::from_utf8_lossy(&plain(&name)).into_owned())
}

/// Brings the network up if it is not, which takes some seconds, and tells
/// how often it came up. None when there is none, or it is switched off.
pub fn online() -> Option<u32> {
    let mut state = state();
    if state.online {
        return Some(state.count);
    }
    if !allowed() || state.pause.is_some_and(|p| p > Instant::now()) {
        return None;
    }
    prepare().and_then(|file| up(&mut state, &file)).ok()
}

/// Brings the network up with one of those in `file`.
fn up(state: &mut State, file: &Path) -> Result<u32> {
    let start = Instant::now();
    tell(Link::Joining);
    match come_up(state, file) {
        Ok(name) => {
            trace(|| format!("online after {} ms", start.elapsed().as_millis()));
            (state.online, state.pause) = (true, None);
            state.count += 1;
            tell(Link::On(name));
            // Its time without use begins now.
            web::used();
            Ok(state.count)
        }
        Err(e) => {
            trace(|| format!("no network: {e:#}"));
            power_off(state);
            state.pause = Some(Instant::now() + Duration::from_secs(30));
            tell(Link::Failed(e.to_string()));
            Err(e)
        }
    }
}

fn power_off(state: &mut State) {
    if state.online {
        let _ = run("dhcpcd", &["-k", CARD]);
    }
    if state.powered {
        let _ = ask("TERMINATE");
        let _ = run("ifconfig", &[CARD, "down"]);
    }
    let _ = switch(false);
    (state.powered, state.online) = (false, false);
}

pub fn is_on() -> bool {
    // Somebody who holds it is bringing it up.
    STATE.try_lock().map_or(true, |s| s.powered)
}

/// Switches it off. Waits for whoever is bringing it up.
pub fn off() {
    end(&mut state());
}

/// Switches it off when nothing used it for this long. One that somebody is
/// bringing up is about to be used.
pub fn rest(unused: Duration) {
    if let Ok(mut state) = STATE.try_lock()
        && web::quiet() >= unused
    {
        end(&mut state);
    }
}

fn end(state: &mut State) {
    if state.powered {
        power_off(state);
        tell(Link::Resting);
    }
    state.pause = None;
}

/// The networks around.
pub fn scan() -> Result<Vec<Network>> {
    let mut state = state();
    let known = prepare().and_then(|file| {
        power_on(&mut state, &file)?;
        Ok(fs::read_to_string(&file)?)
    });
    let known = match known {
        Ok(known) => known,
        Err(e) => {
            power_off(&mut state);
            return Err(e);
        }
    };
    until(5, || ask("SCAN").ok().filter(|a| a == "OK"));
    thread::sleep(Duration::from_secs(3));
    Ok(found(&ask("SCAN_RESULTS")?, &known))
}

/// Goes to a network, and remembers it once that worked: a wrong password
/// would only be tried again and again. Without a password it takes the one
/// from before.
pub fn join(name: &str, password: Option<&str>) -> Result<()> {
    let file = prepare()?;
    let known = fs::read_to_string(&file)?;
    let one = match password {
        Some(password) => block(name, password)?,
        None => {
            let known = named(&known, name).context("This network is not known.")?;
            format!("{known}\n")
        }
    };
    let all = with(&known, name, &one);
    // Alone at first, or another one that is near would do as well.
    let new = file.with_extension("new");
    fs::write(&new, one)?;
    let mut state = state();
    power_off(&mut state);
    let joined = up(&mut state, &new);
    if joined.is_ok() {
        fs::write(&new, all)?;
        return Ok(fs::rename(&new, &file)?);
    }
    // The others can be tried at once.
    state.pause = None;
    let _ = fs::remove_file(&new);
    bail!("{name}: no connection. Is the password right?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_scan() {
        let answer = "bssid / frequency / signal level / flags / ssid\n\
            aa\t2412\t-71\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            ab\t5180\t-52\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            ac\t2412\t-90\t[ESS]\tCaf\\xc3\\xa9 \\\\ \\\"1\\\"\n\
            ad\t2412\t-40\t[WPA2-EAP-CCMP][ESS]\tOffice\n\
            ae\t2412\t-40\t[ESS]\t\\x00\\x00\n";
        let all = found(answer, "network={\n\tssid=\"Home\"\n}\n");
        let told: Vec<_> = all
            .iter()
            .map(|n| (&*n.name, n.strength, n.locked, n.known))
            .collect();
        let open = ("Café \\ \"1\"", 20, false, false);
        assert_eq!(told, [("Home", 96, true, true), open]);
    }

    #[test]
    fn keeps_networks() {
        let old = "ctrl_interface=/x\nnetwork={\n\tssid=\"Home\"\n\tpsk=\"a}b\"\n}\n\
            network={\n\tssid=\"Work\"\n\tkey_mgmt=NONE\n}\n";
        let with = |file: &str, name, password| with(file, name, &block(name, password).unwrap());
        let new = with(old, "Home", "new \"password\"");
        let all = blocks(&new);
        assert_eq!(all.len(), 2);
        assert_eq!(value(all[0], "ssid"), Some("\"Work\""));
        assert_eq!(value(all[1], "ssid"), Some("486f6d65"));
        assert_eq!(value(all[1], "psk"), Some("\"new \"password\"\""));
        assert_eq!(named(&new, "Home"), Some(all[1]));
        assert_eq!(named(&new, "Work"), Some(all[0]));
        assert_eq!(named(&new, "Other"), None);
        // Once more, under the name it has now.
        assert_eq!(blocks(&with(&new, "Home", "")).len(), 2);
        assert!(block("Home", "short").is_err());
        assert!(block("Home", "a\nnetwork={x").is_err());
    }
}
