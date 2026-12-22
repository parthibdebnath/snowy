//! Simple commands, carried out at once without the model.
//!
//! "New tab", "press control W", "minimize this", "open Firefox": there is nothing to think about,
//! so nothing does. A request is taken only if every word of it is understood and it can mean only
//! one thing here. Anything else, however close, goes to the model as before. The actions are the
//! same tools the model uses, so the same permissions, refusals and log apply.

use crate::policy;
use crate::tools::{self, Tools};
use crate::x11::{App, X11};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Key combinations, in order.
    Keys(Vec<String>),
    /// Something the program in front has a shortcut for.
    Do(Verb),
    /// One of the windows tool's actions. No name: the window in use.
    Window(&'static str, Option<String>),
    /// Fills this part of the screen with the window in use.
    Tile(&'static str),
    Terminal,
    Open(String),
    Folder(&'static str),
    /// Arguments for wpctl, and what that does.
    Sound(String, String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verb {
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    ReopenTab,
    NewWindow,
    Reload,
    Back,
    Forward,
    ZoomIn,
    ZoomOut,
    Copy,
    Paste,
    Undo,
    SelectAll,
    Save,
}

/// How a simple command ended.
#[derive(Debug)]
pub enum End {
    Done(String),
    /// The model should take over. Says what has been done or tried so far, if anything.
    Think(String),
}

const MOST_WORDS: usize = 24;

/// What is asked for, if all of it is simple. `alone`: nothing was asked before, so that "it" can only be the window in use.
pub fn parse(text: &str, alone: bool) -> Option<Vec<Act>> {
    let text = text.strip_prefix("[Follow-up] ").unwrap_or(text);
    if text.len() > 200 || text.contains('\n') {
        return None;
    }
    let mut acts: Vec<Act> = Vec::new();
    // "Press up, then down": the second part is about keys too.
    let mut pressing = false;
    for (words, new_sentence) in parts(text)? {
        pressing &= !new_sentence;
        let words = trim(&words);
        if words.is_empty() {
            continue;
        }
        match (one(words, &mut pressing, alone)?, acts.last_mut()) {
            // Together, so that either all of them are pressed or none.
            (Act::Keys(more), Some(Act::Keys(k))) => k.extend(more),
            (a, _) => acts.push(a),
        }
    }
    (!acts.is_empty()).then_some(acts)
}

/// Seconds of silence after which this is surely complete. None: it is not a simple command.
pub fn patience(text: &str, pause: f32) -> Option<f32> {
    // More is coming.
    if parts(text)?.last().is_some_and(|(words, new_sentence)| words.is_empty() && !new_sentence) {
        return None;
    }
    let acts = parse(text, true)?;
    // Closing something is worth a moment in which to add "no, wait".
    let closes = acts.iter().any(|a| matches!(a, Act::Do(Verb::CloseTab) | Act::Window("close", _)));
    names_known(&acts).then_some(if closes { pause * 2.0 } else { pause })
}

/// Whether every program named is one there is.
fn names_known(acts: &[Act]) -> bool {
    acts.iter().all(|a| match a {
        Act::Open(n) | Act::Window(_, Some(n)) => is_terminal_name(n) || is_browser_name(n) || is_files_name(n) || !programs(n).is_empty(),
        _ => true,
    })
}

/// Words in small letters, split where one command may end and the next begin.
fn parts(text: &str) -> Option<Vec<(Vec<String>, bool)>> {
    let mut out = vec![(Vec::new(), true)];
    let mut count = 0;
    for raw in text.split_whitespace() {
        let ends = raw.ends_with([',', '.', ';', '!', '?']);
        let word = raw.trim_matches([',', '.', ';', '!', '?', '"', '“', '”']).to_lowercase().replace('’', "'");
        // "Ctrl+Shift+T" and "Ctrl-W" are written as one word.
        for w in word.replace('+', " plus ").replace('-', " ").split_whitespace() {
            count += 1;
            match w {
                "um" | "uh" | "uhm" | "er" | "erm" => {}
                "and" | "then" => out.push((Vec::new(), false)),
                _ => out.last_mut()?.0.push(w.to_string()),
            }
        }
        if ends {
            out.push((Vec::new(), !raw.ends_with([',', ';'])));
        }
    }
    (count <= MOST_WORDS).then_some(out)
}

/// Leaves out politeness at both ends.
fn trim(words: &[String]) -> &[String] {
    const BEFORE: [&[&str]; 19] = [&["okay"], &["ok"], &["now"], &["so"], &["hey"], &["hi"], &["oh"], &["yeah"], &["alright"], &["just"], &["please"],
        &["snowy"], &["can", "you"], &["could", "you"], &["would", "you"], &["will", "you"], &["go", "ahead"], &["let's"], &["also"]];
    const AFTER: [&[&str]; 6] = [&["please"], &["for", "me"], &["now"], &["snowy"], &["thanks"], &["thank", "you"]];
    let mut w = words;
    while let Some(p) = BEFORE.iter().find(|p| starts(w, p)) {
        w = &w[p.len()..];
    }
    while let Some(p) = AFTER.iter().find(|p| w.len() >= p.len() && starts(&w[w.len() - p.len()..], p)) {
        w = &w[..w.len() - p.len()];
    }
    w
}

fn starts(words: &[String], with: &[&str]) -> bool {
    words.len() >= with.len() && words.iter().zip(with).all(|(a, b)| a == b)
}

fn one(words: &[String], pressing: &mut bool, alone: bool) -> Option<Act> {
    let verb = matches!(words[0].as_str(), "press" | "hit" | "tap" | "push");
    if let Some(k) = keys(if verb { &words[1..] } else { words }, verb || *pressing) {
        *pressing = true;
        return Some(Act::Keys(k));
    }
    if verb {
        return None;
    }
    *pressing = false;
    let all = words.join(" ");
    phrase(&all).or_else(|| sound(&all)).or_else(|| window(words, alone)).or_else(|| open(words))
}

// --- keys ---

fn modifier(w: &str) -> Option<&'static str> {
    Some(match w {
        "ctrl" | "control" => "ctrl",
        "shift" => "shift",
        "alt" => "alt",
        "super" | "meta" | "windows" => "super",
        _ => return None,
    })
}

/// A key and how many words name it.
fn key(w: &[String]) -> Option<(String, usize)> {
    let next = w.get(1).map(String::as_str);
    let name = match (w.first()?.as_str(), next) {
        ("page", Some("up")) => return Some(("Page_Up".into(), 2)),
        ("page", Some("down")) => return Some(("Page_Down".into(), 2)),
        ("space", Some("bar")) => return Some(("space".into(), 2)),
        ("enter" | "return", _) => "Return",
        ("escape" | "esc", _) => "Escape",
        ("tab", _) => "Tab",
        ("space" | "spacebar", _) => "space",
        ("backspace", _) => "BackSpace",
        ("home", _) => "Home",
        ("end", _) => "End",
        ("up", _) => "Up",
        ("down", _) => "Down",
        ("left", _) => "Left",
        ("right", _) => "Right",
        ("plus", _) => "plus",
        ("minus", _) => "minus",
        (k, _) => {
            let f = k.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=12).contains(&n));
            let single = k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric();
            return (f || single).then(|| (k.to_string(), 1));
        }
    };
    let arrow = matches!(name, "Up" | "Down" | "Left" | "Right") && matches!(next, Some("arrow"));
    Some((name.into(), 1 + arrow as usize))
}

/// Key combinations one after another, such as "control tab control W twice".
fn keys(words: &[String], pressing: bool) -> Option<Vec<String>> {
    let (mut w, mut out) = (words, Vec::<String>::new());
    while !w.is_empty() {
        if w[0] == "the" {
            w = &w[1..];
        }
        let mut mods: Vec<&str> = Vec::new();
        while let Some(m) = w.first().and_then(|m| modifier(m)) {
            if mods.contains(&m) {
                return None;
            }
            mods.push(m);
            w = &w[1..];
            // "Control plus R", but "control plus" by itself is the plus key.
            if w.len() > 1 && w[0] == "plus" && (modifier(&w[1]).is_some() || key(&w[1..]).is_some()) {
                w = &w[1..];
            }
        }
        let (name, used) = match key(w) {
            Some(k) => k,
            // "Press the super key"
            None if mods == ["super"] && pressing && (w.is_empty() || w[0] == "key" || times(w).is_some()) => {
                mods.clear();
                ("super".into(), 0)
            }
            None => return None,
        };
        // A letter on its own is more likely a button than a key, and "right" may only be agreement.
        let clear = matches!(name.as_str(), "Return" | "Escape");
        if mods.is_empty() && !clear && (!pressing || name.len() == 1 || matches!(name.as_str(), "plus" | "minus")) {
            return None;
        }
        w = &w[used..];
        if w.first().is_some_and(|k| k == "key") {
            w = &w[1..];
        }
        mods.push(&name);
        let combo = mods.join("+");
        let mut n = 1;
        if let Some((t, used)) = times(w) {
            (n, w) = (t, &w[used..]);
        }
        out.extend(std::iter::repeat(combo).take(n));
    }
    (!out.is_empty() && out.len() <= 30).then_some(out)
}

fn times(w: &[String]) -> Option<(usize, usize)> {
    match w.first()?.as_str() {
        "once" | "again" => return Some((1, 1)),
        "twice" => return Some((2, 1)),
        _ => {}
    }
    const NUMBERS: [&str; 10] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
    let n = NUMBERS.iter().position(|x| *x == w[0]).map(|i| i + 1).or_else(|| w[0].parse().ok()).filter(|n| (1..=20).contains(n))?;
    matches!(w.get(1)?.as_str(), "times" | "time").then_some((n, 2))
}

// --- phrases ---

fn phrase(all: &str) -> Option<Act> {
    use Verb::*;
    let verb = match all {
        "new tab" | "open new tab" | "open a new tab" | "open another tab" | "open up a new tab" | "make a new tab" => NewTab,
        "close tab" | "close the tab" | "close this tab" | "close the current tab" => CloseTab,
        "next tab" | "go to the next tab" | "switch to the next tab" => NextTab,
        "previous tab" | "last tab" | "go to the previous tab" | "switch to the previous tab" => PreviousTab,
        "reopen tab" | "reopen the tab" | "reopen closed tab" | "reopen the closed tab" | "reopen the last tab" => ReopenTab,
        "new window" | "open new window" | "open a new window" | "open another window" => NewWindow,
        "refresh" | "reload" | "refresh the page" | "reload the page" | "refresh this page" | "reload this page" | "refresh page" | "reload page" => Reload,
        "go back" | "go back a page" | "go back one page" => Back,
        "go forward" | "go forward a page" | "go forward one page" => Forward,
        "zoom in" => ZoomIn,
        "zoom out" => ZoomOut,
        "copy" | "copy that" | "copy this" | "copy it" => Copy,
        "paste" | "paste that" | "paste it" | "paste it here" | "paste here" => Paste,
        "undo" | "undo that" => Undo,
        "select all" | "select everything" => SelectAll,
        "save" | "save this" | "save it" | "save the file" | "save this file" => Save,
        _ => {
            return Some(match all {
                "terminal" | "new terminal" | "new terminal window" | "open terminal" | "open a terminal" | "open new terminal" | "open a new terminal"
                | "open another terminal" | "open a terminal window" | "open a new terminal window" | "open another terminal window" | "open up a terminal"
                | "open up a new terminal" | "launch a terminal" | "start a terminal" => Act::Terminal,
                "left half" | "tile left" | "snap left" | "put this on the left half" | "put this window on the left half" | "tile this to the left" => Act::Tile("left"),
                "right half" | "tile right" | "snap right" | "put this on the right half" | "put this window on the right half" | "tile this to the right" => Act::Tile("right"),
                "full screen" | "fullscreen" | "make this full screen" | "make this fullscreen" => Act::Window("fullscreen", None),
                "exit full screen" | "exit fullscreen" | "leave full screen" => Act::Window("restore", None),
                _ => return None,
            })
        }
    };
    Some(Act::Do(verb))
}

fn sound(all: &str) -> Option<Act> {
    let volume = |v: String, said: String| Some(Act::Sound(format!("set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ {v}"), said));
    let mute = |on: u8, said: &str| Some(Act::Sound(format!("set-mute @DEFAULT_AUDIO_SINK@ {on}"), said.into()));
    match all {
        "volume up" | "turn up the volume" | "turn the volume up" | "turn volume up" | "louder" => return volume("10%+".into(), "Volume up".into()),
        "volume down" | "turn down the volume" | "turn the volume down" | "turn volume down" | "quieter" => return volume("10%-".into(), "Volume down".into()),
        "mute" | "mute the sound" | "mute the volume" | "mute the computer" => return mute(1, "Muted"),
        "unmute" | "unmute the sound" | "unmute the volume" | "unmute the computer" => return mute(0, "Sound on"),
        _ => {}
    }
    let rest = ["set the volume to ", "set volume to ", "turn the volume to ", "volume to ", "volume "].iter().find_map(|p| all.strip_prefix(p))?;
    let n: u8 = rest.trim_end_matches(" percent").trim_end_matches('%').parse().ok().filter(|n| *n <= 100)?;
    volume(format!("{n}%"), format!("Volume {n}%"))
}

/// "Minimize this", "close the Firefox window", "switch to Inkscape".
fn window(words: &[String], alone: bool) -> Option<Act> {
    let (action, used) = match (words[0].as_str(), words.get(1).map(String::as_str)) {
        ("focus", Some("on")) | ("switch", Some("to")) => ("focus", 2),
        ("focus", _) => ("focus", 1),
        ("minimize" | "minimise", _) => ("minimize", 1),
        ("maximize" | "maximise", _) => ("maximize", 1),
        ("center" | "centre", _) => ("center", 1),
        ("close", _) => ("close", 1),
        _ => return None,
    };
    let rest = words[used..].join(" ");
    let name = match rest.as_str() {
        // "Close" alone may well be the start of something longer.
        "" if matches!(action, "minimize" | "maximize") => None,
        "this" | "this window" | "the window" | "window" | "the current window" => None,
        // After other requests it may be the window those were about.
        "it" | "that" | "that window" if alone => None,
        "" | "it" | "that" | "that window" => return None,
        _ => {
            let n = rest.strip_prefix("the ").or_else(|| rest.strip_prefix("this ")).or_else(|| rest.strip_prefix("my ")).unwrap_or(&rest);
            Some(n.strip_suffix(" window").or_else(|| n.strip_suffix(" app")).unwrap_or(n).to_string())
        }
    };
    if action == "focus" && name.is_none() || name.as_deref().is_some_and(|n| n.is_empty() || n.ends_with("tab") || is_agent(n)) {
        return None;
    }
    Some(Act::Window(action, name))
}

fn open(words: &[String]) -> Option<Act> {
    if !matches!(words[0].as_str(), "open" | "launch" | "start") {
        return None;
    }
    let mut w = &words[1..];
    if w.first().is_some_and(|x| x == "up") {
        w = &w[1..];
    }
    if w.first().is_some_and(|x| matches!(x.as_str(), "the" | "my")) {
        w = &w[1..];
    }
    let name = w.join(" ");
    let folder = match name.strip_suffix(" folder").unwrap_or(&name) {
        "documents" => "Documents",
        "downloads" => "Downloads",
        "desktop" => "Desktop",
        "pictures" => "Pictures",
        "music" if name.ends_with("folder") => "Music",
        "videos" if name.ends_with("folder") => "Videos",
        "home" | "files" | "file manager" | "finder" => "",
        _ => {
            let name = name.strip_suffix(" app").unwrap_or(&name);
            let vague = name.is_empty() || matches!(name, "it" | "that" | "this") || is_agent(name) || is_terminal_name(name);
            return (!vague).then(|| Act::Open(name.to_string()));
        }
    };
    Some(Act::Folder(folder))
}

// --- names ---

/// Including what the recogniser makes of "Claude". Agents are the model's to start.
fn is_agent(name: &str) -> bool {
    policy::AGENTS.contains(&name) || name.split(' ').any(|w| matches!(w, "claude" | "cloud" | "clod" | "clawed" | "quad" | "agent" | "session"))
}

fn is_terminal_name(n: &str) -> bool {
    n == "terminal"
}

fn is_browser_name(n: &str) -> bool {
    matches!(n, "browser" | "web browser")
}

fn is_files_name(n: &str) -> bool {
    matches!(n, "files" | "file manager" | "finder")
}

fn is_browser(class: &str) -> bool {
    ["firefox", "chrom", "brave", "vivaldi", "opera", "librewolf", "epiphany", "msedge", "zen"].iter().any(|b| class.contains(b))
}

fn squeeze(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// "org.inkscape.Inkscape.desktop" is inkscape.
fn stem(id: &str) -> String {
    squeeze(id.trim_end_matches(".desktop").rsplit('.').next().unwrap_or(""))
}

/// Installed applications called exactly this, as (id, name). The names people see come first.
fn programs(name: &str) -> Vec<(String, String)> {
    let (n, all) = (squeeze(name), tools::app_names());
    let pick = |f: &dyn Fn(&(String, String)) -> bool| all.iter().filter(|a| f(a)).cloned().collect::<Vec<_>>();
    let named = pick(&|a| squeeze(&a.1) == n);
    if named.is_empty() { pick(&|a| stem(&a.0) == n) } else { named }
}

/// Whether a window belongs to the program of this name.
fn belongs(w: &App, name: &str, program: Option<&(String, String)>) -> bool {
    if is_terminal_name(name) {
        return policy::is_terminal(&w.class);
    }
    if is_browser_name(name) {
        return is_browser(&w.class);
    }
    if is_files_name(name) {
        return policy::is_files(&w.class);
    }
    let (n, s) = (squeeze(name), program.map(|p| stem(&p.0)));
    w.class.split(' ').any(|c| {
        let last = squeeze(c.rsplit('.').next().unwrap_or(c));
        !last.is_empty() && (last == n || squeeze(c) == n || Some(&last) == s.as_ref())
    })
}

// --- doing it ---

fn call(t: &Tools, name: &str, args: Value) -> Result<String, String> {
    let r = t.call(name, &args);
    let said = r["content"][0]["text"].as_str().unwrap_or("").to_string();
    if r["isError"] == true { Err(said) } else { Ok(said) }
}

/// The keys for this in a program of this kind, or None where they could mean something else.
fn shortcut(v: Verb, class: &str) -> Option<&'static str> {
    use Verb::*;
    let (web, term, files) = (is_browser(class), policy::is_terminal(class), policy::is_files(class));
    Some(match v {
        NewTab if term => "ctrl+shift+t",
        NewTab if web || files => "ctrl+t",
        CloseTab if term => "ctrl+shift+w",
        CloseTab if web || files => "ctrl+w",
        NextTab if web || term || files => "ctrl+Page_Down",
        PreviousTab if web || term || files => "ctrl+Page_Up",
        ReopenTab if web => "ctrl+shift+t",
        NewWindow if web || files => "ctrl+n",
        Reload if web => "ctrl+r",
        Reload if files => "F5",
        Back if web || files => "alt+Left",
        Forward if web || files => "alt+Right",
        ZoomIn if web || term => "ctrl+plus",
        ZoomOut if web || term => "ctrl+minus",
        Copy if term => "ctrl+shift+c",
        Paste if term => "ctrl+shift+v",
        // In a file manager these would act on files.
        _ if term || files => return None,
        Copy => "ctrl+c",
        Paste => "ctrl+v",
        Undo => "ctrl+z",
        SelectAll => "ctrl+a",
        Save if !web => "ctrl+s",
        _ => return None,
    })
}

fn step(keys: &[String]) -> Value {
    let mut steps = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        // The window manager has to finish with one such shortcut before it takes the next.
        if i > 0 && keys[i - 1].contains("super") {
            steps.push(json!({"do": "wait", "amount": 300}));
        }
        steps.push(json!({"do": "keys", "keys": k}));
    }
    json!({"steps": steps})
}

/// Ok: what was done, in a few words. Err: why the model is needed; empty if only because it is not clear what is meant.
fn act(a: &Act, t: &Tools, x: &X11, used: Option<u32>) -> Result<String, String> {
    let unclear = || Err(String::new());
    let front = || used.and_then(|w| x.app(w)).filter(|a| !a.minimized);
    let class = || front().map(|a| a.class).unwrap_or_default();
    match a {
        Act::Keys(k) => {
            // In a terminal these interrupt or do nothing, which may not be what is wanted.
            if policy::is_terminal(&class()) && k.iter().any(|k| matches!(k.as_str(), "ctrl+c" | "ctrl+v" | "ctrl+x")) {
                return unclear();
            }
            call(t, "computer", step(k))?;
            Ok(format!("Pressed {}", k.join(", ")))
        }
        Act::Do(v) => {
            let Some(k) = shortcut(*v, &class()) else { return unclear() };
            call(t, "computer", step(&[k.to_string()]))?;
            Ok(label(a))
        }
        Act::Window(action, name) => {
            let win = match name {
                None => front(),
                Some(n) => {
                    let found = if is_terminal_name(n) || is_browser_name(n) || is_files_name(n) { Vec::new() } else { programs(n) };
                    let mut open = x.apps().into_iter().filter(|w| belongs(w, n, found.first()));
                    let first = open.next();
                    // With several, it takes more than the name to tell which.
                    if open.next().is_some() { None } else { first }
                }
            };
            let Some(w) = win else { return unclear() };
            let said = call(t, "windows", json!({"action": action, "window_id": format!("{:#x}", w.id)}))?;
            Ok(if said.starts_with("Done.") { label(a) } else if *action == "close" { "The window is asking something before it closes.".into() } else { said })
        }
        Act::Tile(place) => {
            let Some(w) = front() else { return unclear() };
            call(t, "windows", json!({"action": "tile", "place": place, "window_id": format!("{:#x}", w.id)}))?;
            Ok(label(a))
        }
        Act::Terminal => call(t, "open_terminal", json!({"cwd": "~"})).map(|_| label(a)),
        Act::Folder(f) => call(t, "open_target", json!({"target": format!("~/{f}")})).map(|_| label(a)),
        Act::Open(name) => {
            let found = if is_browser_name(name) { Vec::new() } else { programs(name) };
            // Like clicking it in the dock: goes to its window if there is one.
            let open = x.apps().into_iter().find(|w| (is_browser_name(name) || found.len() == 1) && belongs(w, name, found.first()));
            if let Some(w) = open {
                return call(t, "windows", json!({"action": "focus", "window_id": format!("{:#x}", w.id)})).map(|_| label(a));
            }
            let [(id, name)] = found.as_slice() else { return unclear() };
            call(t, "open_app", json!({"app_id": id})).map(|_| format!("Opened {name}"))
        }
        Act::Sound(args, said) => {
            let r = call(t, "run_command", json!({"command": format!("wpctl {args}"), "summary": said, "risk": "safe"}))?;
            if r.starts_with("exit code 0") { Ok(said.clone()) } else { Err(r) }
        }
    }
}

/// Said when it is done, and shown while it is being done.
pub fn label(a: &Act) -> String {
    use Verb::*;
    match a {
        Act::Keys(k) => format!("Pressing {}", k.join(", ")),
        Act::Do(v) => match v {
            NewTab => "New tab",
            CloseTab => "Closed the tab",
            NextTab => "Next tab",
            PreviousTab => "Previous tab",
            ReopenTab => "Reopened the tab",
            NewWindow => "New window",
            Reload => "Reloaded",
            Back => "Back",
            Forward => "Forward",
            ZoomIn => "Zoomed in",
            ZoomOut => "Zoomed out",
            Copy => "Copied",
            Paste => "Pasted",
            Undo => "Undone",
            SelectAll => "Selected all",
            Save => "Pressed save",
        }.into(),
        Act::Window(w, _) => match *w {
            "focus" => "Switched",
            "minimize" => "Minimized",
            "maximize" => "Maximized",
            "center" => "Centered",
            "close" => "Closed",
            "fullscreen" => "Full screen",
            _ => "Restored",
        }.into(),
        Act::Tile(p) => format!("On the {p} half"),
        Act::Terminal => "New terminal".into(),
        Act::Open(n) => format!("Opened {n}"),
        Act::Folder(f) => format!("Opened {}", if f.is_empty() { "your home folder" } else { f }),
        Act::Sound(_, said) => said.clone(),
    }
}

/// Carries out the commands in order. `used` is the window the user was in.
pub fn run(acts: &[Act], t: &Tools, used: Option<u32>) -> End {
    // Better to leave all of it to the model than to do half.
    if !names_known(acts) {
        return End::Think(String::new());
    }
    let Some(x) = X11::connect() else { return End::Think(String::new()) };
    let mut done: Vec<String> = Vec::new();
    for (i, a) in acts.iter().enumerate() {
        // Each command may have changed which window is in use.
        let now = if i == 0 { used.filter(|w| x.usable(*w)).or_else(|| x.active_window()) } else { x.active_window() };
        match act(a, t, &x, now) {
            Ok(s) => done.push(s),
            Err(why) if why.contains(tools::REFUSED) => return End::Done("Not allowed, so it was not done.".into()),
            Err(why) => {
                let mut note = String::new();
                if !done.is_empty() {
                    note = format!("Already done, do not repeat: {}. ", done.join("; "));
                }
                if !why.is_empty() {
                    note += &format!("Tried: {a:?}. Result: {why}");
                }
                return End::Think(note.trim().into());
            }
        }
    }
    End::Done(done.join(". "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys_of(text: &str) -> Vec<String> {
        match parse(text, false).as_deref() {
            Some([Act::Keys(k)]) => k.clone(),
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn keys_are_read_as_people_say_them() {
        for (said, want) in [
            ("Press Ctrl tab.", "ctrl+Tab"),
            ("[Follow-up] Okay Hit Ctrl A and then Ctrl C", "ctrl+a ctrl+c"),
            ("[Follow-up] Um hit Ctrl Tab, Ctrl W", "ctrl+Tab ctrl+w"),
            ("hit ctrl tab ctrl w", "ctrl+Tab ctrl+w"),
            ("[Follow-up] Control plus R", "ctrl+r"),
            ("Ctrl+Shift+T", "ctrl+shift+t"),
            ("Press Ctrl Meta plus D.", "ctrl+super+d"),
            ("[Follow-up] Hit meta plus up And then meta plus right.", "super+Up super+Right"),
            ("Okay, now press Ctrl minus three times.", "ctrl+minus ctrl+minus ctrl+minus"),
            ("Press control plus", "ctrl+plus"),
            ("[Follow-up] Hit the super key again.", "super"),
            ("Uh press Super plus space.", "super+space"),
            ("[Follow-up] Enter.", "Return"),
            ("Uh press enter twice.", "Return Return"),
            ("press the right arrow key", "Right"),
            ("Press up, then down", "Up Down"),
            ("Hit escape please", "Escape"),
            ("press page down", "Page_Down"),
        ] {
            assert_eq!(keys_of(said).join(" "), want, "{said}");
        }
    }

    #[test]
    fn simple_commands_are_known() {
        for (said, want) in [
            ("Open a terminal.", Act::Terminal),
            ("Can you open a new terminal window", Act::Terminal),
            ("[Follow-up] Okay, um Can you Open a new tab", Act::Do(Verb::NewTab)),
            ("New tab", Act::Do(Verb::NewTab)),
            ("Minimize this", Act::Window("minimize", None)),
            ("Close uh the Terminal window.", Act::Window("close", Some("terminal".into()))),
            ("Focus the Inkscape window.", Act::Window("focus", Some("inkscape".into()))),
            ("[Follow-up] Open Firefox?", Act::Open("firefox".into())),
            ("Open my downloads folder", Act::Folder("Downloads")),
        ] {
            assert_eq!(parse(said, false), Some(vec![want]), "{said}");
        }
        assert_eq!(parse("Set the volume to 40%", true), Some(vec![Act::Sound("set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ 40%".into(), "Volume 40%".into())]));
        assert_eq!(parse("New tab, then press ctrl L", true), Some(vec![Act::Do(Verb::NewTab), Act::Keys(vec!["ctrl+l".into()])]));
        assert_eq!(parse("Center it", true), Some(vec![Act::Window("center", None)]));
    }

    #[test]
    fn everything_else_is_left_to_the_model() {
        for said in [
            "", "Um", "Right.", "Up", "A", "Press the thing. Wait, no, go to quick setup", "press save the button", "Press X", "Hit thanks",
            "Don't press enter", "New tab, no, close it", "You hit enter once or twice, rather", "Uh five. Uh press the right arrow.",
            "Type new tab", "Type in slash usage and hit enter", "Open a terminal in documents", "Open a terminal and run the tests",
            "Open a new Firefox instance. And open Gmail", "Now open a new tab and close the Gmail tab.", "Close the other tab.", "Close",
            "Open Claude", "Open cloud", "Start an agent", "Center that window", "Minimize it", "Close it", "Close everything", "Close all windows",
            "Go to documents, then space, and open Claude", "What time is it?", "Turn up my phone volume to 50%", "Open it", "Open the terminal",
            "Press the super secret button", "Ctrl T and then Ctrl T. Tab Ctrl W", "Press enter a hundred times", "press home button",
        ] {
            let got = parse(said, false);
            // Names are only looked up later, and unknown ones go to the model then.
            let named = |a: &Act| matches!(a, Act::Open(n) | Act::Window(_, Some(n)) if programs(n).is_empty() && !is_terminal_name(n));
            assert!(got.as_ref().is_none_or(|g| g.iter().any(named)), "{said}: {got:?}");
        }
    }

    #[test]
    fn only_complete_commands_are_sent_early() {
        assert_eq!((patience("New tab", 0.25), patience("Close the tab", 0.25)), (Some(0.25), Some(0.5)));
        for said in ["Open", "Open a", "Press ctrl", "Open Nonexistentia", "Open a terminal in", "New tab and go to", "Type new tab", "Open a terminal and", "New tab,", "New tab and then"] {
            assert_eq!(patience(said, 0.25), None, "{said}");
        }
    }

    #[test]
    fn shortcuts_fit_the_program() {
        assert_eq!(shortcut(Verb::NewTab, "navigator firefox"), Some("ctrl+t"));
        assert_eq!(shortcut(Verb::NewTab, "ghostty com.mitchellh.ghostty"), Some("ctrl+shift+t"));
        assert_eq!(shortcut(Verb::NewTab, "inkscape org.inkscape.inkscape"), None);
        assert_eq!(shortcut(Verb::Paste, "nemo nemo"), None);
        assert_eq!(shortcut(Verb::Undo, "nemo nemo"), None);
    }
}
