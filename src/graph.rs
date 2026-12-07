//! The fund-flow graph, stored in an embedded Relate database.
//!
//! Model:
//!   (:Wallet {address, ingested})
//!   (:Tx {signature, slot, time, fee, ok})
//!   (:Wallet)-[:SIGNED]->(:Tx)
//!   (:Wallet)-[:TRANSFER {signature, asset, amount, time}]->(:Wallet)

use anyhow::{Result, anyhow};
use relate::{Connection, Database};
use serde_json::{Map, Value, json};

use crate::solana::ParsedTx;

pub type Row = Map<String, Value>;

pub struct Graph {
    _db: Database,
    conn: Connection,
}

impl Graph {
    pub fn open(path: &str) -> Result<Self> {
        let db = Database::open(path)?;
        let conn = db.connect()?;
        let mut g = Self { _db: db, conn };
        g.init_schema();
        Ok(g)
    }

    fn init_schema(&mut self) {
        // Indexes make MERGE lookups fast; ignore "already exists" on reopen.
        for q in [
            "CREATE INDEX wallet_address IF NOT EXISTS FOR (w:Wallet) ON (w.address)",
            "CREATE INDEX tx_signature IF NOT EXISTS FOR (t:Tx) ON (t.signature)",
        ] {
            let _ = self.run(q, json!({}));
        }
    }

    /// Run one Cypher statement with JSON parameters and return its rows.
    pub fn run(&mut self, cypher: &str, params: Value) -> Result<Vec<Row>> {
        let env = self.raw(cypher, params);
        if let Some(err) = env.get("error").and_then(Value::as_str) {
            return Err(anyhow!("{err}"));
        }
        Ok(env
            .get("rows")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|r| r.as_object().cloned()).collect())
            .unwrap_or_default())
    }

    /// The full Relate wire envelope (used by the Cypher console).
    pub fn raw(&mut self, cypher: &str, params: Value) -> Value {
        let p = params.to_string();
        relate::execute_wire(&mut self.conn, cypher, Some(&p))
    }

    pub fn has_tx(&mut self, signature: &str) -> Result<bool> {
        let rows = self.run(
            "MATCH (t:Tx {signature: $s}) RETURN count(t) AS n",
            json!({"s": signature}),
        )?;
        Ok(rows.first().and_then(|r| r["n"].as_i64()).unwrap_or(0) > 0)
    }

    pub fn add_tx(&mut self, tx: &ParsedTx) -> Result<()> {
        self.run(
            "MERGE (s:Wallet {address: $signer})
             MERGE (t:Tx {signature: $sig})
             SET t.slot = $slot, t.time = $time, t.fee = $fee, t.ok = $ok
             MERGE (s)-[:SIGNED]->(t)",
            json!({"signer": tx.signer, "sig": tx.signature, "slot": tx.slot,
                   "time": tx.time, "fee": tx.fee_sol, "ok": tx.ok}),
        )?;
        if tx.transfers.is_empty() {
            return Ok(());
        }
        let rows: Vec<Value> = tx
            .transfers
            .iter()
            .map(|t| json!({"from": t.from, "to": t.to, "asset": t.asset, "amount": t.amount}))
            .collect();
        self.run(
            "UNWIND $rows AS r
             MERGE (a:Wallet {address: r.from})
             MERGE (b:Wallet {address: r.to})
             MERGE (a)-[x:TRANSFER {signature: $sig, asset: r.asset}]->(b)
             SET x.amount = r.amount, x.time = $time",
            json!({"rows": rows, "sig": tx.signature, "time": tx.time}),
        )?;
        Ok(())
    }

    pub fn mark_ingested(&mut self, address: &str) -> Result<()> {
        self.run(
            "MERGE (w:Wallet {address: $a}) SET w.ingested = true",
            json!({"a": address}),
        )?;
        Ok(())
    }

    /// Counterparties of a wallet, busiest first (used to expand hops).
    pub fn top_counterparties(&mut self, address: &str, n: usize) -> Result<Vec<String>> {
        let rows = self.run(
            "MATCH (w:Wallet {address: $a})-[t:TRANSFER]-(o:Wallet)
             WHERE o.address <> $a AND coalesce(o.ingested, false) = false
             RETURN o.address AS address, count(t) AS n
             ORDER BY n DESC LIMIT $lim",
            json!({"a": address, "lim": n as i64}),
        )?;
        Ok(rows.iter().filter_map(|r| r["address"].as_str().map(String::from)).collect())
    }

    /// Whole graph, with parallel transfers collapsed per (from, to, asset).
    pub fn snapshot(&mut self) -> Result<Value> {
        let nodes = self.run(
            "MATCH (w:Wallet)
             OPTIONAL MATCH (w)-[t:TRANSFER]-()
             WITH w, count(t) AS degree
             WHERE degree > 0
             RETURN w.address AS address, coalesce(w.ingested, false) AS ingested, degree",
            json!({}),
        )?;
        let edges = self.run(
            "MATCH (a:Wallet)-[t:TRANSFER]->(b:Wallet)
             RETURN a.address AS from, b.address AS to, t.asset AS asset,
                    round(sum(t.amount), 6) AS amount, count(t) AS count",
            json!({}),
        )?;
        Ok(json!({"nodes": nodes, "edges": edges}))
    }

    pub fn insights(&mut self, address: &str) -> Result<Value> {
        let flows = self.run(
            "MATCH (w:Wallet {address: $a})-[t:TRANSFER]-(o:Wallet)
             WITH t.asset AS asset,
                  CASE WHEN startNode(t) = w THEN t.amount ELSE 0.0 END AS out_amt,
                  CASE WHEN endNode(t) = w THEN t.amount ELSE 0.0 END AS in_amt
             RETURN asset, round(sum(in_amt), 6) AS inflow, round(sum(out_amt), 6) AS outflow
             ORDER BY inflow + outflow DESC",
            json!({"a": address}),
        )?;
        let counterparties = self.run(
            "MATCH (w:Wallet {address: $a})-[t:TRANSFER]-(o:Wallet)
             WITH o, t.asset AS asset,
                  CASE WHEN startNode(t) = w THEN t.amount ELSE 0.0 END AS sent,
                  CASE WHEN endNode(t) = w THEN t.amount ELSE 0.0 END AS received
             RETURN o.address AS address, asset, round(sum(sent), 6) AS sent,
                    round(sum(received), 6) AS received, count(*) AS transfers
             ORDER BY transfers DESC LIMIT 12",
            json!({"a": address}),
        )?;
        Ok(json!({"address": address, "flows": flows, "counterparties": counterparties}))
    }

    /// Shortest money trail. Tries the direction money moved first, then any direction.
    pub fn trail(&mut self, from: &str, to: &str) -> Result<Value> {
        for (directed, q) in [
            (true, "MATCH p = SHORTEST 1 (a:Wallet {address: $from})-[:TRANSFER]->{1,6}(b:Wallet {address: $to})
                    RETURN [n IN nodes(p) | n.address] AS path,
                           [r IN relationships(p) | {from: startNode(r).address, to: endNode(r).address, asset: r.asset, amount: r.amount}] AS steps"),
            (false, "MATCH p = SHORTEST 1 (a:Wallet {address: $from})-[:TRANSFER]-{1,6}(b:Wallet {address: $to})
                    RETURN [n IN nodes(p) | n.address] AS path,
                           [r IN relationships(p) | {from: startNode(r).address, to: endNode(r).address, asset: r.asset, amount: r.amount}] AS steps"),
        ] {
            let rows = self.run(q, json!({"from": from, "to": to}))?;
            if let Some(r) = rows.into_iter().next() {
                return Ok(json!({"directed": directed, "path": r["path"], "steps": r["steps"]}));
            }
        }
        Ok(json!({"directed": false, "path": [], "steps": []}))
    }

    pub fn patterns(&mut self, kind: &str) -> Result<Value> {
        let (title, rows) = match kind {
            "cycles" => (
                "Round-trips: money that leaves a wallet and comes back to it (2–4 hops)",
                self.run(
                    "MATCH p = (a:Wallet)-[:TRANSFER]->{2,4}(a)
                     WITH a, p ORDER BY length(p) LIMIT 25
                     RETURN 'Round-trip through ' + toString(length(p)) + ' hops' AS label,
                            [n IN nodes(p) | n.address] AS wallets,
                            [r IN relationships(p) | [startNode(r).address, endNode(r).address]] AS edges
                     LIMIT 8",
                    json!({}),
                )?,
            ),
            "fan_out" => (
                "Fan-out: one wallet paying many distinct wallets (airdrops, payouts, sybil funding)",
                self.fan("out")?,
            ),
            "fan_in" => ("Fan-in: many wallets paying into one (collectors, exchange deposit addresses)", self.fan("in")?),
            "shared_funders" => (
                "Shared funders: wallets whose SOL came from the same source — a common sign of one operator behind many wallets",
                self.run(
                    "MATCH (src:Wallet)-[t:TRANSFER {asset: 'SOL'}]->(w:Wallet)
                     WITH src, collect(DISTINCT w.address) AS funded
                     WHERE size(funded) >= 3
                     RETURN 'Funder of ' + toString(size(funded)) + ' wallets' AS label,
                            [src.address] + funded AS wallets,
                            [f IN funded | [src.address, f]] AS edges
                     ORDER BY size(funded) DESC LIMIT 6",
                    json!({}),
                )?,
            ),
            other => return Err(anyhow!("unknown pattern '{other}'")),
        };
        Ok(json!({"title": title, "items": rows}))
    }

    fn fan(&mut self, dir: &str) -> Result<Vec<Row>> {
        let q = if dir == "out" {
            "MATCH (a:Wallet)-[:TRANSFER]->(b:Wallet)
             WITH a AS hub, collect(DISTINCT b.address) AS others
             WHERE size(others) >= 4
             RETURN 'Pays ' + toString(size(others)) + ' wallets' AS label,
                    [hub.address] + others AS wallets,
                    [o IN others | [hub.address, o]] AS edges
             ORDER BY size(others) DESC LIMIT 6"
        } else {
            "MATCH (b:Wallet)-[:TRANSFER]->(a:Wallet)
             WITH a AS hub, collect(DISTINCT b.address) AS others
             WHERE size(others) >= 4
             RETURN 'Receives from ' + toString(size(others)) + ' wallets' AS label,
                    [hub.address] + others AS wallets,
                    [o IN others | [o, hub.address]] AS edges
             ORDER BY size(others) DESC LIMIT 6"
        };
        self.run(q, json!({}))
    }

    pub fn stats(&mut self) -> Result<Value> {
        let rows = self.run(
            "OPTIONAL MATCH (w:Wallet) WITH count(w) AS wallets
             OPTIONAL MATCH (t:Tx) WITH wallets, count(t) AS txs
             OPTIONAL MATCH ()-[r:TRANSFER]->()
             RETURN wallets, txs, count(r) AS transfers",
            json!({}),
        )?;
        Ok(rows.into_iter().next().map(Value::Object).unwrap_or(json!({})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solana::{ParsedTx, Transfer};

    fn tx(sig: &str, transfers: &[(&str, &str, &str, f64)]) -> ParsedTx {
        ParsedTx {
            signature: sig.into(),
            slot: 1,
            time: 1_700_000_000,
            fee_sol: 0.000005,
            ok: true,
            signer: transfers[0].0.into(),
            transfers: transfers
                .iter()
                .map(|(f, t, a, n)| Transfer { from: (*f).into(), to: (*t).into(), asset: (*a).into(), amount: *n })
                .collect(),
        }
    }

    fn sample() -> Graph {
        let mut g = Graph::open(":memory:").unwrap();
        // A -> B -> C -> A round trip
        g.add_tx(&tx("s1", &[("A", "B", "SOL", 1.0)])).unwrap();
        g.add_tx(&tx("s2", &[("B", "C", "SOL", 0.9)])).unwrap();
        g.add_tx(&tx("s3", &[("C", "A", "USDC", 50.0)])).unwrap();
        // F funds four wallets with SOL (shared funder / fan-out)
        for (i, w) in ["W1", "W2", "W3", "W4"].iter().enumerate() {
            g.add_tx(&tx(&format!("f{i}"), &[("F", w, "SOL", 0.05)])).unwrap();
            // and each pays into collector H (fan-in)
            g.add_tx(&tx(&format!("h{i}"), &[(w, "H", "USDC", 10.0)])).unwrap();
        }
        g.mark_ingested("A").unwrap();
        g
    }

    #[test]
    fn snapshot_and_stats() {
        let mut g = sample();
        let s = g.stats().unwrap();
        assert_eq!(s["transfers"], 11);
        let snap = g.snapshot().unwrap();
        assert_eq!(snap["nodes"].as_array().unwrap().len(), 9);
        assert_eq!(g.has_tx("s1").unwrap(), true);
        // re-adding is idempotent
        g.add_tx(&tx("s1", &[("A", "B", "SOL", 1.0)])).unwrap();
        assert_eq!(g.stats().unwrap()["transfers"], 11);
    }

    #[test]
    fn trail_directed_and_undirected() {
        let mut g = sample();
        let t = g.trail("A", "C").unwrap();
        assert_eq!(t["directed"], true);
        assert_eq!(t["path"], json!(["A", "B", "C"]));
        let u = g.trail("W1", "W2").unwrap();
        assert_eq!(u["directed"], false);
        assert_eq!(u["path"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn patterns_find_the_planted_shapes() {
        let mut g = sample();
        let c = g.patterns("cycles").unwrap();
        assert!(!c["items"].as_array().unwrap().is_empty(), "{c}");
        let fo = g.patterns("fan_out").unwrap();
        assert_eq!(fo["items"][0]["wallets"][0], "F", "{fo}");
        let fi = g.patterns("fan_in").unwrap();
        assert_eq!(fi["items"][0]["wallets"][0], "H", "{fi}");
        let sf = g.patterns("shared_funders").unwrap();
        assert_eq!(sf["items"][0]["wallets"][0], "F", "{sf}");
    }

    #[test]
    fn insights_split_in_and_out() {
        let mut g = sample();
        let i = g.insights("B").unwrap();
        let sol = i["flows"].as_array().unwrap().iter().find(|f| f["asset"] == "SOL").unwrap().clone();
        assert_eq!(sol["inflow"], 1.0);
        assert_eq!(sol["outflow"], 0.9);
        assert_eq!(g.top_counterparties("A", 5).unwrap().len(), 2);
    }
}
