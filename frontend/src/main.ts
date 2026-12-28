import { Chess, type Square } from "chess.js";
import { Chessground } from "chessground";
import type { Config } from "chessground/config";

import "chessground/assets/chessground.base.css";
import "chessground/assets/chessground.brown.css";
import "chessground/assets/chessground.cburnett.css";
import "./style.css";

const root = document.querySelector<HTMLDivElement>("#app")!;

root.innerHTML = `
<div class="shell">
  <header>
    <div class="brand">
      <img class="logo" src="/logo.png" alt="" width="44" height="44" />
      <div>
        <div class="eyebrow">LOCAL CHESS APPLICATION</div>
        <h1>Goss<span>an</span></h1>
      </div>
    </div>
    <div class="status">
      <i></i>
      <span id="connection">Connecting</span>
    </div>
  </header>

  <main>
    <section class="play">
      <div class="player">
        <div class="avatar">♟</div>
        <div>
          <b id="opponent">Gossan</b>
          <small id="opponent-label">Engine · Black</small>
        </div>
        <span id="engine-thinking" class="thinking"></span>
      </div>

      <div class="board-row">
        <div id="eval-bar" class="eval-bar" role="img" aria-label="Position evaluation">
          <div id="eval-black" class="eval-black"></div>
          <div id="eval-white" class="eval-white"></div>
          <span id="eval-label">Equal</span>
        </div>
        <div id="board" class="board"></div>
      </div>

      <div class="player bottom">
        <div class="avatar">♙</div>
        <div>
          <b>You</b>
          <small id="human-label">Human · White</small>
        </div>
        <span class="turn" id="turn-label">Your turn</span>
      </div>
    </section>

    <aside>
      <div class="panel">
        <div class="panel-head">
          <h2>Game</h2>
          <span id="game-state">White to move</span>
        </div>

        <div class="settings">
          <label>
            Play as
            <select id="side">
              <option value="white">White</option>
              <option value="black">Black</option>
            </select>
          </label>

          <label>
            Difficulty
            <select id="difficulty" disabled>
              <option>Maximum</option>
            </select>
          </label>

          <label>
            Engine time
            <select id="time">
              <option value="250">0.25 seconds</option>
              <option value="500">0.5 seconds</option>
              <option value="1000" selected>1 second</option>
              <option value="2000">2 seconds</option>
              <option value="5000">5 seconds</option>
              <option value="10000">10 seconds</option>
            </select>
          </label>

          <label>
            Hash memory
            <select id="hash">
              <option>64</option>
              <option selected>128</option>
              <option>256</option>
              <option>512</option>
              <option>1024</option>
              <option>2048</option>
            </select>
          </label>
        </div>

        <label id="adaptive-row" class="check-row" hidden>
          <input type="checkbox" id="adaptive" />
          Adaptive: plays like you, but better
        </label>

        <label class="check-row">
          <input type="checkbox" id="feedback-on" checked />
          Move feedback
        </label>

        <div class="difficulty-row">
          <small id="difficulty-note"></small>
          <button id="engine-settings" class="text-button">Engine settings</button>
        </div>

        <div class="actions">
          <button id="new" class="primary">New game</button>
          <button id="undo">Undo</button>
          <button id="flip">Flip board</button>
        </div>
      </div>

      <div class="panel moves-panel">
        <div class="panel-head">
          <h2>Moves</h2>
          <button id="copy-fen" class="text-button">Copy FEN</button>
        </div>
        <div id="moves" class="moves">
          <p class="empty">Moves will appear here.</p>
        </div>
      </div>


      <div id="message" class="message">
        Starting local engine connection…
      </div>
    </aside>
  </main>

  <dialog id="engine-dialog" class="dialog" aria-labelledby="engine-dialog-title">
    <div class="panel-head">
      <h2 id="engine-dialog-title">Engine settings</h2>
      <button id="engine-dialog-close" class="text-button">Close</button>
    </div>
    <dl id="engine-details" class="details"></dl>
    <p class="note" id="engine-note"></p>
    <h3>Benchmarks</h3>
    <div id="benchmark-results" class="bench-results"></div>
  </dialog>

  <footer>Runs locally · Rust UCI backend · No cloud connection</footer>
</div>`;

const game = new Chess();

const boardElement = document.getElementById("board")!;

const $ = (id: string) => document.getElementById(id)!;

// Player assignment and board orientation are independent.
let humanColor: "white" | "black" = "white";
let boardOrientation: "white" | "black" = "white";

let busy = false;
let lastMove: [Square, Square] | undefined;
let analysisGeneration = 0;
// The engine process serves both the bot's moves and the evaluation bar, so both must use the
// Hash size chosen in the settings; a different size would make the engine reallocate (and empty)
// its table on every request.
//
// `gameNumber` counts games. The engine is told once per game (`new_game`) to start with an empty
// table; `engineGame` is the last game it has acknowledged.
let gameNumber = 0;
let engineGame = -1;

function selectedHashMb(): number {
  const raw = Number(($("hash") as HTMLSelectElement).value);
  if (!Number.isFinite(raw)) {
    return 128;
  }
  return raw;
}

const API = "http://127.0.0.1:8787";

// ---- Difficulty levels -------------------------------------------------------------------
// The level list comes from the engine itself (one table, served by the backend).

interface Level {
  label: string;
  elo: number; // target Elo: a goal, not a measurement
  tier: string;
  full_strength: boolean;
  status: string;
  estimated_elo: number | null; // measured; null until benchmarked
  ci_low: number | null;
  ci_high: number | null;
  games: number;
  max_depth: number | null;
  node_budget: number | null;
}

interface Catalog {
  adaptive_supported?: boolean;
  nnue?: string | null;
  supported: boolean;
  engine: string;
  default_index: number;
  levels: Level[];
}

interface BenchLevel {
  label: string;
  games: number;
  wins: number;
  draws: number;
  losses: number;
  score_pct: number;
  estimated_elo: number | null;
  estimated_elo_ci_low: number | null;
  estimated_elo_ci_high: number | null;
  confidence: string;
  verdict: string;
}

interface BenchProgress {
  command: string;
  finished: boolean;
  error: string | null;
  levels_total: number;
  levels_done: number;
  current: {
    label: string;
    games_done: number;
    games_total: number;
    wins: number;
    draws: number;
    losses: number;
    knob_elo: number | null;
    iteration: number | null;
    max_iterations: number | null;
  } | null;
  results: Array<{
    label: string;
    wins?: number;
    draws?: number;
    losses?: number;
    estimated_elo: number | null;
    verdict: string;
    status?: string;
  }>;
}

interface BenchData {
  dir: string;
  report: {
    meta: { stockfish: string; unix_time: number; games_per_level: number };
    levels: BenchLevel[];
  } | null;
  progress: BenchProgress | null;
}

let levels: Level[] = [];
let engineName = "";
// What the dropdown shows, and what the current game is being played against. A change made
// during a game takes effect from the next new game; the player's choice is never altered
// automatically.
let selectedLevel: Level | null = null;
let activeLevel: Level | null = null;

// Adaptive mode (the engine plays like the opponent, but better). It follows the same rule as the
// level: a change during a game applies from the next new game.
let adaptiveSupported = false;
// The NNUE net the backend loaded, if any. The engine uses it at Maximum and for the eval bar only.
let nnueNet: string | null = null;
let selectedAdaptive = false;
let activeAdaptive = false;

interface AdaptiveReport {
  opponent_level: number;
  target: number;
  analysed: number;
}
let adaptiveReport: AdaptiveReport | null = null;

const esc = (value: unknown) =>
  String(value).replace(/[&<>"']/g, c =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);

function requestedAdaptive(): boolean {
  return adaptiveSupported && activeAdaptive;
}

function requestedElo(): number | undefined {
  if (requestedAdaptive()) return undefined; // adaptive picks its own level
  return activeLevel && !activeLevel.full_strength ? activeLevel.elo : undefined;
}

function adaptiveSummary(): string {
  if (!adaptiveReport || adaptiveReport.analysed === 0) return "still learning your level";
  return `your level ≈ ${Math.round(adaptiveReport.opponent_level)}, playing ≈ ${Math.round(adaptiveReport.target)}`;
}

function statusSummary(level: Level): string {
  if (level.full_strength) return "Full engine strength";

  const est = level.estimated_elo === null
    ? ""
    : ` ~${Math.round(level.estimated_elo)}`;

  switch (level.status) {
    case "Calibrated": return `Benchmarked${est}`;
    case "Provisional": return `Provisional estimate${est}`;
    case "NotConverged": return `Target not reached${est ? ` (measured${est})` : ""}`;
    default: return "Not benchmarked yet";
  }
}

function renderDifficultyNote() {
  const note = $("difficulty-note");

  if (!selectedLevel) {
    return;
  }

  const pending =
    selectedLevel !== activeLevel || selectedAdaptive !== activeAdaptive
      ? " · applies from the next game"
      : "";

  if (selectedAdaptive) {
    const learned = activeAdaptive ? ` · ${adaptiveSummary()}` : "";
    note.textContent = `Adaptive: plays like you, but better${learned}${pending}`;
    return;
  }

  note.textContent = selectedLevel.full_strength
    ? `Full engine strength${pending}`
    : `Target ${selectedLevel.elo} · ${statusSummary(selectedLevel)}${pending}`;
}

function applySelectedLevel() {
  activeLevel = selectedLevel;
  activeAdaptive = selectedAdaptive;
  adaptiveReport = null; // a new game starts a new model of the opponent
  renderDifficultyNote();
}

function populateDifficulty(select: HTMLSelectElement) {
  select.innerHTML = "";
  let group: HTMLOptGroupElement | null = null;

  levels.forEach((level, index) => {
    const option = document.createElement("option");
    option.value = String(index);
    option.textContent = level.full_strength ? "Maximum (full strength)" : level.label;

    if (level.full_strength) {
      select.appendChild(option);
      return;
    }

    if (!group || group.label !== level.tier) {
      group = document.createElement("optgroup");
      group.label = level.tier;
      select.appendChild(group);
    }

    group.appendChild(option);
  });
}

async function loadDifficulties() {
  const select = $("difficulty") as HTMLSelectElement;

  try {
    const response = await fetch(`${API}/api/difficulties`);

    if (!response.ok) {
      throw new Error(await response.text());
    }

    const catalog = await response.json() as Catalog;
    engineName = catalog.engine || engineName;

    nnueNet = catalog.nnue ?? null;
    adaptiveSupported = catalog.adaptive_supported === true;
    ($("adaptive-row") as HTMLElement).hidden = !adaptiveSupported;

    if (!catalog.supported || catalog.levels.length === 0) {
      select.disabled = true;
      $("difficulty-note").textContent =
        "This engine build has no difficulty levels (full strength only).";
      return;
    }

    levels = catalog.levels;
    populateDifficulty(select);

    // The engine names the default level: Maximum.
    selectedLevel = levels[catalog.default_index] ?? levels[levels.length - 1];
    activeLevel = selectedLevel;
    select.value = String(levels.indexOf(selectedLevel));
    select.disabled = false;

    renderDifficultyNote();
    render();
  } catch (error) {
    select.disabled = true;
    $("difficulty-note").textContent =
      `Difficulty levels unavailable: ${String(error)}`;
  }
}

// ---- Engine settings and benchmark panel ----------------------------------------------------

const calibrationText: Record<string, string> = {
  Uncalibrated: "Uncalibrated (target only)",
  Provisional: "Provisional",
  Calibrated: "Calibrated",
  NotConverged: "Target not reached",
  FullStrength: "Not applicable (full strength)"
};

function detailRow(label: string, value: string): string {
  return `<div><dt>${esc(label)}</dt><dd>${esc(value)}</dd></div>`;
}

function renderEngineDetails() {
  const level = activeLevel;
  const rows: string[] = [];

  if (!level) {
    rows.push(detailRow("Difficulty levels", "Not available for this engine build"));
    rows.push(detailRow("Engine", engineName || "Unknown"));
    $("engine-details").innerHTML = rows.join("");
    $("engine-note").textContent = "";
    return;
  }

  if (requestedAdaptive()) {
    rows.push(detailRow("Difficulty", "Adaptive"));
    rows.push(detailRow(
      "How it plays",
      "Estimates your level from your moves and plays about 300 levels above it"
    ));
    rows.push(detailRow("Right now", adaptiveSummary()));
    rows.push(detailRow("Engine", engineName || "Unknown"));
    $("engine-details").innerHTML = rows.join("");
    $("engine-note").textContent =
      "Levels are this engine's own scale, not a chess.com or Lichess rating. The estimate is rough above about level 1400.";
    return;
  }

  rows.push(detailRow("Difficulty", level.full_strength ? "Maximum" : level.label));
  rows.push(detailRow("Target Elo", level.full_strength ? "2500+ (full strength)" : String(level.elo)));

  rows.push(detailRow(
    "Estimated Elo",
    level.estimated_elo === null
      ? "Not measured yet"
      : `${Math.round(level.estimated_elo)}` +
        (level.ci_low !== null && level.ci_high !== null
          ? ` (95% interval ${Math.round(level.ci_low)}–${Math.round(level.ci_high)}, ${level.games} games)`
          : "")
  ));

  rows.push(detailRow("Calibration", calibrationText[level.status] ?? level.status));

  rows.push(detailRow(
    "Search",
    level.full_strength || level.max_depth === null || level.node_budget === null
      ? "Full search, limited by the Engine time setting"
      : `Up to depth ${level.max_depth}, about ${level.node_budget.toLocaleString()} nodes per move`
  ));

  if (nnueNet) {
    rows.push(detailRow(
      "Evaluation",
      level.full_strength
        ? `NNUE (${nnueNet})`
        : "Handcrafted (the levels were calibrated on it; NNUE is used at Maximum)"
    ));
  }

  rows.push(detailRow(
    "Blunder check",
    level.full_strength ? "Full-strength search (unmodified)" : "Always on"
  ));

  if (selectedLevel && selectedLevel !== level) {
    rows.push(detailRow("Next game", selectedLevel.full_strength ? "Maximum" : selectedLevel.label));
  }

  rows.push(detailRow("Engine", engineName || "Unknown"));

  $("engine-details").innerHTML = rows.join("");
  $("engine-note").textContent =
    "Target Elo is a goal. An estimated Elo appears only after the level has been " +
    "benchmarked against Stockfish; it is on Stockfish's scale, not a chess.com or Lichess rating.";
}

const elo = (value: number | null | undefined) =>
  value === null || value === undefined ? "–" : String(Math.round(value));

function renderBenchmarks(data: BenchData) {
  const parts: string[] = [];
  const progress = data.progress;

  if (progress && !progress.finished) {
    const cur = progress.current;
    const fraction = cur && cur.games_total > 0 ? cur.games_done / cur.games_total : 0;
    const overall = progress.levels_total > 0
      ? Math.min(100, Math.round(((progress.levels_done + fraction) / progress.levels_total) * 100))
      : 0;

    parts.push(`<div class="bench-progress">
      <b>Running ${esc(progress.command)}</b> · level ${Math.min(progress.levels_done + 1, progress.levels_total)} of ${progress.levels_total}
      ${cur ? `<div>${esc(cur.label)} · games ${cur.games_done}/${cur.games_total} · +${cur.wins} =${cur.draws} −${cur.losses}${
        cur.iteration ? ` · measurement ${cur.iteration}/${cur.max_iterations} at setting ${elo(cur.knob_elo)}` : ""
      }</div>` : ""}
      <div class="bar"><i style="width:${overall}%"></i></div>
    </div>`);
  } else if (progress?.error) {
    parts.push(`<p class="empty">The last run stopped: ${esc(progress.error)}</p>`);
  }

  if (data.report) {
    const date = new Date(data.report.meta.unix_time * 1000).toLocaleString();
    parts.push(`<p class="note">${esc(data.report.meta.stockfish)} · ${esc(date)} · ${data.report.meta.games_per_level} games per level</p>`);
    parts.push(`<table><thead><tr><th>Level</th><th>W-D-L</th><th>Score</th><th>Est. Elo (95%)</th><th>Confidence</th></tr></thead><tbody>${
      data.report.levels.map(l => `<tr>
        <td>${esc(l.label)}</td>
        <td>${l.wins}-${l.draws}-${l.losses}</td>
        <td>${l.score_pct.toFixed(0)}%</td>
        <td>${elo(l.estimated_elo)} <small>[${elo(l.estimated_elo_ci_low)}, ${elo(l.estimated_elo_ci_high)}]</small></td>
        <td>${esc(l.confidence)}</td>
      </tr>`).join("")
    }</tbody></table>`);
  } else if (progress && progress.results.length > 0) {
    parts.push(`<table><thead><tr><th>Level</th><th>Est. Elo</th><th>Result</th></tr></thead><tbody>${
      progress.results.map(r => `<tr>
        <td>${esc(r.label)}</td>
        <td>${elo(r.estimated_elo)}</td>
        <td><small>${esc(r.status ?? r.verdict)}</small></td>
      </tr>`).join("")
    }</tbody></table>`);
  }

  $("benchmark-results").innerHTML = parts.join("") ||
    '<p class="empty">No benchmark results yet.</p>';
}

let benchmarkTimer: number | undefined;

async function loadBenchmarks() {
  window.clearTimeout(benchmarkTimer);
  const box = $("benchmark-results");
  let running = false;

  try {
    const response = await fetch(`${API}/api/benchmarks/latest`);

    if (response.status === 404) {
      box.innerHTML =
        '<p class="empty">No benchmark results yet. Run <code>elo_bench</code> (see BENCHMARKING.md).</p>';
    } else if (!response.ok) {
      throw new Error(await response.text());
    } else {
      const data = await response.json() as BenchData;
      renderBenchmarks(data);
      running = !!data.progress && !data.progress.finished;
    }
  } catch (error) {
    box.innerHTML = `<p class="empty">Could not load benchmark results: ${esc(String(error))}</p>`;
  }

  // While a run is in progress, keep the panel live.
  if (running && ($("engine-dialog") as HTMLDialogElement).open) {
    benchmarkTimer = window.setTimeout(loadBenchmarks, 2000);
  }
}

function openEngineDialog() {
  renderEngineDetails();
  const dialog = $("engine-dialog") as HTMLDialogElement;

  if (!dialog.open) {
    dialog.showModal();
  }

  void loadBenchmarks();
}

function statusText() {
  if (game.isCheckmate()) {
    return `Checkmate. ${
      game.turn() === "w" ? "Black" : "White"
    } wins.`;
  }

  if (game.isDraw()) {
    return "Draw.";
  }

  return `${
    game.turn() === "w" ? "White" : "Black"
  } to move${game.isCheck() ? " · Check" : ""}`;
}

function legalDests(): Map<Square, Square[]> {
  const dests = new Map<Square, Square[]>();

  for (const move of game.moves({ verbose: true })) {
    const list = dests.get(move.from) ?? [];

    list.push(move.to);
    dests.set(move.from, list);
  }

  return dests;
}

const board = Chessground(boardElement, {
  fen: game.fen(),
  orientation: boardOrientation,
  coordinates: true,
  animation: {
    enabled: true,
    duration: 180
  },
  movable: {
    color: "white",
    free: false,
    dests: legalDests(),
    events: {
      after: (from, to) => onHumanMove(from, to)
    }
  },
  premovable: {
    enabled: false
  },
  draggable: {
    enabled: true
  },
  highlight: {
    lastMove: true,
    check: true
  }
} as Config);

function render() {
  const history = game.history();
  const symbol = (ply: number) => {
    const mark = feedbackOn() ? marks[ply] : undefined;
    if (!mark) return "";
    return ` <svg width="16" height="16" viewBox="0 0 100 100" style="vertical-align:-3px" role="img" aria-label="${mark.verdict}"><title>${mark.verdict}</title>${disc(mark.verdict)}</svg>`;
  };
  const rows: string[] = [];

  for (let i = 0; i < history.length; i += 2) {
    rows.push(`
      <div class="move-row">
        <span>${Math.floor(i / 2) + 1}.</span>
        <b>${history[i]}${symbol(i)}</b>
        <b>${history[i + 1] ?? ""}${symbol(i + 1)}</b>
      </div>
    `);
  }

  $("moves").innerHTML = rows.length
    ? rows.join("")
    : '<p class="empty">Moves will appear here.</p>';

  $("moves").scrollTop = $("moves").scrollHeight;

  $("game-state").textContent = statusText();

  $("human-label").textContent =
    `Human · ${
      humanColor[0].toUpperCase() + humanColor.slice(1)
    }`;

  $("opponent-label").textContent =
    `Engine · ${
      humanColor === "white" ? "Black" : "White"
    } · ${
      requestedAdaptive()
        ? "Adaptive"
        : activeLevel ? (activeLevel.full_strength ? "Maximum" : activeLevel.label) : "Maximum"
    }`;

  $("turn-label").textContent = game.isGameOver()
    ? "Game over"
    : game.turn() === humanColor[0]
      ? "Your turn"
      : "Engine turn";

  $("turn-label").classList.toggle(
    "engine-turn",
    game.turn() !== humanColor[0]
  );

  $("engine-thinking").textContent =
    busy ? "Thinking…" : "";

  // The bar follows the board: White's side of the bar is on White's side of the board.
  $("eval-bar").classList.toggle("flipped", boardOrientation === "black");

  board.set({
    fen: game.fen(),

    // This controls visual orientation only.
    orientation: boardOrientation,

    turnColor: game.turn() === "w" ? "white" : "black",

    lastMove,

    check: game.isCheck()
      ? game.turn() === "w"
        ? "white"
        : "black"
      : false,

    movable: {
      color:
        !busy &&
        !game.isGameOver() &&
        game.turn() === humanColor[0]
          ? humanColor
          : undefined,

      dests: legalDests(),
      free: false,
      showDests: true
    }
  });

  drawBadge();
}

// ---- Move feedback -----------------------------------------------------------------------
// A second small engine in the backend rates each human move. It never delays the opponent.
const label = (text: string) =>
  `<text x="50" y="68" text-anchor="middle" font-family="system-ui,sans-serif" font-size="52" font-weight="900" fill="#fff">${text}</text>`;

/** Colour and white artwork for each rating, drawn on a 100 x 100 disc. */
const ICONS: Record<string, [string, string]> = {
  "Brilliant": ["#14a39a", label("!!")],
  "Best move": ["#5a9e3d", `<path fill="#fff" d="M50 18l9.4 20.6 22.5 2.6-16.7 15.3 4.5 22.2L50 67.500 30.3 78.7l4.5-22.2-16.7-15.300 22.500-2.600z"/>`],
  "Excellent move": ["#4a8fc4", label("!")],
  "Good move": ["#6f9472", `<path fill="none" stroke="#fff" stroke-width="12" stroke-linecap="round" stroke-linejoin="round" d="M28 52l15 15 30-33"/>`],
  "Inaccuracy": ["#d3a51f", label("?!")],
  "Mistake": ["#de7a22", label("?")],
  "Blunder": ["#c9382e", label("??")]
};

const disc = (verdict: string) =>
  `<circle cx="50" cy="50" r="46" fill="${ICONS[verdict][0]}" stroke="#fff" stroke-width="6"/>${ICONS[verdict][1]}`;

interface Mark { verdict: string; square: Square; color: "w" | "b" }
let marks: Mark[] = []; // indexed by ply
let feedbackGeneration = 0;

const feedbackOn = () => ($("feedback-on") as HTMLInputElement).checked;

/** Forgets ratings from `fromPly` on, and drops any answer still on its way. */
function clearFeedback(fromPly = 0) {
  feedbackGeneration++;
  marks.length = Math.min(marks.length, fromPly);
}

/** The badge on the board belongs to the last rated move, while that piece is still there. */
function drawBadge() {
  const mark = marks[marks.length - 1];
  if (!mark || !feedbackOn() || game.get(mark.square)?.color !== mark.color) {
    board.setAutoShapes([]);
    return;
  }
  board.setAutoShapes([{
    orig: mark.square,
    customSvg: {
      // A tint over the square, then the icon in its top-right corner.
      html: `<rect width="100" height="100" fill="${ICONS[mark.verdict][0]}" opacity="0.35"/>`
        + `<svg x="56" y="0" width="44" height="44" viewBox="0 0 100 100">${disc(mark.verdict)}</svg>`
    }
  }]);
}

const VALUES = { p: 1, n: 3, b: 3, r: 5, q: 9, k: 100 };

/** Material the side to move can win by trading on `square` (it may also decline). */
function exchange(position: Chess, square: Square): number {
  const captures = position.moves({ verbose: true })
    .filter(m => m.to === square && m.captured)
    .sort((a, b) => VALUES[a.piece] - VALUES[b.piece]);
  const capture = captures[0];
  if (!capture) return 0;
  const next = new Chess(position.fen());
  next.move(capture);
  return Math.max(0, VALUES[capture.captured!] - exchange(next, square));
}

/** True when the move offers at least two pawns' worth of material with a piece. */
function isSacrifice(fen: string, uci: string): boolean {
  const position = new Chess(fen);
  const move = position.move({ from: uci.slice(0, 2), to: uci.slice(2, 4), promotion: uci[4] });
  if (move.piece === "p" || move.piece === "k") return false;
  const gained = move.captured ? VALUES[move.captured] : 0;
  return exchange(position, move.to) - gained >= 2;
}

async function requestFeedback(fen: string, fenAfter: string, uci: string, square: Square) {
  if (!feedbackOn() || game.isGameOver()) return;

  const generation = feedbackGeneration;
  const ply = game.history().length - 1;
  const color = fen.split(" ")[1] as "w" | "b";

  try {
    const response = await fetch(`${API}/api/feedback`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ fen, fen_after: fenAfter, move: uci })
    });
    if (!response.ok) throw new Error(await response.text());

    const result = await response.json() as {
      verdict: string; win_loss: number; win_before: number; win_after: number;
    };
    // Brilliant: a strong, sound sacrifice in a game that was not already won.
    if (result.win_loss < 3 && result.win_before < 90 && result.win_after >= 45
        && result.win_before - result.win_after < 5 && isSacrifice(fen, uci)) {
      result.verdict = "Brilliant";
    }
    if (generation !== feedbackGeneration || !ICONS[result.verdict]) return;

    marks[ply] = { verdict: result.verdict, square, color };
    render();
  } catch (error) {
    console.warn("Move feedback unavailable:", error);
  }
}

async function onHumanMove(from: string, to: string) {
  if (
    busy ||
    game.turn() !== humanColor[0] ||
    game.isGameOver()
  ) {
    return;
  }

  const moving = game.get(from as Square);

  let promotion: "q" | "r" | "b" | "n" | undefined;

  if (
    moving?.type === "p" &&
    (to.endsWith("8") || to.endsWith("1"))
  ) {
    const choice = prompt(
      "Promote to: q (queen), r (rook), b (bishop), n (knight)",
      "q"
    )?.toLowerCase();

    promotion = (
      ["q", "r", "b", "n"].includes(choice ?? "")
        ? choice
        : "q"
    ) as "q" | "r" | "b" | "n";
  }

  try {
    const fenBefore = game.fen();
    const move = game.move({
      from: from as Square,
      to: to as Square,
      promotion
    });

    lastMove = [move.from, move.to];

    render();
    scheduleContinuousAnalysis();
    void requestFeedback(fenBefore, game.fen(), move.from + move.to + (move.promotion ?? ""), move.to);

    if (!game.isGameOver()) {
      await engineTurn();
    }
  } catch {
    render();
  }
}

function updateEvaluation(raw: string[], fen: string) {
  const scores: Array<{ type: "cp" | "mate"; value: number }> = [];

  for (const line of raw) {
    const words = line.split(/\s+/);
    if (!words.includes("info") || !words.includes("score")) continue;

    const scoreIndex = words.indexOf("score");
    const kind = words[scoreIndex + 1];
    const value = Number(words[scoreIndex + 2]);

    if ((kind === "cp" || kind === "mate") && Number.isFinite(value)) {
      scores.push({ type: kind, value });
    }
  }

  if (scores.length === 0) {
    setEvaluation("Equal", 50);
    return;
  }

  const sideToMove = fen.split(" ")[1] === "w" ? "white" : "black";

  const score = scores[scores.length - 1];

  if (score.type === "mate") {
    const mateForWhite = sideToMove === "white"
      ? score.value
      : -score.value;

    if (mateForWhite > 0) setEvaluation("White winning", 100);
    else if (mateForWhite < 0) setEvaluation("Black winning", 0);
    else setEvaluation("Equal", 50);
  } else {
    const cpForWhite = sideToMove === "white"
      ? score.value
      : -score.value;
    const whitePercent = Math.max(5, Math.min(95, 50 + cpForWhite / 12));

    if (cpForWhite > 25) setEvaluation("White winning", whitePercent);
    else if (cpForWhite < -25) setEvaluation("Black winning", whitePercent);
    else setEvaluation("Equal", whitePercent);
  }
}

function setEvaluation(label: string, whitePercent: number) {
  $("eval-label").textContent = label;
  $("eval-white").style.height = `${whitePercent}%`;
  $("eval-black").style.height = `${100 - whitePercent}%`;
  $("eval-bar").setAttribute("aria-label", label);
}

function scheduleContinuousAnalysis() {
  const generation = ++analysisGeneration;
  const positionFen = game.fen();

  if (game.isGameOver()) {
    setEvaluation(game.isCheckmate()
      ? (game.turn() === "w" ? "Black winning" : "White winning")
      : "Equal", game.isCheckmate()
        ? (game.turn() === "w" ? 0 : 100)
        : 50);
    return;
  }

  setEvaluation("Analyzing", 50);

  const analyze = async () => {
    if (generation !== analysisGeneration || game.fen() !== positionFen) return;

    const sentGame = gameNumber;
    const ponderOwnPosition =
      requestedElo() === undefined && !requestedAdaptive() && game.turn() === humanColor[0];

    try {
      const response = await fetch("http://127.0.0.1:8787/api/engine/move", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          fen: positionFen,
          movetime_ms: 250,
          hash_mb: selectedHashMb(),
          // The evaluation bar always uses the full-strength engine.
          mode: "analysis",
          new_game: engineGame !== sentGame,
          // While the human is thinking and the bot is at full strength, the engine ponders
          // this position with no time limit; the bot's next search then starts from what it
          // found. Reduced levels keep the fixed-time analysis (their play is calibrated).
          ponder: ponderOwnPosition
        })
      });

      if (response.ok) {
        engineGame = sentGame;
        const result = await response.json() as { raw: string[] };
        if (generation === analysisGeneration && game.fen() === positionFen) {
          updateEvaluation(result.raw, positionFen);
        }
      }
    } catch {
      if (generation === analysisGeneration && game.fen() === positionFen) {
        setEvaluation("Analyzing", 50);
      }
    }

    if (generation === analysisGeneration && game.fen() === positionFen && !game.isGameOver()) {
      window.setTimeout(analyze, 350);
    }
  };

  void analyze();
}

async function engineTurn() {
  if (game.isGameOver() || busy) {
    return;
  }

  busy = true;
  render();

  setEvaluation("Analyzing", 50);

  const movetime = Number(
    ($("time") as HTMLSelectElement).value
  );

  const hash = selectedHashMb();
  const sentGame = gameNumber;

  try {
    const response = await fetch(
      "http://127.0.0.1:8787/api/engine/move",
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json"
        },
        body: JSON.stringify({
          fen: game.fen(),
          movetime_ms: movetime,
          hash_mb: hash,
          mode: "play",
          // Omitted (undefined) for Maximum, which is the unmodified engine.
          elo: requestedElo(),
          // Only sent when Adaptive is on for this game.
          adaptive: requestedAdaptive() ? true : undefined,
          // Maximum keeps the engine's table for the whole game; this empties it once per game.
          new_game: engineGame !== sentGame
        })
      }
    );

    if (!response.ok) {
      throw new Error(await response.text());
    }

    // The engine has now started this game (a new game empties its table), so it is in sync.
    engineGame = sentGame;

    const result = await response.json() as {
      bestmove: string | null;
      raw: string[];
      adaptive?: AdaptiveReport | null;
    };

    if (!result.bestmove) {
      throw new Error("Engine returned no legal move.");
    }

    if (result.adaptive) {
      adaptiveReport = result.adaptive;
      renderDifficultyNote();
    }

    updateEvaluation(result.raw, game.fen());

    const uci = result.bestmove;

    const move = game.move({
      from: uci.slice(0, 2) as Square,
      to: uci.slice(2, 4) as Square,
      ...(uci.length > 4
        ? {
            promotion: uci[4] as "q" | "r" | "b" | "n"
          }
        : {})
    });

    lastMove = [move.from, move.to];

    $("message").textContent = statusText();

  } catch (error) {
    $("message").textContent =
      `Engine error: ${String(error)}`;

  } finally {
    busy = false;
    render();
    scheduleContinuousAnalysis();
  }
}

function startGame() {
  // The selected difficulty applies to every new game.
  applySelectedLevel();
  gameNumber++;

  game.reset();
  clearFeedback();

  lastMove = undefined;

  setEvaluation("Equal", 50);
  $("message").textContent = "New game.";

  render();
  scheduleContinuousAnalysis();

  if (humanColor === "black") {
    void engineTurn();
  }
}

$("feedback-on").addEventListener("change", render);

// New game.
$("new").addEventListener("click", () => {
  startGame();
});

// Undo the previous pair of moves when possible.
$("undo").addEventListener("click", () => {
  if (busy || game.history().length === 0) {
    return;
  }

  game.undo();

  if (
    game.history().length &&
    game.turn() !== humanColor[0]
  ) {
    game.undo();
  }

  lastMove = undefined;
  clearFeedback(game.history().length);

  render();
  scheduleContinuousAnalysis();
});

// Flip the board WITHOUT changing player assignment or game state.
$("flip").addEventListener("click", () => {
  boardOrientation =
    boardOrientation === "white" ? "black" : "white";

  render();
});

// Changing player assignment starts a new game.
$("side").addEventListener("change", event => {
  humanColor = (
    event.target as HTMLSelectElement
  ).value as "white" | "black";

  boardOrientation = humanColor;

  startGame();
});

// Copy current FEN.
$("copy-fen").addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(game.fen());

    $("message").textContent = "FEN copied.";
  } catch (error) {
    $("message").textContent =
      `Could not copy FEN: ${String(error)}`;
  }
});

// Difficulty: applies at once before a game has started, otherwise from the next new game.
$("difficulty").addEventListener("change", event => {
  const index = Number((event.target as HTMLSelectElement).value);
  selectedLevel = levels[index] ?? selectedLevel;

  if (!busy && (game.history().length === 0 || game.isGameOver())) {
    applySelectedLevel();
    render();
  } else {
    renderDifficultyNote();
  }
});

// Adaptive: same rule as the level, it applies at once before a game has started, otherwise from
// the next new game. While it is selected the level list is not used, so it is disabled.
$("adaptive").addEventListener("change", event => {
  selectedAdaptive = (event.target as HTMLInputElement).checked;
  ($("difficulty") as HTMLSelectElement).disabled = selectedAdaptive;

  if (!busy && (game.history().length === 0 || game.isGameOver())) {
    applySelectedLevel();
    render();
  } else {
    renderDifficultyNote();
  }
});

$("engine-settings").addEventListener("click", openEngineDialog);

$("engine-dialog-close").addEventListener("click", () => {
  ($("engine-dialog") as HTMLDialogElement).close();
});

$("engine-dialog").addEventListener("close", () => {
  window.clearTimeout(benchmarkTimer);
});

// Check backend connection.
async function connect() {
  try {
    const response = await fetch(
      "http://127.0.0.1:8787/api/health"
    );

    if (!response.ok) {
      throw new Error("Backend returned an error");
    }

    const health = await response.json() as { engine_id?: string };
    engineName = health.engine_id ?? "";

    $("connection").textContent = "Engine connected";
    $("message").textContent = "Ready to play.";

    await loadDifficulties();

  } catch {
    $("connection").textContent = "Backend offline";

    $("message").textContent =
      "Start the Rust backend first: cd backend && cargo run --release";
  }
}

render();
scheduleContinuousAnalysis();
void connect();