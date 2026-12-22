//! The actions Snowy can take. Each one passes through policy.rs and runs in the panel's process,
//! on the thread of the call that asked for it.

use crate::backdrop::{self, Area};
use crate::config::{self, Config};
use crate::grants::Grants;
use crate::input::{Input, Settle};
use crate::policy::{self, verdict, Level, Verdict};
use crate::x11::{self, X11};
use crate::Cmd;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use winit::event_loop::EventLoopProxy;

const OUTPUT_LIMIT: u64 = 12_000;
const PLACES: [&str; 8] = ["left", "right", "top", "bottom", "top_left", "top_right", "bottom_left", "bottom_right"];
/// How a refusal by the user begins. No other way to do the same thing may be tried after it.
pub const REFUSED: &str = "The user said no.";
const APPROVAL_TIME: Duration = Duration::from_secs(180);

pub fn specs() -> Value {
    let s = json!({"type": "string"});
    let tool = |name: &str, about: &str, required: &[&str], props: Value| {
        json!({"name": name, "description": about,
               "inputSchema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
    };
    json!([
        tool("run_command", "Run a bash command without a window and get its output. Use for making folders, finding, reading, \
             copying and changing files, settings, volume, media, system information and so on.",
             &["command", "summary", "risk"],
             json!({"command": s, "cwd": {"type": "string", "description": "Working directory. Default: home"},
                    "summary": {"type": "string", "description": "What this does, in a few plain words, for the user"},
                    "risk": {"type": "string", "enum": ["safe", "destructive"],
                             "description": "destructive if it could lose data, interrupt work, send something out, or be hard to undo"}})),
        tool("write_file", "Create or replace a text file.", &["path", "content"], json!({"path": s, "content": s})),
        tool("open_terminal", "Open a visible terminal window in a folder, optionally running a command the user should see. \
             The window stays open afterwards.", &["cwd"], json!({"cwd": s, "command": s})),
        tool("start_agent", "Start a coding agent session (Claude Code unless another is named) in a folder. It opens in a terminal \
             window for the user to work with. Call it once for each agent wanted.", &["cwd"],
             json!({"cwd": s,
                    "task": {"type": "string", "description": "What the user wants the agent to do, complete and cleaned up. Leave out to just open it"},
                    "agent": {"type": "string", "enum": policy::AGENTS},
                    "model": {"type": "string", "description": "Only if the user names one, for example opus, sonnet or haiku"},
                    "resume": {"type": "boolean", "description": "Continue the latest session in that folder instead of a new one"},
                    "background": {"type": "boolean", "description": "Claude Code only: run without a window. Needs a task"}})),
        tool("find_apps", "List installed applications whose name matches. An empty query lists all.", &["query"], json!({"query": s})),
        tool("open_app", "Start an installed application by its id from find_apps, optionally with files or URLs.",
             &["app_id"], json!({"app_id": s, "targets": {"type": "array", "items": s}})),
        tool("open_target", "Open a file, folder or http(s) URL in its default application.", &["target"], json!({"target": s})),
        tool("move_to_trash", "Move files or folders to the Trash. The only way to delete. The user is asked first.",
             &["paths"], json!({"paths": {"type": "array", "items": s, "description": "Paths, no wildcards"}})),
        tool("admin_command", "Open a terminal which runs one command with sudo; the user types the password. Give the command \
             without sudo. Only apt, systemctl, ufw, timedatectl and hostnamectl. You do not see the output.",
             &["command", "summary"], json!({"command": s, "summary": s})),
        tool("windows", "Everything about windows, without permission: focus, minimize, maximize, fullscreen, restore (undo those), close \
             (asks the app politely), center (the true centre of the screen), move (keeps the size), resize, or tile (fills that part of \
             the screen). The answer says how the window is afterwards and which one is in front. Each request already lists them.",
             &["action"],
             json!({"action": {"type": "string", "enum": ["list", "focus", "minimize", "maximize", "fullscreen", "restore", "close", "center", "move", "resize", "tile"]},
                    "window_id": {"type": "string", "description": "From the list. Leave out for the window in use"},
                    "place": {"type": "string", "enum": PLACES, "description": "For move and tile"},
                    "x": {"type": "integer", "description": "For move without a place: left edge in screen pixels"}, "y": {"type": "integer"},
                    "width": {"type": "integer", "description": "For resize, in screen pixels"}, "height": {"type": "integer"}})),
        tool("token_usage", "How many tokens Snowy has used today, this week and in all.", &[], json!({})),
        tool("look_at_screen", "Take a screenshot. Only when the request needs seeing the screen. Coordinates in the image are \
             the ones to use for mouse clicks.", &[], json!({})),
        tool("type_text", "Put text where the cursor is, in the window the user was using when they called Snowy (or the one you \
             focused since). Use this whenever the user dictates or asks you to type or write something there. Give the finished \
             text with real line breaks. It never presses Return or sends anything.", &["text"], json!({"text": s})),
        tool("computer", "Use the mouse and keyboard, in any window including terminals. Give every step you are sure of in one call: \
             they run in order within milliseconds, and stop at the first that fails. The answer names the window that has the \
             keyboard afterwards.", &["steps"],
             json!({"steps": {"type": "array", "minItems": 1, "maxItems": 60, "items": {"type": "object", "required": ["do"], "additionalProperties": false,
                        "properties": {
                            "do": {"type": "string", "enum": ["keys", "type", "click", "double_click", "right_click", "middle_click", "move", "drag", "scroll", "wait"]},
                            "keys": {"type": "string", "description": "One combination, for example ctrl+Tab or Return"},
                            "text": {"type": "string", "description": "For type. A line break presses Return"},
                            "x": {"type": "integer", "description": "From the latest screenshot"}, "y": {"type": "integer"},
                            "to_x": {"type": "integer"}, "to_y": {"type": "integer"},
                            "amount": {"type": "integer", "description": "For scroll: notches, negative is up. For wait: milliseconds"}}}},
                    "look": {"type": "boolean", "description": "Also return a screenshot once the window has settled. Only if you need to see the result"}})),
    ])
}

/// An approval the panel must show. Dropping `answer` counts as no.
#[derive(Debug)]
pub struct Ask {
    pub title: String,
    pub detail: String,
    pub reason: String,
    /// Only a permission, which may be given by voice. Anything else needs a click.
    pub plain: bool,
    pub answer: mpsc::Sender<bool>,
}

type Outcome = Result<String, String>;

pub struct Tools {
    cfg: Config,
    proxy: EventLoopProxy<Cmd>,
    stopped: AtomicBool,
    /// The user has said something more, which the engine learns once the current call returns.
    nudged: AtomicBool,
    steps: AtomicU32,
    granted: Mutex<HashSet<&'static str>>,
    grants: Arc<Mutex<Grants>>,
    /// Input happens one call at a time. Holds when one last failed.
    acting: Mutex<Option<Instant>>,
    /// Typed in a terminal and not yet entered.
    line: Mutex<String>,
    asking: Mutex<()>,
    scopes: Mutex<HashSet<String>>,
    /// The window the user was in, until the request itself moves to another.
    target: Mutex<Option<u32>>,
    /// The window last seen with the keyboard, and since when.
    front: Mutex<(Option<u32>, Instant)>,
}

fn text(args: &Value, key: &str) -> Result<String, String> {
    args[key].as_str().map(String::from).ok_or_else(|| format!("{key} is missing."))
}

fn expand(path: &str) -> PathBuf {
    let home = config::home();
    let p = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => home.join(path),
    };
    policy::normalize(&p)
}

pub fn tilde(path: &Path) -> String {
    match path.strip_prefix(config::home()) {
        Ok(r) if r.as_os_str().is_empty() => "~".into(),
        Ok(r) => format!("~/{}", r.display()),
        Err(_) => path.display().to_string(),
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).exists()))
}

/// Files and web addresses only: other schemes can trigger actions in other programs.
fn as_target(t: &str) -> Outcome {
    let scheme = t.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        Some("http" | "https") => return Ok(t.to_string()),
        Some(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) => {
            return Err("Only files, folders and http(s) addresses can be opened.".into())
        }
        _ => {}
    }
    let p = expand(t);
    if !p.exists() {
        return Err(format!("{} does not exist.", p.display()));
    }
    if p.extension().is_some_and(|e| e == "desktop") {
        return Err("Use open_app to start applications.".into());
    }
    Ok(p.display().to_string())
}

struct App {
    id: String,
    name: String,
    about: String,
    file: PathBuf,
}

fn apps() -> Vec<App> {
    let data = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let flatpak = config::home().join(".local/share/flatpak/exports/share");
    let mut roots = vec![config::home().join(".local/share"), flatpak, "/var/lib/flatpak/exports/share".into()];
    roots.extend(data.split(':').map(PathBuf::from));
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for root in roots {
        let root = root.join("applications");
        let mut dirs = vec![root.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let file = e.path();
                if file.is_dir() {
                    dirs.push(file);
                    continue;
                }
                if file.extension().is_none_or(|x| x != "desktop") {
                    continue;
                }
                let id = file.strip_prefix(&root).unwrap_or(&file).to_string_lossy().replace('/', "-");
                // The first folder in the list wins, as it does for the desktop itself.
                if !seen.insert(id.clone()) {
                    continue;
                }
                let Ok(s) = std::fs::read_to_string(&file) else { continue };
                let entry = s.split("\n[").next().unwrap_or("");
                let get = |k: &str| entry.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or("").trim();
                if get("NoDisplay") == "true" || get("Hidden") == "true" || get("Type") != "Application" {
                    continue;
                }
                out.push(App { id, name: get("Name").into(), about: format!("{} {}", get("GenericName"), get("Comment")), file });
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// The ids and names of installed applications, read again after a minute.
pub fn app_names() -> Arc<Vec<(String, String)>> {
    type Names = Arc<Vec<(String, String)>>;
    static KNOWN: Mutex<Option<(Instant, Names)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap();
    if let Some((_, names)) = known.as_ref().filter(|k| k.0.elapsed() < Duration::from_secs(60)) {
        return names.clone();
    }
    let names: Names = Arc::new(apps().into_iter().map(|a| (a.id, a.name)).collect());
    *known = Some((Instant::now(), names.clone()));
    names
}

/// Waits for a process without polling. False if the time ran out.
fn wait(pid: u32, limit: Duration) -> bool {
    // SAFETY: pidfd_open returns a new descriptor or -1; poll gets one valid pollfd.
    unsafe {
        let raw = libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32;
        if raw < 0 {
            return true;
        }
        let _fd = OwnedFd::from_raw_fd(raw);
        let end = Instant::now() + limit;
        loop {
            let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
            let mut p = libc::pollfd { fd: raw, events: libc::POLLIN, revents: 0 };
            match libc::poll(&mut p, 1, left) {
                0 => return false,
                n if n > 0 => return true,
                _ => {} // interrupted
            }
        }
    }
}

impl Tools {
    pub fn new(cfg: Config, proxy: EventLoopProxy<Cmd>, target: Option<u32>, grants: Arc<Mutex<Grants>>) -> Self {
        Self {
            cfg,
            proxy,
            stopped: AtomicBool::new(false),
            nudged: AtomicBool::new(false),
            steps: AtomicU32::new(0),
            granted: Mutex::default(),
            grants,
            acting: Mutex::default(),
            line: Mutex::default(),
            asking: Mutex::new(()),
            scopes: Mutex::default(),
            target: Mutex::new(target),
            // The user was in it, so it is ready.
            front: Mutex::new((target, Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now))),
        }
    }

    /// Ends everything this request started that is still running.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let scopes: Vec<String> = self.scopes.lock().unwrap().iter().cloned().collect();
        for s in scopes {
            kill_scope(&s);
        }
    }

    /// Lets a long run of steps end early, so that what the user just said is heard at once.
    pub fn nudge(&self) {
        self.nudged.store(true, Ordering::SeqCst);
    }

    pub fn call(&self, name: &str, args: &Value) -> Value {
        let result = self.dispatch(name, args);
        self.log(name, args, result.as_ref().err());
        match result {
            Ok(content) => json!({"content": content, "isError": false}),
            Err(why) => json!({"content": [{"type": "text", "text": why}], "isError": true}),
        }
    }

    fn dispatch(&self, name: &str, a: &Value) -> Result<Value, String> {
        if self.steps.fetch_add(1, Ordering::Relaxed) >= self.cfg.max_steps {
            return Err("The step limit for one request has been reached. Stop and tell the user where things stand.".into());
        }
        self.live()?;
        if matches!(name, "open_app" | "open_target" | "open_terminal" | "start_agent") || name == "windows" && a["action"] == "focus" {
            *self.target.lock().unwrap() = None;
        }
        let said = match name {
            "run_command" => self.run_command(a),
            "write_file" => self.write_file(a),
            "open_terminal" => self.open_terminal(a),
            "start_agent" => self.start_agent(a),
            "admin_command" => self.admin_command(a),
            "find_apps" => find_apps(&text(a, "query")?),
            "open_app" => self.open_app(a),
            "open_target" => self.open_target(a),
            "move_to_trash" => self.move_to_trash(a),
            "windows" => self.in_turn(|| self.windows(a)),
            "token_usage" => Ok(crate::tokens::summary()),
            "type_text" => self.in_turn(|| self.type_text(a)),
            "computer" => return self.in_turn(|| self.computer(a)),
            "look_at_screen" => return self.in_turn(|| self.look_at_screen()),
            _ => Err("There is no such tool.".into()),
        }?;
        Ok(json!([{"type": "text", "text": said}]))
    }

    fn log(&self, name: &str, args: &Value, error: Option<&String>) {
        let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let row = json!({"time": when, "tool": name, "args": args, "result": error.map_or("ok", |e| e)});
        let write = || -> std::io::Result<()> {
            let path = config::make_state_dir()?.join("activity.jsonl");
            // Keeps one older file, so the log cannot grow without end.
            if std::fs::metadata(&path).is_ok_and(|m| m.len() > 2_000_000) {
                std::fs::rename(&path, path.with_extension("old.jsonl"))?;
            }
            let mut f = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path)?;
            f.write_all(format!("{row}\n").as_bytes())
        };
        if let Err(e) = write() {
            eprintln!("snowy: could not write the activity log: {e}");
        }
    }

    fn live(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err("The user stopped this request.".into());
        }
        Ok(())
    }

    fn step(&self, what: impl Into<String>) {
        let _ = self.proxy.send_event(Cmd::Step(what.into()));
    }

    /// Applies a verdict, asking the user if it calls for that. A grant covers the rest of the request.
    fn pass(&self, v: &Verdict, title: &str, detail: &str, grant: Option<&'static str>) -> Result<(), String> {
        if v.level == Level::Block {
            return Err(format!("Not allowed: {}", v.reason));
        }
        if v.level == Level::Confirm {
            let _one_at_a_time = self.asking.lock().unwrap();
            self.live()?;
            if !grant.is_some_and(|g| self.granted.lock().unwrap().contains(g)) {
                self.ask(title, detail, &v.reason, false)?;
                if let Some(g) = grant {
                    self.granted.lock().unwrap().insert(g);
                }
            }
        }
        self.live()
    }

    fn ask(&self, title: &str, detail: &str, reason: &str, plain: bool) -> Result<(), String> {
        let (answer, wait) = mpsc::channel();
        let ask = Ask { title: title.into(), detail: detail.into(), reason: reason.into(), plain, answer };
        let sent = self.proxy.send_event(Cmd::Ask(ask)).is_ok();
        if !sent || !wait.recv_timeout(APPROVAL_TIME).unwrap_or(false) {
            let _ = self.proxy.send_event(Cmd::AskExpired);
            self.live()?;
            return Err(format!("{REFUSED} Do not try another way to do the same thing."));
        }
        self.live()
    }

    /// Asks once for whichever of these the user has not yet allowed. See grants.rs for how long each lasts.
    fn permit(&self, screen: bool, input: bool) -> Result<(), String> {
        let _one_at_a_time = self.asking.lock().unwrap();
        self.live()?;
        let (screen, input) = {
            let g = self.grants.lock().unwrap();
            (screen && !g.screen(), input && !g.input())
        };
        const SEEN: &str = "Everything visible is sent to Claude, until you close Snowy. Hide anything private first.";
        let used = format!("Lasts until you close Snowy, and {} minutes more.", self.cfg.input_minutes);
        match (screen, input) {
            (false, false) => return Ok(()),
            (true, false) => self.ask("Let Snowy see your screen?", "", SEEN, true),
            (false, true) => self.ask("Let Snowy use your mouse and keyboard?", "", &used, true),
            (true, true) => self.ask("Let Snowy see your screen and use your mouse and keyboard?", "", &format!("{SEEN} Mouse and keyboard last {} minutes more.", self.cfg.input_minutes), true),
        }?;
        self.grants.lock().unwrap().allow(screen, input);
        Ok(())
    }

    /// Runs one input call at a time. Calls sent along with one that failed are dropped, since they
    /// were meant for a state that was never reached.
    fn in_turn<T>(&self, act: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let arrived = Instant::now();
        let mut failed = self.acting.lock().unwrap();
        if failed.is_some_and(|t| t > arrived) {
            return Err("Not done, because the action before it failed.".into());
        }
        let result = act();
        if result.is_err() {
            *failed = Some(Instant::now());
        }
        result
    }

    // --- commands ---

    fn folder(&self, a: &Value) -> Result<PathBuf, String> {
        let cwd = expand(a["cwd"].as_str().unwrap_or("~"));
        if cwd.is_dir() { Ok(cwd) } else { Err(format!("The folder {} does not exist.", cwd.display())) }
    }

    fn run_command(&self, a: &Value) -> Outcome {
        let (command, summary, cwd) = (text(a, "command")?, text(a, "summary")?, self.folder(a)?);
        let mut v = policy::command(&command);
        if v.level == Level::Allow && a["risk"] != "safe" {
            v = verdict(Level::Confirm, "This could be hard to undo.");
        }
        self.pass(&v, &summary, &format!("{command}\n\nin {}", tilde(&cwd)), None)?;
        self.step(summary);
        self.guarded(&["bash", "-c", &command], &cwd, None)
    }

    fn write_file(&self, a: &Value) -> Outcome {
        let (path, content) = (expand(&text(a, "path")?), text(a, "content")?);
        let mut v = policy::mentions(&path.to_string_lossy());
        if path.is_dir() {
            return Err("That is a folder.".into());
        }
        if path.exists() {
            v = policy::worst([v, verdict(Level::Confirm, "Replaces this file. The current version goes to the Trash.")]);
        }
        let start: String = content.chars().take(600).collect();
        self.pass(&v, "Write this file?", &format!("{}\n\n{start}", tilde(&path)), None)?;
        self.step(format!("Writing {}", tilde(&path)));
        let p = path.to_string_lossy();
        self.guarded(&["bash", "-c", "mkdir -p -- \"$(dirname -- \"$1\")\" && cat > \"$1\"", "bash", &p], &config::home(), Some(&content))
    }

    /// Runs a program under the guard, at low priority and with limits on memory and processes.
    fn guarded(&self, argv: &[&str], cwd: &Path, input: Option<&str>) -> Outcome {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let scope = format!("snowy-{}-{}.scope", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let mut out = std::fs::OpenOptions::new()
            .read(true).write(true).custom_flags(libc::O_TMPFILE).mode(0o600)
            .open(config::runtime_dir()).or_else(|_| {
                std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_TMPFILE).mode(0o600).open("/tmp")
            })
            .map_err(|e| format!("No place for the output: {e}"))?;
        let dup = |f: &std::fs::File| f.try_clone().map_err(|e| e.to_string());
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "--quiet", "--collect", "--nice=5", "-p", "CPUWeight=30", "-p", "TasksMax=2048", "-p", "MemoryMax=60%"])
            .arg(format!("--unit={scope}")).arg("--").arg(me).arg("guard").args(argv)
            .current_dir(cwd).stdout(dup(&out)?).stderr(dup(&out)?)
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .env("PAGER", "cat").env("GIT_PAGER", "cat").env("SYSTEMD_PAGER", "").env("GIT_TERMINAL_PROMPT", "0")
            .process_group(0);
        self.scopes.lock().unwrap().insert(scope.clone());
        let mut run = || -> Result<(Option<i32>, bool), String> {
            let mut child = c.spawn().map_err(|e| format!("The command could not start: {e}"))?;
            if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
                let _ = stdin.write_all(text.as_bytes());
            }
            let end = Instant::now() + Duration::from_secs(self.cfg.command_timeout_seconds);
            let mut finished = false;
            while !finished {
                // The output limit keeps a command that prints without end from filling the disk.
                if self.stopped.load(Ordering::SeqCst) || Instant::now() >= end || out.metadata().is_ok_and(|m| m.len() > 200_000_000) {
                    break;
                }
                finished = wait(child.id(), Duration::from_secs(1).min(end.saturating_duration_since(Instant::now())));
            }
            if !finished {
                kill_scope(&scope);
                // SAFETY: signals the group made for this child, which has not been waited for.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            }
            let status = child.wait().map_err(|e| e.to_string())?;
            Ok((status.code(), finished))
        };
        let result = run();
        self.scopes.lock().unwrap().remove(&scope);
        let (code, finished) = result?;
        self.live()?;

        let mut data = Vec::new();
        let size = out.seek(SeekFrom::End(0)).unwrap_or(0);
        let mut part = |from: u64, n: u64| {
            let _ = out.seek(SeekFrom::Start(from));
            let _ = (&mut out).take(n).read_to_end(&mut data);
        };
        if size > OUTPUT_LIMIT {
            part(0, OUTPUT_LIMIT / 2);
            part(size - OUTPUT_LIMIT / 2, OUTPUT_LIMIT / 2);
            data.splice((OUTPUT_LIMIT / 2) as usize..(OUTPUT_LIMIT / 2) as usize, *b"\n[... output shortened ...]\n");
        } else {
            part(0, size);
        }
        let status = match (finished, code) {
            (false, _) => "stopped: it took too long or printed too much".to_string(),
            (_, Some(c)) => format!("exit code {c}"),
            _ => "ended by a signal".into(),
        };
        Ok(format!("{status}\n{}", String::from_utf8_lossy(&data)))
    }

    /// Opens something and says which window it came up in, so that nobody has to look.
    fn opened(&self, limit: u64, open: impl FnOnce() -> Result<(), String>) -> Outcome {
        let Some(x) = X11::connect() else { return open().map(|_| String::new()) };
        let (before, was) = (x.apps(), x.active_window());
        open()?;
        let end = Instant::now() + Duration::from_millis(limit);
        while Instant::now() < end && self.live().is_ok() {
            std::thread::sleep(Duration::from_millis(50));
            let now = x.apps();
            // A new window, or one that was open already and took the file or page.
            let new = now.iter().find(|a| !before.iter().any(|b| b.id == a.id));
            let changed = || now.iter().find(|a| before.iter().any(|b| b.id == a.id && (b.title != a.title && Some(a.id) != was || !b.wants_attention && a.wants_attention)));
            let raised = || now.iter().find(|a| Some(a.id) == x.active_window() && Some(a.id) != was);
            let Some(a) = new.or_else(raised).or_else(changed) else { continue };
            if x.active_window() != Some(a.id) {
                // Some programs name their window only after it has appeared.
                x.activate_window(a.id);
            }
            self.until(400, || x.active_window() == Some(a.id) && !x.describe(a.id).1.is_empty());
            return Ok(format!(" In front now: {}", x.app(a.id).map_or(String::new(), |a| line(&x, &a))));
        }
        Ok(" No new window has appeared yet; it may still be starting.".into())
    }

    /// Waits for something the window manager or a program is about to do.
    fn until(&self, limit: u64, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_millis(limit);
        loop {
            if done() {
                return true;
            }
            if Instant::now() > end || self.stopped.load(Ordering::SeqCst) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn terminal(&self, cwd: &Path, script: Option<&str>) -> Outcome {
        let chosen = match self.cfg.terminal.as_str() {
            "" if which("ghostty") => "ghostty",
            "" => ["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "kitty", "alacritty", "xterm"].into_iter().find(|t| which(t))
                .ok_or("No terminal was found. Name one with: snowy config terminal NAME")?,
            t => t,
        };
        let mut c = Command::new(chosen);
        if chosen.rsplit('/').next() == Some("ghostty") {
            c.arg(format!("--working-directory={}", cwd.display())).arg("--gtk-single-instance=false");
        }
        if let Some(s) = script {
            // Each has its own way to be told what to run.
            c.arg(match chosen.rsplit('/').next() {
                Some("gnome-terminal" | "kitty") => "--",
                Some("xfce4-terminal") => "-x",
                _ => "-e",
            }).args(["bash", "-c", s]);
        }
        self.opened(2500, || detach(c.current_dir(cwd)))
    }

    fn open_terminal(&self, a: &Value) -> Outcome {
        let cwd = self.folder(a)?;
        let command = a["command"].as_str().unwrap_or("").trim();
        let mut script = None;
        if !command.is_empty() {
            self.pass(&policy::command(command), "Run this in a terminal?", &format!("{command}\n\nin {}", tilde(&cwd)), None)?;
            let me = std::env::current_exe().map_err(|e| e.to_string())?;
            script = Some(format!("printf '%s\\n' {}; {} guard bash -c {}; exec bash",
                quote(&format!("$ {command}")), quote(&me.to_string_lossy()), quote(command)));
        }
        self.step(format!("Opening a terminal in {}", tilde(&cwd)));
        let window = self.terminal(&cwd, script.as_deref())?;
        Ok(format!("Opened a terminal in {}.{window}", cwd.display()))
    }

    /// Opens an agent as the user would. It is a separate program under its own permission rules, not
    /// Snowy's guard, so it never gets an option that would loosen those.
    fn start_agent(&self, a: &Value) -> Outcome {
        let cwd = self.folder(a)?;
        let agent = a["agent"].as_str().unwrap_or("claude");
        if !policy::AGENTS.contains(&agent) {
            return Err("That agent is not supported.".into());
        }
        let local = config::home().join(".local/bin").join(agent);
        let program = if local.exists() { local.to_string_lossy().into_owned() } else { agent.to_string() };
        // A login-like shell is asked, since some agents are only on the path it sets up.
        if !local.exists() && !Command::new("bash").args(["-ic", "command -v -- \"$1\"", "bash", agent]).stdin(Stdio::null())
            .stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).status().is_ok_and(|s| s.success()) {
            return Err(format!("{agent} is not installed."));
        }
        let task = a["task"].as_str().unwrap_or("").trim();
        if task.len() > 60_000 {
            return Err("The task is too long.".into());
        }
        let v = policy::mentions(task);
        if v.level == Level::Block {
            return Err(format!("Not allowed: {}", v.reason));
        }
        let mut line = vec![program.clone()];
        let (background, resume) = (a["background"] == true, a["resume"] == true);
        if background && (agent != "claude" || task.is_empty()) {
            return Err("Only Claude Code can run in the background, and it needs a task.".into());
        }
        match (agent, resume) {
            ("codex", true) => line.extend(["resume".into(), "--last".into()]),
            ("gemini", true) => line.extend(["--resume".into(), "latest".into()]),
            (_, true) => line.push("--continue".into()),
            _ => {}
        }
        if let Some(m) = a["model"].as_str().filter(|m| !m.is_empty()) {
            if m.starts_with('-') || !m.chars().all(|c| c.is_ascii_alphanumeric() || "-._/:[]".contains(c)) {
                return Err("That is not a model name.".into());
            }
            line.extend(["--model".into(), m.into()]);
        }
        if background {
            line.push("--bg".into());
        }
        if !task.is_empty() {
            match agent {
                "opencode" => line.push(format!("--prompt={task}")),
                "gemini" => line.push(format!("--prompt-interactive={task}")),
                _ => line.extend(["--".into(), task.into()]),
            }
        }
        let name = if agent == "claude" { "Claude" } else { agent };
        self.step(format!("Starting {name} in {}", tilde(&cwd)));
        if background {
            let o = Command::new("timeout").arg("30").args(&line).current_dir(&cwd).stdin(Stdio::null()).process_group(0)
                .output().map_err(|e| e.to_string())?;
            let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            return if o.status.success() { Ok(format!("Started in the background.\n{}", said.trim())) } else { Err(said.trim().to_string()) };
        }
        let command = line.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
        let window = self.terminal(&cwd, Some(&format!("exec bash -ic {}", quote(&format!("{command}; exec bash")))))?;
        Ok(format!("Opened {name} in {}{}.{window}", cwd.display(), if task.is_empty() { "" } else { " with the task" }))
    }

    fn admin_command(&self, a: &Value) -> Outcome {
        let (command, summary) = (text(a, "command")?, text(a, "summary")?);
        let command = command.trim().trim_start_matches("sudo ").trim();
        self.pass(&policy::admin(command), &summary, &format!("sudo {command}"), None)?;
        self.step(summary);
        self.terminal(&config::home(), Some(&format!("printf '%s\\n' {}; sudo {command}; exec bash", quote(&format!("$ sudo {command}")))))?;
        Ok("Opened a terminal running it. The user has to type their password there; you cannot see the result.".into())
    }

    // --- applications ---

    fn open_app(&self, a: &Value) -> Outcome {
        let id = text(a, "app_id")?;
        let app = apps().into_iter().find(|x| x.id == id).ok_or("No application has that id. Use find_apps.")?;
        let targets: Vec<String> =
            a["targets"].as_array().into_iter().flatten().filter_map(Value::as_str).map(as_target).collect::<Result<_, _>>()?;
        self.step(format!("Opening {}", app.name));
        let window = self.opened(4000, || detach(Command::new("gio").arg("launch").arg(&app.file).args(targets)))?;
        Ok(format!("Started {}.{window}", app.name))
    }

    fn open_target(&self, a: &Value) -> Outcome {
        let t = as_target(&text(a, "target")?)?;
        self.step(format!("Opening {}", tilde(Path::new(&t))));
        let window = self.opened(2500, || detach(Command::new("gio").arg("open").arg(t)))?;
        Ok(format!("Opened.{window}"))
    }

    fn move_to_trash(&self, a: &Value) -> Outcome {
        // The folder is resolved but not the item: trashing a link must not trash what it points to.
        let mut full = Vec::new();
        for p in a["paths"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let p = expand(p);
            let real = p.parent().and_then(|d| d.canonicalize().ok()).zip(p.file_name()).map(|(d, n)| d.join(n));
            match real {
                Some(r) if r.symlink_metadata().is_ok() => full.push(r),
                Some(_) => return Err(format!("{} does not exist. Nothing was moved.", p.display())),
                None => full.push(p), // "/" and the like, refused below
            }
        }
        if full.is_empty() {
            return Err("No paths given.".into());
        }
        let v = policy::worst(full.iter().map(|p| policy::trash(p, &config::home())));
        if v.level == Level::Block {
            return Err(format!("Not allowed: {}", v.reason));
        }
        let mut lines: Vec<String> = full.iter().take(10).map(|p| describe(p)).collect();
        if full.len() > 10 {
            lines.push(format!("and {} more", full.len() - 10));
        }
        let title = if full.len() == 1 { "Move this to the Trash?".into() } else { format!("Move {} items to the Trash?", full.len()) };
        self.pass(&v, &title, &lines.join("\n"), None)?;
        self.step("Moving to the Trash");
        let o = Command::new("gio").args(["trash", "--"]).args(&full).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
        let left = full.iter().filter(|p| p.symlink_metadata().is_ok()).count();
        if left > 0 {
            return Err(format!("{left} of {} could not be moved: {}", full.len(), String::from_utf8_lossy(&o.stderr).trim()));
        }
        Ok(format!("Moved {} to the Trash.", full.len()))
    }

    // --- windows, screen, mouse and keyboard ---

    fn windows(&self, a: &Value) -> Outcome {
        let action = text(a, "action")?;
        let x = X11::connect().ok_or("The windows cannot be reached.")?;
        let open = x.apps();
        if action == "list" {
            return Ok(window_list(&x, &open));
        }
        let aim = *self.target.lock().unwrap();
        let app = match a["window_id"].as_str().filter(|w| !w.trim().is_empty()) {
            Some(w) => {
                let id = u32::from_str_radix(w.trim().trim_start_matches("0x"), 16).ok();
                open.iter().find(|a| Some(a.id) == id).ok_or("That window is not open. Use an id from the list.")?
            }
            None => aim.or_else(|| x.active_window()).and_then(|w| open.iter().find(|a| a.id == w && !a.minimized))
                .or_else(|| open.iter().find(|a| !a.minimized && a.here)).ok_or("No window is open.")?,
        };
        let (id, name) = (app.id, app.title.chars().take(60).collect::<String>());
        let terminal = policy::is_terminal(&app.class);
        policy::input_target(&app.class, "", false).refuse()?;
        let front = |x: &X11| x.active_window().and_then(|w| x.app(w)).map_or("In front now: nothing.".into(), |a| format!("In front now: {}", line(x, &a)));
        self.step(match action.as_str() {
            "focus" => format!("Switching to {name}"),
            "center" => "Centering the window".into(),
            "minimize" => "Minimizing the window".into(),
            "close" => format!("Closing {name}"),
            _ => "Arranging the window".to_string(),
        });
        match action.as_str() {
            "focus" => {
                x.activate_window(id);
                if !self.until(900, || x.active_window() == Some(id)) {
                    return Err(format!("\"{name}\" did not come to the front."));
                }
                *self.target.lock().unwrap() = Some(id);
            }
            "minimize" => {
                x.minimize(id);
                if !self.until(700, || x.app(id).is_none_or(|a| a.minimized)) {
                    return Err(format!("\"{name}\" cannot be minimized."));
                }
                self.leave(&x, id);
            }
            "close" => {
                // Ghostty itself asks when something is still running in it.
                if terminal && policy::shows_agent(&app.title) && !app.class.contains("ghostty") {
                    self.pass(&verdict(Level::Confirm, "The agent in it would be stopped."), "Close this window?", &app.title, None)?;
                }
                x.close(id);
                if !self.until(1500, || x.app(id).is_none()) {
                    let asks = x.apps().into_iter().find(|n| n.id != id && !open.iter().any(|o| o.id == n.id));
                    return Ok(match asks {
                        Some(d) => format!("Not closed yet: it opened \"{}\", which the user has to answer.", d.title),
                        None => format!("\"{name}\" is still open. It is probably asking the user something, such as whether to save or to stop what is running."),
                    });
                }
                self.leave(&x, id);
            }
            "maximize" | "fullscreen" => {
                if app.minimized {
                    x.activate_window(id);
                }
                if action == "maximize" { x.maximize(id, true) } else { x.fullscreen(id, true) }
                if !self.until(700, || x.app(id).is_some_and(|a| a.maximized || a.fullscreen)) {
                    return Err(format!("\"{name}\" cannot be made that large."));
                }
            }
            "restore" => {
                if app.minimized {
                    x.activate_window(id);
                } else {
                    self.loosen(&x, app);
                }
                self.until(700, || x.app(id).is_some_and(|a| !a.minimized && (app.minimized || !a.maximized && !a.fullscreen)));
            }
            "center" | "move" | "resize" | "tile" => {
                if app.minimized {
                    x.activate_window(id);
                    self.until(700, || x.app(id).is_some_and(|a| !a.minimized));
                }
                let now = self.loosen(&x, app);
                let to = arrange(&x, &now, &action, a)?;
                self.glide(&x, &now, to, matches!(action.as_str(), "resize" | "tile"));
                let end = x.app(id).ok_or("The window has closed.")?;
                let off = (end.x - to.0).abs().max((end.y - to.1).abs());
                let how = if off > 2 { "The program or the window manager placed it differently than asked." } else { "Done." };
                return Ok(format!("{how} It is now {}", line(&x, &end)));
            }
            _ => return Err("Unknown action.".into()),
        }
        Ok(format!("Done. {}", front(&x)))
    }

    /// After a window has gone: whichever is in front from here on is the one in use.
    fn leave(&self, x: &X11, gone: u32) {
        let mut target = self.target.lock().unwrap();
        if target.is_none_or(|t| t == gone) {
            *target = None;
        }
        drop(target);
        // The window manager chooses the next one, and does so a moment later.
        if !self.until(300, || x.active_window().is_some_and(|w| w != gone && x.usable(w))) {
            if let Some(next) = x.apps().into_iter().find(|a| a.id != gone && !a.minimized && a.here) {
                x.activate_window(next.id);
                self.until(300, || x.active_window() == Some(next.id));
            }
        }
    }

    /// Makes a window that fills the screen, or part of it, one that can be moved.
    fn loosen(&self, x: &X11, a: &x11::App) -> x11::App {
        if a.fullscreen {
            x.fullscreen(a.id, false);
        }
        if a.maximized || a.tiled {
            x.maximize(a.id, false);
        }
        if a.fullscreen || a.maximized || a.tiled {
            self.until(700, || x.app(a.id).is_some_and(|n| !n.maximized && !n.tiled && !n.fullscreen && (n.w, n.h) != (a.w, a.h)));
        }
        x.app(a.id).unwrap_or_else(|| a.clone())
    }

    /// Moves a window over in one quick motion instead of a jump.
    fn glide(&self, x: &X11, a: &x11::App, to: x11::Rect, size: bool) {
        const TIME: f32 = 0.16;
        let began = Instant::now();
        // Resizing makes the program draw everything again, so that is done once.
        let first = size.then_some((to.2, to.3));
        while (a.x, a.y) != (to.0, to.1) && !size {
            let t = began.elapsed().as_secs_f32() / TIME;
            if t >= 1.0 {
                break;
            }
            let e = 1.0 - (1.0 - t).powi(3);
            let mid = |from: i32, to: i32| from + ((to - from) as f32 * e).round() as i32;
            x.place(a, mid(a.x, to.0), mid(a.y, to.1), None);
            std::thread::sleep(Duration::from_millis(8));
        }
        x.place(a, to.0, to.1, first);
        let there = || x.app(a.id).is_some_and(|n| (n.x, n.y) == (to.0, to.1) && (!size || (n.w, n.h) == (to.2, to.3)));
        if !self.until(250, there) {
            // Its shadow or its smallest size may have changed on the way.
            if let Some(n) = x.app(a.id) {
                x.place(&n, to.0, to.1, first);
                self.until(200, there);
            }
        }
    }

    fn look_at_screen(&self) -> Result<Value, String> {
        self.permit(true, false)?;
        self.step("Looking at the screen");
        let x = X11::connect().ok_or("The screen cannot be read.")?;
        Ok(json!([self.picture(&x)?]))
    }

    fn picture(&self, x: &X11) -> Result<Value, String> {
        let bad = || "The screen cannot be read.".to_string();
        let (w, h) = x.screen_size();
        let mut px = x.capture(0, 0, w, h).ok_or_else(bad)?.to_vec();
        // Snowy's own panel is left out, so what is under it can be seen.
        let (own, panel) = self.panel(false).unwrap_or_default();
        let screen = Area { x: 0, y: 0, w: w as i32, h: h as i32 };
        for area in panel.into_iter().map(|a| a.clip(screen)).filter(|a| a.w > 0 && a.h > 0) {
            let row = area.w as usize * 4;
            for (i, line) in backdrop::under(x, own, area).chunks_exact(row).enumerate() {
                let at = ((area.y as usize + i) * w as usize + area.x as usize) * 4;
                for (p, s) in px[at..at + row].chunks_exact_mut(4).zip(line.chunks_exact(4)).filter(|(_, s)| s[3] == 255) {
                    p.copy_from_slice(s);
                }
            }
        }
        let rgb: Vec<u8> = px.chunks_exact(4).take(w as usize * h as usize).flat_map(|p| [p[2], p[1], p[0]]).collect();
        let full = image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or_else(bad)?;
        let scale = (w.max(h) as f32 / 1568.0).max(1.0);
        let (sw, sh) = ((w as f32 / scale) as u32, (h as f32 / scale) as u32);
        let small = image::imageops::resize(&full, sw, sh, image::imageops::FilterType::Triangle);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85).encode_image(&small).map_err(|e| e.to_string())?;
        self.grants.lock().unwrap().scale = Some(scale);
        Ok(json!({"type": "image", "data": base64(&jpeg), "mimeType": "image/jpeg"}))
    }

    /// The panel's window and where its glass is. With `aside`, clicks pass through it until called again.
    fn panel(&self, aside: bool) -> Option<(u32, Vec<Area>)> {
        let (tx, rx) = mpsc::channel();
        self.proxy.send_event(Cmd::Aside(aside, tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(1)).ok().flatten()
    }

    fn type_text(&self, a: &Value) -> Outcome {
        let clean: String = text(a, "text")?.replace("\r\n", "\n").chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).take(50_000).collect();
        if clean.trim().is_empty() {
            return Err("There is no text to type.".into());
        }
        let x = X11::connect().ok_or("The windows cannot be reached.")?;
        let aim = *self.target.lock().unwrap();
        let win = aim.filter(|w| x.usable(*w)).or_else(|| x.active_window()).ok_or("No window has the cursor.")?;
        let (class, title) = x.describe(win);
        let class = class.to_lowercase();
        let terminal = policy::is_terminal(&class);
        let clean = if terminal { clean.trim_end() } else { &clean };
        self.pass(&policy::paste_target(&class, &title, clean.lines().count()), "Type this here?", clean, None)?;
        self.step("Typing");
        let end = Instant::now() + Duration::from_millis(900);
        while x.active_window() != Some(win) {
            if Instant::now() > end {
                return Err(format!("The window \"{title}\" could not be brought to the front."));
            }
            x.activate_window(win);
            std::thread::sleep(Duration::from_millis(60));
        }
        let keys = if terminal { "ctrl+shift+v" } else { "ctrl+v" };
        let taken = crate::paste::paste(clean, Duration::from_millis(1500), || {
            let input = Input::new(&x)?;
            input.wait_for_hands();
            input.combo(keys)
        })?;
        if taken {
            Ok(format!("The text is in \"{title}\"."))
        } else {
            Err(format!("\"{title}\" did not take the text; probably no text field has the cursor. The text is on the clipboard: tell \
                         the user to click in the field and press Ctrl+V."))
        }
    }

    /// The window that has the keyboard, once it is not Snowy's and is the one wanted.
    fn focused(&self, x: &X11) -> Result<u32, String> {
        let want = self.target.lock().unwrap().filter(|w| x.usable(*w));
        let end = Instant::now() + Duration::from_millis(1200);
        loop {
            let active = x.active_window();
            match (active, want) {
                (Some(a), Some(w)) if a == w => return Ok(a),
                (Some(a), None) if !x.describe(a).0.starts_with("snowy") => return Ok(a),
                _ if Instant::now() > end => return Err("The window could not be given the keyboard.".into()),
                (_, Some(w)) => x.activate_window(w),
                // Nothing in particular was wanted, and the keyboard is with Snowy or nobody.
                _ => {
                    if let Some(a) = x.apps().into_iter().find(|a| !a.minimized && a.here) {
                        x.activate_window(a.id);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Notes which window has the keyboard, and returns for how long it has been seen to.
    fn since(&self, win: Option<u32>) -> Duration {
        let mut front = self.front.lock().unwrap();
        if front.0 != win {
            *front = (win, Instant::now());
        }
        front.1.elapsed()
    }

    fn computer(&self, a: &Value) -> Result<Value, String> {
        let steps = a["steps"].as_array().filter(|s| !s.is_empty()).ok_or("No steps given.")?;
        let look = a["look"] == true;
        for s in steps {
            if s["do"] == "keys" {
                let v = policy::keys(s["keys"].as_str().unwrap_or(""));
                if v.level == Level::Block {
                    return Err(format!("Nothing was done. {}: {}", s["keys"], v.reason));
                }
            }
        }
        self.permit(look, true)?;
        let x = X11::connect().ok_or("The mouse and keyboard cannot be reached.")?;
        let input = Input::new(&x)?;
        input.wait_for_hands();
        let panel = self.panel(false).and_then(|(_, a)| a.first().map(|a| (a.x, a.y, a.w, a.h))).unwrap_or_default();
        let mut settle = None;
        for (i, s) in steps.iter().enumerate() {
            if i > 0 && self.nudged.swap(false, Ordering::SeqCst) {
                return Ok(json!([{"type": "text", "text": format!("Paused after {i} of {} steps, because the user said something more. Take that into account, then do what is left if it is still wanted.", steps.len())}]));
            }
            let done = self.live().and_then(|_| {
                if look && i + 1 == steps.len() {
                    settle = Some(Settle::watch(&x, panel));
                }
                self.since(x.active_window());
                self.one_step(&x, &input, s)
            });
            if let Err(e) = done {
                return Err(match i {
                    0 => format!("Nothing was done. {e}"),
                    _ => format!("The first {i} of {} steps were done, then: {e}", steps.len()),
                });
            }
        }
        // Whatever these steps moved to is where things happen from now on.
        *self.target.lock().unwrap() = None;
        if let Some(s) = settle {
            s.wait(Duration::from_millis(900));
        } else {
            // Long enough for a window to open or close, so that the answer names the right one.
            std::thread::sleep(Duration::from_millis(60));
        }
        let win = x.active_window();
        self.since(win);
        let title = win.map(|w| x.describe(w).1).unwrap_or_default();
        let mut out = vec![json!({"type": "text", "text": format!("Done. The keyboard is in: {title}")})];
        if look {
            out.push(self.picture(&x)?);
        }
        Ok(json!(out))
    }

    fn one_step(&self, x: &X11, input: &Input, s: &Value) -> Result<(), String> {
        let kind = s["do"].as_str().unwrap_or("");
        let point = |kx: &str, ky: &str| -> Result<(i32, i32), String> {
            let scale = self.grants.lock().unwrap().scale.ok_or("Look at the screen first, then give x and y from that image.")?;
            let (px, py) = s[kx].as_f64().zip(s[ky].as_f64()).ok_or("x and y are missing.")?;
            Ok(((px as f32 * scale).round() as i32, (py as f32 * scale).round() as i32))
        };
        let judge = |win: Option<u32>| -> Result<(String, String), String> {
            let (class, title) = win.map(|w| x.describe(w)).unwrap_or_default();
            let class = class.to_lowercase();
            let v = policy::input_target(&class, &title, win.is_some_and(|w| x.is_dialog(w)));
            self.pass(&v, "Use the mouse and keyboard here?", &title, Some("careful"))?;
            Ok((class, title))
        };
        match kind {
            "wait" => {
                let end = Instant::now() + Duration::from_millis(s["amount"].as_u64().unwrap_or(300).min(5000));
                while Instant::now() < end && !self.stopped.load(Ordering::SeqCst) && !self.nudged.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(25).min(end.saturating_duration_since(Instant::now())));
                }
                return Ok(());
            }
            "keys" | "type" => {
                let keys = s["keys"].as_str().unwrap_or("");
                let words: String = s["text"].as_str().unwrap_or("").replace("\r\n", "\n").chars()
                    .filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).take(20_000).collect();
                let win = self.focused(x)?;
                let (class, title) = judge(Some(win))?;
                if policy::is_terminal(&class) {
                    self.terminal_input(if kind == "keys" { keys } else { "" }, if kind == "type" { &words } else { "" }, &title)?;
                } else if kind == "keys" && policy::is_files(&class) && keys.to_lowercase().ends_with("delete") {
                    self.pass(&verdict(Level::Confirm, "You can restore them from the Trash."), "Move the selected files to the Trash?", "", None)?;
                }
                // A question on the way here may have taken the keyboard.
                *self.target.lock().unwrap() = Some(win);
                self.focused(x)?;
                *self.target.lock().unwrap() = None;
                if kind == "keys" {
                    self.step(format!("Pressing {keys}"));
                    input.combo(keys)?;
                } else {
                    self.step("Typing");
                    // Characters not on the keyboard, and long text without line breaks, are quicker to paste.
                    let terminal = policy::is_terminal(&class);
                    // A window that has only just come up has the keyboard before it is ready for it.
                    std::thread::sleep(Duration::from_millis(200).saturating_sub(self.since(Some(win))));
                    let long = words.len() > if terminal { 300 } else { 80 } && !words.contains('\n') && crate::paste::can_restore();
                    if !input.can_type(&words) || long {
                        let shortcut = if terminal { "ctrl+shift+v" } else { "ctrl+v" };
                        if !crate::paste::paste(&words, Duration::from_millis(1500), || input.combo(shortcut))? {
                            return Err("The text was not taken. It is on the clipboard.".into());
                        }
                    } else {
                        // Programs that search or complete while one types lose or shuffle letters that come faster.
                        input.text(&words, Duration::from_millis(if terminal { 2 } else { 12 }))?;
                    }
                }
            }
            "click" | "double_click" | "right_click" | "middle_click" | "move" | "scroll" | "drag" => {
                let at = if kind == "scroll" && s["x"].is_null() { None } else { Some(point("x", "y")?) };
                let to = if kind == "drag" { Some(point("to_x", "to_y")?) } else { None };
                let (px, py) = at.or_else(|| x.pointer()).ok_or("The pointer cannot be found.")?;
                judge(x.window_at(px, py))?;
                if let Some((tx, ty)) = to {
                    judge(x.window_at(tx, ty))?;
                }
                self.step(if kind == "scroll" { "Scrolling" } else { "Using the mouse" });
                self.panel(true).ok_or("Snowy is waiting for an answer from the user.")?;
                let act = || -> Result<(), String> {
                    if let Some((px, py)) = at {
                        input.point(px, py)?;
                    }
                    match (kind, to) {
                        ("click", _) => input.click(1, 1),
                        ("double_click", _) => input.click(1, 2),
                        ("right_click", _) => input.click(3, 1),
                        ("middle_click", _) => input.click(2, 1),
                        ("scroll", _) => input.scroll(s["amount"].as_i64().unwrap_or(5) as i32),
                        ("drag", Some(to)) => input.drag((px, py), to),
                        _ => Ok(()),
                    }
                };
                let result = act();
                let _ = self.panel(false);
                *self.target.lock().unwrap() = None;
                result?;
                // Time for a menu to open, or for focus to follow.
                std::thread::sleep(Duration::from_millis(40));
            }
            _ => return Err("There is no such step.".into()),
        }
        std::thread::sleep(Duration::from_millis(15));
        Ok(())
    }

    /// Judges what is entered in a terminal before it is: commands there run without the guard.
    fn terminal_input(&self, keys: &str, words: &str, title: &str) -> Result<(), String> {
        let mut line = self.line.lock().unwrap();
        let keys = keys.to_lowercase();
        let enters = matches!(keys.as_str(), "return" | "enter" | "kp_enter" | "ctrl+m" | "ctrl+j");
        if !keys.is_empty() && !enters {
            match keys.as_str() {
                "backspace" => drop(line.pop()),
                k if k.starts_with("ctrl+") => line.clear(),
                _ => {}
            }
            return Ok(());
        }
        let whole = format!("{line}{words}{}", if enters { "\n" } else { "" });
        let mut parts: Vec<&str> = whole.split('\n').collect();
        let rest = parts.pop().unwrap_or("").to_string();
        let blocked = policy::terminal_line(&rest, title);
        if blocked.level == Level::Block {
            line.clear();
            return Err(format!("Not allowed: {}", blocked.reason));
        }
        for p in &parts {
            if let Err(e) = self.pass(&policy::terminal_line(p, title), "Enter this in the terminal?", p, None) {
                line.clear();
                return Err(e);
            }
        }
        *line = rest;
        Ok(())
    }
}

/// Where a window should go: its visible edges.
fn arrange(x: &X11, w: &x11::App, action: &str, a: &Value) -> Result<x11::Rect, String> {
    let (screen, free) = x.monitor(w.x + w.w / 2, w.y + w.h / 2);
    let whole = |k: &str| a[k].as_i64().map(|v| v.clamp(-30_000, 30_000) as i32);
    let middle = |ww: i32, hh: i32| (screen.0 + (screen.2 - ww) / 2, (screen.1 + (screen.3 - hh) / 2).max(free.1));
    let place = a["place"].as_str().unwrap_or("");
    if !place.is_empty() && !PLACES.contains(&place) {
        return Err("There is no such place.".into());
    }
    let (left, right, top, bottom) = (place.contains("left"), place.contains("right"), place.contains("top"), place.contains("bottom"));
    match action {
        "center" => {
            let (px, py) = middle(w.w, w.h);
            Ok((px, py, w.w, w.h))
        }
        "move" if place.is_empty() => {
            let (px, py) = (whole("x"), whole("y"));
            if px.is_none() && py.is_none() {
                return Err("Give a place, or x and y.".into());
            }
            Ok((px.unwrap_or(w.x), py.unwrap_or(w.y), w.w, w.h))
        }
        "move" => {
            let (cx, cy) = middle(w.w, w.h);
            let px = if left { free.0 } else if right { free.0 + free.2 - w.w } else { cx };
            let py = if top { free.1 } else if bottom { free.1 + free.3 - w.h } else { cy };
            Ok((px, py.max(free.1), w.w, w.h))
        }
        "resize" => {
            let (ww, hh) = (whole("width"), whole("height"));
            if ww.is_none() && hh.is_none() {
                return Err("Give width, height or both.".into());
            }
            let (ww, hh) = (ww.unwrap_or(w.w).clamp(50, free.2), hh.unwrap_or(w.h).clamp(50, free.3));
            // Grows and shrinks around its middle, but stays on the screen.
            let px = (w.x + (w.w - ww) / 2).clamp(free.0, free.0 + free.2 - ww);
            let py = (w.y + (w.h - hh) / 2).clamp(free.1, free.1 + free.3 - hh);
            Ok((px, py, ww, hh))
        }
        _ if place.is_empty() => Err("Give a place to tile it to.".into()),
        _ => {
            let (ww, hh) = (if left || right { free.2 / 2 } else { free.2 }, if top || bottom { free.3 / 2 } else { free.3 });
            Ok((if right { free.0 + free.2 - ww } else { free.0 }, if bottom { free.1 + free.3 - hh } else { free.1 }, ww, hh))
        }
    }
}

/// One window in a line: its id, program, title and where it is.
fn line(x: &X11, a: &x11::App) -> String {
    let title: String = a.title.chars().take(80).collect();
    let class = a.class.split(' ').next_back().unwrap_or("");
    let class = class.rsplit('.').next().unwrap_or(class);
    let how = if a.minimized {
        "minimized".into()
    } else if a.fullscreen {
        "fullscreen".into()
    } else if a.maximized {
        "maximized".into()
    } else {
        let (s, _) = x.monitor(a.x + a.w / 2, a.y + a.h / 2);
        let third = |at: i32, from: i32, size: i32, names: [&'static str; 3]| names[[0, 0, 1, 2, 2][((at - from) * 5 / size.max(1)).clamp(0, 4) as usize]];
        let (v, h) = (third(a.y + a.h / 2, s.1, s.3, ["top", "", "bottom"]), third(a.x + a.w / 2, s.0, s.2, ["left", "", "right"]));
        let part = [v, h].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        format!("{}, {}x{} at {},{}", if part.is_empty() { "middle" } else { &part }, a.w, a.h, a.x, a.y)
    };
    format!("{:#x} {class} \"{title}\" ({how}{})", a.id, if a.here { "" } else { ", on another workspace" })
}

/// The open windows, the frontmost first.
pub fn window_list(x: &X11, open: &[x11::App]) -> String {
    let lines: Vec<String> = open.iter().take(25).map(|a| line(x, a)).collect();
    if lines.is_empty() { "No windows are open.".into() } else { lines.join("\n") }
}

fn find_apps(query: &str) -> Outcome {
    let q = query.to_lowercase();
    let rows: Vec<String> = apps()
        .into_iter()
        .filter(|a| q.is_empty() || format!("{} {} {}", a.id, a.name, a.about).to_lowercase().contains(&q))
        .map(|a| format!("{}\t{}", a.id, a.name))
        .collect();
    Ok(if rows.is_empty() { "No match. Try a shorter query, or an empty one to list everything.".into() } else { rows.join("\n") })
}

/// Starts a program that carries on by itself. A thread collects it when it exits.
fn detach(c: &mut Command) -> Result<(), String> {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    let mut child = c.spawn().map_err(|e| format!("Could not start it: {e}"))?;
    std::thread::Builder::new().stack_size(64 * 1024).spawn(move || child.wait()).map_err(|e| e.to_string())?;
    Ok(())
}

fn kill_scope(scope: &str) {
    let _ = Command::new("systemctl").args(["--user", "kill", "--signal=KILL", scope]).stderr(Stdio::null()).status();
}

fn describe(path: &Path) -> String {
    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return tilde(path);
    }
    let (mut files, mut dirs) = (0u32, vec![path.to_path_buf()]);
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(e.path());
            } else {
                files += 1;
            }
        }
        if files > 9999 {
            return format!("{}/  (over 9,999 files)", tilde(path));
        }
    }
    format!("{}/  ({files} file{})", tilde(path), if files == 1 { "" } else { "s" })
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn only_files_and_web_addresses_open() {
        assert!(as_target("https://example.com").is_ok());
        for t in ["trash:///x", "javascript:alert(1)", "mailto:a@b", "/nonexistent/x"] {
            assert!(as_target(t).is_err(), "{t}");
        }
        assert_eq!(as_target("/usr").unwrap(), "/usr");
    }

    #[test]
    fn quoting_survives_a_shell() {
        let nasty = "a'b\"c$(x)`y` \\ z";
        let o = Command::new("sh").args(["-c", &format!("printf %s {}", quote(nasty))]).output().unwrap();
        assert_eq!(String::from_utf8(o.stdout).unwrap(), nasty);
    }

    #[test]
    fn installed_apps_are_found() {
        assert!(find_apps("firefox").unwrap().to_lowercase().contains("firefox"));
    }
}
