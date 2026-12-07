//! ChainTrail — follow the money on Solana with an embedded Relate graph.

mod graph;
mod ingest;
mod solana;
mod web;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::sync::{Arc, Mutex};

use graph::Graph;
use ingest::IngestOptions;
use solana::{ParsedTx, Rpc};

#[derive(Parser)]
#[command(name = "chaintrail", version, about = "Follow the money on Solana — fund-flow forensics on an embedded Relate graph")]
struct Cli {
    /// Relate store: a directory, a single `.rl` file, or `:memory:`
    #[arg(long, global = true, default_value = "chaintrail.rl", env = "CHAINTRAIL_DB")]
    db: String,
    /// Solana JSON-RPC endpoint
    #[arg(long, global = true, default_value = "https://api.mainnet-beta.solana.com", env = "SOLANA_RPC_URL")]
    rpc: String,
    /// Delay between RPC calls in milliseconds (the public endpoint is rate limited)
    #[arg(long, global = true, default_value_t = 250)]
    rpc_delay_ms: u64,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start the web UI and API (default port 3000)
    Serve {
        #[arg(long, default_value_t = 3000)]
        port: u16,
    },
    /// Pull a wallet's history (and its counterparties') into the graph
    Ingest {
        address: String,
        /// Hops to expand from the seed wallet
        #[arg(long, default_value_t = 2)]
        depth: usize,
        /// Transactions to fetch per wallet
        #[arg(long, default_value_t = 25)]
        limit: usize,
        /// Counterparties to expand per wallet per hop
        #[arg(long, default_value_t = 5)]
        fanout: usize,
        /// Also save the parsed transactions to a JSON file (for offline demos)
        #[arg(long)]
        save: Option<String>,
    },
    /// Load the bundled offline demo dataset (no RPC needed)
    Demo {
        #[arg(long, default_value = "data/demo.json")]
        file: String,
    },
    /// Run one Cypher statement against the graph and print the result
    Query { cypher: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let rpc = Rpc::new(&cli.rpc, cli.rpc_delay_ms);
    let graph = Graph::open(&cli.db).with_context(|| format!("opening Relate store {}", cli.db))?;

    match cli.cmd {
        Cmd::Serve { port } => {
            let state = Arc::new(web::AppState { graph: Mutex::new(graph), rpc });
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            let listener = tokio::net::TcpListener::bind(addr).await?;
            println!("ChainTrail running at http://{addr}  (store: {})", cli.db);
            axum::serve(listener, web::router(state))
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
        Cmd::Ingest { address, depth, limit, fanout, save } => {
            let graph = Mutex::new(graph);
            let mut rec: Vec<serde_json::Value> = Vec::new();
            let stats = ingest::ingest(
                &rpc,
                &graph,
                &address,
                &IngestOptions { depth, limit, fanout },
                save.as_ref().map(|_| &mut rec),
            )
            .await?;
            if let Some(path) = save {
                std::fs::write(&path, serde_json::to_string_pretty(&rec)?)?;
                println!("saved {} transactions to {path}", rec.len());
            }
            println!("{}", serde_json::to_string_pretty(&stats)?);
            println!("{}", graph.lock().unwrap().stats()?);
        }
        Cmd::Demo { file } => {
            let mut graph = graph;
            let txs: Vec<DemoTx> = serde_json::from_str(
                &std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?,
            )?;
            let mut seeds = std::collections::BTreeSet::new();
            for t in &txs {
                graph.add_tx(&t.clone().into())?;
                seeds.insert(t.seed.clone());
            }
            for s in seeds.into_iter().flatten() {
                graph.mark_ingested(&s)?;
            }
            println!("loaded {} transactions from {file}", txs.len());
            println!("{}", graph.stats()?);
        }
        Cmd::Query { cypher } => {
            let mut graph = graph;
            println!("{}", serde_json::to_string_pretty(&graph.raw(&cypher, serde_json::json!({})))?);
        }
    }
    Ok(())
}

/// A saved transaction, optionally tagged with the wallet whose history it came from.
#[derive(Clone, serde::Deserialize)]
struct DemoTx {
    signature: String,
    slot: i64,
    time: i64,
    fee_sol: f64,
    ok: bool,
    signer: String,
    transfers: Vec<DemoTransfer>,
    #[serde(default)]
    seed: Option<String>,
}
#[derive(Clone, serde::Deserialize)]
struct DemoTransfer {
    from: String,
    to: String,
    asset: String,
    amount: f64,
}
impl From<DemoTx> for ParsedTx {
    fn from(t: DemoTx) -> Self {
        ParsedTx {
            signature: t.signature,
            slot: t.slot,
            time: t.time,
            fee_sol: t.fee_sol,
            ok: t.ok,
            signer: t.signer,
            transfers: t
                .transfers
                .into_iter()
                .map(|x| solana::Transfer { from: x.from, to: x.to, asset: x.asset, amount: x.amount })
                .collect(),
        }
    }
}
