// Checks the page in a real headless Chrome against dev/mock.mjs. About a minute.
//   node dev/check.mjs [folder for screenshots] [--mockup: also the same screens of the mock-up]
import {spawn} from "node:child_process";
import {mkdtemp, mkdir, readFile, rm, writeFile} from "node:fs/promises";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {fileURLToPath, pathToFileURL} from "node:url";

const CHROME = process.env.CHROME || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const here = fileURLToPath(new URL(".", import.meta.url));
const mockup = pathToFileURL(join(here, "../docs/design/mockup.html")).href;
const tmp = await mkdtemp(join(tmpdir(), "webui-check-"));
const withMockup = process.argv.includes("--mockup");
const shots = process.argv.slice(2).find(a => !a.startsWith("--")) || join(tmp, "shots");
await mkdir(shots, {recursive: true});
const sleep = ms => new Promise(r => setTimeout(r, ms));
const started = new Set();
let failures = 0;
const check = (ok, what) => { if (!ok) failures++; console.log((ok ? "  ok   " : "  FAIL ") + what); };

/* ---- the mock server ---- */
async function mock(scenario, port = 0, ...flags) {
  const child = spawn(process.execPath, [join(here, "mock.mjs"), scenario, String(port), ...flags], {stdio: ["ignore", "pipe", "inherit"]});
  started.add(child);
  const line = await new Promise((resolve, reject) => { child.stdout.once("data", d => resolve(String(d))); child.once("exit", () => reject(new Error("mock stopped"))); });
  const url = line.split(" ")[0];
  return {url, port: new URL(url).port, stop: () => stop(child),
    control: body => fetch(url + "_mock", body && {method: "POST", body: JSON.stringify(body)}).then(r => r.json())};
}
async function stop(child) {
  if (child.exitCode === null && child.signalCode === null) { child.kill(); await new Promise(r => child.once("exit", r)); }
  started.delete(child);
}

/* ---- Chrome, driven over its debugging protocol ---- */
const chrome = spawn(CHROME, ["--headless=new", "--remote-debugging-port=0", "--user-data-dir=" + join(tmp, "profile"), "--no-first-run", "--hide-scrollbars", "about:blank"], {stdio: "ignore"});
started.add(chrome);
let address;
for (let i = 0; i < 100 && !address; i++) {
  await sleep(100);
  try { const [port, path] = (await readFile(join(tmp, "profile", "DevToolsActivePort"), "utf8")).split("\n"); address = `ws://127.0.0.1:${port}${path}`; } catch {}
}
if (!address) throw new Error("Chrome did not start");
const socket = new WebSocket(address);
await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
let serial = 0;
const waiting = new Map(), listeners = new Map();
socket.onmessage = e => {
  const m = JSON.parse(e.data);
  if (m.id) { const w = waiting.get(m.id); waiting.delete(m.id); m.error ? w.reject(new Error(m.error.message)) : w.resolve(m.result); }
  else listeners.get(m.sessionId)?.(m);
};
const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => { waiting.set(++serial, {resolve, reject}); socket.send(JSON.stringify({id: serial, method, params, sessionId})); });

async function open(url, {width = 1440, height = 900, scheme = "light"} = {}) {
  const {targetId} = await send("Target.createTarget", {url: "about:blank"});
  const {sessionId} = await send("Target.attachToTarget", {targetId, flatten: true});
  const cdp = (method, params) => send(method, params, sessionId);
  const problems = [];
  listeners.set(sessionId, ({method, params}) => {
    if (method === "Runtime.exceptionThrown") problems.push(params.exceptionDetails.exception?.description || params.exceptionDetails.text);
    if (method === "Runtime.consoleAPICalled") problems.push("console: " + params.args.map(a => a.value ?? a.description).join(" "));
    if (method === "Log.entryAdded" && params.entry.level !== "verbose") problems.push(params.entry.source + ": " + params.entry.text);
  });
  await cdp("Runtime.enable"); await cdp("Log.enable"); await cdp("Page.enable");
  await cdp("Page.addScriptToEvaluateOnNewDocument", {source: "window.violations=[];addEventListener('securitypolicyviolation',e=>violations.push(e.violatedDirective))"});
  const size = async (width, height, scheme) => {
    await cdp("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: false});
    await cdp("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
  };
  await size(width, height, scheme);
  await cdp("Page.navigate", {url});
  const js = async expression => {
    const r = await cdp("Runtime.evaluate", {expression, returnByValue: true, awaitPromise: true});
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  };
  const until = async (expression, ms = 8000) => {
    for (const end = Date.now() + ms; Date.now() < end; await sleep(100)) if (await js(expression).catch(() => false)) return true;
    return false;
  };
  const key = async (key, code, keyCode, text) => {
    await cdp("Input.dispatchKeyEvent", {type: "keyDown", key, code, windowsVirtualKeyCode: keyCode, text});
    await cdp("Input.dispatchKeyEvent", {type: "keyUp", key, code, windowsVirtualKeyCode: keyCode});
  };
  return {js, until, key, size, problems, go: url => cdp("Page.navigate", {url}), type: text => cdp("Input.insertText", {text}),
    shot: async name => { await sleep(150); const {data} = await cdp("Page.captureScreenshot", {format: "png"}); await writeFile(join(shots, name + ".png"), Buffer.from(data, "base64")); },
    close: () => { listeners.delete(sessionId); return send("Target.closeTarget", {targetId}); }};
}
const loaded = "!!document.querySelector('#main > *')";
const text = sel => `(document.querySelector(${JSON.stringify(sel)})?.textContent ?? '')`;
const click = sel => `document.querySelector(${JSON.stringify(sel)}).click()`;
const sideways = "document.documentElement.scrollWidth - innerWidth";
async function clean(page, what, expected = /^$/) {
  const left = page.problems.filter(p => !expected.test(p));
  const violations = await page.js("window.violations");
  check(!left.length && !violations.length, `${what}: console clean, no CSP violations ${left.concat(violations).join(" | ")}`);
}

try {
  console.log("Screens");
  const sizes = [[1440, 900], [1024, 768], [390, 844]];
  const views = {filling: ["channel/20"], healthy: [""], crashed: ["channel/1", "programs", "memory"], empty: [""], unreachable: ["channel/20"],
    waiting: [""], many: ["channel/7", "channel/3", "memory", "programs"], new: ["channel/20"], grown: ["channel/20", "memory", "programs"], hostile: ["channel/1", "channel/255", "programs", "memory"],
    typo: ["channel/254"]};
  const same = {filling: "filling", healthy: "healthy", crashed: "crashed", empty: "empty", unreachable: "offline", many: "many"};
  for (const [scenario, routes] of Object.entries(views)) {
    const server = await mock(scenario);
    const page = await open(server.url);
    await page.until(loaded);
    const wide = [];
    for (const route of routes) for (const [w, h] of sizes) for (const scheme of ["light", "dark"]) {
      await page.size(w, h, scheme);
      await page.js(`location.hash = "#/${route}"`);
      await sleep(120);
      if (await page.js(sideways) > 0) wide.push(`${route}@${w}`);
      /* On a phone the list is a view of its own. */
      const name = `${scenario}-${(route || "list").replace("/", "")}-${w}-${scheme}`;
      await page.shot(name);
    }
    if (routes[0].startsWith("channel")) { await page.size(390, 844, "light"); await page.js("location.hash='#/channels'"); await page.shot(`${scenario}-list-390-light`); }
    check(!wide.length, `${scenario}: no sideways scrolling ${wide.join(" ")}`);
    await clean(page, scenario);
    await page.close(); await server.stop();
    if (withMockup && same[scenario]) {
      const ref = await open("about:blank");
      for (const route of routes) for (const [w, h] of sizes) for (const scheme of ["light", "dark"]) {
        await ref.size(w, h, scheme);
        await ref.go(`${mockup}#/${route}?s=${same[scenario]}`);
        await sleep(200);
        await ref.js("scrollTo(0, 0)");
        await ref.shot(`mockup-${scenario}-${(route || "list").replace("/", "")}-${w}-${scheme}`);
      }
      await ref.close();
    }
  }

  console.log("Search, keys and updates");
  {
    const server = await mock("many", 0, "--interval=2");
    const page = await open(server.url);
    await page.until(loaded);
    check(await page.js("document.querySelectorAll('.ch').length") === 256, "256 channels are listed");
    await page.key("/", "Slash", 191, "/");
    check(await page.js("document.activeElement.id") === "q", "/ goes to the search field");
    await page.type("billing");
    const before = await page.js("document.querySelectorAll('.ch').length");
    check(before > 0 && before < 256, `search narrows the list (${before})`);
    await page.js("window.field = document.querySelector('#q'); field.setSelectionRange(2, 4); window.row = document.querySelector('.ch'); window.age0 = document.querySelector('.log').textContent");
    const reads = async () => (await server.control()).requests.filter(r => r.path === "/api/state");
    const n = (await reads()).length;
    await sleep(4500);
    const after = await reads();
    check(after.length > n, "the state is read again");
    check(after.every((r, i) => !i || r.at - after[i-1].at >= 990), "never more than once a second");
    check(after.length <= n + 4, `about once per interval (${after.length - n} in 4.5 s)`);
    check(await page.js("document.activeElement === field && field.value === 'billing' && field.selectionStart === 2 && field.selectionEnd === 4"), "search keeps focus, text and cursor over an update");
    check(await page.js("row.isConnected"), "rows stay the same elements");
    await page.js("field.value=''; field.dispatchEvent(new Event('input', {bubbles: true})); document.querySelector('.list').scrollTop = 900");
    await sleep(2500);
    const at = await page.js("document.querySelector('.list').scrollTop");
    check(at === 900, `list keeps its scroll position (${at})`);
    const t = await page.js("(() => { const t = performance.now(); for (let i = 0; i < 10; i++) field.dispatchEvent(new Event('input', {bubbles: true})); return (performance.now() - t)/10; })()");
    check(t < 100, `drawing 256 channels takes ${t.toFixed(0)} ms`);
    await page.js("document.querySelector('.list').scrollTop = 0; document.querySelector('.ch').focus()");
    const first = await page.js("document.activeElement.dataset.id");
    await page.key("ArrowDown", "ArrowDown", 40);
    await sleep(200);
    const second = await page.js("document.activeElement.dataset.id");
    check(second !== first && await page.js(`location.hash === '#/channel/${second}' && document.querySelector('.ch[aria-current]').dataset.id === '${second}'`), "arrow down selects the next channel");
    await sleep(2500);
    check(await page.js("document.activeElement.dataset.id") === second, "the row keeps focus over an update");
    await page.key("ArrowUp", "ArrowUp", 38); await sleep(200);
    check(await page.js("document.activeElement.dataset.id") === first, "arrow up goes back");
    await page.js(click("#bad"));
    check(await page.js("document.querySelectorAll('.ch').length") < 20, "only problems");
    const theme = await page.js("(() => { document.querySelector('[data-a=theme]').click(); return document.documentElement.dataset.theme; })()");
    check(theme === "dark", "theme button");
    /* A hidden tab asks nothing. */
    await page.js("Object.defineProperty(document, 'hidden', {configurable: true, get: () => true})");
    await sleep(2500);
    const quiet = (await reads()).length;
    await sleep(3000);
    check((await reads()).length === quiet, "nothing is asked while the tab is hidden");
    await page.js("delete document.hidden; document.dispatchEvent(new Event('visibilitychange'))");
    await sleep(500);
    check((await reads()).length > quiet, "asked again when it becomes visible");
    await clean(page, "many");
    await page.close(); await server.stop();
  }

  console.log("Phone");
  {
    const server = await mock("many");
    const page = await open(server.url + "#/channels", {width: 390, height: 844});
    await page.until(loaded);
    await page.js("scrollTo(0, 2000); document.querySelectorAll('.ch')[45].click()");
    await sleep(200);
    check(await page.js("scrollY === 0 && !!document.querySelector('.split.open')"), "a channel opens at its top");
    await page.js(click(".back")); await sleep(200);
    check(await page.js("scrollY") === 2000, "going back returns to the same place in the list");
    await page.js("location.hash = '#/programs'"); await sleep(200);
    check(await page.js("scrollY") === 0, "other pages open at their top");
    await clean(page, "phone");
    await page.close(); await server.stop();
  }

  console.log("Server goes away and comes back");
  {
    let server = await mock("filling", 0, "--interval=2");
    const page = await open(server.url + "#/channel/20");
    await page.until(loaded);
    await server.stop();
    check(await page.until(`${text("#alarm")}.startsWith('The WebUI isn’t answering. Everything here is from ')`), "red line when the server is gone");
    check(await page.js(`${text("#age")}.startsWith('Last read ') && document.querySelector('.ch .r').textContent === '?' && !document.querySelector('.size')`), "old numbers are marked as old");
    await page.shot("down-1440-light");
    server = await mock("filling", server.port, "--interval=2");
    check(await page.until(`${text("#alarm")} === '' && ${text("#age")}.startsWith('Read ')`, 12000), "the line goes when the server is back");
    await clean(page, "restart", /network: Failed to load resource/);
    await page.close(); await server.stop();
  }

  console.log("Growing");
  {
    const server = await mock("filling", 0, "--changes", "--interval=2");
    const page = await open(server.url + "#/channel/20");
    await page.until(loaded);
    const pick = v => page.js(click(`[name=size][value="${v}"]`));
    await pick(4096);
    check(await page.js(`!!document.querySelector('#r2') && ${text(".right")}.includes('Adds a ring of 4,096 slots')`), "choosing a size shows the second ring");
    await page.js("document.querySelector('[name=size][value=\"4096\"]').focus()");
    await sleep(2600);
    check(await page.js("!!document.querySelector('#r2') && document.activeElement.value === '4096' && document.activeElement.checked"), "choice and focus stay over an update");
    await page.shot("grow-chosen-1440-light");
    await server.control({growth: "refused"});
    await page.js(click("[data-a=grow]"));
    check(await page.until(`${text(".why")}.startsWith('Not grown. Messages from before')`), "refused: the server's sentence");
    await page.shot("grow-refused-1440-light");
    await server.control({growth: "error"});
    await pick(4096); await page.js(click("[data-a=grow]"));
    check(await page.until(`${text(".why")}.includes('status 500')`), "server error is shown");
    await server.control({growth: "ok"});
    await pick(2048);
    const posts = async () => (await server.control()).requests.filter(r => r.method === "POST").length;
    const n = await posts();
    await page.js("(() => { const b = document.querySelector('[data-a=grow]'); b.click(); document.querySelector('[data-a=grow]')?.click(); b.click(); })()");
    check(await page.until(`${text(".right")}.includes('Grown to 2,048 slots.')`), "grown: says what happened");
    check(await posts() === n + 1, "sent once");
    check(await page.until(`${text(".cap")}.includes('of 2,048 slots')`) && await page.js(`${text("#live")}.startsWith('Grown to 2,048')`), "the state is read again, and announced");
    check(await page.js(`${text(".cap")}.startsWith('0 of 2,048 slots taken') && /\\d+ more messages wait in the old ring/.test(${text(".right")})`), "the new ring is empty, the messages are in the old one");
    await page.shot("grow-done-1440-light");
    await clean(page, "growing", /status of (409|500)/);
    await page.close(); await server.stop();
  }
  {
    const server = await mock("grown");
    const page = await open(server.url + "#/channel/20");
    await page.until(loaded);
    check(await page.js(`${text(".cap")}.startsWith('1,276 of 2,048 slots taken') && ${text(".right")}.includes('1,024 more messages wait in the old ring')`), "after a growth: what is in which ring");
    await clean(page, "two rings");
    await page.close(); await server.stop();
  }
  {
    const server = await mock("filling");
    const page = await open(server.url + "#/channel/20");
    await page.until(loaded);
    await page.js(click('[name=size][value="4096"]'));
    check(await page.js(`document.querySelector('[data-a=grow]').disabled && ${text(".right")}.includes('--allow-changes')`), "read-only: disabled button and why");
    check(await page.js(`${text(".right")}.includes('--allow-contents') && !document.querySelector('[data-a=peek]')`), "contents off: one line, no button");
    await page.shot("grow-readonly-1440-light");
    await clean(page, "read-only");
    await page.close(); await server.stop();
  }

  console.log("Contents");
  {
    const server = await mock("filling", 0, "--contents", "--interval=2");
    const page = await open(server.url + "#/channel/20");
    await page.until(loaded);
    const asked = async () => (await server.control()).requests.filter(r => r.path.endsWith("/next")).length;
    check(await asked() === 0, "nothing is read before the button is pressed");
    await page.js(click("[data-a=peek]"));
    check(await page.until(`${text(".right pre")}.includes('web-3')`), "the message is shown");
    check(await page.js(`${text(".right")}.includes('type 0, from metrics-agent (pid 4108)')`), "with size, type and sender");
    await page.shot("contents-1440-light");
    await sleep(2500);
    check(await page.js("!!document.querySelector('.right pre')"), "kept while the message is still next");
    await page.js(click('.ch[data-id="1"]')); await sleep(200);
    await page.js(click('.ch[data-id="20"]')); await sleep(200);
    check(await page.js("!document.querySelector('.right pre')"), "forgotten after another channel");
    await page.js(click('.ch[data-id="1"]')); await page.until("!!document.querySelector('[data-a=peek]')");
    await page.js(click("[data-a=peek]")); await page.until("!!document.querySelector('.right pre')");
    check(await page.until("!document.querySelector('.right pre')", 5000), "forgotten when the head has moved");
    await clean(page, "contents");
    await page.close(); await server.stop();
  }

  console.log("Names");
  {
    const server = await mock("typo", 0, "--contents", "--interval=2");
    const page = await open(server.url + "#/channel/254");
    await page.until(loaded);
    const says = id => page.js(text(`.ch[data-id="${id}"] .say`));
    check(await says(255) === "Nobody receives", "messages wait and nobody receives");
    check(await says(254) === "Nobody has ever sent" && await says(1) === "Nobody has ever sent", "somebody receives and nobody has ever sent");
    check(await says(253) === "" && await says(252) === "", "no word about a sender that is there, or a channel without users");
    check(await page.js(`${text(".hl")} === 'Nobody has ever sent' && ${text("h1")} === 'jbos' + 'channel 254'`), "the channel's own view says so too");
    check(await page.js("[...document.querySelectorAll('.ch')].slice(0, 3).map(r => r.dataset.id).join() === '255,1,254'"), "both are at the top of the list");
    await page.js(click("#bad"));
    check(await page.js("document.querySelectorAll('.ch').length") === 3, "and among the problems");
    await page.js(click("#bad"));
    check(await page.js("document.title") === "jbos · trio-test · DMXP WebUI", "the title has the name");
    await page.js("location.hash = '#/channel/1'"); await sleep(150);
    check(await page.js(`document.title === 'channel 1 · trio-test · DMXP WebUI' && ${text("h1")} === 'channel 1'`), "a channel with only a number");
    await page.js("location.hash = '#/memory'"); await sleep(150);
    check(await page.js("document.title") === "trio-test · DMXP WebUI", "other pages have the region's name");
    await page.js("location.hash = '#/channel/255'"); await sleep(150);
    await page.js(click("[data-a=peek]")); await page.until("!!document.querySelector('.right pre')");
    await page.js(click('[name=size][value="2048"]'));
    await server.control({rename: [255, "mail 2"]});
    check(await page.until(`${text("h1")}.startsWith('mail 2')`) && await page.js("!document.querySelector('.right pre') && !document.querySelector('#r2')"),
      "another channel with the same number: message and chosen size are forgotten");
    await clean(page, "names");
    await page.close(); await server.stop();
  }

  console.log("Untrusted text");
  {
    const server = await mock("hostile", 0, "--contents");
    const page = await open(server.url + "#/channel/1");
    await page.until(loaded);
    await page.js(click("[data-a=peek]")); await page.until("!!document.querySelector('.right pre')");
    for (const route of ["channel/1", "channel/253", "programs", "memory"]) { await page.js(`location.hash='#/${route}'`); await sleep(150); }
    await page.js("location.hash='#/channel/1'"); await sleep(150);
    check(await page.js(`!window.pwned && !document.querySelector('#main script, #main img, .bar b') && ${text("h1")}.startsWith('<script>')`), "hostile names stay text");
    await page.js("location.hash='#/channel/253'"); await sleep(150);
    check(await page.js(`${text("h1 bdi")} === '<img src=x onerror=alert(1)>' && document.title.startsWith('<img src=x onerror=alert(1)> · ')`), "markup in a name is shown as it is");
    await page.js("location.hash='#/channel/20'"); await sleep(150);
    check(await page.js("document.title.startsWith('\\u2068gpj.exe') && document.title.includes('\\u2069 · ')"), "a name can't turn the title around");
    check(await page.js("(() => { const n = document.querySelector('h1 bdi').getBoundingClientRect(), c = document.querySelector('h1 span').getBoundingClientRect(); return c.left >= n.right && document.querySelector('h1 span').textContent === 'channel 20'; })()"), "nor the number next to it");
    check(await page.js("new Set([255, 254, 2].map(id => document.querySelector(`.ch[data-id='${id}'] .nm`).parentNode.offsetHeight)).size === 1"), "long names and right-to-left ones take one line in the list");
    await clean(page, "hostile");
    await page.close(); await server.stop();
  }

  console.log("Nothing there yet");
  {
    const server = await mock("waiting");
    const page = await open(server.url);
    await page.until(loaded);
    check(await page.js(`${text("h1")} === 'No region named trio-test yet' && ${text("#alarm")} === ''`), "waiting: says what to do");
    await page.close(); await server.stop();
  }
} finally {
  socket.close();
  for (const child of [...started]) await stop(child);
  await rm(join(tmp, "profile"), {recursive: true, force: true, maxRetries: 5});
}
console.log(`${failures ? failures + " FAILED" : "All passed"}. Screenshots: ${shots}`);
process.exitCode = failures ? 1 : 0;
