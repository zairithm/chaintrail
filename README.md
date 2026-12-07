# ⛓ ChainTrail — follow the money on Solana

**ChainTrail turns a Solana wallet's history into a fund-flow graph you can explore, trace and question — powered by [Relate](https://relatedb.ai), Neo4j's embedded graph database.** It is one Rust binary with no database server to run.

![A shortest money trail highlighted across a real mainnet graph](docs/screenshots/2-trail.jpg)

Paste a wallet address. ChainTrail pulls the wallet's recent transactions, works out who actually paid whom (SOL and SPL tokens), and then expands to the wallet's busiest counterparties. Everything lands in a Relate graph stored as a single `chaintrail.rl` file. From there you can:

- **See the money move.** An interactive graph shows every wallet, with arrows sized by how often funds flowed.
- **Find the trail.** Find the shortest path money took from wallet A to wallet B, in up to 6 hops, using Cypher `SHORTEST` path search.
- **Spot patterns** that investigators look for:
  - 🔁 **Round-trips:** funds that leave a wallet and come back (`(a)-[:TRANSFER]->{2,4}(a)`).
  - 📤 **Fan-out:** one wallet paying many wallets (airdrops, payouts, sybil funding).
  - 📥 **Fan-in:** many wallets paying into one (collectors, deposit addresses).
  - 🧬 **Shared funders:** wallets whose SOL came from the same source, a classic sign of one operator behind many accounts.
- **Ask anything in Cypher.** A read-only console runs queries straight against the embedded engine.
- **Let an AI agent investigate.** The same `.rl` store can be served over MCP by `relate serve`, so Claude or any MCP client can query the graph on its own.

> Built for the [Relate by Neo4j Hackathon](https://relate.devpost.com/), "Context, Connected": connected data helps people find the relationships that matter. On-chain money is a graph by nature, and Relate makes it a local, single-file graph.

---

## Why a graph, and why Relate?

"Did these 20 wallets get their SOL from the same place?" and "How did money get from A to B?" are relationship questions. They are painful in SQL and one line in Cypher:

```cypher
// The shortest money trail between two wallets
MATCH p = SHORTEST 1 (a:Wallet {address: $from})-[:TRANSFER]->{1,6}(b:Wallet {address: $to})
RETURN [n IN nodes(p) | n.address] AS path
```

Relate runs that query **in process**. There is no Neo4j server, no Docker and no signup. The whole investigation is one file you can copy, share, or open later with the `relate` CLI. ChainTrail uses Relate in three ways:

| Relate surface | How ChainTrail uses it |
| --- | --- |
| **Rust crate (embedded)** | `relate::Database::open("chaintrail.rl")`. Every ingest, trail search, pattern and insight is Cypher running inside the app process. |
| **Single-file store (`.rl`)** | One investigation is one file, durable through Relate's WAL and checkpoints. |
| **MCP / Bolt / HTTP server** | `relate serve` exposes the same file to AI agents over MCP, or to Neo4j Browser over Bolt. |

## Graph model

```
(:Wallet {address, ingested})
(:Tx {signature, slot, time, fee, ok})
(:Wallet)-[:SIGNED]->(:Tx)
(:Wallet)-[:TRANSFER {signature, asset, amount, time}]->(:Wallet)
```

### How transfers are derived

ChainTrail does not trust instruction decoding alone. Swaps, CPIs and program-owned accounts make that unreliable. Instead, each transaction is diffed:

1. **SOL:** `postBalances − preBalances` per account. The fee is added back to the fee payer, token accounts' rent lamports are ignored, and changes under 0.001 SOL are dropped as dust.
2. **SPL tokens:** `postTokenBalances − preTokenBalances`, grouped by **owner wallet** rather than by token account, so USDC moves from wallet to wallet as you would expect.
3. **Matching:** per asset, wallets that lost value are matched greedily to wallets that gained it. Each match becomes one `TRANSFER` relationship.

The two unit tests in `src/solana.rs` pin this behaviour down.

## Quick start

**Requirements:** Rust 1.99+ (`rustup update stable`) and an internet connection to a Solana RPC.

```bash
git clone https://github.com/zairithm/chaintrail
cd chaintrail
cargo run --release -- serve
# open http://127.0.0.1:3000
```

Paste a wallet address into **Investigate a wallet** and click **Pull history into the graph**. With the default 2 hops × 25 transactions, the public RPC takes a minute or two.

### Offline demo (no RPC needed)

A real mainnet sample is checked in at `data/demo.json`:

```bash
cargo run --release -- --db demo.rl demo
cargo run --release -- --db demo.rl serve
```

### CLI

```bash
# Pull a wallet and its 5 busiest counterparties' histories, 2 hops deep
chaintrail ingest <WALLET> --depth 2 --limit 25 --fanout 5

# Save what was fetched (to replay later with `chaintrail demo --file ...`)
chaintrail ingest <WALLET> --save data/my-case.json

# One-off Cypher
chaintrail query "MATCH (w:Wallet) RETURN count(w) AS wallets"
```

Global options: `--db <path>` (default `chaintrail.rl`, or `:memory:`), `--rpc <url>` (or `SOLANA_RPC_URL`), and `--rpc-delay-ms`. The public endpoint `api.mainnet-beta.solana.com` is rate-limited, so for bigger investigations use your own RPC URL (Helius, Triton, QuickNode and similar providers all work).

### Let an AI agent investigate (MCP)

Stop the ChainTrail server first: Relate allows one writer per store. Then serve the investigation file over MCP:

```bash
relate serve --database ./chaintrail.rl --mcp 7475
```

Point Claude, or any MCP client, at it and ask questions like *"Which wallets funded more than three others with SOL, and do any of them connect back to the seed?"* The agent writes the Cypher itself. You can also run `relate skill install` to teach your coding agent Relate's Cypher dialect.

## API

| Method | Path | Returns |
| --- | --- | --- |
| `GET` | `/api/graph` | Every wallet and collapsed money flow, for the graph view |
| `POST` | `/api/ingest` `{address, depth, limit}` | Ingest stats |
| `GET` | `/api/insights?address=` | Inflow and outflow per asset, plus top counterparties |
| `GET` | `/api/trail?from=&to=` | The shortest trail (directed first, then undirected) |
| `GET` | `/api/patterns?kind=cycles\|fan_out\|fan_in\|shared_funders` | Pattern hits, with the wallets and edges to highlight |
| `POST` | `/api/cypher` `{query}` | Read-only Cypher console |

## Project layout

```
src/solana.rs   RPC client + balance-diff transfer extraction (with tests)
src/graph.rs    Relate store: schema, writes, trail/pattern/insight Cypher
src/ingest.rs   Breadth-first wallet expansion
src/web.rs      Axum API
static/         Single-page UI (Cytoscape.js)
data/demo.json  Offline mainnet sample
```

## Limitations and honesty notes

- ChainTrail shows **flows of value between addresses**. A transfer edge does not prove who controls a wallet, and patterns such as shared funders are leads, not verdicts.
- Balance diffing attributes multi-party transactions (swaps, batch payouts) by greedy matching. The totals are exact, but which sender is paired with which receiver is an approximation when there are several on each side.
- Only the most recent `--limit` transactions per wallet are fetched. Deep history needs a paid RPC.

## Built during the hackathon

All code in this repository was written from 7 Dec 2026 for the Relate by Neo4j Hackathon. AI assistance: Claude (Anthropic) was used as a coding assistant for scaffolding, Cypher and documentation. Design decisions, testing and review were done by the author.

## License

MIT
