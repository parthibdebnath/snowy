//! Which microphone to listen to, and the computer's own.
//!
//! The setting is empty (the computer's microphone, else a phone), "computer", "phone", the name of
//! a sound source, or the serial number of a phone.

use crate::phone;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Bytes in 20 ms of 16 kHz 16-bit sound.
const CHUNK: usize = 640;

#[derive(Debug, PartialEq)]
pub enum Choice {
    /// A sound source by name, or the default one.
    Computer(Option<String>),
    /// A phone by serial number, or the one on USB.
    Phone(String),
}

fn pactl(args: &[&str]) -> String {
    let o = Command::new("pactl").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    o.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// The names of the sound sources, without those that only repeat what the speakers play.
pub fn sources() -> Vec<String> {
    pactl(&["list", "short", "sources"]).lines().filter_map(|l| l.split('\t').nth(1)).filter(|n| !n.ends_with(".monitor")).map(String::from).collect()
}

fn pick(wanted: &str, sources: &[String], default: &str) -> Choice {
    // Virtual sources are used only when asked for: they may belong to another program.
    let real = |n: &str| n.starts_with("alsa_input.") || n.starts_with("bluez_");
    match wanted {
        "phone" => Choice::Phone(String::new()),
        "computer" => Choice::Computer(None),
        "" if real(default) => Choice::Computer(Some(default.into())),
        "" => sources.iter().find(|s| real(s)).map_or(Choice::Phone(String::new()), |s| Choice::Computer(Some(s.clone()))),
        w if sources.iter().any(|s| s == w) => Choice::Computer(Some(w.into())),
        w => Choice::Phone(w.into()),
    }
}

pub fn choose(wanted: &str) -> Choice {
    if matches!(wanted, "phone" | "computer") {
        return pick(wanted, &[], "");
    }
    pick(wanted, &sources(), pactl(&["get-default-source"]).trim())
}

struct Ended(Child);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(c: &mut Command) -> std::io::Result<Ended> {
    // SAFETY: prctl is async-signal-safe. The microphone must not outlive the listener.
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map(Ended)
}

fn computer(source: Option<&str>, mut take: impl FnMut(&[f32]) -> bool) -> Result<(), String> {
    let mut c = Command::new("parec");
    c.args(["--raw", "--format=s16le", "--rate=16000", "--channels=1", "--latency-msec=20", "--client-name=Snowy"]);
    if let Some(s) = source {
        c.arg(format!("--device={s}"));
    }
    let mut run = start(&mut c).map_err(|_| "The microphone needs parec, from the pulseaudio-utils package.")?;
    let mut sound = run.0.stdout.take().expect("piped");
    let (mut raw, mut wave) = ([0u8; CHUNK], [0f32; CHUNK / 2]);
    loop {
        sound.read_exact(&mut raw).map_err(|_| "No microphone was found, or it was disconnected.")?;
        for (w, b) in wave.iter_mut().zip(raw.chunks_exact(2)) {
            *w = i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0;
        }
        if !take(&wave) {
            return Ok(());
        }
    }
}

/// Listens until `take` says to stop or the microphone goes away.
pub fn stream(folder: &Path, wanted: &str, take: impl FnMut(&[f32]) -> bool) -> Result<(), String> {
    match choose(wanted) {
        Choice::Computer(s) => computer(s.as_deref(), take),
        Choice::Phone(serial) => phone::Mic::open(folder, &serial).and_then(|m| m.stream(take)),
    }
}

/// Sleeps until there is a microphone again. Both kinds are told of as it happens.
pub fn wait_for(wanted: &str) {
    let there = |w: &str| matches!(choose(w), Choice::Computer(s) if s.is_some() || !sources().is_empty());
    if there(wanted) {
        return;
    }
    let (tx, rx) = mpsc::channel();
    if let Choice::Phone(serial) = choose(wanted) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            phone::wait_for(&serial);
            let _ = tx.send(());
        });
    }
    let events = if wanted == "phone" { None } else { start(Command::new("pactl").arg("subscribe")).ok() };
    if let Some(mut run) = events {
        let (tx, wanted) = (tx.clone(), wanted.to_string());
        std::thread::spawn(move || {
            let lines = BufReader::new(run.0.stdout.take().expect("piped")).lines();
            for l in lines.map_while(Result::ok).filter(|l| l.contains("'new' on source") || l.contains("on server")) {
                if !l.is_empty() && there(&wanted) {
                    let _ = tx.send(());
                    return;
                }
            }
            // The sound server ended. It is usually back within moments.
            std::thread::sleep(Duration::from_secs(5));
            let _ = tx.send(());
        });
    } else if !matches!(choose(wanted), Choice::Phone(_)) {
        std::thread::sleep(Duration::from_secs(5));
        return;
    }
    let _ = rx.recv();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_real_microphone_comes_before_a_phone_and_virtual_ones_only_by_name() {
        let all = ["alsa_input.usb-Mic".to_string(), "phone_mic".into()];
        let computer = |n: &str| Choice::Computer(Some(n.into()));
        assert_eq!(pick("", &all, "alsa_input.usb-Mic"), computer("alsa_input.usb-Mic"));
        assert_eq!(pick("", &all, "phone_mic"), computer("alsa_input.usb-Mic"));
        assert_eq!(pick("", &all[1..], "phone_mic"), Choice::Phone("".into()));
        assert_eq!(pick("phone_mic", &all, ""), computer("phone_mic"));
        assert_eq!(pick("phone", &all, ""), Choice::Phone("".into()));
        assert_eq!(pick("ABC123", &all, ""), Choice::Phone("ABC123".into()));
    }
}
