//! `memory-pager` CLI: ingest -> query -> context.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use memory_pager::context::DEFAULT_MAX_CANDIDATES;
use memory_pager::{Chars, ContextOptions, Store, TokenCounter, Utf8Bytes, assemble};

#[derive(Parser)]
#[command(name = "memory-pager", version, about)]
struct Cli {
    /// Store directory (holds evidence.qzt and index.json).
    #[arg(long, global = true, default_value = ".memory-pager")]
    store: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pack UTF-8 text files into a .qzt and build the lexical index.
    Ingest {
        /// File or directory to ingest (recursively, in path order).
        input: PathBuf,
    },
    /// Rank passages and print evidence refs.
    Query {
        query: String,
        #[arg(long, default_value_t = 5)]
        top_k: usize,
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
        /// Print the full context as JSON instead of rendered text.
        #[arg(long)]
        json: bool,
    },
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

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Ingest { input } => {
            let store = Store::ingest(&input, &cli.store)?;
            let index = store.index();
            println!(
                "ingested {} documents, {} passages into {} (container {})",
                index.documents.len(),
                index.passages.len(),
                store.dir().display(),
                memory_pager::evidence::to_hex(&index.evidence.container_id),
            );
        }
        Command::Query { query, top_k } => {
            let store = Store::open(&cli.store)?;
            for hit in store.search(&query, top_k) {
                println!("{:.3}\t{}", hit.score, hit.evidence.label());
            }
        }
        Command::Context {
            query,
            budget_tokens,
            token_counter,
            max_candidates,
            json,
        } => {
            let store = Store::open(&cli.store)?;
            let options = ContextOptions {
                budget_tokens,
                max_candidates,
            };
            let context = assemble(&store, &query, options, token_counter.counter())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&context)?);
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
            }
        }
    }
    Ok(())
}
