//! Per-worker diagnostics. Only positioned file reads count as I/O, so a
//! cached QZI bucket, decompression and verification stay outside the span.
use super::Result;
use qzt::ReadAt;
use serde::Serialize;
use std::{
    cell::Cell,
    fs::File,
    time::{Duration, Instant},
};

pub(super) struct Source(#[cfg(unix)] File, #[cfg(windows)] std::sync::Mutex<File>);

impl From<File> for Source {
    fn from(file: File) -> Self {
        #[cfg(unix)]
        let source = Self(file);
        #[cfg(windows)]
        let source = Self(std::sync::Mutex::new(file));
        source
    }
}

#[derive(Default, Clone, Copy)]
struct Reads {
    count: usize,
    bytes: usize,
    wall: Duration,
    longest: Duration,
    cpu: Option<Duration>,
}

thread_local! {
    static READS: Cell<Option<Reads>> = const { Cell::new(None) };
}

// Restore the enclosing scope even if a caller catches an embedder panic.
struct Restore(Option<Reads>);

impl Drop for Restore {
    fn drop(&mut self) {
        READS.set(self.0);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cpu() -> Option<Duration> {
    use rustix::time::{ClockId, clock_gettime};
    clock_gettime(ClockId::ThreadCPUTime).try_into().ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn cpu() -> Option<Duration> {
    None
}

fn elapsed(start: Option<Duration>) -> Option<Duration> {
    cpu()?.checked_sub(start?)
}

impl ReadAt for Source {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let Some(mut reads) = READS.get() else {
            return self.0.read_exact_at(offset, buf);
        };
        let start = Instant::now();
        let before = cpu();
        self.0.read_exact_at(offset, buf)?;
        let active = elapsed(before);
        let wall = start.elapsed();
        reads.count += 1;
        reads.bytes += buf.len();
        reads.wall += wall;
        reads.longest = reads.longest.max(wall);
        reads.cpu = reads.cpu.zip(active).map(|(sum, delta)| sum + delta);
        READS.set(Some(reads));
        Ok(())
    }
}

#[derive(Serialize)]
pub(super) struct Lane {
    start_us: u128,
    wall_us: u128,
    cpu_us: Option<u128>,
    reads: usize,
    read_bytes: usize,
    read_us: u128,
    max_read_us: u128,
    // Off-CPU during read includes preemption in the syscall. Outside
    // read it includes lock waits. Neither is a device service timer.
    read_wait_us: Option<u128>,
    other_wait_us: Option<u128>,
}

pub(super) fn launch() -> Option<Instant> {
    std::env::var_os("MEMORY_PAGER_TRACE_SEARCH")
        .is_some_and(|v| v == "1")
        .then(Instant::now)
}

pub(super) fn measure<T>(
    launch: Option<Instant>,
    run: impl FnOnce() -> Result<T>,
) -> Result<(T, Option<Lane>)> {
    let Some(launch) = launch else {
        return Ok((run()?, None));
    };
    let start = Instant::now();
    let before = cpu();
    let _restore = Restore(READS.replace(Some(Reads {
        cpu: Some(Duration::ZERO),
        ..Reads::default()
    })));
    let result = run();
    let reads = READS.get().expect("active worker");
    let active = elapsed(before);
    let wall = start.elapsed();
    let read_wait = reads.cpu.map(|t| reads.wall.saturating_sub(t));
    let lane = Lane {
        start_us: start.duration_since(launch).as_micros(),
        wall_us: wall.as_micros(),
        cpu_us: active.map(|t| t.as_micros()),
        reads: reads.count,
        read_bytes: reads.bytes,
        read_us: reads.wall.as_micros(),
        max_read_us: reads.longest.as_micros(),
        read_wait_us: active.and(read_wait).map(|t| t.as_micros()),
        other_wait_us: active
            .zip(read_wait)
            .map(|(t, wait)| wall.saturating_sub(t + wait).as_micros()),
    };
    Ok((result?, Some(lane)))
}
