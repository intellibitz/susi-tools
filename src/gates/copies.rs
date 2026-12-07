// SPDX-License-Identifier: Apache-2.0
//! The copied-code report printed beside the gates.

use std::collections::{BTreeSet, HashMap};
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};

const MINIMUM_LINES: usize = 12;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;
const ROLL_BASE: u64 = 0x9e37_79b9_7f4a_7c15;
const ROLL_POW_MIN: u64 = roll_base_pow(MINIMUM_LINES);

const fn roll_base_pow(exp: usize) -> u64 {
    let mut acc = 1u64;
    let mut i = 0;
    while i < exp {
        acc = acc.wrapping_mul(ROLL_BASE);
        i += 1;
    }
    acc
}

fn hash_line(text: &str) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in text.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

fn window_hash(hashes: impl Iterator<Item = u64>) -> u64 {
    let mut h = 0u64;
    for x in hashes {
        h = h.wrapping_mul(ROLL_BASE).wrapping_add(x);
    }
    h
}

fn roll_hash(prev: u64, leaving: u64, entering: u64) -> u64 {
    prev.wrapping_mul(ROLL_BASE)
        .wrapping_sub(leaving.wrapping_mul(ROLL_POW_MIN))
        .wrapping_add(entering)
}

struct AddedLine<'a> {
    text: &'a str,
    number: usize,
    hash: u64,
}

struct AddedBlock<'a> {
    path: &'a str,
    lines: Vec<AddedLine<'a>>,
}

#[derive(Clone, Copy)]
struct SourceLine {
    start: usize,
    end: usize,
    number: usize,
    hash: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Copy {
    added_path: String,
    added_line: usize,
    existing_path: String,
    existing_line: usize,
}

/// Return the report for the work not yet on the remote's main. A report is advisory: a Git
/// problem must not turn a copied-code notice into a failed gate.
pub fn report(work: &Path) -> String {
    let copies = find(work).unwrap_or_default();
    if copies.is_empty() {
        return "copies: none\n".to_owned();
    }
    copies
        .iter()
        .map(|copy| {
            format!(
                "copies: {}:{} and {}:{}\n",
                copy.added_path, copy.added_line, copy.existing_path, copy.existing_line
            )
        })
        .collect()
}

fn find(work: &Path) -> Result<Vec<Copy>, String> {
    let reference = [
        "refs/susi-tools/remote/main",
        "refs/susi-tools/land/main",
        "origin/main",
        "main",
    ]
    .iter()
    .find_map(|name| git(work, &["rev-parse", "--verify", name]).ok())
    .map(|reference| reference.trim().to_owned())
    .filter(|reference| !reference.is_empty())
    .ok_or_else(|| "the remote main is not available".to_owned())?;
    let base = git(work, &["merge-base", "HEAD", &reference])?;
    let diff = git(
        work,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--unified=0",
            "--no-renames",
            base.trim(),
            "HEAD",
            "--",
            "*.rs",
        ],
    )?;
    // Early-exit before listing or reading the repository whenever no added block has at least
    // MINIMUM_LINES non-empty lines.
    let added = added_blocks(&diff);
    if added.is_empty() {
        return Ok(Vec::new());
    }
    let index = build_added_index(&added);
    let listing = git(work, &["ls-tree", "-r", "-z", "--name-only", "HEAD"])?;
    let mut file_buf = String::new();
    let mut src_lines = Vec::new();
    let mut copies = BTreeSet::new();
    for path in listing
        .split('\0')
        .filter(|path| !path.is_empty() && is_source(path))
    {
        file_buf.clear();
        let mut file = std::fs::File::open(work.join(path))
            .map_err(|error| format!("read {path}: {error}"))?;
        file.read_to_string(&mut file_buf)
            .map_err(|error| format!("read {path}: {error}"))?;
        parse_source_lines(&file_buf, &mut src_lines);
        scan_source(path, &file_buf, &src_lines, &added, &index, &mut copies);
    }
    Ok(copies.into_iter().collect())
}

fn git(work: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new(crate::git_program::path())
        .current_dir(work)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|error| format!("git {} printed non-UTF-8: {error}", args.join(" ")))
}

fn is_source(path: &str) -> bool {
    path.ends_with(".rs") && !path.split('/').any(|component| component == "tests")
}

fn parse_source_lines(text: &str, out: &mut Vec<SourceLine>) {
    out.clear();
    let mut offset = 0usize;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let lead = raw.len() - raw.trim_start().len();
            let start = offset + lead;
            let end = start + trimmed.len();
            out.push(SourceLine {
                start,
                end,
                number: index + 1,
                hash: hash_line(trimmed),
            });
        }
        offset += raw.len();
    }
}

fn added_blocks(diff: &str) -> Vec<AddedBlock<'_>> {
    fn finish<'a>(
        blocks: &mut Vec<AddedBlock<'a>>,
        path: Option<&'a str>,
        current: &mut Vec<AddedLine<'a>>,
    ) {
        if current.len() >= MINIMUM_LINES {
            if let Some(path) = path.filter(|path| is_source(path)) {
                blocks.push(AddedBlock {
                    path,
                    lines: std::mem::take(current),
                });
                return;
            }
        }
        current.clear();
    }

    let mut blocks = Vec::new();
    let mut path: Option<&str> = None;
    let mut next_line = 0usize;
    let mut current: Vec<AddedLine<'_>> = Vec::new();

    for raw in diff.lines() {
        if raw.starts_with("diff --git ") {
            finish(&mut blocks, path, &mut current);
            path = None;
            next_line = 0;
        } else if let Some(file) = raw.strip_prefix("+++ b/") {
            finish(&mut blocks, path, &mut current);
            path = Some(file);
        } else if raw.starts_with("+++ ") {
            finish(&mut blocks, path, &mut current);
            path = None;
        } else if raw.starts_with("@@ ") {
            finish(&mut blocks, path, &mut current);
            next_line = new_line(raw).unwrap_or(0);
        } else if let Some(text) = raw.strip_prefix('+') {
            if next_line > 0 {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    current.push(AddedLine {
                        text: trimmed,
                        number: next_line,
                        hash: hash_line(trimmed),
                    });
                }
                next_line += 1;
            }
        } else if raw.starts_with(' ') {
            finish(&mut blocks, path, &mut current);
            next_line += 1;
        }
    }
    finish(&mut blocks, path, &mut current);
    blocks
}

fn new_line(header: &str) -> Option<usize> {
    header
        .split_whitespace()
        .find_map(|part| part.strip_prefix('+'))
        .and_then(|range| range.split(',').next())
        .and_then(|start| start.parse().ok())
}

/// Inverted index: hash only the added blocks' 12-line windows (zero `String` clones), then stream
/// each repository source file against this small table.
fn build_added_index(added: &[AddedBlock<'_>]) -> HashMap<u64, Vec<(usize, usize)>> {
    let total_windows: usize = added
        .iter()
        .map(|block| block.lines.len().saturating_sub(MINIMUM_LINES - 1))
        .sum();
    let mut index: HashMap<u64, Vec<(usize, usize)>> = HashMap::with_capacity(total_windows);
    for (block_idx, block) in added.iter().enumerate() {
        if block.lines.len() < MINIMUM_LINES {
            continue;
        }
        let mut h = window_hash(block.lines[..MINIMUM_LINES].iter().map(|line| line.hash));
        index.entry(h).or_default().push((block_idx, 0));
        for start in 1..=block.lines.len() - MINIMUM_LINES {
            h = roll_hash(
                h,
                block.lines[start - 1].hash,
                block.lines[start + MINIMUM_LINES - 1].hash,
            );
            index.entry(h).or_default().push((block_idx, start));
        }
    }
    index
}

fn scan_source(
    path: &str,
    file_buf: &str,
    src_lines: &[SourceLine],
    added: &[AddedBlock<'_>],
    index: &HashMap<u64, Vec<(usize, usize)>>,
    copies: &mut BTreeSet<Copy>,
) {
    if src_lines.len() < MINIMUM_LINES {
        return;
    }
    let mut h = window_hash(src_lines[..MINIMUM_LINES].iter().map(|line| line.hash));
    for source_start in 0..=src_lines.len() - MINIMUM_LINES {
        if source_start > 0 {
            h = roll_hash(
                h,
                src_lines[source_start - 1].hash,
                src_lines[source_start + MINIMUM_LINES - 1].hash,
            );
        }
        let Some(candidates) = index.get(&h) else {
            continue;
        };
        for &(block_idx, added_start) in candidates {
            let block = &added[block_idx];
            // If the preceding lines also match, this window belongs to a longer match whose
            // maximal start `(a0, s0)` is already visited at an earlier `(added_start, source_start)`.
            if added_start > 0 && source_start > 0 {
                let prev_src = &src_lines[source_start - 1];
                if block.lines[added_start - 1].text == &file_buf[prev_src.start..prev_src.end] {
                    continue;
                }
            }
            if path == block.path
                && src_lines[source_start].number == block.lines[added_start].number
            {
                continue;
            }
            let exact = (0..MINIMUM_LINES).all(|k| {
                let s = &src_lines[source_start + k];
                block.lines[added_start + k].text == &file_buf[s.start..s.end]
            });
            if exact {
                copies.insert(Copy {
                    added_path: block.path.to_owned(),
                    added_line: block.lines[added_start].number,
                    existing_path: path.to_owned(),
                    existing_line: src_lines[source_start].number,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_window_hash_matches_direct_computation() {
        let hashes: Vec<u64> = (0..40)
            .map(|i| hash_line(&format!("let line_{i} = {i};")))
            .collect();
        let mut h = window_hash(hashes[..MINIMUM_LINES].iter().copied());
        for start in 1..=hashes.len() - MINIMUM_LINES {
            h = roll_hash(h, hashes[start - 1], hashes[start + MINIMUM_LINES - 1]);
            let direct = window_hash(hashes[start..start + MINIMUM_LINES].iter().copied());
            assert_eq!(h, direct, "mismatch at window {start}");
        }
    }

    #[test]
    fn added_blocks_early_exits_when_fewer_than_minimum_non_empty_lines() {
        let mut diff =
            String::from("diff --git a/src/a.rs b/src/a.rs\n+++ b/src/a.rs\n@@ -0,0 +1,20 @@\n");
        for i in 0..11 {
            diff.push_str(&format!("+    let x{i} = {i};\n+\n"));
        }
        assert!(
            added_blocks(&diff).is_empty(),
            "11 non-empty lines with blank lines between them must early-exit"
        );
    }

    #[test]
    fn inverted_index_finds_copies_across_large_synthetic_source_fast() {
        let mut block_text = String::new();
        let mut diff = String::from(
            "diff --git a/src/new.rs b/src/new.rs\n+++ b/src/new.rs\n@@ -0,0 +1,20 @@\n",
        );
        for i in 0..20 {
            let line = format!("    let target_value_{i} = {i} * 7;\n");
            block_text.push_str(&line);
            diff.push('+');
            diff.push_str(&line);
        }
        let added = added_blocks(&diff);
        assert_eq!(added.len(), 1);
        let index = build_added_index(&added);

        // Build a 50,000-line synthetic file containing one indented copy of the block at line 25,001.
        let mut big = String::with_capacity(50_000 * 32);
        for i in 0..25_000 {
            big.push_str(&format!("let filler_a_{i} = {i};\n"));
        }
        for line in block_text.lines() {
            big.push_str("        ");
            big.push_str(line.trim());
            big.push('\n');
        }
        for i in 0..25_000 {
            big.push_str(&format!("let filler_b_{i} = {i};\n"));
        }

        let started = std::time::Instant::now();
        let mut src_lines = Vec::new();
        parse_source_lines(&big, &mut src_lines);
        let mut copies = BTreeSet::new();
        scan_source("src/big.rs", &big, &src_lines, &added, &index, &mut copies);
        let elapsed = started.elapsed();

        let found: Vec<Copy> = copies.into_iter().collect();
        assert_eq!(
            found,
            vec![Copy {
                added_path: "src/new.rs".to_owned(),
                added_line: 1,
                existing_path: "src/big.rs".to_owned(),
                existing_line: 25_001,
            }]
        );
        assert!(
            elapsed.as_secs_f64() < 2.0,
            "50k-line inverted scan took {elapsed:?}"
        );
    }
}
