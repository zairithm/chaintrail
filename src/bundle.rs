//! Token-launch forensics: who really bought a new token at launch?
//!
//! Given a token mint, ChainTrail reads the token's first transactions, works
//! out the early buyers (the wallets that signed and paid for each buy), traces
//! where each buyer's SOL came from, and then asks the Relate graph:
//!
//! * which buyers were funded by the **same wallet** (one operator, many wallets),
//! * which buyers were funded by the **creator** (directly or through one hop),
//! * which buyers bought in the **creation slot** (a launch bundle),
//! * which buyers **moved funds between each other**.
//!
//! Extra graph model:
//!   (:Token {mint, supply, creator, created_slot, created_time})
//!   (:Wallet)-[:CREATED]->(:Token)
//!   (:Wallet)-[:BOUGHT {slot, time, amount, pct, rank, signature}]->(:Token)
//!   (:Wallet {pool: true})   program-owned accounts such as bonding curves
//!
//! Fetching (RPC) and analysis (Cypher) are separate, so a saved launch can be
//! replayed offline and the same queries can run in the browser build.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::graph::{Graph, Row};
use crate::queries as q;
use crate::solana::{ParsedTx, Rpc};

const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";
/// A wallet whose first ever activity is this close before its buy is "fresh".
const FRESH_SECS: i64 = 24 * 3600;

pub struct ScanOptions {
    /// Launch transactions to read, oldest first.
    pub early_txs: usize,
    /// Early buyers whose funding to trace.
    pub buyers: usize,
    /// Oldest transactions to read from each buyer's history.
    pub history_txs: usize,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            early_txs: 50,
            buyers: 20,
            history_txs: 2,
        }
    }
}

/// The first transactions in one buyer's history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuyerHistory {
    pub buyer: String,
    /// False if the wallet has more than one page of history (an old wallet:
    /// its first transactions, and so its original funder, were not reached).
    pub complete: bool,
    pub first_txs: Vec<ParsedTx>,
}

/// Everything fetched about one launch. Serializable for offline replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchData {
    pub mint: String,
    pub supply: f64,
    /// True if `early` really starts at the token's first transaction.
    pub reached_genesis: bool,
    pub early: Vec<ParsedTx>,
    /// Program-owned token holders (bonding curves, AMM vaults).
    pub pools: Vec<String>,
    pub histories: Vec<BuyerHistory>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Buy {
    pub buyer: String,
    pub rank: usize,
    pub slot: i64,
    pub time: i64,
    pub amount: f64,
    pub signature: String,
}

/// Pull a launch from Solana RPC. `progress` receives human-readable updates.
pub async fn fetch(
    rpc: &Rpc,
    mint: &str,
    opts: &ScanOptions,
    progress: &(dyn Fn(String) + Sync),
) -> Result<LaunchData> {
    progress("Checking the token…".into());
    let supply = rpc.token_supply(mint).await?;
    progress("Finding the token's first transactions…".into());
    let (sigs, reached_genesis) = rpc.oldest_signatures(mint, 20).await?;
    if sigs.is_empty() {
        bail!("no transactions found for {mint}");
    }
    let n = sigs.len().min(opts.early_txs);
    let mut early = Vec::new();
    for (i, sig) in sigs.iter().take(n).enumerate() {
        progress(format!("Reading launch transaction {}/{n}…", i + 1));
        match rpc.transaction(sig).await {
            Ok(Some(tx)) => early.push(tx),
            Ok(None) => {}
            Err(e) => eprintln!("  skipping {sig}: {e}"),
        }
    }

    progress("Telling wallets apart from pools…".into());
    let holders: BTreeSet<String> = early
        .iter()
        .flat_map(|t| {
            t.token_deltas
                .iter()
                .filter(|d| d.mint == mint)
                .map(|d| d.owner.clone())
        })
        .collect();
    let owners = rpc
        .account_owners(&holders.into_iter().collect::<Vec<_>>())
        .await?;
    let pools: Vec<String> = owners
        .into_iter()
        .filter(|(_, o)| matches!(o, Some(p) if p != SYSTEM_PROGRAM))
        .map(|(a, _)| a)
        .collect();

    let buys = find_buys(mint, &early, &pools);
    let mut histories = Vec::new();
    let m = buys.len().min(opts.buyers);
    for (i, b) in buys.iter().take(m).enumerate() {
        progress(format!("Tracing who funded buyer {}/{m}…", i + 1));
        let (sigs, complete) = match rpc.oldest_signatures(&b.buyer, 1).await {
            Ok(x) => x,
            Err(e) => {
                eprintln!("  skipping history of {}: {e}", b.buyer);
                continue;
            }
        };
        let mut first_txs = Vec::new();
        if complete {
            for sig in sigs.iter().take(opts.history_txs) {
                if let Ok(Some(tx)) = rpc.transaction(sig).await {
                    first_txs.push(tx);
                }
            }
        }
        histories.push(BuyerHistory {
            buyer: b.buyer.clone(),
            complete,
            first_txs,
        });
    }
    Ok(LaunchData {
        mint: mint.to_string(),
        supply,
        reached_genesis,
        early,
        pools,
        histories,
    })
}

/// Early buys, one per buyer, in order. The buyer is the wallet that signed and
/// paid; the amount is what the signer received (or, for bots that route tokens
/// to another owner, what non-pool wallets received in total).
pub fn find_buys(mint: &str, early: &[ParsedTx], pools: &[String]) -> Vec<Buy> {
    let pools: BTreeSet<&str> = pools.iter().map(String::as_str).collect();
    let mut buys: Vec<Buy> = Vec::new();
    for tx in early {
        if pools.contains(tx.signer.as_str()) {
            continue;
        }
        let gains: Vec<_> = tx
            .token_deltas
            .iter()
            .filter(|d| d.mint == mint && d.delta > 0.0 && !pools.contains(d.owner.as_str()))
            .collect();
        if gains.is_empty() {
            continue;
        }
        let amount = gains
            .iter()
            .find(|d| d.owner == tx.signer)
            .map(|d| d.delta)
            .unwrap_or_else(|| gains.iter().map(|d| d.delta).sum());
        if let Some(b) = buys.iter_mut().find(|b| b.buyer == tx.signer) {
            b.amount += amount;
        } else {
            buys.push(Buy {
                buyer: tx.signer.clone(),
                rank: buys.len() + 1,
                slot: tx.slot,
                time: tx.time,
                amount,
                signature: tx.signature.clone(),
            });
        }
    }
    buys
}

/// Write a fetched launch into the graph, then analyze it.
pub fn load(graph: &Mutex<Graph>, data: &LaunchData) -> Result<Value> {
    let mut g = graph.lock().unwrap();
    let txs = data
        .early
        .iter()
        .chain(data.histories.iter().flat_map(|h| h.first_txs.iter()));
    for tx in txs {
        if !g.has_tx(&tx.signature)? {
            g.add_tx(tx)?;
        }
    }
    g.run(
        "UNWIND $pools AS p MERGE (w:Wallet {address: p}) SET w.pool = true",
        json!({"pools": data.pools}),
    )?;

    let Some(first) = data.early.first() else {
        bail!("no launch transactions")
    };
    // Without the token's very first transaction we cannot know the creator or
    // the creation slot, so those signals are left out rather than guessed.
    let (creator, slot, time) = if data.reached_genesis {
        (first.signer.clone(), json!(first.slot), json!(first.time))
    } else {
        (String::new(), Value::Null, Value::Null)
    };
    g.run(
        "MERGE (t:Token {mint: $mint})
         SET t.supply = $supply, t.creator = $creator, t.created_slot = $slot,
             t.created_time = $time, t.complete = $complete
         WITH t WHERE $creator <> ''
         MERGE (c:Wallet {address: $creator})
         MERGE (c)-[:CREATED]->(t)",
        json!({"mint": data.mint, "supply": data.supply, "creator": creator, "slot": slot,
               "time": time, "complete": data.reached_genesis}),
    )?;

    let buys = find_buys(&data.mint, &data.early, &data.pools);
    let first_seen: BTreeMap<&str, (bool, Option<i64>)> = data
        .histories
        .iter()
        .map(|h| {
            (
                h.buyer.as_str(),
                (h.complete, h.first_txs.first().map(|t| t.time)),
            )
        })
        .collect();
    let rows: Vec<Value> = buys
        .iter()
        .map(|b| {
            let (complete, seen) = first_seen.get(b.buyer.as_str()).copied().unwrap_or((false, None));
            let fresh = complete && seen.is_some_and(|s| b.time - s <= FRESH_SECS);
            json!({"buyer": b.buyer, "rank": b.rank, "slot": b.slot, "time": b.time,
                   "amount": b.amount, "pct": if data.supply > 0.0 { b.amount / data.supply * 100.0 } else { 0.0 },
                   "sig": b.signature, "traced": first_seen.contains_key(b.buyer.as_str()),
                   "fresh": fresh})
        })
        .collect();
    g.run(
        "MATCH (t:Token {mint: $mint})
         UNWIND $rows AS r
         MERGE (w:Wallet {address: r.buyer})
         SET w.traced = r.traced, w.fresh = r.fresh
         MERGE (w)-[b:BOUGHT]->(t)
         SET b.rank = r.rank, b.slot = r.slot, b.time = r.time, b.amount = r.amount,
             b.pct = r.pct, b.signature = r.sig",
        json!({"mint": data.mint, "rows": rows}),
    )?;
    analyze(&mut g, &data.mint)
}

fn buyers_n(n: usize) -> String {
    if n == 1 {
        "1 buyer".into()
    } else {
        format!("{n} buyers")
    }
}

fn s(r: &Row, k: &str) -> String {
    r.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}
fn strs(r: &Row, k: &str) -> Vec<String> {
    r.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Score a launch that is already in the graph.
pub fn analyze(g: &mut Graph, mint: &str) -> Result<Value> {
    let p = json!({"mint": mint});
    let tok = g.run(q::LAUNCH_TOKEN, p.clone())?;
    let Some(tok) = tok.first() else {
        bail!("{mint} has not been scanned yet")
    };
    let creator = s(tok, "creator");

    let buyers = g.run(q::LAUNCH_BUYERS, p.clone())?;

    let mut flags: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
    let mut clusters = Vec::new();
    let mut edges: Vec<Value> = Vec::new();

    if buyers.iter().any(|b| s(b, "address") == creator) {
        flags.entry(creator.clone()).or_default().insert("creator");
    }
    for r in g.run(q::LAUNCH_SHARED_FUNDERS, p.clone())? {
        let (funder, ws) = (s(&r, "funder"), strs(&r, "buyers"));
        for w in &ws {
            flags.entry(w.clone()).or_default().insert("shared funder");
            edges.push(json!({"from": funder, "to": w, "kind": "funded"}));
        }
        clusters.push(
            json!({"kind": "shared_funder", "funder": funder, "wallets": ws,
            "title": format!("{} funded by the same wallet", buyers_n(ws.len()))}),
        );
    }
    let linked: Vec<String> = g
        .run(q::LAUNCH_CREATOR_LINKED, p.clone())?
        .iter()
        .map(|r| s(r, "buyer"))
        .collect();
    if !linked.is_empty() {
        for w in &linked {
            flags.entry(w.clone()).or_default().insert("creator-funded");
        }
        clusters.push(
            json!({"kind": "creator_linked", "funder": creator, "wallets": linked,
            "title": format!("{} received money from the creator", buyers_n(linked.len()))}),
        );
    }
    let bundled: Vec<String> = g
        .run(q::LAUNCH_CREATION_SLOT, p.clone())?
        .iter()
        .map(|r| s(r, "buyer"))
        .collect();
    if !bundled.is_empty() {
        for w in &bundled {
            flags
                .entry(w.clone())
                .or_default()
                .insert("same block as launch");
        }
        clusters.push(json!({"kind": "launch_bundle", "wallets": bundled,
            "title": format!("{} bought in the creation block", buyers_n(bundled.len()))}));
    }
    let links = g.run(q::LAUNCH_BUYER_LINKS, p.clone())?;
    if !links.is_empty() {
        let mut ws = BTreeSet::new();
        for r in &links {
            let (a, b) = (s(r, "from"), s(r, "to"));
            flags.entry(a.clone()).or_default().insert("linked buyer");
            flags.entry(b.clone()).or_default().insert("linked buyer");
            edges.push(json!({"from": a, "to": b, "kind": "transfer"}));
            ws.insert(a);
            ws.insert(b);
        }
        clusters.push(json!({"kind": "buyer_links", "wallets": ws,
            "title": format!("{} sent money to each other", buyers_n(ws.len()))}));
    }

    // Funding edges for the picture (every traced buyer's non-pool SOL sources).
    for r in g.run(q::LAUNCH_FUNDING_EDGES, p.clone())? {
        let e = json!({"from": s(&r, "funder"), "to": s(&r, "buyer"), "kind": "funded"});
        if !edges.contains(&e) {
            edges.push(e);
        }
    }

    let total_pct: f64 = buyers.iter().filter_map(|b| b["pct"].as_f64()).sum();
    let mut flagged_pct = 0.0;
    let fresh = buyers
        .iter()
        .filter(|b| b["fresh"].as_bool() == Some(true))
        .count();
    let out_buyers: Vec<Value> = buyers
        .iter()
        .map(|b| {
            let a = s(b, "address");
            let mut f: Vec<&str> = flags
                .get(&a)
                .map(|x| x.iter().copied().collect())
                .unwrap_or_default();
            if b["fresh"].as_bool() == Some(true) {
                f.push("fresh wallet");
            }
            let suspicious = flags.contains_key(&a);
            if suspicious {
                flagged_pct += b["pct"].as_f64().unwrap_or(0.0);
            }
            json!({"address": a, "rank": b["rank"], "slot": b["slot"], "amount": b["amount"],
                   "pct": b["pct"], "traced": b["traced"], "flags": f, "suspicious": suspicious})
        })
        .collect();

    let risk = if flagged_pct >= 15.0 || (clusters.len() >= 2 && flagged_pct >= 8.0) {
        "high"
    } else if flagged_pct >= 5.0 || (!clusters.is_empty() && flagged_pct >= 1.0) {
        "medium"
    } else {
        "low"
    };
    let mut reasons: Vec<String> = clusters
        .iter()
        .map(|c| c["title"].as_str().unwrap_or_default().to_string())
        .collect();
    if fresh > 0 {
        reasons.push(format!(
            "{} {} (first activity under 24h before buying)",
            buyers_n(fresh),
            if fresh == 1 {
                "was a brand-new wallet"
            } else {
                "were brand-new wallets"
            }
        ));
    }
    if reasons.is_empty() {
        reasons.push("No links found between the early buyers".into());
    }
    if tok["complete"].as_bool() != Some(true) {
        reasons.push("Token history is too long to reach its first transaction, so creator and launch-block checks were skipped".into());
    }

    Ok(json!({
        "mint": mint,
        "supply": tok["supply"],
        "creator": creator,
        "created_slot": tok["slot"],
        "created_time": tok["time"],
        "complete": tok["complete"],
        "buyers": out_buyers,
        "clusters": clusters,
        "edges": edges,
        "early_pct": (total_pct * 100.0).round() / 100.0,
        "flagged_pct": (flagged_pct * 100.0).round() / 100.0,
        "risk": risk,
        "reasons": reasons,
    }))
}

/// Tokens already scanned into the graph.
pub fn list(g: &mut Graph) -> Result<Vec<Row>> {
    g.run(q::LAUNCH_LIST, json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solana::{TokenDelta, Transfer};

    const MINT: &str = "MintXpump";
    const CURVE: &str = "Curve";

    fn tx(
        sig: &str,
        slot: i64,
        signer: &str,
        gains: &[(&str, f64)],
        sol: &[(&str, &str, f64)],
    ) -> ParsedTx {
        let mut token_deltas: Vec<TokenDelta> = gains
            .iter()
            .map(|(o, d)| TokenDelta {
                owner: (*o).into(),
                mint: MINT.into(),
                delta: *d,
            })
            .collect();
        let total: f64 = gains.iter().map(|g| g.1).sum();
        token_deltas.push(TokenDelta {
            owner: CURVE.into(),
            mint: MINT.into(),
            delta: -total,
        });
        ParsedTx {
            signature: sig.into(),
            slot,
            time: 1_700_000_000 + slot,
            fee_sol: 0.000005,
            ok: true,
            signer: signer.into(),
            transfers: sol
                .iter()
                .map(|(f, t, a)| Transfer {
                    from: (*f).into(),
                    to: (*t).into(),
                    asset: "SOL".into(),
                    amount: *a,
                })
                .collect(),
            token_deltas,
        }
    }

    /// Dev creates and buys; two snipers in the creation slot share a funder;
    /// a third buyer got SOL from the dev; an honest buyer comes later.
    fn launch() -> LaunchData {
        let early = vec![
            tx(
                "c",
                100,
                "Dev",
                &[("Dev", 50_000_000.0)],
                &[("Dev", CURVE, 1.5)],
            ),
            tx(
                "b1",
                100,
                "Sniper1",
                &[("Sniper1", 40_000_000.0)],
                &[("Sniper1", CURVE, 1.2)],
            ),
            tx(
                "b2",
                100,
                "Sniper2",
                &[("Sniper2", 40_000_000.0)],
                &[("Sniper2", CURVE, 1.2)],
            ),
            tx(
                "b3",
                105,
                "Alt",
                &[("AltVault", 30_000_000.0)],
                &[("Alt", CURVE, 0.9)],
            ),
            tx(
                "b4",
                160,
                "Honest",
                &[("Honest", 10_000_000.0)],
                &[("Honest", CURVE, 0.3)],
            ),
            tx(
                "b5",
                170,
                "Sniper1",
                &[("Sniper1", 1_000_000.0)],
                &[("Sniper1", CURVE, 0.05)],
            ),
        ];
        let hist = |b: &str, from: &str, slot: i64| BuyerHistory {
            buyer: b.into(),
            complete: true,
            first_txs: vec![ParsedTx {
                signature: format!("fund-{b}"),
                slot,
                time: 1_700_000_000 + slot,
                fee_sol: 0.000005,
                ok: true,
                signer: from.into(),
                transfers: vec![Transfer {
                    from: from.into(),
                    to: b.into(),
                    asset: "SOL".into(),
                    amount: 2.0,
                }],
                token_deltas: vec![],
            }],
        };
        LaunchData {
            mint: MINT.into(),
            supply: 1_000_000_000.0,
            reached_genesis: true,
            early,
            pools: vec![CURVE.into()],
            histories: vec![
                hist("Sniper1", "Funder", 90),
                hist("Sniper2", "Funder", 91),
                hist("Alt", "Dev", 95),
                BuyerHistory {
                    buyer: "Honest".into(),
                    complete: false,
                    first_txs: vec![],
                },
            ],
        }
    }

    #[test]
    fn buys_use_signer_and_merge_repeat_buys() {
        let d = launch();
        let buys = find_buys(MINT, &d.early, &d.pools);
        let names: Vec<&str> = buys.iter().map(|b| b.buyer.as_str()).collect();
        assert_eq!(names, ["Dev", "Sniper1", "Sniper2", "Alt", "Honest"]);
        assert_eq!(buys[1].amount, 41_000_000.0); // two buys merged
        assert_eq!(buys[3].amount, 30_000_000.0); // routed to a vault, still counted
    }

    #[test]
    fn launch_signals_and_score() {
        let g = Mutex::new(Graph::open(":memory:").unwrap());
        let r = load(&g, &launch()).unwrap();
        let kinds: Vec<&str> = r["clusters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"shared_funder"), "{kinds:?}");
        assert!(kinds.contains(&"creator_linked"), "{kinds:?}");
        assert!(kinds.contains(&"launch_bundle"), "{kinds:?}");
        let by = |a: &str| {
            r["buyers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["address"] == a)
                .unwrap()
                .clone()
        };
        assert_eq!(by("Honest")["suspicious"], false);
        assert_eq!(by("Alt")["suspicious"], true);
        assert!(
            by("Sniper1")["flags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "shared funder")
        );
        // Dev 5% + snipers 4.1% + 4% + Alt 3% = 16.1% of supply held by linked wallets.
        assert!(
            (r["flagged_pct"].as_f64().unwrap() - 16.1).abs() < 0.01,
            "{}",
            r["flagged_pct"]
        );
        assert_eq!(r["risk"], "high");
        // Re-loading is idempotent.
        let r2 = load(&g, &launch()).unwrap();
        assert_eq!(r["flagged_pct"], r2["flagged_pct"]);
    }
}
