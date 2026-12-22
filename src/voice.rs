//! The panel's side of listening: runs `snowy hear` and passes on what it reports.

use crate::Cmd;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use winit::event_loop::EventLoopProxy;

#[derive(Debug)]
pub enum Heard {
    /// The microphone is open.
    Ready,
    Level(f32),
    Text(String),
    Final(String),
    /// Nothing was said when it was asked to finish.
    Nothing,
    /// The microphone is gone. Listening goes on when it is back.
    Waiting(String),
    Failed(String),
}

/// Dropping this closes the microphone.
pub struct Voice {
    child: Child,
    input: ChildStdin,
    /// Which listening session events belong to; those from an earlier one are ignored.
    pub id: u64,
}

impl Voice {
    /// Listens to the usual microphone, or to a remote one through its socket.
    pub fn start(proxy: &EventLoopProxy<Cmd>, remote: Option<&str>) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(me).arg("hear").args(remote).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(|e| e.to_string())?;
        let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let proxy = proxy.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let rest = line.get(2..).unwrap_or("");
                let heard = match line.as_bytes().first() {
                    Some(b'R') => Heard::Ready,
                    Some(b'L') => Heard::Level(rest.parse().unwrap_or(0.0)),
                    Some(b'T') => Heard::Text(rest.to_string()),
                    Some(b'F') => Heard::Final(rest.to_string()),
                    Some(b'N') => Heard::Nothing,
                    Some(b'W') => Heard::Waiting(rest.to_string()),
                    Some(b'E') => Heard::Failed(rest.to_string()),
                    _ => continue,
                };
                if proxy.send_event(Cmd::Heard(id, heard)).is_err() {
                    return;
                }
            }
            // Ignored if it had already finished.
            let _ = proxy.send_event(Cmd::Heard(id, Heard::Failed("Listening stopped unexpectedly.".into())));
        });
        Ok(Self { child, input, id })
    }

    /// Asks for the final text now instead of after a pause.
    pub fn finish(&mut self) {
        let _ = self.input.write_all(b"done\n");
    }
}

fn plain(text: &str) -> String {
    text.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase().replace('’', "'")).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Said to stop what is happening, which must not wait for the model.
pub fn means_stop(text: &str) -> bool {
    let t = plain(text);
    let t = t.strip_prefix("snowy ").or_else(|| t.strip_suffix(" snowy")).unwrap_or(&t);
    ["stop", "stop it", "stop that", "stop stop", "cancel", "cancel that", "never mind", "nevermind", "abort", "forget it"].contains(&t)
}

/// Said to close the panel.
pub fn means_close(text: &str) -> bool {
    let t = plain(text);
    let words: Vec<&str> = t.split(' ').collect();
    let name = |w: &str| ["snowy", "snowie", "snowey", "snow", "snowing"].contains(&w);
    let verb = |v: &[&str]| {
        ["close", "exit", "quit", "hide", "dismiss", "goodbye", "bye", "good bye", "bye bye", "close down", "shut down", "turn off", "go away"].contains(&v.join(" ").as_str())
    };
    match words.as_slice() {
        [n, rest @ ..] if name(n) && verb(rest) => true,
        [rest @ .., n] if name(n) && verb(rest) => true,
        _ => ["goodbye", "good bye", "go away", "dismiss", "stop listening", "you can close now", "close yourself"].contains(&t.as_str()),
    }
}

/// The user's answer to an approval, if this is one.
pub fn answer(text: &str) -> Option<bool> {
    let t = plain(text);
    let t = t.strip_prefix("okay ").or_else(|| t.strip_prefix("yes ")).unwrap_or(&t);
    match t {
        "yes" | "yeah" | "yep" | "allow" | "allow it" | "allow that" | "i allow it" | "go ahead" | "sure" | "okay" | "ok" | "approve" | "accept" | "please do" | "do it" => Some(true),
        "no" | "nope" | "don't" | "do not" | "don't allow" | "don't allow it" | "do not allow" | "deny" | "decline" | "refuse" | "no don't" | "no thanks" => Some(false),
        _ => None,
    }
}

/// A remark after a request, rather than another request.
pub fn is_remark(text: &str) -> bool {
    let t = plain(text);
    t.is_empty() || ["um", "uh", "hmm", "mhm", "mm", "oh", "so", "yeah", "yes", "yep", "no", "ok", "okay", "alright", "all right", "right", "cool",
        "great", "nice", "good", "perfect", "awesome", "thanks", "thank you", "thank you snowy", "thanks snowy", "bye"].contains(&t.as_str())
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_and_remarks_are_told_from_requests() {
        assert!(means_stop("Stop.") && means_stop("Snowy, stop!") && means_stop("Never mind."));
        assert!(!means_stop("Stop the music.") && !means_stop("Cancel my alarm"));
        assert!(means_close("Close Snowy.") && means_close("Snowy, close.") && means_close("Goodbye, Snowy!") && means_close("Stop listening."));
        for no in ["Close the window.", "Close", "Snowy, close Firefox.", "Say goodbye to Sam", "Close snowy.txt and open it"] {
            assert!(!means_close(no), "{no}");
        }
        assert_eq!((answer("Allow."), answer("Yes, go ahead."), answer("Don’t allow."), answer("Open Firefox")), (Some(true), Some(true), Some(false), None));
        assert!(is_remark("Okay.") && is_remark("Thank you, Snowy."));
        assert!(!is_remark("Okay, open Firefox."));
    }
}
