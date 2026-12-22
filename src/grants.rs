//! What the user has allowed, and for how long.
//!
//! A chain is everything from the panel opening until it closes. Seeing the screen lasts for the
//! chain. The mouse and keyboard last for the chain and some minutes after it, and any chain begun
//! in those minutes keeps them going.

use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Grants {
    open: bool,
    screen: bool,
    input: bool,
    input_ends: Option<Instant>,
    /// Screen pixels per screenshot pixel, for coordinates read from the chain's screenshots.
    pub scale: Option<f32>,
}

impl Grants {
    pub fn begin(&mut self, now: Instant) {
        if !std::mem::replace(&mut self.open, true) {
            self.input &= self.input_ends.take().is_some_and(|t| now < t);
            self.screen = false;
            self.scale = None;
        }
    }

    pub fn end(&mut self, now: Instant, linger: Duration) {
        if std::mem::take(&mut self.open) {
            self.screen = false;
            self.input_ends = Some(now + linger);
        }
    }

    pub fn screen(&self) -> bool {
        self.open && self.screen
    }

    pub fn input(&self) -> bool {
        self.open && self.input
    }

    /// An answer that comes after the chain has closed does not count.
    pub fn allow(&mut self, screen: bool, input: bool) {
        self.screen |= screen && self.open;
        self.input |= input && self.open;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_lasts_a_chain_and_input_five_minutes_more() {
        let (t, min) = (Instant::now(), Duration::from_secs(60));
        let mut g = Grants::default();
        g.allow(true, true);
        assert!(!g.screen() && !g.input());
        g.begin(t);
        g.allow(true, true);
        g.begin(t + min); // a follow-up in the same chain
        assert!(g.screen() && g.input());
        g.end(t + min * 20, min * 5);
        assert!(!g.input());
        g.begin(t + min * 24);
        assert!(!g.screen() && g.input());
        g.end(t + min * 25, min * 5); // the five minutes start again
        g.begin(t + min * 29);
        assert!(g.input());
        g.end(t + min * 30, min * 5);
        g.begin(t + min * 36);
        assert!(!g.input());
    }
}
