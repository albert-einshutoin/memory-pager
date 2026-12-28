//! One guarded request over an actual archived transcript. Search results
//! and the cost of its subsequent recalls are separate from request size.
use super::{
    Inputs, Observation, corpus_json, environment, load, load_average,
    measure::{Result, ms},
    sha256::sha256_hex,
    stats::{Summary, rate},
    wait_for_guards,
};
use memory_pager::{Call, History, Message, evidence::from_hex};
use serde_json::{Value, json};
use std::time::Instant;

fn call(index: usize, item: &Observation) -> Call {
    let file = item.source.is_some();
    let scenario = if file {
        "corpus"
    } else {
        item.id.split_whitespace().next().unwrap()
    };
    Call {
        key: format!("benchmark-call-{index}"),
        command: if file {
            format!("cat {}", item.id)
        } else {
            item.id.clone()
        },
        exit: i32::from(!file && index % 17 == 16),
        tags: vec!["benchmark".into(), scenario.into()],
    }
}

fn archive(
    dir: &std::path::Path,
    items: &[Observation],
) -> Result<(History, Vec<Message>, Summary)> {
    let mut messages = vec![
        Message::System {
            content: "Run the deterministic repository audit.".into(),
        },
        Message::User {
            content: "Find every VERIFY marker and report exact values.".into(),
        },
    ];
    let mut writes = Vec::new();
    let mut history: Option<History> = None;
    for (index, item) in items.iter().enumerate() {
        let event = call(index, item);
        let started = Instant::now();
        if let Some(log) = &mut history {
            log.record(event.clone(), &item.body)?;
        } else {
            history = Some(History::create(dir, event.clone(), &item.body)?);
        }
        writes.push(ms(started));
        messages.push(Message::Assistant {
            content: format!("Running `{}`", event.command),
        });
        messages.push(Message::Tool {
            key: event.key,
            content: item.body.clone(),
        });
    }
    let mut history = history.ok_or("no observations")?;
    let digest = history.store().catalog_digest();
    let first = history.records()[0].evidence.clone();
    let retry = history.record(call(0, &items[0]), &items[0].body)?;
    if retry.evidence != first
        || history.store().catalog_digest() != digest
        || history.records().len() != items.len()
    {
        return Err("retry changed the original occurrence or catalog".into());
    }
    Ok((history, messages, Summary::of(&writes)))
}

fn request_chars(messages: &[Message]) -> usize {
    messages.iter().map(|m| m.content().chars().count()).sum()
}

fn check_replay(log: &History, items: &[Observation]) -> Result<Value> {
    let mut latencies = Vec::new();
    let mut hits = 0;
    let mut index = 0;
    for page in log.records().chunks(13) {
        for record in page {
            let item = items.get(index).ok_or("extra catalog record")?;
            if record.call != call(index, item) {
                return Err("changed command, occurrence or exit status".into());
            }
            let started = Instant::now();
            let replay = log.replay(&record.call.key)?;
            let mut restored = String::with_capacity(item.body.len());
            for n in 0..replay.chunks() {
                restored.push_str(replay.chunk(n)?);
            }
            latencies.push(ms(started));
            if restored != item.body
                || sha256_hex(restored.as_bytes()) != sha256_hex(item.body.as_bytes())
            {
                return Err("original or checksum mismatch".into());
            }
            hits += usize::from(restored.contains(&item.needle));
            index += 1;
        }
    }
    if index != items.len() || hits != index {
        return Err("catalog or needle recovery incomplete".into());
    }

    // Include verification and chunk-index creation on the first access.
    let first = &log.records()[0].call.key;
    let started = Instant::now();
    let replay = log.replay(first)?;
    let mut sequential = String::new();
    let mut chunks = Vec::new();
    for n in 0..replay.chunks() {
        let at = if n == 0 { started } else { Instant::now() };
        let text = replay.chunk(n)?;
        chunks.push(ms(at));
        sequential.push_str(text);
    }
    let sequential_ms = ms(started);
    if sequential != items[0].body {
        return Err("sequential replay mismatch".into());
    }
    let last = items.last().ok_or("no observations")?;
    let target = &log.records().last().unwrap().evidence.doc_id;
    let started = Instant::now();
    let result = log.lookup(&last.needle)?;
    let search_ms = ms(started);
    let hit = result
        .evidence
        .as_ref()
        .ok_or_else(|| format!("indexed search failed: {:?}", result.status))?;
    if &hit.doc_id != target || log.store().verify(hit)? != last.needle.as_bytes() {
        return Err("indexed hit did not verify against the target observation".into());
    }
    Ok(json!({
        "occurrence_count":index,
        "catalog_completeness_rate":rate(index,items.len()),
        "needle_recovery_rate":rate(hits,index),
        "exact_reconstruction_rate":rate(latencies.len(),items.len()),
        "checksum_verification_rate":rate(latencies.len(),items.len()),
        "reconstruction_ms":Summary::of(&latencies).to_json(),
        "sequential_chunk_reconstruction_ms":sequential_ms,
        "sequential_chunk_reconstruction_exact":sequential == items[0].body,
        "chunk_recall_ms":Summary::of(&chunks).to_json(),
        "indexed_body_search_exact":true,
        "indexed_body_search_latency_ms":search_ms,
        "search_verifications":result.verifications,
    }))
}

pub fn run(args: &Inputs) -> Result<()> {
    if args.corpus.is_none() && args.observations > 256 {
        return Err("compaction supports at most 256 observations".into());
    }
    let (items, mode, label) = load(args)?;
    if items.is_empty() || items.len() > 256 {
        return Err("compaction expects 1..256 observations".into());
    }
    wait_for_guards(&args.guards)?;
    let load_before = load_average();
    let dir = tempfile::tempdir_in(&args.output_dir)?;
    let (history, messages, writes) = archive(dir.path(), &items)?;
    let baseline = request_chars(&messages);
    let mut checked = 0;
    let mut sent = 0;
    wait_for_guards(&args.guards)?;
    let start = Instant::now();
    let compacted = history.dispatch(
        messages,
        args.context_chars,
        |request| {
            checked += 1;
            Ok(request_chars(request))
        },
        |request| {
            sent += 1;
            Ok(request_chars(request))
        },
    )?;
    let dispatch_ms = ms(start);
    if checked != 1 || sent != 1 || compacted > args.context_chars {
        return Err("provider request was not checked exactly once within budget".into());
    }
    let digest = history.store().catalog_digest();
    drop(history);
    wait_for_guards(&args.guards)?;
    let start = Instant::now();
    let log = History::open(dir.path(), Some(from_hex(&digest)?))?;
    let reopen_ms = ms(start);
    let mut metrics = check_replay(&log, &items)?;
    metrics["baseline_chars"] = json!(baseline);
    metrics["compacted_chars"] = json!(compacted);
    metrics["compression_ratio"] = json!(rate(compacted, baseline));
    metrics["write_ms"] = writes.to_json();
    metrics["compaction_and_dispatch_ms"] = json!(dispatch_ms);
    metrics["reopen_ms"] = json!(reopen_ms);
    metrics["retry_idempotent"] = json!(true);
    metrics["provider_guard_coverage"] = json!(rate(sent, checked));
    let result = json!({
        "schema":"memory-pager-compaction-v1",
        "corpus":corpus_json(&items,mode,&label,args),
        "settings":{"keep_recent":0,"chunk_chars":1024,"counter":"message-content-chars"},
        "metrics":metrics,
        "environment":environment(&load_before,(!args.guards.is_empty()).then_some("guard files absent before archive, dispatch and reopen/replay")),
    });
    drop(log);
    dir.close()?;
    std::fs::write(
        args.output_dir.join("result.json"),
        serde_json::to_string_pretty(&result)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&metrics)?);
    Ok(())
}
