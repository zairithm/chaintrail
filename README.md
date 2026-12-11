# ⛓ ChainTrail: who really bought that token?

**ChainTrail is fund-flow forensics for Solana, built on [Relate](https://relatedb.ai), Neo4j's embedded graph database.** Paste a newly launched pump.fun token and ChainTrail checks whether its first buyers are secretly connected:
- funded by the same wallet,
- funded by the token's creator,
- bundled into the creation block,
- passing money between each other.

It reports how much of the supply those linked wallets grabbed at launch. That is the classic setup for a rug pull. You can also explore any wallet's money flows, trace trails between wallets, and ask questions in plain English.

> **Judges: start here (2 minutes, nothing to install)**
> 1. Open the [high-risk launch](https://zairithm.github.io/chaintrail/#token=C5s6vFDC1xYb43ggLXeDa2X9fwoqxDKHuTZ85RTVpump). Relate is running in your tab as WebAssembly.
> 2. Click a red finding in the report, such as *"2 buyers funded by the same wallet"*, to highlight those wallets in the graph. Open **"The graph query behind this"** to see the exact Cypher that found it, or run it yourself in the console.
> 3. Click **Back to the full graph**, then **Round-trips** under *Spot patterns*: money that leaves a wallet and comes back, found with a quantified path pattern.
>
> To run it locally with live scanning and the AI agent, see [Setup and run](#setup-and-run-about-1-minute) (prebuilt binaries, or `cargo build`). To hand the same graph to any AI agent over MCP, see [the MCP section](#hand-the-graph-to-any-ai-agent-mcp).

### ▶ Try it in 10 seconds, no install

**Live demo: https://zairithm.github.io/chaintrail/**

This is the full UI with Relate compiled to WebAssembly, running *inside your browser tab* on a real mainnet case. Click a scanned token under **1 · Check a token launch**, or jump straight to a result:

- [High-risk launch, 26% in linked wallets](https://zairithm.github.io/chaintrail/#token=C5s6vFDC1xYb43ggLXeDa2X9fwoqxDKHuTZ85RTVpump)
- [Creation-block bundle, one wallet took 13%](https://zairithm.github.io/chaintrail/#token=4vbm2cfSZnFbfygMvFnTDouVBzCeTK58Tvb5QPKjpump)
- [Clean launch, for contrast](https://zairithm.github.io/chaintrail/#token=6pgb9KZQwzfrhZhViJW7a29YuRx6hHqNXavNQwympump)
- [Round-trip detection (quantified path)](https://zairithm.github.io/chaintrail/#pattern=cycles)

![Launch analysis: 26% of the supply was bought by linked wallets](docs/screenshots/launch-1-high-risk.jpg)

| Token (real, Dec 2026) | Verdict | What the graph showed |
| --- | --- | --- |
| `C5s6…pump` | 🔴 **High**, 26% of supply in linked wallets | Two buyers funded by one wallet, two in the creation block, and buyers sending SOL to each other |
| `4vbm…pump` | 🔴 **High**, 28% | Five buyers inside the creation block, one of them taking 13% of the supply |
| `6pgb…pump` | 🟢 **Low**, 0.1% | No links between the early buyers |

| Creation-block bundle (`4vbm…pump`) | Round-trips found by a quantified path |
| --- | --- |
| ![Five buyers in the creation block](docs/screenshots/launch-2-bundle.jpg) | ![Round-trip money flows](docs/screenshots/6-round-trips.jpg) |

---

## Use case

**The problem:** on pump.fun thousands of tokens launch every day, and the classic rug is one operator buying the first blocks through many wallets, then dumping on real buyers. **The relationships that matter:** *wallet → funded → buyer*, *creator → funded → buyer*, *buyer → paid → buyer*, and *who bought in the creation block*. ChainTrail turns those into a risk score: the share of supply grabbed by linked wallets.

**Who it's for:**

- **Traders** deciding whether to ape a fresh launch. "Who are the early holders, really?" is the question explorers can't answer quickly.
- **Community moderators and KOLs** vetting tokens before they share them.
- **Investigators** following stolen or rugged funds across wallets.

Block explorers show one transaction at a time. These questions are about *relationships*: who funded whom, and who is connected to whom. That is exactly what a graph database is for.

## How Relate is used

- **Mode: single file.** The whole investigation is one `.rl` file: [`store/chaintrail.rl`](store/chaintrail.rl) in this repo.
- **Why this mode:** an investigation is a case file. A single file can be committed, attached to a report, handed to a colleague or served to an AI agent over MCP, and judges can inspect it with the `relate` CLI without running ChainTrail. Each scan writes into it in a transaction, so it survives restarts. The browser demo uses Relate's **in-memory** mode instead, because a static page cannot write files; it rebuilds the same graph from the exported case in under a second.
- **What the graph models:** wallets, the money that moved between them (SOL and tokens), the tokens they bought at launch, who created each token, and the transactions behind it all. See [The graph](#the-graph).

The whole investigation is a graph, and every feature is a Cypher query against it. Relate is the only database, and it runs in three places:

| Where | Relate surface | What it does here |
| --- | --- | --- |
| Local app (`chaintrail serve`) | **Rust crate, embedded.** `relate::Database::open("chaintrail.rl")` | Ingest, launch analysis, trails, patterns and the console, all in-process. One investigation is one `.rl` file. |
| Browser demo (`chaintrail export`) | **`@relate/relate-wasm`**, Relate compiled to WebAssembly | The exported case is loaded into an in-memory Relate database in the tab. The **exact same Cypher** runs there, read from [`docs/queries.json`](docs/queries.json), which is generated from [`src/queries.rs`](src/queries.rs). |
| Any AI agent | **`relate serve --mcp`** | Serve the same `.rl` file over MCP and let Claude (or any MCP client) investigate it. |

The built-in **Ask in plain English** box hands the graph to an LLM agent (Groq's free `openai/gpt-oss-120b`, or Claude). The agent gets one tool, `run_cypher` (read-only). It writes its own queries against the Relate graph, checks the numbers, and returns a short case report. The UI shows every query it ran.

```mermaid
flowchart LR
  RPC[Solana RPC] -->|transactions| ING[ChainTrail ingest<br/>balance diffs]
  ING -->|MERGE / UNWIND| RL[(Relate store<br/>store/chaintrail.rl)]
  Q[src/queries.rs<br/>shared Cypher] --> APP[Native app + UI<br/>embedded Relate crate]
  RL --> APP
  RL -->|export| WASM[Browser demo<br/>Relate WASM, in memory]
  Q -->|queries.json| WASM
  RL -->|relate serve --mcp| MCP[Any AI agent<br/>over MCP]
  APP -->|read-only run_cypher| LLM[LLM investigator<br/>Groq or Claude]
```

### The graph

```
(:Wallet {address, pool, fresh, ingested})
(:Wallet)-[:TRANSFER {asset, amount, signature, time}]->(:Wallet)
(:Token {mint, supply, creator, created_slot})
(:Wallet)-[:CREATED]->(:Token)
(:Wallet)-[:BOUGHT {rank, slot, amount, pct}]->(:Token)
(:Wallet)-[:SIGNED]->(:Tx {signature, slot, time})
```

### The launch checks are graph queries

```cypher
// Buyers funded by the same wallet (one operator, many wallets)
MATCH (t:Token {mint: $mint})<-[:BOUGHT]-(b:Wallet)<-[x:TRANSFER]-(f:Wallet)
WHERE x.asset = 'SOL' AND coalesce(f.pool, false) = false AND f <> b
WITH f, collect(DISTINCT b.address) AS buyers WHERE size(buyers) >= 2
RETURN f.address AS funder, buyers

// Buyers who got money from the creator, directly or through one hop.
// A quantified path, skipping bonding curves and pools.
MATCH (c:Wallet)-[:CREATED]->(t:Token {mint: $mint})
MATCH p = (c)-[:TRANSFER]->{1,2}(b:Wallet)-[:BOUGHT]->(t)
WHERE b <> c AND none(n IN nodes(p) WHERE coalesce(n.pool, false))
RETURN DISTINCT b.address AS buyer
```

The other checks follow the same pattern:
- **Creation-block buys:** `b.slot = t.created_slot`.
- **Buyer-to-buyer transfers:** `(a)-[:BOUGHT]->(t)<-[:BOUGHT]-(b), (a)-[:TRANSFER]->(b)`.
- **Round-trips:** a quantified path with an inline filter, `(a)((x)-[:TRANSFER]->(y) WHERE NOT y.pool){2,4}(a)`.

**Scoring:** the share of total supply bought at launch by flagged wallets.
- **High:** at least 15%, or at least 8% with two or more kinds of link.
- **Medium:** at least 5%, or any link with at least 1%.
- **Low:** everything else.

## Setup and run (about 1 minute)

**Prebuilt binaries** for Windows, macOS (Apple silicon) and Linux are on the [Releases page](https://github.com/zairithm/chaintrail/releases/latest). Each archive includes `store/` and `data/`, so you can skip `cargo build` and run the same commands with `./chaintrail`.

To build from source you need Rust 1.99 or newer (`rustup update stable`). No database server or API key is needed for the core features.

```bash
git clone https://github.com/zairithm/chaintrail && cd chaintrail
cargo build --release

# Open the committed case file and start the UI: no network needed
./target/release/chaintrail --db store/chaintrail.rl serve
# open http://127.0.0.1:3000 and click a scanned token
```

On Windows, use `target\release\chaintrail.exe`.

**First result without the UI** (stop `serve` first: a Relate store has one writer process at a time):

```bash
./target/release/chaintrail --db store/chaintrail.rl scan --file data/launch-demo.json   # prints the launch report as JSON
```

**Rebuild the store from the raw data** (to check it is reproducible):

```bash
./target/release/chaintrail --db fresh.rl demo
for f in data/launch-demo*.json; do ./target/release/chaintrail --db fresh.rl scan --file "$f" > /dev/null; done
```

## Where the data lives

| Path | What it is |
| --- | --- |
| [`store/chaintrail.rl`](store/chaintrail.rl) | **The persistent Relate store** (single file, ~360 KB): 648 nodes, 998 relationships. Three real pump.fun launches plus a wallet neighbourhood. |
| [`data/`](data/) | The raw mainnet transactions it was built from, for offline replay (`scan --file`, `demo`). |
| [`docs/case.json`](docs/case.json) | The same graph exported for the browser demo, which loads it into Relate WASM. |

Inspect the store with the official Relate CLI, without ChainTrail:

```bash
relate info --database store/chaintrail.rl
relate -d store/chaintrail.rl "MATCH (t:Token)<-[b:BOUGHT]-(w:Wallet) RETURN t.mint AS mint, count(w) AS buyers, round(sum(b.pct), 2) AS pct_bought"
```

### Scan a live token

Paste a pump.fun mint into **Check a token launch**, or use the CLI:

```bash
chaintrail scan <TOKEN_MINT>                 # prints the JSON report
chaintrail scan <TOKEN_MINT> --save my.json  # also save the raw data for offline replay
```

A scan reads about 100 transactions from the public RPC, which takes about 2 minutes. Pass `--rpc <url>` or set `SOLANA_RPC_URL` to use a faster provider. Scans work best on tokens younger than a few thousand transactions. For older tokens ChainTrail cannot reach the first transaction, so it skips the creator and creation-block checks and says so.

### Other commands

```bash
chaintrail ingest <WALLET> --depth 2 --limit 25   # pull a wallet and its busiest counterparties
chaintrail query "MATCH (t:Token) RETURN t.mint"  # one-off Cypher
chaintrail export --out docs                      # build the browser-only demo from your graph
```

### Ask in plain English (optional)

Set one key, then restart `serve`:

```bash
export GROQ_API_KEY=...        # free at https://console.groq.com/keys, uses openai/gpt-oss-120b (override with GROQ_MODEL)
export ANTHROPIC_API_KEY=...   # or Claude (claude-opus-5-5); `ant auth login` also works
```

On Windows PowerShell use `$env:GROQ_API_KEY = "..."`. Ask things like *"Which wallet funded the most early buyers, and what else did it do?"* or click **Explain this launch with AI**, which also passes ChainTrail's own verdict to the agent. Its only tool is a read-only Cypher tool. On Groq's free tier (about 8k tokens a minute) an answer takes about a minute, because ChainTrail waits out the rate limit instead of failing.

### Hand the graph to any AI agent (MCP)

Install the [Relate CLI](https://relatedb.ai), stop `chaintrail serve` first (Relate allows one writer per store), then serve the same file over MCP:

```bash
relate serve --database ./store/chaintrail.rl --mcp 7475 --read-only     # streamable HTTP on port 7475
claude mcp add chaintrail -- relate serve --database ./store/chaintrail.rl --mcp stdio --read-only   # or as a Claude Code tool
```

Tested with Relate 1.5.0. The server exposes `read_cypher` and `get_schema` (plus `write_cypher` without `--read-only`). An agent can call `read_cypher` with `MATCH (t:Token)<-[:BOUGHT]-(w) RETURN t.mint, count(w)`, and in read-only mode `CREATE` is rejected.

## How transfers are derived

ChainTrail diffs balances instead of trusting instruction decoding, so swaps, CPIs and bot routers are still captured.

1. **SOL:** `post − pre` per account. The fee is added back to the fee payer, token-account rent is ignored, and dust under 0.001 SOL is dropped.
2. **SPL tokens:** `post − pre`, grouped by **owner wallet**, not by token account.
3. **Matching:** per asset, senders are matched greedily to receivers. Each match becomes a `TRANSFER`.
4. **Launch buyers:** the buyer is the wallet that **signed and paid**, even when a bot routes the tokens to a different owner. Program-owned accounts (bonding curves, AMM vaults) are found with `getMultipleAccounts` and marked `pool: true`, so they never count as "funders".

## API

| Method | Path | Returns |
| --- | --- | --- |
| `POST` | `/api/token/scan` `{mint}` | Fetch a launch, store it in the graph, return the report |
| `GET` | `/api/token?mint=` / `/api/tokens` | Re-analyze a stored launch / list scanned launches |
| `GET` | `/api/graph`, `/api/insights?address=`, `/api/trail?from=&to=`, `/api/patterns?kind=` | Wallet graph features |
| `POST` | `/api/ingest` `{address, depth, limit}` | Pull a wallet's history |
| `POST` | `/api/cypher` `{query}` | Read-only Cypher console |
| `GET` | `/api/queries` | Every shared Cypher query by name (the UI shows the one behind each finding) |
| `POST` | `/api/ask` `{question, context}` | Plain-English investigation by an LLM agent (Groq or Claude) over the graph |

## Project layout

```
src/queries.rs   Every read query, shared by the native app and the browser build
src/bundle.rs    Launch forensics: fetch, find buyers, load into the graph, score
src/graph.rs     Relate store: schema, writes, wallet features
src/solana.rs    RPC client and balance-diff transfer extraction
src/ai.rs        LLM agent (Groq or Claude) with a read-only run_cypher tool
src/web.rs       Axum API;  static/  the UI and the Relate WASM adapter
store/           The persistent Relate store (single .rl file) judges can inspect
docs/            The exported browser-only demo (GitHub Pages)
.github/         Release workflow: Windows, macOS and Linux binaries on every tag
data/            Real mainnet cases for offline replay
```

There are 10 tests (`cargo test`). They cover:
- the transfer parser,
- every wallet query on a planted graph,
- the launch detector on a planted bundle (creator, shared funder, creation-block buys, a routed bot buy),
- the read-only guard,
- a check that every shared query runs and is read-only.

## Limitations and honesty notes

- Links are **leads, not verdicts**. A shared funder can be an exchange hot wallet, and a transfer edge does not prove who controls a wallet.
- Balance diffing pairs senders and receivers greedily in multi-party transactions. The totals are exact, but the pairings are approximate.
- Only the first ~50 launch transactions and the first 2 transactions of each of the first 20 buyers are read. Deeper history needs a paid RPC.
- The browser demo is read-only. Pulling wallets, scanning tokens and AI need the local app.
- Pulling a wallet uses the free public RPC, about one transaction per second: 2 hops × 25 transactions takes about 2–3 minutes. The app shows live progress; pass `--rpc` for a faster provider.

## Built during the hackathon

All code was written from 7 Dec 2026 for the [Relate by Neo4j Hackathon](https://relate.devpost.com/). **AI disclosure:** Claude (Anthropic) was used as a coding assistant for scaffolding, Cypher and documentation, and the app's optional "Ask in plain English" feature calls an LLM (Groq or Claude) at runtime. Design decisions, testing and review were done by the author.

MIT license. Relate is Apache-2.0; the browser demo serves an unmodified copy of `@relate/relate-wasm` 1.5.0 from `docs/vendor/`, so it does not depend on a CDN. On-chain data comes from public Solana RPC.
