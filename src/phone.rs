//! The microphone of an Android phone on USB.
//!
//! Talks straight to the local adb server, so no adb program is started. The scrcpy server on the
//! phone holds the microphone only while its socket is open: closing it, or this process ending in
//! any way, releases the microphone.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const REMOTE: &str = "/data/local/tmp/snowy-mic.jar";
/// Bytes in 20 ms of 48 kHz stereo 16-bit sound.
const CHUNK: usize = 3840;

fn err(what: impl std::fmt::Display) -> String {
    format!("The phone could not be reached: {what}")
}

fn request(s: &mut TcpStream, what: &str) -> Result<(), String> {
    s.write_all(format!("{:04x}{what}", what.len()).as_bytes()).map_err(err)?;
    let mut ok = [0; 4];
    s.read_exact(&mut ok).map_err(err)?;
    if &ok == b"OKAY" { Ok(()) } else { Err(err("adb refused")) }
}

fn server() -> Result<TcpStream, String> {
    let open = || TcpStream::connect_timeout(&([127, 0, 0, 1], 5037).into(), Duration::from_secs(2));
    let s = match open() {
        Ok(s) => s,
        Err(_) => {
            let adb = crate::config::home().join(".local/bin/adb");
            let adb = if adb.exists() { adb } else { "adb".into() };
            std::process::Command::new(adb).arg("start-server").output().map_err(|_| err("adb is not installed"))?;
            open().map_err(err)?
        }
    };
    let _ = s.set_nodelay(true);
    Ok(s)
}

/// The serial number of the phone to use: the one chosen in the settings, or the one on USB.
fn pick(list: &str, wanted: &str) -> Result<String, String> {
    let rows = || list.lines().filter_map(|l| l.split_once(char::is_whitespace)).map(|(s, r)| (s, r.trim_start()));
    let row = if wanted.is_empty() { rows().find(|(_, r)| r.contains("usb:")) } else { rows().find(|(s, _)| *s == wanted) };
    match row {
        Some((s, r)) if r.starts_with("device") => Ok(s.to_string()),
        Some((_, r)) if r.starts_with("unauthorized") => Err("Allow USB debugging on the phone, then try again.".into()),
        Some(_) => Err("The phone is not ready.".into()),
        None => Err("No phone is connected, so there is no microphone.".into()),
    }
}

fn find(wanted: &str) -> Result<String, String> {
    let mut s = server()?;
    request(&mut s, "host:devices-l")?;
    let mut list = String::new();
    s.read_to_string(&mut list).map_err(err)?;
    pick(list.get(4..).unwrap_or(""), wanted)
}

/// Sleeps until a usable phone is connected, told by the adb server as it happens.
pub fn wait_for(wanted: &str) {
    let watch = || -> Result<(), String> {
        let mut s = server()?;
        request(&mut s, "host:track-devices-l")?;
        loop {
            let mut len = [0; 4];
            s.read_exact(&mut len).map_err(err)?;
            let len = std::str::from_utf8(&len).ok().and_then(|l| usize::from_str_radix(l, 16).ok()).ok_or_else(|| err("adb"))?;
            let mut list = vec![0; len];
            s.read_exact(&mut list).map_err(err)?;
            if pick(&String::from_utf8_lossy(&list), wanted).is_ok() {
                return Ok(());
            }
        }
    };
    while watch().is_err() {
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn service(serial: &str, what: &str) -> Result<TcpStream, String> {
    let mut s = server()?;
    request(&mut s, &format!("host:transport:{serial}"))?;
    request(&mut s, what)?;
    Ok(s)
}

/// The scrcpy server in Snowy's folder, and the version in its name, which it insists on being told.
fn jar(dir: &Path) -> Result<(PathBuf, String), String> {
    std::fs::read_dir(dir)
        .ok()
        .and_then(|d| {
            d.flatten().find_map(|e| {
                let v = e.file_name().to_str()?.strip_prefix("scrcpy-server-")?.to_string();
                Some((e.path(), v))
            })
        })
        .ok_or_else(|| "The phone microphone helper is missing. Run: snowy setup".into())
}

pub struct Mic {
    sound: TcpStream,
    /// Kept open: the phone ends the program when its output has nowhere to go.
    _run: TcpStream,
}

impl Mic {
    pub fn open(dir: &Path, wanted: &str) -> Result<Self, String> {
        let serial = find(wanted)?;
        let (path, version) = jar(dir)?;
        let size = path.metadata().map_err(err)?.len();
        let mut id = [0u8; 4];
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut id)).map_err(err)?;
        let id = format!("{:08x}", u32::from_be_bytes(id) & 0x7fff_ffff);
        let start = format!(
            "exec:[ \"$(stat -c %s {REMOTE} 2>/dev/null)\" = {size} ] || {{ echo MISSING; exit; }}; CLASSPATH={REMOTE} exec app_process / \
             com.genymobile.scrcpy.Server {version} scid={id} log_level=info tunnel_forward=true video=false control=false \
             audio=true audio_codec=raw audio_source=mic-voice-recognition raw_stream=true cleanup=false 2>&1"
        );
        let begin = || -> Result<(TcpStream, mpsc::Receiver<String>), String> {
            let s = service(&serial, &start)?;
            let mut r = s.try_clone().map_err(err)?;
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut b = [0; 1024];
                while let Ok(n @ 1..) = r.read(&mut b) {
                    let _ = tx.send(String::from_utf8_lossy(&b[..n]).into_owned());
                }
            });
            Ok((s, rx))
        };
        let (mut run, mut said) = begin()?;
        let end = Instant::now() + Duration::from_secs(6);
        let mut log = String::new();
        loop {
            // Fails at once until the phone is listening.
            if let Ok(sound) = service(&serial, &format!("localabstract:scrcpy_{id}")) {
                let _ = sound.set_read_timeout(Some(Duration::from_secs(4)));
                return Ok(Self { sound, _run: run });
            }
            match said.recv_timeout(Duration::from_millis(15)) {
                Ok(s) => log += &s,
                Err(mpsc::RecvTimeoutError::Disconnected) if !log.contains("MISSING") => {
                    return Err(err(log.lines().find(|l| l.contains("ERROR")).unwrap_or("its microphone program ended")));
                }
                _ => {}
            }
            if log.contains("MISSING") {
                let data = std::fs::read(&path).map_err(err)?;
                let mut s = service(&serial, &format!("exec:head -c {size} > {REMOTE}; echo done"))?;
                s.write_all(&data).map_err(err)?;
                let _ = s.read(&mut [0; 16]);
                log.clear();
                (run, said) = begin()?;
            }
            if Instant::now() > end {
                return Err(err("its microphone did not start"));
            }
        }
    }

    /// Reads sound until `take` says to stop or the phone goes away.
    pub fn stream(mut self, mut take: impl FnMut(&[f32]) -> bool) -> Result<(), String> {
        let mut raw = [0u8; CHUNK];
        let mut mono = [0f32; CHUNK / 4];
        let mut low = Thirds::new();
        let mut out = Vec::with_capacity(CHUNK / 12);
        loop {
            self.sound.read_exact(&mut raw).map_err(|_| "The phone was disconnected.".to_string())?;
            for (m, f) in mono.iter_mut().zip(raw.chunks_exact(4)) {
                let (l, r) = (i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]]));
                *m = (l as f32 + r as f32) / 65536.0;
            }
            out.clear();
            low.feed(&mono, &mut out);
            if !take(&out) {
                return Ok(());
            }
        }
    }
}

const TAPS: usize = 48;

/// 48 kHz to 16 kHz, with everything the lower rate cannot hold filtered out first.
pub struct Thirds {
    taps: [f32; TAPS],
    past: Vec<f32>,
}

impl Thirds {
    pub fn new() -> Self {
        let mut taps = [0f32; TAPS];
        let cut = 7200.0 / 48000.0;
        for (i, t) in taps.iter_mut().enumerate() {
            let x = i as f32 - (TAPS - 1) as f32 / 2.0;
            let turn = std::f32::consts::TAU * i as f32 / (TAPS - 1) as f32;
            let window = 0.42 - 0.5 * turn.cos() + 0.08 * (2.0 * turn).cos();
            *t = (std::f32::consts::TAU * cut * x).sin() / (std::f32::consts::PI * x) * window;
        }
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Self { taps, past: vec![0.0; TAPS - 1] }
    }

    pub fn feed(&mut self, x: &[f32], out: &mut Vec<f32>) {
        self.past.extend_from_slice(x);
        let mut at = 0;
        while at + TAPS <= self.past.len() {
            out.push(self.past[at..at + TAPS].iter().zip(&self.taps).map(|(a, b)| a * b).sum());
            at += 3;
        }
        self.past.drain(..at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_on_usb_is_chosen() {
        let list = "emulator-5580          device product:sdk\nABC123            device usb:1-1 product:b2q model:SM_F711W\n";
        assert_eq!(pick(list, "").unwrap(), "ABC123");
        assert_eq!(pick(list, "emulator-5580").unwrap(), "emulator-5580");
        assert!(pick("emulator-5580 device product:sdk", "").is_err());
        assert!(pick("ABC123 unauthorized usb:1-1", "").unwrap_err().contains("Allow"));
    }

    fn gain(hz: f32) -> f32 {
        let x: Vec<f32> = (0..48000).map(|i| (std::f32::consts::TAU * hz * i as f32 / 48000.0).sin()).collect();
        let (mut t, mut out) = (Thirds::new(), Vec::new());
        x.chunks(960).for_each(|c| t.feed(c, &mut out));
        assert!((out.len() as i32 - 16000).abs() < 2);
        out[100..].iter().fold(0.0, |m: f32, v| m.max(v.abs()))
    }

    #[test]
    fn speech_passes_and_what_would_fold_back_does_not() {
        assert!((gain(1000.0) - 1.0).abs() < 0.02);
        assert!(gain(4000.0) > 0.95);
        assert!(gain(11000.0) < 0.01);
    }
}
