//! The search behind `--in-folder`: everything below one folder.
use std::path::{Component, Path, PathBuf};

/// A query for whatever is in `folder` or its subfolders. Terms added to it look at
/// names only.
pub fn within(folder: &Path) -> Result<String, String> {
    let failed = |error| format!("Could not open {}: {error}", folder.display());
    let path = std::path::absolute(folder).map_err(failed)?;
    // Without a slash at the end, which would hide that it is a link.
    let mut path: PathBuf = path.components().collect();
    // The index holds real paths and does not follow links to folders.
    if path.is_symlink() || path.components().any(|part| part == Component::ParentDir) {
        path = path.canonicalize().map_err(failed)?;
    }
    if !std::fs::metadata(&path).map_err(failed)?.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let path = path
        .to_str()
        .ok_or("The path of this folder is not valid UTF-8")?;
    in_path(path)
}

/// [`within`] for a full path that is known to be a folder.
fn in_path(path: &str) -> Result<String, String> {
    // Quotes have no escape in a query: one in the path would end the quoted text and
    // turn the rest into filters.
    if path.contains('"') {
        return Err("Folders with a quotation mark in their path cannot be searched".into());
    }
    // The slash keeps /home/me/Doc from finding /home/me/Documents.
    let path = path.trim_end_matches('/');
    Ok(format!("path:\"{path}/\" nopath:"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use toge_core::query::Query;

    #[test]
    fn any_folder_name_stays_one_filter() {
        for path in [
            "/home/me/Doc",
            "/home/me/My Files",
            "/tmp/$(touch x); `id` & | > <",
            "/tmp/size:>1gb !ext:pdf",
            "/tmp/regex:^a$ 'x' \\ %f *?",
            "/tmp/tab\tline\nbreak",
            "/tmp/ünï/日本",
        ] {
            let text = in_path(path).unwrap();
            let query = Query::parse(&text).unwrap();
            assert_eq!(query.path_filter, Some(format!("{path}/")));
            let expected = Query {
                raw: text,
                path_filter: query.path_filter.clone(),
                ..Query::default()
            };
            assert_eq!(query, expected, "{path}");
        }
        assert_eq!(in_path("/").unwrap(), "path:\"/\" nopath:");
        assert!(in_path("/tmp/a\" ext:pdf \"").is_err());
    }

    #[test]
    fn terms_after_the_folder_match_names_only() {
        let query = Query::parse(&format!("{} report", in_path("/srv/a b").unwrap())).unwrap();
        assert!(!query.match_path);
        assert_eq!(query.path_filter.as_deref(), Some("/srv/a b/"));
        assert_eq!(query.terms.len(), 1);
    }

    #[test]
    fn links_and_parent_folders_are_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let real = root.join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, root.join("link")).unwrap();
        let expected = in_path(real.to_str().unwrap()).unwrap();
        for path in ["real", "real/", "link", "real/../real", "./real"] {
            assert_eq!(within(&root.join(path)).as_ref(), Ok(&expected), "{path}");
        }
    }

    #[test]
    fn files_and_missing_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(within(&file).unwrap_err().contains("is not a folder"));
        assert!(within(&dir.path().join("missing")).is_err());
    }
}
