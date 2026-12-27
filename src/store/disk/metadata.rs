//! Passage records for the disposable index. Document ordinals refer to the
//! already validated QZT Document Index. Integers are little-endian.
use super::{Index, Layer, MAX_INDEX, MAX_TERMS, PassageRecord, Result, bound, invalid, segment};
use crate::evidence::EvidenceRef;
use std::collections::HashMap;

// Document ordinal, offset, length, checksum and distinct term count.
pub(super) const ROW_HEADER: usize = 2 + 4 + 2 + 32 + 2;
// Per source byte, allow three four-byte lowercase scalars (also covers
// overlapping CJK pairs), one '#xyz' fragment and two five-byte term headers.
const TERM_BYTES_PER_BYTE: usize = 3 * 4 + 4;
pub(super) const MAX_ROW: usize =
    ROW_HEADER + segment::MAX_PASSAGE_BYTES * (TERM_BYTES_PER_BYTE + 2 * 5);

fn short(value: usize) -> Result<[u8; 2]> {
    Ok(u16::try_from(value)
        .map_err(|_| invalid("field too large"))?
        .to_le_bytes())
}

pub(super) fn encode(index: &Index) -> Result<Vec<u8>> {
    let ordinals: HashMap<_, _> = index
        .documents
        .iter()
        .enumerate()
        .map(|(i, d)| (d.doc_id.as_str(), i))
        .collect();
    let mut out = Vec::new();
    for passage in &index.passages {
        let r = &passage.evidence;
        out.extend(short(ordinals[r.doc_id.as_str()])?);
        out.extend(
            u32::try_from(r.offset)
                .map_err(|_| invalid("offset"))?
                .to_le_bytes(),
        );
        out.extend(
            u16::try_from(r.length)
                .map_err(|_| invalid("length"))?
                .to_le_bytes(),
        );
        out.extend(r.blake3);
        out.extend(short(passage.terms.len())?);
        for (term, &tf) in &passage.terms {
            // Most terms occur once. A zero length tag introduces a wide
            // length and frequency so long words and repeated grams are exact.
            if let (1, Ok(len)) = (tf, u8::try_from(term.len())) {
                out.push(len);
            } else {
                out.push(0);
                out.extend(short(term.len())?);
                out.extend(short(tf as usize)?);
            }
            out.extend_from_slice(term.as_bytes());
        }
        bound(out.len(), MAX_INDEX)?;
    }
    Ok(out)
}

fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
    let (bytes, rest) = input
        .split_first_chunk::<N>()
        .ok_or_else(|| invalid("truncated metadata"))?;
    *input = rest;
    Ok(*bytes)
}

fn read_short(input: &mut &[u8]) -> Result<u16> {
    Ok(u16::from_le_bytes(take(input)?))
}

pub(super) fn decode(mut input: &[u8], layer: &Layer, rows: usize) -> Result<Vec<PassageRecord>> {
    let mut passages = Vec::with_capacity(rows);
    let mut end = 0;
    let mut terms_left = MAX_TERMS;
    for _ in 0..rows {
        let doc = layer
            .documents
            .get(usize::from(read_short(&mut input)?))
            .ok_or_else(|| invalid("unknown document ordinal"))?;
        let offset = u64::from(u32::from_le_bytes(take(&mut input)?));
        let length = read_short(&mut input)?;
        let evidence = EvidenceRef {
            container_id: layer.evidence.container_id,
            doc_id: doc.doc_id.clone(),
            offset,
            length: u64::from(length),
            blake3: take(&mut input)?,
        };
        if evidence.length == 0
            || evidence.length > segment::MAX_PASSAGE_BYTES as u64
            || evidence.offset < end
            || !doc.contains(&evidence)
        {
            return Err(invalid("invalid passage"));
        }
        end = evidence.end().ok_or_else(|| invalid("range overflow"))?;
        let count = usize::from(read_short(&mut input)?);
        // At most one lexical token and one fragment can start at each byte.
        if count > 2 * usize::from(length) || count > terms_left {
            return Err(invalid("invalid term count"));
        }
        terms_left -= count;
        let mut term_bytes = usize::from(length) * TERM_BYTES_PER_BYTE;
        let mut terms = Vec::with_capacity(count);
        for _ in 0..count {
            let [tag] = take(&mut input)?;
            let (len, tf) = if tag == 0 {
                (read_short(&mut input)?, read_short(&mut input)?)
            } else {
                (u16::from(tag), 1)
            };
            if len == 0 || usize::from(len) > term_bytes || tf == 0 || tf > length {
                return Err(invalid("invalid term"));
            }
            term_bytes -= usize::from(len);
            let bytes = input
                .split_off(..usize::from(len))
                .ok_or_else(|| invalid("truncated term"))?;
            let term = std::str::from_utf8(bytes).map_err(|_| invalid("non-UTF-8 term"))?;
            if terms
                .last()
                .is_some_and(|(prev, _): &(String, u32)| prev.as_str() >= term)
            {
                return Err(invalid("unsorted or duplicate term"));
            }
            terms.push((term.to_owned(), u32::from(tf)));
        }
        passages.push(PassageRecord {
            evidence,
            terms: terms.into_iter().collect(),
        });
    }
    if !input.is_empty() {
        return Err(invalid("trailing passage metadata"));
    }
    Ok(passages)
}
