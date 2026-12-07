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
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::timeout,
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
    /// The opening-book mode for the bot's own moves (`BOOK_MODE`: hybrid, legacy or off).
    play_book_mode: &'static str,
}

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
            play_book_mode: match env::var("BOOK_MODE").ok().as_deref() {
                Some("legacy") => "legacy",
                Some("off") => "off",
                _ => "hybrid",
            },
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

    async fn read_until(
        &mut self,
        marker: &str,
        limit: Duration,
    ) -> Result<Vec<String>> {
        let mut lines = Vec::new();

        timeout(limit, async {
            loop {
                let mut line = String::new();
                let count = self.output.read_line(&mut line).await?;

                if count == 0 {
                    return Err(anyhow!("Engine closed its output"));
                }

                let clean = line.trim().to_string();
                let matched =
                    clean == marker || clean.starts_with(&format!("{marker} "));

                lines.push(clean);

                if matched {
                    return Ok(());
                }
            }
        })
        .await
        .map_err(|_| anyhow!("Timed out waiting for engine response"))??;

        Ok(lines)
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

    /// Searches the position. `elo` selects a reduced-strength level; `None` is full strength.
    ///
    /// The engine process is shared by play and analysis requests, so the strength option is
    /// written before every search: a weakened game can never leak into the next analysis.
    ///
    /// `clear_hash` empties the transposition table first (`ucinewgame`). The bot's own moves
    /// always start from an empty table, as before; evaluation-bar analysis only does so when a
    /// new game has started, so it no longer wipes the table every few hundred milliseconds.
    async fn best_move(
        &mut self,
        fen: &str,
        movetime_ms: u64,
        hash_mb: u32,
        elo: Option<u32>,
        clear_hash: bool,
        analysis: bool,
    ) -> Result<SearchResponse> {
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

        if best == "0000" {
            return Ok(SearchResponse {
                bestmove: None,
                raw: lines,
                difficulty,
            });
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

#[derive(Clone)]
struct AppState {
    engine: Arc<Mutex<UciProcess>>,
    engine_name: Arc<String>,
    supports_difficulty: bool,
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
}

fn default_movetime() -> u64 { 1000 }
fn default_hash() -> u32 { 128 }

#[derive(Serialize)]
struct SearchResponse {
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
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        engine: "RustChessEngine UCI",
        engine_id: state.engine_name.as_ref().clone(),
        difficulty_supported: state.supports_difficulty,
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

    if elo.is_some() && !state.supports_difficulty {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "This engine build has no difficulty levels. Rebuild the engine (see README).".into(),
        ));
    }

    let mut engine = state.engine.lock().await;

    let result = engine
        .best_move(
            &request.fen,
            request.movetime_ms,
            request.hash_mb,
            elo,
            mode == "play" || request.new_game.unwrap_or(false),
            mode == "analysis",
        )
        .await
        .map_err(|e| (
            StatusCode::BAD_GATEWAY,
            format!("Engine error: {e:#}"),
        ))?;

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

    let state = AppState {
        engine_name: Arc::new(process.id_name.clone()),
        supports_difficulty: process.supports_difficulty,
        benchmark_dir: Arc::new(benchmark_dir),
        engine: Arc::new(Mutex::new(process)),
    };

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/difficulties", get(difficulties))
        .route("/api/benchmarks/latest", get(latest_benchmark))
        .route("/api/engine/move", post(engine_move))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let address = env::var("BACKEND_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".to_string());
    let listener = tokio::net::TcpListener::bind(&address).await?;

    println!("RustChess backend listening on http://{address}");

    axum::serve(listener, app).await?;

    Ok(())
}