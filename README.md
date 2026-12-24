<p align="center"><img src="frontend/public/icon-192.png" alt="Gossan logo" width="128" height="128" /></p>

# Gossan (local GUI)

A local human-vs-Gossan application (Gossan was called RustChessEngine; the GitHub repositories keep that
name). The Rust chess engine is cloned into
`backend/engine` by `./setup.sh` and built as a release UCI executable.

## Requirements

- Rust stable (`rustup` / `cargo`)
- Node.js 20+
- npm

## Setup and run

```bash
./setup.sh
```

Then, in one terminal:

```bash
cd backend
cargo run --release
```

In another terminal:

```bash
cd frontend
npm run dev
```

Open the local URL printed by Vite (normally http://localhost:5173).

The backend listens on `127.0.0.1:8787`. It launches the engine once and keeps
the process alive between moves. Set `ENGINE_PATH` if you want to use a different
UCI executable.

## Features

- Human vs engine, either color
- Legal move handling, castling, en passant, promotions
- Undo, restart, move list, FEN display
- Adjustable engine move time and Hash size
- Persistent UCI process
- Local-only API binding
- Difficulty levels from Beginner 100 to Expert 2400, plus Maximum (the default, unmodified engine)
- Engine settings panel and benchmark view (see below)
- **Adaptive** mode: the engine estimates your level from your moves and plays above it (see below)

## Adaptive mode

Tick **Adaptive** (under the Game panel) to play an engine that learns how strong you are during the game and
plays about 300 levels above that, favouring moves in your style when several are equally good. It needs an engine
build that includes the `Adaptive` option (Gossan's adaptive mode); with an older engine the checkbox is
hidden and a request for it is refused with HTTP 501.

- Like a difficulty level, a change made during a game applies from the next new game. While Adaptive is ticked the
  level list is not used. The evaluation bar always uses the full-strength engine and never ponders under Adaptive.
- The note under the selector shows what the engine has learned (`your level ≈ …, playing ≈ …`). These numbers are
  on the engine's own level scale, not a chess.com or Lichess rating, and the estimate is rough above about level 1400.
- The engine only sees the position it is sent each move, so it works out your move from the position it left; the
  model is reset by each new game.
- API: `POST /api/engine/move` accepts `adaptive: true` with `mode: play` (not together with `elo`) and optionally
  `adaptive_margin` (0-1000, default 300); the reply carries `adaptive: {opponent_level, target, analysed}`.
  `GET /api/health` and `GET /api/difficulties` report `adaptive_supported`.

## Difficulty levels

Pick a level in the **Difficulty** selector (Game panel). The number in a level's name is its
*target* Elo. It is a goal, not a measurement: a level shows an estimated Elo only after it has been
benchmarked against Stockfish (see `backend/engine/BENCHMARKING.md`), and until then it is labelled
"Not benchmarked yet".

- **Maximum** is the default and is the unmodified engine; the other levels never change it.
- A change made before a game starts applies at once; a change made mid-game applies from the next
  new game. The app never changes your selection on its own.
- The evaluation bar always uses the full-strength engine, whatever level you play against.
- **Pondering (Maximum only).** While you are thinking, the engine searches the position on the board with
  no time limit (the evaluation bar shows that search's latest score). When you move, it stops and the bot's
  search starts from the table that search filled. At Maximum the table is kept for the whole game and emptied
  when a new game starts; reduced levels still start every move from an empty table and never ponder. A ponder
  nobody has asked about for 5 seconds (tab closed, game over) is stopped. `POST /api/engine/move` accepts
  `ponder: true` with `mode: analysis` for this.
- **Hash memory** is the size of the engine's table for both the bot's moves and the evaluation bar,
  and it stays at that size. A new size takes effect on the next move (the first move after a change
  is slower while the table is reallocated; at 2048 MB that is about a second).
- **Engine settings** shows the selected level's target Elo, estimated Elo, calibration status,
  search limits and engine version, and the latest benchmark or calibration run, including live
  progress while `elo_bench` is running.
- **Opening book.** The bot's moves use the engine's hybrid opening book: four specialised repertoires (Ruy Lopez,
  Catalan, Sicilian Najdorf, Nimzo-Indian), then the original general book, then the normal search. The evaluation bar
  never uses a book. Set the `BOOK_MODE` environment variable to `hybrid` (default), `legacy` (the original book
  behaviour) or `off`. See `backend/engine/BOOK.md` for the settings and for exactly what data is and is not verified.
- Difficulty needs an engine build that includes the difficulty system. With an older engine the
  selector is disabled and the app plays at full strength; a request for a level is refused rather
  than silently played at full strength.

- NNUE. If the engine has NNUE support, the backend loads `nnue/net_r3.nnue` (looked up in the engine's source
  folder and in `backend/engine/nnue/`) or the net named by `NNUE_FILE` (`NNUE_FILE=off` disables it). The net is
  used for Maximum strength and for the evaluation bar only; the difficulty levels and Adaptive mode keep the
  handcrafted evaluation they were calibrated on. The backend log says whether a net was loaded, and
  `/api/health` reports it in `nnue`.

Optional backend settings (environment variables): `ENGINE_PATH`, `BOOK_MODE`, `NNUE_FILE`, `BACKEND_ADDR` (default
`127.0.0.1:8787`), `BENCHMARK_DIR` (default `backend/engine/benchmarks`) and `CALIBRATION_FILE`
(default `<BENCHMARK_DIR>/calibration.json`, loaded if present).

API additions: `POST /api/engine/move` accepts `elo` (100-2499; omitted or 2500+ = full strength) and
`mode` (`play`, the default, or `analysis`, which is always full strength);
`GET /api/difficulties` lists the levels with their calibration status;
`GET /api/benchmarks/latest` returns the newest benchmark report and/or its live progress.

## Tests

```bash
cd backend && cargo test --release          # API tests, against the real engine binary
cd frontend && npm install --no-save jsdom && npm run test:gui   # needs the backend running
```

The GUI test runs the app in jsdom: it checks what the app sends and shows, not its appearance.

## Notes

The current engine UCI implementation returns `bestmove`, but does not emit
standard iterative `info depth/score/nodes/nps` lines. Consequently this UI
shows the selected search time, but does not invent live search statistics.
The application relies on the engine's own UCI implementation for search.

The engine repository is cloned from:
https://github.com/MatN23/RustChessEngine

The setup script uses the repository's actual binary name, `chess_uci`, and
builds it with `--no-default-features` to avoid enabling optional Python bindings.
