use super::{AtomicU64, Command, Duration, Kind, Ordering, Path, ScratchDir, fs, kind, run_stdout};
use std::sync::OnceLock;
use toge_core::matcher::ContentMatcher;
use toge_core::query::Query;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_COLUMNS: usize = 1_024;

#[derive(Clone)]
pub(super) struct TextPreview {
    pub lines: Vec<Line>,
    pub source: String,
    pub font: String,
    pub columns: i32,
    pub label: String,
    pub wrap: bool,
}

#[derive(Clone)]
pub(super) struct Line {
    pub number: i32,
    pub text: String,
    pub tokens: Vec<crate::PreviewToken>,
}

impl TextPreview {
    pub(super) fn memory(&self) -> usize {
        self.source.len()
            + self
                .lines
                .iter()
                .map(|line| {
                    size_of::<Line>()
                        + line.text.len()
                        + line
                            .tokens
                            .iter()
                            .map(|token| size_of::<crate::PreviewToken>() + token.text.len())
                            .sum::<usize>()
                })
                .sum::<usize>()
    }
}

pub(super) fn model(lines: Vec<Line>) -> slint::ModelRc<crate::PreviewLine> {
    slint::ModelRc::new(slint::VecModel::from(
        lines
            .into_iter()
            .map(|line| crate::PreviewLine {
                number: line.number,
                text: line.text.into(),
                tokens: slint::ModelRc::new(slint::VecModel::from(line.tokens)),
            })
            .collect::<Vec<_>>(),
    ))
}

/// Last line of a text that was cut short, added by the loaders.
const LIMIT_NOTE: &str = "\n... Preview limited to the first 64 KiB";

/// Number of the first line holding any of the `content:` texts of the query
/// `raw`, compared as the daemon compares them.
pub(super) fn first_match(source: &str, raw: &str) -> Option<usize> {
    let query = crate::filters::parse(raw)
        .ok()
        .filter(Query::filters_content)?;
    let matchers: Vec<_> = query
        .content
        .iter()
        .map(|text| {
            ContentMatcher::new(&Query {
                content: vec![text.clone()],
                match_case: query.match_case,
                ..Query::default()
            })
        })
        .collect();
    source
        .strip_suffix(LIMIT_NOTE)
        .unwrap_or(source)
        .split('\n')
        .position(|line| {
            matchers
                .iter()
                .any(|matcher| matcher.matches(line.as_bytes()))
        })
        .map(|index| index + 1)
}

/// The desktop's monospace font. The first call asks Fontconfig.
pub fn font_family() -> &'static str {
    static FAMILY: OnceLock<String> = OnceLock::new();
    FAMILY.get_or_init(|| {
        let find = || {
            let scratch = ScratchDir::new().ok()?;
            let output = scratch.join("font-family");
            let mut command = Command::new("fc-match");
            command.args(["--format", "%{family}", "monospace"]);
            // The font is shared by all previews; finish this short, bounded lookup
            // even if the first file selection changes while Fontconfig initializes.
            run_stdout(
                command,
                &output,
                4096,
                Duration::from_secs(1),
                0,
                &AtomicU64::new(0),
                "Fontconfig unavailable",
                "Cannot resolve monospace font",
            )
            .ok()?;
            let font = fs::read_to_string(output)
                .ok()?
                .split(',')
                .next()?
                .trim()
                .to_owned();
            (!font.is_empty()).then_some(font)
        };
        find().unwrap_or_else(|| "DejaVu Sans Mono".into())
    })
}

/// Relative luminance as WCAG defines it.
fn luminance(color: slint::Color) -> f32 {
    let linear = |channel: u8| {
        let value = f32::from(channel) / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.red()) + 0.7152 * linear(color.green()) + 0.0722 * linear(color.blue())
}

/// Contrast ratio with `Theme.surface`, which the preview's text is drawn on.
/// The text color tells which theme is in use.
fn contrast(color: slint::Color, foreground: slint::Color) -> f32 {
    let surface = if luminance(foreground) > 0.5 {
        slint::Color::from_rgb_u8(0x1f, 0x22, 0x29)
    } else {
        slint::Color::from_rgb_u8(0xff, 0xff, 0xff)
    };
    let (one, other) = (luminance(color), luminance(surface));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// The highlighter's color, moved towards the text color until it reaches the
/// WCAG AA contrast of 4.5:1. Its comments are too faint otherwise.
fn readable(color: slint::Color, foreground: slint::Color) -> slint::Color {
    (0_u8..=10)
        .map(|step| foreground.mix(&color, f32::from(step) / 10.0))
        .find(|mixed| contrast(*mixed, foreground) >= 4.5)
        .unwrap_or(foreground)
}

fn color_codes(sequence: &str, current: &mut slint::Color, foreground: slint::Color) {
    let codes = sequence
        .split(';')
        .filter_map(|code| code.parse::<u8>().ok())
        .collect::<Vec<_>>();
    match codes.as_slice() {
        [38, 2, red, green, blue] => {
            *current = readable(slint::Color::from_rgb_u8(*red, *green, *blue), foreground);
        }
        [] | [0 | 39] => *current = foreground,
        _ => {}
    }
}

fn tokens(line: &str, foreground: slint::Color) -> Vec<crate::PreviewToken> {
    let mut color = foreground;
    let mut rest = line;
    let mut column = 0;
    let mut result = Vec::new();
    while !rest.is_empty() {
        let end = rest.find('\u{1b}').unwrap_or(rest.len());
        let value = &rest[..end];
        if !value.is_empty() {
            result.push(crate::PreviewToken {
                text: value.into(),
                column,
                color,
            });
            column += i32::try_from(value.width()).unwrap_or(0);
        }
        rest = &rest[end..];
        if let Some(sequence) = rest.strip_prefix("\u{1b}[")
            && let Some(end) = sequence.find('m')
        {
            color_codes(&sequence[..end], &mut color, foreground);
            rest = &sequence[end + 1..];
            continue;
        }
        if !rest.is_empty() {
            rest = &rest[1..];
        }
    }
    result
}

pub(super) fn prepare(
    contents: &str,
    path: &Path,
    dark: bool,
    request: u64,
    serial: &AtomicU64,
) -> TextPreview {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let code = !matches!(
        ext.as_str(),
        "txt"
            | "text"
            | "md"
            | "markdown"
            | "log"
            | "csv"
            | "tsv"
            | "doc"
            | "docx"
            | "odt"
            | "rtf"
            | "xlsx"
            | "ods"
    ) && kind(path.to_str().unwrap_or("")) == Kind::Text;
    let foreground = if dark {
        slint::Color::from_rgb_u8(220, 223, 228)
    } else {
        slint::Color::from_rgb_u8(40, 44, 52)
    };
    let mut display_lines = Vec::new();
    let mut columns = 0;
    let mut clipped = false;
    for source in contents.split('\n') {
        let source = source.strip_suffix('\r').unwrap_or(source);
        let mut display = String::new();
        let mut count = 0;
        for ch in source.chars() {
            let width = if ch == '\t' {
                4 - count % 4
            } else {
                ch.width().unwrap_or(1)
            };
            if count + width > MAX_COLUMNS {
                clipped = true;
                display.push_str(" … [line truncated]");
                break;
            }
            if ch == '\t' {
                display.push_str(&" ".repeat(width));
            } else if ch.is_control() {
                display.push('�');
            } else {
                display.push(ch);
            }
            count += width;
        }
        columns = columns.max(display.width());
        display_lines.push(display);
    }
    let plain = display_lines.join("\n");
    let colored = code
        .then(|| highlight(&plain, path, dark, request, serial))
        .flatten();
    let highlighted = colored
        .as_deref()
        .map(|value| value.lines().collect::<Vec<_>>());
    let lines = display_lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let mut spans = highlighted
                .as_ref()
                .and_then(|lines| lines.get(index))
                .map(|value| tokens(value, foreground))
                .unwrap_or_default();
            // Never let tool decorations or an unexpected escape alter the source.
            if spans
                .iter()
                .map(|span| span.text.as_str())
                .collect::<String>()
                != *line
            {
                spans = vec![crate::PreviewToken {
                    text: line.clone().into(),
                    column: 0,
                    color: foreground,
                }];
            }
            Line {
                number: i32::try_from(index + 1).unwrap_or(i32::MAX),
                text: line.clone(),
                tokens: spans,
            }
        })
        .collect::<Vec<_>>();
    let label = format!(
        "{} · {} lines{}",
        if code {
            if colored.is_some() {
                "Code"
            } else {
                "Code (plain)"
            }
        } else {
            "Text"
        },
        lines.len(),
        if clipped {
            " · long lines truncated"
        } else {
            ""
        }
    );
    TextPreview {
        lines,
        source: contents.to_owned(),
        font: font_family().to_owned(),
        columns: i32::try_from(columns).unwrap_or(i32::MAX),
        label,
        wrap: !code && !matches!(ext.as_str(), "csv" | "tsv" | "xlsx" | "ods"),
    }
}

fn highlight(
    contents: &str,
    path: &Path,
    dark: bool,
    request: u64,
    serial: &AtomicU64,
) -> Option<String> {
    let scratch = ScratchDir::new().ok()?;
    let source = scratch.join("source");
    fs::write(&source, contents).ok()?;
    let output = scratch.join("highlighted");
    for executable in ["bat", "batcat"] {
        let mut command = Command::new(executable);
        command
            .args([
                "--no-config",
                "--color=always",
                "--style=plain",
                "--paging=never",
                "--wrap=never",
                "--theme",
            ])
            .arg(if dark { "OneHalfDark" } else { "OneHalfLight" })
            .arg("--file-name")
            .arg(path)
            .arg(&source)
            .env("COLORTERM", "truecolor")
            .env("TERM", "xterm-256color");
        if run_stdout(
            command,
            &output,
            1024 * 1024,
            Duration::from_secs(2),
            request,
            serial,
            "bat unavailable",
            "Cannot highlight code",
        )
        .is_ok()
        {
            return fs::read_to_string(output).ok();
        }
        if serial.load(Ordering::Acquire) != request {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::tools;
    #[test]
    fn code_preserves_lines_indent_and_uses_syntax_colors() {
        let preview = prepare(
            "fn main() {\n\tlet message = \"<&>\";\n}\n",
            Path::new("main.rs"),
            false,
            1,
            &AtomicU64::new(1),
        );
        assert!(!preview.wrap);
        assert_eq!(preview.lines.len(), 4);
        assert_eq!(preview.lines[1].text.as_str(), "    let message = \"<&>\";");
        let tokens = &preview.lines[1].tokens;
        assert_eq!(
            tokens
                .iter()
                .map(|token| token.text.as_str())
                .collect::<String>(),
            preview.lines[1].text.as_str()
        );
        if tools::available(std::ffi::OsStr::new("bat"))
            || tools::available(std::ffi::OsStr::new("batcat"))
        {
            assert!(tokens.iter().any(|token| token.color != tokens[0].color));
        }
    }
    #[test]
    fn content_queries_find_their_first_line() {
        let text = "Intro\nfn main() {}\r\n// TODO: tidy\n// todo later\nÉté";
        assert_eq!(first_match(text, "content:todo"), Some(3));
        assert_eq!(first_match(text, "case: content:todo"), Some(4));
        assert_eq!(first_match(text, "ext:rs content:\"main() {\""), Some(2));
        assert_eq!(first_match(text, "content:éTÉ"), Some(5));
        // The first line with any of several texts.
        assert_eq!(first_match(text, "content:todo content:intro"), Some(1));
        for raw in ["", "todo", "content:absent", "content:", "content:\"un"] {
            assert_eq!(first_match(text, raw), None, "{raw}");
        }
        // The note about a cut text is not part of the file.
        let cut = format!("one\n{LIMIT_NOTE}");
        assert_eq!(first_match(&cut, "content:preview"), None);
        assert_eq!(first_match(&cut, "content:one"), Some(1));
    }
    #[test]
    fn plain_text_wraps_and_long_lines_are_bounded() {
        let preview = prepare(
            &format!("a\n\n{}", "é".repeat(10_000)),
            Path::new("notes.txt"),
            true,
            1,
            &AtomicU64::new(1),
        );
        assert!(preview.wrap);
        assert_eq!(preview.lines.len(), 3);
        assert_eq!(preview.lines[1].text.as_str(), "");
        assert!(preview.columns < 1_100);
        assert!(preview.label.contains("truncated"));
    }
    #[test]
    fn ansi_colors_and_wide_characters_preserve_columns() {
        let spans = tokens(
            "a\x1b[38;2;1;2;3m界\x1b[0m<&>",
            slint::Color::from_rgb_u8(0, 0, 0),
        );
        assert_eq!(spans[1].column, 1);
        assert_eq!(spans[2].column, 3);
        assert_eq!(spans[1].color, slint::Color::from_rgb_u8(1, 2, 3));
    }
    #[test]
    fn faint_syntax_colors_become_readable_and_others_stay() {
        let rgb = slint::Color::from_rgb_u8;
        let (on_dark, on_light) = (rgb(0xe6, 0xeb, 0xf1), rgb(0x1c, 0x21, 0x28));
        // The comments of OneHalfDark and OneHalfLight.
        for (faint, text) in [
            (rgb(0x5c, 0x63, 0x70), on_dark),
            (rgb(0xa0, 0xa1, 0xa7), on_light),
        ] {
            assert!(contrast(faint, text) < 4.5);
            let fixed = readable(faint, text);
            assert!(contrast(fixed, text) >= 4.5);
            assert_ne!(fixed, text);
        }
        let purple = rgb(0xc6, 0x78, 0xdd);
        assert_eq!(readable(purple, on_dark), purple);
    }
}
