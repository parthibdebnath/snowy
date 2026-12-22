//! Puts text into another program in one go, through the clipboard, and then puts back the text
//! that was on it.
//!
//! Pasting is instant however long the text is, and a new line in it does not press Return, which
//! would send a half-finished chat message. Holding the clipboard itself, rather than leaving that
//! to a library, shows whether the program really took the text.

use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

fn atom(c: &impl Connection, name: &str) -> Option<Atom> {
    Some(c.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
}

/// Whether what is on the clipboard could be put back afterwards. Pictures and files could not.
pub fn can_restore() -> bool {
    let read = || -> Option<bool> {
        let (c, _) = x11rb::connect(None).ok()?;
        let owner = c.get_selection_owner(atom(&c, "CLIPBOARD")?).ok()?.reply().ok()?.owner;
        Some(owner == NONE)
    };
    read().unwrap_or(false) || arboard::Clipboard::new().is_ok_and(|mut c| c.get_text().is_ok())
}

/// Offers `text`, runs `press` to send the paste shortcut, and returns whether the text was taken.
pub fn paste(text: &str, wait: Duration, press: impl FnOnce() -> Result<(), String>) -> Result<bool, String> {
    let failed = || "The clipboard cannot be used.".to_string();
    let (c, screen) = x11rb::connect(None).map_err(|_| failed())?;
    let before = arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok();
    let win = c.generate_id().map_err(|_| failed())?;
    let root = c.setup().roots[screen].root;
    let _ = c.create_window(COPY_DEPTH_FROM_PARENT, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &Default::default());
    let get = |n: &str| atom(&c, n).ok_or_else(failed);
    let (clipboard, targets, utf8, plain, hint) = (get("CLIPBOARD")?, get("TARGETS")?, get("UTF8_STRING")?,
        get("text/plain;charset=utf-8")?, get("x-kde-passwordManagerHint")?);
    let kinds = [utf8, plain, get("text/plain")?, get("TEXT")?, AtomEnum::STRING.into()];
    let _ = c.set_selection_owner(win, clipboard, CURRENT_TIME);
    if c.get_selection_owner(clipboard).ok().and_then(|r| r.reply().ok()).is_none_or(|r| r.owner != win) {
        return Err(failed());
    }

    // Answers requests until `until`, or until shortly after the text has been handed over.
    let serve = |until: Instant, stop_when_taken: bool| -> bool {
        let (mut taken, mut until) = (false, until);
        while Instant::now() < until {
            let Ok(event) = c.poll_for_event() else { return taken };
            let Some(event) = event else {
                std::thread::sleep(Duration::from_millis(4));
                continue;
            };
            let Event::SelectionRequest(r) = event else { continue };
            let to = if r.property == NONE { r.target } else { r.property };
            let mut given = to;
            if r.target == targets {
                // The last one asks clipboard histories not to keep it.
                let mut all = vec![targets, hint];
                all.extend(kinds);
                let _ = c.change_property32(PropMode::REPLACE, r.requestor, to, AtomEnum::ATOM, &all);
            } else if r.target == hint {
                let _ = c.change_property8(PropMode::REPLACE, r.requestor, to, hint, b"secret");
            } else if kinds.contains(&r.target) {
                let _ = c.change_property8(PropMode::REPLACE, r.requestor, to, r.target, text.as_bytes());
                if stop_when_taken && !taken {
                    taken = true;
                    until = Instant::now() + Duration::from_millis(150);
                }
            } else {
                given = NONE;
            }
            let answer = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: r.time, requestor: r.requestor,
                selection: r.selection, target: r.target, property: given,
            };
            let _ = c.send_event(false, r.requestor, EventMask::NO_EVENT, answer);
            let _ = c.flush();
        }
        taken
    };
    // Clipboard histories look at once; after this, a request means the paste arrived.
    serve(Instant::now() + Duration::from_millis(90), false);
    let result = press();
    let taken = result.is_ok() && serve(Instant::now() + wait, true);
    // Text nobody took is left on the clipboard, so that it is not lost.
    if let Some(t) = if taken { before } else { Some(text.to_string()) } {
        crate::copy(t);
    }
    result.map(|_| taken)
}
