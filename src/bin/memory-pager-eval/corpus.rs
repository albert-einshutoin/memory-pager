// Copied from albert-einshutoin/qzt, examples/onecomp-comparable/corpus.rs at
// commit 169e21ae77070f8f0f3b382137794e1ee826cb76 (qzt PR #353).
// qzt is licensed MIT OR Apache-2.0; this copy is used under the MIT license.
// Copyright (c) the qzt authors. Local changes are marked "memory-pager:".

//! Observation corpora under the reference benchmark's rules.
//!
//! Generated mode reproduces the reference trajectory bodies and `VERIFY-`
//! markers for a seed. Corpus mode reads each file with visible text as one
//! observation, verbatim, in path order, and samples one real line per file as
//! its needle. Both draw from one `PyRandom(seed)` in the same order as the
//! reference, so the same seed selects the same data and needles.

use std::fs;
use std::path::{Path, PathBuf};

use crate::pyrandom::PyRandom;
use crate::sha256::sha256_hex;

const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyz0123456789 日本語 λ→✓\n";
const SCENARIOS: [&str; 5] = ["build", "test", "inspect", "search", "trace"];
const MIN_NEEDLE_CHARS: usize = 8;

pub struct Observation {
    /// Stable identifier: the relative file path, or the generated command.
    pub id: String,
    /// Body as the reference benchmark sees it (lossy UTF-8 decode of the file).
    pub body: String,
    /// The exact text that must be found again.
    pub needle: String,
    /// Source-file facts for corpus mode.
    pub source: Option<SourceFile>,
}

pub struct SourceFile {
    pub bytes: u64,
    pub sha256: String,
    pub lossy_decoded: bool,
}

pub fn generated(observations: usize, body_chars: usize, seed: u64) -> Vec<Observation> {
    let alphabet: Vec<char> = ALPHABET.chars().collect();
    let mut rng = PyRandom::new(seed);
    (0..observations)
        .map(|index| {
            let marker = format!("VERIFY-{seed}-{index:04}");
            let marker_chars = marker.chars().count();
            let prefix_len = (body_chars / 2).saturating_sub(marker_chars / 2);
            let prefix: String = (0..prefix_len).map(|_| *rng.choice(&alphabet)).collect();
            let suffix_len = body_chars.saturating_sub(prefix_len + marker_chars);
            let suffix: String = (0..suffix_len).map(|_| *rng.choice(&alphabet)).collect();
            Observation {
                id: format!(
                    "{} workspace/component_{}.txt --attempt {index}",
                    SCENARIOS[index % SCENARIOS.len()],
                    index % 11
                ),
                body: format!("{prefix}{marker}{suffix}"),
                needle: marker,
                source: None,
            }
        })
        .collect()
}

pub fn from_path(root: &Path, seed: u64) -> Result<Vec<Observation>, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("cannot open corpus: {e}"))?;
    let files = if root.is_file() {
        vec![root.clone()]
    } else {
        files_in_path_order(&root)?
    };
    let mut rng = PyRandom::new(seed);
    let mut items = Vec::new();
    for path in files {
        let raw = fs::read(&path).map_err(|e| format!("cannot read corpus file: {e}"))?;
        let body = String::from_utf8_lossy(&raw).into_owned();
        if python_strip(&body).is_empty() {
            continue;
        }
        let id = relative_id(&root, &path);
        let needle = sample_needle(&body, &mut rng);
        items.push(Observation {
            id,
            needle,
            source: Some(SourceFile {
                bytes: raw.len() as u64,
                sha256: sha256_hex(&raw),
                lossy_decoded: body.as_bytes() != raw.as_slice(),
            }),
            body,
        });
    }
    if items.is_empty() {
        return Err("corpus has no file with visible text".to_owned());
    }
    Ok(items)
}

/// Recursive regular files, ordered like Python's `sorted(Path.rglob("*"))`:
/// component-wise, by code point. Directory symlinks are not followed.
fn files_in_path_order(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| format!("cannot list corpus: {e}"))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("cannot list corpus: {e}"))?
                .path();
            let is_dir_link = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                && path.is_dir();
            if path.is_dir() && !is_dir_link {
                pending.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    files.sort_by(|a, b| a.components().cmp(b.components()));
    Ok(files)
}

fn relative_id(root: &Path, path: &Path) -> String {
    let relative = if path == root {
        Path::new(path.file_name().unwrap_or_default())
    } else {
        path.strip_prefix(root).unwrap_or(path)
    };
    relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// One real line of the body, long enough for a trigram index when possible.
pub fn sample_needle(body: &str, rng: &mut PyRandom) -> String {
    let lines: Vec<&str> = body
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let candidates: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| python_strip(line).chars().count() >= MIN_NEEDLE_CHARS)
        .collect();
    if candidates.is_empty() {
        // Python's max() keeps the first of equally long lines.
        let mut longest = lines[0];
        for line in &lines {
            if line.chars().count() > longest.chars().count() {
                longest = line;
            }
        }
        // The reference still calls choice() on the one-item list, consuming a draw.
        return (*rng.choice(&[longest])).to_owned();
    }
    (*rng.choice(&candidates)).to_owned()
}

/// `str.strip()` whitespace: Unicode `White_Space` plus the separators U+001C..U+001F.
fn python_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Corpus SHA-256 as the reference defines it: bodies joined with NUL.
pub fn corpus_sha256(items: &[Observation]) -> String {
    let mut hasher = crate::sha256::Sha256::new();
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            hasher.update(b"\0");
        }
        hasher.update(item.body.as_bytes());
    }
    hasher.finish_hex()
}

#[cfg(test)]
mod tests {
    use super::{corpus_sha256, generated, sample_needle};
    use crate::pyrandom::PyRandom;

    // Expected values were produced by the reference generator under CPython 3.13.
    #[test]
    fn generated_bodies_match_the_reference_generator() {
        let items = generated(3, 100, 7);
        assert!(items.iter().all(|item| item.body.chars().count() == 100));
        assert!(
            items[0]
                .body
                .starts_with("ujzλde8gx日d6ncf10epf91d ho  日d 日zdoc9is0j8h VERIFY-7-0000")
        );
        assert_eq!(items[1].needle, "VERIFY-7-0001");
        assert_eq!(items[2].id, "inspect workspace/component_2.txt --attempt 2");
        assert_eq!(
            corpus_sha256(&items),
            "a801e27487a99b7ffc2add81ae4829ddbc3b527357aa50d30b45073edd853fe8"
        );
    }

    #[test]
    fn needles_skip_short_lines_and_keep_python_choice_order() {
        let body = "short\r\n  pad  \nfirst long line\nsecond long line\n";
        let mut rng = PyRandom::new(20_260_829);
        let first = sample_needle(body, &mut rng);
        assert!(first == "first long line" || first == "second long line");
        let mut rng = PyRandom::new(1);
        assert_eq!(sample_needle("a\nbb\ncc\n", &mut rng), "bb");
    }
}
