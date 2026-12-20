//! `memory-pager` CLI: ingest -> query -> context.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use memory_pager::context::DEFAULT_MAX_CANDIDATES;
use memory_pager::embed::{self, DEFAULT_EMBEDDER, Embedder, EmbedderInfo};
use memory_pager::{
    AssemblyPolicy, Chars, ContextOptions, Ranker, Store, TokenCounter, Utf8Bytes,
    assemble_with_policy,
};

/// `--embedder` value that builds a lexical-only index.
const NO_EMBEDDER: &str = "none";

#[derive(Parser)]
#[command(name = "memory-pager", version, about)]
struct Cli {
    /// Store directory (holds evidence.qzt and index.json).
    #[arg(long, global = true, default_value = ".memory-pager")]
    store: PathBuf,
    /// Directory holding one sub-directory of model files per embedder
    /// (see scripts/fetch-model.sh). Nothing is downloaded at run time.
    #[arg(long, global = true, env = "MEMORY_PAGER_MODELS")]
    models_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pack UTF-8 text files into a .qzt and build the index.
    Ingest {
        /// File or directory to ingest (recursively, in path order).
        input: PathBuf,
        #[command(flatten)]
        embedder: EmbedderArg,
    },
    /// Rebuild index.json from the verified documents in evidence.qzt, e.g.
    /// after switching embedders. The .qzt file is not modified.
    Reindex {
        #[command(flatten)]
        embedder: EmbedderArg,
    },
    /// Rank passages and print evidence refs.
    Query {
        query: String,
        #[arg(long, default_value_t = 5)]
        top_k: usize,
        /// Ranking; defaults to hybrid when the index has vectors, else lexical.
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        #[command(flatten)]
        expected: ExpectedEmbedder,
    },
    /// Assemble a verified context under a token budget.
    Context {
        query: String,
        #[arg(long, default_value_t = 2000)]
        budget_tokens: usize,
        /// How tokens are counted until a model tokenizer is configured.
        #[arg(long, value_enum, default_value_t = Counter::Utf8Bytes)]
        token_counter: Counter,
        #[arg(long, default_value_t = DEFAULT_MAX_CANDIDATES)]
        max_candidates: usize,
        /// Stop after a verified body contains the entire non-empty query verbatim and fits.
        #[arg(long)]
        stop_on_verbatim: bool,
        /// Ranking; defaults to hybrid when the index has vectors, else lexical.
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        #[command(flatten)]
        expected: ExpectedEmbedder,
        /// Print the full context as JSON instead of rendered text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct EmbedderArg {
    /// Embedder for passage vectors (`none` for a lexical-only index).
    #[arg(long = "embedder", env = "MEMORY_PAGER_EMBEDDER", default_value = DEFAULT_EMBEDDER)]
    name: String,
}

#[derive(clap::Args)]
struct ExpectedEmbedder {
    /// Embedder the index is expected to use. When set (e.g. through
    /// `MEMORY_PAGER_EMBEDDER` after switching models) and the index was built
    /// by another one, non-lexical ranking fails with "re-index required"
    /// instead of silently using the old vectors.
    #[arg(long = "embedder", env = "MEMORY_PAGER_EMBEDDER")]
    name: Option<String>,
}

/// Passage ranking.
#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    /// BM25 only.
    Lexical,
    /// Embedding cosine similarity only.
    Semantic,
    /// Reciprocal rank fusion of BM25 and embeddings.
    Hybrid,
}

/// Built-in token counters selectable from the CLI.
#[derive(Clone, Copy, ValueEnum)]
enum Counter {
    /// One token per UTF-8 byte (a bound only for byte-level tokenizers that
    /// add no bytes or special tokens; see the design doc).
    Utf8Bytes,
    /// One token per char: matches `OneComp` "request chars".
    Chars,
}

impl Counter {
    fn counter(self) -> &'static dyn TokenCounter {
        match self {
            Self::Utf8Bytes => &Utf8Bytes,
            Self::Chars => &Chars,
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("memory-pager: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Loads the embedder named on the command line, or none for `none`.
fn load_embedder(
    arg: &EmbedderArg,
    models_dir: Option<&Path>,
) -> memory_pager::Result<Option<Box<dyn Embedder>>> {
    if arg.name == NO_EMBEDDER {
        return Ok(None);
    }
    embed::load(&arg.name, models_dir).map(Some)
}

/// Loads the embedder `mode` needs: the one named in the index, whose
/// identity [`Store::search`] then checks against the index.
///
/// When an embedder is configured (`--embedder` / `MEMORY_PAGER_EMBEDDER`)
/// and differs from the one the index was built with (`none` when it has no
/// vectors), every mode except an explicit `--mode lexical` fails with
/// "re-index required". The default mode is decided only after that check,
/// so a missing index never turns a configured model into a silent lexical
/// search.
fn query_embedder(
    store: &Store,
    mode: Option<Mode>,
    expected: &ExpectedEmbedder,
    models_dir: Option<&Path>,
) -> memory_pager::Result<(Mode, Option<Box<dyn Embedder>>)> {
    let recorded = store.embedder_info().map(|info| info.name.clone());
    if let Some(expected) = &expected.name {
        let built_by = recorded.as_deref().unwrap_or(NO_EMBEDDER);
        if !matches!(mode, Some(Mode::Lexical)) && expected != built_by {
            return Err(memory_pager::Error::EmbedderMismatch {
                index: store
                    .embedder_info()
                    .map_or_else(|| NO_EMBEDDER.to_owned(), EmbedderInfo::describe),
                query: expected.clone(),
            });
        }
    }
    let mode = mode.unwrap_or(if recorded.is_some() {
        Mode::Hybrid
    } else {
        Mode::Lexical
    });
    let embedder = match (mode, recorded) {
        (Mode::Lexical, _) => None,
        (_, None) => return Err(memory_pager::Error::NoEmbeddings),
        (_, Some(name)) => Some(embed::load(&name, models_dir)?),
    };
    Ok((mode, embedder))
}

fn ranker(mode: Mode, embedder: Option<&dyn Embedder>) -> Ranker<'_> {
    match (mode, embedder) {
        (Mode::Semantic, Some(embedder)) => Ranker::Semantic(embedder),
        (Mode::Hybrid, Some(embedder)) => Ranker::Hybrid(embedder),
        _ => Ranker::Lexical,
    }
}

fn print_summary(verb: &str, store: &Store) {
    let index = store.index();
    let vectors = store
        .embedder_info()
        .map_or_else(|| "lexical only".to_owned(), EmbedderInfo::describe);
    println!(
        "{verb} {} documents, {} passages into {} (container {}; embedder: {vectors})",
        index.documents.len(),
        index.passages.len(),
        store.dir().display(),
        memory_pager::evidence::to_hex(&index.evidence.container_id),
    );
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let models_dir = cli.models_dir.as_deref();
    match cli.command {
        Command::Ingest { input, embedder } => {
            let embedder = load_embedder(&embedder, models_dir)?;
            let store = Store::ingest(&input, &cli.store, embedder.as_deref())?;
            print_summary("ingested", &store);
        }
        Command::Reindex { embedder } => {
            let embedder = load_embedder(&embedder, models_dir)?;
            let store = Store::reindex(&cli.store, embedder.as_deref())?;
            print_summary("re-indexed", &store);
        }
        Command::Query {
            query,
            top_k,
            mode,
            expected,
        } => {
            let store = Store::open(&cli.store)?;
            let (mode, embedder) = query_embedder(&store, mode, &expected, models_dir)?;
            for hit in store.search(&query, top_k, ranker(mode, embedder.as_deref()))? {
                println!("{:.3}\t{}", hit.score, hit.evidence.label());
            }
        }
        Command::Context {
            query,
            budget_tokens,
            token_counter,
            max_candidates,
            stop_on_verbatim,
            mode,
            expected,
            json,
        } => {
            let store = Store::open(&cli.store)?;
            let (mode, embedder) = query_embedder(&store, mode, &expected, models_dir)?;
            let options = ContextOptions {
                budget_tokens,
                max_candidates,
            };
            let assembly = assemble_with_policy(
                &store,
                &query,
                ranker(mode, embedder.as_deref()),
                options,
                token_counter.counter(),
                AssemblyPolicy { stop_on_verbatim },
            )?;
            let context = &assembly.context;
            if json && stop_on_verbatim {
                println!("{}", serde_json::to_string_pretty(&assembly)?);
            } else if json {
                println!("{}", serde_json::to_string_pretty(context)?);
            } else {
                print!("{}", context.render());
                eprintln!(
                    "# {} snippets, {}/{} tokens ({}), all verified via qzt; skipped {} over budget, {} duplicate",
                    context.snippets().len(),
                    context.used_tokens(),
                    context.budget_tokens(),
                    context.token_counter(),
                    context.skipped_over_budget(),
                    context.skipped_duplicate(),
                );
                if stop_on_verbatim {
                    eprintln!(
                        "# stop: {:?}, {} verifications",
                        assembly.stop_reason, assembly.verifications
                    );
                }
            }
        }
    }
    Ok(())
}
