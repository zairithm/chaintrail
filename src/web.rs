//! HTTP API + the single-page investigation UI.

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::bundle::{self, ScanOptions};
use crate::graph::Graph;
use crate::ingest::{IngestOptions, ingest};
use crate::solana::Rpc;

pub struct AppState {
    pub graph: Mutex<Graph>,
    pub rpc: Rpc,
    /// Latest human-readable progress line of a long-running scan.
    pub progress: Mutex<String>,
}

type S = State<Arc<AppState>>;

struct ApiError(anyhow::Error);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": self.0.to_string()})),
        )
            .into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}
type ApiResult = Result<Json<Value>, ApiError>;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../static/index.html")) }),
        )
        .route("/api/graph", get(graph))
        .route("/api/stats", get(stats))
        .route("/api/insights", get(insights))
        .route("/api/trail", get(trail))
        .route("/api/patterns", get(patterns))
        .route("/api/ingest", post(do_ingest))
        .route("/api/cypher", post(cypher))
        .route("/api/tokens", get(tokens))
        .route("/api/token", get(token_report))
        .route("/api/token/scan", post(token_scan))
        .route("/api/progress", get(progress))
        .route("/api/ask", post(ask))
        .route("/api/queries", get(queries))
        .with_state(state)
}

async fn graph(State(s): S) -> ApiResult {
    Ok(Json(s.graph.lock().unwrap().snapshot()?))
}

async fn stats(State(s): S) -> ApiResult {
    Ok(Json(s.graph.lock().unwrap().stats()?))
}

#[derive(Deserialize)]
struct Addr {
    address: String,
}
async fn insights(State(s): S, Query(q): Query<Addr>) -> ApiResult {
    Ok(Json(s.graph.lock().unwrap().insights(&q.address)?))
}

#[derive(Deserialize)]
struct TrailQ {
    from: String,
    to: String,
}
async fn trail(State(s): S, Query(q): Query<TrailQ>) -> ApiResult {
    Ok(Json(s.graph.lock().unwrap().trail(&q.from, &q.to)?))
}

#[derive(Deserialize)]
struct PatternQ {
    kind: String,
}
async fn patterns(State(s): S, Query(q): Query<PatternQ>) -> ApiResult {
    Ok(Json(s.graph.lock().unwrap().patterns(&q.kind)?))
}

#[derive(Deserialize)]
struct IngestReq {
    address: String,
    #[serde(default = "two")]
    depth: usize,
    #[serde(default = "twenty_five")]
    limit: usize,
}
fn two() -> usize {
    2
}
fn twenty_five() -> usize {
    25
}
fn check_address(a: &str) -> Result<String, ApiError> {
    let a = a.trim().to_string();
    if a.len() < 32 || a.len() > 44 || !a.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(anyhow::anyhow!("that does not look like a Solana address").into());
    }
    Ok(a)
}

async fn do_ingest(State(s): S, Json(r): Json<IngestReq>) -> ApiResult {
    let address = check_address(&r.address)?;
    let opts = IngestOptions {
        depth: r.depth.clamp(1, 3),
        limit: r.limit.clamp(1, 100),
        fanout: 5,
    };
    let set = |m: String| *s.progress.lock().unwrap() = m;
    let result = ingest(&s.rpc, &s.graph, &address, &opts, None, &set).await;
    set(String::new());
    Ok(Json(serde_json::to_value(result?)?))
}

async fn tokens(State(s): S) -> ApiResult {
    Ok(Json(json!(bundle::list(&mut s.graph.lock().unwrap())?)))
}

#[derive(Deserialize)]
struct MintQ {
    mint: String,
}
async fn token_report(State(s): S, Query(q): Query<MintQ>) -> ApiResult {
    Ok(Json(bundle::analyze(
        &mut s.graph.lock().unwrap(),
        q.mint.trim(),
    )?))
}

async fn token_scan(State(s): S, Json(q): Json<MintQ>) -> ApiResult {
    let mint = check_address(&q.mint)?;
    let set = |m: String| *s.progress.lock().unwrap() = m;
    let result = async {
        let data = bundle::fetch(&s.rpc, &mint, &ScanOptions::default(), &set).await?;
        set("Asking the graph who is connected…".into());
        bundle::load(&s.graph, &data)
    }
    .await;
    set(String::new());
    Ok(Json(result?))
}

#[derive(Deserialize)]
struct AskReq {
    question: String,
    #[serde(default)]
    context: Option<String>,
}
async fn ask(State(s): S, Json(r): Json<AskReq>) -> ApiResult {
    if r.question.trim().is_empty() {
        return Err(anyhow::anyhow!("ask a question first").into());
    }
    Ok(Json(
        crate::ai::ask(&s.graph, &r.question, r.context.as_deref()).await?,
    ))
}

/// Every shared read query by name, so the UI can show the Cypher behind a finding.
async fn queries() -> ApiResult {
    let map: serde_json::Map<String, Value> = crate::queries::all()
        .into_iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
        .collect();
    Ok(Json(Value::Object(map)))
}

async fn progress(State(s): S) -> ApiResult {
    Ok(Json(json!({"message": *s.progress.lock().unwrap()})))
}

#[derive(Deserialize)]
struct CypherReq {
    query: String,
}
/// Read-only Cypher console over the investigation graph.
async fn cypher(State(s): S, Json(r): Json<CypherReq>) -> ApiResult {
    if let Some(w) = write_keyword(&r.query) {
        return Err(anyhow::anyhow!("the console is read-only ({w} is not allowed)").into());
    }
    let env = s.graph.lock().unwrap().raw(&r.query, json!({}));
    if let Some(e) = env.get("error").and_then(Value::as_str) {
        return Err(anyhow::anyhow!("{e}").into());
    }
    Ok(Json(
        json!({"columns": env["columns"], "rows": env["rows"]}),
    ))
}

/// The first write/side-effect keyword in `query`, matched as a whole word
/// (so `t.asset` or `created_at` don't trip the guard).
pub fn write_keyword(query: &str) -> Option<&'static str> {
    const BLOCKED: [&str; 8] = [
        "CREATE", "MERGE", "DELETE", "SET", "REMOVE", "DROP", "LOAD", "CALL",
    ];
    query
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .find_map(|tok| {
            BLOCKED
                .iter()
                .copied()
                .find(|b| tok.eq_ignore_ascii_case(b))
        })
}

#[cfg(test)]
mod tests {
    use super::write_keyword;

    #[test]
    fn read_only_guard_matches_whole_words() {
        assert_eq!(
            write_keyword("MATCH ()-[t]->() RETURN t.asset AS asset, t.created_at"),
            None
        );
        assert_eq!(write_keyword("MATCH (n) SET n.x = 1"), Some("SET"));
        assert_eq!(write_keyword("match (n) detach delete n"), Some("DELETE"));
        assert_eq!(
            write_keyword("LOAD CSV FROM 'x' AS r RETURN r"),
            Some("LOAD")
        );
        assert_eq!(write_keyword("CALL db.labels()"), Some("CALL"));
    }
}
