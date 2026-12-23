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

/// The value of string field `key` of a JSON object, ignoring nested objects and
/// text that merely looks like a field. Escapes are left as they are written.
fn top_level_string<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let mut depth = 0usize;
    let mut previous = None;
    let mut rest = json;
    while let Some(at) = rest.find(['"', '{', '}', '[', ']', ',']) {
        let token = rest.as_bytes()[at];
        let between = rest[..at].trim();
        rest = &rest[at + 1..];
        match token {
            b'"' => {
                let end = string_end(rest)?;
                let text = &rest[..end];
                rest = &rest[end + 1..];
                if depth == 1 && between == ":" && previous == Some(key) {
                    return Some(text);
                }
                // Only a string that starts a member can be its key.
                previous = between.is_empty().then_some(text);
            }
            b'{' | b'[' => {
                depth += 1;
                previous = None;
            }
            b',' => previous = None,
            _ => {
                depth = depth.checked_sub(1)?;
                previous = None;
            }
        }
    }
    None
}

/// Where the closing quote of a JSON string is.
fn string_end(text: &str) -> Option<usize> {
    let mut escaped = false;
    text.bytes().position(|byte| {
        let end = byte == b'"' && !escaped;
        escaped = byte == b'\\' && !escaped;
        end
    })
}

#[cfg(test)]
mod tests;
