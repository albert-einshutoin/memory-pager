//! Query sets for one run.
//!
//! The headline set asks for each needle verbatim. Needle-as-query is easy
//! for lexical retrieval, so DESIGN §7.2 also asks for a harder set, reported
//! separately and never merged with the headline:
//!
//! - `partial`: the needle with every whitespace-separated token that holds a
//!   digit removed (timestamps, ids, addresses, counters), i.e. the message
//!   a person remembers without its variables. Derived by rule, so it exists
//!   for every corpus.
//! - `paraphrase`: hand-written rewordings from a TSV file, keyed by
//!   observation id and needle SHA-256 so they can only be applied to the
//!   exact needle they were written for.

use std::fs;
use std::path::Path;

use crate::corpus::Observation;
use crate::sha256::sha256_hex;

/// Fewest tokens a digit-free `partial` query must keep; below that it falls
/// back to the needle's second half.
const MIN_PARTIAL_TOKENS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exact,
    Partial,
    Paraphrase,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Partial => "partial",
            Self::Paraphrase => "paraphrase",
        }
    }
}

/// One query aimed at the needle of `items[observation]`.
#[derive(Debug, Clone)]
pub struct Query {
    pub observation: usize,
    pub text: String,
}

/// A named set of queries, one per observation.
#[derive(Debug, Clone)]
pub struct QuerySet {
    pub kind: Kind,
    pub queries: Vec<Query>,
}

pub fn exact(items: &[Observation]) -> QuerySet {
    QuerySet {
        kind: Kind::Exact,
        queries: items
            .iter()
            .enumerate()
            .map(|(observation, item)| Query {
                observation,
                text: item.needle.clone(),
            })
            .collect(),
    }
}

pub fn partial(items: &[Observation]) -> QuerySet {
    QuerySet {
        kind: Kind::Partial,
        queries: items
            .iter()
            .enumerate()
            .map(|(observation, item)| Query {
                observation,
                text: partial_query(&item.needle),
            })
            .collect(),
    }
}

/// The needle without its digit-bearing tokens, or its second half (by
/// chars) when fewer than [`MIN_PARTIAL_TOKENS`] tokens would remain.
pub fn partial_query(needle: &str) -> String {
    let kept: Vec<&str> = needle
        .split_whitespace()
        .filter(|token| !token.chars().any(|c| c.is_ascii_digit()))
        .collect();
    if kept.len() >= MIN_PARTIAL_TOKENS {
        return kept.join(" ");
    }
    let chars: Vec<char> = needle.chars().collect();
    chars[chars.len() / 2..].iter().collect()
}

/// Reads `observation_id <TAB> needle_sha256 <TAB> query` lines (`#` starts a
/// comment). Every observation needs exactly one line whose digest matches
/// its needle; anything else is an error, so a paraphrase is never applied
/// to a needle it was not written for.
pub fn paraphrases(path: &Path, items: &[Observation]) -> Result<QuerySet, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("cannot read paraphrases: {e}"))?;
    parse_paraphrases(&text, items)
}

fn parse_paraphrases(text: &str, items: &[Observation]) -> Result<QuerySet, String> {
    let mut found: Vec<Option<String>> = vec![None; items.len()];
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [id, digest, query] = fields[..] else {
            return Err(format!(
                "paraphrases line {}: expected 3 fields",
                number + 1
            ));
        };
        let position = items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| format!("paraphrases line {}: unknown observation {id}", number + 1))?;
        let needle_digest = sha256_hex(items[position].needle.as_bytes());
        if digest != needle_digest {
            return Err(format!(
                "paraphrases line {}: written for needle {digest}, but {id}'s needle is {needle_digest}",
                number + 1
            ));
        }
        if query.trim().is_empty() || found[position].replace(query.to_owned()).is_some() {
            return Err(format!(
                "paraphrases line {}: empty or duplicate query for {id}",
                number + 1
            ));
        }
    }
    let queries = found
        .into_iter()
        .enumerate()
        .map(|(observation, text)| {
            text.map(|text| Query { observation, text })
                .ok_or_else(|| format!("paraphrases: no query for {}", items[observation].id))
        })
        .collect::<Result<_, _>>()?;
    Ok(QuerySet {
        kind: Kind::Paraphrase,
        queries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(id: &str, needle: &str) -> Observation {
        Observation {
            id: id.to_owned(),
            body: format!("x\n{needle}\n"),
            needle: needle.to_owned(),
            source: None,
        }
    }

    #[test]
    fn partial_drops_digit_tokens_and_keeps_the_message() {
        assert_eq!(
            // Made-up line in the LogHub shape; corpus text stays out of the repo.
            partial_query("251216 093012 42 WARN mp.PageCache: slot 7 eviction deferred"),
            "WARN mp.PageCache: slot eviction deferred"
        );
    }

    #[test]
    fn partial_falls_back_to_the_second_half() {
        assert_eq!(partial_query("VERIFY-20260829-0003"), "60829-0003");
        assert_eq!(partial_query("ok 12"), " 12");
    }

    #[test]
    fn paraphrases_need_the_exact_needle_digest_and_full_coverage() {
        let items = [
            observation("a.log", "alpha line"),
            observation("b.log", "beta line"),
        ];
        let a = sha256_hex(b"alpha line");
        let b = sha256_hex(b"beta line");
        let set = parse_paraphrases(
            &format!("# c\na.log\t{a}\tfirst\nb.log\t{b}\tsecond\n"),
            &items,
        )
        .unwrap();
        assert_eq!(set.queries[1].text, "second");

        let wrong = parse_paraphrases(&format!("a.log\t{b}\tq\nb.log\t{b}\tq\n"), &items);
        assert!(wrong.unwrap_err().contains("written for needle"));
        let missing = parse_paraphrases(&format!("a.log\t{a}\tq\n"), &items);
        assert!(missing.unwrap_err().contains("no query for b.log"));
        let duplicate = parse_paraphrases(&format!("a.log\t{a}\tq\na.log\t{a}\tr\n"), &items);
        assert!(duplicate.unwrap_err().contains("duplicate"));
    }
}
