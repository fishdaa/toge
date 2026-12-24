use super::*;
use std::fmt::Write as _;

fn sample_index() -> Index {
    let mut idx = Index::new();
    idx.insert("/home/alice/docs/foo.txt", false);
    idx.insert("/home/alice/docs/bar.rs", false);
    idx.insert("/home/alice/docs/dir1", true);
    idx.insert("/home/bob/music/song.mp3", false);
    idx.insert("/home/bob/music/README", false);
    idx
}

#[test]
fn test_insert_assigns_sequential_ids() {
    let mut idx = Index::new();
    assert_eq!(idx.insert("/a.txt", false), Some(0));
    assert_eq!(idx.insert("/b.rs", false), Some(1));
    assert_eq!(idx.insert("/dir", true), Some(2));
}

#[test]
fn test_metadata_changes_bump_only_the_metadata_revision() {
    let mut idx = Index::new();
    idx.insert_with_metadata("/a/log.txt", false, 1, 10, 10, 10);
    let (revision, metadata) = (idx.revision(), idx.metadata_revision());
    idx.insert_with_metadata("/a/log.txt", false, 2, 11, 10, 10);
    assert_eq!(idx.revision(), revision);
    assert_eq!(idx.metadata_revision(), metadata + 1);
    // Unchanged metadata bumps neither.
    idx.insert_with_metadata("/a/log.txt", false, 2, 11, 10, 10);
    assert_eq!(idx.metadata_revision(), metadata + 1);
    idx.insert("/a/new.txt", false);
    assert_eq!(idx.revision(), revision + 1);
}

#[test]
fn test_count() {
    let idx = sample_index();
    assert_eq!(idx.count(), 5);
}

#[test]
fn test_get_path() {
    let idx = sample_index();
    assert_eq!(idx.get_path(0).as_deref(), Some("/home/alice/docs/foo.txt"));
    assert_eq!(idx.get_path(4).as_deref(), Some("/home/bob/music/README"));
    assert_eq!(idx.get_path(99).as_deref(), None);
}

#[test]
fn test_search_substring_case_insensitive() {
    let idx = sample_index();
    let mut ids = idx.search_substring("foo");
    ids.sort_unstable();
    assert_eq!(ids, vec![0]);

    let mut ids = idx.search_substring("TXT");
    ids.sort_unstable();
    assert_eq!(ids, vec![0]);
}

#[test]
fn test_search_substring_matches_filename_only_by_default() {
    let idx = sample_index();
    // "docs" appears in parent path but not in filename.
    let ids = idx.search_substring("docs");
    assert!(ids.is_empty(), "default search should match filename only");
}

#[test]
fn test_search_substring_multiple_matches() {
    let idx = sample_index();
    let mut ids = idx.search_substring("o");
    ids.sort_unstable();
    // foo.txt and song.mp3 contain 'o' in their filenames; README does not.
    assert_eq!(ids, vec![0, 3]);
}

#[test]
fn test_search_prefix() {
    let idx = sample_index();
    let mut ids = idx.search_prefix("foo");
    ids.sort_unstable();
    assert_eq!(ids, vec![0]);

    let mut ids = idx.search_prefix("bar");
    ids.sort_unstable();
    assert_eq!(ids, vec![1]);
}

#[test]
fn test_search_prefix_empty_matches_all_entries() {
    let idx = sample_index();
    let mut ids = idx.search_prefix("");
    ids.sort_unstable();
    assert_eq!(ids, vec![0, 1, 2, 3, 4]);
}

#[test]
fn test_search_substring_dedups_repeated_trigram_matches() {
    let mut idx = Index::new();
    idx.insert("/tmp/aaaa.txt", false);
    assert_eq!(idx.search_substring("aaa"), vec![0]);
}

#[test]
fn test_search_substring_stops_when_a_required_trigram_is_absent() {
    let mut idx = Index::new();
    idx.insert("/tmp/common-prefix-document.txt", false);

    assert!(idx.search_substring("common-never-present").is_empty());
}

#[test]
fn test_search_substring_case_insensitive_unicode() {
    let mut idx = Index::new();
    idx.insert("/tmp/Äpfel.txt", false);
    assert_eq!(idx.search_substring("äpf"), vec![0]);
}

#[test]
fn test_remove_entry() {
    let mut idx = sample_index();
    assert!(idx.remove("/home/alice/docs/foo.txt"));
    assert_eq!(idx.count(), 4);
    assert!(idx.search_substring("foo").is_empty());
    assert!(!idx.remove("/does/not/exist"));
}

#[test]
fn test_remove_swapped_entry_remains_searchable() {
    let mut idx = Index::new();
    idx.insert("/tmp/alpha.log", false);
    idx.insert("/tmp/bravo.log", false);
    idx.insert("/tmp/charlie.log", false);

    assert!(idx.remove("/tmp/bravo.log"));

    let ids = idx.search_substring("charlie");
    assert_eq!(ids.len(), 1);
    assert_eq!(idx.get_path(ids[0]).as_deref(), Some("/tmp/charlie.log"));
}

#[test]
fn test_remove_swapped_entry_can_be_removed_after_prior_delete() {
    let mut idx = Index::new();
    idx.insert("/tmp/alpha.log", false);
    idx.insert("/tmp/cobra-a.log", false);
    idx.insert("/tmp/cobra-b.log", false);
    idx.insert("/tmp/cobra-c.log", false);
    idx.insert("/tmp/cobra-d.log", false);

    assert!(idx.remove("/tmp/cobra-a.log"));

    let trigram = pack_trigram(b'o', b'b', b'r');
    let list = idx
        .trigrams
        .get(&trigram)
        .expect("cobra trigram bucket exists")
        .to_vec();
    assert!(
        list.windows(2).all(|w| w[0] < w[1]),
        "trigram posting list must remain sorted after swap_remove, got {list:?}"
    );
    assert!(
        idx.remove("/tmp/cobra-d.log"),
        "swapped entry should still be removable"
    );
    assert!(idx.search_substring("cobra-d").is_empty());
}

#[test]
fn test_update_metadata_no_panic() {
    let mut idx = sample_index();
    assert!(idx.update_metadata("/home/alice/docs/foo.txt"));
    assert!(!idx.update_metadata("/does/not/exist"));
}

#[test]
fn test_metadata_size_is_non_zero_with_entries() {
    let idx = sample_index();
    assert!(idx.metadata_size() > 0);
}

#[test]
fn test_entry_name_and_extension_offsets() {
    let mut idx = Index::new();
    idx.insert("/home/user/archive.tar.gz", false);
    let entry = idx.entry(0);
    assert_eq!(entry.path(), "/home/user/archive.tar.gz");
    assert_eq!(entry.name_offset(), 11);
    assert_eq!(entry.name(), "archive.tar.gz");
    assert_eq!(entry.parent(), Some("/home/user"));
    // Extension offset points at "gz" (last dot + 1) -> byte 23.
    assert_eq!(entry.ext_offset(), 23);
    assert_eq!(entry.extension(), "gz");
    assert!(!entry.is_dir);
}

#[test]
fn test_insert_directory_sets_is_dir() {
    let mut idx = Index::new();
    idx.insert("/home/user/projects", true);
    assert!(idx.entry(0).is_dir);
}

#[test]
fn test_duplicate_insert_updates_existing_entry_in_place() {
    let mut idx = Index::new();

    let first = idx
        .insert_with_metadata("/tmp/video.mkv", false, 10, 100, 100, 100)
        .unwrap();
    let second = idx
        .insert_with_metadata("/tmp/video.mkv", false, 20, 200, 300, 400)
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(idx.count(), 1);
    let entry = idx.entry(first);
    assert_eq!(entry.size, 20);
    assert_eq!(entry.modified, 200);
    assert_eq!(entry.created, 300);
    assert_eq!(entry.accessed, 400);
    assert_eq!(idx.by_extension("mkv").unwrap(), &[0]);
}

#[test]
fn test_remove_after_duplicate_insert_clears_search_results() {
    let mut idx = Index::new();

    idx.insert_with_metadata("/tmp/video.mkv", false, 10, 100, 100, 100);
    idx.insert_with_metadata("/tmp/video.mkv", false, 20, 200, 200, 200);

    assert!(idx.remove("/tmp/video.mkv"));
    assert_eq!(idx.count(), 0);
    assert!(idx.search_substring("video").is_empty());
    assert!(idx.by_extension("mkv").is_none_or(<[u32]>::is_empty));
}

#[test]
fn compaction_releases_capacity_and_preserves_mutable_search_indexes() {
    let mut idx = Index::new();
    for i in 0..300 {
        idx.insert(&format!("/tmp/document-{i:04}.txt"), false);
    }
    for i in 0..200 {
        assert!(idx.remove(&format!("/tmp/document-{i:04}.txt")));
    }
    let entries: Vec<String> = idx.iter().map(|entry| entry.path()).collect();
    let snapshot = |idx: &Index| -> Vec<(String, Metadata, bool)> {
        idx.iter()
            .map(|entry| (entry.path(), entry.metadata(), entry.is_dir))
            .collect()
    };
    let before_paths = snapshot(&idx);
    let substring = idx.search_substring("document");
    let prefix = idx.search_prefix("document");
    let extensions = idx.by_extension("txt").unwrap().to_vec();
    let before = idx.metadata_size();
    idx.compact();
    assert!(idx.metadata_size() < before);
    assert_eq!(snapshot(&idx), before_paths);
    assert_eq!(entries.len(), idx.count());
    assert_eq!(idx.search_substring("document"), substring);
    assert_eq!(idx.search_prefix("document"), prefix);
    assert_eq!(idx.by_extension("txt").unwrap(), extensions);
    for (id, entry) in idx.iter().enumerate() {
        assert_eq!(idx.id_by_path(&entry.path()), Some(entry_id(id)));
    }
    let entry_capacity = idx.records.capacity();
    let posting_capacity = idx.by_ext["txt"].capacity();
    idx.insert("/tmp/document-new.txt", false);
    assert!(idx.records.capacity() <= entry_capacity + entry_capacity / 4);
    assert!(idx.by_ext["txt"].capacity() <= posting_capacity + posting_capacity / 4);
    assert_eq!(idx.search_substring("document-new").len(), 1);
    assert!(idx.remove("/tmp/document-0250.txt"));
    assert!(idx.search_substring("document-0250").is_empty());
    assert!(idx.remove("/tmp/document-new.txt"));
    assert!(idx.search_substring("document-new").is_empty());
}

#[test]
fn metadata_refresh_by_id_preserves_paths_and_handles_missing_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    std::fs::write(&path, "updated content").unwrap();
    let mut idx = Index::new();
    let id = idx.insert(path.to_str().unwrap(), false).unwrap();
    assert!(idx.update_metadata_by_id(id));
    assert_eq!(idx.entry(id).size, 15);
    assert_eq!(idx.get_path(id).as_deref(), path.to_str());
    assert!(!idx.update_metadata_by_id(u32::MAX));
}

#[test]
fn test_insert_rejects_names_starting_past_u16_offsets() {
    let mut idx = Index::new();
    let deep = format!("/{}/file.txt", "d".repeat(usize::from(u16::MAX)));
    assert_eq!(idx.insert(&deep, false), None);
    assert_eq!(idx.count(), 0);
    assert_eq!(idx.id_by_path(&deep), None);

    // Only the offsets need to fit, not the whole path.
    let long_name = format!("/{}", "n".repeat(usize::from(u16::MAX) + 1));
    let id = idx.insert(&long_name, false).unwrap();
    assert_eq!(idx.entry(id).name(), &long_name[1..]);
    assert_eq!(idx.entry(id).extension(), "");
}

/// Deterministic pseudo-random numbers, so these tests need no dependency.
fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

fn sorted_list(state: &mut u64, len: usize, universe: u64) -> Vec<u32> {
    let mut ids: Vec<u32> = (0..len)
        .map(|_| u32::try_from(lcg(state) % universe).unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn naive_intersection(lists: &[&Vec<u32>]) -> Vec<u32> {
    lists[0]
        .iter()
        .copied()
        .filter(|id| lists[1..].iter().all(|list| list.binary_search(id).is_ok()))
        .collect()
}

#[test]
fn gallop_finds_the_first_value_at_or_after_the_target() {
    let list = [2, 4, 4, 9, 10, 40, 41, 100];
    for from in 0..=list.len() {
        for target in 0..=102 {
            let expected = (from..list.len())
                .find(|&i| list[i] >= target)
                .unwrap_or(list.len())
                .max(from);
            assert_eq!(gallop(&list, from, target), expected, "{from} {target}");
        }
    }
    assert_eq!(gallop(&[], 0, 5), 0);
}

#[test]
fn trigram_intersection_matches_a_naive_intersection_for_skewed_lists() {
    let mut state = 7;
    for round in 0..200 {
        let list_count = 2 + round % 4;
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut keys = Vec::new();
        for key in 0..list_count {
            // Mix tiny, medium and huge lists over one shared ID universe.
            let len = match (round + key) % 3 {
                0 => 1 + usize::try_from(lcg(&mut state) % 8).unwrap(),
                1 => 300,
                _ => 5_000,
            };
            map.insert(
                u32::try_from(key).unwrap(),
                sorted_list(&mut state, len, 6_000),
            );
            keys.push(u32::try_from(key).unwrap());
        }
        let lists: Vec<&Vec<u32>> = keys.iter().map(|key| &map[key]).collect();
        let mut by_len = lists.clone();
        by_len.sort_by_key(|list| list.len());
        let got = intersect_trigram_lists(&postings(&map), &keys);
        assert_eq!(got, naive_intersection(&by_len), "round {round}");
        assert!(got.is_sorted());
    }
}

fn postings(map: &HashMap<u32, Vec<u32>>) -> FxHashMap<u32, Posting> {
    map.iter()
        .map(|(&key, ids)| {
            let mut posting = Posting::default();
            for &id in ids {
                posting.push(id);
            }
            (key, posting)
        })
        .collect()
}

#[test]
fn trigram_intersection_handles_empty_missing_and_identical_lists() {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    map.insert(1, vec![1, 2, 3]);
    map.insert(2, vec![]);
    map.insert(3, vec![1, 2, 3]);
    map.insert(4, vec![u32::MAX - 1]);
    map.insert(5, vec![u32::MAX - 1]);
    let map = postings(&map);
    assert!(intersect_trigram_lists(&map, &[]).is_empty());
    assert!(intersect_trigram_lists(&map, &[1, 9]).is_empty());
    assert!(intersect_trigram_lists(&map, &[1, 2]).is_empty());
    assert_eq!(intersect_trigram_lists(&map, &[1, 3]), vec![1, 2, 3]);
    assert_eq!(intersect_trigram_lists(&map, &[1]), vec![1, 2, 3]);
    assert_eq!(intersect_trigram_lists(&map, &[4, 5]), vec![u32::MAX - 1]);
    assert!(intersect_trigram_lists(&map, &[1, 4]).is_empty());
}

#[test]
fn contains_ignore_case_matches_a_naive_search() {
    let haystacks = [
        "",
        "a",
        "ab",
        "File_0001.TXT",
        "README",
        "aaaaab",
        "xxAbCxx",
        "end.rs",
        "Ünïcode.txt",
        "ABCABCABD",
    ];
    let needles = [
        "",
        "a",
        "b",
        "ab",
        "abc",
        "abd",
        "txt",
        ".txt",
        "file",
        "e_0",
        "ss",
        "rs",
        "zz",
        "x",
        "nï",
        "cabd",
        "abcabcabd",
        "abcabcabdx",
    ];
    for haystack in haystacks {
        for needle in needles {
            let expected = haystack.to_lowercase().contains(needle);
            assert_eq!(
                contains_ignore_case(haystack, needle.as_bytes()),
                expected,
                "{haystack:?} {needle:?}"
            );
        }
    }
}

#[test]
fn name_keys_match_the_heap_computation_for_every_kind_of_name() {
    let long_ascii = "Ab_".repeat(200);
    let boundary = "x".repeat(SCRATCH_NAME_LEN);
    let over = "x".repeat(SCRATCH_NAME_LEN + 1);
    let names = [
        "",
        "a",
        "ab",
        "abc",
        "ABCabc",
        "aaaaaa",
        "File_0001.TXT",
        "İstanbul.txt",
        "naïve.md",
        "日本語.txt",
        &long_ascii,
        &boundary,
        &over,
    ];
    for name in names {
        let lowered = lowered_bytes(name);
        let expected = (unique_trigrams(&lowered), lowered.first().copied());
        let got = with_name_keys(name, |keys, first| (keys.to_vec(), first));
        assert_eq!(got, expected, "{name:?}");
    }
}

#[test]
fn search_substrings_requires_every_needle() {
    let mut idx = Index::new();
    idx.insert("/a/report_budget_2024.txt", false);
    idx.insert("/a/report_notes.txt", false);
    idx.insert("/a/budget_2024.txt", false);
    idx.insert("/a/Budget_Report.TXT", false);
    assert_eq!(idx.search_substrings(&["report", "budget"]), vec![0, 3]);
    assert_eq!(
        idx.search_substrings(&["BUDGET", "2024", "txt"]),
        vec![0, 2]
    );
    // Needles shorter than a trigram still filter, and empty ones are ignored.
    assert_eq!(idx.search_substrings(&["report", "no"]), vec![1]);
    assert_eq!(idx.search_substrings(&["", "notes"]), vec![1]);
    assert_eq!(idx.search_substrings(&[]).len(), 4);
    assert_eq!(
        idx.search_substrings(&["report"]),
        idx.search_substring("report")
    );
    assert!(idx.search_substrings(&["report", "zzz"]).is_empty());
}

#[test]
fn extension_buckets_are_shared_across_cases_and_survive_long_extensions() {
    let mut idx = Index::new();
    idx.insert("/a/one.TXT", false);
    idx.insert("/a/two.txt", false);
    idx.insert("/a/three.Txt", false);
    idx.insert("/a/four.ÄÖ", false);
    let long = format!("/a/five.{}", "X".repeat(40));
    idx.insert(&long, false);
    assert_eq!(idx.by_extension("txt"), Some(&[0, 1, 2][..]));
    assert_eq!(idx.by_extension("äö"), Some(&[3][..]));
    assert_eq!(idx.by_extension(&"x".repeat(40)), Some(&[4][..]));
    assert_eq!(idx.by_ext.len(), 3);
}

#[test]
fn compact_storage_matches_a_model_through_churn() {
    use std::collections::BTreeMap;
    let mut state = 0x5eed_u64;
    let mut idx = Index::new();
    let mut model: BTreeMap<String, bool> = BTreeMap::new();
    let path_for = |n: u64| {
        let dir = n % 37;
        // Long names make removed names pile up past the compaction threshold.
        format!(
            "/root/d{dir}/sub{}/file-{n:05}-{}.dat",
            dir % 5,
            "x".repeat(40)
        )
    };
    for round in 0..12_000 {
        let n = lcg(&mut state) % 4_000;
        let path = path_for(n);
        if lcg(&mut state).is_multiple_of(3) {
            assert_eq!(idx.remove(&path), model.remove(&path).is_some(), "{path}");
        } else {
            let is_dir = n.is_multiple_of(11);
            assert!(idx.insert(&path, is_dir).is_some());
            model.insert(path, is_dir);
        }
        if round % 3_000 == 0 {
            idx.compact();
        }
    }
    assert_eq!(idx.count(), model.len());
    assert_eq!(idx.path_table_len(), model.len());
    for (id, entry) in idx.iter().enumerate() {
        let path = entry.path();
        assert_eq!(model.get(&path), Some(&entry.is_dir), "{path}");
        assert_eq!(idx.id_by_path(&path), Some(entry_id(id)));
        assert!(entry.path_eq(&path));
        assert_eq!(entry.path_hash(), fnv1a_64(path.as_bytes()));
        assert_eq!(entry.name(), &path[path.rfind('/').unwrap() + 1..]);
    }
    for needle in ["file-01", "-0099", "xxx", "d3/", "zzz"] {
        let expected: Vec<u32> = idx
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.name().contains(needle))
            .map(|(id, _)| entry_id(id))
            .collect();
        assert_eq!(idx.search_substring(needle), expected, "{needle}");
    }
    let names_before = idx.metadata_size();
    idx.compact();
    assert!(idx.metadata_size() <= names_before);
    // Sorting by path agrees with comparing the built paths.
    let mut by_path: Vec<u32> = (0..entry_id(idx.count())).collect();
    by_path.sort_by(|&a, &b| idx.entry(a).path_cmp(&idx.entry(b)));
    let built: Vec<String> = by_path.iter().map(|&id| idx.entry(id).path()).collect();
    assert!(built.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn paths_without_a_parent_or_with_an_empty_name_round_trip() {
    let mut idx = Index::new();
    for path in ["relative.txt", "/rooted", "/", "/a/", "a/b"] {
        let id = idx.insert(path, false).unwrap();
        let entry = idx.entry(id);
        assert_eq!(entry.path(), path);
        assert_eq!(idx.id_by_path(path), Some(id));
        assert!(entry.path_starts_with(&path[..path.len() / 2]));
    }
    assert_eq!(idx.entry(0).parent(), None);
    assert_eq!(idx.entry(1).parent(), Some(""));
    assert_eq!(idx.entry(3).name(), "");
    assert!(cmp_parts(&["/a", "/", "b"], &["/a/", "", "b"]).is_eq());
    assert!(cmp_parts(&["/a", "/", "b"], &["/a.", "", ""]).is_gt());
}

fn size_of_path(idx: &Index, path: &str) -> u64 {
    idx.entry(idx.id_by_path(path).unwrap()).size
}

#[test]
fn folder_sizes_follow_every_change_below_them() {
    let mut idx = Index::new();
    let file =
        |idx: &mut Index, path: &str, size| idx.insert_with_metadata(path, false, size, 1, 1, 1);
    idx.insert_with_metadata("/r/a", true, 4096, 1, 1, 1);
    file(&mut idx, "/r/a/one", 10);
    idx.insert_with_metadata("/r/a/b", true, 4096, 1, 1, 1);
    file(&mut idx, "/r/a/b/two", 5);
    file(&mut idx, "/r/ab", 1_000);
    assert_eq!(size_of_path(&idx, "/r/a"), 4096, "off by default");

    idx.set_folder_sizes(true);
    let sizes = |idx: &Index| (size_of_path(idx, "/r/a"), size_of_path(idx, "/r/a/b"));
    assert_eq!(sizes(&idx), (15, 5));
    // Grow a file, through either way to store metadata.
    file(&mut idx, "/r/a/b/two", 7);
    assert_eq!(sizes(&idx), (17, 7));
    let id = idx.id_by_path("/r/a/one").unwrap();
    idx.set_metadata_by_id(id, (1, 1, 1, 1));
    assert_eq!(sizes(&idx), (8, 7));
    // The filesystem's size for a folder is ignored, its times are not.
    let id = idx
        .insert_with_metadata("/r/a", true, 4096, 9, 9, 9)
        .unwrap();
    assert_eq!(idx.entry(id).metadata(), (8, 9, 9, 9));
    idx.set_metadata_by_id(id, (4096, 3, 3, 3));
    assert_eq!(idx.entry(id).metadata(), (8, 3, 3, 3));
    assert_eq!(idx.entry(id).summed_size(), 0);

    // Totals survive the folder's own entry coming and going.
    idx.remove("/r/a/b");
    assert_eq!(size_of_path(&idx, "/r/a"), 8);
    file(&mut idx, "/r/a/b/three", 100);
    idx.insert("/r/a/b", true);
    assert_eq!(sizes(&idx), (108, 107));
    for path in ["/r/a/b", "/r/a/b/two", "/r/a/b/three"] {
        idx.remove(path);
    }
    assert_eq!(size_of_path(&idx, "/r/a"), 1);
    idx.insert("/r/a/b", true);
    assert_eq!(size_of_path(&idx, "/r/a/b"), 0);
    idx.insert("/r", true);
    assert_eq!(size_of_path(&idx, "/r"), 1_001);

    idx.set_folder_sizes(false);
    idx.insert_with_metadata("/r/a", true, 4096, 1, 1, 1);
    file(&mut idx, "/r/a/one", 50);
    assert_eq!(size_of_path(&idx, "/r/a"), 4096);
}

#[test]
fn incremental_folder_sizes_equal_a_fresh_computation() {
    let mut idx = Index::new();
    idx.set_folder_sizes(true);
    let mut seed = 3_u64;
    let mut next = |bound: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % bound
    };
    for round in 0..4_000 {
        let mut path = String::from("/root");
        for _ in 0..=next(4) {
            let _ = write!(path, "/{}", next(3));
        }
        match next(5) {
            0 => {
                idx.remove(&path);
            }
            // Paths repeat, so entries also change between file and folder.
            1 => {
                idx.insert_with_metadata(&path, true, 4096, 1, 1, 1);
            }
            _ => {
                idx.insert_with_metadata(&path, false, next(1_000), 1, 1, 1);
            }
        }
        if round % 50 == 0 {
            let mut fresh = idx.clone();
            fresh.set_folder_sizes(true);
            for (id, entry) in idx.iter().enumerate() {
                let expected = fresh.entry(entry_id(id)).size;
                assert_eq!(entry.size, expected, "{} in round {round}", entry.path());
                if entry.is_dir {
                    let below = format!("{}/", entry.path());
                    let sum: u64 = idx
                        .iter()
                        .filter(|other| !other.is_dir && other.path_starts_with(&below))
                        .map(|other| other.size)
                        .sum();
                    assert_eq!(entry.size, sum, "{} in round {round}", entry.path());
                }
            }
            assert_eq!(idx.folder_totals, fresh.folder_totals);
        }
    }
}

/// Checks changes and run counts against what they should be by path.
fn assert_activity(index: &Index, changes: &[(&str, i64)], runs: &[(&str, u32)]) {
    for (id, entry) in index.iter().enumerate() {
        let path = entry.path();
        let change = changes.iter().find(|(p, _)| *p == path).map(|(_, t)| *t);
        let count = runs.iter().find(|(p, _)| *p == path).map_or(0, |(_, c)| *c);
        assert_eq!(entry.recent_change(), change, "{path}");
        assert_eq!(index.recent_change(entry_id(id)), change, "{path}");
        assert_eq!(entry.run_count(), count, "{path}");
    }
    assert_eq!(index.changed_ids().len(), changes.len());
    assert_eq!(index.run_ids().len(), runs.len());
}

#[test]
fn activity_follows_entries_through_swap_removal() {
    let mut index = Index::new();
    for name in ["a", "b", "c", "d"] {
        index.insert(&format!("/r/{name}"), false);
    }
    // Nothing is allocated until something happens.
    assert_eq!(index.recent_changes.capacity(), 0);
    assert_eq!(index.run_counts.capacity(), 0);
    let revision = index.activity_revision();
    index.record_change(1, 100);
    index.record_change(3, 300);
    index.record_change(99, 900);
    index.set_run_counts([("/r/a", 5), ("/r/d", 2), ("/r/later", 7), ("/r/b", 0)]);
    assert!(index.activity_revision() > revision);
    assert_activity(
        &index,
        &[("/r/b", 100), ("/r/d", 300)],
        &[("/r/a", 5), ("/r/d", 2)],
    );
    // The last entry, d, moves into the freed slot.
    index.remove("/r/b");
    assert_eq!(index.id_by_path("/r/d"), Some(1));
    assert_activity(&index, &[("/r/d", 300)], &[("/r/a", 5), ("/r/d", 2)]);
    // An entry without activity moves into the slot of one that had some.
    index.remove("/r/a");
    index.remove("/r/d");
    assert_activity(&index, &[], &[]);
    // The change is forgotten with its entry, but runs belong to the path.
    index.insert("/r/d", false);
    index.insert("/r/later", false);
    assert_activity(&index, &[], &[("/r/d", 2), ("/r/later", 7)]);
    index.set_run_counts([]);
    assert_activity(&index, &[], &[]);
}

#[test]
fn a_replacement_index_keeps_the_activity() {
    let mut old = Index::new();
    for path in ["/r/gone", "/r/kept", "/r/newer"] {
        let id = old.insert(path, false).unwrap();
        old.record_change(id, 50);
    }
    old.set_run_counts([("/r/kept", 3), ("/r/gone", 1)]);
    let mut new = Index::new();
    for path in ["/r/newer", "/r/other", "/r/kept"] {
        new.insert(path, false);
    }
    new.record_change(0, 60);
    new.succeed(&old);
    assert!(new.activity_revision() > old.activity_revision());
    assert_activity(
        &new,
        &[("/r/kept", 50), ("/r/newer", 60)],
        &[("/r/kept", 3)],
    );
}

#[test]
fn changes_under_a_folder_are_listed_relative_to_it() {
    let mut index = Index::new();
    for (path, is_dir) in [
        ("/r/dir", true),
        ("/r/dir/sub/file", false),
        ("/r/dir/quiet", false),
        ("/r/dir-two", false),
    ] {
        index.insert(path, is_dir);
    }
    for (id, time) in [(0, 1), (1, 2), (3, 3)] {
        index.record_change(id, time);
    }
    let mut changes = index.changes_under("/r/dir");
    changes.sort();
    assert_eq!(changes, [(String::new(), 1), ("/sub/file".into(), 2)]);
    assert_eq!(index.changes_under("/r/dir-two"), [(String::new(), 3)]);
    assert!(index.changes_under("/r/dir/quiet").is_empty());
}
