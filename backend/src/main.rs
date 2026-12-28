use anyhow::{anyhow, Context, Result};
use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::{sleep, timeout},
};
use tower_http::cors::CorsLayer;

struct UciProcess {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    /// The engine's `id name`.
    id_name: String,
    /// Whether the engine advertises `UCI_LimitStrength` (difficulty levels).
    supports_difficulty: bool,
    /// The Hash size (MB) currently set in the engine, so it is only re-sent when it changes.
    hash_mb: Option<u32>,
    /// Whether the engine has the hybrid opening book (`BookMode` option).
    supports_book: bool,
    /// The `BookMode` currently set in the engine, so it is only re-sent when it changes.
    book_mode: Option<&'static str>,
    /// Whether the engine has the `Adaptive` option (plays like the opponent, but better).
    supports_adaptive: bool,
    /// The `Adaptive` / `AdaptiveMargin` values currently set in the engine, so they are only
    /// re-sent when they change.
    adaptive: Option<bool>,
    adaptive_margin: Option<u32>,
    /// The name of the NNUE net loaded into the engine (`NNUE_FILE`), if any. NNUE is only used
    /// for full-strength play and for the evaluation bar: the difficulty levels were calibrated
    /// on the handcrafted evaluation, so they keep using it.
    nnue_net: Option<String>,
    /// The `UseNNUE` value currently set in the engine, so it is only re-sent when it changes.
    nnue_on: Option<bool>,
    /// Whether the engine has the `UseNNUE` and `EvalFile` options.
    supports_nnue: bool,
    /// The opening-book mode for the bot's own moves (`BOOK_MODE`: hybrid, legacy or off).
    play_book_mode: &'static str,
    /// Bytes of an engine line that has been read but is not complete yet. A read that is
    /// abandoned by a timeout leaves its partial line here, and the next read continues it.
    partial: String,
    /// The position the engine is pondering right now (a `go infinite` is running), if any.
    ponder: Option<PonderState>,
}

/// The engine is thinking about the position on the board while the human is to move. It has
/// no time limit: it runs until the human has moved (or nobody is asking any more).
struct PonderState {
    fen: String,
    /// The engine's latest scored `info` line for that position, so every poll can show it.
    last_info: Option<String>,
    /// When the GUI last asked about this position; an idle ponder is stopped.
    last_request: Instant,
}

/// How long one poll of a running ponder waits for fresh `info` lines before it answers.
const PONDER_POLL: Duration = Duration::from_millis(250);
/// A ponder nobody has asked about for this long is stopped (the browser tab was closed, the
/// game ended, ...), so the engine never keeps a core busy for nothing.
const PONDER_IDLE_STOP: Duration = Duration::from_secs(5);

/// Lowest and highest Elo a request may ask for. 2500 and above means full strength.
const MIN_ELO: u32 = 100;
const MAX_ELO: u32 = 2500;

impl UciProcess {
    async fn start(path: &PathBuf) -> Result<Self> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("Failed to launch engine at {}", path.display()))?;

        let input = child.stdin.take()
            .ok_or_else(|| anyhow!("Engine stdin unavailable"))?;
        let stdout = child.stdout.take()
            .ok_or_else(|| anyhow!("Engine stdout unavailable"))?;

        let mut process = Self {
            child,
            input,
            output: BufReader::new(stdout),
            id_name: String::new(),
            supports_difficulty: false,
            hash_mb: None,
            supports_book: false,
            book_mode: None,
            supports_adaptive: false,
            adaptive: None,
            adaptive_margin: None,
            nnue_net: None,
            nnue_on: None,
            supports_nnue: false,
            play_book_mode: match env::var("BOOK_MODE").ok().as_deref() {
                Some("legacy") => "legacy",
                Some("off") => "off",
                _ => "hybrid",
            },
            partial: String::new(),
            ponder: None,
        };

        process.send("uci").await?;
        let handshake = process.read_until("uciok", Duration::from_secs(10)).await?;
        for line in &handshake {
            if let Some(name) = line.strip_prefix("id name ") {
                process.id_name = name.trim().to_string();
            }
            if line.starts_with("option name UCI_LimitStrength ") {
                process.supports_difficulty = true;
            }
            if line.starts_with("option name Adaptive type ") {
                process.supports_adaptive = true;
            }
            if line.starts_with("option name UseNNUE ") {
                process.supports_nnue = true;
            }
            if line.starts_with("option name BookMode ") {
                process.supports_book = true;
            }
        }
        process.send("isready").await?;
        process.read_until("readyok", Duration::from_secs(10)).await?;

        Ok(process)
    }

    async fn send(&mut self, command: &str) -> Result<()> {
        self.input.write_all(command.as_bytes()).await?;
        self.input.write_all(b"\n").await?;
        self.input.flush().await?;
        Ok(())
    }

    /// Reads one engine line, waiting at most `limit`. `Ok(None)` means nothing complete arrived
    /// in time; bytes of a half-read line are kept for the next call.
    async fn read_line_timeout(&mut self, limit: Duration) -> Result<Option<String>> {
        match timeout(limit, self.output.read_line(&mut self.partial)).await {
            Err(_) => Ok(None),
            Ok(Err(e)) => Err(e.into()),
            Ok(Ok(0)) => Err(anyhow!("Engine closed its output")),
            Ok(Ok(_)) => Ok(Some(std::mem::take(&mut self.partial).trim().to_string())),
        }
    }

    async fn read_until(
        &mut self,
        marker: &str,
        limit: Duration,
    ) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        let deadline = Instant::now() + limit;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some(clean) = self.read_line_timeout(remaining).await? else {
                return Err(anyhow!("Timed out waiting for engine response"));
            };
            let matched = clean == marker || clean.starts_with(&format!("{marker} "));
            lines.push(clean);
            if matched {
                return Ok(lines);
            }
        }
    }

    /// Loads an NNUE net into the engine. The engine keeps the handcrafted evaluation unless
    /// `UseNNUE` is on, and `EvalFile` must be set before `UseNNUE`. On any error the engine is
    /// left on the handcrafted evaluation and the error is returned.
    async fn load_nnue(&mut self, path: &Path) -> Result<()> {
        if !self.supports_nnue {
            return Err(anyhow!("this engine build has no NNUE support"));
        }
        self.send(&format!("setoption name EvalFile value {}", path.display())).await?;
        self.send("setoption name UseNNUE value true").await?;
        self.send("isready").await?;
        let lines = self.read_until("readyok", Duration::from_secs(30)).await?;
        if let Some(bad) = lines.iter().find(|l| l.starts_with("info string NNUE load failed") || l.starts_with("info string UseNNUE:")) {
            self.send("setoption name UseNNUE value false").await?;
            self.send("isready").await?;
            self.read_until("readyok", Duration::from_secs(10)).await?;
            return Err(anyhow!("{bad}"));
        }
        self.nnue_net = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.nnue_on = Some(true);
        Ok(())
    }

    /// Loads a saved calibration table into the engine so level statuses can be reported.
    async fn load_calibration(&mut self, path: &Path) -> Result<()> {
        self.send(&format!(
            "setoption name CalibrationFile value {}",
            path.display()
        )).await?;
        self.send("isready").await?;
        self.read_until("readyok", Duration::from_secs(10)).await?;
        Ok(())
    }

    /// The engine's level catalog (`difficulties` UCI command), as JSON.
    async fn difficulties(&mut self) -> Result<serde_json::Value> {
        self.send("difficulties").await?;
        let lines = self.read_until("difficulties", Duration::from_secs(5)).await?;
        let line = lines.last().ok_or_else(|| anyhow!("Engine returned no output"))?;
        let json = line.strip_prefix("difficulties ").unwrap_or("null");
        Ok(serde_json::from_str(json)?)
    }

    /// Writes the options a search needs (opening book, strength, Hash size) and, when asked,
    /// starts a new game (`ucinewgame` empties the table). The engine must not be searching.
    async fn configure(
        &mut self,
        hash_mb: u32,
        elo: Option<u32>,
        adaptive: Option<u32>,
        clear_hash: bool,
        analysis: bool,
    ) -> Result<()> {
        // The evaluation bar must always get a real search score, so analysis never uses an
        // opening book; the bot's own moves use the configured book mode (hybrid by default).
        if self.supports_book {
            let wanted = if analysis { "off" } else { self.play_book_mode };
            if self.book_mode != Some(wanted) {
                self.send(&format!("setoption name BookMode value {wanted}")).await?;
                self.book_mode = Some(wanted);
            }
        }

        if self.supports_difficulty {
            match elo {
                Some(elo) => {
                    self.send("setoption name UCI_LimitStrength value true").await?;
                    self.send(&format!("setoption name UCI_Elo value {elo}")).await?;
                }
                None => self.send("setoption name UCI_LimitStrength value false").await?,
            }
        } else if elo.is_some() {
            return Err(anyhow!(
                "This engine build has no difficulty levels. Rebuild the engine (see README)."
            ));
        }

        // Adaptive mode is only for the bot's own moves; every other search switches it off, so
        // it can never leak into the evaluation bar.
        if self.supports_adaptive {
            let on = adaptive.is_some();
            if self.adaptive != Some(on) {
                self.send(&format!("setoption name Adaptive value {on}")).await?;
                self.adaptive = Some(on);
            }
            if let Some(margin) = adaptive {
                if self.adaptive_margin != Some(margin) {
                    self.send(&format!("setoption name AdaptiveMargin value {margin}")).await?;
                    self.adaptive_margin = Some(margin);
                }
            }
        } else if adaptive.is_some() {
            return Err(anyhow!(
                "This engine build has no adaptive mode. Rebuild the engine (see README)."
            ));
        }

        // NNUE only for full-strength play and the evaluation bar (see `nnue_net`).
        if self.nnue_net.is_some() {
            let on = elo.is_none() && adaptive.is_none();
            if self.nnue_on != Some(on) {
                self.send(&format!("setoption name UseNNUE value {on}")).await?;
                self.nnue_on = Some(on);
            }
        }

        // Resizing reallocates (and empties) the table, so it is only done when the requested size
        // really changes. Play and analysis requests use the same size, so the table keeps the
        // size chosen in the GUI.
        let hash_mb = hash_mb.clamp(16, 4096);
        if self.hash_mb != Some(hash_mb) {
            self.send(&format!("setoption name Hash value {hash_mb}")).await?;
            self.hash_mb = Some(hash_mb);
        }

        if clear_hash {
            self.send("ucinewgame").await?;
        }
        Ok(())
    }

    /// Stops the running ponder (if any) and discards its output, including its `bestmove`.
    /// Whatever it searched stays in the engine's table for the search that follows.
    async fn stop_ponder(&mut self) -> Result<()> {
        if self.ponder.take().is_some() {
            self.send("stop").await?;
            self.read_until("bestmove", Duration::from_secs(10)).await?;
        }
        Ok(())
    }

    /// Stops a ponder that nobody has asked about for `PONDER_IDLE_STOP`.
    async fn stop_idle_ponder(&mut self) {
        let idle = matches!(&self.ponder, Some(p) if p.last_request.elapsed() >= PONDER_IDLE_STOP);
        if idle {
            if let Err(e) = self.stop_ponder().await {
                eprintln!("could not stop the idle ponder: {e:#}");
            }
        }
    }

    /// Evaluation-bar request for a position where the human is to move: the engine ponders it
    /// with no time limit instead of searching it for a fixed time.
    ///
    /// The first request for a position starts `go infinite`; later requests for the same
    /// position leave that search running and just report its latest score. A request for any
    /// other position (the human has moved) ends the ponder first, so the bot's next search
    /// starts from a table that already holds what the ponder found.
    async fn ponder_position(
        &mut self,
        fen: &str,
        hash_mb: u32,
        clear_hash: bool,
    ) -> Result<SearchResponse> {
        if !matches!(&self.ponder, Some(p) if p.fen == fen) {
            self.stop_ponder().await?;
            self.configure(hash_mb, None, None, clear_hash, true).await?;
            self.send(&format!("position fen {}", fen)).await?;
            self.send("go infinite").await?;
            self.ponder = Some(PonderState {
                fen: fen.to_string(),
                last_info: None,
                last_request: Instant::now(),
            });
        }

        // Collect what the engine reports for a moment, then answer without stopping it.
        let deadline = Instant::now() + PONDER_POLL;
        let mut latest = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some(line) = self.read_line_timeout(remaining).await? else { break };
            if line.starts_with("info depth") && line.contains(" score ") {
                latest = Some(line);
            }
        }

        let state = self.ponder.as_mut().ok_or_else(|| anyhow!("ponder state lost"))?;
        state.last_request = Instant::now();
        if latest.is_some() {
            state.last_info = latest;
        }
        Ok(SearchResponse {
            bestmove: None,
            raw: state.last_info.iter().cloned().collect(),
            difficulty: None,
            adaptive: None,
        })
    }

    /// Searches the position. `elo` selects a reduced-strength level; `None` is full strength.
    ///
    /// The engine process is shared by play and analysis requests, so the strength option is
    /// written before every search: a weakened game can never leak into the next analysis.
    ///
    /// `clear_hash` empties the transposition table first (`ucinewgame`). Levels below Maximum
    /// always start from an empty table (their calibration was measured that way). At Maximum
    /// the table is kept for the whole game, so what the engine pondered while the human was
    /// thinking is still there when the bot searches; it is emptied when a new game starts.
    async fn best_move(
        &mut self,
        fen: &str,
        movetime_ms: u64,
        hash_mb: u32,
        elo: Option<u32>,
        adaptive: Option<u32>,
        clear_hash: bool,
        analysis: bool,
    ) -> Result<SearchResponse> {
        self.stop_ponder().await?;
        self.configure(hash_mb, elo, adaptive, clear_hash, analysis).await?;

        self.send(&format!("position fen {}", fen)).await?;
        self.send(&format!(
            "go movetime {}",
            movetime_ms.clamp(50, 120000)
        )).await?;

        let lines = self.read_until(
            "bestmove",
            Duration::from_millis(
                movetime_ms.clamp(50, 120000) + 15000
            ),
        ).await?;
        for line in &lines {
            println!("{line}");
        }

        let line = lines.last()
            .ok_or_else(|| anyhow!("Engine returned no output"))?;

        let best = line
            .split_whitespace()
            .nth(1)
            .unwrap_or("0000")
            .to_string();

        let difficulty = lines.iter().find_map(|l| parse_difficulty_line(l));
        let adaptive_report = lines.iter().find_map(|l| parse_adaptive_line(l));

        if best == "0000" {
            return Ok(SearchResponse {
                bestmove: None,
                raw: lines,
                difficulty,
                adaptive: adaptive_report,
            });
        }

        // Adaptive play must really have happened; never fall back to another strength silently.
        if adaptive.is_some() && adaptive_report.is_none() {
            return Err(anyhow!("The engine did not report adaptive play."));
        }

        // A requested level must actually have been applied; never fall back to full strength
        // silently.
        if let Some(requested) = elo {
            if difficulty.as_ref().map(|d| d.target_elo) != Some(requested) {
                return Err(anyhow!(
                    "The engine did not apply the requested difficulty ({requested})."
                ));
            }
        }

        Ok(SearchResponse {
            bestmove: Some(best),
            raw: lines,
            difficulty,
            adaptive: adaptive_report,
        })
    }
}

/// What the engine reported about the level it played, from its `info string difficulty` line.
#[derive(Serialize)]
struct AppliedDifficulty {
    label: String,
    target_elo: u32,
    /// How the move was chosen (Sampled, Mistake, Mate, Book, Forced).
    pick: String,
}

/// Parses `info string difficulty Beginner_800 target 800 pick Sampled rank 3 loss 40`.
fn parse_difficulty_line(line: &str) -> Option<AppliedDifficulty> {
    let rest = line.strip_prefix("info string difficulty ")?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let value_after = |key: &str| {
        words.iter().position(|w| *w == key).and_then(|i| words.get(i + 1)).copied()
    };
    Some(AppliedDifficulty {
        label: words.first()?.replace('_', " "),
        target_elo: value_after("target")?.parse().ok()?,
        pick: value_after("pick").unwrap_or("").to_string(),
    })
}

/// What the engine reported about its model of the opponent, from `info string adaptive ...`.
#[derive(Serialize)]
struct AdaptiveReport {
    /// Estimated level of the opponent, on the engine's own difficulty scale (not a rating).
    opponent_level: f64,
    /// The level the engine played this move at.
    target: f64,
    /// Opponent moves the estimate is based on.
    analysed: u32,
}

/// Parses `info string adaptive opponent_level 1600 target 1900 analysed 0 style ...`.
fn parse_adaptive_line(line: &str) -> Option<AdaptiveReport> {
    let rest = line.strip_prefix("info string adaptive ")?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let value_after = |key: &str| {
        words.iter().position(|w| *w == key).and_then(|i| words.get(i + 1)).copied()
    };
    Some(AdaptiveReport {
        opponent_level: value_after("opponent_level")?.parse().ok()?,
        target: value_after("target")?.parse().ok()?,
        analysed: value_after("analysed")?.parse().ok()?,
    })
}

#[derive(Clone)]
struct AppState {
    engine: Arc<Mutex<UciProcess>>,
    /// A second, small engine that only rates the human's moves, so feedback never interrupts
    /// the opponent's search or its hash table.
    coach: Arc<Mutex<UciProcess>>,
    engine_name: Arc<String>,
    supports_difficulty: bool,
    supports_adaptive: bool,
    nnue: Arc<Option<String>>,
    benchmark_dir: Arc<PathBuf>,
}

#[derive(Deserialize)]
struct MoveRequest {
    fen: String,
    #[serde(default = "default_movetime")]
    movetime_ms: u64,
    #[serde(default = "default_hash")]
    hash_mb: u32,
    /// Target Elo of the level to play (100-2499). Absent or 2500+ means full strength.
    #[serde(default)]
    elo: Option<u32>,
    /// `play` (the opponent's move; uses `elo`) or `analysis` (evaluation bar; always full
    /// strength). Defaults to `play`.
    #[serde(default)]
    mode: Option<String>,
    /// Set by the GUI on the first request of a new game. Analysis requests only clear the
    /// engine's hash table when this is set; the bot's own moves (`play`) always do.
    #[serde(default)]
    new_game: Option<bool>,
    /// `analysis` only: the human is to move in this position and the bot is at full strength,
    /// so the engine ponders it with no time limit instead of searching it for `movetime_ms`.
    /// The next request for a different position ends the ponder. Ignored for `play`.
    #[serde(default)]
    ponder: Option<bool>,
    /// `play` only: play like the opponent, but better (the engine's `Adaptive` option). Cannot be
    /// combined with `elo`. The engine learns from the positions it is sent during one game.
    #[serde(default)]
    adaptive: Option<bool>,
    /// Levels above the estimated opponent level to play at (0-1000, default 300).
    #[serde(default)]
    adaptive_margin: Option<u32>,
}

fn default_movetime() -> u64 { 1000 }
fn default_hash() -> u32 { 128 }

#[derive(Serialize)]
struct SearchResponse {
    adaptive: Option<AdaptiveReport>,
    bestmove: Option<String>,
    raw: Vec<String>,
    /// Present when a reduced-strength level was played.
    difficulty: Option<AppliedDifficulty>,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    engine: &'static str,
    engine_id: String,
    difficulty_supported: bool,
    adaptive_supported: bool,
    /// The NNUE net used for full-strength play and the evaluation bar, if one is loaded.
    nnue: Option<String>,
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        engine: "Gossan UCI",
        engine_id: state.engine_name.as_ref().clone(),
        difficulty_supported: state.supports_difficulty,
        adaptive_supported: state.supports_adaptive,
        nnue: state.nnue.as_ref().clone(),
    })
}

/// The level list for the selector and settings panel, straight from the engine's own table.
async fn difficulties(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !state.supports_difficulty {
        return Ok(Json(serde_json::json!({
            "supported": false,
            "engine": state.engine_name.as_ref(),
            "default_index": 0,
            "levels": [],
            "calibration_file": null,
            "adaptive_supported": state.supports_adaptive,
            "nnue": state.nnue.as_ref(),
        })));
    }

    let mut engine = state.engine.lock().await;
    let mut catalog = engine
        .difficulties()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, format!("Engine error: {e:#}")))?;

    if let Some(obj) = catalog.as_object_mut() {
        obj.insert("supported".into(), true.into());
        obj.insert("engine".into(), state.engine_name.as_ref().clone().into());
        obj.insert("adaptive_supported".into(), state.supports_adaptive.into());
        obj.insert("nnue".into(), serde_json::json!(state.nnue.as_ref()));
    }
    Ok(Json(catalog))
}

/// Reads a JSON file if it exists; a missing or unreadable file is simply "not there yet" (a
/// progress file may be replaced while it is being read).
fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// The newest benchmark run under the benchmark directory: its `report.json` (written when the
/// run finishes) and its `progress.json` (written while it runs). Either may be `null`.
async fn latest_benchmark(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let not_found = || (StatusCode::NOT_FOUND, "No benchmark results yet.".to_string());

    let newest = fs::read_dir(state.benchmark_dir.as_ref())
        .map_err(|_| not_found())?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let dir = entry.path();
            dir.join("report.json").is_file() || dir.join("progress.json").is_file()
        })
        .filter_map(|entry| {
            // Newest activity wins: a running benchmark keeps updating its progress file.
            let dir = entry.path();
            let modified = ["report.json", "progress.json"]
                .iter()
                .filter_map(|f| fs::metadata(dir.join(f)).ok()?.modified().ok())
                .max()?;
            Some((modified, entry))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, entry)| entry)
        .ok_or_else(not_found)?;

    let report = read_json(&newest.path().join("report.json"));
    let progress = read_json(&newest.path().join("progress.json"));
    if report.is_none() && progress.is_none() {
        return Err(not_found());
    }

    Ok(Json(serde_json::json!({
        "dir": newest.file_name().to_string_lossy(),
        "report": report,
        "progress": progress,
    })))
}

/// Feedback engine limits: one thread, a 64 MB table, two short searches per human move.
const COACH_HASH_MB: u32 = 64;
const COACH_MOVETIME_MS: u64 = 200;

#[derive(Deserialize)]
struct FeedbackRequest {
    /// Position before the human's move.
    fen: String,
    /// Position after it. The GUI only asks when the game is not over.
    fen_after: String,
    /// The move played, in UCI notation (`e2e4`, `e7e8q`).
    #[serde(rename = "move")]
    played: String,
}

#[derive(Serialize)]
struct FeedbackResponse {
    verdict: &'static str,
    best_move: String,
    /// Drop in the mover's winning chances, in percentage points.
    win_loss: f64,
    /// The mover's winning chances before and after the move (0-100).
    win_before: f64,
    win_after: f64,
}

/// Winning chance (0-100) for the side to move, from the last score the engine reported.
fn win_chance(lines: &[String]) -> Option<f64> {
    lines.iter().rev().filter(|l| l.starts_with("info ")).find_map(|line| {
        let mut words = line.split_whitespace().skip_while(|w| *w != "score").skip(1);
        let kind = words.next()?;
        let value: i32 = words.next()?.parse().ok()?;
        let cp = match kind {
            "cp" => value.clamp(-1500, 1500),
            "mate" if value > 0 => 10_000,
            "mate" => -10_000,
            _ => return None,
        };
        Some(100.0 / (1.0 + (-0.00368208 * f64::from(cp)).exp()))
    })
}

/// The engine's search answers from its opening book up to move 15, even with `BookMode` off,
/// and then reports no score. A later move number makes it really search; the position is the same.
fn past_book(fen: &str) -> String {
    let mut fields: Vec<&str> = fen.split_whitespace().collect();
    if let Some(number) = fields.get_mut(5) {
        *number = "40";
    }
    fields.join(" ")
}

fn verdict(is_best: bool, win_loss: f64) -> &'static str {
    match win_loss {
        _ if is_best => "Best move",
        l if l >= 30.0 => "Blunder",
        l if l >= 20.0 => "Mistake",
        l if l >= 10.0 => "Inaccuracy",
        l if l >= 3.0 => "Good move",
        _ => "Excellent move",
    }
}

async fn feedback(
    State(state): State<AppState>,
    Json(request): Json<FeedbackRequest>,
) -> Result<Json<FeedbackResponse>, (StatusCode, String)> {
    // Both FENs go into a UCI command, so a line break must not get through.
    let bad_fen = |f: &str| f.len() > 256 || !f.contains(' ') || f.chars().any(char::is_control);
    if bad_fen(&request.fen) || bad_fen(&request.fen_after) {
        return Err((StatusCode::BAD_REQUEST, "Invalid FEN input".into()));
    }
    let engine_error = |e: anyhow::Error| (StatusCode::BAD_GATEWAY, format!("Feedback engine error: {e:#}"));
    let no_score = || (StatusCode::BAD_GATEWAY, "Feedback engine reported no score".to_string());

    let mut coach = state.coach.lock().await;
    let mut search = Vec::new();
    for fen in [&request.fen, &request.fen_after] {
        search.push(
            coach
                .best_move(&past_book(fen), COACH_MOVETIME_MS, COACH_HASH_MB, None, None, false, true)
                .await
                .map_err(engine_error)?,
        );
    }

    let before = win_chance(&search[0].raw).ok_or_else(no_score)?;
    // The second score is from the opponent's point of view.
    let after = 100.0 - win_chance(&search[1].raw).ok_or_else(no_score)?;
    let best_move = search[0].bestmove.clone().ok_or_else(no_score)?;
    let is_best = best_move == request.played;
    let win_loss = if is_best { 0.0 } else { (before - after).max(0.0) };

    Ok(Json(FeedbackResponse { verdict: verdict(is_best, win_loss), best_move, win_loss, win_before: before, win_after: after }))
}

async fn engine_move(
    State(state): State<AppState>,
    Json(request): Json<MoveRequest>,
) -> Result<Json<SearchResponse>, (StatusCode, String)> {
    if request.fen.len() > 256 || !request.fen.contains(' ') {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid FEN input".into(),
        ));
    }

    let mode = request.mode.as_deref().unwrap_or("play");
    if mode != "play" && mode != "analysis" {
        return Err((
            StatusCode::BAD_REQUEST,
            "mode must be \"play\" or \"analysis\"".into(),
        ));
    }
    if matches!(request.elo, Some(elo) if elo < MIN_ELO) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("elo must be at least {MIN_ELO}"),
        ));
    }

    // Analysis is always full strength; so is any Elo at or above the maximum.
    let elo = match (mode, request.elo) {
        ("play", Some(elo)) if elo < MAX_ELO => Some(elo),
        _ => None,
    };

    let adaptive = match (mode, request.adaptive.unwrap_or(false)) {
        ("play", true) => Some(request.adaptive_margin.unwrap_or(300).min(1000)),
        _ => None,
    };
    if adaptive.is_some() && elo.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "adaptive and elo cannot be combined".into(),
        ));
    }
    if adaptive.is_some() && !state.supports_adaptive {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "This engine build has no adaptive mode. Rebuild the engine (see README).".into(),
        ));
    }

    if elo.is_some() && !state.supports_difficulty {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "This engine build has no difficulty levels. Rebuild the engine (see README).".into(),
        ));
    }

    let mut engine = state.engine.lock().await;

    let new_game = request.new_game.unwrap_or(false);
    let engine_error = |e: anyhow::Error| (StatusCode::BAD_GATEWAY, format!("Engine error: {e:#}"));

    if mode == "analysis" && request.ponder.unwrap_or(false) {
        let result = engine
            .ponder_position(&request.fen, request.hash_mb, new_game)
            .await
            .map_err(engine_error)?;
        return Ok(Json(result));
    }

    // A reduced level always starts from an empty table, as it always has. Maximum keeps its
    // table for the whole game (so what was pondered survives) and starts empty per new game.
    let clear_hash = new_game || (mode == "play" && elo.is_some());
    let result = engine
        .best_move(
            &request.fen,
            request.movetime_ms,
            request.hash_mb,
            elo,
            adaptive,
            clear_hash,
            mode == "analysis",
        )
        .await
        .map_err(engine_error)?;

    Ok(Json(result))
}

#[tokio::main]
async fn main() -> Result<()> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let default_engine =
        manifest.join("engine/target/release/chess_uci");

    let engine_path = env::var_os("ENGINE_PATH")
        .map(PathBuf::from)
        .unwrap_or(default_engine);

    if !engine_path.exists() {
        return Err(anyhow!(
            "Engine executable not found at {}. Run ../setup.sh first or set ENGINE_PATH.",
            engine_path.display()
        ));
    }

    let mut process = UciProcess::start(&engine_path).await?;

    // Saved calibration results (if any) are reported next to each level. Benchmark output
    // stays in its own directory, separate from application data.
    let benchmark_dir = env::var_os("BENCHMARK_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("engine/benchmarks"));
    let calibration_file = env::var_os("CALIBRATION_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| benchmark_dir.join("calibration.json"));

    if process.supports_difficulty && calibration_file.is_file() {
        process.load_calibration(&calibration_file).await?;
        println!("Loaded calibration from {}", calibration_file.display());
    }

    // NNUE: `NNUE_FILE=/path/net.nnue` picks a net, `NNUE_FILE=off` turns it off. Without it the
    // backend looks for `nnue/net_r3.nnue` in the engine's source folder (three levels above
    // `target/release/chess_uci`) and in `backend/engine/nnue/`.
    if process.supports_nnue {
        let chosen = match env::var("NNUE_FILE") {
            Ok(v) if v.eq_ignore_ascii_case("off") => None,
            Ok(v) if !v.is_empty() => Some(PathBuf::from(v)),
            _ => {
                let mut found = None;
                for dir in engine_path.ancestors().skip(1).take(3).map(Path::to_path_buf).chain([manifest.join("engine")]) {
                    let candidate = dir.join("nnue/net_r3.nnue");
                    if candidate.is_file() {
                        found = Some(candidate);
                        break;
                    }
                }
                found
            }
        };
        if let Some(path) = chosen {
            // The engine runs from this process's folder, so hand it an absolute path.
            let path = fs::canonicalize(&path).unwrap_or(path);
            match process.load_nnue(&path).await {
                Ok(()) => println!("NNUE: using {} for full-strength play and the evaluation bar", path.display()),
                Err(e) => eprintln!("NNUE: could not load {}: {e:#} (using the handcrafted evaluation)", path.display()),
            }
        } else {
            println!("NNUE: no net found (set NNUE_FILE to use one); using the handcrafted evaluation");
        }
    }

    let mut coach = UciProcess::start(&engine_path).await?;
    coach.send("setoption name Threads value 1").await?;

    let state = AppState {
        coach: Arc::new(Mutex::new(coach)),
        nnue: Arc::new(process.nnue_net.clone()),
        engine_name: Arc::new(process.id_name.clone()),
        supports_difficulty: process.supports_difficulty,
        supports_adaptive: process.supports_adaptive,
        benchmark_dir: Arc::new(benchmark_dir),
        engine: Arc::new(Mutex::new(process)),
    };

    // Watchdog: a ponder has no time limit, so make sure it cannot outlive its user. When the
    // GUI stops asking about the position (tab closed, game over), the engine is stopped.
    let watchdog = Arc::clone(&state.engine);
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_secs(1)).await;
            watchdog.lock().await.stop_idle_ponder().await;
        }
    });

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/feedback", post(feedback))
        .route("/api/difficulties", get(difficulties))
        .route("/api/benchmarks/latest", get(latest_benchmark))
        .route("/api/engine/move", post(engine_move))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let address = env::var("BACKEND_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".to_string());
    let listener = tokio::net::TcpListener::bind(&address).await?;

    println!("Gossan backend listening on http://{address}");

    axum::serve(listener, app).await?;

    Ok(())
}