use super::{CliResult, Embedder, api, embed, write_json};
use memory_pager::store::collection::{Collection, Reference};
use serde_json::json;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Create the collection with one document. Omit the model for literal search only.
    Create {
        id: String,
        input: PathBuf,
        #[arg(long)]
        embedder: Option<String>,
    },
    /// Index one new document using the collection's model.
    Add { id: String, input: PathBuf },
    /// Replace one active document while retaining its previous evidence.
    Update { id: String, input: PathBuf },
    /// Withdraw a document from future searches.
    Delete { id: String },
    /// List versions and the pins needed for recovery.
    Info,
    /// Copy current revisions into one fresh catalog layer, retaining the source.
    Rotate { destination: PathBuf },
    /// Search live revisions. Use --all for every exact occurrence.
    Search {
        query: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        semantic: bool,
        #[arg(long, requires = "semantic")]
        hierarchical: bool,
        #[arg(long, conflicts_with_all=["semantic","limit"])]
        all: bool,
    },
    /// Verify a collection reference on stdin and return its exact bytes as UTF-8.
    Verify,
    /// Read-only JSON Lines. Keep the model and collection alive until EOF.
    Api {
        #[arg(long, default_value_t = 8192)]
        budget_bytes: usize,
        #[arg(long)]
        hierarchical: bool,
    },
}

fn load(name: Option<&str>, models: Option<&Path>) -> CliResult<Option<Box<dyn Embedder>>> {
    Ok(name.map(|name| embed::load(name, models)).transpose()?)
}

fn receipt(pin: &str) -> CliResult<()> {
    write_json(&json!({"catalog_blake3":pin}))
}

fn stream(collection: &Collection, query: &str) -> CliResult<()> {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let hits = collection.search_all(query, |reference| {
        serde_json::to_writer(&mut out, &reference)?;
        writeln!(out)
    })?;
    writeln!(
        out,
        "{}",
        json!({"summary":{"hits":hits,"catalog_blake3":collection.catalog_digest()}})
    )?;
    out.flush()?;
    Ok(())
}

pub(super) fn run(
    dir: &Path,
    action: Action,
    pin: Option<[u8; 32]>,
    models: Option<&Path>,
) -> CliResult<()> {
    if let Action::Create {
        id,
        input,
        embedder,
    } = action
    {
        if pin.is_some() {
            return Err("collection create requires a new directory without a pin".into());
        }
        return receipt(&Collection::put(
            dir,
            None,
            &id,
            &input,
            false,
            load(embedder.as_deref(), models)?.as_deref(),
        )?);
    }
    let pin = pin.ok_or("collection requires --expected-catalog-blake3")?;
    let open = || Collection::open(dir, pin);
    let load_model = |collection: &Collection| {
        load(
            collection.embedder_info().map(|info| info.name.as_str()),
            models,
        )
    };
    let replace = matches!(action, Action::Update { .. });
    match action {
        Action::Create { .. } => unreachable!(),
        Action::Add { id, input } | Action::Update { id, input } => {
            let model = load_model(&open()?)?;
            receipt(&Collection::put(
                dir,
                Some(pin),
                &id,
                &input,
                replace,
                model.as_deref(),
            )?)
        }
        Action::Delete { id } => receipt(&Collection::delete(dir, pin, &id)?),
        Action::Info => write_json(&open()?.describe()),
        Action::Api {
            budget_bytes,
            hierarchical,
        } => {
            let collection = open()?;
            let model = load_model(&collection)?;
            serve(&collection, model.as_deref(), budget_bytes, hierarchical)
        }
        Action::Rotate { destination } => receipt(&open()?.rotate(&destination)?),
        Action::Search {
            query,
            limit,
            semantic,
            hierarchical,
            all,
        } => {
            let collection = open()?;
            if all {
                return stream(&collection, &query);
            }
            let model = if semantic {
                load_model(&collection)?
            } else {
                None
            };
            let mut reader = collection.reader(model.as_deref());
            if hierarchical {
                reader = reader.hierarchical()?;
            }
            let result = reader.search(&query, limit, semantic)?;
            write_json(&result)
        }
        Action::Verify => {
            let mut raw = Vec::new();
            std::io::stdin().lock().take(16385).read_to_end(&mut raw)?;
            if raw.len() > 16384 {
                return Err("expected a reference up to 16 KiB".into());
            }
            let api::Object(reference): api::Object<Reference> = serde_json::from_slice(&raw)?;
            write_json(&verify(&open()?, &reference)?)
        }
    }
}

fn verify(collection: &Collection, reference: &Reference) -> CliResult<serde_json::Value> {
    let (bytes, current) = collection.verify(reference)?;
    Ok(
        json!({"catalog_blake3":collection.catalog_digest(), "evidence":reference,
        "current":current,"verified":true,"text":String::from_utf8(bytes)?}),
    )
}

const SCHEMA: &str = "memory-pager/collection/v1";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    request: Operation,
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Context { query: String },
    Verify { evidence: api::Object<Reference> },
    Resolve { documents: Vec<String> },
}

fn serve(
    collection: &Collection,
    model: Option<&dyn Embedder>,
    budget: usize,
    hierarchical: bool,
) -> CliResult<()> {
    if !(1..=65536).contains(&budget) {
        return Err("expected 1..65536 budget bytes".into());
    }
    let mut reader = collection.reader(model);
    if hierarchical {
        reader = reader.hierarchical()?;
    }
    api::lines(SCHEMA, |line| {
        let api::Object(req): api::Object<Request> = serde_json::from_slice(line)?;
        if req.schema != SCHEMA {
            return Err("unsupported collection schema".into());
        }
        let result = match req.request {
            Operation::Context { query } => reader.context(&query, budget)?,
            Operation::Verify {
                evidence: api::Object(reference),
            } => {
                if reference.length > 8192 {
                    return Err("collection API quotation exceeds 8192 bytes".into());
                }
                verify(collection, &reference)?
            }
            Operation::Resolve { documents } => collection.resolve(&documents)?,
        };
        collection.check_current()?;
        Ok(json!({"schema":SCHEMA,"catalog_blake3":collection.catalog_digest(),"result":result}))
    })
}
