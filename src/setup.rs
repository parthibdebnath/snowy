//! `snowy setup` and `snowy doctor`: gets a computer ready for Snowy, undoes that, and says what is missing.
//!
//! The desktop settings that are changed are noted in a file first, so that they can be put back.

use crate::config::{self, Config};
use crate::{engine, mic};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CINNAMON: &str = "org.cinnamon.desktop.keybindings";
const CINNAMON_SLOTS: &str = "/org/cinnamon/desktop/keybindings/custom-keybindings";
const GNOME: &str = "org.gnome.settings-daemon.plugins.media-keys";
const GNOME_SLOT: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/snowy/";
const GNOME_SHELL: &str = "org.gnome.shell.keybindings";
const FETCH: &str = include_str!("../speech/fetch.sh");

fn run(name: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(name).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{name}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(format!("{name} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
    }
}

/// The strings in a list as gsettings prints it: `['a', 'b']` or `@as []`.
fn list(text: &str) -> Vec<String> {
    text.split('\'').skip(1).step_by(2).map(String::from).collect()
}

fn as_list(items: &[String]) -> String {
    if items.is_empty() { "@as []".into() } else { format!("[{}]", items.iter().map(|i| format!("'{i}'")).collect::<Vec<_>>().join(", ")) }
}

/// Whether two shortcuts are the same keys, however they are written.
fn same(a: &str, b: &str) -> bool {
    let plain = |s: &str| {
        let s = s.to_lowercase().replace("<primary>", "<ctrl>").replace("<control>", "<ctrl>").replace("<mod4>", "<super>");
        let (mut mods, key) = s.rsplit_once('>').map_or((Vec::new(), s.clone()), |(m, k)| (m.split('>').map(|m| m.trim_start_matches('<').to_string()).collect(), k.to_string()));
        mods.sort();
        (mods, key)
    };
    plain(a) == plain(b)
}

pub fn valid(keys: &str) -> bool {
    let key = keys.rsplit('>').next().unwrap_or("");
    keys.starts_with('<') && !key.is_empty() && keys.chars().all(|c| c.is_ascii_alphanumeric() || "<>_".contains(c)) && keys.matches('<').count() == keys.matches('>').count()
}

fn notes() -> PathBuf {
    config::config_file().with_file_name("shortcut-backup")
}

fn note(line: &str) -> Result<(), String> {
    let path = notes();
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    if old.lines().any(|l| l == line) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().expect("inside a folder")).map_err(|e| e.to_string())?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())
}

fn desktop() -> String {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase()
}

/// Frees keys that the desktop uses for something else, and notes what they were.
fn free(schema: &str, key: &str, name: &str, keys: &str) -> Result<(), String> {
    let Ok(now) = run("gsettings", &["get", schema, key]) else { return Ok(()) };
    let all = list(&now);
    if all.iter().any(|k| same(k, keys)) {
        note(&format!("{name} {now}"))?;
        let rest: Vec<String> = all.into_iter().filter(|k| !same(k, keys)).collect();
        run("gsettings", &["set", schema, key, &as_list(&rest)])?;
    }
    Ok(())
}

/// Makes the desktop open Snowy with these keys. Returns false if it does not know this desktop.
pub fn shortcut(keys: &str) -> Result<bool, String> {
    if !valid(keys) {
        return Err(format!("\"{keys}\" is not a shortcut. Write it like <Super>s or <Ctrl><Alt>space."));
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let command = format!("{} toggle", me.display());
    if command.contains('\'') {
        return Err("Snowy is in a folder whose name has a quote in it.".into());
    }
    let desktop = desktop();
    remove_shortcut();
    if desktop.contains("cinnamon") {
        free(CINNAMON, "show-desklets", "show-desklets", keys)?;
        let taken = list(&run("gsettings", &["get", CINNAMON, "custom-list"])?);
        let empty = |n: &String| !taken.contains(n) && run("dconf", &["read", &format!("{CINNAMON_SLOTS}/{n}/command")]).is_ok_and(|v| v.is_empty());
        let slot = (0..200).map(|n| format!("custom{n}")).find(empty).ok_or("There is no room for another shortcut.")?;
        note(&format!("slot {slot}"))?;
        for (k, v) in [("name", "'Snowy'".to_string()), ("command", format!("'{command}'")), ("binding", format!("['{keys}']"))] {
            run("dconf", &["write", &format!("{CINNAMON_SLOTS}/{slot}/{k}"), &v])?;
        }
        let mut all = taken;
        all.push(slot);
        run("gsettings", &["set", CINNAMON, "custom-list", &as_list(&all)])?;
    } else if desktop.contains("gnome") || desktop.contains("unity") {
        free(GNOME_SHELL, "toggle-quick-settings", "quick-settings", keys)?;
        let at = format!("{GNOME}.custom-keybinding:{GNOME_SLOT}");
        note("gnome-slot snowy")?;
        for (k, v) in [("name", "Snowy"), ("command", &command), ("binding", keys)] {
            run("gsettings", &["set", &at, k, v])?;
        }
        let mut all = list(&run("gsettings", &["get", GNOME, "custom-keybindings"])?);
        if !all.iter().any(|s| s == GNOME_SLOT) {
            all.push(GNOME_SLOT.into());
        }
        run("gsettings", &["set", GNOME, "custom-keybindings", &as_list(&all)])?;
    } else if desktop.contains("xfce") {
        let at = format!("/commands/custom/{keys}");
        if let Ok(old) = run("xfconf-query", &["-c", "xfce4-keyboard-shortcuts", "-p", &at]) {
            return Err(format!("{keys} already runs \"{old}\". Choose other keys with: snowy config shortcut KEYS"));
        }
        note(&format!("xfce {keys}"))?;
        run("xfconf-query", &["-c", "xfce4-keyboard-shortcuts", "-p", &at, "-n", "-t", "string", "-s", &command])?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

/// Puts back what `shortcut` changed.
pub fn remove_shortcut() {
    let Ok(text) = std::fs::read_to_string(notes()) else { return };
    for line in text.lines() {
        let Some((what, value)) = line.split_once(' ') else { continue };
        let done = match what {
            "show-desklets" => run("gsettings", &["set", CINNAMON, "show-desklets", value]),
            "quick-settings" => run("gsettings", &["set", GNOME_SHELL, "toggle-quick-settings", value]),
            "slot" => run("gsettings", &["get", CINNAMON, "custom-list"]).and_then(|l| {
                let rest: Vec<String> = list(&l).into_iter().filter(|s| s != value).collect();
                run("gsettings", &["set", CINNAMON, "custom-list", &as_list(&rest)])?;
                run("dconf", &["reset", "-f", &format!("{CINNAMON_SLOTS}/{value}/")])
            }),
            "gnome-slot" => run("gsettings", &["get", GNOME, "custom-keybindings"]).and_then(|l| {
                let rest: Vec<String> = list(&l).into_iter().filter(|s| s != GNOME_SLOT).collect();
                run("gsettings", &["set", GNOME, "custom-keybindings", &as_list(&rest)])?;
                run("dconf", &["reset", "-f", GNOME_SLOT])
            }),
            "xfce" => run("xfconf-query", &["-c", "xfce4-keyboard-shortcuts", "-p", &format!("/commands/custom/{value}"), "-r"]),
            _ => continue,
        };
        if let Err(e) = done {
            eprintln!("snowy: {e}");
        }
    }
    let _ = std::fs::remove_file(notes());
}

fn fetch_speech() -> bool {
    // As a file rather than on the input, which the downloads would read from.
    Command::new("bash").args(["-c", FETCH, "snowy"]).arg(config::speech_dir()).stdin(Stdio::null()).status().is_ok_and(|s| s.success())
}

pub fn say_shortcut(keys: &str) {
    match shortcut(keys) {
        Ok(true) => println!("Shortcut: {keys} opens Snowy."),
        Ok(false) => println!("Shortcut: this desktop is not one Snowy can set up. In its keyboard settings, make {keys} run: snowy toggle"),
        Err(e) => println!("Shortcut: not set. {e}"),
    }
}

pub fn command(args: &[String]) -> i32 {
    let has = |f: &str| args.iter().any(|a| a == f);
    if let Some(odd) = args.iter().find(|a| !["--no-voice", "--no-shortcut", "--undo"].contains(&a.as_str())) {
        eprintln!("snowy: unknown option {odd}\nusage: snowy setup [--no-voice] [--no-shortcut] | snowy setup --undo");
        return 2;
    }
    if has("--undo") {
        remove_shortcut();
        let _ = std::fs::remove_dir_all(config::speech_dir());
        // The small helper on the phone, if one is connected.
        let _ = Command::new("timeout").args(["5", "adb", "-d", "shell", "rm", "-f", "/data/local/tmp/snowy-mic.jar"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        println!("The shortcut and the speech model are gone. Settings are still in {}.", config::config_file().parent().expect("inside a folder").display());
        return 0;
    }
    if !has("--no-voice") && !fetch_speech() {
        println!("Speech: not installed. You can type to Snowy meanwhile. Try again with: snowy setup");
    }
    if !has("--no-shortcut") {
        say_shortcut(&Config::load().shortcut);
    }
    println!();
    doctor()
}

fn found(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Says what works and what is missing. Returns 1 if Snowy cannot work.
pub fn doctor() -> i32 {
    let cfg = Config::load();
    let mut code = 0;
    let mut row = |ok: Option<bool>, what: &str, more: &str| {
        // Missing, but Snowy works without it: a dash.
        println!("  {} {what}{}{more}", match ok { Some(true) => "✓", Some(false) => "✗", None => "–" }, if more.is_empty() { "" } else { ": " });
        if ok == Some(false) {
            code = 1;
        }
    };
    println!("Snowy {}", env!("CARGO_PKG_VERSION"));
    let wayland = std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "wayland") || std::env::var_os("WAYLAND_DISPLAY").is_some();
    let x11 = std::env::var_os("DISPLAY").is_some();
    row(Some(x11 && !wayland), "X11 session", if wayland { "this is Wayland, which does not let Snowy see or move windows. Choose an Xorg/X11 session when you log in" } else if x11 { "" } else { "no display" });
    match engine::find_cli(&cfg) {
        Some(p) => row(Some(true), "Claude Code", &p.display().to_string()),
        None => row(Some(false), "Claude Code", "not found. Install it from https://code.claude.com and sign in"),
    }
    let user = run("systemctl", &["--user", "show", "-p", "Version"]);
    row(Some(user.is_ok() && found("systemd-run")), "systemd user session", if user.is_ok() { "" } else { "needed to run commands safely" });
    row(Some(found("gio")), "gio", if found("gio") { "" } else { "needed to open things and for the Trash. Install libglib2.0-bin or glib2" });
    let speech = config::has_speech();
    row(speech.then_some(true), "Speech recognition", if speech { "" } else { "not installed. Run: snowy setup" });
    if speech {
        match mic::choose(&cfg.microphone) {
            mic::Choice::Computer(s) => row(Some(true), "Microphone", &s.unwrap_or_else(|| "the default one".into())),
            mic::Choice::Phone(_) if !found("pactl") => row(None, "Microphone", "install pulseaudio-utils to use the computer's"),
            mic::Choice::Phone(s) => {
                let adb = found("adb") || config::home().join(".local/bin/adb").exists();
                row(adb.then_some(true), "Microphone", &format!("an Android phone on USB{}", if adb { String::new() } else { ". adb is not installed, and this computer has no microphone".into() } + &if s.is_empty() { s } else { format!(" ({s})") }))
            }
        }
    }
    let set = std::fs::read_to_string(notes()).is_ok_and(|n| n.lines().any(|l| l.starts_with("slot") || l.starts_with("gnome-slot") || l.starts_with("xfce")));
    row(set.then_some(true), "Shortcut", &if set { cfg.shortcut } else { "not set by Snowy. Make a key run: snowy toggle".into() });
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_survive_reading_and_writing() {
        for l in ["['<Super>s', 'x']", "@as []"] {
            assert_eq!(as_list(&list(l)), l);
        }
    }

    #[test]
    fn shortcuts_are_compared_by_their_keys() {
        assert!(same("<Super>s", "<super>S") && same("<Primary><Alt>t", "<Alt><Control>t"));
        assert!(!same("<Super>s", "<Super>d"));
        assert!(valid("<Super>s") && valid("<Ctrl><Alt>space"));
        assert!(!valid("s") && !valid("<Super>") && !valid("<Super>s' x"));
    }
}
