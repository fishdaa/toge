//! Tier 1 hot-path micro-benchmarks: trigram search, matcher and walker.
//!
//! Run with:
//!   cargo run --release --example tier1 [entries] [iterations]
//!
//! Prints one tab-separated row per scenario: name, median ms, min ms, result
//! count and an order-sensitive checksum of the result IDs, so a before/after
//! comparison also proves the results did not change.
#![allow(
    clippy::cast_precision_loss,
    reason = "durations are only formatted as approximate milliseconds here"
)]

use std::env;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;
use toge_core::index::Index;
use toge_core::matcher::match_query;
use toge_core::query::Query;
use toge_core::walker::{self, Excludes};

const DEFAULT_ENTRIES: usize = 500_000;
const DEFAULT_ITERATIONS: usize = 15;

fn main() {
    let args: Vec<String> = env::args().collect();
    let entries = args
        .get(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_ENTRIES);
    let iterations = args
        .get(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_ITERATIONS);

    println!("# tier1 bench: {entries} entries, {iterations} iterations");
    println!("scenario\tmedian_ms\tmin_ms\tresults\tchecksum");

    bench_insert(entries.min(200_000), iterations.min(5));

    let index = build_index(entries);
    bench_search(&index, iterations);
    bench_match_query(&index, iterations);
    bench_walk(iterations);
}

/// A deterministic corpus: ~500 directories, mostly `file_NNNNNNNN.ext`, with a
/// few rare names so common×rare trigram intersections are possible.
fn corpus_path(i: usize) -> String {
    let ext = ["txt", "rs", "md", "jpg"][i % 4];
    let dir = format!("/home/user/docs/d{:03}/sub{:02}", i % 200, i % 50);
    if i % 2_500 == 7 {
        format!("{dir}/rare_{i:08}.txt")
    } else if i % 2_500 == 11 {
        format!("{dir}/file_{i:08}_zyxq.txt")
    } else {
        format!("{dir}/file_{i:08}.{ext}")
    }
}

fn build_index(entries: usize) -> Index {
    let mut index = Index::new();
    for i in 0..entries {
        index.insert_with_metadata(&corpus_path(i), false, i as u64, 0, 0, 0);
    }
    index.compact();
    index
}

fn checksum(ids: &[u32]) -> u64 {
    ids.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &id| {
        (hash ^ u64::from(id)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Run `f` once to warm up, then `iterations` times; report median and min.
fn measure<F: FnMut() -> Vec<u32>>(name: &str, iterations: usize, mut f: F) {
    let mut last = black_box(f());
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        last = black_box(f());
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    report(name, &mut samples, last.len(), checksum(&last));
}

fn report(name: &str, samples: &mut [f64], results: usize, checksum: u64) {
    samples.sort_by(f64::total_cmp);
    let median = samples[samples.len() / 2];
    let min = samples[0];
    println!("{name}\t{median:.3}\t{min:.3}\t{results}\t{checksum:016x}");
}

fn bench_insert(entries: usize, iterations: usize) {
    let paths: Vec<String> = (0..entries).map(corpus_path).collect();
    let mut samples = Vec::new();
    let mut last_checksum = 0_u64;
    for round in 0..iterations {
        let start = Instant::now();
        let mut index = Index::new();
        for path in &paths {
            index.insert(path, false);
        }
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
        if round + 1 == iterations {
            last_checksum = checksum_sorted_paths(&index);
        }
        black_box(&index);
    }
    report(
        &format!("insert {entries}"),
        &mut samples,
        entries,
        last_checksum,
    );
}

fn bench_search(index: &Index, iterations: usize) {
    // Rare × common trigram intersection: "rar", "are" are rare, ".tx"/"txt" are everywhere.
    measure("search_substring rare_0000", iterations, || {
        index.search_substring("rare_0000")
    });
    measure(
        "search_substring zyxq.txt (rare x common)",
        iterations,
        || index.search_substring("zyxq.txt"),
    );
    // Common × common: nothing to skip, must not regress.
    measure("search_substring file_0001 (common)", iterations, || {
        index.search_substring("file_0001")
    });
    // < 3 bytes: full scan through contains_ignore_case.
    measure("search_substring 'tx' (2-byte scan)", iterations, || {
        index.search_substring("tx")
    });
    measure("search_substring 'Q' (1-byte scan)", iterations, || {
        index.search_substring("Q")
    });
    measure("search_substring miss 'zzzzzzzz'", iterations, || {
        index.search_substring("zzzzzzzz")
    });
}

fn query(text: &str) -> Query {
    Query::parse(text).unwrap_or_else(|e| panic!("bad bench query {text:?}: {e:?}"))
}

fn bench_match_query(index: &Index, iterations: usize) {
    let cases: &[(&str, &str)] = &[
        // The longest term is common; the other term is rare. Intersecting all
        // terms' trigrams shrinks the candidate set.
        ("match_query 'file_ zyxq' (multi-term)", "file_ zyxq"),
        (
            "match_query 'file_00 txt' (multi-term common)",
            "file_00 txt",
        ),
        ("match_query 'file_ 0001 txt' (3 terms)", "file_ 0001 txt"),
        ("match_query path:/d042/", "path:/d042/"),
        ("match_query path:/d044/sub44 .txt", "path:/d044/sub44 .txt"),
        (
            "match_query parent:/home/user/docs/d042/sub42",
            "parent:/home/user/docs/d042/sub42",
        ),
        ("match_query ww: txt", "ww: txt"),
        ("match_query ww: file_00012345", "ww: file_00012345"),
    ];
    for (name, text) in cases {
        let query = query(text);
        measure(name, iterations, || match_query(index, &query));
    }
}

/// 20-wide, 3-deep tree (as in the `bench` example) plus `.dat` files at each level.
fn build_tree(root: &Path) -> usize {
    let levels = 3;
    let per_level = 20;
    let mut expected = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let depth = dir.strip_prefix(root).unwrap().components().count();
        if depth >= levels {
            for i in 0..per_level {
                fs::write(dir.join(format!("file_{i:03}.txt")), "data").unwrap();
                expected += 1;
            }
        } else {
            for i in 0..per_level {
                let sub = dir.join(format!("dir_{i:03}"));
                fs::create_dir(&sub).unwrap();
                stack.push(sub);
                expected += 1;
            }
        }
        for i in 0..per_level / 2 {
            fs::write(dir.join(format!("file_{i:03}.dat")), "data").unwrap();
            expected += 1;
        }
        // A hidden directory, a hidden file and a pruned folder at each level.
        fs::create_dir(dir.join(".hidden")).unwrap();
        fs::write(dir.join(".hidden").join("secret.txt"), "x").unwrap();
        fs::write(dir.join(".dotfile"), "x").unwrap();
        fs::create_dir(dir.join("node_modules")).unwrap();
        fs::write(dir.join("node_modules").join("pkg.js"), "x").unwrap();
    }
    expected
}

fn bench_walk(iterations: usize) {
    let mut dir = env::temp_dir();
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    dir.push(format!("toge-tier1-{id}"));
    let root: PathBuf = dir.join("data");
    fs::create_dir_all(&root).unwrap();
    let expected = build_tree(&root);
    println!("# walk tree: {expected} visible entries (plus hidden/pruned decoys)");

    let plain = Excludes::new();
    let filtered = Excludes {
        skip_hidden: true,
        skip_system_paths: true,
        patterns: vec!["*.tmp".into(), "*~".into(), "*.swp".into()],
        folders: vec!["**/node_modules".into(), "**/target".into()],
        ..Excludes::new()
    };
    let scenarios: [(&str, &Excludes, bool); 3] = [
        ("walk no excludes", &plain, false),
        ("walk with excludes", &filtered, false),
        ("walk with metadata", &plain, true),
    ];
    for (name, excludes, metadata) in scenarios {
        // Warm the page cache, then take the median.
        let mut samples = Vec::new();
        let mut count = 0;
        let mut last_checksum = 0_u64;
        let rounds = iterations.min(15);
        for round in 0..=rounds {
            let start = Instant::now();
            let mut index = Index::new();
            count = walker::walk(&root, &mut index, excludes, metadata);
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            if round == rounds {
                last_checksum = checksum_sorted_paths(&index);
            }
            black_box(&index);
            if round > 0 {
                samples.push(elapsed);
            }
        }
        report(name, &mut samples, count, last_checksum);
    }

    fs::remove_dir_all(&dir).ok();
}

fn checksum_sorted_paths(index: &Index) -> u64 {
    let mut paths: Vec<String> = (0..index.count())
        .filter_map(|i| u32::try_from(i).ok().and_then(|id| index.get_path(id)))
        .collect();
    paths.sort_unstable();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for path in paths {
        for &b in path.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
