//! `memory-pager` CLI: ingest -> query -> context.
mod api;
mod collection;

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use memory_pager::budget::Measure;
use memory_pager::context::DEFAULT_MAX_CANDIDATES;
use memory_pager::embed::{self, DEFAULT_EMBEDDER, Embedder, EmbedderInfo};
use memory_pager::{
    Chars, ContextOptions, EvidenceStore, History, Ranker, Selection, Store, Utf8Bytes,
    assemble_selected, evidence::from_hex,
};

#[derive(Subcommand)]
enum ArchiveAction {
    /// Create a new archive from one regular UTF-8 file (up to 2 GiB).
    Build {
        input: PathBuf,
        /// Use 512 KiB target chunks and stronger compression for large archives.
        #[arg(long)]
        compact: bool,
    },
    /// Index a byte-identical copy of a separately pinned QZT in a fresh directory.
    Import {
        input: PathBuf,
        #[arg(long)]
        blake3: String,
    },
    /// Restore a v2 index using the trusted catalog pin and the original QZT.
    Reindex,
    /// Build an optional disk QZI for lexical hints from a pinned archive.
    IndexQzi,
    /// Build a derived semantic index from a pinned archive.
    IndexSemantic {
        #[arg(long, default_value = embed::registry::POTION)]
        embedder: String,
    },
    /// Cluster the vectors of a trusted semantic index into searchable pages.
    IndexRoutes {
        #[arg(long)]
        index_blake3: String,
        #[arg(long, default_value = embed::registry::POTION)]
        embedder: String,
    },
    /// Rank verified passages. Omit QUERY to stream one JSON string per line.
    Semantic(SemanticArgs),
    /// Find a literal substring (4..4096 bytes). Offsets are zero-based.
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Stream every match as JSON Lines and end with a summary.
        #[arg(long, conflicts_with = "limit")]
        all: bool,
    },
    /// Stream every match for a JSON array of 1..64 literals on stdin.
    Batch,
    /// Write exactly LENGTH verified bytes starting at OFFSET to stdout.
    Read { offset: u64, length: usize },
}

// A short result without a newline can stay buffered until process exit.
fn write_stdout(bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

fn write_json(value: &impl serde::Serialize) -> CliResult<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(write_stdout(&line)?)
}

#[derive(clap::Args)]
struct SemanticArgs {
    query: Option<String>,
    #[arg(long)]
    index_blake3: String,
    /// Pin the directory from index-routes to search a subset of vector pages.
    #[arg(long)]
    routes_blake3: Option<String>,
    /// Apply a second routing level above 32 pages. Approximate.
    #[arg(long, requires = "routes_blake3")]
    hierarchical: bool,
    /// Trusted directory digest returned by archive index-qzi.
    #[arg(long)]
    qzi_root_blake3: Option<String>,
    #[arg(long, default_value = embed::registry::POTION)]
    embedder: String,
    #[arg(long, default_value_t = 5)]
    limit: usize,
}

impl SemanticArgs {
    fn run(self, dir: &Path, pin: Option<[u8; 32]>, models: Option<&Path>) -> CliResult<()> {
        let pin = pin.ok_or("archive semantic requires --expected-catalog-blake3")?;
        let digest = from_hex(&self.index_blake3)?;
        let model = embed::load(&self.embedder, models)?;
        let mut index =
            memory_pager::store::archive::SemanticIndex::open(dir, pin, digest, &*model)?;
        if let Some(root) = self.qzi_root_blake3 {
            index = index.with_qzi(from_hex(&root)?)?;
        }
        if let Some(routes) = self.routes_blake3 {
            index = index.with_routes(from_hex(&routes)?)?;
        }
        if self.hierarchical {
            index = index.hierarchical()?;
        }
        let emit = |q: &str| write_json(&index.search(q, self.limit)?);
        if let Some(query) = self.query {
            emit(&query)
        } else {
            batch_queries(emit)
        }
    }
}

fn archive(
    dir: &Path,
    action: ArchiveAction,
    pin: Option<[u8; 32]>,
    models: Option<&Path>,
) -> CliResult<()> {
    use memory_pager::store::archive::Archive;
    use std::io::Write;
    let open = || Archive::open(dir, pin);
    let receipt = |(store, qzt): (Archive, [u8; 32])| -> CliResult<()> {
        write_json(&serde_json::json!({
            "catalog_blake3":store.catalog_digest(), "source_bytes":store.source_bytes(),
            "qzt_blake3":memory_pager::evidence::to_hex(&qzt)
        }))
    };
    match action {
        ArchiveAction::Build { input, compact } => receipt(if compact {
            Archive::build_compact(&input, dir)?
        } else {
            Archive::build_with_digest(&input, dir)?
        })?,
        ArchiveAction::Import { input, blake3 } => {
            receipt(Archive::import(&input, dir, from_hex(&blake3)?)?)?;
        }
        ArchiveAction::Reindex => receipt(Archive::reindex(
            dir,
            pin.ok_or("archive reindex requires --expected-catalog-blake3")?,
        )?)?,
        ArchiveAction::IndexQzi => {
            let pin = pin.ok_or("archive index-qzi requires --expected-catalog-blake3")?;
            write_json(&Archive::index_qzi(dir, pin)?)?;
        }
        ArchiveAction::IndexSemantic { embedder } => {
            let pin = pin.ok_or("archive index-semantic requires --expected-catalog-blake3")?;
            let model = embed::load(&embedder, models)?;
            let index = Archive::index_semantic(dir, pin, &*model)?;
            write_json(&index)?;
        }
        ArchiveAction::IndexRoutes {
            index_blake3,
            embedder,
        } => {
            let pin = pin.ok_or("archive index-routes requires --expected-catalog-blake3")?;
            let digest = from_hex(&index_blake3)?;
            let model = embed::load(&embedder, models)?;
            let index =
                memory_pager::store::archive::SemanticIndex::open(dir, pin, digest, &*model)?;
            write_json(&index.index_routes()?)?;
        }
        ArchiveAction::Semantic(args) => args.run(dir, pin, models)?,
        ArchiveAction::Search { query, limit, all } => {
            let store = open()?;
            let mut out = std::io::BufWriter::new(std::io::stdout().lock());
            if all {
                let summary = store.search_all(&query, |hit| {
                    serde_json::to_writer(&mut out, &hit)?;
                    writeln!(out)
                })?;
                serde_json::to_writer(&mut out, &serde_json::json!({"summary": summary}))?;
            } else {
                serde_json::to_writer(&mut out, &store.search(&query, limit)?)?;
            }
            writeln!(out)?;
            out.flush()?;
        }
        ArchiveAction::Batch => {
            use std::io::Read;
            #[derive(serde::Serialize)]
            struct BatchHit {
                query_index: usize,
                hit: memory_pager::store::archive::Match,
            }
            // Enough for 64 fully JSON-escaped 4096-byte queries.
            const LIMIT: usize = 2 << 20;
            let mut data = Vec::new();
            std::io::stdin()
                .lock()
                .take(LIMIT as u64 + 1)
                .read_to_end(&mut data)?;
            if data.len() > LIMIT {
                return Err("archive batch input exceeds 2 MiB".into());
            }
            let queries: Vec<String> = serde_json::from_slice(&data)?;
            let queries: Vec<_> = queries.iter().map(String::as_str).collect();
            let mut out = std::io::BufWriter::new(std::io::stdout().lock());
            let summary = open()?.search_batch(&queries, |query_index, hit| {
                serde_json::to_writer(&mut out, &BatchHit { query_index, hit })?;
                writeln!(out)
            })?;
            serde_json::to_writer(&mut out, &serde_json::json!({"summary":summary}))?;
            writeln!(out)?;
            out.flush()?;
        }
        ArchiveAction::Read { offset, length } => {
            let (bytes, _) = open()?.read(offset, length)?;
            write_stdout(&bytes)?;
        }
    }
    Ok(())
}

/// `--embedder` value that builds a lexical-only index.
const NO_EMBEDDER: &str = "none";

#[derive(Parser)]
#[command(name = "memory-pager", version, about)]
struct Cli {
    /// Store directory (holds catalog.json, QZT files and derived indexes).
    #[arg(long, global = true, default_value = ".memory-pager")]
    store: PathBuf,
    /// Directory holding one sub-directory of model files per embedder
    /// (see scripts/fetch-model.sh). Nothing is downloaded at run time.
    #[arg(long, global = true, env = "MEMORY_PAGER_MODELS")]
    models_dir: Option<PathBuf>,
    /// Require this trusted BLAKE3 of the input catalog, including under the writer lock.
    #[arg(long, global = true)]
    expected_catalog_blake3: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Store one JSON tool call and its output from stdin in a dedicated history.
    Record,
    /// List tool calls and verified output references in occurrence order.
    History {
        /// Find the newest exact body substring (3..16384 UTF-8 bytes).
        #[arg(long)]
        contains: Option<String>,
    },
    /// Replace committed tool results in a JSON message array read from stdin.
    Compact {
        /// Maximum Unicode characters in the entire serialized JSON request.
        #[arg(long)]
        budget_chars: usize,
    },
    /// Recall up to 1,024 Unicode characters from a verified tool output.
    Recall {
        key: String,
        #[arg(long, default_value_t = 0)]
        chunk: usize,
    },
    /// Pack UTF-8 text files into a .qzt and build the index.
    Ingest {
        /// File or directory to ingest (recursively, in path order).
        input: PathBuf,
        /// Omit files and directories with this exact base name. Repeatable.
        #[arg(long)]
        exclude: Vec<String>,
        #[command(flatten)]
        embedder: EmbedderArg,
    },
    /// Import a Document Index-bearing QZT with a separately trusted digest.
    Import {
        input: PathBuf,
        #[arg(long)]
        blake3: String,
        #[command(flatten)]
        embedder: EmbedderArg,
    },
    /// Add new documents to an existing collection.
    Add(Change),
    /// Replace documents by relative id, retaining earlier evidence.
    Update(Change),
    /// Withdraw an id from future searches. Original bytes remain verifiable.
    Delete { doc_id: String },
    /// Copy the catalog and all evidence without using search indexes.
    Backup { destination: PathBuf },
    /// Show identities, revisions, counts and retention metadata as JSON.
    Info,
    /// Inspect verified revisions of sources reporting the same value.
    Resolve {
        #[arg(required = true)]
        documents: Vec<String>,
    },
    /// Check the whole store, or verify one JSON reference using only original evidence.
    Verify { reference: Option<PathBuf> },
    /// Print the registered download pins for scripts/fetch-model.sh.
    ModelFiles { name: String },
    /// Migrate an old v2 store to a new empty destination, leaving it intact.
    Migrate {
        source: PathBuf,
        #[command(flatten)]
        embedder: EmbedderArg,
    },
    /// Rebuild disposable indexes from the catalog and verified originals.
    Reindex {
        #[command(flatten)]
        embedder: EmbedderArg,
    },
    /// Rank passages and print evidence refs.
    Query {
        query: String,
        #[arg(long, default_value_t = 5)]
        top_k: usize,
        /// Include weak candidates for diagnostics.
        #[arg(long)]
        all: bool,
        /// Print verified references, per-ranker scores and status as JSON.
        #[arg(long)]
        json: bool,
        /// Ranking; defaults to hybrid when the index has vectors, else lexical.
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        #[command(flatten)]
        expected: ExpectedEmbedder,
    },
    /// Assemble verified text under a budget, or print diagnostics as JSON.
    Context {
        query: String,
        #[command(flatten)]
        options: ContextArgs,
        #[arg(long)]
        json: bool,
    },
    /// Read one JSON string per line, reusing one store snapshot and model.
    Batch(ContextArgs),
    /// Serve read-only v1 JSON Lines over stdin/stdout. Requires a catalog pin.
    Api(ContextArgs),
    /// Version large documents as independently indexed QZT archives.
    Collection {
        #[command(subcommand)]
        action: collection::Action,
    },
    /// Stream, search or partially restore a large immutable UTF-8 file.
    Archive {
        #[command(subcommand)]
        action: ArchiveAction,
    },
}

#[derive(clap::Args)]
struct Change {
    input: PathBuf,
    /// Active document id. Required only when updating one file.
    #[arg(long)]
    doc_id: Option<String>,
    /// Unix seconds. The whole new layer expires together.
    #[arg(long)]
    expires_at: Option<u64>,
    #[arg(long)]
    exclude: Vec<String>,
    #[command(flatten)]
    expected: ExpectedEmbedder,
}

#[derive(clap::Args)]
struct ContextArgs {
    /// Maximum units of rendered evidence including headers. Default 2000 bytes.
    #[arg(long, default_value_t = 2000)]
    budget_tokens: usize,
    /// Budget unit, unless --tokenizer is specified.
    #[arg(long, value_enum, default_value_t = Counter::Utf8Bytes)]
    token_counter: Counter,
    #[arg(long, default_value_t = DEFAULT_MAX_CANDIDATES)]
    max_candidates: usize,
    /// Stop after a verified body contains the entire non-empty query verbatim and fits.
    #[arg(long, conflicts_with = "selection")]
    stop_on_verbatim: bool,
    /// Ranking; defaults to hybrid when the index has vectors, else lexical.
    #[arg(long, value_enum)]
    mode: Option<Mode>,
    #[command(flatten)]
    expected: ExpectedEmbedder,

    /// Local HF tokenizer.json for the receiving model, without special tokens.
    #[arg(long, conflicts_with = "token_counter")]
    tokenizer: Option<PathBuf>,
    /// Selection strategy. Defaults to focused.
    #[arg(long, value_enum)]
    selection: Option<Selection>,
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
    /// BM25 for words and literal matching for identifier fragments.
    Lexical,
    /// Embedding cosine similarity only.
    Semantic,
    /// Fuse lexical and embedding ranks. Identifier fragments require a literal match.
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
    fn counter(self) -> &'static dyn Measure {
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
        (Mode::Lexical, _) => Ranker::Lexical,
        _ => unreachable!("query_embedder requires a model for nonlexical ranking"),
    }
}

fn print_summary(verb: &str, store: &Store) {
    let index = store.index();
    let vectors = store
        .embedder_info()
        .map_or_else(|| "lexical only".to_owned(), EmbedderInfo::describe);
    println!(
        "{verb} {} documents, {} passages into {} (catalog blake3 {}; embedder: {vectors})",
        index.documents.len(),
        index.passages.len(),
        store.dir().display(),
        store.catalog_digest(),
    );
}

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

fn read_pin(cli: &Cli) -> CliResult<Option<[u8; 32]>> {
    let pin = cli
        .expected_catalog_blake3
        .as_deref()
        .map(from_hex::<32>)
        .transpose()?;
    if pin.is_some()
        && !matches!(
            cli.command,
            Command::Info
                | Command::Collection { .. }
                | Command::Add(_)
                | Command::Update(_)
                | Command::Delete { .. }
                | Command::Record
                | Command::History { .. }
                | Command::Compact { .. }
                | Command::Recall { .. }
                | Command::Reindex { .. }
                | Command::Verify { .. }
                | Command::Backup { .. }
                | Command::Query { .. }
                | Command::Context { .. }
                | Command::Batch(_)
                | Command::Api(_)
                | Command::Resolve { .. }
                | Command::Archive {
                    action: ArchiveAction::Search { .. }
                        | ArchiveAction::IndexQzi
                        | ArchiveAction::IndexSemantic { .. }
                        | ArchiveAction::IndexRoutes { .. }
                        | ArchiveAction::Semantic(_)
                        | ArchiveAction::Batch
                        | ArchiveAction::Read { .. }
                        | ArchiveAction::Reindex
                }
        )
    {
        return Err("--expected-catalog-blake3 requires an existing catalog".into());
    }
    Ok(pin)
}

impl Change {
    fn apply(
        &self,
        dir: &Path,
        pin: Option<[u8; 32]>,
        models: Option<&Path>,
        replace: bool,
    ) -> memory_pager::Result<Store> {
        // Bind the write to the exact snapshot used for model selection.
        let snapshot = Store::open_pinned(dir, pin)?;
        let (_, model) = query_embedder(&snapshot, None, &self.expected, models)?;
        let observed = from_hex(&snapshot.catalog_digest())?;
        drop(snapshot);
        Store::change(
            dir,
            Some(observed),
            model.as_deref(),
            memory_pager::store::DocumentChange {
                input: &self.input,
                replace,
                doc_id: self.doc_id.as_deref(),
                expires_at: self.expires_at,
                exclude: &self.exclude,
            },
        )
    }
}

fn run(cli: Cli) -> CliResult<()> {
    let models = cli.models_dir.as_deref();
    let dir = &cli.store;
    let pin = read_pin(&cli)?;
    let open = || Store::open_pinned(dir, pin);
    let replace = matches!(cli.command, Command::Update(_));
    match cli.command {
        Command::Record
        | Command::History { .. }
        | Command::Compact { .. }
        | Command::Recall { .. } => history(cli.command, dir, pin)?,
        Command::ModelFiles { name } => {
            let spec = embed::registry::find(&name).ok_or("unknown model")?;
            for (file, hash) in spec.files {
                println!("{} {} {file} {hash}", spec.repo, spec.revision);
            }
        }
        Command::Ingest {
            input,
            embedder,
            exclude,
        } => {
            let model = load_embedder(&embedder, models)?;
            print_summary(
                "ingested",
                &Store::ingest_excluding(&input, dir, model.as_deref(), &exclude)?,
            );
        }
        Command::Import {
            input,
            blake3,
            embedder,
        } => {
            let model = load_embedder(&embedder, models)?;
            print_summary(
                "imported",
                &Store::import(&input, dir, from_hex(&blake3)?, model.as_deref())?,
            );
        }
        Command::Migrate { source, embedder } => {
            let model = load_embedder(&embedder, models)?;
            print_summary("migrated", &Store::migrate(&source, dir, model.as_deref())?);
        }
        Command::Reindex { embedder } => {
            let model = load_embedder(&embedder, models)?;
            print_summary(
                "re-indexed",
                &Store::reindex_pinned(dir, model.as_deref(), pin)?,
            );
        }
        Command::Add(change) | Command::Update(change) => {
            print_summary("indexed", &change.apply(dir, pin, models, replace)?);
        }
        Command::Delete { doc_id } => print_summary(
            "active after logical deletion:",
            &Store::delete_pinned(dir, &doc_id, pin)?,
        ),
        Command::Backup { destination } => {
            EvidenceStore::open_pinned(dir, pin)?.backup(&destination)?;
        }
        Command::Info => println!("{}", serde_json::to_string_pretty(&open()?.describe()?)?),
        Command::Resolve { documents } => println!("{}", open()?.resolve(&documents)?),
        Command::Verify { reference } => verify(dir, pin, reference.as_deref())?,
        Command::Query {
            query,
            top_k,
            mode,
            expected,
            json,
            all,
        } => {
            let store = open()?;
            let (mode, model) = query_embedder(&store, mode, &expected, models)?;
            let ranker = ranker(mode, model.as_deref());
            print_hits(&store, &query, top_k, ranker, all, json)?;
        }
        Command::Context {
            query,
            options,
            json,
        } => contexts(&open()?, &options, models, Input::Once(&query, json))?,
        Command::Batch(options) => contexts(&open()?, &options, models, Input::Batch)?,
        Command::Api(options) => {
            pin.ok_or("api requires --expected-catalog-blake3")?;
            contexts(&open()?, &options, models, Input::Api)?;
        }
        Command::Archive { action } => archive(dir, action, pin, models)?,
        Command::Collection { action } => collection::run(dir, action, pin, models)?,
    }
    Ok(())
}

fn history(command: Command, dir: &Path, pin: Option<[u8; 32]>) -> CliResult<()> {
    use memory_pager::{Call, Message, store::INDEX_FILE};
    use serde_json::json;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        call: Call,
        output: String,
    }

    fn input<T: serde::de::DeserializeOwned>() -> CliResult<T> {
        const LIMIT: u64 = 64 << 20;
        let mut bytes = Vec::new();
        std::io::stdin()
            .lock()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err("history input exceeds 64 MiB".into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    if matches!(command, Command::Record) {
        let Input { call, output } = input()?;
        let key = call.key.clone();
        let log = if pin.is_some() || dir.join(INDEX_FILE).try_exists()? {
            let mut log = History::open(dir, pin)?;
            log.record(call, &output)?;
            log
        } else {
            History::create(dir, call, &output)?
        };
        println!(
            "{}",
            json!({"key": key, "catalog_blake3": log.store().catalog_digest()})
        );
        return Ok(());
    }
    let log = History::open(dir, pin)?;
    let digest = log.store().catalog_digest();
    match command {
        Command::History {
            contains: Some(query),
        } => println!(
            "{}",
            json!({"result":log.lookup(&query)?,"catalog_blake3":digest})
        ),
        Command::History { contains: None } => println!(
            "{}",
            json!({"records":log.records(),"catalog_blake3":digest})
        ),
        Command::Recall { key, chunk } => {
            let replay = log.replay(&key)?;
            println!(
                "{}",
                json!({"key":key, "chunk":chunk, "chunks":replay.chunks(),
                "text":replay.chunk(chunk)?, "catalog_blake3":digest})
            );
        }
        Command::Compact { budget_chars } => {
            #[derive(serde::Serialize)]
            struct Request<'a> {
                messages: &'a [Message],
            }
            let request = log.dispatch(
                input()?,
                budget_chars,
                |messages| {
                    Ok(serde_json::to_string(&Request { messages })?
                        .chars()
                        .count())
                },
                |messages| Ok(serde_json::to_vec(&Request { messages })?),
            )?;
            write_stdout(&request)?;
        }
        _ => unreachable!("history commands only"),
    }
    Ok(())
}

fn verify(dir: &Path, pin: Option<[u8; 32]>, reference: Option<&Path>) -> CliResult<()> {
    let Some(path) = reference else {
        let store = Store::open_pinned(dir, pin)?;
        store.verify_all()?;
        println!(
            "{}",
            serde_json::json!({"verified":true,"catalog_blake3":store.catalog_digest()})
        );
        return Ok(());
    };
    let store = EvidenceStore::open_pinned(dir, pin)?;
    let mut bytes = vec![];
    std::fs::File::open(path)?
        .take(16385)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16384 {
        return Err("expected a reference up to 16 KiB".into());
    }
    let api::Object(evidence) = serde_json::from_slice(&bytes)?;
    println!("{}", store.verify_citation(&evidence)?);
    Ok(())
}

fn print_hits(
    store: &Store,
    query: &str,
    top_k: usize,
    ranker: Ranker<'_>,
    all: bool,
    json: bool,
) -> CliResult<()> {
    let result = store.query(query, top_k, ranker, !all)?;
    if json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        if result.status != memory_pager::Status::Evidence || result.candidates_capped {
            eprintln!(
                "# {} capped={}",
                serde_json::to_string(&result.status)?,
                result.candidates_capped
            );
        }
        for hit in result.hits {
            println!("{:.3}\t{}", hit.score, hit.evidence.label());
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Once(&'a str, bool),
    Batch,
    Api,
}

fn contexts(
    store: &Store,
    args: &ContextArgs,
    models: Option<&Path>,
    input: Input<'_>,
) -> CliResult<()> {
    let (mode, model) = query_embedder(store, args.mode, &args.expected, models)?;
    let rank = ranker(mode, model.as_deref());
    let opts = ContextOptions {
        budget_tokens: args.budget_tokens,
        max_candidates: args.max_candidates,
    };
    let selection = if args.stop_on_verbatim {
        Selection::Verbatim
    } else {
        args.selection.unwrap_or(Selection::Focused)
    };
    #[cfg(feature = "candle")]
    let local;
    let counter: &dyn Measure = if let Some(path) = &args.tokenizer {
        #[cfg(feature = "candle")]
        {
            local = memory_pager::budget::ModelCounter::load(path)?;
            &local
        }
        #[cfg(not(feature = "candle"))]
        {
            let _ = path;
            return Err("--tokenizer needs the candle feature".into());
        }
    } else {
        args.token_counter.counter()
    };
    let digest = store.catalog_digest();
    let assemble = |q: &str| assemble_selected(store, q, rank, opts, counter, selection);
    if matches!(input, Input::Api) {
        return api::serve(store, |q| api::context(&assemble(q)?, &digest));
    }
    let emit = |q: &str| -> CliResult<()> {
        let result = assemble(q)?;
        let context = &result.context;
        if matches!(input, Input::Once(_, false)) {
            if result.status == memory_pager::Status::Ambiguous {
                eprintln!(
                    "# multiple lines match; add a timestamp, host or id to isolate an event"
                );
            }
            if result.possible_record_gap {
                eprintln!(
                    "# possible gap in the record; review full sources including omitted candidates"
                );
            }
            print!("{}", context.render());
            eprintln!(
                "# {:?}, {} snippets, {}/{} tokens ({}), {:?}, {} verified, {} over budget, {} duplicate, capped={}",
                result.status,
                context.snippets().len(),
                context.used_tokens(),
                context.budget_tokens(),
                context.token_counter(),
                result.stop_reason,
                result.verifications,
                context.skipped_over_budget(),
                context.skipped_duplicate(),
                result.candidates_capped
            );
        } else {
            println!("{}", api::context(&result, &digest)?);
        }
        Ok(())
    };
    if let Input::Once(q, _) = input {
        return emit(q);
    }
    batch_queries(emit)
}

fn batch_queries(emit: impl Fn(&str) -> CliResult<()>) -> CliResult<()> {
    let mut reader = std::io::stdin().lock();
    loop {
        let mut line = String::new();
        let n = (&mut reader).take(65537).read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if n > 65536 {
            return Err("batch input line exceeds 64 KiB".into());
        }
        let q: String = serde_json::from_str(&line)?;
        emit(&q)?;
    }
    Ok(())
}
