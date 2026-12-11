//! "Ask the graph in English": Claude investigates the Relate graph by writing
//! read-only Cypher through one tool, then writes a plain-language case report.
//!
//! Two providers, both over plain HTTP (neither has an official Rust SDK):
//! - Claude (Messages API): `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, or a
//!   token from `ant auth print-credentials --access-token`.
//! - Groq (OpenAI-compatible chat completions, free tier): `GROQ_API_KEY`,
//!   model `openai/gpt-oss-120b` unless `GROQ_MODEL` is set.
//! Whichever is configured first in that order is used.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::sync::Mutex;

use crate::graph::Graph;
use crate::web::write_keyword;

const API_URL: &str = "https://api.anthropic.com/v1/messages";
const GROQ_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
const GROQ_MODEL: &str = "openai/gpt-oss-120b";
const TOOL_DESCRIPTION: &str = "Run one read-only Cypher query against the ChainTrail graph and get up to 60 rows back as JSON. Use it to look up wallets, transfers, tokens and buyers.";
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

Rules for reading the data: wallets with pool=true are bonding curves and AMM vaults. SOL a buyer receives from a pool is trade proceeds (a sale), never "funding", so always exclude pools when looking for funders: `WHERE coalesce(f.pool, false) = false`. A funder is a non-pool wallet that sent SOL to a buyer. If the user's context includes ChainTrail's own launch analysis, start from it and use queries to check and add detail rather than redo it.

How to work: run a few focused queries, check the numbers, then answer. Treat links as leads, not proof of who controls a wallet; say what the data does not show. Refer to wallets by their full address so the UI can highlight them.

Answer format: a short markdown report: one-line verdict first, then the evidence as bullets with numbers, then "What this does not prove". Keep it under 250 words."#;

/// One question → Claude explores the graph → report text + the queries it ran.
pub async fn ask(graph: &Mutex<Graph>, question: &str, context: Option<&str>) -> Result<Value> {
    let auth = credentials().await?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()?;
    let mut prompt = question.trim().to_string();
    if let Some(c) = context.filter(|c| !c.trim().is_empty()) {
        prompt =
            format!("Context from the UI (what the user is looking at): {c}\n\nQuestion: {prompt}");
    }
    let auth = match auth {
        Auth::Groq(key) => return ask_groq(&http, &key, graph, &prompt).await,
        other => other,
    };

    let tools = json!([{
        "name": "run_cypher",
        "description": TOOL_DESCRIPTION,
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
            Auth::Groq(_) => unreachable!(),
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
                    let (content, is_error, n) = run_tool(graph, &q, MAX_ROWS, 20_000);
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

/// The same investigation loop on Groq's OpenAI-compatible API.
async fn ask_groq(http: &reqwest::Client, key: &str, graph: &Mutex<Graph>, prompt: &str) -> Result<Value> {
    let model = std::env::var("GROQ_MODEL").ok().filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| GROQ_MODEL.to_string());
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "run_cypher",
            "description": TOOL_DESCRIPTION,
            "parameters": {
                "type": "object",
                "properties": {"query": {"type": "string", "description": "A single read-only Cypher statement, with LIMIT."}},
                "required": ["query"]
            }
        }
    }]);
    let mut messages = vec![
        json!({"role": "system", "content": SYSTEM}),
        json!({"role": "user", "content": prompt}),
    ];
    let mut queries: Vec<Value> = Vec::new();
    // Groq's free tier allows ~8k tokens a minute and every round resends the
    // whole conversation, so keep it short: low reasoning effort, small results,
    // and at most GROQ_ROUNDS rounds, the last of which must answer.
    const GROQ_ROUNDS: usize = 6;
    for round in 0..GROQ_ROUNDS {
        let last = round + 1 == GROQ_ROUNDS;
        let mut body = json!({"model": model, "messages": messages, "tools": tools,
                              "tool_choice": if last { "none" } else { "auto" },
                              "max_completion_tokens": 2048});
        if model.starts_with("openai/gpt-oss") {
            body["reasoning_effort"] = json!("low");
        }
        let mut attempt = 0;
        let (status, msg) = loop {
            let resp = http.post(GROQ_URL).bearer_auth(key).json(&body).send().await
                .context("calling the Groq API")?;
            let status = resp.status();
            let wait = resp.headers().get("retry-after")
                .and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<f64>().ok());
            let msg: Value = resp.json().await.context("Groq API returned non-JSON")?;
            // Free-tier rate limit: wait it out (up to 3 times, 40 s each) instead of failing.
            if status.as_u16() == 429 && attempt < 3 {
                attempt += 1;
                let secs = wait.unwrap_or(20.0).clamp(1.0, 40.0);
                tokio::time::sleep(std::time::Duration::from_secs_f64(secs)).await;
                continue;
            }
            break (status, msg);
        };
        if !status.is_success() {
            let m = msg["error"]["message"].as_str().unwrap_or("unknown error");
            bail!("Groq API error ({status}): {m}");
        }
        let choice = &msg["choices"][0];
        let reply = &choice["message"];
        let calls = reply["tool_calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            let answer = reply["content"].as_str().unwrap_or_default().to_string();
            return Ok(json!({"answer": answer, "queries": queries, "model": format!("{model} (Groq)")}));
        }
        // Send back only the fields the API accepts as input.
        messages.push(json!({"role": "assistant", "content": reply["content"], "tool_calls": calls}));
        for call in &calls {
            let args: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap_or("{}"))
                .unwrap_or(Value::Null);
            let q = args["query"].as_str().unwrap_or_default().to_string();
            let (content, is_error, n) = if q.is_empty() {
                ("Error: pass a Cypher statement in `query`.".to_string(), true, 0)
            } else {
                run_tool(graph, &q, 15, 2_000)
            };
            if !q.is_empty() {
                queries.push(json!({"cypher": q, "rows": n, "error": is_error}));
            }
            messages.push(json!({"role": "tool", "tool_call_id": call["id"], "content": content}));
        }
    }
    bail!("the investigation took too many steps; try a narrower question")
}

fn run_tool(graph: &Mutex<Graph>, query: &str, max_rows: usize, max_chars: usize) -> (String, bool, usize) {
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
    let shown: Vec<Value> = rows.into_iter().take(max_rows).collect();
    let mut text = json!({"columns": env["columns"], "rows": shown, "total_rows": n}).to_string();
    if text.len() > max_chars {
        let mut cut = max_chars;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("… (truncated; add a LIMIT or return fewer columns)");
    }
    (text, false, n)
}

enum Auth {
    ApiKey(String),
    Bearer(String),
    Groq(String),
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
    if let Ok(k) = std::env::var("GROQ_API_KEY") {
        if !k.trim().is_empty() {
            return Ok(Auth::Groq(k.trim().to_string()));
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
        "AI is not set up: set GROQ_API_KEY (free at console.groq.com) or ANTHROPIC_API_KEY, or run `ant auth login`, then restart ChainTrail"
    ))
}
