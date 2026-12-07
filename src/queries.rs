//! Every read query ChainTrail runs, in one place. The native app uses these
//! constants directly, and `chaintrail export` writes them to `docs/queries.json`
//! so the browser build runs the exact same Cypher on Relate WASM.

pub const SNAPSHOT_NODES: &str = "MATCH (w:Wallet)
             OPTIONAL MATCH (w)-[t:TRANSFER]-()
             WITH w, count(t) AS degree
             WHERE degree > 0
             RETURN w.address AS address, coalesce(w.ingested, false) AS ingested, degree";

pub const SNAPSHOT_EDGES: &str = "MATCH (a:Wallet)-[t:TRANSFER]->(b:Wallet)
             RETURN a.address AS from, b.address AS to, t.asset AS asset,
                    round(sum(t.amount), 6) AS amount, count(t) AS count";

pub const INSIGHT_FLOWS: &str = "MATCH (w:Wallet {address: $a})-[t:TRANSFER]-(o:Wallet)
             WITH t.asset AS asset,
                  CASE WHEN startNode(t) = w THEN t.amount ELSE 0.0 END AS out_amt,
                  CASE WHEN endNode(t) = w THEN t.amount ELSE 0.0 END AS in_amt
             RETURN asset, round(sum(in_amt), 6) AS inflow, round(sum(out_amt), 6) AS outflow
             ORDER BY inflow + outflow DESC";

pub const INSIGHT_COUNTERPARTIES: &str = "MATCH (w:Wallet {address: $a})-[t:TRANSFER]-(o:Wallet)
             WITH o, t.asset AS asset,
                  CASE WHEN startNode(t) = w THEN t.amount ELSE 0.0 END AS sent,
                  CASE WHEN endNode(t) = w THEN t.amount ELSE 0.0 END AS received
             RETURN o.address AS address, asset, round(sum(sent), 6) AS sent,
                    round(sum(received), 6) AS received, count(*) AS transfers
             ORDER BY transfers DESC LIMIT 12";

pub const TRAIL_DIRECTED: &str = "MATCH p = SHORTEST 1 (a:Wallet {address: $from})-[:TRANSFER]->{1,6}(b:Wallet {address: $to})
                    RETURN [n IN nodes(p) | n.address] AS path,
                           [r IN relationships(p) | {from: startNode(r).address, to: endNode(r).address, asset: r.asset, amount: r.amount}] AS steps";

pub const TRAIL_ANY: &str = "MATCH p = SHORTEST 1 (a:Wallet {address: $from})-[:TRANSFER]-{1,6}(b:Wallet {address: $to})
                    RETURN [n IN nodes(p) | n.address] AS path,
                           [r IN relationships(p) | {from: startNode(r).address, to: endNode(r).address, asset: r.asset, amount: r.amount}] AS steps";

pub const PATTERN_CYCLES: &str = "MATCH p = (a:Wallet)((x:Wallet)-[:TRANSFER]->(y:Wallet) WHERE coalesce(y.pool, false) = false){2,4}(a)
                     WHERE coalesce(a.pool, false) = false
                     WITH a, p ORDER BY length(p) LIMIT 25
                     RETURN 'Round-trip through ' + toString(length(p)) + ' hops' AS label,
                            [n IN nodes(p) | n.address] AS wallets,
                            [r IN relationships(p) | [startNode(r).address, endNode(r).address]] AS edges
                     LIMIT 8";

pub const PATTERN_SHARED_FUNDERS: &str =
    "MATCH (src:Wallet)-[t:TRANSFER {asset: 'SOL'}]->(w:Wallet)
                     WITH src, collect(DISTINCT w.address) AS funded
                     WHERE size(funded) >= 3
                     RETURN 'Funder of ' + toString(size(funded)) + ' wallets' AS label,
                            [src.address] + funded AS wallets,
                            [f IN funded | [src.address, f]] AS edges
                     ORDER BY size(funded) DESC LIMIT 6";

pub const PATTERN_FAN_OUT: &str = "MATCH (a:Wallet)-[:TRANSFER]->(b:Wallet)
             WITH a AS hub, collect(DISTINCT b.address) AS others
             WHERE size(others) >= 4
             RETURN 'Pays ' + toString(size(others)) + ' wallets' AS label,
                    [hub.address] + others AS wallets,
                    [o IN others | [hub.address, o]] AS edges
             ORDER BY size(others) DESC LIMIT 6";

pub const PATTERN_FAN_IN: &str = "MATCH (b:Wallet)-[:TRANSFER]->(a:Wallet)
             WITH a AS hub, collect(DISTINCT b.address) AS others
             WHERE size(others) >= 4
             RETURN 'Receives from ' + toString(size(others)) + ' wallets' AS label,
                    [hub.address] + others AS wallets,
                    [o IN others | [o, hub.address]] AS edges
             ORDER BY size(others) DESC LIMIT 6";

pub const LAUNCH_SHARED_FUNDERS: &str = "
MATCH (t:Token {mint: $mint})<-[:BOUGHT]-(b:Wallet)<-[x:TRANSFER]-(f:Wallet)
WHERE x.asset = 'SOL' AND coalesce(f.pool, false) = false AND f <> b
WITH f, collect(DISTINCT b.address) AS buyers
WHERE size(buyers) >= 2
RETURN f.address AS funder, buyers
ORDER BY size(buyers) DESC";

pub const LAUNCH_CREATOR_LINKED: &str = "
MATCH (c:Wallet)-[:CREATED]->(t:Token {mint: $mint})
MATCH p = (c)-[:TRANSFER]->{1,2}(b:Wallet)-[:BOUGHT]->(t)
WHERE b <> c AND none(n IN nodes(p) WHERE coalesce(n.pool, false))
RETURN DISTINCT b.address AS buyer";

pub const LAUNCH_CREATION_SLOT: &str = "
MATCH (t:Token {mint: $mint})<-[b:BOUGHT]-(w:Wallet)
WHERE b.slot = t.created_slot AND w.address <> t.creator
RETURN w.address AS buyer";

pub const LAUNCH_BUYER_LINKS: &str = "
MATCH (a:Wallet)-[:BOUGHT]->(t:Token {mint: $mint})<-[:BOUGHT]-(b:Wallet)
MATCH (a)-[x:TRANSFER]->(b)
WHERE a <> b
RETURN DISTINCT a.address AS from, b.address AS to";

pub const LAUNCH_TOKEN: &str =
    "MATCH (t:Token {mint: $mint}) RETURN t.supply AS supply, t.creator AS creator,
                t.created_slot AS slot, t.created_time AS time, t.complete AS complete";

pub const LAUNCH_BUYERS: &str = "MATCH (w:Wallet)-[b:BOUGHT]->(t:Token {mint: $mint})
         RETURN w.address AS address, b.rank AS rank, b.slot AS slot, b.amount AS amount,
                b.pct AS pct, coalesce(w.fresh, false) AS fresh, coalesce(w.traced, false) AS traced
         ORDER BY b.rank";

pub const LAUNCH_FUNDING_EDGES: &str =
    "MATCH (t:Token {mint: $mint})<-[:BOUGHT]-(b:Wallet)<-[x:TRANSFER]-(f:Wallet)
         WHERE x.asset = 'SOL' AND coalesce(f.pool, false) = false AND f <> b
         RETURN DISTINCT f.address AS funder, b.address AS buyer";

pub const LAUNCH_LIST: &str = "MATCH (t:Token) OPTIONAL MATCH (w:Wallet)-[:BOUGHT]->(t)
         RETURN t.mint AS mint, t.created_time AS created, count(w) AS buyers ORDER BY created DESC";

/// Name → Cypher, for the browser build.
pub fn all() -> Vec<(&'static str, &'static str)> {
    vec![
        ("SNAPSHOT_NODES", SNAPSHOT_NODES),
        ("SNAPSHOT_EDGES", SNAPSHOT_EDGES),
        ("INSIGHT_FLOWS", INSIGHT_FLOWS),
        ("INSIGHT_COUNTERPARTIES", INSIGHT_COUNTERPARTIES),
        ("TRAIL_DIRECTED", TRAIL_DIRECTED),
        ("TRAIL_ANY", TRAIL_ANY),
        ("PATTERN_CYCLES", PATTERN_CYCLES),
        ("PATTERN_SHARED_FUNDERS", PATTERN_SHARED_FUNDERS),
        ("PATTERN_FAN_OUT", PATTERN_FAN_OUT),
        ("PATTERN_FAN_IN", PATTERN_FAN_IN),
        ("LAUNCH_SHARED_FUNDERS", LAUNCH_SHARED_FUNDERS),
        ("LAUNCH_CREATOR_LINKED", LAUNCH_CREATOR_LINKED),
        ("LAUNCH_CREATION_SLOT", LAUNCH_CREATION_SLOT),
        ("LAUNCH_BUYER_LINKS", LAUNCH_BUYER_LINKS),
        ("LAUNCH_TOKEN", LAUNCH_TOKEN),
        ("LAUNCH_BUYERS", LAUNCH_BUYERS),
        ("LAUNCH_FUNDING_EDGES", LAUNCH_FUNDING_EDGES),
        ("LAUNCH_LIST", LAUNCH_LIST),
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_shared_query_is_read_only_and_runs() {
        let mut g = crate::graph::Graph::open(":memory:").unwrap();
        let p = serde_json::json!({"a": "x", "from": "x", "to": "y", "mint": "m"});
        for (name, q) in super::all() {
            assert!(
                q.trim_start().starts_with("MATCH") || q.trim_start().starts_with("OPTIONAL"),
                "{name}"
            );
            assert_eq!(
                crate::web::write_keyword(q),
                None,
                "{name} must be read-only"
            );
            g.run(q, p.clone())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}
