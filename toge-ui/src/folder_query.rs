//! The search behind `--in-folder`: everything below one folder.
use std::path::{Component, Path, PathBuf};

/// A query for whatever is in `folder` or its subfolders. What is added to it can
/// narrow the search but not leave the folder. `roots` are the folders that are
/// indexed.
pub fn within(folder: &Path, roots: &[PathBuf]) -> Result<String, String> {
    let failed = |error| format!("Could not open {}: {error}", folder.display());
    // The index does not follow links, so it has no paths through one.
    let path = folder.canonicalize().map_err(failed)?;
    if !std::fs::metadata(&path).map_err(failed)?.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let path = as_indexed(path, roots);
    let path = path
        .to_str()
        .ok_or("The path of this folder is not valid UTF-8")?;
    under(path)
}

/// The indexed folders of `toged`.
pub fn roots() -> Vec<PathBuf> {
    let config = crate::settings::load_config(&crate::settings::config_path())
        .unwrap_or_else(|_| toge_core::config::Config::default_config());
    if config.roots.is_empty() {
        // Detected by the daemon.
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .into_iter()
            .collect();
    }
    config.roots
}

/// The real `path` as the index spells it. The paths below a root that is itself
/// behind a link, such as `/home` on some systems, begin with the root as configured.
fn as_indexed(path: PathBuf, roots: &[PathBuf]) -> PathBuf {
    if roots.iter().any(|root| path.starts_with(root)) {
        return path;
    }
    roots
        .iter()
        .filter(|root| {
            root.is_absolute() && !root.components().any(|part| part == Component::ParentDir)
        })
        .find_map(|root| {
            let real = root.canonicalize().ok()?;
            Some(root.join(path.strip_prefix(real).ok()?))
        })
        .unwrap_or(path)
}

/// [`within`] for a full path as the index spells it.
fn under(path: &str) -> Result<String, String> {
    // Quotes have no escape in a query: one in the path would end the quoted text and
    // turn the rest into filters.
    if path.contains('"') {
        return Err("Folders with a quotation mark in their path cannot be searched".into());
    }
    Ok(format!("under:\"{path}\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use toge_core::matcher::match_query;
    use toge_core::{Index, query::Query};

    #[test]
    fn any_folder_name_stays_one_filter() {
        for path in [
            "/",
            "/home/me/Doc",
            "/home/me/My Files",
            "/tmp/$(touch x); `id` & | > <",
            "/tmp/size:>1gb !ext:pdf",
            "/tmp/regex:^a$ 'x' \\ %f *?",
            "/tmp/tab\tline\nbreak",
            "/tmp/ünï/日本",
        ] {
            let text = under(path).unwrap();
            let expected = Query {
                raw: text.clone(),
                under: vec![path.into()],
                ..Query::default()
            };
            assert_eq!(Query::parse(&text), Ok(expected), "{path}");
        }
        assert!(under("/tmp/a\" ext:pdf \"").is_err());
    }

    /// The files in `index` that `--in-folder folder --query text` finds.
    fn found(index: &Index, folder: &Path, roots: &[PathBuf], text: &str) -> Vec<String> {
        let raw = format!("{} {text}", within(folder, roots).unwrap());
        let query = Query::parse(&raw).unwrap();
        match_query(index, &query)
            .into_iter()
            .filter_map(|id| index.get_path(id))
            .collect()
    }

    #[test]
    fn only_what_is_below_the_folder_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let docs = root.join("me/docs");
        std::fs::create_dir_all(docs.join("sub")).unwrap();
        // `alias/docs` is an ordinary folder behind a link further up.
        std::os::unix::fs::symlink(root.join("me"), root.join("alias")).unwrap();
        std::os::unix::fs::symlink(&docs, root.join("link")).unwrap();
        let docs_path = docs.to_str().unwrap();
        let child = format!("{docs_path}/report.pdf");
        let nested = format!("{docs_path}/sub/report.pdf");
        let outside = [
            format!("/backup{docs_path}/report.pdf"),
            format!("{}/me/Docs/report.pdf", root.display()),
            format!("{docs_path}2/report.pdf"),
        ];
        let mut index = Index::new();
        for path in [&child, &nested].into_iter().chain(&outside) {
            index.insert(path, false);
        }
        for folder in [
            "me/docs",
            "me/docs/",
            "me/docs/sub/..",
            "./me/docs",
            "alias/docs",
            "link",
        ] {
            let folder = root.join(folder);
            let all = [child.clone(), nested.clone()];
            assert_eq!(found(&index, &folder, &[], ""), all, "{folder:?}");
            assert_eq!(found(&index, &folder, &[], "report"), all, "{folder:?}");
            assert_eq!(found(&index, &folder, &[], "path:sub"), all[1..]);
            for escape in [
                "path:/backup",
                "case: path:Docs/",
                "under:/backup",
                "path:docs2 nopath:",
            ] {
                assert!(
                    found(&index, &folder, &[], escape).is_empty(),
                    "{folder:?} {escape}"
                );
            }
        }
    }

    #[test]
    fn folders_below_a_linked_root_are_spelled_like_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("var/home/me")).unwrap();
        std::os::unix::fs::symlink(root.join("var/home"), root.join("home")).unwrap();
        let (linked, real) = (root.join("home"), root.join("var/home"));
        let query = |folder: &Path, roots: &[PathBuf]| within(folder, roots).unwrap();
        let expected = |path: &Path| under(path.to_str().unwrap()).unwrap();
        let roots = ["relative".into(), root.join("var/../home"), linked.clone()];
        for folder in [linked.join("me"), real.join("me")] {
            assert_eq!(query(&folder, &roots), expected(&linked.join("me")));
            // Indexed by its real path too.
            let roots = [linked.clone(), real.clone()];
            assert_eq!(query(&folder, &roots), expected(&real.join("me")));
            assert_eq!(query(&folder, &[]), expected(&real.join("me")));
        }
        let parsed = Query::parse(&query(&linked, &roots)).unwrap();
        assert_eq!(parsed.under, [linked.to_str().unwrap()]);
        assert_eq!(query(&root, &roots), expected(&root));
    }

    #[test]
    fn files_and_missing_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(within(&file, &[]).unwrap_err().contains("is not a folder"));
        assert!(within(&dir.path().join("missing"), &[]).is_err());
    }
}
