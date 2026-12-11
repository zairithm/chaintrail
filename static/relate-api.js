// ChainTrail browser build: the same UI, backed by Relate compiled to WebAssembly.
//
// `chaintrail export` writes this file next to `case.json` (the graph) and
// `queries.json` (every Cypher query the native app runs). Here we load the
// graph into an in-memory Relate database inside the tab and answer the UI's
// /api/* calls with the very same queries — no server involved.

// Relate WASM (Apache-2.0) is served from this site (vendor/), not a CDN, so
// ad blockers and CDN outages cannot stop the demo from starting.
const RELATE_URL = "./vendor/relate-wasm-1.5.0/relate.js";

const status = (t) => { const el = document.getElementById("status"); if (el) el.textContent = t; };

async function boot() {
  status("Starting Relate (WebAssembly) in your browser… (downloads a 7 MB engine once)");
  let mod;
  try { mod = await import(RELATE_URL); }
  catch (e) { throw new Error("could not load the Relate engine (" + e.message + "). Try reloading, or turn off blockers for this page."); }
  const { default: init, RelateDb } = mod;
  await init();
  const [Q, data] = await Promise.all([
    fetch("queries.json").then((r) => r.json()),
    fetch("case.json").then((r) => r.json()),
  ]);
  const db = new RelateDb();
  const exec = (query, params = {}) => {
    const r = JSON.parse(db.execute(query, JSON.stringify(params)));
    if (r.error) throw new Error(r.error);
    return r;
  };
  const run = (query, params) => exec(query, params).rows;

  // ---- Load the exported case into the graph ----
  status("Loading the case into the graph…");
  run("CREATE INDEX wallet_address IF NOT EXISTS FOR (w:Wallet) ON (w.address)");
  run("CREATE INDEX token_mint IF NOT EXISTS FOR (t:Token) ON (t.mint)");
  run(`UNWIND $rows AS r CREATE (:Wallet {address: r.address, ingested: r.ingested, pool: r.pool, fresh: r.fresh, traced: r.traced})`,
      { rows: data.wallets });
  run(`UNWIND $rows AS r MATCH (a:Wallet {address: r.from}) MATCH (b:Wallet {address: r.to})
       CREATE (a)-[:TRANSFER {asset: r.asset, amount: r.amount, signature: r.signature, time: r.time}]->(b)`,
      { rows: data.transfers });
  run(`UNWIND $rows AS r CREATE (:Token {mint: r.mint, supply: r.supply, creator: r.creator,
       created_slot: r.created_slot, created_time: r.created_time, complete: r.complete})`, { rows: data.tokens });
  run(`UNWIND $rows AS r MATCH (w:Wallet {address: r.wallet}) MATCH (t:Token {mint: r.mint})
       CREATE (w)-[:BOUGHT {rank: r.rank, slot: r.slot, time: r.time, amount: r.amount, pct: r.pct, signature: r.signature}]->(t)`,
      { rows: data.bought });
  run(`UNWIND $rows AS r MATCH (w:Wallet {address: r.wallet}) MATCH (t:Token {mint: r.mint}) CREATE (w)-[:CREATED]->(t)`,
      { rows: data.created });

  // ---- The same endpoints as the native server ----
  const PATTERNS = {
    cycles: ["Round-trips: money that leaves a wallet and comes back to it (2–4 hops)", Q.PATTERN_CYCLES],
    fan_out: ["Fan-out: one wallet paying many distinct wallets (airdrops, payouts, sybil funding)", Q.PATTERN_FAN_OUT],
    fan_in: ["Fan-in: many wallets paying into one (collectors, exchange deposit addresses)", Q.PATTERN_FAN_IN],
    shared_funders: ["Shared funders: wallets whose SOL came from the same source — a common sign of one operator behind many wallets", Q.PATTERN_SHARED_FUNDERS],
  };
  const BLOCKED = ["CREATE", "MERGE", "DELETE", "SET", "REMOVE", "DROP", "LOAD", "CALL"];
  const writeKeyword = (q) => q.split(/[^A-Za-z0-9_]+/).map((t) => t.toUpperCase()).find((t) => BLOCKED.includes(t));
  const liveOnly = () => { throw new Error("This browser demo is read-only. Scanning new tokens/wallets and AI need the local app: cargo run --release -- serve"); };

  const routes = {
    "/api/graph": () => ({ nodes: run(Q.SNAPSHOT_NODES), edges: run(Q.SNAPSHOT_EDGES) }),
    "/api/insights": (p) => ({ address: p.address, flows: run(Q.INSIGHT_FLOWS, { a: p.address }),
                                counterparties: run(Q.INSIGHT_COUNTERPARTIES, { a: p.address }) }),
    "/api/trail": (p) => {
      for (const [directed, q] of [[true, Q.TRAIL_DIRECTED], [false, Q.TRAIL_ANY]]) {
        const r = run(q, { from: p.from, to: p.to })[0];
        if (r) return { directed, path: r.path, steps: r.steps };
      }
      return { directed: false, path: [], steps: [] };
    },
    "/api/patterns": (p) => {
      const [title, q] = PATTERNS[p.kind] || [];
      if (!q) throw new Error(`unknown pattern '${p.kind}'`);
      return { title, items: run(q) };
    },
    "/api/cypher": (_, body) => {
      const w = writeKeyword(body.query || "");
      if (w) throw new Error(`the console is read-only (${w} is not allowed)`);
      const r = exec(body.query);
      return { columns: r.columns, rows: r.rows };
    },
    "/api/tokens": () => run(Q.LAUNCH_LIST),
    "/api/token": (p) => analyzeLaunch(run, Q, p.mint),
    "/api/progress": () => ({ message: "" }),
    "/api/queries": () => Q,
    "/api/ingest": liveOnly,
    "/api/token/scan": liveOnly,
    "/api/ask": liveOnly,
  };

  status(`Relate is running in this tab · ${data.wallets.length} wallets · ${data.transfers.length} transfers · ${data.tokens.length} token launches`);
  return async (path, opts = {}) => {
    const url = new URL(path, location.href);
    const route = routes[url.pathname.replace(/^.*\/api\//, "/api/")];
    if (!route) throw new Error("unknown endpoint " + url.pathname);
    const body = opts.body ? JSON.parse(opts.body) : {};
    return route(Object.fromEntries(url.searchParams), body);
  };
}

/** Port of `bundle::analyze` — same queries, same scoring. */
const nb = (n) => (n === 1 ? "1 buyer" : `${n} buyers`);

function analyzeLaunch(run, Q, mint) {
  const p = { mint };
  const tok = run(Q.LAUNCH_TOKEN, p)[0];
  if (!tok) throw new Error(`${mint} has not been scanned yet`);
  const creator = tok.creator || "";
  const buyers = run(Q.LAUNCH_BUYERS, p);
  const flags = new Map();
  const flag = (w, f) => { if (!flags.has(w)) flags.set(w, new Set()); flags.get(w).add(f); };
  const clusters = [], edges = [];

  if (buyers.some((b) => b.address === creator)) flag(creator, "creator");
  for (const r of run(Q.LAUNCH_SHARED_FUNDERS, p)) {
    r.buyers.forEach((w) => { flag(w, "shared funder"); edges.push({ from: r.funder, to: w, kind: "funded" }); });
    clusters.push({ kind: "shared_funder", funder: r.funder, wallets: r.buyers, title: `${nb(r.buyers.length)} funded by the same wallet` });
  }
  const linked = run(Q.LAUNCH_CREATOR_LINKED, p).map((r) => r.buyer);
  if (linked.length) {
    linked.forEach((w) => flag(w, "creator-funded"));
    clusters.push({ kind: "creator_linked", funder: creator, wallets: linked, title: `${nb(linked.length)} received money from the creator` });
  }
  const bundled = run(Q.LAUNCH_CREATION_SLOT, p).map((r) => r.buyer);
  if (bundled.length) {
    bundled.forEach((w) => flag(w, "same block as launch"));
    clusters.push({ kind: "launch_bundle", wallets: bundled, title: `${nb(bundled.length)} bought in the creation block` });
  }
  const links = run(Q.LAUNCH_BUYER_LINKS, p);
  if (links.length) {
    const ws = new Set();
    links.forEach((r) => { flag(r.from, "linked buyer"); flag(r.to, "linked buyer"); edges.push({ from: r.from, to: r.to, kind: "transfer" }); ws.add(r.from); ws.add(r.to); });
    clusters.push({ kind: "buyer_links", wallets: [...ws].sort(), title: `${nb(ws.size)} sent money to each other` });
  }
  for (const r of run(Q.LAUNCH_FUNDING_EDGES, p)) {
    if (!edges.some((e) => e.from === r.funder && e.to === r.buyer && e.kind === "funded")) edges.push({ from: r.funder, to: r.buyer, kind: "funded" });
  }

  let flagged = 0, total = 0, fresh = 0;
  const out = buyers.map((b) => {
    total += b.pct || 0;
    const f = [...(flags.get(b.address) || [])].sort();
    if (b.fresh) { fresh++; f.push("fresh wallet"); }
    const suspicious = flags.has(b.address);
    if (suspicious) flagged += b.pct || 0;
    return { address: b.address, rank: b.rank, slot: b.slot, amount: b.amount, pct: b.pct, traced: b.traced, flags: f, suspicious };
  });
  const risk = flagged >= 15 || (clusters.length >= 2 && flagged >= 8) ? "high"
             : flagged >= 5 || (clusters.length && flagged >= 1) ? "medium" : "low";
  const reasons = clusters.map((c) => c.title);
  if (fresh) reasons.push(`${nb(fresh)} ${fresh === 1 ? "was a brand-new wallet" : "were brand-new wallets"} (first activity under 24h before buying)`);
  if (!reasons.length) reasons.push("No links found between the early buyers");
  if (tok.complete !== true) reasons.push("Token history is too long to reach its first transaction, so creator and launch-block checks were skipped");
  const round2 = (x) => Math.round(x * 100) / 100;
  return { mint, supply: tok.supply, creator, created_slot: tok.slot, created_time: tok.time, complete: tok.complete,
           buyers: out, clusters, edges, early_pct: round2(total), flagged_pct: round2(flagged), risk, reasons };
}

boot().then(window.ctResolve, (e) => { status("Could not start Relate in this browser: " + e.message); window.ctReject(e); });
