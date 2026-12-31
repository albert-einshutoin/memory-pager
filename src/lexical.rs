//! Lexical retrieval: a tokenizer and Okapi BM25 over passage term counts.
//! Word terms, overlapping CJK pairs and a separate identifier fragment lookup.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

/// Tokenizer identity recorded in the index.
pub const TOKENIZER: &str = "unicode-cjk-pairs-id-v3";

/// BM25 term-frequency saturation.
pub const BM25_K1: f64 = 1.2;
/// BM25 length normalisation.
pub const BM25_B: f64 = 0.75;

pub(crate) fn cjk(c: char) -> bool {
    matches!(c,'\u{3040}'..='\u{30ff}'|'\u{3400}'..='\u{9fff}'|'\u{ac00}'..='\u{d7af}'|'\u{20000}'..='\u{2fa1f}')
}

/// Lowercase words and overlapping bigrams within CJK runs.
pub fn tokenize(text: &str) -> impl Iterator<Item = String> + '_ {
    token_slices(text).map(str::to_lowercase)
}

fn token_slices(text: &str) -> impl Iterator<Item = &str> {
    token_ranges(text).map(|range| &text[range])
}

fn token_ranges(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (start, c) = chars.next()?;
            if !c.is_alphanumeric() {
                continue;
            }
            if cjk(c) {
                if let Some(&(_, next)) = chars.peek().filter(|(_, n)| cjk(*n)) {
                    return Some(start..start + c.len_utf8() + next.len_utf8());
                }
                if text[..start].ends_with(cjk) {
                    continue;
                }
            } else {
                while chars
                    .next_if(|(_, n)| n.is_alphanumeric() && !cjk(*n))
                    .is_some()
                {}
            }
            let end = chars.peek().map_or(text.len(), |(i, _)| *i);
            return Some(start..end);
        }
    })
}

const SEPARATORS: &[u8] = b"-_.:/";
const MAX_POSTING_PROBES: usize = 65_536;

fn id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || SEPARATORS.contains(&b)
}

fn has_separator_and_digit(run: &[u8]) -> bool {
    run.iter().any(|b| SEPARATORS.contains(b)) && run.iter().any(u8::is_ascii_digit)
}

// Whole ASCII runs retain embedded fragments, including windows on either
// side of a separator. Plain words only contribute numeric trigrams.
fn fragments(text: &str) -> impl Iterator<Item = String> + '_ {
    text.as_bytes()
        .split(|&b| !id_byte(b))
        .flat_map(|run| {
            let full = has_separator_and_digit(run);
            run.windows(3)
                .filter(move |w| full || w.iter().all(u8::is_ascii_digit))
        })
        .map(|w| format!("#{}{}{}", w[0] as char, w[1] as char, w[2] as char))
}

pub(crate) fn identifier(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && text.bytes().all(id_byte)
        && (has_separator_and_digit(bytes)
            || bytes.len() >= 5 && bytes.windows(3).any(|w| w.iter().all(u8::is_ascii_digit)))
}

fn has_digit(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_digit())
}

// Do not throw away a timestamp or id the user supplied. Require two
// words so punctuation alone cannot suggest a matching message.
pub(crate) fn partial_message(query: &str) -> Option<&str> {
    if query.len() > crate::segment::MAX_PASSAGE_BYTES
        || !query.is_ascii()
        || has_digit(query)
        || query.contains(['\r', '\n'])
    {
        return None;
    }
    query
        .split_ascii_whitespace()
        .filter(|s| s.bytes().any(|b| b.is_ascii_alphabetic()))
        .nth(1)?;
    Some(query)
}

pub(crate) fn matches_message(text: &str, query: &str) -> bool {
    text.lines().any(|line| {
        let mut expected = query.split_ascii_whitespace();
        line.is_ascii()
            && !line.contains('\r')
            && has_digit(line)
            && line
                .split_ascii_whitespace()
                .filter(|s| !has_digit(s))
                .all(|s| expected.next().is_some_and(|q| s.eq_ignore_ascii_case(q)))
            && expected.next().is_none()
    })
}

/// Term counts for one passage, sorted for deterministic serialisation.
pub fn term_counts(text: &str) -> BTreeMap<String, u32> {
    counts(tokenize(text).chain(fragments(text)))
}

fn counts(terms: impl Iterator<Item = String>) -> BTreeMap<String, u32> {
    terms.fold(BTreeMap::new(), |mut m, t| {
        *m.entry(t).or_insert(0) += 1;
        m
    })
}

type Posting<'a> = (&'a [(usize, u32)], u32);

fn in_all(lists: &[Posting<'_>], id: usize) -> bool {
    lists.iter().all(|&(list, min)| {
        list.binary_search_by_key(&id, |(i, _)| *i)
            .is_ok_and(|pos| list[pos].1 >= min)
    })
}

/// BM25 scorer over a fixed passage collection.
pub struct Bm25<'a> {
    postings: HashMap<Cow<'a, str>, Vec<(usize, u32)>>,
    lengths: Vec<f64>,
    avg_len: f64,
}

// Keep offsets and a cheap rejection key for verified sections. Non-ASCII
// words always need full case folding, even for an ASCII query (e.g. K).
pub(crate) type WordSpans = OnceLock<Box<[(u16, u16, u16)]>>;

fn ascii_key(word: &[u8]) -> u16 {
    let first = word[0].to_ascii_lowercase();
    let last = word[word.len() - 1].to_ascii_lowercase();
    let length = u16::try_from(word.len() % 64).expect("six bits");
    (u16::from(first) << 6) | ((u16::from(last) ^ (length * 17)) & 63)
}

// A key can only reject an ASCII word. Unicode and hash collisions still
// go through full case folding and exact comparison.
pub(crate) struct WordFilter([bool; 128 * 64]);

impl WordFilter {
    pub(crate) fn new<'a>(terms: impl Iterator<Item = &'a str>) -> Self {
        let mut keys = [false; 128 * 64];
        for term in terms.filter(|s| !s.is_empty() && s.is_ascii()) {
            keys[usize::from(ascii_key(term.as_bytes()))] = true;
        }
        Self(keys)
    }

    pub(crate) fn allows(&self, key: u16) -> bool {
        key == 0 || self.0[usize::from(key)]
    }
}

pub(crate) fn visit_words(text: &str, mut visit: impl FnMut(usize, usize, u16)) {
    if text.is_ascii() {
        let mut start = 0;
        for (end, b) in text.bytes().enumerate() {
            if !b.is_ascii_alphanumeric() {
                if end > start {
                    visit(start, end, ascii_key(&text.as_bytes()[start..end]));
                }
                start = end + 1;
            }
        }
        if start < text.len() {
            visit(start, text.len(), ascii_key(&text.as_bytes()[start..]));
        }
    } else {
        for r in token_ranges(text) {
            let term = &text[r.clone()];
            let key = if term.is_ascii() {
                ascii_key(term.as_bytes())
            } else {
                0
            };
            visit(r.start, r.end, key);
        }
    }
}

impl<'a> Bm25<'a> {
    /// Builds postings borrowing the collection's term strings.
    pub fn new(passages: impl IntoIterator<Item = &'a BTreeMap<String, u32>>) -> Self {
        Self::build(passages, Cow::Borrowed)
    }

    // A Store owns both the source index and its scorer, so the scorer must
    // own its keys. Copy each distinct term only once.
    pub(crate) fn owned<'t>(passages: impl IntoIterator<Item = &'t BTreeMap<String, u32>>) -> Self {
        Self::build(passages, |term| Cow::Owned(term.to_owned()))
    }

    fn build<'t>(
        passages: impl IntoIterator<Item = &'t BTreeMap<String, u32>>,
        key: impl Fn(&'t str) -> Cow<'a, str>,
    ) -> Self {
        let mut postings: HashMap<_, Vec<_>> = HashMap::new();
        let mut lengths = Vec::new();
        for (index, terms) in passages.into_iter().enumerate() {
            let mut length = 0.0;
            for (term, &tf) in terms {
                if !term.starts_with('#') {
                    length += f64::from(tf);
                }
                if let Some(list) = postings.get_mut(term.as_str()) {
                    list.push((index, tf));
                } else {
                    postings.insert(key(term), vec![(index, tf)]);
                }
            }
            lengths.push(length);
        }
        let avg_len = if lengths.is_empty() {
            0.0
        } else {
            lengths.iter().sum::<f64>() / lengths.len() as f64
        };
        Self {
            postings,
            lengths,
            avg_len,
        }
    }

    // One question over a bounded, transient neighborhood. Preserve full
    // document lengths for BM25 without indexing unrelated vocabulary.
    pub(crate) fn neighborhood(
        query: &str,
        passages: &[&str],
        spans: &[&WordSpans],
    ) -> crate::Result<Vec<(usize, f64)>> {
        if !spans.is_empty()
            && (spans.len() != passages.len()
                || passages.iter().any(|s| s.len() > usize::from(u16::MAX)))
        {
            return Err(crate::Error::Invalid("invalid section token bounds".into()));
        }
        // Token counting dominates large neighborhoods. Keep small batches
        // inline and merge contiguous shards in order before computing IDF.
        let bytes: usize = passages.iter().map(|text| text.len()).sum();
        let workers = (bytes / (256 << 10)).clamp(1, 4);
        let workers = if workers > 1 {
            std::thread::available_parallelism().map_or(1, |n| workers.min(n.get()))
        } else {
            1
        };
        let width = passages.len().div_ceil(workers).max(1);
        let mut counts = std::thread::scope(|scope| -> crate::Result<_> {
            let mut jobs = Vec::new();
            let (first, rest) = passages.split_at(width.min(passages.len()));
            for (i, part) in rest.chunks(width).enumerate() {
                jobs.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            Self::neighborhood_counts(query, part, (i + 1) * width, spans)
                        })
                        .map_err(crate::error::io_at("neighborhood scorer"))?,
                );
            }
            let mut counts = Self::neighborhood_counts(query, first, 0, spans);
            for job in jobs {
                let shard = job
                    .join()
                    .map_err(|_| crate::Error::Invalid("neighborhood scorer failed".into()))?;
                counts.lengths.extend(shard.lengths);
                for (term, rows) in shard.postings {
                    counts.postings.entry(term).or_default().extend(rows);
                }
            }
            Ok(counts)
        })?;
        counts.avg_len = counts.lengths.iter().sum::<f64>() / counts.lengths.len().max(1) as f64;
        Ok(counts.words(query))
    }

    fn neighborhood_counts(
        query: &str,
        passages: &[&str],
        base: usize,
        spans: &[&WordSpans],
    ) -> Self {
        let mut postings: HashMap<_, Vec<(usize, u32)>> = tokenize(query)
            .map(|word| (Cow::<str>::Owned(word), Vec::new()))
            .collect();
        let mut lengths = vec![0.; passages.len()];
        let filter = WordFilter::new(postings.keys().map(AsRef::as_ref));
        let mut word = String::new();
        for (i, text) in passages.iter().enumerate() {
            let mut record = |start: usize, end: usize, key: u16| {
                if key != 0 {
                    if !filter.allows(key) {
                        return;
                    }
                    word.clear();
                    word.push_str(&text[start..end]);
                    word.make_ascii_lowercase();
                } else {
                    word = text[start..end].to_lowercase();
                }
                if let Some(list) = postings.get_mut(word.as_str()) {
                    if let Some((_, n)) = list.last_mut().filter(|(row, _)| *row == base + i) {
                        *n += 1;
                    } else {
                        list.push((base + i, 1));
                    }
                }
            };
            if let Some(slot) = spans.get(base + i) {
                let words = slot.get_or_init(|| {
                    let mut words = Vec::new();
                    visit_words(text, |start, end, key| {
                        words.push((
                            u16::try_from(start).expect("section offset"),
                            u16::try_from(end).expect("section end"),
                            key,
                        ));
                    });
                    words.into_boxed_slice()
                });
                lengths[i] = words.len() as f64;
                for &(start, end, key) in words {
                    record(usize::from(start), usize::from(end), key);
                }
            } else {
                let mut count = 0_u32;
                visit_words(text, |start, end, key| {
                    count += 1;
                    record(start, end, key);
                });
                lengths[i] = f64::from(count);
            }
        }
        Self {
            postings,
            lengths,
            avg_len: 0.,
        }
    }

    /// Scores matching passages, best first, ties broken by passage index.
    /// Identifier results are bounded, unverified candidates. Use
    /// [`crate::Store::query`] for verified hits and cap diagnostics.
    pub fn rank(&self, query: &str) -> Vec<(usize, f64)> {
        self.rank_live(query, usize::MAX, |_| true).0
    }

    // The same postings support ordered message searches without adding
    // stored terms. Check the rarest list backwards for later occurrences.
    pub(crate) fn later_candidates(
        &self,
        message: &str,
        eligible: impl Fn(usize) -> bool,
        limit: usize,
    ) -> Vec<usize> {
        let terms = counts(tokenize(message));
        let Some(lists) = self.lists(terms) else {
            return vec![];
        };
        let Some(&(first, required)) = lists.first() else {
            return vec![];
        };
        first
            .iter()
            .rev()
            .take(MAX_POSTING_PROBES / lists.len())
            .filter(|&&(id, tf)| tf >= required && in_all(&lists[1..], id) && eligible(id))
            .take(limit)
            .map(|&(id, _)| id)
            .collect()
    }

    fn lists(&self, terms: BTreeMap<String, u32>) -> Option<Vec<Posting<'_>>> {
        let mut lists = Vec::new();
        for (term, required) in terms {
            let list = self.postings.get(term.as_str())?;
            lists.push((list.as_slice(), required));
        }
        lists.sort_by_key(|(list, _)| list.len());
        Some(lists)
    }

    pub(crate) fn rank_live(
        &self,
        query: &str,
        limit: usize,
        live: impl Fn(usize) -> bool,
    ) -> (Vec<(usize, f64)>, bool) {
        if !identifier(query) {
            let mut ranked = self.words(query);
            ranked.retain(|&(i, _)| live(i));
            return (ranked, false);
        }
        if query.len() > crate::segment::MAX_PASSAGE_BYTES {
            return (vec![], false);
        }
        let Some(lists) = self.lists(counts(fragments(query))) else {
            return (vec![], false);
        };
        // Charge one probe per gram per row even on early rejection. This
        // bounds work when common grams rarely coincide in a live passage.
        let scan = MAX_POSTING_PROBES / lists.len();
        let mut matches = Vec::new();
        let (first, required) = lists[0];
        for &(id, tf) in first.iter().take(scan) {
            if tf >= required && live(id) && in_all(&lists[1..], id) {
                if matches.len() == limit {
                    return (matches, true);
                }
                matches.push((id, 1.0));
            }
        }
        (matches, first.len() > scan)
    }

    fn words(&self, query: &str) -> Vec<(usize, f64)> {
        let mut terms: Vec<String> = tokenize(query).collect();
        terms.sort();
        terms.dedup();
        let n = self.lengths.len() as f64;
        let mut scores = HashMap::new();
        // Visit terms in the same order for every passage to preserve f64 sums.
        for term in terms {
            let Some(list) = self.postings.get(term.as_str()) else {
                continue;
            };
            let df = list.len() as f64;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
            for &(index, tf) in list {
                let tf = f64::from(tf);
                let norm =
                    BM25_K1 * (1.0 - BM25_B + BM25_B * self.lengths[index] / self.avg_len.max(1.0));
                *scores.entry(index).or_insert(0.0) += idf * tf * (BM25_K1 + 1.0) / (tf + norm);
            }
        }
        let mut ranked: Vec<_> = scores
            .into_iter()
            .filter(|(_, score)| *score > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_lowercase_alnum() {
        let tokens: Vec<_> = tokenize("Disk-full ERROR on node_7!").collect();
        assert_eq!(tokens, ["disk", "full", "error", "on", "node", "7"]);
    }

    #[test]
    fn neighborhood_matches_indexed_scores_across_scripts() {
        let docs = [
            "CAR car 車庫には猫",
            "ΟΔΟΣ İSTANBUL 車庫",
            "",
            "other 車",
            "CAR, car_Car!7",
            "  ;;car\nCAR",
            "one-12/TWO",
            "CAR\0car",
            "\u{212A}elvin kelvin KELVIN curb cor car",
        ];
        let counts = docs.map(|text| counts(tokenize(text)));
        let query = "Car 車庫 猫 ΟΔΟΣ İSTANBUL";
        assert_eq!(
            Bm25::neighborhood(query, &docs, &[]).unwrap(),
            Bm25::new(&counts).rank(query)
        );
        let slots = docs.map(|_| WordSpans::new());
        let spans = slots.each_ref();
        for q in [
            query,
            "7 TWO",
            "car",
            "車庫",
            "İSTANBUL",
            "kelvin",
            "\u{212A}elvin",
        ] {
            assert_eq!(
                Bm25::neighborhood(q, &docs, &spans).unwrap(),
                Bm25::new(&counts).rank(q)
            );
            assert_eq!(
                Bm25::neighborhood(q, &docs, &spans).unwrap(),
                Bm25::neighborhood(q, &docs, &[]).unwrap()
            );
        }
        assert!(Bm25::neighborhood(query, &docs, &spans[1..]).is_err());
    }

    #[test]
    fn large_neighborhood_keeps_global_lengths_and_document_ids() {
        let padding = " ".repeat(1 << 20);
        let docs = [
            "Cobalt 車庫 cobalt",
            "skip",
            "İSTANBUL cobalt",
            &padding,
            "車庫",
            "car",
            "車庫",
        ];
        let query = "COBALT 車庫 İstanbul";
        let counts: Vec<_> = docs.iter().map(|text| counts(tokenize(text))).collect();
        assert_eq!(
            Bm25::neighborhood(query, &docs, &[]).unwrap(),
            Bm25::new(&counts).rank(query)
        );
    }

    #[test]
    fn partial_messages_keep_order_punctuation_and_supplied_numbers() {
        let query = partial_message("WARN  worker: paused").unwrap();
        assert!(matches_message("warn\tworker: pid=42 PAUSED\r\n", query));
        for other in [
            "warn worker: 42 not paused",
            "warn worker 42 paused",
            "warn 42 paused worker:",
            "warn worker:\n42 paused",
        ] {
            assert!(!matches_message(other, query));
        }
        for explicit in [
            "WARN worker: 42 paused",
            "WARN\npaused",
            "容量不足",
            "WARN --",
        ] {
            assert_eq!(partial_message(explicit), None);
        }
    }

    #[test]
    fn ranks_matching_passages_first_and_drops_non_matches() {
        let docs = [
            term_counts("the cache warmed up"),
            term_counts("disk full on volume two, disk alarm"),
            term_counts("disk check passed"),
        ];
        let ranked = Bm25::new(&docs).rank("disk full");
        let order: Vec<_> = ranked.iter().map(|(index, _)| *index).collect();
        assert_eq!(order, [1, 2]);
    }

    #[test]
    fn repeated_queries_preserve_scores_and_passage_order_on_ties() {
        let docs = [
            "alpha beta beta",
            "!!!",
            "alpha beta beta",
            "beta gamma gamma",
        ]
        .map(term_counts);
        let bm25 = Bm25::owned(&docs);
        // Four passages including the empty token list. All matches have
        // length 3, the mean is 9/4, and alpha and beta occur in 2 and 3.
        let norm = BM25_K1 * (1.0 - BM25_B + BM25_B * 3.0 / 2.25);
        let alpha = 2.0_f64.ln() * (BM25_K1 + 1.0) / (1.0 + norm);
        let beta_idf = (1.5_f64 / 3.5 + 1.0).ln();
        let both = alpha + beta_idf * 2.0 * (BM25_K1 + 1.0) / (2.0 + norm);
        let beta = beta_idf * (BM25_K1 + 1.0) / (1.0 + norm);
        let expected = [(0, both), (2, both), (3, beta)];
        assert_eq!(bm25.rank("BETA alpha beta"), expected);
        assert_eq!(bm25.rank("missing"), []);
        assert_eq!(bm25.rank("alpha beta"), expected);
    }

    #[test]
    fn common_gram_scan_is_bounded_and_skips_inactive_rows() {
        let one = term_counts("A-1");
        let index = Bm25::new(std::iter::repeat_n(&one, MAX_POSTING_PROBES + 1));
        assert_eq!(
            index.rank_live("A-1", 1, |i| i == MAX_POSTING_PROBES),
            (vec![], true)
        );
        assert_eq!(index.rank_live("A-1", 1, |i| i > 0), (vec![(1, 1.0)], true));
    }

    #[test]
    fn empty_query_or_collection_yields_nothing() {
        let docs = [term_counts("alpha")];
        assert_eq!(Bm25::new(&docs).rank("  "), []);
        assert_eq!(Bm25::new(std::iter::empty()).rank("alpha"), []);
    }
}
