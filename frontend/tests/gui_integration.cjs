// GUI integration test: the app running in jsdom, talking to the real backend and engine.
//
//   1. Build the engine and start the backend:   cd backend && cargo run --release
//   2. cd frontend && npm install --no-save jsdom && npm run test:gui
//
// jsdom is not a real browser: this checks behaviour (what the app sends, shows and when), not
// layout or appearance. The backend must be listening on 127.0.0.1:8787.
let JSDOM;
try {
  ({ JSDOM } = require("jsdom"));
} catch {
  console.error("jsdom is not installed. Run: npm install --no-save jsdom");
  process.exit(2);
}
const fs = require("fs");
const path = require("path");

const bundle = fs.readFileSync(path.join(__dirname, ".build", "app.js"), "utf8");
const requests = [];
let failures = 0;
const check = (name, ok, detail = "") => {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${ok ? "" : "  -> " + detail}`);
  if (!ok) failures++;
};
const sleep = ms => new Promise(r => setTimeout(r, ms));
async function until(fn, what, ms = 20000) {
  const t = Date.now();
  while (Date.now() - t < ms) { if (fn()) return true; await sleep(100); }
  console.log(`TIMEOUT waiting for: ${what}`);
  return false;
}

(async () => {
  const dom = new JSDOM(`<!doctype html><html><body><div id="app"></div></body></html>`, {
    url: "http://127.0.0.1:5173/", runScripts: "outside-only", pretendToBeVisual: true
  });
  const { window } = dom;
  const doc = window.document;

  // Browser APIs jsdom lacks: fetch (recorded) and <dialog>.
  window.fetch = async (url, opts) => {
    if (opts && opts.body) requests.push({ url: String(url), body: JSON.parse(opts.body) });
    return fetch(url, opts);
  };
  window.HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  window.HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); this.dispatchEvent(new window.Event("close")); };
  Object.defineProperty(window.HTMLDialogElement.prototype, "open", { get() { return this.hasAttribute("open"); } });
  window.prompt = () => "q";

  window.eval(bundle);
  const $ = id => doc.getElementById(id);
  const select = $("difficulty");

  // --- startup ---
  check("connects to the backend", await until(() => $("connection").textContent === "Engine connected", "connection"));
  check("difficulty selector is enabled with 25 levels", await until(() => !select.disabled && select.options.length === 25, "levels"), `disabled=${select.disabled} options=${select.options.length}`);
  const groups = [...select.querySelectorAll("optgroup")].map(g => g.label);
  check("levels are grouped Beginner/Intermediate/Advanced/Expert", JSON.stringify(groups) === '["Beginner","Intermediate","Advanced","Expert"]', JSON.stringify(groups));
  check("default difficulty is Maximum", select.options[select.selectedIndex].textContent === "Maximum (full strength)", select.options[select.selectedIndex].textContent);
  check("note says full engine strength", $("difficulty-note").textContent === "Full engine strength", $("difficulty-note").textContent);
  check("opponent label shows Maximum", $("opponent-label").textContent.endsWith("· Maximum"), $("opponent-label").textContent);

  // --- choose Beginner 800 before the game starts: applies immediately ---
  const idx800 = [...select.options].findIndex(o => o.textContent === "Beginner 800");
  select.value = String(idx800);
  select.dispatchEvent(new window.Event("change"));
  check("name carries the Elo", idx800 === 7, `idx=${idx800}`);
  check("note shows target and 'not benchmarked'", $("difficulty-note").textContent === "Target 800 · Not benchmarked yet", $("difficulty-note").textContent);
  check("applied at once (no moves yet)", !$("difficulty-note").textContent.includes("next game"));
  check("opponent label shows Beginner 800", $("opponent-label").textContent.endsWith("· Beginner 800"), $("opponent-label").textContent);

  // --- choose a non-default Hash size, then play as Black: the engine moves first ---
  $("hash").value = "256";
  $("hash").dispatchEvent(new window.Event("change"));
  requests.length = 0;
  const side = $("side");
  side.value = "black";
  side.dispatchEvent(new window.Event("change"));
  check("engine makes its first move", await until(() => doc.querySelectorAll(".move-row").length >= 1, "first engine move"));
  const play = requests.find(r => r.body.mode === "play");
  check("play request carries elo 800", play && play.body.elo === 800, JSON.stringify(play && play.body));
  check("play request is mode=play", !!play);
  await until(() => requests.some(r => r.body.mode === "analysis"), "analysis request");
  const analysis = requests.filter(r => r.body.mode === "analysis");
  await until(() => requests.filter(r => r.body.mode === "analysis").length >= 3, "three analysis requests");
  const sent = requests.filter(r => r.body.mode);
  check("play AND eval-bar requests use the selected Hash size", sent.length >= 4 && sent.every(r => r.body.hash_mb === 256), JSON.stringify(sent.map(r => r.body.hash_mb)));
  const firstAnalyses = requests.filter(r => r.body.mode === "analysis");
  check("the first request of a new game tells the engine to start fresh", firstAnalyses[0].body.new_game === true, JSON.stringify(firstAnalyses[0].body));
  check("later eval-bar requests do not clear the engine's table", firstAnalyses.slice(1).every(r => r.body.new_game === false), JSON.stringify(firstAnalyses.map(r => r.body.new_game)));
  check("eval-bar requests are analysis and carry no Elo", analysis.length > 0 && analysis.every(r => r.body.elo === undefined), JSON.stringify(analysis[0] && analysis[0].body));
  check("a reduced level never asks the engine to ponder", analysis.length > 0 && analysis.every(r => r.body.ponder === false), JSON.stringify(analysis.map(r => r.body.ponder)));
  check("the first play request of a game tells the engine to start fresh", play.body.new_game === true, JSON.stringify(play.body));

  // --- engine settings dialog ---
  $("engine-settings").click();
  const dialog = $("engine-dialog");
  check("engine settings dialog opens", dialog.hasAttribute("open"));
  const details = $("engine-details").textContent;
  check("shows difficulty + target", details.includes("Beginner 800") && details.includes("Target Elo800"), details);
  check("estimated Elo is 'Not measured yet' for an unbenchmarked level", details.includes("Not measured yet"), details);
  check("shows search limits, blunder check and engine", /Up to depth \d/.test(details) && details.includes("Always on") && details.includes("RustChessEngine"), details);
  const loaded = await until(() => $("benchmark-results").textContent.trim() !== "", "benchmark panel");
  const benchText = $("benchmark-results").textContent;
  if (benchText.includes("No benchmark results yet")) {
    check("benchmark panel explains how to create results when there are none", benchText.includes("elo_bench"), benchText);
  } else {
    check("benchmark table loads from the latest report", loaded && $("benchmark-results").querySelectorAll("tbody tr").length >= 1, benchText.slice(0, 200));
    check("benchmark rows show W-D-L and a confidence label", /\d+-\d+-\d+/.test(benchText) && /(low|moderate|high)/i.test(benchText), benchText.slice(0, 200));
  }
  check("caveat about Stockfish's scale is shown", $("engine-note").textContent.includes("not a chess.com or Lichess rating"));
  $("engine-dialog-close").click();
  check("dialog closes", !dialog.hasAttribute("open"));

  // --- changing difficulty mid-game waits for the next game ---
  const idxMax = select.options.length - 1;
  select.value = String(idxMax);
  select.dispatchEvent(new window.Event("change"));
  check("mid-game change is pending, not applied", $("difficulty-note").textContent.includes("applies from the next game"), $("difficulty-note").textContent);
  check("opponent label still shows the level in play", $("opponent-label").textContent.endsWith("· Beginner 800"), $("opponent-label").textContent);

  requests.length = 0;
  $("new").click();
  check("new game applies the pending level", await until(() => $("opponent-label").textContent.endsWith("· Maximum"), "label"), $("opponent-label").textContent);
  check("engine moves first again", await until(() => requests.some(r => r.body.mode === "play"), "play request"));
  await until(() => requests.some(r => r.body.mode === "analysis"), "analysis after new game");
  const afterNew = requests.filter(r => r.body.mode === "analysis")[0];
  check("a second game starts the engine fresh again", afterNew && afterNew.body.new_game === true, JSON.stringify(afterNew && afterNew.body));
  const play2 = requests.find(r => r.body.mode === "play");
  check("Maximum sends no Elo (unmodified engine)", play2 && play2.body.elo === undefined, JSON.stringify(play2 && play2.body));
  check("at Maximum the eval bar asks the engine to ponder while the human is to move", await until(() => requests.some(r => r.body.mode === "analysis" && r.body.ponder === true), "ponder request"), JSON.stringify(requests.filter(r => r.body.mode === "analysis").map(r => r.body.ponder)));
  check("the first play request of the second game starts fresh too", play2 && play2.body.new_game === true, JSON.stringify(play2 && play2.body));

  console.log(failures === 0 ? "\nALL GUI CHECKS PASSED" : `\n${failures} GUI CHECK(S) FAILED`);
  process.exit(failures === 0 ? 0 : 1);
})().catch(e => { console.error(e); process.exit(2); });
