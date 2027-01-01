//! Decode only chunks required by the candidate bitmap. Literal search
//! owns its verification and lookahead. Semantic lanes verify whole blocks.
use super::{Archive, BLOCK, Error, Result, Work, io_at, position, timing};
use qzt::RangeReadReport;
use std::{
    collections::VecDeque,
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::Instant,
};

const MIN_CANDIDATES: usize = 32;
const MAX_WORKERS: usize = 4;
const PARALLEL_PAYLOAD: usize = 48 << 20;

// QZT holds compressed input, a decoded chunk and the range output.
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
    // QZT exposes the validated chunk table. Keep decoding and payload
    // verification inside QZT, even when we need only part of a chunk.
    pub(super) fn chunk(&self, pos: usize) -> Result<Range<usize>> {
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
        covered: usize,
        prefetch: Prefetch,
        visit: impl FnOnce(&mut Reads<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut plan = Vec::new();
        // Only budget extra threads when the OS reports spare parallelism.
        let limit = match prefetch {
            Prefetch::Off => 1,
            Prefetch::Literal => worker_limit(archive.chunk_peak),
        };
        let workers = if limit > 1 && offsets.len() >= MIN_CANDIDATES {
            thread::available_parallelism().map_or(1, |n| n.get().min(limit))
        } else {
            1
        };
        if workers > 1 {
            plan = ranges(archive, offsets, covered)?;
            if plan.len() == 1 {
                plan.clear();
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

fn ranges(archive: &Archive, offsets: &[usize], mut covered: usize) -> Result<Vec<Range<usize>>> {
    let mut plan = Vec::new();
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

    Ok(plan)
}

#[derive(Default, serde::Serialize)]
pub(super) struct DecodeTiming {
    lanes: Vec<timing::Lane>,
    jobs: usize,
    workers: usize,
    planned_payload_bytes: usize,
    parallel_us: u128,
    decoder_sum_us: u128,
    slowest_job_us: u128,
    join_us: u128,
    verify_us: u128,
}

// At most one job is in flight per lane. Charging the largest simultaneous
// jobs covers every schedule, even if the slowest decoder finishes last.
fn decoder_budget(costs: impl Iterator<Item = usize>, lanes: usize) -> (usize, usize) {
    let mut total = 0;
    let mut workers = 0;
    for cost in costs.take(lanes.min(8)) {
        if workers > 0 && total + cost > PARALLEL_PAYLOAD {
            break;
        }
        total += cost;
        workers += 1;
    }
    (workers, total)
}

#[test]
fn semantic_lanes_charge_the_largest_simultaneous_payloads() {
    let mib = 1 << 20;
    let plan = |costs: &[usize], lanes| decoder_budget(costs.iter().map(|n| n * mib), lanes);
    assert_eq!(plan(&[6; 12], 12), (8, 48 * mib));
    assert_eq!(plan(&[25, 16, 8, 1], 8), (2, 41 * mib));
    assert_eq!(plan(&[6; 8], 2), (2, 12 * mib));
    assert_eq!(plan(&[50, 1], 8), (1, 50 * mib));
}

// Verify whole blocks on the lane that already owns their bytes. A split
// block must wait for its other fragments before checking the catalog hash.
struct Fragment {
    start: usize,
    bytes: Vec<u8>,
}

impl Fragment {
    fn new(archive: &Archive, start: usize, bytes: Vec<u8>, size: usize) -> Result<Self> {
        if start.is_multiple_of(BLOCK) && bytes.len() == BLOCK.min(size - start) {
            archive.check_blocks(start, &bytes)?;
        }
        Ok(Self { start, bytes })
    }
}

fn semantic_ranges(archive: &Archive, offsets: &[usize]) -> Result<(usize, Vec<Range<usize>>)> {
    let mut decoded = 0;
    let mut spans: Vec<Range<usize>> = Vec::new();
    for mut span in ranges(archive, offsets, 0)? {
        decoded += span.len();
        trim_to_blocks(&mut span, offsets)?;
        // A sparse block often owns two adjacent reads, one on each
        // side of a chunk cut. Join only those parts of the same block.
        // QZT still authenticates both chunks, with no gap or extra work.
        if let Some(head) = spans.last_mut()
            && head.end == span.start
            && head.start / BLOCK == (span.end - 1) / BLOCK
        {
            head.end = span.end;
        } else {
            spans.push(span);
        }
    }
    Ok((decoded, spans))
}

// A semantic query knows the exact verification set. Keep only requested
// fragments so a worker can start its next job immediately.
pub(super) fn neighborhood(
    archive: &Archive,
    offsets: &[usize],
    timing: &mut DecodeTiming,
) -> Result<(Vec<Vec<u8>>, Work)> {
    if offsets.is_empty() {
        return Ok((Vec::new(), Work::default()));
    }
    let chunks = &archive.source.skeleton_details().chunk_entries;
    let size = position(archive.source_bytes())?;
    let (decoded, spans) = semantic_ranges(archive, offsets)?;
    let mut jobs = Vec::with_capacity(spans.len());
    for span in spans {
        let n = chunks.partition_point(|c| c.logical_offset <= span.start as u64);
        let chunk = chunks[..n]
            .last()
            .ok_or_else(|| Error::Invalid("missing archive chunk".into()))?;
        let cost = if span.end as u64 <= chunk.logical_offset + chunk.uncompressed_size {
            // A single-chunk read copies only the requested span into its
            // output. Do not reserve a second full chunk for a short slice.
            position(chunk.compressed_size + chunk.uncompressed_size)? + span.len()
        } else {
            // A crossing read can hold two decoded chunks. Charge the
            // conservative whole-range estimate used by literal search.
            archive.chunk_peak + 2 * BLOCK
        };
        jobs.push((cost, span));
    }
    jobs.sort_unstable_by_key(|&(cost, _)| std::cmp::Reverse(cost));
    // With many small reads the CPU cost per MiB includes many separate
    // frame checks and decoder setups. Additional lanes increase runnable
    // time under load. Allow one more only when it has enough work.
    let lanes = thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let budget = decoded.div_ceil(1 << 20);
    let extra = usize::from(jobs.len() >= (budget + 1) * 4 && decoded > 1 << 20);
    let next = AtomicUsize::new(0);
    timing.jobs = jobs.len();
    (timing.workers, timing.planned_payload_bytes) =
        decoder_budget(jobs.iter().map(|job| job.0), lanes.min(budget + extra));
    let run = || -> Result<_> {
        let mut pieces = Vec::new();
        let mut work = Work::default();
        let (mut active, mut largest) = (0, 0);
        while let Some((_, range)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            let now = Instant::now();
            let report = archive.decode(range)?;
            let elapsed = now.elapsed().as_micros();
            active += elapsed;
            largest = largest.max(elapsed);
            work.record(report.metrics);
            // A common short read already owns exactly the bytes needed by
            // one block. Move that allocation, including at a chunk cut.
            if range.start / BLOCK == (range.end - 1) / BLOCK {
                pieces.push(Fragment::new(archive, range.start, report.bytes, size)?);
                continue;
            }
            let first = offsets.partition_point(|&b| b + BLOCK <= range.start);
            for &block in &offsets[first..] {
                if block >= range.end {
                    break;
                }
                let start = range.start.max(block);
                let end = range.end.min(block + BLOCK);
                // The caller may have to append the next chunk to a
                // leading fragment. Reserve only the final block size.
                let mut bytes = Vec::with_capacity((block + BLOCK).min(size) - start);
                bytes.extend_from_slice(&report.bytes[start - range.start..end - range.start]);
                pieces.push(Fragment::new(archive, start, bytes, size)?);
            }
        }
        Ok((pieces, work, active, largest))
    };
    let mut pieces = Vec::new();
    let mut work = Work::default();
    let parallel = Instant::now();
    let launch = timing::launch();
    let worker = || timing::measure(launch, run);
    thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        // After vector scoring the busy caller often stalls with a chunk
        // still assigned. Let it sleep during parallel decode, keeping the
        // same cap on live payloads. A single lane stays inline.
        let inline = timing.workers == 1;
        for _ in usize::from(inline)..timing.workers {
            handles.push(
                thread::Builder::new()
                    .spawn_scoped(scope, worker)
                    .map_err(io_at("semantic decode"))?,
            );
        }
        let here = inline.then(worker);
        let wait = Instant::now();
        let others = handles
            .into_iter()
            .map(thread::ScopedJoinHandle::join)
            .collect::<Vec<_>>();
        if timing.workers > 1 {
            timing.join_us = wait.elapsed().as_micros();
        }
        for result in here.into_iter().map(Ok).chain(others) {
            let ((parts, stats, active, largest), lane) =
                result.map_err(|_| Error::Invalid("semantic decoder failed".into()))??;
            timing.lanes.extend(lane);
            pieces.extend(parts);
            work.decoded_bytes += stats.decoded_bytes;
            work.compressed_bytes += stats.compressed_bytes;
            work.decoded_chunks += stats.decoded_chunks;
            timing.decoder_sum_us += active;
            timing.slowest_job_us = timing.slowest_job_us.max(largest);
        }
        Ok(())
    })?;
    timing.parallel_us = parallel.elapsed().as_micros();
    let start = Instant::now();
    let data = assemble(archive, offsets, pieces)?;
    timing.verify_us = start.elapsed().as_micros();
    Ok((data, work))
}

fn assemble(
    archive: &Archive,
    offsets: &[usize],
    mut pieces: Vec<Fragment>,
) -> Result<Vec<Vec<u8>>> {
    pieces.sort_unstable_by_key(|part| part.start);
    let mut pieces = pieces.into_iter();
    let size = position(archive.source_bytes())?;
    let mut data = Vec::with_capacity(offsets.len());
    for &block in offsets {
        let len = BLOCK.min(size - block);
        // A block wholly inside a chunk already has its own buffer.
        // Only crossing blocks need a second allocation and copy.
        let Fragment { start, mut bytes } = pieces
            .next()
            .ok_or_else(|| Error::Invalid("incomplete semantic block".into()))?;
        if !block.is_multiple_of(BLOCK) || start != block || bytes.len() > len {
            return Err(Error::Invalid("invalid semantic fragment".into()));
        }
        let split = bytes.len() < len;
        while bytes.len() < len {
            let part = pieces
                .next()
                .ok_or_else(|| Error::Invalid("incomplete semantic block".into()))?;
            if part.start != block + bytes.len() || part.bytes.len() > len - bytes.len() {
                return Err(Error::Invalid("invalid semantic fragment".into()));
            }
            bytes.extend_from_slice(&part.bytes);
        }
        if split {
            archive.check_blocks(block, &bytes)?;
        }
        data.push(bytes);
    }
    if pieces.next().is_some() {
        return Err(Error::Invalid("unexpected semantic fragment".into()));
    }
    Ok(data)
}

#[test]
fn semantic_lanes_join_sparse_reads_without_decoding_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let bytes: Vec<u8> = (0_u8..=127).cycle().take(7 * BLOCK).collect();
    std::fs::write(&input, bytes).unwrap();
    let (archive, _) =
        Archive::build_chunked(&input, &dir.path().join("store"), BLOCK / 3, 0).unwrap();
    let offsets = [BLOCK, 3 * BLOCK, 5 * BLOCK];
    let mut timing = DecodeTiming::default();
    let (data, work) = neighborhood(&archive, &offsets, &mut timing).unwrap();
    let mut expected = Work::default();
    for (block, got) in offsets.into_iter().zip(data) {
        let (wanted, cost) = archive.read(block as u64, BLOCK).unwrap();
        assert_eq!(got, wanted);
        expected.decoded_bytes += cost.decoded_bytes;
        expected.decoded_chunks += cost.decoded_chunks;
        expected.compressed_bytes += cost.compressed_bytes;
    }
    assert_eq!(timing.jobs, offsets.len());
    assert_eq!(work.decoded_chunks, expected.decoded_chunks);
    assert_eq!(work.decoded_bytes, expected.decoded_bytes);
    assert_eq!(work.compressed_bytes, expected.compressed_bytes);
}

#[test]
fn semantic_lanes_verify_whole_split_and_short_final_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let size = 16 * BLOCK + 7;
    std::fs::write(&input, vec![b'x'; size]).unwrap();
    let (mut archive, _) = Archive::build_compact(&input, &dir.path().join("store")).unwrap();
    let offsets = [0, BLOCK, 8 * BLOCK, 16 * BLOCK];
    let mut timing = DecodeTiming::default();
    let (data, work) = neighborhood(&archive, &offsets, &mut timing).unwrap();
    assert_eq!(work.decoded_bytes, size as u64);
    assert_eq!(data[3], b"xxxxxxx");
    let split = |a: &Archive, byte| {
        let head = Fragment::new(a, 0, vec![b'x'; BLOCK - 1], size)?;
        let tail = Fragment::new(a, BLOCK - 1, vec![byte], size)?;
        assemble(a, &[0], vec![tail, head])
    };
    assert_eq!(split(&archive, b'x').unwrap()[0], data[0]);
    assert!(split(&archive, b'y').is_err());
    for block in [0, 1, 8, 16] {
        archive.index.hashes[block][0] ^= 1;
        assert!(neighborhood(&archive, &offsets, &mut DecodeTiming::default()).is_err());
        archive.index.hashes[block][0] ^= 1;
    }
}
