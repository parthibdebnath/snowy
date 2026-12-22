//! `snowy remote`: a call from elsewhere, such as a phone, whose microphone is used in place of the
//! usual one. The program that starts it writes sound to its input and reads what happens from its
//! output, one JSON object a line. docs/REMOTE.md describes both.
//!
//! The recogniser connects to a socket here for as long as it listens, so `{"mic":true}` and
//! `{"mic":false}` say exactly when sound is wanted. Whichever side ends first ends the other.

use crate::config;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PREFIX: &str = "snowy-remote-";
/// Raised when the lines or the sound change in a way that needs the other side to change.
const VERSION: u32 = 1;

fn tell(v: Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{v}").and_then(|_| out.flush()).is_err() {
        std::process::exit(0);
    }
}

fn end(how: &str, why: &str) -> ! {
    tell(json!({"end": how, "why": why}));
    std::process::exit(if matches!(how, "locked" | "failed") { 1 } else { 0 })
}

/// Whether the screen is locked. A call must not do what the shortcut could not.
pub fn locked() -> bool {
    let said = |c: &mut Command| c.stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    let savers = [("cinnamon", "org.cinnamon.ScreenSaver", "/org/cinnamon/ScreenSaver"), ("gnome", "org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
        ("mate", "org.mate.ScreenSaver", "/org/mate/ScreenSaver"), ("xfce", "org.xfce.ScreenSaver", "/org/xfce/ScreenSaver"),
        ("kde", "org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver")];
    let known = savers.iter().find(|s| desktop.contains(s.0));
    // Services started for the user may not know the desktop, so then all of them are asked.
    let asked = savers.iter().filter(|s| known.is_none_or(|k| k.0 == s.0));
    asked.into_iter().any(|(_, name, path)| {
        said(Command::new("busctl").args(["--user", "--auto-start=no", "--timeout=2", "call", name, path, name, "GetActive"])) == "b true"
    }) || known.is_none_or(|k| k.0 != "cinnamon") && {
        // Other lockers tell the login manager.
        let id = std::env::var("XDG_SESSION_ID").unwrap_or_else(|_| "auto".into());
        said(Command::new("loginctl").args(["show-session", &id, "-p", "LockedHint", "--value"])) == "yes"
    }
}

/// Starts the panel, hidden, outside the caller's own service: it outlives the call.
fn start_panel() -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new("systemd-run");
    c.args(["--user", "--quiet", "--collect", "-p", "KillMode=process"]);
    for k in ["DISPLAY", "XAUTHORITY", "XDG_CURRENT_DESKTOP", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"] {
        if std::env::var_os(k).is_some() {
            c.args(["-E", k]);
        }
    }
    let quiet = |c: &mut Command| {
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    };
    quiet(c.arg(&me).arg("idle"));
    if c.status().is_ok_and(|s| s.success()) {
        return Ok(());
    }
    let mut c = Command::new("setsid");
    quiet(c.arg("-f").arg(&me).arg("idle"));
    c.status().map(|_| ()).map_err(|e| e.to_string())
}

fn panel() -> Result<UnixStream, String> {
    let open = || UnixStream::connect(config::socket_path()).ok();
    if let Some(s) = open() {
        return Ok(s);
    }
    start_panel()?;
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(s) = open() {
            return Ok(s);
        }
        if Instant::now() > until {
            return Err("Snowy did not start.".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Like pressing the shortcut again, during a call.
fn press() -> ! {
    let ok = crate::send(json!({"do": "press"})).is_some_and(|v| v["ok"] == true);
    std::process::exit(if ok { 0 } else { 1 })
}

pub fn run(args: &[String]) {
    match args.first().map(String::as_str) {
        None => {}
        Some("press") => press(),
        Some(_) => {
            eprintln!("usage: snowy remote [press]");
            std::process::exit(2);
        }
    }
    tell(json!({"snowy": VERSION}));
    if !config::has_speech() {
        end("failed", "Speech recognition is not installed on the computer.");
    }
    if locked() {
        end("locked", "The computer is locked.");
    }
    let path = config::runtime_dir().join(format!("{PREFIX}{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let failed = |e: String| -> ! { end("failed", &e) };
    let door = UnixListener::bind(&path).unwrap_or_else(|e| failed(e.to_string()));
    let mut call = panel().unwrap_or_else(|e| {
        let _ = std::fs::remove_file(&path);
        failed(e)
    });

    let ear: Arc<Mutex<Option<UnixStream>>> = Arc::default();
    let listening = ear.clone();
    std::thread::spawn(move || {
        for conn in door.incoming().flatten() {
            let Ok(writer) = conn.try_clone() else { continue };
            // A recogniser that has stopped reading must not hold up the sound that follows.
            let _ = writer.set_write_timeout(Some(Duration::from_secs(1)));
            *listening.lock().unwrap() = Some(writer);
            tell(json!({"mic": true}));
            if locked() {
                end("locked", "The computer is locked.");
            }
            let _ = (&conn).read(&mut [0]);
            *listening.lock().unwrap() = None;
            tell(json!({"mic": false}));
        }
    });

    if writeln!(call, "{}", json!({"do": "remote", "mic": path})).is_err() {
        failed("Snowy did not answer.".into());
    }
    std::thread::spawn(move || {
        for line in BufReader::new(call).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(how) = v["end"].as_str() {
                end(how, v["why"].as_str().unwrap_or(""));
            }
            tell(v);
        }
        end("failed", "Snowy closed.");
    });

    // Samples are two bytes. One may be split between reads, and the recogniser may join at any time.
    let (mut buf, mut kept) = ([0u8; 4096], 0);
    let mut sound = std::io::stdin().lock();
    while let Ok(n @ 1..) = sound.read(&mut buf[kept..]) {
        let have = kept + n;
        let whole = have & !1;
        let mut to = ear.lock().unwrap();
        if to.as_mut().is_some_and(|s| s.write_all(&buf[..whole]).is_err()) {
            *to = None;
        }
        drop(to);
        buf[0] = buf[have - 1];
        kept = have - whole;
    }
    // The caller has hung up. The panel notices, and removes the socket.
}

/// The recogniser's end: 48 kHz mono 16-bit sound, given on at 16 kHz until `take` says to stop.
pub fn stream(path: &str, mut take: impl FnMut(&[f32]) -> bool) -> Result<(), String> {
    let mut s = UnixStream::connect(path).map_err(|_| "The remote device has gone.")?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(8)));
    // 20 ms.
    let (mut raw, mut wave) = ([0u8; 1920], [0f32; 960]);
    let (mut low, mut out) = (crate::phone::Thirds::new(), Vec::with_capacity(320));
    loop {
        s.read_exact(&mut raw).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => "The remote device has gone.",
            _ => "No sound came from the remote device.",
        })?;
        for (w, b) in wave.iter_mut().zip(raw.chunks_exact(2)) {
            *w = i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0;
        }
        out.clear();
        low.feed(&wave, &mut out);
        if !take(&out) {
            return Ok(());
        }
    }
}
