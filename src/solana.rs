//! Minimal Solana JSON-RPC client that turns transactions into wallet-to-wallet
//! transfers by diffing pre/post balances (SOL and SPL tokens).

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// SOL movements smaller than this are treated as rent/dust and ignored.
const MIN_SOL: f64 = 0.001;

pub struct Rpc {
    url: String,
    http: reqwest::Client,
    delay: Duration,
}

/// One value moving from one wallet to another inside a transaction.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Transfer {
    pub from: String,
    pub to: String,
    pub asset: String,
    pub amount: f64,
}

/// How much of one SPL token an owner gained (+) or lost (-) in a transaction.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TokenDelta {
    pub owner: String,
    pub mint: String,
    pub delta: f64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedTx {
    pub signature: String,
    pub slot: i64,
    pub time: i64,
    pub fee_sol: f64,
    pub ok: bool,
    pub signer: String,
    pub transfers: Vec<Transfer>,
    /// Raw per-owner token balance changes (by mint address).
    #[serde(default)]
    pub token_deltas: Vec<TokenDelta>,
}

impl Rpc {
    pub fn new(url: &str, delay_ms: u64) -> Self {
        Self {
            url: url.to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .user_agent("chaintrail/0.1")
                .build()
                .expect("http client"),
            delay: Duration::from_millis(delay_ms),
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut wait = Duration::from_millis(800);
        for attempt in 0..6 {
            tokio::time::sleep(self.delay).await;
            let resp = self.http.post(&self.url).json(&body).send().await;
            match resp {
                Ok(r) if r.status().as_u16() == 429 || r.status().is_server_error() => {
                    if attempt == 5 {
                        return Err(anyhow!("RPC {method}: HTTP {}", r.status()));
                    }
                }
                Ok(r) => {
                    let v: Value = r.json().await.context("RPC returned non-JSON")?;
                    if let Some(err) = v.get("error") {
                        // Rate limit errors sometimes come back as JSON-RPC errors.
                        let msg = err.to_string();
                        if msg.contains("429") || msg.to_lowercase().contains("rate") {
                            if attempt < 5 {
                                tokio::time::sleep(wait).await;
                                wait *= 2;
                                continue;
                            }
                        }
                        return Err(anyhow!("RPC {method} error: {msg}"));
                    }
                    return Ok(v["result"].clone());
                }
                Err(e) if attempt == 5 => return Err(e.into()),
                Err(_) => {}
            }
            tokio::time::sleep(wait).await;
            wait *= 2;
        }
        Err(anyhow!("RPC {method}: retries exhausted"))
    }

    /// Most recent successful transaction signatures for an address.
    pub async fn signatures(&self, address: &str, limit: usize) -> Result<Vec<String>> {
        let res = self
            .call(
                "getSignaturesForAddress",
                json!([address, {"limit": limit.min(1000)}]),
            )
            .await?;
        Ok(res
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|s| s["err"].is_null())
                    .filter_map(|s| s["signature"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// The oldest successful signatures for an address, oldest first, by paging
    /// backwards up to `max_pages` × 1000. Returns `(signatures, reached_genesis)`.
    pub async fn oldest_signatures(
        &self,
        address: &str,
        max_pages: usize,
    ) -> Result<(Vec<String>, bool)> {
        let mut all: Vec<(String, bool)> = Vec::new();
        let mut before: Option<String> = None;
        for _ in 0..max_pages {
            let mut cfg = json!({"limit": 1000});
            if let Some(b) = &before {
                cfg["before"] = json!(b);
            }
            let res = self
                .call("getSignaturesForAddress", json!([address, cfg]))
                .await?;
            let page = res.as_array().cloned().unwrap_or_default();
            for s in &page {
                if let Some(sig) = s["signature"].as_str() {
                    all.push((sig.to_string(), s["err"].is_null()));
                }
            }
            if page.len() < 1000 {
                all.reverse();
                return Ok((all.into_iter().filter(|s| s.1).map(|s| s.0).collect(), true));
            }
            before = all.last().map(|s| s.0.clone());
        }
        all.reverse();
        Ok((
            all.into_iter().filter(|s| s.1).map(|s| s.0).collect(),
            false,
        ))
    }

    /// The program that owns each address (`None` if the account does not exist).
    /// Wallets are owned by the System Program; pools and bonding curves are not.
    pub async fn account_owners(
        &self,
        addresses: &[String],
    ) -> Result<BTreeMap<String, Option<String>>> {
        let mut out = BTreeMap::new();
        for chunk in addresses.chunks(100) {
            let res = self
                .call(
                    "getMultipleAccounts",
                    json!([chunk, {"encoding": "base64", "dataSlice": {"offset": 0, "length": 0}}]),
                )
                .await?;
            for (addr, acc) in chunk
                .iter()
                .zip(res["value"].as_array().into_iter().flatten())
            {
                out.insert(addr.clone(), acc["owner"].as_str().map(String::from));
            }
        }
        Ok(out)
    }

    /// Total supply of an SPL token, in UI units.
    pub async fn token_supply(&self, mint: &str) -> Result<f64> {
        let res = self.call("getTokenSupply", json!([mint])).await?;
        res["value"]["uiAmountString"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow!("{mint} is not an SPL token mint"))
    }

    pub async fn transaction(&self, signature: &str) -> Result<Option<ParsedTx>> {
        let res = self
            .call(
                "getTransaction",
                json!([signature, {"encoding": "jsonParsed", "maxSupportedTransactionVersion": 1}]),
            )
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(Some(parse_transaction(signature, &res)))
    }
}

/// Turn a `getTransaction` (jsonParsed) result into transfers.
pub fn parse_transaction(signature: &str, tx: &Value) -> ParsedTx {
    let meta = &tx["meta"];
    let keys: Vec<String> = tx["transaction"]["message"]["accountKeys"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|k| {
                    k["pubkey"]
                        .as_str()
                        .or_else(|| k.as_str())
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    let fee = meta["fee"].as_i64().unwrap_or(0);
    let ok = meta["err"].is_null();

    // asset -> owner -> delta
    let mut deltas: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();

    // Token accounts hold rent in lamports; exclude them from SOL accounting.
    let mut token_account_idx = std::collections::BTreeSet::new();
    for side in ["preTokenBalances", "postTokenBalances"] {
        for b in meta[side].as_array().into_iter().flatten() {
            if let Some(i) = b["accountIndex"].as_u64() {
                token_account_idx.insert(i as usize);
            }
        }
    }

    if let (Some(pre), Some(post)) = (
        meta["preBalances"].as_array(),
        meta["postBalances"].as_array(),
    ) {
        for (i, key) in keys.iter().enumerate() {
            if token_account_idx.contains(&i) {
                continue;
            }
            let (Some(a), Some(b)) = (
                pre.get(i).and_then(Value::as_i64),
                post.get(i).and_then(Value::as_i64),
            ) else {
                continue;
            };
            let mut d = b - a;
            if i == 0 {
                d += fee; // the fee is not a transfer to anyone
            }
            let sol = d as f64 / 1e9;
            if sol.abs() >= MIN_SOL {
                *deltas
                    .entry("SOL".into())
                    .or_default()
                    .entry(key.clone())
                    .or_default() += sol;
            }
        }
    }

    // SPL tokens: amount per (owner, mint), post minus pre.
    let mut raw_tok: BTreeMap<(String, String), f64> = BTreeMap::new();
    let mut tok = |side: &str, sign: f64| {
        for b in meta[side].as_array().into_iter().flatten() {
            let (Some(owner), Some(mint)) = (b["owner"].as_str(), b["mint"].as_str()) else {
                continue;
            };
            let amt = b["uiTokenAmount"]["uiAmountString"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            *raw_tok
                .entry((owner.to_string(), mint.to_string()))
                .or_default() += sign * amt;
            *deltas
                .entry(asset_name(mint))
                .or_default()
                .entry(owner.to_string())
                .or_default() += sign * amt;
        }
    };
    tok("preTokenBalances", -1.0);
    tok("postTokenBalances", 1.0);

    let mut transfers = Vec::new();
    for (asset, owners) in deltas {
        let eps = if asset == "SOL" { MIN_SOL } else { 1e-9 };
        let mut senders: Vec<(String, f64)> = owners
            .iter()
            .filter(|(_, d)| **d < -eps)
            .map(|(k, d)| (k.clone(), -d))
            .collect();
        let mut receivers: Vec<(String, f64)> = owners
            .iter()
            .filter(|(_, d)| **d > eps)
            .map(|(k, d)| (k.clone(), *d))
            .collect();
        senders.sort_by(|a, b| b.1.total_cmp(&a.1));
        receivers.sort_by(|a, b| b.1.total_cmp(&a.1));
        // Greedy matching of outflows to inflows.
        let (mut i, mut j) = (0, 0);
        while i < senders.len() && j < receivers.len() {
            let amt = senders[i].1.min(receivers[j].1);
            if amt > eps && senders[i].0 != receivers[j].0 {
                transfers.push(Transfer {
                    from: senders[i].0.clone(),
                    to: receivers[j].0.clone(),
                    asset: asset.clone(),
                    amount: (amt * 1e6).round() / 1e6,
                });
            }
            senders[i].1 -= amt;
            receivers[j].1 -= amt;
            if senders[i].1 <= eps {
                i += 1;
            }
            if receivers[j].1 <= eps {
                j += 1;
            }
        }
    }

    ParsedTx {
        signature: signature.to_string(),
        slot: tx["slot"].as_i64().unwrap_or(0),
        time: tx["blockTime"].as_i64().unwrap_or(0),
        fee_sol: fee as f64 / 1e9,
        ok,
        signer: keys.first().cloned().unwrap_or_default(),
        transfers,
        token_deltas: raw_tok
            .into_iter()
            .filter(|(_, d)| d.abs() > 1e-9)
            .map(|((owner, mint), delta)| TokenDelta { owner, mint, delta })
            .collect(),
    }
}

/// Friendly names for well-known mints; others keep their address.
pub fn asset_name(mint: &str) -> String {
    match mint {
        "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v" => "USDC".into(),
        "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB" => "USDT".into(),
        "So11111111111111111111111111111111111111112" => "wSOL".into(),
        "JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN" => "JUP".into(),
        "DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263" => "BONK".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sol_transfer_is_detected_and_fee_excluded() {
        let tx = json!({
            "slot": 10, "blockTime": 1700000000,
            "meta": {"err": null, "fee": 5000,
                "preBalances": [2_000_000_000i64, 0, 1],
                "postBalances": [1_499_995_000i64, 500_000_000, 1],
                "preTokenBalances": [], "postTokenBalances": []},
            "transaction": {"message": {"accountKeys": [
                {"pubkey": "Alice"}, {"pubkey": "Bob"}, {"pubkey": "11111111111111111111111111111111"}]}}
        });
        let p = parse_transaction("sig", &tx);
        assert_eq!(p.transfers.len(), 1);
        let t = &p.transfers[0];
        assert_eq!(
            (t.from.as_str(), t.to.as_str(), t.asset.as_str()),
            ("Alice", "Bob", "SOL")
        );
        assert!((t.amount - 0.5).abs() < 1e-9);
    }

    #[test]
    fn token_transfer_uses_owners_not_token_accounts() {
        let usdc = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let tx = json!({
            "slot": 11, "blockTime": 1700000001,
            "meta": {"err": null, "fee": 5000,
                "preBalances": [1_000_000_000i64, 2_039_280, 2_039_280],
                "postBalances": [999_995_000i64, 2_039_280, 2_039_280],
                "preTokenBalances": [
                    {"accountIndex": 1, "mint": usdc, "owner": "Alice", "uiTokenAmount": {"uiAmountString": "100"}},
                    {"accountIndex": 2, "mint": usdc, "owner": "Bob", "uiTokenAmount": {"uiAmountString": "0"}}],
                "postTokenBalances": [
                    {"accountIndex": 1, "mint": usdc, "owner": "Alice", "uiTokenAmount": {"uiAmountString": "75"}},
                    {"accountIndex": 2, "mint": usdc, "owner": "Bob", "uiTokenAmount": {"uiAmountString": "25"}}]},
            "transaction": {"message": {"accountKeys": [
                {"pubkey": "Alice"}, {"pubkey": "AliceUSDC"}, {"pubkey": "BobUSDC"}]}}
        });
        let p = parse_transaction("sig2", &tx);
        assert_eq!(p.transfers.len(), 1);
        let t = &p.transfers[0];
        assert_eq!(
            (t.from.as_str(), t.to.as_str(), t.asset.as_str()),
            ("Alice", "Bob", "USDC")
        );
        assert!((t.amount - 25.0).abs() < 1e-9);
    }
}
