// Play the worked example (session.mjs) against a real `spine serve`, then write:
//   - the example ledger (examples/notes-sync/docs/spec/), and
//   - the README demo (docs/demo.gif), from screenshots of the real UI.
//
// Agent steps go through the `spine` CLI; the user's rulings are clicked in headless Chromium.
// No display is needed. Usage, from the repository root:
//
//   cargo build --release
//   npm ci --prefix scripts/demo
//   node scripts/demo/record.mjs [--spine target/release/spine] [--no-gif] [--frames <dir>]
//
// Chromium comes from Playwright (`npx --prefix scripts/demo playwright-core install chromium`;
// on Linux it needs the libraries `npx playwright install-deps chromium` lists).

import { chromium } from "playwright-core";
import { PNG } from "pngjs";
import gifenc from "gifenc";
import { execFileSync, spawn } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as S from "./session.mjs";

const { GIFEncoder, quantize, applyPalette } = gifenc;
const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const argv = process.argv.slice(2);
const opt = (name, dflt) => { const i = argv.indexOf(name); return i < 0 ? dflt : argv[i + 1]; };
const BIN = resolve(REPO, opt("--spine", "target/release/spine"));
const GIF = resolve(REPO, opt("--gif", "docs/demo.gif"));
const EXAMPLE = resolve(REPO, opt("--example", "examples/notes-sync"));
const WANT_GIF = !argv.includes("--no-gif");
const FRAMES = opt("--frames", null); // also save each frame as a PNG here, for review
const VIEWPORT = { width: 1080, height: 800 };

if (!existsSync(BIN)) throw new Error(`no spine binary at ${BIN}: run \`cargo build --release\` first, or pass --spine`);

const root = mkdtempSync(join(tmpdir(), "spine-demo-"));
mkdirSync(join(root, ".git"));

/** Run the CLI and parse its JSON stdout; a non-zero exit throws with its stderr. */
function spine(...args) {
  const out = execFileSync(BIN, [...args, "--root", root], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
  return JSON.parse(out);
}
/** One agent command; returns the ids it assigned. */
function agent(cmd) {
  const r = spine("do", "--json", JSON.stringify(cmd));
  return r.results.flatMap(x => x.assigned || []);
}

/** Start `spine serve` and resolve with its first stdout object (it carries the one-time link). */
function serve() {
  const child = spawn(BIN, ["serve", "--root", root, "--status", "off"], { stdio: ["ignore", "pipe", "inherit"] });
  return new Promise((ok, fail) => {
    let buf = "";
    child.on("exit", code => fail(new Error(`spine serve exited ${code}`)));
    child.stdout.on("data", d => {
      buf += d;
      const end = buf.indexOf("\n}\n");
      if (end >= 0) ok({ child, info: JSON.parse(buf.slice(0, end + 2)) });
    });
  });
}

const frames = [];
async function shot(page, holdMs) {
  if (WANT_GIF) frames.push({ png: await page.screenshot(), delay: holdMs });
}
/** Wait until the page has caught up with the log (the UI repaints on every server push) and
 * no toast is showing. */
async function settle(page) {
  await page.waitForTimeout(400);
  await page.locator("#toast.hidden").waitFor({ state: "attached" });
}

function writeGif(path) {
  const gif = GIFEncoder();
  for (const f of frames) {
    const { width, height, data } = PNG.sync.read(f.png);
    const palette = quantize(data, 256);
    gif.writeFrame(applyPalette(data, palette), width, height, { palette, delay: f.delay });
  }
  gif.finish();
  if (FRAMES) {
    mkdirSync(FRAMES, { recursive: true });
    frames.forEach((f, i) => writeFileSync(join(FRAMES, `frame-${String(i).padStart(2, "0")}.png`), f.png));
  }
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, gif.bytes());
}

let server;
let browser;
try {
  agent(S.draft);
  server = await serve();
  browser = await chromium.launch();
  const page = await (await browser.newContext({ viewport: VIEWPORT, colorScheme: "light" })).newPage();
  await page.goto(server.info.url);
  await page.waitForFunction(() => !/Connecting|No key/.test(document.getElementById("agentText").textContent));
  await settle(page);
  await shot(page, 2600); // Seed: the drafted boundary and ranked properties

  agent({ type: "set_phase", to: "adversary" });
  for (const sc of S.scenarios) {
    const [traceId] = agent(sc.trace);
    await page.locator("h1.scn-title", { hasText: sc.trace.title }).waitFor();
    await settle(page);
    if (sc.frames) await shot(page, 3400);
    await page.keyboard.press(String(sc.ruling.option + 1));
    if (sc.ruling.text) {
      await page.fill("#rulingText", sc.ruling.text);
    }
    if (sc.frames) await shot(page, sc.ruling.text ? 2600 : 1400);
    await page.locator("button.primary", { hasText: "Rule" }).click();
    await page.locator("#toast", { hasText: "Ruling sent" }).waitFor();
    // The agent picks the ruling up and records what it implies.
    spine("inbox", "--claim");
    const ids = sc.items.flatMap(it => agent({ type: "record_item", trace_id: traceId, ...it }));
    agent({ type: "resolve_trace", trace_id: traceId, items: ids });
    await settle(page);
    if (sc === S.scenarios[0]) await shot(page, 2600); // the ruling became C1
  }

  agent(S.growState);
  agent(S.resolveM1);
  agent({ type: "set_phase", to: "audit" });
  agent(S.hostContracts);
  agent({ type: "set_phase", to: "persist" });
  spine("render");
  await settle(page);
  await shot(page, 2400); // Persist: the frozen spec

  await page.evaluate(() => setView("ledger")); // eslint-disable-line no-undef
  await settle(page);
  await shot(page, 3600);
  // Every item is still at the evidence floor (nothing was model-checked), so the matrix would be
  // empty: show the constraints, each with the story that produced it, instead.
  await page.click("#theme");
  await page.evaluate(() => document.getElementById("sec-C").scrollIntoView());
  await settle(page);
  await shot(page, 4200);

  const spec = join(EXAMPLE, "docs", "spec");
  mkdirSync(spec, { recursive: true });
  for (const f of ["ledger.events.jsonl", "ledger.md"]) copyFileSync(join(root, "docs", "spec", f), join(spec, f));
  console.log(`example ledger: ${spec}`);
  if (WANT_GIF) {
    writeGif(GIF);
    console.log(`demo: ${GIF} (${frames.length} frames)`);
  }
} finally {
  await browser?.close();
  if (server) {
    server.child.removeAllListeners("exit");
    spine("stop");
  }
  rmSync(root, { recursive: true, force: true });
}
