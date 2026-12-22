//! Paths and user settings.

use serde_json::{Map, Value};
use std::path::PathBuf;

/// Every setting: its name, default, and what it does. `snowy config` shows and changes them.
pub const SETTINGS: [(&str, &str, &str); 19] = [
    ("shortcut", "<Super>s", "The keys that open Snowy, such as <Super>s or <Ctrl><Alt>space"),
    ("appearance", "auto", "auto (follows the desktop), dark or light"),
    ("model", "claude-sonnet-5-6", "The Claude model that does the thinking"),
    ("effort", "low", "How hard it thinks: low, medium or high"),
    ("instructions", "", "Standing instructions in plain words, such as: Sign my emails with my first name."),
    ("voice", "true", "Listen while Snowy is open"),
    ("microphone", "", "Empty: the computer's, else a phone's. Or: computer, phone, a source from pactl, or a phone's serial number"),
    ("send_after_pause", "true", "Carry out a request once you stop talking. Otherwise it waits for Return"),
    ("pause_seconds", "1.2", "Silence that ends a request"),
    ("dictation_pause_seconds", "4", "Silence that ends a dictated text"),
    ("instant_commands", "true", "Do simple commands at once, without the model"),
    ("instant_pause_seconds", "0.25", "Silence that ends a simple command. Raise it if you get cut off"),
    ("terminal", "", "The terminal to open. Empty: the best one installed"),
    ("command_timeout_seconds", "120", "How long one command may run"),
    ("max_steps", "40", "How many actions one request may take"),
    ("forget_after_minutes", "10", "How long after closing a conversation can be continued"),
    ("input_minutes", "5", "How long permission for the mouse and keyboard outlasts the panel"),
    ("animations", "true", "Move smoothly. Also off when the desktop's animations are"),
    ("claude_path", "", "Where the claude command is, if not on the PATH"),
];

#[derive(Clone, Debug)]
pub struct Config {
    pub shortcut: String,
    pub appearance: String,
    pub model: String,
    pub effort: String,
    pub instructions: String,
    pub voice: bool,
    pub microphone: String,
    pub send_after_pause: bool,
    pub pause_seconds: f32,
    pub dictation_pause_seconds: f32,
    pub instant_commands: bool,
    pub instant_pause_seconds: f32,
    pub terminal: String,
    pub command_timeout_seconds: u64,
    pub max_steps: u32,
    pub forget_after_minutes: u64,
    pub input_minutes: u64,
    pub animations: bool,
    pub claude_path: String,
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(fallback))
}

pub fn config_file() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("snowy/config.json")
}

pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("snowy")
}

/// The speech recogniser, its model and the phone's microphone helper.
pub fn speech_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("snowy/speech")
}

pub fn has_speech() -> bool {
    speech_dir().join("encoder.int8.onnx").exists()
}

/// Creates the private folder for the activity log and engine files.
pub fn make_state_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = state_dir();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

pub fn runtime_dir() -> PathBuf {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| format!("/run/user/{uid}").into())
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("snowy.sock")
}

/// The settings file, or nothing if there is none or it cannot be read.
fn stored() -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(config_file()) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{} is not valid: {e}", config_file().display())),
        Err(_) => Ok(Map::new()),
    }
}

fn default(key: &str) -> Option<Value> {
    SETTINGS.iter().find(|s| s.0 == key).map(|s| typed(s.1))
}

/// Numbers and true or false are stored as such.
fn typed(text: &str) -> Value {
    match text {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        t => t.parse::<u64>().map(Value::from).or_else(|_| t.parse::<f64>().map(Value::from)).unwrap_or_else(|_| t.into()),
    }
}

/// What a setting would be stored as, if it is one and the value makes sense.
fn check(key: &str, text: &str) -> Result<Value, String> {
    let usual = default(key).ok_or_else(|| format!("There is no setting called {key}. Run: snowy config"))?;
    let one_of = |all: &[&str]| if all.contains(&text) { Ok(Value::from(text)) } else { Err(format!("{key} can be: {}", all.join(", "))) };
    match (key, usual) {
        ("shortcut", _) if !crate::setup::valid(text) => Err(format!("\"{text}\" is not a shortcut. Write it like '<Super>s' or '<Ctrl><Alt>space', in quotes.")),
        ("appearance", _) => one_of(&["auto", "dark", "light"]),
        ("effort", _) => one_of(&["low", "medium", "high"]),
        (_, Value::Bool(_)) => match text {
            "true" | "yes" | "on" => Ok(true.into()),
            "false" | "no" | "off" => Ok(false.into()),
            _ => Err(format!("{key} can be: true, false")),
        },
        (_, Value::Number(_)) if key.ends_with("pause_seconds") => {
            text.parse::<f64>().ok().filter(|n| (0.1..=30.0).contains(n)).map(Value::from).ok_or_else(|| format!("{key} is a number from 0.1 to 30"))
        }
        (_, Value::Number(_)) => text.parse::<u64>().ok().filter(|n| (1..=86_400).contains(n)).map(Value::from).ok_or_else(|| format!("{key} is a whole number from 1")),
        _ => Ok(text.into()),
    }
}

fn save(v: &Map<String, Value>) -> std::io::Result<()> {
    let file = config_file();
    std::fs::create_dir_all(file.parent().expect("inside a folder"))?;
    // Written aside first, so that a full disk cannot leave half a file.
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::rename(new, file)
}

fn shown(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), String::from)
}

/// `snowy config [KEY [VALUE]]` and `snowy config --reset KEY`. Returns the setting that was changed.
pub fn command(args: &[String]) -> Result<Option<String>, String> {
    let mut all = stored()?;
    let now = |all: &Map<String, Value>, k: &str| all.get(k).cloned().or_else(|| default(k)).map(|v| shown(&v));
    match args {
        [] => {
            for (k, _, about) in SETTINGS {
                let v = now(&all, k).unwrap_or_default();
                println!("{k} = {}\n    {about}{}", if v.is_empty() { "(empty)" } else { &v }, if all.contains_key(k) { "  [changed]" } else { "" });
            }
            println!("\nChange one:  snowy config KEY VALUE\nUndo that:   snowy config --reset KEY\nStored in {}", config_file().display());
            Ok(None)
        }
        [flag, key] if flag == "--reset" => {
            default(key).ok_or_else(|| format!("There is no setting called {key}. Run: snowy config"))?;
            all.remove(key);
            save(&all).map_err(|e| e.to_string())?;
            Ok(Some(key.clone()))
        }
        [key] => {
            println!("{}", now(&all, key).ok_or_else(|| format!("There is no setting called {key}. Run: snowy config"))?);
            Ok(None)
        }
        [key, value @ ..] => {
            let v = check(key, &value.join(" "))?;
            all.insert(key.clone(), v);
            save(&all).map_err(|e| e.to_string())?;
            Ok(Some(key.clone()))
        }
    }
}

impl Config {
    pub fn load() -> Self {
        Self::from(&stored().unwrap_or_else(|e| {
            eprintln!("snowy: {e}. Using the defaults.");
            Map::new()
        }))
    }

    pub fn from(v: &Map<String, Value>) -> Self {
        // A value of the wrong kind counts as not set.
        let get = |k: &str| {
            let d = default(k).expect("a known setting");
            v.get(k).filter(|v| std::mem::discriminant(*v) == std::mem::discriminant(&d)).cloned().unwrap_or(d)
        };
        let text = |k: &str| get(k).as_str().unwrap_or("").to_string();
        let on = |k: &str| get(k).as_bool().unwrap_or(true);
        let num = |k: &str| get(k).as_u64().unwrap_or(1);
        let secs = |k: &str| get(k).as_f64().unwrap_or(1.0).clamp(0.1, 30.0) as f32;
        Self {
            shortcut: text("shortcut"),
            appearance: text("appearance"),
            model: text("model"),
            effort: text("effort"),
            instructions: text("instructions"),
            voice: on("voice"),
            microphone: text("microphone"),
            send_after_pause: on("send_after_pause"),
            pause_seconds: secs("pause_seconds"),
            dictation_pause_seconds: secs("dictation_pause_seconds"),
            instant_commands: on("instant_commands"),
            instant_pause_seconds: secs("instant_pause_seconds"),
            terminal: text("terminal"),
            command_timeout_seconds: num("command_timeout_seconds").max(1),
            max_steps: num("max_steps") as u32,
            forget_after_minutes: num("forget_after_minutes"),
            input_minutes: num("input_minutes"),
            animations: on("animations"),
            claude_path: text("claude_path"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_have_defaults_and_refuse_nonsense() {
        let c = Config::from(&Map::new());
        assert_eq!((c.pause_seconds, c.max_steps, c.voice, c.shortcut.as_str()), (1.2, 40, true, "<Super>s"));
        let odd = serde_json::from_str(r#"{"max_steps": "many", "voice": false, "pause_seconds": 2}"#).unwrap();
        let c = Config::from(&odd);
        assert_eq!((c.max_steps, c.voice, c.pause_seconds), (40, false, 2.0));
        assert!(check("effort", "extreme").is_err() && check("max_steps", "0").is_err() && check("colour", "x").is_err() && check("shortcut", "s").is_err());
        assert_eq!(check("voice", "off"), Ok(false.into()));
        assert_eq!(check("instructions", "true"), Ok("true".into()));
    }
}
