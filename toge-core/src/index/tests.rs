use super::*;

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
    assert_eq!(idx.get_path(0), Some("/home/alice/docs/foo.txt"));
    assert_eq!(idx.get_path(4), Some("/home/bob/music/README"));
    assert_eq!(idx.get_path(99), None);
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
    assert_eq!(idx.get_path(ids[0]), Some("/tmp/charlie.log"));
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
        .expect("cobra trigram bucket exists");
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
    let entry = &idx.entries[0];
    assert_eq!(entry.path, "/home/user/archive.tar.gz");
    assert_eq!(entry.name_off, 11);
    // Extension offset points at "gz" (last dot + 1) -> byte 23.
    assert_eq!(entry.ext_off, 23);
    assert!(!entry.is_dir);
}

#[test]
fn test_insert_directory_sets_is_dir() {
    let mut idx = Index::new();
    idx.insert("/home/user/projects", true);
    assert!(idx.entries[0].is_dir);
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
    let entry = &idx.entries[first as usize];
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
    let entries = idx.entries.clone();
    let substring = idx.search_substring("document");
    let prefix = idx.search_prefix("document");
    let extensions = idx.by_extension("txt").unwrap().to_vec();
    let before = idx.metadata_size();
    idx.compact();
    assert!(idx.metadata_size() < before);
    assert_eq!(idx.entries, entries);
    assert_eq!(idx.search_substring("document"), substring);
    assert_eq!(idx.search_prefix("document"), prefix);
    assert_eq!(idx.by_extension("txt").unwrap(), extensions);
    for (id, entry) in idx.entries.iter().enumerate() {
        assert_eq!(idx.id_by_path(&entry.path), Some(entry_id(id)));
    }
    let entry_capacity = idx.entries.capacity();
    let posting_capacity = idx.by_ext["txt"].capacity();
    idx.insert("/tmp/document-new.txt", false);
    assert!(idx.entries.capacity() <= entry_capacity + entry_capacity / 4);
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
    assert_eq!(idx.entries[id as usize].size, 15);
    assert_eq!(idx.get_path(id), path.to_str());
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
    assert_eq!(idx.entries[id as usize].name(), &long_name[1..]);
    assert_eq!(idx.entries[id as usize].extension(), "");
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
        let got = intersect_trigram_lists(&map, &keys);
        assert_eq!(got, naive_intersection(&by_len), "round {round}");
        assert!(got.is_sorted());
    }
}

#[test]
fn trigram_intersection_handles_empty_missing_and_identical_lists() {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    map.insert(1, vec![1, 2, 3]);
    map.insert(2, vec![]);
    map.insert(3, vec![1, 2, 3]);
    map.insert(4, vec![u32::MAX - 1]);
    map.insert(5, vec![u32::MAX - 1]);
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
