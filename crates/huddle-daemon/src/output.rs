//! huddle-daemon: output. Whatever the daemon prints on stdout or stderr (a library or the
//! runtime) is read from a pipe on its own thread and filed as `output` events: each line is
//! redacted, cut at 1 KiB and admitted at 20 lines per second, and the excess is counted.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use huddle_router::crashlog::Logger;

/// Where output lines go once the router's logger exists.
pub type Sink = Arc<OnceLock<Logger>>;

/// The most bytes of one output line that are kept.
pub const LINE_MAX: usize = 1024;

/// The most output lines filed per window.
pub const LINES_PER_WINDOW: u32 = 20;

/// The length of one rate window.
const WINDOW: Duration = Duration::from_secs(1);

const MASK: &str = "[redacted]";

/// Hides the secrets a line can carry: the value of an `authorization`, `proxy-authorization`
/// or `x-api-key` header, the token after `Bearer`, and any `sk-` key.
pub fn redact(line: &str) -> String {
    mask_sk_keys(&mask_header_values(line))
}

/// What a header's value is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Want {
    /// A secret value.
    Value,
    /// An `authorization` value: a scheme word (`Bearer`, `Basic`) and its token, or the value.
    SchemeOrValue,
}

/// What the next space-separated token holds after this one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pending {
    Nothing,
    /// A header name ended the token: the next token holds the value only when it starts with a
    /// separator, so `authorization failed` stays readable.
    Separator(Want),
    /// The value starts in the next token.
    Start(Want),
}

/// One header whose value is a secret.
struct Header {
    name: &'static str,
    want: Want,
    /// Whether the name alone, with no separator anywhere, already means the next word is the
    /// value (`x-api-key value`).
    bare_name_masks_next: bool,
}

/// Every header whose value is masked. `authorization` also matches `proxy-authorization`.
const HEADERS: [Header; 2] = [
    Header {
        name: "x-api-key",
        want: Want::Value,
        bare_name_masks_next: true,
    },
    Header {
        name: "authorization",
        want: Want::SchemeOrValue,
        bare_name_masks_next: false,
    },
];

/// Masks header values in `name: value`, `name=value`, `name = value`, `"name":"value"` and
/// `name value` shapes, and the token after `Bearer` wherever that word stands on its own.
/// Every match in a token counts: the mask runs from the earliest value start to the token's end,
/// and a value that starts in the next token masks that one too.
fn mask_header_values(line: &str) -> String {
    let mut pending = Pending::Nothing;
    let tokens: Vec<String> = line
        .split(' ')
        .map(|token| {
            let lower = normalized(token);
            if pending != Pending::Nothing && lower.chars().all(is_gap) {
                // An empty or separators-only token between a name and its value.
                if let Pending::Separator(want) = pending
                    && lower.chars().any(is_separator)
                {
                    pending = Pending::Start(want);
                }
                return token.to_string();
            }
            let (start, next) = secret_in(&lower, pending);
            pending = next;
            match start {
                Some(at) => format!("{}{MASK}", &token[..at]),
                None => token.to_string(),
            }
        })
        .collect();
    tokens.join(" ")
}

/// Percent-encoded gaps, and what each reads as. Each stands for three bytes of the same kind, so
/// every offset in the normalized token is an offset in the original.
const ENCODED_GAPS: [(&str, &str); 7] = [
    ("%3a", ":::"),
    ("%3d", "==="),
    ("%22", "\"\"\""),
    ("%27", "'''"),
    ("%20", "\t\t\t"),
    ("%09", "\t\t\t"),
    ("%5c", "\\\\\\"),
];

/// The token in ASCII lowercase with each percent-encoded gap written out, byte for byte the same
/// length as the token.
fn normalized(token: &str) -> String {
    let mut lower = token.to_ascii_lowercase();
    if lower.contains('%') {
        for (encoded, plain) in ENCODED_GAPS {
            lower = lower.replace(encoded, plain);
        }
    }
    lower
}

/// Where a value starts in a token, if it does, and what the next token holds.
type Found = (Option<usize>, Pending);

/// Where the secret in one normalized token starts, if it holds one, and what the next token
/// holds.
fn secret_in(lower: &str, pending: Pending) -> Found {
    let mut starts: Vec<usize> = Vec::new();
    let mut next = Pending::Nothing;
    let mut take = |(start, later): Found| {
        starts.extend(start);
        next = next.max(later);
    };
    match pending {
        Pending::Nothing => {}
        Pending::Start(want) => take(value_from(lower, skip_gaps(lower, 0), want)),
        Pending::Separator(want) => {
            if lower
                .trim_start_matches(['\t', '\\'])
                .starts_with(is_separator)
            {
                take(value_from(lower, skip_gaps(lower, 0), want));
            }
        }
    }
    for header in &HEADERS {
        for found in header_values(lower, header) {
            take(found);
        }
    }
    if let Some(end) = bearer_end(lower) {
        take(match token_after(lower, end) {
            Some(at) => (Some(at), Pending::Nothing),
            None => (None, Pending::Start(Want::Value)),
        });
    }
    (starts.into_iter().min(), next)
}

/// The one scan for every header name: each `name` in a normalized token that no letter or digit
/// comes before, followed by tabs or backslashes and then a separator, or ending the token. A
/// name that masks the next word bare also takes a value after tabs alone. Each match answers
/// where its value starts in this token, and what the next token holds.
fn header_values(lower: &str, header: &Header) -> Vec<Found> {
    lower
        .match_indices(header.name)
        .filter(|(at, _)| {
            !lower[..*at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        })
        .filter_map(|(at, name)| {
            let end = at + name.len();
            let rest = &lower[end..];
            let after_tabs = rest.trim_start_matches(['\t', '\\']);
            if after_tabs.is_empty() {
                return Some((
                    None,
                    if header.bare_name_masks_next {
                        Pending::Start(header.want)
                    } else {
                        Pending::Separator(header.want)
                    },
                ));
            }
            if after_tabs.starts_with(is_separator) {
                Some(value_from(lower, skip_gaps(lower, end), header.want))
            } else if header.bare_name_masks_next && after_tabs.len() < rest.len() {
                Some((Some(end + rest.len() - after_tabs.len()), Pending::Nothing))
            } else {
                None
            }
        })
        .collect()
}

/// The value that starts at `at` in a normalized token: past a scheme word when `want` allows
/// one. An unknown scheme word alone at the token's end (`Token`, `Digest`) is masked and so is
/// the next token: the credential follows it.
fn value_from(lower: &str, at: Option<usize>, want: Want) -> Found {
    let Some(at) = at else {
        return (None, Pending::Start(want));
    };
    if want == Want::SchemeOrValue {
        if let Some(end) = scheme_end(lower, at) {
            return match token_after(lower, end) {
                Some(value) => (Some(value), Pending::Nothing),
                None => (None, Pending::Start(Want::Value)),
            };
        }
        if lower[at..].chars().all(|c| c.is_ascii_alphabetic()) {
            return (Some(at), Pending::Start(Want::Value));
        }
    }
    (Some(at), Pending::Nothing)
}

/// The first byte at or past `from` that is no gap; none when the token ends first.
fn skip_gaps(lower: &str, from: usize) -> Option<usize> {
    lower[from..]
        .find(|c| !is_gap(c))
        .map(|offset| from + offset)
}

/// The first letter or digit past `from`: where a scheme's token starts.
fn token_after(lower: &str, from: usize) -> Option<usize> {
    lower[from..]
        .find(|c: char| c.is_ascii_alphanumeric())
        .map(|offset| from + offset)
}

/// The end of a scheme word (`bearer`, `basic`) that starts at `at` and stands on its own.
fn scheme_end(lower: &str, at: usize) -> Option<usize> {
    ["bearer", "basic"].iter().find_map(|word| {
        let end = at + word.len();
        let after = lower.get(end..)?.chars().next();
        (lower[at..].starts_with(word) && !after.is_some_and(|c| c.is_ascii_alphanumeric()))
            .then_some(end)
    })
}

/// The byte just past the first `bearer` in a lowercased token that stands as its own word:
/// no letter or digit on either side, so `"authorization":"bearer` matches and `bearers` does
/// not.
fn bearer_end(lower: &str) -> Option<usize> {
    lower.match_indices("bearer").find_map(|(at, word)| {
        let end = at + word.len();
        let before = lower[..at].chars().next_back();
        let after = lower[end..].chars().next();
        let free = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric());
        (free(before) && free(after)).then_some(end)
    })
}

fn is_separator(c: char) -> bool {
    matches!(c, ':' | '=' | '"' | '\'')
}

/// What may stand between a header name and its value inside a token: a separator, a tab, a
/// backslash (escaped JSON) or `>` (the `=>` arrow).
fn is_gap(c: char) -> bool {
    is_separator(c) || matches!(c, '\t' | '\\' | '>')
}

/// Masks each `sk-` key that starts a word: `sk-` and the run of key characters after it.
fn mask_sk_keys(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut before: Option<char> = None;
    while let Some(at) = rest.find("sk-") {
        let previous = rest[..at].chars().next_back().or(before);
        out.push_str(&rest[..at]);
        let after = &rest[at + 3..];
        if previous.is_some_and(|c| c.is_ascii_alphanumeric()) {
            out.push_str("sk-");
        } else {
            let run = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(after.len());
            out.push_str("sk-");
            out.push_str(MASK);
            before = after[..run].chars().next_back().or(Some('-'));
            rest = &after[run..];
            continue;
        }
        before = Some('-');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The cap and the rate window. The core takes every time as a parameter.
struct Limiter {
    window_start: Option<Instant>,
    admitted: u32,
    dropped: u32,
}

impl Limiter {
    fn new() -> Self {
        Limiter {
            window_start: None,
            admitted: 0,
            dropped: 0,
        }
    }

    /// Whether a line arriving at `now` is filed. A window that has run out is closed first.
    fn admit(&mut self, now: Instant) -> bool {
        self.close_if_over(now);
        if self.window_start.is_none() {
            self.window_start = Some(now);
        }
        if self.admitted < LINES_PER_WINDOW {
            self.admitted += 1;
            true
        } else {
            self.dropped += 1;
            false
        }
    }

    /// Closes the window at `now` when it is over; returns the lines it dropped.
    fn close_if_over(&mut self, now: Instant) -> u32 {
        match self.window_start {
            Some(start) if now.duration_since(start) >= WINDOW => self.close(),
            _ => 0,
        }
    }

    /// Ends the window; returns the lines it dropped.
    fn close(&mut self) -> u32 {
        self.window_start = None;
        self.admitted = 0;
        std::mem::take(&mut self.dropped)
    }
}

/// The streams as they were before a redirect, so the word's own last message can reach the
/// caller instead of the pipe.
#[derive(Clone)]
pub struct Saved(Arc<Vec<(RawFd, OwnedFd)>>);

impl Saved {
    /// Nothing saved: `restore` does nothing.
    pub fn none() -> Self {
        Saved(Arc::default())
    }

    /// Points each redirected descriptor back at its original stream.
    pub fn restore(&self) {
        for (fd, original) in self.0.iter() {
            // SAFETY: both descriptors are open; dup2 replaces `fd` with the original.
            unsafe { libc::dup2(original.as_raw_fd(), *fd) };
        }
    }
}

/// Points each of `fds` at a new pipe and returns the pipe's read end and the originals.
pub fn redirect_onto(fds: &[RawFd]) -> std::io::Result<(OwnedFd, Saved)> {
    let mut ends = [0 as RawFd; 2];
    // SAFETY: `ends` has room for the two descriptors pipe fills in.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe returned two fresh descriptors that nothing else owns.
    let (reader, writer) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    let mut saved = Vec::new();
    for fd in fds {
        // SAFETY: `fd` is open; dup returns a new descriptor that is owned here.
        let original = unsafe { libc::dup(*fd) };
        if original < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: dup returned a fresh descriptor.
        saved.push((*fd, unsafe { OwnedFd::from_raw_fd(original) }));
        // SAFETY: both descriptors are open; dup2 replaces `fd` with the pipe's write end.
        if unsafe { libc::dup2(writer.as_raw_fd(), *fd) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok((reader, Saved(Arc::new(saved))))
}

/// Redirects stdout and stderr into a pipe and reads it on a thread of its own, unless one of
/// them is a terminal: a router run by hand keeps its output on screen. Lines go to `sink` once
/// it is set, and to `fallback` before. The result is `None` when nothing was redirected.
pub fn capture(fallback: Logger, sink: Sink) -> std::io::Result<Option<Saved>> {
    // SAFETY: isatty only inspects the descriptor.
    if unsafe { libc::isatty(1) == 1 || libc::isatty(2) == 1 } {
        return Ok(None);
    }
    let (reader, saved) = redirect_onto(&[1, 2])?;
    let for_pump = saved.clone();
    std::thread::Builder::new()
        .name("huddle-output".into())
        .spawn(move || pump(reader, fallback, sink, for_pump))?;
    Ok(Some(saved))
}

/// Reads `reader` to its end and files each line through the sink, or `fallback` while the
/// sink is empty. A report of dropped lines follows the window that dropped them. When the
/// reading ends, the original streams are put back, so a later print never meets a closed pipe.
pub fn pump(reader: OwnedFd, fallback: Logger, sink: Sink, saved: Saved) {
    let fd = reader.as_raw_fd();
    let mut file = File::from(reader);
    let file_line = |text: String| match sink.get() {
        Some(log) => log(text),
        None => fallback(text),
    };
    drain(
        &mut file,
        &|| readable_within(fd, WINDOW),
        &file_line,
        &saved,
    );
}

/// The read loop behind `pump`. `ready` says whether `reader` has something to read within a
/// window. An interrupted read is retried; the end of input or any other error ends the loop.
fn drain(
    reader: &mut dyn Read,
    ready: &dyn Fn() -> bool,
    file_line: &dyn Fn(String),
    saved: &Saved,
) {
    let mut limiter = Limiter::new();
    let mut line: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        if !ready() {
            report(limiter.close_if_over(Instant::now()), file_line);
            continue;
        }
        let read = match reader.read(&mut buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for &byte in &buffer[..read] {
            if byte != b'\n' {
                if line.len() < LINE_MAX {
                    line.push(byte);
                }
                continue;
            }
            file_one(&mut line, &mut limiter, file_line);
        }
    }
    saved.restore();
    file_one(&mut line, &mut limiter, file_line);
    report(limiter.close(), file_line);
}

/// Files the finished `line` when the limiter admits it, and empties it.
fn file_one(line: &mut Vec<u8>, limiter: &mut Limiter, file_line: &dyn Fn(String)) {
    let text = String::from_utf8_lossy(line)
        .trim_end_matches('\r')
        .to_string();
    line.clear();
    if text.trim().is_empty() {
        return;
    }
    let now = Instant::now();
    report(limiter.close_if_over(now), file_line);
    if limiter.admit(now) {
        file_line(format!("huddle-router: output: {}", cut(&redact(&text))));
    }
}

fn report(dropped: u32, file_line: &dyn Fn(String)) {
    if dropped > 0 {
        file_line(format!("huddle-router: output: {dropped} lines dropped"));
    }
}

/// `text` cut at `LINE_MAX` bytes on a character boundary.
fn cut(text: &str) -> &str {
    let mut end = text.len().min(LINE_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Whether `fd` has data or a hangup within `wait`.
fn readable_within(fd: RawFd, wait: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` is one valid pollfd and the count says so.
    let ready = unsafe { libc::poll(&mut poll, 1, wait.as_millis() as libc::c_int) };
    ready != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limiter_admits_twenty_per_window_and_counts_the_rest() {
        let start = Instant::now();
        let mut limiter = Limiter::new();
        let admitted = (0..30).filter(|_| limiter.admit(start)).count();
        assert_eq!(admitted, 20);
        assert_eq!(limiter.close_if_over(start + Duration::from_millis(999)), 0);
        assert_eq!(limiter.close_if_over(start + WINDOW), 10);
        assert!(limiter.admit(start + WINDOW));
    }

    #[test]
    fn b3_an_interrupted_read_keeps_reading() {
        struct Flaky(u8);
        impl Read for Flaky {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 => Err(ErrorKind::Interrupted.into()),
                    2 => {
                        buffer[..6].copy_from_slice(b"after\n");
                        Ok(6)
                    }
                    _ => Ok(0),
                }
            }
        }
        let lines = std::sync::Mutex::new(Vec::new());
        let file_line = |text: String| lines.lock().expect("lines").push(text);
        drain(&mut Flaky(0), &|| true, &file_line, &Saved::none());
        assert_eq!(
            *lines.lock().expect("lines"),
            ["huddle-router: output: after"]
        );
    }
}
