//! Evaluate retrieval on QZT's frozen decision-evidence fixture.
//! Search gets only the question. Expected ids are used for scoring after
//! selection. A passage about missing evidence can still be a relevant hit.
use memory_pager::{ContextOptions, Ranker, Selection, Store, Utf8Bytes, assemble_selected, embed};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Case {
    id: String,
    question: String,
    kind: String,
    docs: Vec<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let directory = args
        .next()
        .ok_or("usage: decision_eval FIXTURE [EMBEDDER]")?;
    let root = Path::new(&directory);
    let models = std::env::var_os("MEMORY_PAGER_MODELS").map(PathBuf::from);
    let model = args
        .next()
        .map(|name| embed::load(&name, models.as_deref()))
        .transpose()?;
    let ranker = model.as_deref().map_or(Ranker::Lexical, Ranker::Hybrid);
    let temp = tempfile::tempdir()?;
    let store = Store::ingest(
        &root.join("records"),
        &temp.path().join("store"),
        model.as_deref(),
    )?;
    let questions: Vec<Case> =
        serde_json::from_slice(&std::fs::read(root.join("questions.json"))?)?;
    if questions.is_empty() {
        return Err("no questions".into());
    }
    for budget_tokens in [600, 2000, 8000] {
        let mut rows = vec![];
        let (mut answerable, mut complete, mut unknown, mut abstained) = (0, 0, 0, 0);
        for q in &questions {
            let result = assemble_selected(
                &store,
                &q.question,
                ranker,
                ContextOptions {
                    budget_tokens,
                    max_candidates: 64,
                },
                &Utf8Bytes,
                Selection::Focused,
            )?;
            let mut seen = BTreeSet::new();
            let mut docs = vec![];
            for s in result.context.snippets() {
                if store.verify(s.evidence())? != s.text().as_bytes() {
                    return Err("evidence mismatch".into());
                }
                let id = s.evidence().doc_id.as_str();
                if seen.insert(id) {
                    docs.push(id);
                }
            }
            if result.context.render().len() > budget_tokens {
                return Err("over budget".into());
            }
            let found = q.docs.iter().filter(|d| seen.contains(d.as_str())).count();
            match q.kind.as_str() {
                "unknown" if q.docs.is_empty() => {
                    unknown += 1;
                    abstained += i32::from(result.status == memory_pager::Status::Unknown);
                }
                "evidence" if !q.docs.is_empty() => {
                    answerable += 1;
                    complete += i32::from(found == q.docs.len());
                }
                _ => return Err("invalid fixture labels".into()),
            }
            let coverage = |k| {
                (!q.docs.is_empty()).then(|| {
                    q.docs
                        .iter()
                        .filter(|d| docs.iter().take(k).any(|id| *id == d.as_str()))
                        .count() as f64
                        / q.docs.len() as f64
                })
            };
            let precision = if docs.is_empty() || q.docs.is_empty() {
                None
            } else {
                Some(found as f64 / docs.len() as f64)
            };
            rows.push(json!({
                "id": q.id,
                "top_source_warns_of_gap": result.context.snippets().first().is_some_and(memory_pager::Snippet::possible_record_gap),
                "expected": q.docs,
                "retrieved": docs,
                "status": result.status,
                "used_bytes": result.context.used_tokens(),
                "recall_at_1": coverage(1),
                "recall_at_3": coverage(3),
                "recall_at_5": coverage(5),
                "precision": precision
            }));
        }
        println!(
            "{}",
            json!({"budget_bytes":budget_tokens,"answerable":answerable,"all_expected_docs":complete,"unknown_questions":unknown,"empty_unknown_results":abstained,"questions":rows})
        );
    }
    Ok(())
}
