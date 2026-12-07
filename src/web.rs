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

use crate::graph::Graph;
use crate::ingest::{IngestOptions, ingest};
use crate::solana::Rpc;

pub struct AppState {
    pub graph: Mutex<Graph>,
    pub rpc: Rpc,
}

type S = State<Arc<AppState>>;

struct ApiError(anyhow::Error);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, Json(json!({"error": self.0.to_string()}))).into_response()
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
        .route("/", get(|| async { Html(include_str!("../static/index.html")) }))
        .route("/api/graph", get(graph))
        .route("/api/stats", get(stats))
        .route("/api/insights", get(insights))
        .route("/api/trail", get(trail))
        .route("/api/patterns", get(patterns))
        .route("/api/ingest", post(do_ingest))
        .route("/api/cypher", post(cypher))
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
async fn do_ingest(State(s): S, Json(r): Json<IngestReq>) -> ApiResult {
    let address = r.address.trim().to_string();
    if address.len() < 32 || address.len() > 44 || !address.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(anyhow::anyhow!("that does not look like a Solana address").into());
    }
    let opts = IngestOptions { depth: r.depth.clamp(1, 3), limit: r.limit.clamp(1, 100), fanout: 5 };
    let stats = ingest(&s.rpc, &s.graph, &address, &opts, None).await?;
    Ok(Json(serde_json::to_value(stats)?))
}

#[derive(Deserialize)]
struct CypherReq {
    query: String,
}
/// Read-only Cypher console over the investigation graph.
async fn cypher(State(s): S, Json(r): Json<CypherReq>) -> ApiResult {
    let upper = r.query.to_uppercase();
    for w in ["CREATE", "MERGE", "DELETE", "SET ", "REMOVE", "DROP", "LOAD CSV", "CALL "] {
        if upper.contains(w) {
            return Err(anyhow::anyhow!("the console is read-only ({} is not allowed)", w.trim()).into());
        }
    }
    let env = s.graph.lock().unwrap().raw(&r.query, json!({}));
    if let Some(e) = env.get("error").and_then(Value::as_str) {
        return Err(anyhow::anyhow!("{e}").into());
    }
    Ok(Json(json!({"columns": env["columns"], "rows": env["rows"]})))
}
