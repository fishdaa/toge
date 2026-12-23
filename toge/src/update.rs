//! `toge update --check`: compare this version with the latest release.
//! Only reports; nothing is ever downloaded or changed.

use crate::json_string;
use std::io::{self, Write};
use std::process::Command;

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/fishdaa/toge/releases/latest";
const RELEASE_PAGE: &str = "https://github.com/fishdaa/toge/releases/tag/";
const TIMEOUT_SECONDS: &str = "5";

/// Whether the arguments after the program name ask for an update check, and if
/// so, whether as JSON. Without `--check`, or with anything else, `update` stays
/// a search.
pub(crate) fn requested(args: &[String]) -> Option<bool> {
    let (first, rest) = args.split_first()?;
    if first != "update" {
        return None;
    }
    let (mut check, mut json) = (false, false);
    for arg in rest {
        let flag = arg.strip_prefix('-')?;
        match flag.strip_prefix('-').unwrap_or(flag) {
            "check" => check = true,
            "json" | "jsonl" => json = true,
            _ => return None,
        }
    }
    check.then_some(json)
}

/// Check and print the outcome. Returns the exit code: 0 when the check
/// succeeded, whatever it found, and 1 when it did not.
pub(crate) fn run(json: bool) -> i32 {
    let current = env!("CARGO_PKG_VERSION");
    let result = fetch_latest().and_then(|response| Outcome::new(current, &response));
    let text = match &result {
        Ok(outcome) if json => outcome.render_json(),
        Ok(outcome) => outcome.render_text(),
        Err(error) if json => format!(
            "{{\"current\":{},\"latest\":null,\"update_available\":null,\"url\":null,\"error\":{}}}\n",
            json_string(current),
            json_string(error)
        ),
        Err(_) => String::new(),
    };
    if let Err(error) = &result {
        eprintln!("toge: update check failed: {error}");
    }
    // A closed pipe is the reader's choice; the exit code still counts.
    let _ = io::stdout().write_all(text.as_bytes());
    i32::from(result.is_err())
}

/// GitHub's description of the latest release, as JSON.
fn fetch_latest() -> Result<String, String> {
    let output = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--max-time", TIMEOUT_SECONDS])
        .args(["--user-agent", "toge"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .arg(LATEST_RELEASE_API)
        .output()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => "curl is not installed".to_string(),
            _ => format!("cannot run curl: {error}"),
        })?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        let message = message.trim();
        return Err(if message.is_empty() {
            format!("curl failed ({})", output.status)
        } else {
            message.to_string()
        });
    }
    String::from_utf8(output.stdout).map_err(|_| "unexpected response from GitHub".into())
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    current: String,
    latest: String,
    update_available: bool,
    url: String,
}

impl Outcome {
    fn new(current: &str, response: &str) -> Result<Self, String> {
        let tag = top_level_string(response, "tag_name")
            .map_err(|Malformed| "GitHub's response is incomplete or malformed")?
            .ok_or("GitHub's response names no release version")?;
        // Parsing also vouches for the characters of a tag printed below.
        let latest = Version::parse(tag)
            .ok_or_else(|| format!("unrecognized release version: {}", tag.escape_debug()))?;
        let installed =
            Version::parse(current).ok_or_else(|| format!("unrecognized version: {current}"))?;
        Ok(Self {
            current: current.to_string(),
            latest: tag.strip_prefix('v').unwrap_or(tag).to_string(),
            update_available: latest > installed,
            url: format!("{RELEASE_PAGE}{tag}"),
        })
    }

    fn render_text(&self) -> String {
        let Self {
            current,
            latest,
            url,
            ..
        } = self;
        if self.update_available {
            format!("Toge {latest} is available (you have {current}): {url}\n")
        } else {
            format!("Toge {current} is up to date (latest release: {latest})\n")
        }
    }

    fn render_json(&self) -> String {
        format!(
            "{{\"current\":{},\"latest\":{},\"update_available\":{},\"url\":{}}}\n",
            json_string(&self.current),
            json_string(&self.latest),
            self.update_available,
            json_string(&self.url)
        )
    }
}

/// A semantic version; the field order gives their precedence.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    numbers: [u64; 3],
    /// A release follows its own pre-releases.
    is_release: bool,
    pre_release: Vec<Identifier>,
}

/// Part of a pre-release suffix; numbers precede words.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    Number(u64),
    Word(String),
}

impl Version {
    /// Parse `1.2.3`, optionally with a leading `v`, a `-pre.1` suffix and
    /// `+build` metadata, which does not take part in comparisons.
    fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let is_suffix = |text: &str| {
            text.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        };
        let (text, build) = text.split_once('+').unwrap_or((text, "0"));
        let (core, suffix) = match text.split_once('-') {
            Some((core, suffix)) => (core, Some(suffix)),
            None => (text, None),
        };
        if !is_suffix(build) || !suffix.is_none_or(is_suffix) {
            return None;
        }
        let mut parts = core.split('.').map(|part| {
            // `u64` would also accept a leading `+`.
            let digits = part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        });
        let numbers = [parts.next()??, parts.next()??, parts.next()??];
        if parts.next().is_some() {
            return None;
        }
        let identifiers = suffix.into_iter().flat_map(|suffix| suffix.split('.'));
        Some(Self {
            numbers,
            is_release: suffix.is_none(),
            pre_release: identifiers
                .map(|part| match part.parse() {
                    Ok(number) => Identifier::Number(number),
                    Err(_) => Identifier::Word(part.to_string()),
                })
                .collect(),
        })
    }
}

/// Text that is not one complete JSON document.
#[derive(Debug, PartialEq, Eq)]
struct Malformed;

/// The value of string field `key` of a JSON object, ignoring nested objects and
/// text that merely looks like a field. Escapes are left as they are written.
/// The whole document is checked first, so a truncated one yields nothing.
fn top_level_string<'a>(json: &'a str, key: &str) -> Result<Option<&'a str>, Malformed> {
    let mut parser = JsonParser { rest: json };
    let mut found = None;
    parser.space();
    if parser.rest.starts_with('{') {
        parser.object(0, |name, value| {
            if name == key {
                found = value;
            }
        })?;
    } else {
        parser.value(0)?;
    }
    parser.space();
    if parser.rest.is_empty() {
        Ok(found)
    } else {
        Err(Malformed)
    }
}

/// Deeper nesting is refused rather than risking the stack.
const MAX_JSON_DEPTH: usize = 128;

/// Checks JSON syntax, keeping nothing but what is still to be read.
struct JsonParser<'a> {
    rest: &'a str,
}

impl<'a> JsonParser<'a> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    /// Skip `token` if it comes next.
    fn eat(&mut self, token: &str) -> bool {
        let rest = self.rest.strip_prefix(token);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn expect(&mut self, token: &str) -> Result<(), Malformed> {
        self.eat(token).then_some(()).ok_or(Malformed)
    }

    /// Read a value inside `depth` others, returning its text if it is a string.
    fn value(&mut self, depth: usize) -> Result<Option<&'a str>, Malformed> {
        match self.rest.bytes().next() {
            Some(b'"') => return self.string().map(Some),
            Some(b'{') => self.object(depth, |_, _| {})?,
            Some(b'[') => self.array(depth)?,
            Some(b'-' | b'0'..=b'9') => self.number()?,
            _ if self.eat("true") || self.eat("false") || self.eat("null") => {}
            _ => return Err(Malformed),
        }
        Ok(None)
    }

    /// Read an object, passing each member's name and, for strings, its value.
    fn object(
        &mut self,
        depth: usize,
        mut member: impl FnMut(&'a str, Option<&'a str>),
    ) -> Result<(), Malformed> {
        self.items(depth, "{", "}", |parser| {
            let name = parser.string()?;
            parser.space();
            parser.expect(":")?;
            parser.space();
            member(name, parser.value(depth + 1)?);
            Ok(())
        })
    }

    fn array(&mut self, depth: usize) -> Result<(), Malformed> {
        self.items(depth, "[", "]", |parser| parser.value(depth + 1).map(drop))
    }

    /// Read comma-separated items between `open` and `close`.
    fn items(
        &mut self,
        depth: usize,
        open: &str,
        close: &str,
        mut item: impl FnMut(&mut Self) -> Result<(), Malformed>,
    ) -> Result<(), Malformed> {
        if depth >= MAX_JSON_DEPTH {
            return Err(Malformed);
        }
        self.expect(open)?;
        self.space();
        if self.eat(close) {
            return Ok(());
        }
        loop {
            item(self)?;
            self.space();
            if self.eat(close) {
                return Ok(());
            }
            self.expect(",")?;
            self.space();
        }
    }

    fn string(&mut self) -> Result<&'a str, Malformed> {
        self.expect("\"")?;
        let text = self.rest;
        let mut bytes = text.bytes().enumerate();
        while let Some((at, byte)) = bytes.next() {
            match byte {
                b'"' => {
                    self.rest = &text[at + 1..];
                    return Ok(&text[..at]);
                }
                b'\\' => match bytes.next() {
                    Some((_, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')) => {}
                    Some((_, b'u')) => {
                        for _ in 0..4 {
                            if !bytes.next().is_some_and(|(_, b)| b.is_ascii_hexdigit()) {
                                return Err(Malformed);
                            }
                        }
                    }
                    _ => return Err(Malformed),
                },
                0..=0x1f => return Err(Malformed),
                _ => {}
            }
        }
        Err(Malformed)
    }

    fn number(&mut self) -> Result<(), Malformed> {
        self.eat("-");
        if !self.eat("0") {
            self.digits()?;
        }
        if self.eat(".") {
            self.digits()?;
        }
        if self.eat("e") || self.eat("E") {
            let _ = self.eat("+") || self.eat("-");
            self.digits()?;
        }
        Ok(())
    }

    /// Skip one or more digits.
    fn digits(&mut self) -> Result<(), Malformed> {
        let rest = self.rest.trim_start_matches(|c: char| c.is_ascii_digit());
        let any = rest.len() < self.rest.len();
        self.rest = rest;
        any.then_some(()).ok_or(Malformed)
    }
}

#[cfg(test)]
mod tests;
