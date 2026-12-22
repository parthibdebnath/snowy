//! The token meter: what Snowy has used each day, kept in one small file.
//!
//! The counts come from the engine as it works, message by message, so that work which was stopped
//! halfway is counted as well.

use crate::config;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Mutex;

/// New input, input stored for later, stored input read again, and output.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count(pub [u64; 4]);

impl Count {
    pub fn add(&mut self, o: Count) {
        for (a, b) in self.0.iter_mut().zip(o.0) {
            *a += b;
        }
    }

    fn all(self) -> u64 {
        self.0.iter().sum()
    }

    fn fresh(self) -> u64 {
        self.all() - self.0[2]
    }

    fn from(v: &Value) -> Self {
        Self(std::array::from_fn(|i| v[i].as_u64().unwrap_or(0)))
    }
}

fn file() -> PathBuf {
    config::state_dir().join("tokens.json")
}

fn read() -> Map<String, Value> {
    std::fs::read(file()).ok().and_then(|s| serde_json::from_slice(&s).ok()).unwrap_or_default()
}

/// The date so many days ago, and how many days its week had begun by then, counting from Monday.
fn day(ago: i64) -> (String, i64) {
    // SAFETY: localtime_r fills in a tm that is valid as all zeros.
    unsafe {
        let (mut t, mut tm) = (libc::time(std::ptr::null_mut()), std::mem::zeroed::<libc::tm>());
        libc::localtime_r(&t, &mut tm);
        // From noon, so that a change of the clocks cannot skip a day.
        t += (12 - tm.tm_hour as i64) * 3600 - ago * 86_400;
        libc::localtime_r(&t, &mut tm);
        (format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday), (tm.tm_wday as i64 + 6) % 7)
    }
}

/// Adds to today's count.
pub fn add(c: Count) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    if c == Count::default() {
        return;
    }
    let _guard = ONE_AT_A_TIME.lock().unwrap();
    // A file that is there but cannot be read is not replaced by an empty one.
    let mut all = match std::fs::read(file()) {
        Ok(s) => match serde_json::from_slice::<Map<String, Value>>(&s) {
            Ok(m) => m,
            Err(e) => return eprintln!("snowy: the token meter cannot be read: {e}"),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return eprintln!("snowy: the token meter cannot be read: {e}"),
    };
    let today = day(0).0;
    let mut now = all.get(&today).map(Count::from).unwrap_or_default();
    now.add(c);
    all.insert(today, json!(now.0));
    let write = || -> std::io::Result<()> {
        let new = config::make_state_dir()?.join("tokens.new");
        std::fs::write(&new, Value::Object(all).to_string())?;
        std::fs::rename(new, file())
    };
    if let Err(e) = write() {
        eprintln!("snowy: could not write the token meter: {e}");
    }
}

fn short(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_500 => format!("{:.0}K", n as f64 / 1e3),
        999_500..999_500_000 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.2}B", n as f64 / 1e9),
    }
}

/// Today, this week and all time, in words for the panel.
pub fn summary() -> String {
    let all = read();
    let total = |from: &str| {
        let mut c = Count::default();
        all.iter().filter(|(d, _)| d.as_str() >= from).for_each(|(_, v)| c.add(Count::from(v)));
        c
    };
    let (today, weekday) = day(0);
    let line = |name: &str, c: Count| format!("{name}: {} tokens, {} of them new", short(c.all()), short(c.fresh()));
    let since = all.keys().min().map_or(String::new(), |d| format!(" (since {d})"));
    format!(
        "{}\n{}\n{}{since}\nThe rest is the conversation being read again from the cache, at about a tenth of the cost.",
        line("Today", total(&today)), line("This week", total(&day(weekday).0)), line("All time", total(""))
    )
}

/// Whether this only asks for the meter, which needs no model to answer.
pub fn asked_for(text: &str) -> bool {
    let low = text.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let any = |list: &[&str]| words.iter().any(|w| list.contains(w));
    const ELSEWHERE: [&str; 20] = ["type", "write", "say", "search", "google", "file", "code", "claude", "codex", "gemini", "api", "folder", "open", "run",
        "agent", "session", "spotlight", "paste", "reset", "limit"];
    words.len() <= 14 && any(&["token", "tokens"]) && any(&["meter", "usage", "use", "used", "using", "spent", "burned", "consumed"]) && !any(&ELSEWHERE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_questions_about_the_meter_are_caught() {
        for yes in ["How many tokens have you used today?", "Show me the token meter.", "token usage", "What's your token usage this week?"] {
            assert!(asked_for(yes), "{yes}");
        }
        for no in ["Type how many tokens did you use", "How many tokens does this file use?", "Open my token usage page", "Use the big one", "What is a token?"] {
            assert!(!asked_for(no), "{no}");
        }
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!([0, 999, 1_000, 999_499, 999_500, 15_379_586, 2_000_000_000].map(short), ["0", "999", "1K", "999K", "1.0M", "15.4M", "2.00B"]);
    }

    #[test]
    fn days_follow_the_calendar() {
        let (today, weekday) = day(0);
        assert!((0..7).contains(&weekday) && day(weekday).1 == 0 && day(1).0 < today && day(400).0.len() == 10);
    }
}
