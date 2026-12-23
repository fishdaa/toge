//! Configuration loading and representation.

use std::env;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each field mirrors a distinct, independently-set config file option; grouping them \
              into flags would be a public API break for little benefit"
)]
pub struct Config {
    pub roots: Vec<PathBuf>,
    pub exclude_hidden: bool,
    pub exclude_patterns: Vec<String>,
    pub exclude_folders: Vec<String>,
    pub include_only: Vec<String>,
    pub index_size: bool,
    pub index_date_modified: bool,
    pub index_date_created: bool,
    pub index_date_accessed: bool,
    pub index_permissions: bool,
    /// Give directories the total size of the files below them (`folder_sizes`).
    pub index_folder_sizes: bool,
    pub fast_sort_extension: bool,
    pub fast_sort_path: bool,
    pub whole_filename_wildcards: bool,
    pub operator_precedence: OperatorOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorOrder {
    OrAnd,
    AndOr,
}

impl Config {
    /// Whether file sizes are indexed (directly or via opt-in folder sizes).
    pub const fn sizes_indexed(&self) -> bool {
        self.index_size || self.index_folder_sizes
    }

    pub fn default_config() -> Self {
        Self {
            roots: default_roots(),
            exclude_hidden: false,
            exclude_patterns: Vec::new(),
            exclude_folders: Vec::new(),
            include_only: Vec::new(),
            index_size: true,
            index_date_modified: false,
            index_date_created: false,
            index_date_accessed: false,
            index_permissions: false,
            index_folder_sizes: false,
            fast_sort_extension: false,
            fast_sort_path: false,
            whole_filename_wildcards: true,
            operator_precedence: OperatorOrder::OrAnd,
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default_config());
        }
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Result<Self, String> {
        let mut cfg = Self::default_config();
        let mut section = String::new();

        for (line_no, raw) in text.lines().enumerate() {
            let line = strip_toml_comment(raw).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].to_string();
                continue;
            }

            if is_legacy_keyboard_section(&section) {
                continue;
            }

            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("expected key=value at line {}", line_no + 1))?;
            let key = key.trim();
            let value = value.trim();

            match section.as_str() {
                "index" => match key {
                    "size" => cfg.index_size = parse_bool(value)?,
                    "date_modified" => cfg.index_date_modified = parse_bool(value)?,
                    "date_created" => cfg.index_date_created = parse_bool(value)?,
                    "date_accessed" => cfg.index_date_accessed = parse_bool(value)?,
                    "permissions" => cfg.index_permissions = parse_bool(value)?,
                    "folder_sizes" | "index_folder_sizes" => {
                        cfg.index_folder_sizes = parse_bool(value)?;
                    }
                    "fast_extension" => cfg.fast_sort_extension = parse_bool(value)?,
                    "whole_filename_wildcards" => cfg.whole_filename_wildcards = parse_bool(value)?,
                    "operator_precedence" => {
                        cfg.operator_precedence = match value {
                            "or_and" => OperatorOrder::OrAnd,
                            "and_or" => OperatorOrder::AndOr,
                            _ => return Err(format!("unknown precedence: {value}")),
                        }
                    }
                    _ => {}
                },
                "roots" => match key {
                    "auto_detect" => {
                        if !parse_bool(value)? {
                            cfg.roots.clear();
                        }
                    }
                    "include" => {
                        cfg.roots = parse_string_array(value)?
                            .into_iter()
                            .map(PathBuf::from)
                            .collect();
                    }
                    _ => {}
                },
                "exclude" => match key {
                    "hidden_files" => cfg.exclude_hidden = parse_bool(value)?,
                    "patterns" => cfg.exclude_patterns = parse_string_array(value)?,
                    "folders" => cfg.exclude_folders = parse_string_array(value)?,
                    "include_only" => cfg.include_only = parse_string_array(value)?,
                    _ => {}
                },
                _ => {}
            }
        }

        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }

        std::fs::write(path, self.to_toml()).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        format!(
            "[index]\nsize = {size}\ndate_modified = {date_modified}\ndate_created = {date_created}\ndate_accessed = {date_accessed}\npermissions = {permissions}\nfolder_sizes = {folder_sizes}\nfast_extension = {fast_extension}\nwhole_filename_wildcards = {whole_filename_wildcards}\noperator_precedence = {operator_precedence}\n\n[roots]\nauto_detect = {auto_detect}\ninclude = {roots}\n\n[exclude]\nhidden_files = {exclude_hidden}\npatterns = {exclude_patterns}\nfolders = {exclude_folders}\ninclude_only = {include_only}\n",
            size = self.index_size,
            date_modified = self.index_date_modified,
            date_created = self.index_date_created,
            date_accessed = self.index_date_accessed,
            permissions = self.index_permissions,
            folder_sizes = self.index_folder_sizes,
            fast_extension = self.fast_sort_extension,
            whole_filename_wildcards = self.whole_filename_wildcards,
            operator_precedence = match self.operator_precedence {
                OperatorOrder::OrAnd => "or_and",
                OperatorOrder::AndOr => "and_or",
            },
            auto_detect = self.roots.is_empty(),
            roots = format_string_array(
                &self
                    .roots
                    .iter()
                    .map(|path| path.to_string_lossy().to_string())
                    .collect::<Vec<_>>()
            ),
            exclude_hidden = self.exclude_hidden,
            exclude_patterns = format_string_array(&self.exclude_patterns),
            exclude_folders = format_string_array(&self.exclude_folders),
            include_only = format_string_array(&self.include_only),
        )
    }
}

fn default_roots() -> Vec<PathBuf> {
    default_home_dir().into_iter().collect()
}

fn default_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(PathBuf::from))
}

/// Older versions wrote `[keyboard]` and `[keyboard.shortcuts]` sections that nothing reads any
/// more. Their contents are skipped unparsed so existing config files keep loading.
fn is_legacy_keyboard_section(section: &str) -> bool {
    let section = section.trim();
    section == "keyboard" || section.starts_with("keyboard.")
}

fn parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("expected true/false, got: {s}")),
    }
}

fn strip_toml_comment(raw: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '#' {
            return &raw[..idx];
        }
    }
    raw
}

fn unescape_toml_string(inner: &str) -> Result<String, String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => return Err("unterminated escape in string".to_string()),
        }
    }
    Ok(out)
}

fn parse_string_array(s: &str) -> Result<Vec<String>, String> {
    let s = s.trim();
    if !s.starts_with('[') || !s.ends_with(']') {
        return Err(format!("expected array, got: {s}"));
    }
    let inner = &s[1..s.len() - 1];
    let mut out = Vec::new();
    let mut chars = inner.char_indices().peekable();
    while let Some(&(start, ch)) = chars.peek() {
        if ch.is_whitespace() || ch == ',' {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let content_start = start + 1;
            let mut escaped = false;
            let mut content_end = None;
            for (idx, c) in chars.by_ref() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    content_end = Some(idx);
                    break;
                }
            }
            let end = content_end.ok_or_else(|| format!("unterminated string in array: {s}"))?;
            out.push(unescape_toml_string(&inner[content_start..end])?);
        } else {
            let mut end = inner.len();
            while let Some(&(idx, c)) = chars.peek() {
                if c == ',' {
                    end = idx;
                    break;
                }
                chars.next();
            }
            let item = inner[start..end].trim();
            if !item.is_empty() {
                out.push(item.to_string());
            }
        }
    }
    Ok(out)
}

fn format_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

fn format_string_array(values: &[String]) -> String {
    let items = values
        .iter()
        .map(|value| format_string(value))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{items}]")
}

#[cfg(test)]
mod tests;
