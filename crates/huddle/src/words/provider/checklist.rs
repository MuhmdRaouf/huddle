//! The checkbox list `huddle provider <p> models` shows on a terminal. The list is a pure state
//! machine over keys; the shell reads keys in raw mode, draws, and puts the terminal back on
//! every way out.

use std::io::Write;

use super::masked::{RawMode, read_byte};

/// One model of the list: its id and the text after the box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub text: String,
    pub ticked: bool,
}

/// A key the list knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Toggle,
    Enter,
    Leave,
    Other,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Redraw,
    /// Enter with these ids ticked, in list order; empty only after the second enter.
    Save(Vec<String>),
    Leave,
}

/// How the list ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    Save(Vec<String>),
    Leave,
    /// Stdin has no terminal mode to change.
    NoTerminal,
}

pub const HELP: &str = "up/down or j/k move, space ticks, enter saves, esc or q leaves";
pub const CONFIRM: &str = "remove all models? enter removes them, any other key goes back";

/// The rows, the cursor, and whether an enter with nothing ticked waits for a second enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checklist {
    rows: Vec<Row>,
    cursor: usize,
    confirming: bool,
}

impl Checklist {
    pub fn new(rows: Vec<Row>) -> Checklist {
        Checklist {
            rows,
            cursor: 0,
            confirming: false,
        }
    }

    pub fn press(&mut self, key: Key) -> Step {
        if self.confirming {
            self.confirming = false;
            if key == Key::Enter {
                return Step::Save(Vec::new());
            }
        }
        match key {
            Key::Up => self.cursor = self.cursor.saturating_sub(1),
            Key::Down => self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1)),
            Key::Toggle => {
                if let Some(row) = self.rows.get_mut(self.cursor) {
                    row.ticked = !row.ticked;
                }
            }
            Key::Enter => {
                let ticked = self.ticked();
                if !ticked.is_empty() {
                    return Step::Save(ticked);
                }
                self.confirming = true;
            }
            Key::Leave => return Step::Leave,
            Key::Other => {}
        }
        Step::Redraw
    }

    fn ticked(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| row.ticked)
            .map(|row| row.id.clone())
            .collect()
    }

    /// The lines on screen: one per row, `>` at the cursor, then the help or the question.
    pub fn screen(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .rows
            .iter()
            .enumerate()
            .map(|(at, row)| {
                let cursor = if at == self.cursor { ">" } else { " " };
                let mark = if row.ticked { "[x]" } else { "[ ]" };
                format!("{cursor} {mark} {}", row.text)
            })
            .collect();
        lines.push(if self.confirming { CONFIRM } else { HELP }.to_owned());
        lines
    }
}

/// The keys in one read from the terminal. Arrow keys come as `ESC [ A` or `ESC O A`; an escape
/// alone is esc; any other escape sequence is dropped whole. Ctrl-C and Ctrl-D leave, since
/// raw mode turns their signals off.
pub fn keys(bytes: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        at += 1;
        let key = match byte {
            0x1b => match bytes.get(at) {
                None => Key::Leave,
                Some(b'[' | b'O') => {
                    let end = bytes[at + 1..]
                        .iter()
                        .position(|byte| (0x40..=0x7e).contains(byte))
                        .map_or(bytes.len(), |found| at + 1 + found);
                    let last = bytes.get(end).copied();
                    let only = end == at + 1;
                    at = end + 1;
                    match last {
                        Some(b'A') if only => Key::Up,
                        Some(b'B') if only => Key::Down,
                        _ => Key::Other,
                    }
                }
                Some(_) => Key::Leave,
            },
            b'k' => Key::Up,
            b'j' => Key::Down,
            b' ' => Key::Toggle,
            b'\r' | b'\n' => Key::Enter,
            b'q' | 0x03 | 0x04 => Key::Leave,
            _ => Key::Other,
        };
        keys.push(key);
    }
    keys
}

/// Shows the list under the lines already printed and runs it until enter saves or a key
/// leaves. The terminal mode and the cursor are back before this returns.
pub fn run(rows: Vec<Row>) -> Picked {
    let Some(mode) = RawMode::enter() else {
        return Picked::NoTerminal;
    };
    let mut out = std::io::stdout();
    let mut list = Checklist::new(rows);
    let _ = write!(out, "\x1b[?25l");
    let mut drawn = draw(&mut out, &list.screen(), 0);
    let picked = 'read: loop {
        let Some(chunk) = read_chunk() else {
            break Picked::Leave;
        };
        for key in keys(&chunk) {
            match list.press(key) {
                Step::Redraw => drawn = draw(&mut out, &list.screen(), drawn),
                Step::Save(ids) => break 'read Picked::Save(ids),
                Step::Leave => break 'read Picked::Leave,
            }
        }
    };
    let _ = write!(out, "\x1b[?25h");
    let _ = out.flush();
    drop(mode);
    picked
}

/// Draws `lines` over the `drawn` lines printed before; returns how many it printed.
fn draw(out: &mut impl Write, lines: &[String], drawn: usize) -> usize {
    if drawn > 0 {
        let _ = write!(out, "\x1b[{drawn}F\x1b[J");
    }
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
    let _ = out.flush();
    lines.len()
}

/// The bytes of one key press: an escape is followed by the rest of its sequence when that
/// comes within 50 ms. None at the end of input.
fn read_chunk() -> Option<Vec<u8>> {
    let first = read_byte()?;
    let mut chunk = vec![first];
    if first == 0x1b {
        while more_within(50) {
            let Some(byte) = read_byte() else { break };
            chunk.push(byte);
            if chunk.len() > 2 && (0x40..=0x7e).contains(&byte) {
                break;
            }
        }
    }
    Some(chunk)
}

/// Whether stdin has a byte to read within `ms` milliseconds.
fn more_within(ms: i32) -> bool {
    let mut poll = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut poll, 1, ms) > 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(ticks: &[bool]) -> Vec<Row> {
        ticks
            .iter()
            .enumerate()
            .map(|(at, ticked)| Row {
                id: format!("m{at}"),
                text: format!("m{at}  M {at}"),
                ticked: *ticked,
            })
            .collect()
    }

    #[test]
    fn p4_keys_move_tick_and_save_in_list_order() {
        let mut list = Checklist::new(rows(&[false, true, false]));
        let table = [
            (Key::Up, Step::Redraw, 0),
            (Key::Down, Step::Redraw, 1),
            (Key::Down, Step::Redraw, 2),
            (Key::Down, Step::Redraw, 2),
            (Key::Toggle, Step::Redraw, 2),
            (Key::Other, Step::Redraw, 2),
        ];
        for (key, step, cursor) in table {
            assert_eq!(list.press(key), step, "{key:?}");
            assert_eq!(list.cursor, cursor, "{key:?}");
        }
        assert_eq!(
            list.screen(),
            vec!["  [ ] m0  M 0", "  [x] m1  M 1", "> [x] m2  M 2", HELP]
        );
        assert_eq!(
            list.press(Key::Enter),
            Step::Save(vec!["m1".to_owned(), "m2".to_owned()])
        );
    }

    #[test]
    fn p4_leave_saves_nothing() {
        let mut list = Checklist::new(rows(&[true]));
        list.press(Key::Toggle);
        assert_eq!(list.press(Key::Leave), Step::Leave);
    }

    #[test]
    fn p4_nothing_ticked_needs_a_second_enter() {
        let mut list = Checklist::new(rows(&[true, false]));
        list.press(Key::Toggle);
        assert_eq!(list.press(Key::Enter), Step::Redraw);
        assert_eq!(list.screen().last().map(String::as_str), Some(CONFIRM));
        assert_eq!(list.press(Key::Enter), Step::Save(Vec::new()));

        let mut list = Checklist::new(rows(&[false, false]));
        assert_eq!(list.press(Key::Enter), Step::Redraw);
        assert_eq!(
            list.press(Key::Down),
            Step::Redraw,
            "any other key goes back"
        );
        assert_eq!(list.screen().last().map(String::as_str), Some(HELP));
        assert_eq!(list.cursor, 1, "and does what it does");
        assert_eq!(list.press(Key::Enter), Step::Redraw, "asks again");
        assert_eq!(list.press(Key::Leave), Step::Leave);
    }

    #[test]
    fn p4_an_empty_list_moves_nowhere() {
        let mut list = Checklist::new(Vec::new());
        for key in [Key::Down, Key::Up, Key::Toggle] {
            assert_eq!(list.press(key), Step::Redraw);
        }
        assert_eq!(list.cursor, 0);
        assert_eq!(list.screen(), vec![HELP]);
    }

    #[test]
    fn p4_bytes_become_keys() {
        let table: [(&[u8], &[Key]); 9] = [
            (b"\x1b[A\x1bOB", &[Key::Up, Key::Down]),
            (b"kj", &[Key::Up, Key::Down]),
            (b" \r\n", &[Key::Toggle, Key::Enter, Key::Enter]),
            (b"\x1b", &[Key::Leave]),
            (b"q", &[Key::Leave]),
            (b"\x03\x04", &[Key::Leave, Key::Leave]),
            (b"\x1b[200~x", &[Key::Other, Key::Other]),
            (b"\x1b[C", &[Key::Other]),
            (b"\x1b[1;5A", &[Key::Other]),
        ];
        for (bytes, want) in table {
            assert_eq!(keys(bytes), want, "{bytes:?}");
        }
    }
}
