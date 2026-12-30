//! Read-only, pinned JSON Lines API. A protocol or integrity error ends the session.
use super::CliResult;
use memory_pager::{Assembly, EvidenceRef, Status, Store};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};

const SCHEMA: &str = "memory-pager/v1";

// Serde structs also accept positional arrays. Require named JSON fields
// at the protocol boundary without losing duplicate-field diagnostics.
pub(super) struct Object<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Fields<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(Fields(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    request: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Context { query: String },
    Verify { evidence: Object<EvidenceRef> },
    Resolve { documents: Vec<String> },
}

pub(super) fn context(result: &Assembly, digest: &str) -> CliResult<Value> {
    let snippets = result.context.snippets();
    let mut value = serde_json::to_value(result)?;
    value["rendered"] = result.context.render().into();
    value["catalog_blake3"] = digest.into();
    value["verified"] = (!snippets.is_empty()).into();
    // A verified passage can explicitly say that the requested record
    // doesn't exist. Never certify the truth of an answer from a hit.
    value["guidance"] = match result.status {
        Status::Unknown => "no_support",
        Status::Ambiguous => "disambiguate",
        Status::InsufficientBudget => "increase_budget",
        Status::CandidateLimit => "refine_query",
        Status::Evidence | Status::SemanticCandidate if result.possible_record_gap => {
            "check_record_gap"
        }
        Status::SemanticCandidate => "review_relevance",
        Status::Evidence if result.candidates_capped => "partial_results",
        Status::Evidence => "review_sources",
    }
    .into();
    Ok(value)
}

fn respond(
    store: &Store,
    line: &[u8],
    search: &impl Fn(&str) -> CliResult<Value>,
) -> CliResult<Value> {
    let Object(req): Object<Request> = serde_json::from_slice(line)?;
    if req.schema != SCHEMA {
        return Err("unsupported API schema".into());
    }
    let result = match req.request {
        Operation::Context { query } => search(&query)?,
        Operation::Verify {
            evidence: Object(reference),
        } => store.verify_citation(&reference)?,
        Operation::Resolve { documents } => store.resolve(&documents)?,
    };
    store.check_current()?;
    Ok(json!({"schema":SCHEMA, "catalog_blake3":store.catalog_digest(), "result":result}))
}

pub(super) fn serve(store: &Store, search: impl Fn(&str) -> CliResult<Value>) -> CliResult<()> {
    lines(SCHEMA, |line| respond(store, line, &search))
}

pub(super) fn lines(
    schema: &str,
    mut respond: impl FnMut(&[u8]) -> CliResult<Value>,
) -> CliResult<()> {
    const LIMIT: u64 = 65536;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut input).take(LIMIT + 1).read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        let response = if n as u64 > LIMIT {
            Err("API input line exceeds 64 KiB".into())
        } else {
            respond(&line)
        };
        match &response {
            Ok(value) => serde_json::to_writer(&mut output, value)?,
            Err(error) => serde_json::to_writer(
                &mut output,
                &json!({"schema":schema,"error":error.to_string()}),
            )?,
        }
        writeln!(output)?;
        output.flush()?;
        response?;
    }
}
