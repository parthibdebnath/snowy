//! `snowy hear`: listens, and prints what is said. The panel keeps it only while it may be needed,
//! and the recogniser, which takes most of the memory, only while there is something to recognise.
//!
//! Output, one item a line: `R` the microphone is open, `L 0.4` loudness, `T words` so far,
//! `F words` a finished request, `N` nothing was said, `W why` the microphone is gone and will be used
//! again when it is back, `E why` failed for good. It listens on and on: only the end of its input
//! ends it. Input: `done` finishes the request now.

use crate::config::{self, Config};
use std::ffi::CString;
use std::io::{BufRead, Write};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: usize = 16_000;
/// The voice detector's step: 32 ms.
const STEP: usize = 512;
/// Kept from before a voice is noticed, so that first sounds are not cut off.
const LEAD: usize = RATE / 2;
/// Silence that ends a phrase, on top of the quarter second the detector itself waits for.
const GAP: usize = RATE / 4;
const LONGEST: usize = RATE * 20;
/// Silence after which the recogniser is let go. It loads again while the next words are being said.
const UNUSED: usize = RATE * 300;

extern "C" {
    fn snowy_speech_open(dir: *const libc::c_char) -> i32;
    fn snowy_speech_load(dir: *const libc::c_char, threads: i32) -> i32;
    fn snowy_speech_unload();
    fn snowy_speech_voice(samples: *const f32) -> i32;
    fn snowy_speech_text(samples: *const f32, n: i32, out: *mut u8, room: i32) -> i32;
}

fn say(line: std::fmt::Arguments) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
        std::process::exit(0);
    }
}

/// The recogniser, which may be loading, loaded or neither.
#[derive(Default)]
struct Model {
    loading: Option<std::thread::JoinHandle<bool>>,
    loaded: bool,
}

static MODEL: Mutex<Model> = Mutex::new(Model { loading: None, loaded: false });

impl Model {
    fn load(&mut self) {
        if self.loaded || self.loading.is_some() {
            return;
        }
        self.loading = Some(std::thread::spawn(|| {
            let path = CString::new(config::speech_dir().as_os_str().as_bytes()).expect("a path has no zero byte");
            let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 6).clamp(1, 3)) as i32;
            // SAFETY: the path is a valid string, and nothing uses the recogniser until this thread has been joined.
            unsafe { snowy_speech_load(path.as_ptr(), threads) == 0 }
        }));
    }

    fn wait(&mut self) -> bool {
        self.load();
        if let Some(t) = self.loading.take() {
            self.loaded = t.join().unwrap_or(false);
        }
        self.loaded
    }

    fn unload(&mut self) {
        if self.loading.is_none() && std::mem::take(&mut self.loaded) {
            // SAFETY: only this thread uses the recogniser, and it is loaded again before the next use.
            unsafe {
                snowy_speech_unload();
                libc::malloc_trim(0);
            }
        }
    }
}

fn recognise(samples: &[f32]) -> String {
    if !MODEL.lock().unwrap().wait() {
        say(format_args!("E Speech recognition could not be loaded. Run: snowy setup"));
        std::process::exit(1);
    }
    let mut out = vec![0u8; 16_384];
    // SAFETY: both buffers are valid for the lengths given, and the recogniser has been loaded.
    let n = unsafe { snowy_speech_text(samples.as_ptr(), samples.len() as i32, out.as_mut_ptr(), out.len() as i32) };
    String::from_utf8_lossy(&out[..n.max(0) as usize]).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How long a silence means the request is over. Someone dictating stops to think, and nobody
/// stops for good after "and". A simple command is over as soon as it has been said.
pub fn patience(text: &str, cfg: &Config) -> f32 {
    if crate::voice::means_stop(text) {
        return cfg.instant_pause_seconds;
    }
    if let Some(p) = crate::quick::patience(text, cfg.instant_pause_seconds).filter(|_| cfg.instant_commands) {
        return p;
    }
    const POLITE: [&str; 16] =
        ["hey", "hi", "ok", "okay", "snowy", "please", "can", "could", "would", "you", "um", "uh", "so", "now", "and", "just"];
    const DICTATE: [&str; 14] = ["type", "tight", "write", "dictate", "draft", "compose", "reply", "respond", "email", "message", "say",
        "note", "transcribe", "insert"];
    const HANGING: [&str; 38] = ["okay", "ok", "now", "let's", "can", "you", "please", "hit", "press", "just", "wait", "like", "and", "then", "to", "the", "a", "an", "um", "uh", "so", "but", "or", "with", "of", "in", "into", "on",
        "for", "called", "named", "because", "also", "my", "at", "from", "that", "is"];
    let words: Vec<String> =
        text.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase().replace('’', "'")).filter(|w| !w.is_empty()).collect();
    if words.iter().find(|w| !POLITE.contains(&w.as_str())).is_some_and(|w| DICTATE.contains(&w.as_str())) {
        cfg.dictation_pause_seconds
    } else if words.last().is_some_and(|w| HANGING.contains(&w.as_str())) {
        cfg.pause_seconds.max(3.5)
    } else if words.len() > 30 {
        cfg.pause_seconds.max(3.0)
    } else {
        cfg.pause_seconds
    }
}

/// Turns sound into phrases and decides when the speaker has finished.
struct Listener<'a> {
    cfg: &'a Config,
    /// Sound not yet long enough for a step.
    rest: Vec<f32>,
    phrase: Vec<f32>,
    speaking: bool,
    /// Samples since a voice was last heard.
    quiet: usize,
    text: String,
    /// The silence, in samples, that ends a request with this text.
    enough: usize,
    /// When the unfinished phrase may next be shown, in samples of it.
    preview_at: usize,
}

impl<'a> Listener<'a> {
    fn new(cfg: &'a Config) -> Self {
        Self { cfg, rest: Vec::new(), phrase: Vec::new(), speaking: false, quiet: 0, text: String::new(), enough: 0, preview_at: 0 }
    }

    fn add(&mut self, said: &str) {
        if !said.is_empty() {
            if !self.text.is_empty() {
                self.text.push(' ');
            }
            self.text += said;
            self.enough = (patience(&self.text, self.cfg) * RATE as f32) as usize;
            say(format_args!("T {}", self.text));
        }
    }

    fn end_phrase(&mut self) {
        if self.speaking {
            let said = recognise(&self.phrase);
            self.add(&said);
            self.speaking = false;
        }
        self.phrase.clear();
    }

    /// Splits an unbroken stretch of speech at its quietest recent moment.
    fn split(&mut self) {
        let from = self.phrase.len() - RATE * 4;
        let loud = |c: &[f32]| c.iter().map(|v| v * v).sum::<f32>();
        let at = self.phrase[from..].chunks_exact(STEP).enumerate().min_by(|a, b| loud(a.1).total_cmp(&loud(b.1))).map_or(0, |m| m.0);
        let tail = self.phrase.split_off(from + at * STEP + STEP / 2);
        let said = recognise(&self.phrase);
        self.add(&said);
        self.phrase = tail;
        self.preview_at = RATE;
    }

    /// Takes in sound. Returns true once the speaker has finished.
    fn feed(&mut self, sound: &[f32], behind: bool) -> bool {
        self.rest.extend_from_slice(sound);
        let rest = std::mem::take(&mut self.rest);
        let steps = rest.chunks_exact(STEP);
        let end = steps.remainder();
        for (i, step) in steps.enumerate() {
            // SAFETY: the detector is loaded and a step is exactly the 512 samples it reads.
            let voice = unsafe { snowy_speech_voice(step.as_ptr()) } != 0;
            self.phrase.extend_from_slice(step);
            if voice {
                if !self.speaking {
                    self.speaking = true;
                    self.preview_at = RATE;
                    MODEL.lock().unwrap().load();
                }
                self.quiet = 0;
            } else {
                self.quiet += STEP;
                if self.speaking && self.quiet >= GAP {
                    self.end_phrase();
                } else if !self.speaking && self.phrase.len() > LEAD {
                    self.phrase.drain(..self.phrase.len() - LEAD);
                }
            }
            if self.quiet >= UNUSED && self.quiet < UNUSED + STEP {
                MODEL.lock().unwrap().unload();
            }
            if self.phrase.len() >= LONGEST {
                self.split();
            }
            if !self.speaking && !self.text.is_empty() && self.cfg.send_after_pause && self.quiet >= self.enough {
                self.rest = rest[(i + 1) * STEP..].to_vec();
                return true;
            }
        }
        self.rest.extend_from_slice(end);
        // Shows the phrase in progress, at a pace that leaves most of the processor alone.
        if self.speaking && !behind && self.phrase.len() >= self.preview_at {
            let began = Instant::now();
            let said = recognise(&self.phrase);
            let cost = (began.elapsed().as_secs_f32() * RATE as f32) as usize;
            self.preview_at = self.phrase.len() + (cost * 7).max(RATE);
            say(format_args!("T {}{}{said}", self.text, if self.text.is_empty() { "" } else { " " }));
        }
        false
    }
}

/// Plays a 16 kHz mono WAV file at the speed of speech, for tests.
fn from_file(path: &std::path::Path, mut take: impl FnMut(&[f32]) -> bool) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let rate = u32::from_le_bytes(data.get(24..28).ok_or("not a WAV file")?.try_into().unwrap()) as f32;
    let pcm: Vec<f32> = data[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
    let began = Instant::now();
    for i in 0.. {
        let at = |k: usize| pcm.get(((i * 320 + k) as f32 * rate / RATE as f32) as usize).copied().unwrap_or(0.0);
        let chunk: Vec<f32> = (0..320).map(at).collect();
        std::thread::sleep((Duration::from_millis(20) * i as u32).saturating_sub(began.elapsed()));
        if !take(&chunk) {
            break;
        }
    }
    Ok(())
}

/// Asks systemd for a larger share of a busy processor, so that heavy work elsewhere does not
/// delay the words. It makes no difference when there is processor time to spare.
fn prefer() {
    let id = std::process::id();
    let _ = std::process::Command::new("busctl")
        .args(["--user", "--quiet", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1"])
        .args(["org.freedesktop.systemd1.Manager", "StartTransientUnit", "ssa(sv)a(sa(sv))"])
        .args([&format!("snowy-hear-{id}.scope"), "fail", "2", "PIDs", "au", "1", &id.to_string(), "CPUWeight", "t", "1000", "0"])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

enum In {
    Sound(Vec<f32>),
    Lost(String),
    Done,
}

/// Opens the microphone on a thread of its own. Clearing the returned flag closes it.
fn open(tx: &mpsc::Sender<In>, cfg: &Config) -> Arc<AtomicBool> {
    let on = Arc::new(AtomicBool::new(true));
    let (flag, tx, folder, wanted) = (on.clone(), tx.clone(), config::speech_dir(), cfg.microphone.clone());
    std::thread::spawn(move || {
        let (mut opened, mut peak, mut count, mut last) = (false, 0f32, 0, -1f32);
        let take = |s: &[f32]| {
            if !flag.load(Ordering::SeqCst) {
                return false;
            }
            if !std::mem::replace(&mut opened, true) {
                say(format_args!("R"));
            }
            peak = peak.max((s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt());
            count += 1;
            if count == 4 {
                // From a quiet room to a raised voice.
                let level = ((20.0 * peak.max(1e-6).log10() + 55.0) / 40.0).clamp(0.0, 1.0);
                // The sound of a quiet room is not worth waking the panel for.
                let level = if level < 0.12 { 0.0 } else { level };
                if (level - last).abs() > 0.04 || level == 0.0 && last > 0.0 {
                    say(format_args!("L {level:.2}"));
                    last = level;
                }
                (peak, count) = (0.0, 0);
            }
            tx.send(In::Sound(s.to_vec())).is_ok()
        };
        let result = match std::env::var_os("SNOWY_HEAR_FILE") {
            Some(f) => from_file(f.as_ref(), take),
            None => match std::env::args().nth(2) {
                Some(path) => crate::remote::stream(&path, take),
                None => crate::mic::stream(&folder, &wanted, take),
            },
        };
        if let (Err(e), true) = (result, flag.load(Ordering::SeqCst)) {
            let _ = tx.send(In::Lost(e));
        }
    });
    on
}

pub fn run() {
    // SAFETY: prctl with these arguments only sets a flag. The microphone must not outlive the panel.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    std::thread::spawn(prefer);
    let cfg = Config::load();
    let (tx, rx) = mpsc::channel();
    let orders = tx.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if line == "done" {
                let _ = orders.send(In::Done);
            }
        }
        std::process::exit(0);
    });
    let mut mic = Some(open(&tx, &cfg));

    let path = CString::new(config::speech_dir().as_os_str().as_bytes()).expect("a path has no zero byte");
    // SAFETY: the path is a valid string. This happens before any other use.
    let ready = unsafe { snowy_speech_open(path.as_ptr()) == 0 } && MODEL.lock().unwrap().wait();
    if !ready {
        say(format_args!("E Speech recognition is not installed. Run: snowy setup"));
        std::process::exit(1);
    }

    let mut l = Listener::new(&cfg);
    let mut held = None;
    let mut opened_at = Instant::now();
    loop {
        let Some(next) = held.take().or_else(|| rx.recv().ok()) else { return };
        let (mut finished, mut lost) = (false, None);
        match next {
            In::Sound(mut sound) => {
                // Catches up in one go after loading or recognising.
                while let Ok(more) = rx.try_recv() {
                    match more {
                        In::Sound(s) => sound.extend(s),
                        other => {
                            held = Some(other);
                            break;
                        }
                    }
                }
                if mic.is_some() {
                    finished = l.feed(&sound, sound.len() > RATE * 2);
                }
            }
            In::Done if mic.is_some() => {
                let rest = std::mem::take(&mut l.rest);
                l.phrase.extend(rest);
                // Said so quickly that the detector has not settled yet.
                l.speaking |= l.text.is_empty() && l.phrase.iter().any(|v| v.abs() > 0.02);
                finished = true;
            }
            In::Done => {}
            In::Lost(why) => {
                finished = true;
                lost = Some(why);
            }
        }
        if !finished {
            continue;
        }
        // The first sound of the next words may be in here already.
        let lead = if l.speaking { Vec::new() } else { std::mem::take(&mut l.phrase) };
        l.end_phrase();
        let mut text = std::mem::take(&mut l.text);
        // What is said near a locked computer is not for it.
        if !text.is_empty() && std::env::var_os("SNOWY_HEAR_FILE").is_none() && crate::remote::locked() {
            text.clear();
        }
        l = Listener { phrase: lead, rest: std::mem::take(&mut l.rest), ..Listener::new(&cfg) };
        if text.is_empty() { say(format_args!("N")) } else { say(format_args!("F {text}")) }
        let Some(why) = lost else { continue };
        if let Some(m) = mic.take() {
            m.store(false, Ordering::SeqCst);
        }
        if std::env::args().nth(2).is_some() || std::env::var_os("SNOWY_HEAR_FILE").is_some() {
            say(format_args!("E {why}"));
            std::process::exit(1);
        }
        say(format_args!("W {why}"));
        // Another program may be using the microphone.
        std::thread::sleep(Duration::from_secs(if opened_at.elapsed() < Duration::from_secs(10) { 5 } else { 1 }));
        crate::mic::wait_for(&cfg.microphone);
        opened_at = Instant::now();
        mic = Some(open(&tx, &cfg));
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;

    fn patience(text: &str) -> f32 {
        super::patience(text, &Config::from(&Default::default()))
    }

    #[test]
    fn dictation_and_unfinished_sentences_get_more_time() {
        assert_eq!(patience("Find my tax papers."), 1.2);
        assert_eq!(patience("Stop."), 0.25);
        assert_eq!(patience("Open a new tab."), 0.25);
        assert_eq!(patience("Type. Hi Professor Miller."), 4.0);
        assert_eq!(patience("Um, can you please write an email"), 4.0);
        assert_eq!(patience("Open a terminal and"), 3.5);
        assert_eq!(patience("Make a folder called"), 3.5);
        assert_eq!(patience(&"word ".repeat(31)), 3.0);
    }
}
