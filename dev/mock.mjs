// A stand-in for the WebUI server: serves web/ and the API of docs/API.md with made-up data,
// the same as in docs/design/mockup.html.
//   node dev/mock.mjs [scenario] [port] [--changes] [--contents] [--interval=15]
import {createServer} from "node:http";
import {readFile} from "node:fs/promises";
import {fileURLToPath} from "node:url";

const SCENARIOS = ["filling", "healthy", "crashed", "empty", "unreachable", "waiting", "many", "new", "grown", "hostile", "typo"];
const args = process.argv.slice(2);
const flag = name => args.includes("--" + name);
const plain = args.filter(a => !a.startsWith("--"));
const scenario = plain[0] || "filling";
const port = Number(plain[1] ?? 8787);
const interval = Number(args.find(a => a.startsWith("--interval="))?.slice(11) || 15);
if (!SCENARIOS.includes(scenario)) { console.error("Scenarios: " + SCENARIOS.join(", ")); process.exit(2); }

const SLOT = 1088, MB = 1048576, TABLES = 279680, N = 60;
let seed = 11;
const rnd = () => (seed = seed * 16807 % 2147483647) / 2147483647;
const noise = a => 1 - a + 2 * a * rnd();
const now = Date.now();
const model = {region: {name: "trio-test", size: 128*MB}, channels: [], programs: [], events: [],
  store: {chunk: 32*MB, max: 32, live: 0, sealed: 0, used: 0, unread: 0}};
let pid = 4101;

function program(name, ago = 14200, state = "alive") {
  const p = {pid: ++pid, name, state, started_ms: now - ago*1000, sends: [], receives: []};
  model.programs.push(p); return p;
}
/* rate(i, waiting) -> [sent/s, received/s] for reading i of N (N-1 is the latest) */
function channel(id, name, capacity, total, w0, rate, extra = {}) {
  const c = {id, name: name || null, capacity, lost: 0, repaired: 0, corrupt: 0, old: 0, history: [], ...extra};
  let w = w0, tail = total;
  for (let i = 0; i < N; i++) {
    let [s, r] = rate(i, w);
    s = Math.min(s, (capacity - w + r*15) / 15);
    const nw = Math.max(0, Math.min(capacity, Math.round(w + (s - r)*15)));
    tail += Math.round(s*15);
    c.history.push([now - (N-1-i)*interval*1000, nw, s, r]);
    w = nw;
  }
  c.tail = tail; c.head = tail - w; c.base = rate(N-1, w);
  model.channels.push(c); return c;
}
const steady = (rate, jit = .05, max = 40, at = 24) => (i, w) => { const s = rate*noise(jit); return [s, Math.max(0, s + (w - at + (rnd()-.5)*max*.6)/15)]; };
const link = (p, sends = [], receives = []) => { p.sends.push(...sends); p.receives.push(...receives); };
const event = (ago, text, kind, channel = null) => model.events.push({at_ms: now - ago*1000, kind, text, channel});

function small() {
  const crashed = scenario === "crashed", hostile = scenario === "hostile";
  const server = program("server"), rust = program("rustproc");
  const py = [program("python ai.py"), program("python ai.py"), program("python ai.py", 420)];
  const logs = program("log-writer"), agent = program("metrics-agent", 3200);
  link(server, [1, 10], [3]); link(rust, [2], [1]); py.forEach(p => link(p, [3], [2])); link(logs, [], [10]); link(agent, [20]);
  const dead = i => crashed && i >= N-3;
  channel(1, "jobs", 1024, 512408113, 14, (i, w) => dead(i) ? [36000, 0] : steady(36000, .05, 30, 18)(i, w), crashed ? {lost: 1} : {});
  channel(2, "features", 1024, 512407090, 22, (i, w) => dead(i) ? [0, i === N-3 ? 3 : 0] : steady(36000, .05, 40, 22)(i, w), crashed ? {repaired: 1} : {});
  channel(3, "replies", 1024, 512405870, 9, (i, w) => dead(i) ? [0, 0] : steady(36000, .05, 40, 14)(i, w));
  channel(10, "logs", 4096, 12930551, 31, steady(900, .14, 90, 60), {old: 1024});
  if (scenario === "healthy" || crashed) {
    link(program("metrics-reader"), [], [20]);
    channel(20, "metrics", 1024, 4410, 4, (i, w) => { const s = .87*noise(.25); return [s, Math.max(0, s + (w-4)/15)]; });
  } else {
    channel(20, "metrics", 1024, 4410, 56, () => [.88*noise(.2), 0]);
    event(905, "metrics-reader left (pid 4110). Nothing receives from metrics now.", "left", 20);
  }
  event(420, "python ai.py joined (pid 4106)", "joined");
  if (crashed) {
    rust.state = "dead";
    event(45, "rustproc stopped without leaving (pid 4103)", "crashed", 1);
    event(44, "jobs is full. Senders have to wait.", "full", 1);
    event(43, "jobs: 1 message was taken and never delivered", "lost", 1);
    event(43, "features: 1 slot repaired", "repaired", 2);
  }
  model.store = {chunk: 32*MB, max: 32, live: 9, sealed: 8, used: 253755392, unread: crashed ? 0 : 1};
  if (scenario === "grown") {
    /* metrics grew from 1,024 to 2,048 slots and nobody receives: more waits than the ring holds.
       replies grew and its receiver is catching up. */
    for (const [id, waiting, inOld, capacity] of [[20, 2300, 1024, 2048], [3, 1300, 400, 1024]]) {
      const c = model.channels.find(c => c.id === id);
      c.old = capacity/2; c.capacity = capacity; c.tail = c.head + waiting; c.start = c.head + inOld;
      c.history.at(-1)[1] = waiting;
    }
    model.programs.push({pid: 4200, name: null, state: "unknown", started_ms: now - 90000, sends: [20], receives: []});
  }
  if (hostile) {
    const evil = '<script>window.pwned=1</script><img src=x onerror="window.pwned=1">';
    model.region.name = "<b>region</b>" + "x".repeat(120);
    model.channels[0].name = evil;
    model.channels[1].name = "a".repeat(300);
    model.channels[4].name = "\u202Egpj.exe\"'&amp;";
    /* The longest name that a region can hold, and one that runs from right to left. */
    channel(255, "é".repeat(32), 1024, 50, 10, () => [0, 0]);
    channel(254, "\u05de\u05d4\u05d9\u05e8", 1024, 50, 10, () => [0, 0]);
    channel(253, "<img src=x onerror=alert(1)>", 1024, 0, 0, () => [0, 0]);
    link(server, [255, 254], [253]);
    server.name = evil; rust.name = "b".repeat(300); agent.name = null;
    /* The reader puts such marks around names. */
    event(6, "\u2068\u05de\u05d4\u05d9\u05e8\u2069 is full. Senders have to wait.", "full", 254);
    event(5, evil + " joined " + "c".repeat(200), "joined", 1);
  }
}
function many() {
  const areas = ["orders","billing","search","media","notify","audit","ingest","ledger","thumbnails","mail"];
  const kinds = ["jobs","events","replies","retries","dead-letter-review"];
  const hubs = [program("api-gateway"), program("scheduler"), program("ingest-coordinator")];
  const workers = areas.map(a => program(a + "-worker"));
  const long = program("recommendation-feature-backfill-worker --shard=eu-central-1 --tenant=enterprise-customer-0000451");
  for (let i = 0; i < 256; i++) {
    const a = areas[i % areas.length];
    const label = i === 7 ? "billing-reconciliation-retry-queue-for-enterprise-tenants-eu-central" : a + "-" + kinds[(i/10|0) % kinds.length] + (i >= 50 ? "-" + (i/50|0) : "");
    const capacity = i === 3 ? 1048576 : i % 9 === 0 ? 4096 : 1024;
    const big = i === 3, stuck = i === 41 || i === 97, filling = i === 7, full = i === 63, idle = i % 7 === 5;
    const r = big ? 4200000 : idle ? 0 : Math.round(20 + rnd()*rnd()*24000);
    channel(i, i === 120 ? "" : label, capacity, big ? 9007100000000000 : Math.round(rnd()*9e7),
      stuck ? 120 : filling ? 310 : full ? 1024 : idle ? 0 : Math.round(rnd()*30),
      stuck ? () => [.03, 0] : filling ? () => [.71, 0] : full ? () => [400, 0] : idle ? () => [0, 0] : steady(r, .08, 30, 2 + i % 23));
    link(hubs[i % 3], [i]);
    if (!stuck && !full && !filling) link(i === 7 ? long : workers[i % areas.length], [], [i]);
  }
  link(long, [], [8]);
  model.channels[11].lost = 1284003;
  model.store = {chunk: 32*MB, max: 32, live: 31, sealed: 30, used: 998244352, unread: 48211};
  model.region = {name: "production-shared-region-eu-central-1-primary", size: 2048*MB};
  event(300, "billing-reconciliation-retry-queue-for-enterprise-tenants-eu-central has no receiver", "left", 7);
}
/* Two programs that don't mean the same channel, one channel whose sender is there but has nothing
   to send yet, and one that nobody uses. */
function typo() {
  const shop = program("shop"), worker = program("worker");
  channel(255, "jobs", 1024, 3, 3, () => [.1, 0]);
  channel(254, "jbos", 1024, 0, 0, () => [0, 0]);
  channel(253, "mail", 1024, 0, 0, () => [0, 0]);
  channel(252, "old", 1024, 0, 0, () => [0, 0]);
  channel(1, null, 1024, 0, 0, () => [0, 0]);
  link(shop, [255, 253], []); link(worker, [], [254, 253, 1]);
}
if (scenario === "many") many();
else if (scenario === "typo") typo();
else if (scenario !== "empty" && scenario !== "waiting") small();

/* What the reader derives, from the history. */
const offline = scenario === "unreachable";
let readAt = offline ? now - 126000 : now;
if (offline) {
  for (const c of model.channels) for (const r of c.history) r[0] -= 126000;
  for (const e of model.events) e.at_ms -= 126000;
}
if (scenario === "new") for (const c of model.channels) c.history = c.history.slice(-1);
function derived(c) {
  const h = c.history, first = scenario === "new";
  const mean = (k, n) => h.slice(-n).reduce((a, r) => a + r[k], 0) / Math.min(n, h.length);
  const waiting = c.tail - c.head;
  return {id: c.id, name: c.name, capacity: c.capacity, in_old_ring: Math.max(0, (c.start ?? 0) - c.head), head: c.head, tail: c.tail,
    sent_rate: first ? null : h.at(-1)[2], received_rate: first ? null : h.at(-1)[3],
    net_rate: first ? 0 : mean(2, 8) - mean(3, 8),
    grew_by: first ? 0 : Math.round(waiting - h[Math.max(0, h.length-9)][1]),
    quiet: !first && mean(2, 4) < .001 && mean(3, 4) < .001,
    lost: c.lost, repaired: c.repaired, corrupt: c.corrupt};
}
const used = () => model.channels.length ? TABLES + model.channels.reduce((a, c) => a + (c.capacity + c.old)*SLOT, 0) : TABLES;
function state() {
  const waiting = scenario === "waiting";
  return {region: model.region.name, status: offline ? "unreachable" : waiting ? "waiting" : "ok",
    problem: offline ? "The region's file can't be opened: permission denied" : waiting ? "There is no region with this name yet" : null,
    read_at_ms: waiting ? null : readAt, interval_s: interval, changes: flag("changes"), contents: flag("contents"),
    size: waiting ? 0 : model.region.size, used: waiting ? 0 : used(), channels: model.channels.map(derived),
    programs: model.programs, store: model.store, events: [...model.events].sort((a, b) => b.at_ms - a.at_ms).slice(0, 50)};
}
/* The next reading. */
function step() {
  if (offline || scenario === "waiting" || scenario === "new") return;
  readAt = Date.now();
  for (const c of model.channels) {
    const last = c.history.at(-1)[1], has = k => model.programs.some(p => p.state === "alive" && p[k].includes(c.id));
    let s = has("sends") ? c.base[0]*noise(.05) : 0;
    const r = has("receives") ? (c.base[1] > 0 ? Math.max(0, s + (rnd()-.5)*(s < 5 ? .2 : 2)) : c.base[0]) : 0;
    if (scenario !== "grown") s = Math.min(s, (c.capacity - last)/15 + r);
    const w = Math.max(0, Math.round(last + (s-r)*15));
    const sent = Math.round(s*15);
    c.head += last + sent - w; c.tail += sent;
    c.history.push([readAt, w, s, r]);
    if (c.history.length > N) c.history.shift();
  }
}
setInterval(step, interval*1000);

/* ---- HTTP ---- */
const web = fileURLToPath(new URL("../web/", import.meta.url));
const FILES = {"/": ["index.html", "text/html"], "/app.css": ["app.css", "text/css"], "/app.js": ["app.js", "text/javascript"]};
const CSP = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'";
/* What the next POST does: ok, refused or error. Set by POST /_mock, only here for the checks. That
   also gives a channel's number to one with another name. */
let growth = "ok";
const log = [];

const server = createServer(async (req, res) => {
  const send = (status, body, type = "application/json") => {
    res.writeHead(status, {"Content-Type": type + "; charset=utf-8", "Content-Security-Policy": CSP, "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"});
    res.end(type === "application/json" ? JSON.stringify(body) : body);
  };
  const error = (status, text) => send(status, {error: text});
  let body = "";
  for await (const part of req) { body += part; if (body.length > 1000) return error(413, "Too long"); }
  const path = new URL(req.url, "http://x").pathname;
  if (!/^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?$/.test(req.headers.host || "")) return error(403, "Unknown Host");
  if (path === "/_mock") {
    if (req.method === "POST") {
      const {growth: next, rename} = JSON.parse(body);
      if (next) growth = next;
      if (rename) model.channels.find(c => c.id === rename[0]).name = rename[1];
    }
    return send(200, {requests: log});
  }
  log.push({method: req.method, path, at: Date.now()});
  if (log.length > 500) log.shift();
  if (req.method === "GET" && FILES[path]) return send(200, await readFile(web + FILES[path][0]), FILES[path][1]);
  if (req.method === "GET" && path === "/api/state") return send(200, state());
  const m = path.match(/^\/api\/channels\/(\d+)\/(history|next|grow)$/);
  const c = m && model.channels.find(c => c.id === Number(m[1]));
  if (!c) return error(404, "There is no such channel");
  if (m[2] === "history" && req.method === "GET") return send(200, {readings: c.history});
  if (m[2] === "next" && req.method === "GET") {
    if (!flag("contents")) return error(403, "Showing contents is not allowed");
    if (c.tail === c.head) return send(200, {message: null});
    const text = scenario === "hostile" ? '<script>window.pwned=1</script>' : '{"host":"web-3","cpu":0.41,"at":1798650117}';
    return send(200, {message: {size: text.length, message_type: 0, sender_pid: model.programs.find(p => p.sends.includes(c.id))?.pid ?? 1, text, is_hex: false, is_escaped: false, is_cut: false}});
  }
  if (m[2] === "grow" && req.method === "POST") {
    if (!flag("changes")) return error(403, "Changes are not allowed");
    if (req.headers["x-dmxp-webui"] !== "1" || req.headers["content-type"] !== "application/json") return error(400, "Headers are missing");
    if (growth === "refused") return error(409, "Messages from before the last growth are still unread. Receive those first, then try again.");
    if (growth === "error") return send(500, "boom", "text/plain");
    const capacity = JSON.parse(body).capacity;
    model.events.push({at_ms: Date.now(), kind: "grown", text: `${c.name ?? "channel " + c.id} grew from ${c.capacity} to ${capacity} slots`, channel: c.id});
    c.old += c.capacity; c.capacity = capacity; c.start = c.tail; readAt = Date.now();
    return setTimeout(() => send(200, {capacity}), 300);
  }
  error(405, "Not allowed");
});
server.listen(port, "127.0.0.1", () => console.log(`http://127.0.0.1:${server.address().port}/  ${scenario}`));
