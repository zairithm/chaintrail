//! ChainTrail — follow the money on Solana with an embedded Relate graph.

mod ai;
mod bundle;
mod graph;
mod ingest;
mod queries;
mod solana;
mod web;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::sync::{Arc, Mutex};

use graph::Graph;
use ingest::IngestOptions;
use solana::{ParsedTx, Rpc};

#[derive(Parser)]
#[command(
    name = "chaintrail",
    version,
    about = "Follow the money on Solana — fund-flow forensics on an embedded Relate graph"
)]
struct Cli {
    /// Relate store: a directory, a single `.rl` file, or `:memory:`
    #[arg(
        long,
        global = true,
        default_value = "chaintrail.rl",
        env = "CHAINTRAIL_DB"
    )]
    db: String,
    /// Solana JSON-RPC endpoint
    #[arg(
        long,
        global = true,
        default_value = "https://api.mainnet-beta.solana.com",
        env = "SOLANA_RPC_URL"
    )]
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
    /// Launch forensics: find linked early buyers of a token (bundles, insiders)
    Scan {
        /// Token mint address (omit with --file to replay a saved scan)
        mint: Option<String>,
        /// Launch transactions to read
        #[arg(long, default_value_t = 50)]
        early: usize,
        /// Early buyers whose funding to trace
        #[arg(long, default_value_t = 20)]
        buyers: usize,
        /// Save what was fetched, for offline replay
        #[arg(long)]
        save: Option<String>,
        /// Replay a saved scan instead of calling RPC
        #[arg(long)]
        file: Option<String>,
    },
    /// Export the graph and its queries as a static, browser-only site (Relate WASM)
    Export {
        /// Output folder (GitHub Pages serves `docs/`)
        #[arg(long, default_value = "docs")]
        out: String,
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
            let state = Arc::new(web::AppState {
                graph: Mutex::new(graph),
                rpc,
                progress: Mutex::default(),
            });
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            let listener = tokio::net::TcpListener::bind(addr).await?;
            println!("ChainTrail running at http://{addr}  (store: {})", cli.db);
            axum::serve(listener, web::router(state))
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
        Cmd::Ingest {
            address,
            depth,
            limit,
            fanout,
            save,
        } => {
            let graph = Mutex::new(graph);
            let mut rec: Vec<serde_json::Value> = Vec::new();
            let stats = ingest::ingest(
                &rpc,
                &graph,
                &address,
                &IngestOptions {
                    depth,
                    limit,
                    fanout,
                },
                save.as_ref().map(|_| &mut rec),
                &|m| eprintln!("{m}"),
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
        Cmd::Scan {
            mint,
            early,
            buyers,
            save,
            file,
        } => {
            let data = match (file, mint) {
                (Some(f), _) => serde_json::from_str(
                    &std::fs::read_to_string(&f).with_context(|| format!("reading {f}"))?,
                )?,
                (None, Some(m)) => {
                    let opts = bundle::ScanOptions {
                        early_txs: early,
                        buyers,
                        history_txs: 2,
                    };
                    bundle::fetch(&rpc, &m, &opts, &|msg| eprintln!("{msg}")).await?
                }
                (None, None) => {
                    anyhow::bail!("give a token mint, or --file to replay a saved scan")
                }
            };
            if let Some(path) = save {
                std::fs::write(&path, serde_json::to_string_pretty(&data)?)?;
                eprintln!("saved launch data to {path}");
            }
            let report = bundle::load(&Mutex::new(graph), &data)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::Export { out } => {
            let mut graph = graph;
            export(&mut graph, &out)?;
        }
        Cmd::Query { cypher } => {
            let mut graph = graph;
            println!(
                "{}",
                serde_json::to_string_pretty(&graph.raw(&cypher, serde_json::json!({})))?
            );
        }
    }
    Ok(())
}

/// Write `index.html`, `relate-api.js`, `case.json` and `queries.json` into `out`.
fn export(graph: &mut Graph, out: &str) -> Result<()> {
    use serde_json::json;
    let dir = std::path::Path::new(out);
    std::fs::create_dir_all(dir)?;
    let none = json!({});
    let case = json!({
        "wallets": graph.run("MATCH (w:Wallet) RETURN w.address AS address, coalesce(w.ingested, false) AS ingested,
                              coalesce(w.pool, false) AS pool, coalesce(w.fresh, false) AS fresh,
                              coalesce(w.traced, false) AS traced", none.clone())?,
        "transfers": graph.run("MATCH (a:Wallet)-[t:TRANSFER]->(b:Wallet)
                                RETURN a.address AS from, b.address AS to, t.asset AS asset, t.amount AS amount,
                                       t.signature AS signature, t.time AS time", none.clone())?,
        "tokens": graph.run("MATCH (t:Token) RETURN t.mint AS mint, t.supply AS supply, t.creator AS creator,
                             t.created_slot AS created_slot, t.created_time AS created_time, t.complete AS complete", none.clone())?,
        "bought": graph.run("MATCH (w:Wallet)-[b:BOUGHT]->(t:Token)
                             RETURN w.address AS wallet, t.mint AS mint, b.rank AS rank, b.slot AS slot, b.time AS time,
                                    b.amount AS amount, b.pct AS pct, b.signature AS signature", none.clone())?,
        "created": graph.run("MATCH (w:Wallet)-[:CREATED]->(t:Token) RETURN w.address AS wallet, t.mint AS mint", none.clone())?,
    });
    let queries: serde_json::Map<String, serde_json::Value> = queries::all()
        .into_iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect();
    std::fs::write(dir.join("case.json"), serde_json::to_string(&case)?)?;
    std::fs::write(
        dir.join("queries.json"),
        serde_json::to_string_pretty(&queries)?,
    )?;
    std::fs::write(
        dir.join("relate-api.js"),
        include_str!("../static/relate-api.js"),
    )?;
    let page = include_str!("../static/index.html").replacen(
        "<head>",
        "<head>
<script>window.CT_STATIC = true;</script>",
        1,
    );
    std::fs::write(dir.join("index.html"), page)?;
    std::fs::write(dir.join(".nojekyll"), "")?;
    println!(
        "exported {} wallets, {} transfers, {} tokens to {out}/ (open it over http, e.g. GitHub Pages)",
        case["wallets"].as_array().map_or(0, Vec::len),
        case["transfers"].as_array().map_or(0, Vec::len),
        case["tokens"].as_array().map_or(0, Vec::len)
    );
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
                .map(|x| solana::Transfer {
                    from: x.from,
                    to: x.to,
                    asset: x.asset,
                    amount: x.amount,
                })
                .collect(),
            token_deltas: Vec::new(),
        }
    }
}
