//! Decode only chunks required by the candidate bitmap. The search thread
//! still owns block verification, optional lookahead and ordered delivery.
use super::{Archive, BLOCK, Error, Result, io_at, position};
use qzt::RangeReadReport;
use std::{
    collections::VecDeque,
    ops::Range,
    sync::mpsc::{Receiver, sync_channel},
    thread,
};

const MIN_CANDIDATES: usize = 32;
const MAX_WORKERS: usize = 4;
const PARALLEL_PAYLOAD: usize = 48 << 20;

// pre.9 holds compressed input, a decoded chunk and the range output.
// A multi-chunk job can also retain less than a block of earlier output
// and its last decoded chunk. Decoder scratch and the caller are separate.
pub(super) fn worker_limit(peak: usize) -> usize {
    (PARALLEL_PAYLOAD / (peak + 2 * BLOCK)).clamp(1, MAX_WORKERS)
}

#[test]
fn wide_chunks_limit_parallel_payloads() {
    assert_eq!(worker_limit((2 + 2 * 4) << 20), 4);
    assert_eq!(worker_limit((3 + 2 * 8) << 20), 2);
    assert_eq!(worker_limit((1 + 2 * 16) << 20), 1);
    assert_eq!(worker_limit((18 + 2 * 16) << 20), 1);
}

impl Archive {
    // pre.9 exposes the validated chunk table. Keep decoding and payload
    // verification inside QZT, even when we need only part of a chunk.
    fn chunk(&self, pos: usize) -> Result<Range<usize>> {
        let chunks = &self.source.skeleton_details().chunk_entries;
        let n = chunks.partition_point(|c| c.logical_offset <= pos as u64);
        let c = chunks[..n]
            .last()
            .ok_or_else(|| Error::Invalid("missing archive chunk".into()))?;
        let end = c
            .logical_offset
            .checked_add(c.uncompressed_size)
            .filter(|&end| end > pos as u64 && end <= self.source_bytes())
            .ok_or_else(|| Error::Invalid("invalid archive chunk".into()))?;
        Ok(position(c.logical_offset)?..position(end)?)
    }

    fn decode(&self, range: &Range<usize>) -> qzt::Result<RangeReadReport> {
        self.source
            .read_range_with_metrics(range.start as u64, range.len() as u64)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Prefetch {
    Off,
    Literal,
    Neighborhood { max_workers: usize },
}

// The semantic caller has already included both context edges. Unlike a
// literal match with conditional lookahead, it knows every required block.
// QZT still authenticates every touched chunk, but returns only this span.
fn trim_to_blocks(range: &mut Range<usize>, offsets: &[usize]) -> Result<()> {
    let first = offsets.partition_point(|&offset| offset + BLOCK <= range.start);
    let last = offsets.partition_point(|&offset| offset < range.end);
    if first >= last {
        return Err(Error::Invalid("empty semantic read plan".into()));
    }
    range.start = range.start.max(offsets[first]);
    range.end = range.end.min(offsets[last - 1] + BLOCK);
    Ok(())
}

#[test]
fn trim_preserves_crossing_blocks_and_shared_chunk() {
    let required = [BLOCK, 2 * BLOCK, 7 * BLOCK];
    let mut left = 0..(2 * BLOCK + 5);
    let mut right = left.end..(11 * BLOCK);
    trim_to_blocks(&mut left, &required).unwrap();
    trim_to_blocks(&mut right, &required).unwrap();
    assert_eq!(left, BLOCK..(2 * BLOCK + 5));
    assert_eq!(right, left.end..8 * BLOCK);
    assert!(trim_to_blocks(&mut (3 * BLOCK..5 * BLOCK), &required).is_err());
}

pub(super) struct Reads<'a> {
    pub(super) archive: &'a Archive,
    pending: &'a [Range<usize>],
    lanes: VecDeque<Receiver<qzt::Result<RangeReadReport>>>,
}

impl Reads<'_> {
    pub(super) fn stripe(
        archive: &Archive,
        offsets: &[usize],
        mut covered: usize,
        prefetch: Prefetch,
        visit: impl FnOnce(&mut Reads<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut plan = Vec::new();
        // Only budget extra threads when the OS reports spare parallelism.
        let limit = match prefetch {
            Prefetch::Off => 1,
            Prefetch::Literal => archive.worker_limit,
            Prefetch::Neighborhood { max_workers } => archive.worker_limit.min(max_workers),
        };
        let workers = if limit > 1 && offsets.len() >= MIN_CANDIDATES {
            thread::available_parallelism().map_or(1, |n| n.get().min(limit))
        } else {
            1
        };
        if workers > 1 {
            let size = position(archive.source_bytes())?;
            for &offset in offsets {
                if covered < offset {
                    // A crossing read from before a gap may need just this
                    // leading chunk. Keep it separate so the window never
                    // retains more than one chunk past the requested end.
                    let head = archive.chunk(offset)?;
                    covered = offset;
                    if head.start < offset {
                        covered = head.end;
                        plan.push(head);
                    }
                }
                let end = (offset + BLOCK).min(size);
                if covered < end {
                    let last = archive.chunk(end - 1)?.end;
                    plan.push(covered..last);
                    covered = last;
                }
            }
            if plan.len() == 1 {
                plan.clear();
            } else if matches!(prefetch, Prefetch::Neighborhood { .. }) {
                for range in &mut plan {
                    trim_to_blocks(range, offsets)?;
                }
            }
        }
        thread::scope(|scope| {
            // Each lane can hold one report. Dropping the receivers inside
            // the scope unblocks every sender on callback or integrity errors.
            let mut reads = Reads {
                archive,
                pending: &plan,
                lanes: VecDeque::new(),
            };
            for lane in 0..workers.min(plan.len()) {
                let jobs = plan.iter().skip(lane).step_by(workers);
                let (tx, rx) = sync_channel(0);
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        for range in jobs {
                            let report = archive.decode(range);
                            let failed = report.is_err();
                            if tx.send(report).is_err() || failed {
                                break;
                            }
                        }
                    })
                    .map_err(io_at("archive decoder"))?;
                reads.lanes.push_back(rx);
            }
            visit(&mut reads)?;
            if !reads.pending.is_empty() {
                return Err(Error::Invalid("unconsumed archive reads".into()));
            }
            Ok(())
        })
    }

    pub(super) fn next(&mut self, start: usize, end: usize) -> Result<(usize, RangeReadReport)> {
        if let Some((range, rest)) = self.pending.split_first()
            && range.start <= start
        {
            if start >= range.end {
                return Err(Error::Invalid("out-of-order archive read".into()));
            }
            let report = self.lanes[0]
                .recv()
                .map_err(|_| Error::Invalid("archive decoder disconnected".into()))??;
            self.lanes.rotate_left(1);
            self.pending = rest;
            return Ok((start - range.start, report));
        }
        // A conditional crossing read can span a gap and reach a queued
        // chunk. Stop at that chunk and consume it on the next iteration.
        let mut stop = self.archive.chunk(end - 1)?.end;
        if let Some(range) = self.pending.first() {
            stop = stop.min(range.start);
        }
        Ok((0, self.archive.decode(&(start..stop))?))
    }
}
