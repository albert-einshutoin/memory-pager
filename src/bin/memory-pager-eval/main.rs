//! `memory-pager-eval onecomp`: memory-pager under the conditions of
//! `OneCompression`'s `benchmark/compaction` (formal-v1), DESIGN §7.
//!
//! ```text
//! memory-pager-eval onecomp --output-dir DIR \
//!     [--corpus PATH | --observations N --body-chars N] [--seed N] \
//!     [--context-chars N] [--embedder NAME]... [--paraphrases FILE]
//! ```
//!
//! Writes `result.json` (ids, lengths and hashes; relative ids, no corpus bodies)
//! and `report.md` to `--output-dir`. See `docs/eval/onecomp-formal-v1.md`.

use qzt_onecomp_conditions::{corpus, sha256};
mod compact;
mod measure;
mod queries;
mod report;
mod stats;

use std::error::Error;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command as Process;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use memory_pager::context::DEFAULT_MAX_CANDIDATES;
use memory_pager::embed;
use serde_json::{Value, json};

use crate::corpus::Observation;
use crate::measure::{PathSpec, Settings};
use crate::queries::QuerySet;

/// Reference defaults (`run_benchmark.py`).
const DEFAULT_SEED: u64 = 20_260_829;
const DEFAULT_OBSERVATIONS: usize = 48;
const DEFAULT_BODY_CHARS: usize = 8_000;
const DEFAULT_CONTEXT_CHARS: usize = 24_000;
/// How often a present guard file is checked again.
const GUARD_POLL: Duration = Duration::from_mins(1);

#[derive(Parser)]
#[command(name = "memory-pager-eval", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run DESIGN §7: needle recall and latency under a char budget, on the
    /// observations `OneComp` formal-v1 uses.
    Onecomp(OnecompArgs),
    /// Record and compact one tool transcript, then check replay after reopening.
    Compact(Inputs),
}

#[derive(Args)]
struct Inputs {
    /// Directory for evaluation results; must be new or empty.
    #[arg(long)]
    output_dir: PathBuf,
    /// Directory of real observations (one file each, in path order).
    /// Without it, generated observations are used.
    #[arg(long, conflicts_with_all = ["observations", "body_chars"])]
    corpus: Option<PathBuf>,
    /// Generated observations.
    #[arg(long, default_value_t = DEFAULT_OBSERVATIONS)]
    observations: usize,
    /// Characters per generated observation.
    #[arg(long, default_value_t = DEFAULT_BODY_CHARS)]
    body_chars: usize,
    #[arg(long, default_value_t = DEFAULT_SEED)]
    seed: u64,
    /// Context budget in chars (the `chars` counter).
    #[arg(long, default_value_t = DEFAULT_CONTEXT_CHARS)]
    context_chars: usize,
    /// Before each timed phase, wait while this file exists (another timing
    /// job runs). Repeatable. Only a missing file counts as absent; a path
    /// that cannot be checked (e.g. under a regular file) stops the run.
    #[arg(long = "wait-while-exists")]
    guards: Vec<PathBuf>,
}

#[derive(Args)]
#[allow(clippy::struct_field_names)]
struct OnecompArgs {
    #[command(flatten)]
    inputs: Inputs,
    /// Embedder for a semantic + hybrid path, besides the lexical one.
    /// Repeatable, e.g. `ruri-v3-130m` or the model-free `hash-ngram-v1`.
    #[arg(long = "embedder")]
    embedders: Vec<String>,
    /// Directory with one sub-directory of model files per embedder.
    #[arg(long, env = "MEMORY_PAGER_MODELS")]
    models_dir: Option<PathBuf>,
    /// TSV of paraphrased queries (`id<TAB>needle sha256<TAB>query`).
    #[arg(long)]
    paraphrases: Option<PathBuf>,
    #[arg(long, default_value_t = DEFAULT_MAX_CANDIDATES)]
    max_candidates: usize,
    /// Stop after a verified body contains the entire non-empty query verbatim and fits.
    #[arg(long, conflicts_with = "selection")]
    stop_on_verbatim: bool,
    /// Selection used in the measured assembly (historical runs used all).
    #[arg(long,value_enum,default_value_t=memory_pager::Selection::All)]
    selection: memory_pager::Selection,
    /// Warm ingests after the cold one.
    #[arg(long, default_value_t = 2)]
    ingest_repeats: usize,
    /// Recorded warm passes over each query set.
    #[arg(long, default_value_t = 5)]
    warm_rounds: usize,
}

fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    let inputs = match &cli.command {
        Command::Onecomp(args) => &args.inputs,
        Command::Compact(inputs) => inputs,
    };
    if inputs.corpus.is_none()
        && (inputs.observations == 0
            || inputs.body_chars == 0
            || inputs.observations > 4096
            || inputs.observations.saturating_mul(inputs.body_chars) > 64 << 20)
    {
        return Err(
            "expected 1..4096 observations and positive body length within the store limit".into(),
        );
    }
    if inputs.context_chars == 0 {
        return Err("--context-chars must be positive".into());
    }
    prepare_output_dir(&inputs.output_dir)?;
    match cli.command {
        Command::Onecomp(args) => run(&args),
        Command::Compact(inputs) => compact::run(&inputs),
    }
}

fn run(args: &OnecompArgs) -> Result<(), Box<dyn Error>> {
    if args.max_candidates == 0 {
        return Err("--max-candidates must be positive".into());
    }
    let inputs = &args.inputs;
    let (items, mode, label) = load(inputs)?;
    let mut sets = vec![queries::exact(&items), queries::partial(&items)];
    if let Some(path) = &args.paraphrases {
        sets.push(queries::paraphrases(path, &items)?);
    }
    let settings = Settings {
        context_chars: inputs.context_chars,
        max_candidates: args.max_candidates,
        selection: if args.stop_on_verbatim {
            memory_pager::Selection::Verbatim
        } else {
            args.selection
        },
        ingest_repeats: args.ingest_repeats,
        warm_rounds: args.warm_rounds,
    };
    let work = tempfile::tempdir_in(&inputs.output_dir)?;
    let corpus_dir = work.path().join("corpus");
    write_corpus(&items, &corpus_dir)?;
    let guard = || wait_for_guards(&inputs.guards);
    guard()?;
    let load_before = load_average();
    eprintln!("measuring {} observations ({mode})", items.len());

    let mut paths = vec![measure::run_path(
        &items,
        &corpus_dir,
        work.path(),
        &PathSpec::Lexical,
        &sets,
        settings,
        &guard,
    )?];
    for name in &args.embedders {
        guard()?;
        let started = Instant::now();
        let embedder = embed::load(name, args.models_dir.as_deref())?;
        let load_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let spec = PathSpec::Embedded {
            embedder: embedder.as_ref(),
            load_ms,
        };
        paths.push(measure::run_path(
            &items,
            &corpus_dir,
            work.path(),
            &spec,
            &sets,
            settings,
            &guard,
        )?);
    }

    let result = json!({
        "benchmark": "memory-pager onecomp formal-v1 (DESIGN §7)",
        "reference": {
            "project": "FujitsuResearch/OneCompression benchmark/compaction (formal-v1)",
            "relation": "same observation rules, seed and needles (via qzt PR #353); reference code not vendored",
        },
        "corpus": corpus_json(&items, mode, &label, inputs),
        "query_sets": sets.iter().map(set_json).collect::<Vec<_>>(),
        "settings": settings.to_json(),
        "paths": paths,
        "environment": environment(&load_before, (!inputs.guards.is_empty()).then_some(GUARD_CHECKED)),
    });
    fs::write(
        inputs.output_dir.join("result.json"),
        serde_json::to_string_pretty(&result)? + "\n",
    )?;
    fs::write(inputs.output_dir.join("report.md"), report::render(&result))?;
    // Stores and the corpus copy are reproducible; keep only the reports.
    work.close()?;
    println!("{}", report::render(&result));
    Ok(())
}

fn load(args: &Inputs) -> Result<(Vec<Observation>, &'static str, String), Box<dyn Error>> {
    let Some(path) = &args.corpus else {
        let items = corpus::generated(args.observations, args.body_chars, args.seed);
        return Ok((items, "generated", "generated".to_owned()));
    };
    check_corpus(path)?;
    let items = corpus::from_path(path, args.seed)?;
    // memory-pager stores UTF-8 text only; a lossy decode would be measured
    // against bodies that are not the source bytes.
    if let Some(item) = items
        .iter()
        .find(|item| item.source.as_ref().is_some_and(|s| s.lossy_decoded))
    {
        return Err(format!("{} is not valid UTF-8", item.id).into());
    }
    let label = path
        .file_name()
        .map_or_else(|| "corpus".into(), |n| n.to_string_lossy().into_owned());
    Ok((items, "corpus", label))
}

// The shared sampler follows file symlinks and reads every body into memory.
// Admit only a stable, bounded fixture tree before asking it to sample.
fn check_corpus(root: &Path) -> Result<(), Box<dyn Error>> {
    let mut pending = vec![root.to_owned()];
    let mut remaining = 64_u64 << 20;
    let mut entries = 0;
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() {
            remaining = remaining
                .checked_sub(meta.len())
                .ok_or("corpus exceeds 64 MiB")?;
        } else if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                entries += 1;
                if entries > 8192 {
                    return Err("too many corpus entries".into());
                }
                pending.push(entry?.path());
            }
        } else {
            return Err("corpus requires regular files and directories".into());
        }
    }
    Ok(())
}

/// Writes each body to `dir/<id>` so the store's doc id is the observation id.
fn write_corpus(items: &[Observation], dir: &Path) -> Result<(), Box<dyn Error>> {
    for item in items {
        let relative = Path::new(&item.id);
        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(format!("observation id {:?} is not a relative path", item.id).into());
        }
        let file = dir.join(relative);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(file, &item.body)?;
    }
    Ok(())
}

fn set_json(set: &QuerySet) -> Value {
    json!({
        "set": set.kind.name(),
        "queries": set.queries.len(),
        "query_chars_total": set.queries.iter().map(|q| q.text.chars().count()).sum::<usize>(),
    })
}

fn corpus_json(items: &[Observation], mode: &str, label: &str, args: &Inputs) -> Value {
    let files: Vec<Value> = items
        .iter()
        .map(|item| {
            let mut entry = json!({
                "id": item.id,
                "chars": item.body.chars().count(),
                "needle_chars": item.needle.chars().count(),
                "needle_sha256": sha256::sha256_hex(item.needle.as_bytes()),
            });
            if let Some(source) = &item.source {
                entry["bytes"] = json!(source.bytes);
                entry["sha256"] = json!(source.sha256);
            }
            entry
        })
        .collect();
    let generated = args.corpus.is_none();
    json!({
        "mode": mode,
        "label": label,
        "seed": args.seed,
        "context_chars": args.context_chars,
        "requested_observations": generated.then_some(args.observations),
        "requested_body_chars": generated.then_some(args.body_chars),
        "observations": items.len(),
        "total_chars": items.iter().map(|item| item.body.chars().count()).sum::<usize>(),
        "total_bytes": items.iter().map(|item| item.body.len()).sum::<usize>(),
        "corpus_sha256": corpus::corpus_sha256(items),
        "files": files,
    })
}

/// Refuses to write into a directory that already has files, like the reference.
fn prepare_output_dir(dir: &Path) -> Result<(), Box<dyn Error>> {
    if dir.exists() && fs::read_dir(dir)?.next().is_some() {
        return Err("--output-dir must be new or empty".into());
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

/// Waits while any guard file exists.
fn wait_for_guards(guards: &[PathBuf]) -> Result<(), Box<dyn Error>> {
    loop {
        let mut present = false;
        for guard in guards {
            present |= guard_present(guard)?;
        }
        if !present {
            return Ok(());
        }
        eprintln!("another timing job is running; checking again in 60 s");
        std::thread::sleep(GUARD_POLL);
    }
}

/// Only `NotFound` means absent. Any other stat error (`ENOTDIR`, no
/// permission) leaves the guard unknown, and timing while another job may
/// run would record a figure the report claims was guarded.
fn guard_present(guard: &Path) -> Result<bool, Box<dyn Error>> {
    match fs::metadata(guard) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot check guard {}: {e}", guard.display()).into()),
    }
}

// The helpers below are adapted from albert-einshutoin/qzt,
// examples/onecomp-comparable/main.rs at commit
// 169e21ae77070f8f0f3b382137794e1ee826cb76 (qzt PR #353), MIT OR Apache-2.0,
// used under MIT. memory-pager: added RAM, OS version, features, threads and
// the timing guard.

/// What `--wait-while-exists` checked, phase by phase.
const GUARD_CHECKED: &str = "guard files checked and absent at the start of each ingest (cold and \
     warm), model load, restore pass and query set";

/// Machine facts without host names, user names or paths.
fn environment(load_before: &str, guard: Option<&str>) -> Value {
    let mut features = Vec::new();
    if cfg!(feature = "candle") {
        features.push("candle");
    }
    if cfg!(feature = "accelerate") {
        features.push("accelerate");
    }
    json!({
        "cpu": cpu_name(),
        "logical_cpus": std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
        "memory": memory(),
        "os": std::env::consts::OS,
        "os_version": os_version(),
        "arch": std::env::consts::ARCH,
        "memory_pager_version": env!("CARGO_PKG_VERSION"),
        "rustc": command_line("rustc", &["--version"]).unwrap_or_else(|| "unknown".into()),
        "build_profile": if cfg!(debug_assertions) { "debug (timings not representative)" } else { "release" },
        "features": features,
        "rayon_num_threads": std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "unset".into()),
        "load_average_before": load_before,
        "load_average_after": load_average(),
        "timing_guard": guard.unwrap_or("none"),
    })
}

fn cpu_name() -> String {
    if cfg!(target_os = "macos") {
        return command_line("sysctl", &["-n", "machdep.cpu.brand_string"])
            .unwrap_or_else(|| "unknown".into());
    }
    proc_field("/proc/cpuinfo", "model name").unwrap_or_else(|| "unknown".into())
}

fn memory() -> String {
    if cfg!(target_os = "macos") {
        return command_line("sysctl", &["-n", "hw.memsize"])
            .and_then(|bytes| bytes.parse::<u64>().ok())
            .map_or_else(|| "unknown".into(), |bytes| format!("{} GiB", bytes >> 30));
    }
    proc_field("/proc/meminfo", "MemTotal").unwrap_or_else(|| "unknown".into())
}

fn os_version() -> String {
    if cfg!(target_os = "macos") {
        return command_line("sw_vers", &["-productVersion"]).unwrap_or_else(|| "unknown".into());
    }
    command_line("uname", &["-r"]).unwrap_or_else(|| "unknown".into())
}

fn proc_field(file: &str, key: &str) -> Option<String> {
    fs::read_to_string(file).ok().and_then(|info| {
        info.lines()
            .find(|line| line.starts_with(key))
            .and_then(|line| line.split_once(':'))
            .map(|(_, value)| value.trim().to_owned())
    })
}

fn load_average() -> String {
    if cfg!(target_os = "macos") {
        return command_line("sysctl", &["-n", "vm.loadavg"]).map_or_else(
            || "unknown".into(),
            |text| {
                text.trim_matches(|c| c == '{' || c == '}' || c == ' ')
                    .to_owned()
            },
        );
    }
    fs::read_to_string("/proc/loadavg").ok().map_or_else(
        || "unknown".into(),
        |text| {
            text.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        },
    )
}

fn command_line(program: &str, args: &[&str]) -> Option<String> {
    let output = Process::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_guard_is_absent_and_an_unreadable_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(wait_for_guards(&[dir.path().join("missing")]).is_ok());

        // A path below a regular file fails with ENOTDIR, not NotFound.
        let file = dir.path().join("plain");
        fs::write(&file, "x").unwrap();
        let err = wait_for_guards(&[file.join("guard")]).unwrap_err();
        assert!(err.to_string().contains("cannot check guard"), "{err}");
    }
}
