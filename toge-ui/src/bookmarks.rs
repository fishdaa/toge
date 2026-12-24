//! Named searches in `toge/bookmarks.toml`, as an array of `[[bookmark]]`
//! tables with string `name` and `query` keys.
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 60;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bookmark {
    pub name: String,
    pub query: String,
}

pub fn path() -> PathBuf {
    crate::preferences::path().with_file_name("bookmarks.toml")
}

/// A one-line TOML string, optionally followed by a comment.
fn parse_string(value: &str) -> Option<String> {
    let (text, rest) = if let Some(literal) = value.strip_prefix('\'') {
        let (text, rest) = literal.split_once('\'')?;
        (text.to_string(), rest)
    } else {
        // JSON strings are the subset of TOML basic strings that `save` writes.
        let mut stream = serde_json::Deserializer::from_str(value).into_iter::<String>();
        let text = stream.next()?.ok()?;
        (text, &value[stream.byte_offset()..])
    };
    let rest = rest.trim_start();
    (rest.is_empty() || rest.starts_with('#')).then_some(text)
}

fn parse(text: &str) -> Result<Vec<Bookmark>, String> {
    let mut bookmarks: Vec<Bookmark> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Saving rewrites the file, so anything not understood must stop here
        // rather than be silently dropped.
        let error = || format!("bookmarks.toml line {} is not a bookmark", index + 1);
        if line == "[[bookmark]]" {
            bookmarks.push(Bookmark::default());
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(error)?;
        let value = parse_string(value.trim()).ok_or_else(error)?;
        let bookmark = bookmarks.last_mut().ok_or_else(error)?;
        match key.trim() {
            "name" => bookmark.name = value,
            "query" => bookmark.query = value,
            _ => return Err(error()),
        }
    }
    Ok(bookmarks)
}

pub fn load(path: &Path) -> Result<Vec<Bookmark>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("Could not read bookmarks: {error}")),
    }
}

fn save(path: &Path, bookmarks: &[Bookmark]) -> Result<(), String> {
    let mut text = String::new();
    for bookmark in bookmarks {
        let quote = |value: &str| serde_json::Value::from(value).to_string();
        let _ = writeln!(
            text,
            "[[bookmark]]\nname = {}\nquery = {}\n",
            quote(&bookmark.name),
            quote(&bookmark.query)
        );
    }
    crate::settings::write_atomic(path, &text)
        .map_err(|error| format!("Could not save bookmarks: {error}"))
}

/// Save `query` as `name`, or as itself without a name. A bookmark of the same
/// name is updated in place.
pub fn add(path: &Path, name: &str, query: &str) -> Result<Vec<Bookmark>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("Type a search before saving a bookmark".into());
    }
    toge_core::query::Query::parse(query)
        .map_err(|error| format!("This search cannot be saved: {error}"))?;
    let mut bookmarks = load(path)?;
    let explicit = !name.trim().is_empty();
    let base: String = if explicit {
        name.trim().chars().take(MAX_NAME).collect()
    } else {
        query.chars().take(MAX_NAME).collect()
    };
    let final_name = if explicit {
        base
    } else if let Some(existing) = bookmarks.iter().find(|b| b.query == query) {
        existing.name.clone()
    } else {
        let mut candidate = base.clone();
        let mut n = 2usize;
        while bookmarks
            .iter()
            .any(|existing| existing.name.to_lowercase() == candidate.to_lowercase())
        {
            let suffix = format!(" ({n})");
            let keep = MAX_NAME.saturating_sub(suffix.chars().count());
            let prefix: String = base.chars().take(keep).collect();
            candidate = format!("{prefix}{suffix}");
            n += 1;
        }
        candidate
    };
    let bookmark = Bookmark {
        query: query.to_string(),
        name: final_name,
    };
    match bookmarks
        .iter_mut()
        .find(|existing| existing.name.to_lowercase() == bookmark.name.to_lowercase())
    {
        Some(existing) => *existing = bookmark,
        None => bookmarks.push(bookmark),
    }
    save(path, &bookmarks)?;
    Ok(bookmarks)
}

pub fn remove(path: &Path, name: &str) -> Result<Vec<Bookmark>, String> {
    let mut bookmarks = load(path)?;
    bookmarks.retain(|bookmark| bookmark.name != name);
    save(path, &bookmarks)?;
    Ok(bookmarks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toge/bookmarks.toml");
        (dir, path)
    }
    fn names(bookmarks: &[Bookmark]) -> Vec<&str> {
        bookmarks.iter().map(|b| b.name.as_str()).collect()
    }

    #[test]
    fn bookmarks_round_trip_with_quotes_backslashes_and_unicode() {
        let (_dir, path) = store();
        assert!(load(&path).unwrap().is_empty());
        let query = r#"regex: "^a b\.pdf$" été # not a comment"#;
        let saved = add(&path, " My \"PDFs\" ", query).unwrap();
        assert_eq!(saved, load(&path).unwrap());
        assert_eq!(saved[0].name, "My \"PDFs\"");
        assert_eq!(saved[0].query, query);
    }

    #[test]
    fn same_name_updates_in_place_and_removal_keeps_the_rest() {
        let (_dir, path) = store();
        add(&path, "One", "ext:pdf").unwrap();
        add(&path, "Two", "pic:").unwrap();
        let bookmarks = add(&path, "one", "ext:doc").unwrap();
        assert_eq!(names(&bookmarks), ["one", "Two"]);
        assert_eq!(bookmarks[0].query, "ext:doc");
        assert_eq!(names(&remove(&path, "one").unwrap()), ["Two"]);
        assert_eq!(names(&remove(&path, "missing").unwrap()), ["Two"]);
        assert_eq!(names(&load(&path).unwrap()), ["Two"]);
    }

    #[test]
    fn unnamed_bookmarks_use_the_query_and_unusable_ones_are_refused() {
        let (_dir, path) = store();
        assert_eq!(names(&add(&path, "  ", " ext:pdf ").unwrap()), ["ext:pdf"]);
        assert!(add(&path, "Empty", "  ").is_err());
        assert!(add(&path, "Broken", "report \"open").is_err());
        let long = add(&path, &"é".repeat(200), "a").unwrap();
        assert_eq!(long[1].name.chars().count(), MAX_NAME);
        assert_eq!(load(&path).unwrap().len(), 2);
    }

    #[test]
    fn hand_edited_files_load_and_malformed_ones_are_never_overwritten() {
        let (_dir, path) = store();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# mine\n\n[[bookmark]]\nquery='regex: \\d+' # digits\nname = \"Digits\"\n",
        )
        .unwrap();
        assert_eq!(
            load(&path).unwrap(),
            [Bookmark {
                name: "Digits".into(),
                query: "regex: \\d+".into()
            }]
        );
        for bad in [
            "name = \"orphan\"",
            "[[bookmark]]\nname = unquoted",
            "[[bookmark]]\nname = \"a\" trailing",
            "[[bookmark]]\ncolor = \"red\"",
            "nonsense",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(load(&path).is_err(), "{bad}");
            assert!(add(&path, "New", "ext:pdf").is_err(), "{bad}");
            assert!(remove(&path, "a").is_err(), "{bad}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }

    #[test]
    fn long_unnamed_bookmarks_with_same_prefix_do_not_overwrite_each_other() {
        let (_dir, path) = store();
        let prefix = "a".repeat(MAX_NAME);
        let q1 = format!("{prefix}_one");
        let q2 = format!("{prefix}_two");
        add(&path, "", &q1).unwrap();
        let all = add(&path, "", &q2).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].query, q1);
        assert_eq!(all[1].query, q2);
        assert_ne!(all[0].name, all[1].name);
    }
}
