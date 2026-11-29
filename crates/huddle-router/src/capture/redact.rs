//! The seatbelt on stored text: known secret shapes and the router's own keys become
//! `[redacted]` before a part is hashed and kept. It cannot catch a password with no prefix
//! outside a URL, personal data, or a secret split by JSON escapes.

const MASK: &[u8] = b"[redacted]";

/// The fewest characters a run after a prefix needs to count, so ordinary words do not match.
const MIN_RUN: usize = 8;

const BEGIN: &[u8] = b"-----BEGIN ";
const KEY_TAIL: &[u8] = b"PRIVATE KEY-----";
const END: &[u8] = b"-----END ";
const DASHES: &[u8] = b"-----";

/// The most bytes between `-----BEGIN ` and the `-----` that closes the header line.
const HEADER_WINDOW: usize = 64;

/// The most bytes searched after a header for its `-----END `.
const BLOCK_WINDOW: usize = 16 * 1024;

/// A key prefix and the run that must follow it.
struct Prefix {
    text: &'static [u8],
    min_run: usize,
    member: fn(u8) -> bool,
}

/// A prefix whose token is the run `[A-Za-z0-9._-]` of at least `MIN_RUN` after it.
const fn token(text: &'static [u8]) -> Prefix {
    Prefix {
        text,
        min_run: MIN_RUN,
        member: is_token,
    }
}

const SK: [Prefix; 3] = [token(b"sk-ant-"), token(b"sk-"), token(b"sk_live_")];
const G: [Prefix; 8] = [
    token(b"ghp_"),
    token(b"gho_"),
    token(b"ghu_"),
    token(b"ghs_"),
    token(b"ghr_"),
    token(b"github_pat_"),
    token(b"glpat-"),
    token(b"glrt-"),
];
const X: [Prefix; 7] = [
    token(b"xoxa-"),
    token(b"xoxb-"),
    token(b"xoxp-"),
    token(b"xoxr-"),
    token(b"xoxs-"),
    token(b"xoxe-"),
    token(b"xapp-"),
];
const A: [Prefix; 3] = [token(b"AKIA"), token(b"ASIA"), token(b"AIza")];
const RK: [Prefix; 1] = [token(b"rk_live_")];
/// An npm token is `npm_` and 36 letters and digits; `npm_config_cache` is not one.
const NPM: [Prefix; 1] = [Prefix {
    text: b"npm_",
    min_run: 30,
    member: is_alnum,
}];

/// The prefixes that start with `first`, so a word start compares against a few, not the list.
fn prefixes_from(first: u8) -> &'static [Prefix] {
    match first {
        b's' => &SK,
        b'g' => &G,
        b'x' => &X,
        b'A' => &A,
        b'r' => &RK,
        b'n' => &NPM,
        _ => &[],
    }
}

const BEARER: &[u8] = b"Bearer ";
const BEARER_LOWER: &[u8] = b"bearer ";
const JWT: &[u8] = b"eyJ";
const URL_SEPARATOR: &[u8] = b"://";

/// The longest URL authority (`user:password@host:port`) that is searched for a secret.
const AUTHORITY_WINDOW: usize = 512;

/// `part` with every occurrence of a key in `keys` and every known secret shape replaced.
pub fn redact(part: &[u8], keys: &[String]) -> Vec<u8> {
    let mut bytes = part.to_vec();
    for key in keys.iter().filter(|key| !key.is_empty()) {
        bytes = replace_all(&bytes, key.as_bytes());
    }
    shapes(&bytes)
}

fn replace_all(body: &[u8], needle: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = find(rest, needle) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(MASK);
        rest = &rest[at + needle.len()..];
    }
    out.extend_from_slice(rest);
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let last_start = haystack.len().checked_sub(needle.len())?;
    (0..=last_start).find(|&at| haystack[at] == first && haystack[at..].starts_with(needle))
}

/// One pass: at each position the first shape that matches masks `mask_from..end`, and the bytes
/// from the position to `mask_from` are kept.
fn shapes(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut at = 0;
    let mut scan = EndScan::default();
    while at < body.len() {
        match shape_end(body, at, &mut scan) {
            Some((mask_from, end)) => {
                // The bytes kept before a URL password are scanned too, so a key used as the
                // user name is blanked. They end at a `:`, so this call finds no URL of its own.
                out.extend_from_slice(&shapes(&body[at..mask_from]));
                out.extend_from_slice(MASK);
                at = end;
            }
            None => {
                out.push(body[at]);
                at += 1;
            }
        }
    }
    out
}

/// The span a shape at `at` masks, as `(mask_from, end)`: `mask_from` is `at` except for a URL,
/// whose secret starts after its `://` and its user name.
fn shape_end(body: &[u8], at: usize, scan: &mut EndScan) -> Option<(usize, usize)> {
    let rest = &body[at..];
    if rest.starts_with(BEGIN) {
        return key_block_end(body, at, scan).map(|end| (at, end));
    }
    // Before the word-edge check: the byte before `://` is the last letter of the scheme.
    if rest[0] == b':' && rest.starts_with(URL_SEPARATOR) {
        return url_secret(body, at);
    }
    prefix_end(body, at, rest).map(|end| (at, end))
}

fn prefix_end(body: &[u8], at: usize, rest: &[u8]) -> Option<usize> {
    // A shape starts at a word edge: `task-runner-config` holds `sk-` and is not a key.
    let before = at.checked_sub(1).map(|prev| body[prev]);
    if before.is_some_and(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    if rest.starts_with(JWT) {
        // A `-` or `_` before `eyJ` is inside a base64url run, whose scan already failed.
        if matches!(before, Some(b'-' | b'_')) {
            return None;
        }
        return jwt_end(rest).map(|len| at + len);
    }
    if matches!(rest[0], b'B' | b'b')
        && (rest.starts_with(BEARER) || rest.starts_with(BEARER_LOWER))
    {
        return run_end(rest, BEARER.len(), is_base64ish, MIN_RUN).map(|len| at + len);
    }
    prefixes_from(rest[0])
        .iter()
        .find(|prefix| rest.starts_with(prefix.text))
        .and_then(|prefix| run_end(rest, prefix.text.len(), prefix.member, prefix.min_run))
        .map(|len| at + len)
}

/// The secret of the URL whose `://` starts at `at`, as `(mask_from, end)`: the password after the
/// first `:` of the userinfo, or the whole userinfo when it has no `:` (a token used as the user),
/// up to the last `@` of the authority. None without a scheme before `://`, without an `@`, or when
/// the userinfo or the password is empty.
fn url_secret(body: &[u8], at: usize) -> Option<(usize, usize)> {
    if !body[..at].last().is_some_and(|&byte| is_scheme(byte)) {
        return None;
    }
    let start = at + URL_SEPARATOR.len();
    let authority = authority(&body[start..])?;
    let at_sign = authority.iter().rposition(|&byte| byte == b'@')?;
    let from = authority[..at_sign]
        .iter()
        .position(|&byte| byte == b':')
        .map_or(0, |colon| colon + 1);
    (from < at_sign).then_some((start + from, start + at_sign))
}

/// The bytes of `rest` before the first one that ends a URL's authority; None when there are more
/// than `AUTHORITY_WINDOW` of them.
fn authority(rest: &[u8]) -> Option<&[u8]> {
    let window = &rest[..rest.len().min(AUTHORITY_WINDOW + 1)];
    let len = window
        .iter()
        .position(|&byte| ends_authority(byte))
        .unwrap_or(window.len());
    (len <= AUTHORITY_WINDOW).then(|| &window[..len])
}

fn is_scheme(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')
}

fn ends_authority(byte: u8) -> bool {
    matches!(byte, b'/' | b'?' | b'#' | b'\\' | b'<' | b'>' | b'`')
        || matches!(byte, b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n')
}

fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

fn is_alnum(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
}

fn is_base64ish(byte: u8) -> bool {
    is_token(byte) || matches!(byte, b'+' | b'/' | b'=' | b'~')
}

/// The length of `rest` through its run after `skip` bytes, when the run holds `min_run`.
fn run_end(rest: &[u8], skip: usize, member: fn(u8) -> bool, min_run: usize) -> Option<usize> {
    let run = rest[skip..]
        .iter()
        .take_while(|&&byte| member(byte))
        .count();
    (run >= min_run).then_some(skip + run)
}

/// `eyJ<run>.<run>.<run>`: three non-empty runs of base64url, at least `MIN_RUN` bytes in all.
fn jwt_end(rest: &[u8]) -> Option<usize> {
    let member = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    let mut end = 0;
    for part in 0..3 {
        if part > 0 {
            if rest.get(end) != Some(&b'.') {
                return None;
            }
            end += 1;
        }
        let run = rest[end..].iter().take_while(|&&byte| member(byte)).count();
        if run == 0 {
            return None;
        }
        end += run;
    }
    (end >= MIN_RUN).then_some(end)
}

/// Where the search for a block's end has already looked, so headers that follow one another
/// never search the same bytes twice.
#[derive(Default)]
struct EndScan {
    /// No `-----END ` starts before this offset of the body.
    no_end_before: usize,
    /// The offset of the last `-----END ` found. A header before it, with no `-----END ` between,
    /// ends there without another search.
    known_end: Option<usize>,
    /// The bytes searched for an end so far, for tests.
    #[cfg(test)]
    steps: usize,
}

/// The end offset of a key block at `at`: its header, `-----BEGIN ... PRIVATE KEY-----` on one
/// line, through the `-----END ...-----` within `BLOCK_WINDOW`. A header with no end in the window
/// is masked alone; text that only starts like a header (a certificate) is none.
fn key_block_end(body: &[u8], at: usize, scan: &mut EndScan) -> Option<usize> {
    let start = at + BEGIN.len();
    let window = &body[start..body.len().min(start + HEADER_WINDOW)];
    let line = window
        .iter()
        .position(|&byte| byte == b'\n')
        .or_else(|| find(window, b"\\n"))
        .map_or(window, |stop| &window[..stop]);
    let dashes = find(line, DASHES)?;
    if !line[..dashes].ends_with(&KEY_TAIL[..KEY_TAIL.len() - DASHES.len()]) {
        return None;
    }
    let header = start + dashes + DASHES.len();
    let limit = body.len().min(header + BLOCK_WINDOW);
    let known = scan
        .known_end
        .filter(|&end| end >= header && end + END.len() <= limit);
    let end_at = match known {
        Some(end) => end,
        None => {
            let from = header.max(scan.no_end_before);
            let span = body.get(from..limit).unwrap_or_default();
            #[cfg(test)]
            {
                scan.steps += span.len();
            }
            let Some(end) = find(span, END) else {
                scan.no_end_before = scan.no_end_before.max(limit);
                return Some(header);
            };
            scan.known_end = Some(from + end);
            from + end
        }
    };
    let closing = end_at + END.len();
    let tail = &body[closing..body.len().min(closing + HEADER_WINDOW)];
    Some(find(tail, DASHES).map_or(header, |close| closing + close + DASHES.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Split so this file holds no literal key header.
    const KIND: &str = concat!("PRIVATE", " KEY");
    const OPEN: &str = concat!("-----", "BEGIN ");
    const CLOSE: &str = concat!("-----", "END ");
    const TAIL: &str = "AbCdEfGhIjKlMnOpQrSt";

    fn run(text: &str, keys: &[String]) -> String {
        String::from_utf8(redact(text.as_bytes(), keys)).expect("utf8")
    }

    #[test]
    fn x108_each_prefix_is_redacted() {
        for prefix in [
            "sk-ant-",
            "sk-",
            "ghp_",
            "gho_",
            "github_pat_",
            "glpat-",
            "AKIA",
            "ASIA",
            "xoxa-",
            "xoxb-",
            "xoxp-",
            "xoxr-",
            "AIza",
            "Bearer ",
        ] {
            let text = format!("before {prefix}{TAIL} after");
            assert_eq!(run(&text, &[]), "before [redacted] after", "{prefix}");
        }
        let jwt = format!("token eyJ{TAIL}.{TAIL}.{TAIL} end");
        assert_eq!(run(&jwt, &[]), "token [redacted] end");
    }

    #[test]
    fn x108_a_short_run_is_left_alone() {
        for text in ["sk-x", "AKIA", "see sk-abc", "Bearer short", "eyJ.a.b"] {
            assert_eq!(run(text, &[]), text);
        }
    }

    #[test]
    fn x108_a_word_that_contains_a_prefix_is_left_alone() {
        let text = "the risk-assessment-framework and task-runner-config";
        assert_eq!(run(text, &[]), text);
    }

    #[test]
    fn x108_a_private_key_block_is_redacted_whole() {
        let block = format!("{OPEN}RSA {KIND}-----\nMIIEowIBAAKCAQEA\nabc\n{CLOSE}RSA {KIND}-----");
        assert_eq!(run(&format!("a {block} b"), &[]), "a [redacted] b");
        let escaped = block.replace('\n', "\\n");
        assert_eq!(run(&format!("\"{escaped}\""), &[]), "\"[redacted]\"");
    }

    #[test]
    fn x108_a_private_key_header_without_its_end_loses_the_header_only() {
        let text = format!("{OPEN}{KIND}----- then text");
        assert_eq!(run(&text, &[]), "[redacted] then text");
    }

    #[test]
    fn x108_the_held_key_is_redacted_everywhere_it_appears() {
        let key = "plain-key-without-a-prefix".to_string();
        let text = format!("{key} and {key}, once more {key}");
        assert_eq!(
            run(&text, &[key, String::new()]),
            "[redacted] and [redacted], once more [redacted]"
        );
    }

    #[test]
    fn x108_ordinary_text_is_unchanged() {
        let text = "fn main() {\n    let sk = 3; // task-queue: key=value, Bearer of news\n    println!(\"AKIA is a prefix, eyJ too\");\n}\nProse with ünïcode — and -----dashes-----.\n";
        assert_eq!(redact(text.as_bytes(), &[]), text.as_bytes());
    }

    #[test]
    fn x108_a_certificate_before_a_key_is_kept() {
        let text = format!(
            "{OPEN}CERTIFICATE-----\nMIIC\n{CLOSE}CERTIFICATE-----\n{OPEN}{KIND}-----\nabc\n{CLOSE}{KIND}-----"
        );
        assert_eq!(
            run(&text, &[]),
            format!("{OPEN}CERTIFICATE-----\nMIIC\n{CLOSE}CERTIFICATE-----\n[redacted]")
        );
    }

    #[test]
    fn x150_ordinary_hex_and_base64_text_is_unchanged() {
        let text = "commit 9fceb02d0ae598e95dc970b74767f19372d61af8 id 123e4567-e89b-12d3-a456-426614174000 png iVBORw0KGgoAAAANSUhEUgAAAAUAAAAFCAYAAACNbyblAAAAHElEQVQI12P4//8/w38GIAXDIBKE0DHxgljNBAAO9TXL0Y4OHwAAAABJRU5ErkJggg==";
        assert_eq!(redact(text.as_bytes(), &[]), text.as_bytes());
    }

    #[test]
    fn x150_an_end_marker_without_dashes_is_scanned_once() {
        // The first header's window ends before the marker; the headers after the gap all see
        // it inside their window, so each would search the same bytes again.
        let header = format!("{OPEN}RSA {KIND}-----\n");
        let mut body = header.clone().into_bytes();
        body.extend_from_slice(&[b'x'; 15_000]);
        let starts: Vec<usize> = (0..450)
            .map(|_| {
                let at = body.len();
                body.extend_from_slice(header.as_bytes());
                at
            })
            .collect();
        body.extend_from_slice(format!("{CLOSE}RSA {KIND}").as_bytes());
        let mut scan = EndScan::default();
        assert!(key_block_end(&body, 0, &mut scan).is_some());
        for at in starts {
            assert!(key_block_end(&body, at, &mut scan).is_some());
        }
        assert!(
            scan.steps < 2 * body.len(),
            "{} steps for {} bytes",
            scan.steps,
            body.len()
        );
    }

    fn within_ten_seconds(body: &[u8]) {
        let started = std::time::Instant::now();
        let _ = redact(body, &[]);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn x108_many_begin_headers_stay_linear() {
        let header = format!("{OPEN}{KIND}-----");
        within_ten_seconds(header.repeat(2 * 1024 * 1024 / header.len()).as_bytes());
        let bare = format!("{OPEN}RSA ");
        within_ten_seconds(bare.repeat(2 * 1024 * 1024 / bare.len()).as_bytes());
    }

    #[test]
    fn x108_a_near_match_jwt_body_stays_linear() {
        within_ten_seconds("eyJ-".repeat(512 * 1024).as_bytes());
        within_ten_seconds("eyJ_".repeat(512 * 1024).as_bytes());
        within_ten_seconds("eyJ.a.".repeat(350 * 1024).as_bytes());
    }

    const NEW_SHAPES: [&str; 7] = [
        "ghu_", "ghs_", "ghr_", "xoxe-", "xapp-", "sk_live_", "rk_live_",
    ];

    #[test]
    fn x191_each_new_key_shape_is_blanked() {
        for prefix in NEW_SHAPES {
            let text = format!("before {prefix}{TAIL} after");
            assert_eq!(run(&text, &[]), "before [redacted] after", "{prefix}");
            let short = format!("before {prefix}1234567 after");
            assert_eq!(run(&short, &[]), short, "{prefix} with a 7-character run");
        }
        let both = format!("a xoxb-{TAIL} b xapp-{TAIL} c");
        assert_eq!(run(&both, &[]), "a [redacted] b [redacted] c");
        let npm = |len: usize| {
            format!(
                "token npm_{} end",
                "aB3dE6".chars().cycle().take(len).collect::<String>()
            )
        };
        assert_eq!(run(&npm(36), &[]), "token [redacted] end");
        assert_eq!(run(&npm(30), &[]), "token [redacted] end");
        assert_eq!(run(&npm(29), &[]), npm(29));
    }

    #[test]
    fn x191_ordinary_words_are_left_alone() {
        for text in [
            "set npm_config and npm_prefix",
            "npm_config_cache npm_package_json npm_lifecycle_event",
            "the xapp-ly named thing",
            "a sk_live flag and rk_live",
            "it ended with ghs_",
            "see ghs_. Next",
            "the sunghu_name123456789 and mynpm_abcdefghij",
        ] {
            assert_eq!(run(text, &[]), text);
        }
    }

    #[test]
    fn x211_each_new_key_shape_is_blanked() {
        for prefix in ["glrt-", "xoxs-", "bearer "] {
            let text = format!("before {prefix}{TAIL} after");
            assert_eq!(run(&text, &[]), "before [redacted] after", "{prefix}");
            let eight = format!("before {prefix}12345678 after");
            assert_eq!(
                run(&eight, &[]),
                "before [redacted] after",
                "{prefix} with 8"
            );
            let short = format!("before {prefix}1234567 after");
            assert_eq!(run(&short, &[]), short, "{prefix} with a 7-character run");
        }
    }

    #[test]
    fn x211_a_url_password_is_blanked_alone() {
        for (text, want) in [
            (
                "https://bob:hunter2@example.test/a",
                "https://bob:[redacted]@example.test/a",
            ),
            (
                "redis://:s3cret@cache.test:6379",
                "redis://:[redacted]@cache.test:6379",
            ),
            ("https://bob:p@ss@h.test", "https://bob:[redacted]@h.test"),
            (
                "https://abcdefgh12345678@host/x",
                "https://[redacted]@host/x",
            ),
            (
                "https://bob@example.test",
                "https://[redacted]@example.test",
            ),
            (
                "ssh://git@github.com/org/repo",
                "ssh://[redacted]@github.com/org/repo",
            ),
            (
                "https://bob:pw@[::1]:8080/",
                "https://bob:[redacted]@[::1]:8080/",
            ),
            (
                "see \"https://bob:hunter2@example.test\" now",
                "see \"https://bob:[redacted]@example.test\" now",
            ),
        ] {
            assert_eq!(run(text, &[]), want, "{text}");
        }
        for text in [
            "https://example.test/path@x",
            "https://example.test/p?mail=a:b@c",
            "https://example.test#a:b@c",
            "https://[::1]:8080/",
            "https://bob:@example.test",
            "https://@example.test",
            "mailto:a@b",
            "git@github.com:org/repo",
            "a://b",
            "://",
            "x ://u:p@h",
        ] {
            assert_eq!(run(text, &[]), text, "{text}");
        }
        for end in [
            '/', '?', '#', '\\', '"', '\'', '<', '>', '`', ' ', '\t', '\r', '\n',
        ] {
            let text = format!("https://bob:pw{end}x@h.test");
            assert_eq!(run(&text, &[]), text, "{end:?} ends the authority");
        }
        // `bob:`, the password and `@h.test` make the authority.
        let at_most = "p".repeat(AUTHORITY_WINDOW - "bob:@h.test".len());
        assert_eq!(
            run(&format!("https://bob:{at_most}@h.test/"), &[]),
            "https://bob:[redacted]@h.test/"
        );
        let past = format!("https://bob:{at_most}p@h.test/");
        assert_eq!(run(&past, &[]), past);
    }

    #[test]
    fn x211_a_key_in_the_url_user_stays_blanked() {
        for (user, rest) in [
            (format!("ghp_{TAIL}"), ""),
            (format!("sk-{TAIL}"), ""),
            (format!("eyJ{TAIL}.{TAIL}.{TAIL}"), ""),
            (format!("who+glpat-{TAIL}"), "who+"),
        ] {
            let text = format!("https://{user}:x-oauth-basic@h.test/r");
            let want = format!("https://{rest}[redacted]:[redacted]@h.test/r");
            assert_eq!(run(&text, &[]), want, "{text}");
        }
    }

    #[test]
    fn x211_a_url_scan_stays_linear() {
        within_ten_seconds("a://".repeat(512 * 1024).as_bytes());
        within_ten_seconds("a://u:".repeat(350 * 1024).as_bytes());
        let mut long = b"a://".to_vec();
        long.extend(std::iter::repeat_n(b'u', 1024 * 1024));
        within_ten_seconds(&long);
    }
}
