"use strict";
(() => {
/* The server reads DMXP once per interval. This page only shows the latest reading. */
const SLOT = 1088, MB = 1048576, TABLES = 279680, HISTORY = 60, TIMEOUT = 8000, RETRY = 5000;

const S = {
  state: null,          // the last State that arrived
  info: new Map(),      // derived facts per channel, rebuilt for each State
  down: false,          // the WebUI itself doesn't answer
  skew: 0,              // server clock minus ours, ms
  history: {id: null, readings: [], asked: ""},
  route: "", q: "", bad: false, theme: "",
  pick: null,           // slots chosen for growing
  note: null,           // {id, text, capacity}: what came of the last growth
  growing: false,
  peek: null,           // {id, head, busy, message, error}
  jobs: [],             // requests the user asked for, sent before anything else
};

/* ================= words and numbers ================= */
const int = n => Math.round(n).toLocaleString("en-US");
const short = n => n >= 1e12 ? (n/1e12).toFixed(1)+"T" : n >= 1e9 ? (n/1e9).toFixed(1)+"B" : n >= 1e7 ? (n/1e6).toFixed(1)+"M" : int(n);
const rate = r => r == null ? "?" : r <= 0 ? "0" : r < 10 ? r.toFixed(1) : r >= 1e6 ? (r/1e6).toFixed(1)+"M" : int(r);
const bytes = b => b >= 1073741824 ? (b/1073741824).toFixed(1).replace(/\.0$/,"")+" GB" : b >= MB ? (b/MB).toFixed(1)+" MB" : b >= 1024 ? (b/1024).toFixed(0)+" KB" : b+" B";
const dur = s => s < 90 ? Math.max(1,Math.round(s))+" s" : s < 5400 ? Math.round(s/60)+" min" : s < 172800 ? Math.round(s/3600)+" h" : Math.round(s/86400)+" days";
const plural = (n, w) => int(n) + " " + w + (n === 1 ? "" : "s");
const sentence = t => /[.!?]$/.test(t) ? t : t + ".";
/* Server times are shown on this computer's clock. */
const clock = t => new Date(t - S.skew).toLocaleTimeString("en-GB");
const serverNow = () => Date.now() + S.skew;

const chName = c => c.name || "channel " + c.id;
const chNameOf = id => chName(S.info.get(id)?.c || {id});
/* For the title, where no markup keeps a name that runs from right to left off the words next to it:
   invisible marks around it. The reader does the same in events. */
const isolated = t => /^[\x00-\x7f]*$/.test(t) ? t : "\u2068" + t.replace(/[\u202a-\u202e\u2066-\u2069]/g, "") + "\u2069";
const progName = p => p.name || "process " + p.pid;
const offline = () => S.down || (S.state !== null && S.state.status !== "ok");

/* ================= building and patching the page ================= */
/* Everything is built as DOM nodes, so text from the region can never become markup. */
const SVG = new Set(["svg", "rect", "line", "path", "text", "title"]);
function h(tag, attrs, ...kids){
  const inSvg = SVG.has(tag);
  const el = inSvg ? document.createElementNS("http://www.w3.org/2000/svg", tag) : document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k === "value") el.value = v;
    if (k === "checked") el.checked = true;
    el.setAttribute(k, v === true ? "" : v);
  }
  add(el, kids);
  return el;
}
function add(el, kids){
  for (const k of kids) {
    if (Array.isArray(k)) add(el, k);
    else if (k != null && k !== false && k !== "") el.append(k instanceof Node ? k : String(k));
  }
}
/* Change only what differs, so that focus, scroll positions and selected text survive an update. */
function patch(parent, kids){
  const next = kids.flat(Infinity).filter(k => k);
  const keys = new Set(next.map(n => n.dataset?.key).filter(Boolean));
  const old = new Map();
  for (const n of [...parent.childNodes]) {
    const k = n.dataset?.key;
    if (k && !keys.has(k)) n.remove(); else if (k) old.set(k, n);
  }
  next.forEach((n, i) => {
    const at = parent.childNodes[i] || null, key = n.dataset?.key;
    let have = key ? old.get(key) : at && !at.dataset?.key && at.nodeName === n.nodeName ? at : null;
    if (key) old.delete(key);
    if (have && have.nodeName === n.nodeName) { morph(have, n); if (have !== at) parent.insertBefore(have, at); }
    else parent.insertBefore(n, at);
  });
  while (parent.childNodes.length > next.length) parent.lastChild.remove();
}
function morph(a, b){
  if (a.nodeType === 3) { if (a.nodeValue !== b.nodeValue) a.nodeValue = b.nodeValue; return; }
  /* A canvas gets its size from paint(). */
  const keep = a.nodeName === "CANVAS" ? ["width", "height", "style"] : [];
  for (const {name} of [...a.attributes]) if (!b.hasAttribute(name) && !keep.includes(name)) a.removeAttribute(name);
  for (const {name, value} of b.attributes) if (a.getAttribute(name) !== value) a.setAttribute(name, value);
  if (a.nodeName === "INPUT") {
    if (a.value !== b.value) a.value = b.value;
    a.checked = b.checked;
  }
  if (!a.hasAttribute("data-own")) patch(a, [...b.childNodes]);
}
function update(el, ...kids){
  const f = document.activeElement;
  patch(el, kids);
  if (f && f !== document.activeElement && f.isConnected) f.focus({preventScroll: true});
}
const $ = s => document.querySelector(s);

/* ================= derived ================= */
function derive(c, programs){
  const waiting = Math.max(0, c.tail - c.head);
  /* After a growth some of them are in the old ring, and only the others take up slots of this one. */
  const old = Math.min(waiting, c.in_old_ring), held = waiting - old;
  const senders = programs.filter(p => p.sends.includes(c.id));
  const receivers = programs.filter(p => p.receives.includes(c.id));
  const noRecv = !receivers.some(p => p.state !== "dead");
  const room = c.capacity - held, net = c.net_rate;
  const growing = c.grew_by > Math.max(8, c.capacity*.04);
  let ttf = null;
  /* Until the old ring is empty, receiving makes no room in this one. */
  if (room > 0 && old > 0 && c.sent_rate > .01 && room/c.sent_rate*c.received_rate <= old) ttf = room/c.sent_rate;
  /* No forecast from an earlier rate while nothing is sent. */
  else if (waiting < c.capacity && net > 0 && c.sent_rate !== 0 && (growing || (noRecv && net > .01))) ttf = (c.capacity - waiting)/net;
  let state = "flowing";
  if (room <= 0) state = "full";
  else if ((ttf !== null && ttf < 3600) || held >= c.capacity*.75) state = "filling";
  else if (noRecv && waiting > 0) state = "stuck";
  /* Perhaps the senders use another name. Not if one is there: it may have nothing to send yet. */
  else if (c.tail === 0 && !noRecv && !senders.some(p => p.state !== "dead")) state = "unsent";
  else if (c.quiet) state = "idle";
  return {c, waiting, old, held, ttf, net, senders, receivers, noRecv, state,
    rank: {full:0, filling:1, stuck:2, unsent:3, flowing:4, idle:5}[state]};
}
const byTrouble = (a,b) => a.rank - b.rank || (a.ttf ?? 1e12) - (b.ttf ?? 1e12) || b.c.lost - a.c.lost || a.c.id - b.c.id;
const cls = i => offline() ? "stale" : i.state === "full" ? "f" : ["filling", "stuck", "unsent"].includes(i.state) ? "w" : "";
function trouble(i){
  if (offline()) return "";
  const dead = i.receivers.find(p => p.state === "dead");
  const nobody = dead ? progName(dead) + " crashed" : "Nobody receives";
  if (i.state === "full") return i.noRecv ? `Full. ${nobody}, so sends fail` : "Full. Senders have to wait";
  if (i.state === "filling") return (i.noRecv ? nobody + ". " : "Receivers are too slow. ")
    + (i.ttf !== null ? "Full in " + dur(i.ttf) : Math.floor(i.held/i.c.capacity*100) + "% full");
  if (i.state === "stuck") return nobody;
  if (i.state === "unsent") return "Nobody has ever sent";
  return "";
}
function rows(){
  const q = S.q.trim().toLowerCase();
  return [...S.info.values()].filter(i => (!S.bad || i.rank < 4 || i.c.lost) &&
    (!q || [chName(i.c), i.c.id, ...[...i.senders, ...i.receivers].map(progName)].join(" ").toLowerCase().includes(q))).sort(byTrouble);
}
const tab = () => S.route.startsWith("program") ? "programs" : S.route.startsWith("memory") ? "memory" : "channels";
function current(list){
  const m = S.route.match(/^channel\/(\d+)$/);
  if (m) return +m[1];
  if (S.route.startsWith("channel/")) return -1;
  const r = list || rows();
  return r.length ? r[0].c.id : -1;
}

/* ================= list ================= */
/* The ring laid flat, with the unread messages where they really are. */
function tape(i){
  const c = i.c;
  if (i.held <= 0) return h("div", {class: "tape"});
  const a = (c.tail - i.held) % c.capacity / c.capacity, l = i.held / c.capacity, pc = x => (x*100).toFixed(2) + "%";
  const first = Math.min(l, 1 - a);
  return h("div", {class: "tape"},
    h("i", {style: `left:min(${pc(a)},calc(100% - 2px));width:${pc(first)}`}),
    l > first && h("i", {style: `left:0;width:${pc(l-first)}`}));
}
/* "api ×3" stands for several programs of the same name. */
const summary = l => l.length ? progName(l[0]) + (l.length > 1 ? " ×" + l.length : "") : "nobody";
function row(i, cur){
  const c = i.c, t = trouble(i);
  return h("a", {class: "g ch " + cls(i), href: "#/channel/" + c.id, "data-id": c.id, "data-key": "c" + c.id,
      "aria-current": cur === c.id && "true", title: chName(c)},
    h("span", {class: "cut"}, h("span", {class: "nm"}, chName(c)), h("span", {class: "q via"}, h("bdi", null, summary(i.senders)), " to ", h("bdi", null, summary(i.receivers)))),
    tape(i), h("span", {class: "n"}, short(i.waiting)), h("span", {class: "n r"}, offline() ? "?" : rate(c.received_rate)),
    t ? h("span", {class: "say cut"}, t) : c.lost ? h("span", {class: "say mild"}, int(c.lost) + " lost") : null);
}
function total(list, k){
  if (list.length && list.every(i => i.c[k] == null)) return "?";
  return rate(list.reduce((a, i) => a + (i.c[k] || 0), 0));
}
function left(list, cur){
  const events = S.state.events.slice(0, 6);
  return h("section", {class: "left", "aria-label": "Channels"},
    h("div", {class: "find"},
      h("input", {id: "q", type: "search", placeholder: "Find a channel or program", "aria-label": "Find a channel or program", value: S.q}),
      h("label", null, h("input", {type: "checkbox", id: "bad", checked: S.bad}), "Only problems")),
    h("div", {class: "g gh"}, h("span", null, "Channel"), h("span", null, "Ring"), h("span", {class: "n"}, "Waiting"), h("span", {class: "n r"}, "Received/s")),
    h("div", {class: "list", id: "list"}, list.length ? list.map(i => row(i, cur)) : h("p", {class: "tot"}, "No channel matches.")),
    h("p", {class: "tot"}, plural(list.length, "channel") + (offline() ? "" : `, ${total(list, "sent_rate")} sent and ${total(list, "received_rate")} received a second`)),
    events.length > 0 && h("ul", {class: "log", "aria-label": "What changed"}, events.map(e =>
      h("li", {"data-key": e.at_ms + " " + e.text}, h("time", {class: "q"}, clock(e.at_ms)),
        h("span", null, e.channel != null ? h("a", {href: "#/channel/" + e.channel, style: "text-decoration:none"}, e.text) : e.text)))));
}

/* ================= one channel ================= */
/* A command line flag must not break at its hyphens. */
const flag = name => h("span", {style: "white-space:nowrap"}, name);
function people(list){
  if (!list.length) return h("b", null, "nobody");
  const groups = new Map();
  for (const p of list) { const k = progName(p) + "\n" + p.state, g = groups.get(k) || {p, n: 0}; g.n++; groups.set(k, g); }
  return [...groups.values()].map(({p, n}, k) => [k > 0 && ", ",
    h("a", {href: "#/program/" + p.pid}, h("b", null, progName(p))), n > 1 && " ×" + n,
    p.state === "dead" && [" ", h("span", {class: "hl f"}, "crashed")]]);
}
function grow(i){
  if (offline()) return null;
  const c = i.c, free = Math.max(0, S.state.size - S.state.used), pick = S.pick;
  const note = S.note?.id === c.id ? S.note : null;
  const options = [2,4,16,64].map(x => {
    const k = c.capacity*x, fits = k*SLOT <= free;
    return h("label", {title: fits ? bytes(k*SLOT) : `Does not fit: ${bytes(free)} free`},
      h("input", {type: "radio", name: "size", value: k, checked: pick === k, disabled: !fits}), int(k));
  });
  let more = null;
  if (note) more = h("p", {class: "why", "data-key": "note"}, note.text, note.capacity > c.capacity && " The page shows it with the next reading.");
  else if (pick) {
    const last = i.net > 0 && i.ttf !== null ? ` At this rate they last ${dur(pick/i.net)}.` : "";
    more = [
      h("p", {class: "why", "data-key": "adds"}, `Adds a ring of ${int(pick)} slots and takes ${bytes(pick*SLOT)} of the ${bytes(free)} free. Unread messages stay in the present ring and are received first.${last}${i.noRecv ? " It still needs a receiver." : ""}`),
      !S.state.changes && h("p", {class: "why q", "data-key": "readonly"}, "This WebUI is read-only until its operator allows changes. Start it with ", flag("--allow-changes"), "."),
      h("p", {class: "why", "data-key": "buttons"}, h("button", {class: "btn", "data-a": "grow", disabled: !S.state.changes || S.growing}, "Grow to " + int(pick)), " ",
        h("button", {class: "btn alt", "data-a": "unpick"}, "Cancel"))];
  }
  return [h("div", {class: "size", "data-key": "size"}, h("span", null, "Grow to"), h("fieldset", null, h("legend", {class: "sr"}, "New number of slots"), options)), more];
}
function nextMessage(i){
  if (!(i.waiting > 0) || offline()) return null;
  const p = S.peek?.id === i.c.id ? S.peek : null;
  const button = h("p", {style: "margin-top:8px"}, h("button", {class: "btn alt", "data-a": "peek", disabled: p?.busy}, "Show contents"), " ",
    h("span", {class: "q"}, "Reading it here doesn’t take it from the queue."));
  let body = button;
  if (!S.state.contents) body = h("p", {class: "q", style: "margin-top:8px"}, "Showing contents is off. The operator can allow it with ", flag("--allow-contents"), ".");
  else if (p?.error) body = [h("p", {class: "why"}, p.error), button];
  else if (p?.message === null) body = [h("p", {class: "why"}, "Nothing is ready."), button];
  else if (p?.message) {
    const m = p.message, from = S.state.programs.find(x => x.pid === m.sender_pid);
    const sender = from ? `${progName(from)} (pid ${m.sender_pid})` : "process " + m.sender_pid;
    body = [h("p", {class: "why q"}, `${bytes(m.size)}, type ${m.message_type}, from ${sender}${m.is_hex ? ", shown in hex" : m.is_escaped ? ", other bytes as \\x codes" : ""}${m.is_cut ? ", only the beginning" : ""}`), h("pre", null, m.text)];
  }
  return h("div", {class: "sec", "data-key": "next"}, h("h2", null, "Next message"), body);
}
function minutes(){ return Math.round(HISTORY*S.state.interval_s/60); }
function detail(id){
  const i = S.info.get(id);
  if (!i) return h("div", {class: "none", "data-key": "gone"}, h("h1", null, "No channel " + (id < 0 ? "" : id)), h("p", null, "It was removed, or never existed."));
  const c = i.c, t = trouble(i), pick = !offline() && S.pick;
  const squares = n => n > 4096 ? "one square is " + int(n/4096) + " slots" : "";
  const taken = `${int(i.held)} of ${int(c.capacity)} slots taken`;
  const dt = (name, value, title) => h("div", null, h("dt", null, name), h("dd", {title}, value));
  const end = (label, list, r) => h("div", null, h("span", {class: "q"}, label), " ", people(list), h("br"), offline() ? "" : rate(r) + " a second");
  return h("div", {class: "d", "data-key": "d" + id},
    h("a", {class: "back", href: "#/channels"}, "All channels"),
    h("h1", null, h("bdi", null, chName(c)), c.name && h("span", null, "channel " + c.id)),
    t && h("p", {style: "margin-top:6px", "data-key": "trouble"}, h("span", {class: "hl " + (i.state === "full" ? "f" : "")}, t)),
    h("div", {class: "ends", "data-key": "ends"}, end("Sent by", i.senders, c.sent_rate), end("Received by", i.receivers, c.received_rate)),
    h("div", {class: "ring", "data-key": "ring"},
      h("canvas", {id: "r1", role: "img", "aria-label": taken}),
      h("p", {class: "cap"}, h("b", null, taken), h("span", {class: "q"},
        c.capacity > 4096 ? `One square is ${int(c.capacity/4096)} slots. ` : "", "Next write goes to slot " + int(c.tail % c.capacity))),
      i.old > 0 && h("p", {class: "why"}, `${int(i.old)} more ${i.old === 1 ? "message waits" : "messages wait"} in the old ring, and will be received first.`)),
    grow(i),
    pick ? h("div", {class: "ring", style: "margin-top:14px", "data-key": "preview"},
      h("canvas", {id: "r2", role: "img", "aria-label": `New ring of ${int(pick)} empty slots`}),
      h("p", {class: "cap"}, h("b", null, int(pick) + " new slots"), h("span", {class: "q"}, "Preview" + (squares(pick) && ", " + squares(pick))))) : null,
    h("div", {class: "sec", "data-key": "chart"}, h("h2", null, `Waiting, last ${minutes()} minutes`), h("div", {class: "chart", id: "hist", "data-own": true})),
    h("dl", {class: "facts sec", "data-key": "facts"},
      dt("Sent", short(c.tail), int(c.tail)), dt("Received", short(c.head), int(c.head)),
      dt("Lost", c.lost ? h("span", {class: "hl f"}, int(c.lost)) : "0"),
      dt("Slots repaired", int(c.repaired)), dt("Corrupt", int(c.corrupt)), dt("Ring", bytes(c.capacity*SLOT))),
    nextMessage(i));
}

/* ================= drawing ================= */
/* Repaints only if something that shows has changed. */
function canvas(cv, sig, width, height, paint){
  const dpr = devicePixelRatio || 1;
  sig = [sig, width, height, dpr, dark()].join();
  if (cv.sig === sig) return;
  cv.sig = sig;
  cv.width = width*dpr; cv.height = height*dpr; cv.style.height = height + "px";
  const g = cv.getContext("2d"), style = getComputedStyle(document.documentElement);
  g.scale(dpr, dpr);
  paint(g, name => style.getPropertyValue(name));
}
function ring(id, cap, from, count, colour){
  const cv = $("#" + id);
  if (!cv || !(cap > 0)) return;
  const cells = Math.min(cap, 4096), cols = cells > 1024 ? 128 : Math.min(64, cells), per = cap/cells;
  const W = cv.clientWidth, full = W/(cells > 1024 ? 128 : 64), size = Math.max(3, Math.min(full, 13)), gap = size > 7 ? 2 : 1;
  canvas(cv, [cap, from, count, colour], W, Math.ceil(Math.ceil(cells/cols)*size), (g, v) => {
    const off = v("--cell"), on = v(colour);
    for (let k = 0; k < cells; k++) {
      const a = Math.floor(k*per), d = (a - from + cap) % cap;
      g.fillStyle = count > 0 && (d < count || (per > 1 && (from - a + cap) % cap < per)) ? on : off;
      g.fillRect(k%cols*full, Math.floor(k/cols)*size, full-gap, size-gap);
    }
  });
}
function chart(i){
  const el = $("#hist"), c = i.c;
  const readings = S.history.id === c.id ? S.history.readings : [];
  const interval = S.state.interval_s*1000, latest = S.state.read_at_ms;
  const W = el.clientWidth, H = 96, top = 18, peak = readings.reduce((m, r) => Math.max(m, r[1]), 1);
  /* While some wait in the old ring, the number of waiting messages doesn't say how full this one is. */
  const near = !i.old && peak > c.capacity*.25 && peak <= c.capacity, max = near ? c.capacity : Math.max(8, 2**Math.ceil(Math.log2(peak*(peak > c.capacity ? 1 : 1.25))));
  /* The line leads to the top, so only when the top means full. */
  const fut = near && i.ttf !== null && i.ttf < 3600 && !offline(), X = fut ? W*.7 : W, bw = X/HISTORY, y = v => top + H - Math.min(1, v/max)*H;
  const colour = w => offline() ? "--line" : near && w >= c.capacity ? "--stop" : cls(i) === "w" ? "--warn" : "--ink";
  const bars = readings.map(([t, w, sent, got]) => {
    const x = (HISTORY - 1 - (latest - t)/interval)*bw;
    return x > -bw/2 && h("rect", {x: x.toFixed(1), y: y(w).toFixed(1), width: Math.max(1, bw-1).toFixed(1), height: (top+H-y(w)).toFixed(1), fill: `var(${colour(w)})`},
      h("title", null, `${clock(t)}: ${int(w)} waiting, ${rate(sent)} sent and ${rate(got)} received a second`));
  });
  const span = HISTORY*S.state.interval_s, end = fut ? Math.min(W, X + (W-X)*Math.min(1, i.ttf/(span*.43))) : 0;
  update(el, h("svg", {height: top+H+20, role: "img", "aria-label": `Waiting messages over ${minutes()} minutes, now ${int(i.waiting)}`},
    h("line", {x1: 0, x2: W, y1: top, y2: top, stroke: "var(--line)"}), h("text", {x: 0, y: 12}, near ? int(c.capacity) + ", full" : int(max)),
    bars,
    fut && h("path", {d: `M${X} ${y(i.waiting).toFixed(1)}L${end.toFixed(1)} ${end < W ? top : y(i.waiting + (c.capacity-i.waiting)*((span*.43)/i.ttf)).toFixed(1)}`, fill: "none", stroke: "var(--ink)", "stroke-width": 1.5, "stroke-dasharray": "3 3"}),
    fut && h("text", {x: Math.min(W-40, Math.max(X+48, end)), y: top+H+16, "text-anchor": "middle"}, "full in " + dur(i.ttf)),
    h("text", {x: 0, y: top+H+16}, `${minutes()} min ago`),
    h("text", {x: X, y: top+H+16, "text-anchor": "end"}, offline() ? clock(latest) : "now")));
}
/* The order of the rings in memory isn't known, so the parts follow each other by size. */
function parts(){
  const {used, size, channels} = S.state;
  const rings = Math.min(used, TABLES + channels.reduce((a, c) => a + c.capacity*SLOT, 0));
  return {used, size, rings, other: used - rings};
}
function map(){
  const cv = $("#map");
  if (!cv) return;
  const {used, size, rings} = parts();
  const cols = innerWidth < 900 ? 64 : 128, cells = 2048, W = cv.clientWidth, z = W/cols, height = Math.min(z, 9);
  const cell = b => b > 0 ? Math.min(cells, Math.max(1, Math.round(b/size*cells))) : 0;
  const a = cell(rings), b = cell(used);
  canvas(cv, [a, b, cols], W, Math.ceil(cells/cols*height), (g, v) => {
    for (let q = 0; q < cells; q++) {
      g.fillStyle = v(q < a ? "--ink" : q < b ? "--line" : "--cell");
      g.fillRect(q%cols*z, Math.floor(q/cols)*height, z-1, height-1);
    }
  });
}
function draw(){
  if (!S.state) return;
  const i = tab() === "channels" && S.info.get(current());
  if (i && $("#r1")) {
    const c = i.c, colour = offline() ? "--line" : i.state === "full" ? "--stop" : cls(i) === "w" ? "--warn" : "--ink";
    ring("r1", c.capacity, (c.tail - i.held) % c.capacity, i.held, colour);
    if (S.pick) ring("r2", S.pick, 0, 0, "--ink");
    chart(i);
  }
  map();
}

/* ================= programs and memory ================= */
function links(ids){
  if (!ids.length) return h("span", {class: "q"}, "nothing");
  return [ids.slice(0, 4).map((id, k) => [k > 0 && ", ", h("a", {href: "#/channel/" + id}, chNameOf(id))]), ids.length > 4 && ` and ${ids.length-4} more`];
}
function programs(pid){
  if (!S.state.programs.length) return h("div", {class: "page", "data-key": "programs"}, h("p", null, "No program has this region open."));
  const list = [...S.state.programs].sort((a,b) => (b.state === "dead") - (a.state === "dead") || progName(a).localeCompare(progName(b)) || a.pid - b.pid);
  const running = p => offline() ? "?" : p.state === "dead" ? h("span", {class: "hl f"}, "crashed") : p.state === "unknown" ? "can't tell" : dur((serverNow() - p.started_ms)/1000);
  return h("div", {class: "page", "data-key": "programs"}, h("table", null,
    h("thead", null, h("tr", null, h("th", null, "Program"), h("th", null, "Process"), h("th", null, "Sends to"), h("th", null, "Receives from"), h("th", {class: "n"}, "Running"))),
    h("tbody", null, list.map(p => h("tr", {class: pid === p.pid && "on", id: "p" + p.pid, "data-key": "p" + p.pid},
      h("td", null, h("b", {style: "overflow-wrap:anywhere"}, progName(p))), h("td", {"data-l": "Process"}, p.pid),
      h("td", {"data-l": "Sends to"}, links(p.sends)), h("td", {"data-l": "Receives from"}, links(p.receives)),
      h("td", {class: "n", "data-l": ""}, running(p)))))));
}
function memory(){
  const {used, size, other} = parts(), s = S.state.store;
  const list = [...S.state.channels].sort((a,b) => b.capacity - a.capacity || a.id - b.id).slice(0, 20);
  /* The store's numbers come from shared memory too: never make an endless number of squares. */
  const chunks = Math.min(1024, s.max ?? s.live);
  const usedText = `${bytes(used)} of ${bytes(size)} used`;
  const key = (text, colour) => h("span", null, colour !== null && h("i", {class: "sw", style: colour && "background:var(" + colour + ")"}), text);
  return h("div", {class: "page", "data-key": "memory"},
    h("h2", null, `Region: ${usedText}`),
    h("div", {style: "max-width:980px;margin-top:10px"}, h("canvas", {id: "map", role: "img", "aria-label": usedText})),
    h("p", {class: "keys"}, key(`One square is ${bytes(size/2048)}`, null), key("tables and rings", ""),
      key(`old rings and gaps: ${other > 0 ? bytes(other) + ", taken until the channel is removed" : "none"}`, "--line"), key("free", "--cell")),
    h("div", {class: "sec"}, h("h2", null, `Messages over 921 bytes: ${s.live}${s.max != null ? " of " + s.max : ""} chunks used`),
      h("div", {class: "store", role: "img", "aria-label": `${s.sealed} full chunks, ${s.live-s.sealed} being filled${s.max != null ? `, ${s.max-s.live} free` : ""}`},
        Array.from({length: chunks}, (_, k) => h("i", {class: k < s.sealed ? "s" : k < s.live ? "o" : false}))),
      h("p", {class: "q"}, `${bytes(s.chunk)} each. ${plural(s.unread, "message")} unread. ${bytes(s.used)} written: a chunk is freed a little after it is full and all of it has been read.`,
        s.max > 0 && s.live >= s.max-1 && [" ", h("span", {class: "hl"}, "Nearly full. Large sends fail when no chunk is free.")])),
    list.length > 0 && h("table", {class: "sec"},
      h("thead", null, h("tr", null, h("th", null, S.state.channels.length > 20 ? "Largest channels" : "Channel"), h("th", {class: "n"}, "Slots"), h("th", {class: "n"}, "Ring"))),
      h("tbody", null, list.map(c => h("tr", {"data-key": "m" + c.id}, h("td", null, h("a", {href: "#/channel/" + c.id}, chName(c))),
        h("td", {class: "n", "data-l": "Slots"}, int(c.capacity)), h("td", {class: "n", "data-l": "Ring"}, bytes(c.capacity*SLOT)))))));
}

/* ================= frame ================= */
const dark = () => S.theme ? S.theme === "dark" : matchMedia("(prefers-color-scheme:dark)").matches;
function age(){
  if (!S.state || S.state.read_at_ms == null) return "";
  const s = Math.max(0, Math.round((serverNow() - S.state.read_at_ms)/1000));
  return offline() ? `Last read ${dur(s)} ago` : `Read ${s} s ago, every ${S.state.interval_s} s`;
}
function bar(){
  const st = S.state, t = tab(), region = st ? st.region : "", read = st && st.read_at_ms != null;
  const link = (k, label, n) => h("a", {href: "#/" + k, "aria-current": t === k && "page"}, label, n != null && [" ", h("span", {class: "q"}, n)]);
  update($("#bar"),
    h("strong", {class: "cut", title: region && "Region " + region}, region),
    h("nav", {"aria-label": "Pages"}, link("channels", "Channels", read ? st.channels.length : null), link("programs", "Programs", read ? st.programs.length : null), link("memory", "Memory")),
    h("span", {class: "sp"}), h("span", {class: "q age", id: "age"}, age()),
    h("button", {class: "plain", "data-a": "theme"}, dark() ? "Light" : "Dark"));
}
function alarm(){
  const st = S.state, read = st && st.read_at_ms != null ? ` Everything here is from ${clock(st.read_at_ms)}.` : "";
  let text = "";
  if (S.down) text = "The WebUI isn’t answering." + read;
  else if (st?.status === "unreachable") text = `Can’t read ${st.region}. ${st.problem ? sentence(st.problem) : ""}${read} Trying again every ${st.interval_s} s.`;
  else if (st?.status === "waiting" && read) text = `There is no region named ${st.region} now.${read}`;
  update($("#alarm"), text ? h("p", {class: "alarm"}, text) : null);
}
const empty = (title, text, region, after) => h("div", {class: "page", "data-key": "empty"}, h("div", {class: "none"},
  h("h1", null, title), h("p", null, text), h("pre", null, "DMXP_REGION=" + region), after && h("p", {class: "why q"}, after)));
function main(){
  const st = S.state;
  if (!st) return null;
  if (st.read_at_ms == null) return st.status === "waiting"
    ? empty(`No region named ${st.region} yet`, "It appears here after a program opens it. Start a program that uses this region:", st.region, `This page looks again every few seconds.`)
    : null;
  const t = tab();
  if (t === "programs") return programs(+S.route.split("/")[1]);
  if (t === "memory") return memory();
  if (!st.channels.length) return empty("No channels yet", "A channel appears here after a program opens it to send or receive. Point one at this region:", st.region);
  const list = rows(), id = current(list);
  return h("div", {class: "split " + (S.route.startsWith("channel/") ? "open" : ""), "data-key": "channels"},
    left(list, id), h("section", {class: "right", "aria-label": "Selected channel"}, detail(id)));
}
function render(){
  const open = S.route.startsWith("channel/") && S.info.get(current());
  if (S.state) document.title = (open ? isolated(chName(open.c)) + " · " : "") + S.state.region + " · DMXP WebUI";
  bar(); alarm(); update($("#main"), main()); draw();
  pump();
}

/* ================= talking to the server ================= */
let busy = false, timer = 0, stateAt = 0, lastAsked = -1e9;

/* `status` 0: no usable answer. */
async function call(path, options){
  try {
    const res = await fetch(path, {...options, cache: "no-store", signal: AbortSignal.timeout(TIMEOUT)});
    let data = null;
    try { data = await res.json(); } catch {}
    return {status: res.ok && data === null ? 0 : res.status, data, date: Date.parse(res.headers.get("date"))};
  } catch { return {status: 0, data: null}; }
}
const failure = (r, what) => typeof r.data?.error === "string" ? sentence(r.data.error) : `${what} (status ${r.status}).`;

/* One request at a time: what the user asked for, then the state when it is due, then the history
   of the shown channel. */
function pump(){
  clearTimeout(timer);
  if (busy) return;
  let task = S.jobs.shift();
  if (!task) {
    if (document.hidden) return;
    const wait = stateAt - performance.now();
    if (wait <= 0) task = readState;
    else task = historyTask();
    if (!task) { timer = setTimeout(pump, wait); return; }
  }
  busy = true;
  task().finally(() => { busy = false; pump(); });
}
/* Never more than once a second. */
const askAfter = ms => { stateAt = Math.max(lastAsked + 1000, performance.now() + ms); };

async function readState(){
  lastAsked = performance.now();
  const r = await call("/api/state");
  if (r.status !== 200 || !Array.isArray(r.data?.channels)) {
    S.down = true;
    askAfter(RETRY);
  } else {
    S.down = false;
    /* The Date header has whole seconds. Small differences are not worth a jumping clock. */
    const skew = Number.isFinite(r.date) ? r.date + 500 - Date.now() : 0;
    if (Math.abs(skew - S.skew) > 2000) S.skew = Math.abs(skew) > 2000 ? skew : 0;
    take(r.data);
    const interval = r.data.interval_s*1000;
    if (r.data.status !== "ok") askAfter(Math.min(interval, RETRY));
    else {
      const due = r.data.read_at_ms + interval + 500 - serverNow();
      /* A late reading is asked for again, less often the later it is. */
      askAfter(due > 0 ? Math.min(due, interval + 500) : Math.min(interval, Math.max(2000, -due/2)));
    }
  }
  render();
}
function take(state){
  const shown = S.state ? current() : -1, name = S.info.get(shown)?.c.name;
  S.state = state;
  S.info = new Map(state.channels.map(c => [c.id, derive(c, state.programs)]));
  /* Another channel has this number now. */
  if (S.info.has(shown) && S.info.get(shown).c.name !== name) { S.pick = null; S.note = null; S.peek = null; }
  if (S.peek && S.info.get(S.peek.id)?.c.head !== S.peek.head) S.peek = null;
}
function historyTask(){
  const st = S.state;
  if (S.down || !st || st.read_at_ms == null || tab() !== "channels") return null;
  const id = current();
  const want = id + " " + st.read_at_ms;
  if (!S.info.has(id) || S.history.asked === want) return null;
  return async () => {
    S.history.asked = want;
    const r = await call(`/api/channels/${id}/history`);
    if (r.status === 200 && Array.isArray(r.data.readings)) { S.history.id = id; S.history.readings = r.data.readings; }
    draw();
  };
}
function askPeek(id){
  const peek = S.peek = {id, head: S.info.get(id).c.head, busy: true};
  S.jobs.push(async () => {
    const r = await call(`/api/channels/${id}/next`);
    if (S.peek !== peek) return; // another channel, or the message has been taken
    peek.busy = false;
    if (r.status === 200) peek.message = r.data.message;
    else peek.error = r.status ? failure(r, "The message couldn’t be read") : "The WebUI didn’t answer.";
    render();
  });
}
function askGrow(id, capacity){
  S.growing = true;
  S.jobs.push(async () => {
    const r = await call(`/api/channels/${id}/grow`, {method: "POST",
      headers: {"Content-Type": "application/json", "X-DMXP-WebUI": "1"}, body: JSON.stringify({capacity})});
    S.growing = false;
    if (current() === id) S.pick = null;
    const grown = r.status === 200 && r.data.capacity;
    S.note = {id, capacity: grown || 0, text: grown ? `Grown to ${int(grown)} slots.`
      : r.status ? "Not grown. " + failure(r, "The WebUI couldn’t grow the channel")
      : "The WebUI didn’t answer, so it isn’t known whether the channel grew."};
    $("#live").textContent = S.note.text;
    askAfter(0);
    render();
  });
}

/* ================= what the user does ================= */
/* Stay with the channel being worked on, even if the list is sorted anew. */
function pin(){
  const id = current();
  if (!S.route.startsWith("channel/")) { S.route = "channel/" + id; history.replaceState(null, "", "#/" + S.route); }
  return id;
}
document.addEventListener("input", e => {
  if (e.target.id === "q") S.q = e.target.value;
  else if (e.target.id === "bad") S.bad = e.target.checked;
  else if (e.target.name === "size") { S.pick = +e.target.value; S.note = null; pin(); }
  else return;
  render();
});
document.addEventListener("click", e => {
  const a = e.target.closest("[data-a]")?.dataset.a;
  if (!a) return;
  if (a === "theme") document.documentElement.dataset.theme = S.theme = dark() ? "light" : "dark";
  if (a === "unpick") S.pick = null;
  if (a === "peek") askPeek(pin());
  if (a === "grow" && !S.growing && S.pick) askGrow(pin(), S.pick);
  render();
});
document.addEventListener("keydown", e => {
  const f = document.activeElement;
  if (e.key === "/" && !/INPUT|SELECT/.test(f.tagName) && $("#q")) { e.preventDefault(); $("#q").focus(); }
  if (/^Arrow(Up|Down)$/.test(e.key) && f?.classList.contains("ch")) {
    const n = e.key === "ArrowDown" ? f.nextElementSibling : f.previousElementSibling;
    if (n) { e.preventDefault(); n.focus(); if (innerWidth > 900) location.replace(n.href); }
  }
});
let listAt = 0;
function route(){
  const was = S.route, before = S.state ? current() : -1;
  S.route = location.hash.replace(/^#\/?/, "");
  /* On a phone the whole page scrolls: every view opens at its top, going back to the list returns
     to the row. */
  const phone = innerWidth <= 900, isList = r => r === "" || r === "channels";
  if (phone && was !== S.route && isList(was)) listAt = scrollY;
  const id = S.state ? current() : -1;
  if (id !== before) { S.pick = null; S.note = null; S.peek = null; }
  render();
  const right = $(".right");
  if (right && id !== before) right.scrollTop = 0;
  if (phone && was !== S.route) scrollTo(0, isList(S.route) ? listAt : 0);
}
addEventListener("hashchange", route);
addEventListener("resize", draw);
matchMedia("(prefers-color-scheme:dark)").addEventListener("change", render);
document.addEventListener("visibilitychange", () => { if (!document.hidden) { askAfter(0); pump(); } });
setInterval(() => { const el = $("#age"), text = age(); if (el && el.textContent !== text) el.textContent = text; }, 1000);
route();
})();
