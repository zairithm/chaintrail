//! "Ask the graph in English": Claude investigates the Relate graph by writing
//! read-only Cypher through one tool, then writes a plain-language case report.
//!
//! There is no official Anthropic SDK for Rust, so this calls the Messages API
//! over HTTP. Credentials: `ANTHROPIC_API_KEY`, else `ANTHROPIC_AUTH_TOKEN`,
//! else a short-lived token from `ant auth print-credentials --access-token`.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::sync::Mutex;

use crate::graph::Graph;
use crate::web::write_keyword;

const API_URL: &str = "https://api.anthropic.com/v1/messages";
const MODEL: &str = "claude-opus-5-5";
const MAX_TOOL_ROUNDS: usize = 10;
const MAX_ROWS: usize = 60;

const SYSTEM: &str = r#"You are ChainTrail's on-chain investigator. You answer questions about Solana fund flows by querying a Relate graph database (Cypher 25, Neo4j-compatible) with the run_cypher tool.

Graph model:
- (:Wallet {address, ingested, pool, fresh, traced})  pool=true marks program-owned accounts (bonding curves, AMM vaults), not people.
- (:Tx {signature, slot, time, fee, ok}) and (:Wallet)-[:SIGNED]->(:Tx)
- (:Wallet)-[:TRANSFER {signature, asset, amount, time}]->(:Wallet)  asset is "SOL", a symbol like "USDC", or a token mint address. time is unix seconds.
- (:Token {mint, supply, creator, created_slot, created_time, complete})
- (:Wallet)-[:CREATED]->(:Token)
- (:Wallet)-[:BOUGHT {slot, time, amount, pct, rank, signature}]->(:Token)  pct = percent of total supply bought in the token's launch window; rank 1 = first buyer.

Cypher tips for this engine: shortest paths use `MATCH p = SHORTEST 1 (a)-[:TRANSFER]->{1,6}(b)`; quantified paths like `-[:TRANSFER]->{1,3}` work; use `coalesce(w.pool, false)` for optional flags; always add LIMIT. Only read queries are allowed.

How to work: run a few focused queries, check the numbers, then answer. Treat links as leads, not proof of who controls a wallet; say what the data does not show. Refer to wallets by their full address so the UI can highlight them.

Answer format: a short markdown report: one-line verdict first, then the evidence as bullets with numbers, then "What this does not prove". Keep it under 250 words."#;

/// One question → Claude explores the graph → report text + the queries it ran.
pub async fn ask(graph: &Mutex<Graph>, question: &str, context: Option<&str>) -> Result<Value> {
    let auth = credentials().await?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()?;

    let tools = json!([{
        "name": "run_cypher",
        "description": "Run one read-only Cypher query against the ChainTrail graph and get up to 60 rows back as JSON. Use it to look up wallets, transfers, tokens and buyers.",
        "strict": true,
        "input_schema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "A single read-only Cypher statement, with LIMIT."}
            },
            "required": ["query"],
            "additionalProperties": false
        }
    }]);

    let mut prompt = question.trim().to_string();
    if let Some(c) = context.filter(|c| !c.trim().is_empty()) {
        prompt =
            format!("Context from the UI (what the user is looking at): {c}\n\nQuestion: {prompt}");
    }
    let mut messages = vec![json!({"role": "user", "content": prompt})];
    let mut queries: Vec<Value> = Vec::new();

    for _ in 0..MAX_TOOL_ROUNDS {
        let body = json!({
            "model": MODEL,
            "max_tokens": 16000,
            "system": SYSTEM,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "medium"},
            "fallbacks": "default",
            "tools": tools,
            "messages": messages,
        });
        let mut req = http
            .post(API_URL)
            .header("anthropic-version", "2026-10-21")
            .header("anthropic-beta", "server-side-fallback-2026-07-01")
            .json(&body);
        req = match &auth {
            Auth::ApiKey(k) => req.header("x-api-key", k),
            Auth::Bearer(t) => req.bearer_auth(t),
        };
        let resp = req.send().await.context("calling the Claude API")?;
        let status = resp.status();
        let msg: Value = resp.json().await.context("Claude API returned non-JSON")?;
        if !status.is_success() {
            let m = msg["error"]["message"].as_str().unwrap_or("unknown error");
            bail!("Claude API error ({status}): {m}");
        }

        match msg["stop_reason"].as_str() {
            Some("refusal") => bail!("Claude declined to answer this request"),
            Some("tool_use") => {
                // Send the assistant turn back unchanged (thinking blocks included).
                messages.push(json!({"role": "assistant", "content": msg["content"]}));
                let mut results = Vec::new();
                for block in msg["content"].as_array().into_iter().flatten() {
                    if block["type"] != "tool_use" {
                        continue;
                    }
                    let id = block["id"].clone();
                    let q = block["input"]["query"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let (content, is_error, n) = run_tool(graph, &q);
                    queries.push(json!({"cypher": q, "rows": n, "error": is_error}));
                    results.push(json!({"type": "tool_result", "tool_use_id": id,
                                        "content": content, "is_error": is_error}));
                }
                messages.push(json!({"role": "user", "content": results}));
            }
            _ => {
                let answer: String = msg["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(json!({"answer": answer, "queries": queries, "model": msg["model"]}));
            }
        }
    }
    bail!("the investigation took too many steps; try a narrower question")
}

fn run_tool(graph: &Mutex<Graph>, query: &str) -> (String, bool, usize) {
    if let Some(w) = write_keyword(query) {
        return (
            format!("Rejected: the graph is read-only ({w} is not allowed)."),
            true,
            0,
        );
    }
    let env = graph.lock().unwrap().raw(query, json!({}));
    if let Some(e) = env.get("error").and_then(Value::as_str) {
        return (format!("Cypher error: {e}"), true, 0);
    }
    let rows = env["rows"].as_array().cloned().unwrap_or_default();
    let n = rows.len();
    let shown: Vec<Value> = rows.into_iter().take(MAX_ROWS).collect();
    let mut text = json!({"columns": env["columns"], "rows": shown, "total_rows": n}).to_string();
    if text.len() > 20_000 {
        text.truncate(20_000);
        text.push_str("… (truncated; add a LIMIT or return fewer columns)");
    }
    (text, false, n)
}

enum Auth {
    ApiKey(String),
    Bearer(String),
}

async fn credentials() -> Result<Auth> {
    if let Ok(k) = std::env::var("ANTHROPIC_API_KEY") {
        if !k.trim().is_empty() {
            return Ok(Auth::ApiKey(k.trim().to_string()));
        }
    }
    if let Ok(t) = std::env::var("ANTHROPIC_AUTH_TOKEN") {
        if !t.trim().is_empty() {
            return Ok(Auth::Bearer(t.trim().to_string()));
        }
    }
    // A profile from `ant auth login`, if the CLI is installed.
    if let Ok(out) = tokio::process::Command::new("ant")
        .args(["auth", "print-credentials", "--access-token"])
        .output()
        .await
    {
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !t.is_empty() {
            return Ok(Auth::Bearer(t));
        }
    }
    Err(anyhow!(
        "AI is not set up: run `ant auth login` (or set ANTHROPIC_API_KEY) and restart ChainTrail"
    ))
}
