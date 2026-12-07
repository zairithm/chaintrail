//! Breadth-first expansion: pull a wallet's history, then its busiest
//! counterparties' histories, writing every transfer into the graph.

use anyhow::Result;
use std::collections::BTreeSet;
use std::sync::Mutex;

use crate::graph::Graph;
use crate::solana::Rpc;

#[derive(Debug, Default, serde::Serialize)]
pub struct IngestStats {
    pub wallets_expanded: usize,
    pub transactions: usize,
    pub transfers: usize,
}

pub struct IngestOptions {
    pub depth: usize,
    pub limit: usize,
    /// How many counterparties to expand from each wallet per hop.
    pub fanout: usize,
}

pub async fn ingest(
    rpc: &Rpc,
    graph: &Mutex<Graph>,
    seed: &str,
    opts: &IngestOptions,
    mut record: Option<&mut Vec<serde_json::Value>>,
    progress: &(dyn Fn(String) + Sync),
) -> Result<IngestStats> {
    let mut stats = IngestStats::default();
    let mut seen = BTreeSet::new();
    let mut frontier = vec![seed.to_string()];

    let depth = opts.depth.max(1);
    for hop in 0..depth {
        let mut next = Vec::new();
        let n_wallets = frontier.len();
        for (wi, wallet) in frontier.into_iter().enumerate() {
            if !seen.insert(wallet.clone()) {
                continue;
            }
            let short = format!("{}…{}", &wallet[..4], &wallet[wallet.len() - 4..]);
            let step = format!("Hop {} of {depth}, wallet {} of {n_wallets} ({short})", hop + 1, wi + 1);
            progress(format!("{step}: listing transactions"));
            let sigs = rpc.signatures(&wallet, opts.limit).await?;
            let n_sigs = sigs.len();
            for (i, sig) in sigs.into_iter().enumerate() {
                progress(format!("{step}: transaction {} of {n_sigs}", i + 1));
                if graph.lock().unwrap().has_tx(&sig)? {
                    continue;
                }
                let tx = match rpc.transaction(&sig).await {
                    Ok(Some(tx)) => tx,
                    Ok(None) => continue,
                    Err(e) => {
                        eprintln!("  skipping {sig}: {e}");
                        continue;
                    }
                };
                stats.transactions += 1;
                stats.transfers += tx.transfers.len();
                graph.lock().unwrap().add_tx(&tx)?;
                if let Some(rec) = record.as_deref_mut() {
                    let mut v = serde_json::to_value(&tx)?;
                    v["seed"] = serde_json::Value::String(wallet.clone());
                    rec.push(v);
                }
            }
            let mut g = graph.lock().unwrap();
            g.mark_ingested(&wallet)?;
            stats.wallets_expanded += 1;
            if hop + 1 < opts.depth {
                next.extend(g.top_counterparties(&wallet, opts.fanout)?);
            }
        }
        frontier = next;
    }
    Ok(stats)
}
