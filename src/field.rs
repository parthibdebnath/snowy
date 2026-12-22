//! An editable text buffer: caret, selection, word motion and undo.

use crate::text::TextLayout;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum EditKind {
    Type,
    Delete,
    Other,
}

#[derive(Default)]
pub struct Field {
    pub text: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
    /// In-progress input method composition, shown at the caret but not yet committed.
    pub preedit: String,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last_edit: Option<EditKind>,
    /// Remembered x for vertical motion through lines of different lengths.
    goal_x: Option<f32>,
}

impl Field {
    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.anchor = None;
        self.goal_x = None;
        self.last_edit = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.anchor = None;
        self.goal_x = None;
        self.undo.clear();
        self.redo.clear();
        self.last_edit = None;
        self.preedit.clear();
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        if a == self.cursor {
            return None;
        }
        Some((a.min(self.cursor), a.max(self.cursor)))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|(a, b)| &self.text[a..b])
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    fn snapshot(&mut self, kind: EditKind) {
        // Consecutive keystrokes of one kind collapse into a single undo step.
        if self.last_edit != Some(kind) || kind == EditKind::Other {
            self.undo.push(Snapshot { text: self.text.clone(), cursor: self.cursor });
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last_edit = Some(kind);
    }

    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop() else { return false };
        self.redo.push(Snapshot { text: self.text.clone(), cursor: self.cursor });
        self.text = s.text;
        self.cursor = s.cursor.min(self.text.len());
        self.anchor = None;
        self.last_edit = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        self.undo.push(Snapshot { text: self.text.clone(), cursor: self.cursor });
        self.text = s.text;
        self.cursor = s.cursor.min(self.text.len());
        self.anchor = None;
        self.last_edit = None;
        true
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((a, b)) = self.selection() {
            self.text.replace_range(a..b, "");
            self.cursor = a;
            self.anchor = None;
            true
        } else {
            self.anchor = None;
            false
        }
    }

    pub fn insert(&mut self, s: &str) {
        let kind = if s.chars().count() == 1 && !s.contains(char::is_whitespace) {
            EditKind::Type
        } else {
            EditKind::Other
        };
        self.snapshot(if self.selection().is_some() { EditKind::Other } else { kind });
        self.delete_selection();
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.goal_x = None;
    }

    /// Pasted text: line endings are normalised and, in single-line use, flattened.
    pub fn paste(&mut self, s: &str, multiline: bool) {
        let cleaned = s.replace("\r\n", "\n").replace('\r', "\n");
        let cleaned = if multiline { cleaned } else { cleaned.trim().replace('\n', " ") };
        self.snapshot(EditKind::Other);
        self.delete_selection();
        self.text.insert_str(self.cursor, &cleaned);
        self.cursor += cleaned.len();
        self.goal_x = None;
    }

    pub fn prev_boundary(&self, from: usize) -> usize {
        self.text[..from].grapheme_indices(true).next_back().map(|(i, _)| i).unwrap_or(0)
    }

    pub fn next_boundary(&self, from: usize) -> usize {
        self.text[from..]
            .grapheme_indices(true)
            .nth(1)
            .map(|(i, _)| from + i)
            .unwrap_or(self.text.len())
    }

    pub fn prev_word(&self, from: usize) -> usize {
        let mut pos = 0;
        for (i, w) in self.text[..from].split_word_bound_indices().rev() {
            if !w.trim().is_empty() {
                pos = i;
                break;
            }
        }
        pos
    }

    pub fn next_word(&self, from: usize) -> usize {
        for (i, w) in self.text[from..].split_word_bound_indices() {
            if !w.trim().is_empty() {
                return from + i + w.len();
            }
        }
        self.text.len()
    }

    pub fn backspace(&mut self, word: bool) {
        if self.selection().is_some() {
            self.snapshot(EditKind::Other);
            self.delete_selection();
            return;
        }
        if self.cursor == 0 {
            return;
        }
        self.snapshot(EditKind::Delete);
        let to = if word { self.prev_word(self.cursor) } else { self.prev_boundary(self.cursor) };
        self.text.replace_range(to..self.cursor, "");
        self.cursor = to;
        self.goal_x = None;
    }

    pub fn delete(&mut self, word: bool) {
        if self.selection().is_some() {
            self.snapshot(EditKind::Other);
            self.delete_selection();
            return;
        }
        if self.cursor >= self.text.len() {
            return;
        }
        self.snapshot(EditKind::Delete);
        let to = if word { self.next_word(self.cursor) } else { self.next_boundary(self.cursor) };
        self.text.replace_range(self.cursor..to, "");
        self.goal_x = None;
    }

    /// Ctrl+U: removes everything before the caret on the current logical line.
    #[cfg(test)]
    pub fn kill_to_line_start(&mut self) {
        self.snapshot(EditKind::Other);
        let start = self.text[..self.cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        self.anchor = None;
    }

    fn place(&mut self, to: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = to;
        self.last_edit = None;
    }

    pub fn move_left(&mut self, word: bool, extend: bool) {
        self.goal_x = None;
        if !extend {
            if let Some((a, _)) = self.selection() {
                self.place(a, false);
                return;
            }
        }
        let to = if word { self.prev_word(self.cursor) } else { self.prev_boundary(self.cursor) };
        self.place(to, extend);
    }

    pub fn move_right(&mut self, word: bool, extend: bool) {
        self.goal_x = None;
        if !extend {
            if let Some((_, b)) = self.selection() {
                self.place(b, false);
                return;
            }
        }
        let to = if word { self.next_word(self.cursor) } else { self.next_boundary(self.cursor) };
        self.place(to, extend);
    }

    pub fn move_home(&mut self, layout: &TextLayout, doc: bool, extend: bool) {
        self.goal_x = None;
        let to = if doc {
            0
        } else {
            let li = layout.line_of(self.cursor);
            layout.lines[li].start.min(self.text.len())
        };
        self.place(to, extend);
    }

    pub fn move_end(&mut self, layout: &TextLayout, doc: bool, extend: bool) {
        self.goal_x = None;
        let to = if doc {
            self.text.len()
        } else {
            let li = layout.line_of(self.cursor);
            layout.lines[li].end.min(self.text.len())
        };
        self.place(to, extend);
    }

    /// Moves between visual lines. Returns false when already on the edge line,
    /// so the caller can pass the key on to the results list.
    pub fn move_vertical(&mut self, layout: &TextLayout, down: bool, extend: bool) -> bool {
        let (x, li) = layout.x_of(self.cursor);
        let target = if down {
            if li + 1 >= layout.lines.len() {
                return false;
            }
            li + 1
        } else {
            if li == 0 {
                return false;
            }
            li - 1
        };
        let gx = *self.goal_x.get_or_insert(x);
        let to = layout.hit_line(target, gx).min(self.text.len());
        let keep = self.goal_x;
        self.place(to, extend);
        self.goal_x = keep;
        true
    }

    pub fn click(&mut self, layout: &TextLayout, x: f32, y: f32, extend: bool) {
        self.goal_x = None;
        let to = layout.hit(x, y).min(self.text.len());
        self.place(to, extend);
    }

    pub fn select_word_at(&mut self, layout: &TextLayout, x: f32, y: f32) {
        let at = layout.hit(x, y).min(self.text.len());
        for (i, w) in self.text.split_word_bound_indices() {
            if at >= i && at <= i + w.len() && !w.trim().is_empty() {
                self.anchor = Some(i);
                self.cursor = i + w.len();
                return;
            }
        }
    }

    /// Text as displayed, with any composition inserted at the caret.
    pub fn display_text(&self) -> std::borrow::Cow<'_, str> {
        if self.preedit.is_empty() {
            std::borrow::Cow::Borrowed(&self.text)
        } else {
            let mut s = self.text.clone();
            s.insert_str(self.cursor, &self.preedit);
            std::borrow::Cow::Owned(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_and_undo_collapse_into_one_step() {
        let mut f = Field::default();
        for c in ["h", "e", "l", "l", "o"] {
            f.insert(c);
        }
        assert_eq!(f.text, "hello");
        assert!(f.undo());
        assert_eq!(f.text, "");
        assert!(f.redo());
        assert_eq!(f.text, "hello");
    }

    #[test]
    fn selection_replaced_by_typing() {
        let mut f = Field::default();
        f.set("hello world");
        f.anchor = Some(0);
        f.cursor = 5;
        f.insert("X");
        assert_eq!(f.text, "X world");
        assert_eq!(f.cursor, 1);
    }

    #[test]
    fn word_motion_skips_spaces() {
        let mut f = Field::default();
        f.set("foo bar  baz");
        assert_eq!(f.prev_word(f.text.len()), 9);
        assert_eq!(f.prev_word(9), 4);
        assert_eq!(f.next_word(0), 3);
        assert_eq!(f.next_word(3), 7);
    }

    #[test]
    fn multibyte_backspace_removes_whole_grapheme() {
        let mut f = Field::default();
        f.set("a👍🏽");
        f.backspace(false);
        assert_eq!(f.text, "a");
    }

    #[test]
    fn paste_flattens_when_single_line() {
        let mut f = Field::default();
        f.paste("  a\nb\r\nc  ", false);
        assert_eq!(f.text, "a b c");
        let mut g = Field::default();
        g.paste("a\r\nb", true);
        assert_eq!(g.text, "a\nb");
    }

    #[test]
    fn kill_to_line_start_keeps_earlier_lines() {
        let mut f = Field::default();
        f.set("one\ntwo three");
        f.kill_to_line_start();
        assert_eq!(f.text, "one\n");
    }
}
