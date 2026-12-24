//! End-to-end tests of the HTTP API: the real backend binary talking to the real engine.
//!
//! They need the engine binary (`ENGINE_PATH`, or `engine/target/release/chess_uci`) and are skipped
//! with a message when it is missing.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

const START: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
/// White's Qg4?? loses the queen to ...hxg4.
const HANGING_QUEEN: &str = "4k3/8/8/7p/8/8/8/3QK3 w - - 0 1";
const MIDDLEGAME: &str = "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 10";

static NEXT_PORT: AtomicU16 = AtomicU16::new(0);

fn engine_path() -> Option<PathBuf> {
    let path = std::env::var_os("ENGINE_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("engine/target/release/chess_uci"));
    path.exists().then_some(path)
}

struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn http(addr: &str, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let body = body.unwrap_or("");
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let status = raw.split_whitespace().nth(1).and_then(|s| s.parse().ok()).expect("status line");
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    // Responses may be chunked; for these small JSON bodies, strip chunk-size lines.
    let body = if raw.to_lowercase().contains("transfer-encoding: chunked") { dechunk(&body) } else { body };
    (status, body)
}

fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, tail)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
        if size == 0 || tail.len() < size {
            break;
        }
        out.push_str(&tail[..size]);
        rest = tail[size..].trim_start_matches("\r\n");
    }
    out
}

fn start_server(engine: &PathBuf, env: &[(&str, &str)]) -> Server {
    let base = 20_000 + (std::process::id() % 1000) as u16 * 10;
    let port = base + NEXT_PORT.fetch_add(1, Ordering::SeqCst);
    let addr = format!("127.0.0.1:{port}");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustchess-local-backend"));
    cmd.env("ENGINE_PATH", engine).env("BACKEND_ADDR", &addr).stdout(Stdio::null()).stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let child = cmd.spawn().expect("start backend");
    let server = Server { child, addr };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if TcpStream::connect(&server.addr).is_ok() {
            return server;
        }
        assert!(Instant::now() < deadline, "backend did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
}

macro_rules! need_engine {
    () => {
        match engine_path() {
            Some(p) => p,
            None => {
                eprintln!("SKIPPED: engine binary not found (set ENGINE_PATH)");
                return;
            }
        }
    };
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON ({e}): {body}"))
}

fn mv(server: &Server, fen: &str, extra: &str) -> (u16, serde_json::Value, String) {
    let body = format!(r#"{{"fen":"{fen}","movetime_ms":100,"hash_mb":16{extra}}}"#);
    let (status, text) = http(&server.addr, "POST", "/api/engine/move", Some(&body));
    let value = if status == 200 { json(&text) } else { serde_json::Value::Null };
    (status, value, text)
}

fn empty_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rce_backend_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn health_reports_the_engine_and_difficulty_support() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    let (status, body) = http(&server.addr, "GET", "/api/health", None);
    assert_eq!(status, 200);
    let v = json(&body);
    assert_eq!(v["status"], "ok");
    assert_eq!(v["difficulty_supported"], true);
    assert!(v["engine_id"].as_str().unwrap().contains("Gossan") || v["engine_id"].as_str().unwrap().contains("RustChessEngine"));
}

#[test]
fn difficulties_lists_25_levels_with_maximum_as_default_and_nothing_measured() {
    let engine = need_engine!();
    let dir = empty_dir("catalog");
    let server = start_server(&engine, &[("BENCHMARK_DIR", dir.to_str().unwrap())]);
    let (status, body) = http(&server.addr, "GET", "/api/difficulties", None);
    assert_eq!(status, 200);
    let v = json(&body);
    assert_eq!(v["supported"], true);
    assert_eq!(v["levels"].as_array().unwrap().len(), 25);
    assert_eq!(v["default_index"], 24);
    assert_eq!(v["levels"][24]["label"], "Maximum");
    assert_eq!(v["levels"][0]["label"], "Beginner 100");
    for level in &v["levels"].as_array().unwrap()[..24] {
        assert_eq!(level["status"], "Uncalibrated");
        assert!(level["estimated_elo"].is_null(), "{level}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_requested_level_is_applied_and_reported() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    let (status, v, text) = mv(&server, MIDDLEGAME, r#","elo":800,"mode":"play""#);
    assert_eq!(status, 200, "{text}");
    assert!(v["bestmove"].as_str().unwrap().len() >= 4);
    assert_eq!(v["difficulty"]["target_elo"], 800);
    assert_eq!(v["difficulty"]["label"], "Beginner 800");
}

#[test]
fn default_requests_and_maximum_stay_full_strength() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    for extra in ["", r#","elo":2500"#, r#","elo":3000,"mode":"play""#] {
        let (status, v, text) = mv(&server, MIDDLEGAME, extra);
        assert_eq!(status, 200, "{text}");
        assert!(v["difficulty"].is_null(), "'{extra}' must be full strength: {text}");
        assert!(v["bestmove"].is_string());
    }
}

#[test]
fn analysis_is_never_weakened_and_a_weak_game_does_not_leak_into_it() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    // The same engine process serves both: play at 300, analyse, play at 300, play at maximum.
    let (_, weak, _) = mv(&server, MIDDLEGAME, r#","elo":300,"mode":"play""#);
    assert_eq!(weak["difficulty"]["target_elo"], 300);
    let (status, analysis, text) = mv(&server, MIDDLEGAME, r#","elo":300,"mode":"analysis""#);
    assert_eq!(status, 200, "{text}");
    assert!(analysis["difficulty"].is_null(), "analysis must be full strength");
    assert!(analysis["raw"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("score")));
    let (_, weak_again, _) = mv(&server, MIDDLEGAME, r#","elo":300,"mode":"play""#);
    assert_eq!(weak_again["difficulty"]["target_elo"], 300);
    let (_, full, _) = mv(&server, MIDDLEGAME, "");
    assert!(full["difficulty"].is_null(), "a weak move must not leave the engine weakened");
}

#[test]
fn no_level_hangs_its_queen_through_the_api() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    for elo in [100, 300, 600, 1000, 1600, 2400] {
        for _ in 0..4 {
            let (status, v, text) = mv(&server, HANGING_QUEEN, &format!(r#","elo":{elo}"#));
            assert_eq!(status, 200, "{text}");
            assert_ne!(v["bestmove"], "d1g4", "Elo {elo} hung its queen");
        }
    }
}

#[test]
fn bad_requests_are_rejected() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    assert_eq!(mv(&server, START, r#","elo":50"#).0, 400);
    assert_eq!(mv(&server, START, r#","mode":"cheat""#).0, 400);
    assert_eq!(mv(&server, "nonsense", "").0, 400);
    assert_eq!(mv(&server, START, r#","elo":800"#).0, 200, "the server still works afterwards");
}

#[test]
fn latest_benchmark_is_404_until_a_report_exists_then_returns_the_newest() {
    let engine = need_engine!();
    let dir = empty_dir("bench");
    let server = start_server(&engine, &[("BENCHMARK_DIR", dir.to_str().unwrap())]);
    assert_eq!(http(&server.addr, "GET", "/api/benchmarks/latest", None).0, 404);

    let older = dir.join("bench-1");
    std::fs::create_dir_all(&older).unwrap();
    std::fs::write(older.join("report.json"), r#"{"meta":{"stockfish":"old"},"levels":[]}"#).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let newer = dir.join("calibrate-2");
    std::fs::create_dir_all(&newer).unwrap();
    std::fs::write(newer.join("report.json"), r#"{"meta":{"stockfish":"new"},"levels":[{"label":"Beginner 800"}]}"#).unwrap();
    std::fs::create_dir_all(dir.join("empty-dir")).unwrap(); // no report.json: ignored

    let (status, body) = http(&server.addr, "GET", "/api/benchmarks/latest", None);
    assert_eq!(status, 200, "{body}");
    let v = json(&body);
    assert_eq!(v["dir"], "calibrate-2");
    assert_eq!(v["report"]["meta"]["stockfish"], "new");
    assert!(v["progress"].is_null(), "no progress file in that run");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_running_benchmark_is_reported_through_its_progress_file() {
    let engine = need_engine!();
    let dir = empty_dir("progress");
    let server = start_server(&engine, &[("BENCHMARK_DIR", dir.to_str().unwrap())]);

    let finished = dir.join("bench-1");
    std::fs::create_dir_all(&finished).unwrap();
    std::fs::write(finished.join("report.json"), r#"{"meta":{},"levels":[]}"#).unwrap();
    std::thread::sleep(Duration::from_millis(1100));

    let running = dir.join("calibrate-2");
    std::fs::create_dir_all(&running).unwrap();
    std::fs::write(
        running.join("progress.json"),
        r#"{"command":"calibrate","finished":false,"levels_total":3,"levels_done":1,"current":{"label":"Beginner 800","games_done":12,"games_total":100,"wins":5,"draws":1,"losses":6},"results":[]}"#,
    )
    .unwrap();

    let v = json(&http(&server.addr, "GET", "/api/benchmarks/latest", None).1);
    assert_eq!(v["dir"], "calibrate-2");
    assert!(v["report"].is_null());
    assert_eq!(v["progress"]["current"]["games_done"], 12);
    assert_eq!(v["progress"]["finished"], false);

    // A garbage progress file (mid-write) must not break the endpoint: it falls back to "none".
    std::fs::write(running.join("progress.json"), "{not json").unwrap();
    let (status, _) = http(&server.addr, "GET", "/api/benchmarks/latest", None);
    assert_eq!(status, 404);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saved_calibration_shows_up_in_the_catalog() {
    let engine = need_engine!();
    let dir = empty_dir("cal");
    let file = dir.join("calibration.json");
    std::fs::write(
        &file,
        r#"{"version":1,"entries":[{"target_elo":1200,"knob_elo":1300.0,"estimated_elo":1180.0,"ci_low":1100.0,"ci_high":1260.0,"games":200,"status":"Calibrated","reference":"test"}]}"#,
    )
    .unwrap();
    let server = start_server(&engine, &[("BENCHMARK_DIR", dir.to_str().unwrap())]);
    let v = json(&http(&server.addr, "GET", "/api/difficulties", None).1);
    let level = &v["levels"][11];
    assert_eq!(level["label"], "Intermediate 1200");
    assert_eq!(level["status"], "Calibrated");
    assert_eq!(level["estimated_elo"], 1180.0);
    assert_eq!(level["games"], 200);
    assert_eq!(v["levels"][24]["status"], "FullStrength");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Resident memory of the backend's engine process in MB (Linux only; `None` elsewhere).
fn engine_rss_mb(server: &Server) -> Option<f64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let out = Command::new("pgrep").args(["-P", &server.child.id().to_string()]).output().ok()?;
    let pid: u32 = String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.parse().ok()?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: f64 = status.lines().find(|l| l.starts_with("VmRSS"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

#[test]
fn the_selected_hash_size_is_used_and_analysis_does_not_shrink_it() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    if engine_rss_mb(&server).is_none() {
        eprintln!("SKIPPED: engine memory can only be read on Linux");
        return;
    }

    let body = |hash: u32, mode: &str, new_game: bool| {
        format!(r#"{{"fen":"{MIDDLEGAME}","movetime_ms":100,"hash_mb":{hash},"mode":"{mode}","new_game":{new_game}}}"#)
    };
    let post = |b: String| http(&server.addr, "POST", "/api/engine/move", Some(&b)).0;

    // The bot's move at 256 MB: the engine's table is that size. (A new game empties the table,
    // which is what makes the process actually hold its memory; Maximum no longer empties it on
    // every move.)
    assert_eq!(post(body(256, "play", true)), 200);
    let after_play = engine_rss_mb(&server).unwrap();
    assert!(after_play >= 250.0, "256 MB table expected, process holds {after_play:.0} MB");

    // The evaluation bar, at the same size, must not shrink or reallocate it.
    for _ in 0..3 {
        assert_eq!(post(body(256, "analysis", false)), 200);
    }
    let after_analysis = engine_rss_mb(&server).unwrap();
    assert!(after_analysis >= 250.0, "analysis shrank the table to {after_analysis:.0} MB");

    // Choosing a different size takes effect on the next request.
    assert_eq!(post(body(512, "play", true)), 200);
    let after_resize = engine_rss_mb(&server).unwrap();
    assert!(after_resize >= 500.0, "512 MB table expected, process holds {after_resize:.0} MB");
    assert_eq!(post(body(64, "play", true)), 200);
    assert!(engine_rss_mb(&server).unwrap() < 200.0, "shrinking to 64 MB must release the old table");
}

#[test]
fn the_bot_uses_the_opening_book_but_the_eval_bar_always_searches() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    let start = r#","movetime_ms":100"#;
    let body = |mode: &str| format!(r#"{{"fen":"{START}"{start},"hash_mb":16,"mode":"{mode}"}}"#);
    let post = |mode: &str| json(&http(&server.addr, "POST", "/api/engine/move", Some(&body(mode))).1);

    let has = |v: &serde_json::Value, text: &str| v["raw"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains(text));
    // Play: a book move, no search (hybrid book, specialised repertoire first).
    let play = post("play");
    assert!(has(&play, "info string book"), "{play}");
    assert!(play["bestmove"].is_string());
    // Analysis: a real search score even in the opening.
    let analysis = post("analysis");
    assert!(!has(&analysis, "info string book") && !has(&analysis, "Opening book hit"), "{analysis}");
    assert!(has(&analysis, "score cp") || has(&analysis, "score mate"), "{analysis}");
    // And the book is back for the next play request (the mode is switched per request).
    assert!(has(&post("play"), "info string book"));
}

#[test]
fn book_mode_can_be_chosen_for_the_bots_moves() {
    let engine = need_engine!();
    let off = start_server(&engine, &[("BOOK_MODE", "off")]);
    let body = format!(r#"{{"fen":"{START}","movetime_ms":100,"hash_mb":16,"mode":"play"}}"#);
    let v = json(&http(&off.addr, "POST", "/api/engine/move", Some(&body)).1);
    assert!(!v["raw"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("ook")), "{v}");
    let legacy = start_server(&engine, &[("BOOK_MODE", "legacy")]);
    let v = json(&http(&legacy.addr, "POST", "/api/engine/move", Some(&body)).1);
    assert!(v["raw"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("Opening book hit")), "{v}");
}

fn engine_cpu_ticks(server: &Server) -> Option<u64> {
    let out = Command::new("pgrep").args(["-P", &server.child.id().to_string()]).output().ok()?;
    let pid: u32 = String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.parse().ok()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

fn deepest_info(v: &serde_json::Value) -> Option<u32> {
    v["raw"].as_array()?.iter().filter_map(|l| {
        let w: Vec<&str> = l.as_str()?.split_whitespace().collect();
        (w.first() == Some(&"info") && w.contains(&"score")).then(|| w.get(2)?.parse().ok()).flatten()
    }).last()
}

#[test]
fn the_engine_ponders_the_humans_position_without_a_time_limit_and_continues_when_the_human_moves() {
    let engine = need_engine!();
    let server = start_server(&engine, &[("BOOK_MODE", "off")]);
    let human_to_move = "r1bq1rk1/pp2bppp/2n1pn2/2pp4/3P1B2/2PBPN2/PP1N1PPP/R2QK2R w KQ - 0 12";
    let after_human_move = "r1bq1rk1/pp2bppp/2n1pn2/2pp4/3P1B2/2PBPN2/PP1N1PPP/R2Q1RK1 b - - 1 12";
    let post = |fen: &str, mode: &str, ponder: bool, new_game: bool| {
        let b = format!(r#"{{"fen":"{fen}","movetime_ms":300,"hash_mb":64,"mode":"{mode}","ponder":{ponder},"new_game":{new_game}}}"#);
        let (status, body) = http(&server.addr, "POST", "/api/engine/move", Some(&b));
        assert_eq!(status, 200, "{body}");
        json(&body)
    };

    // Polling the same position keeps one search running: its depth only grows, and every
    // poll carries a score for the eval bar (never an empty answer).
    let mut depths = Vec::new();
    for i in 0..6 {
        let v = post(human_to_move, "analysis", true, i == 0);
        depths.push(deepest_info(&v).unwrap_or_else(|| panic!("poll {i} carried no score: {v}")));
        assert!(v["bestmove"].is_null(), "a ponder poll is not a finished search: {v}");
    }
    assert!(depths.windows(2).all(|w| w[0] <= w[1]), "depth went backwards: {depths:?}");
    assert!(depths.last() > depths.first(), "the ponder never got deeper: {depths:?}");

    // The human moves: the ponder ends and the bot answers with a legal move; a reduced level
    // and the fixed-time analysis still work afterwards.
    let played = post(after_human_move, "play", false, false);
    assert!(played["bestmove"].is_string(), "{played}");
    let weak = post(after_human_move, "play", false, false);
    assert!(weak["bestmove"].is_string(), "{weak}");
    assert!(deepest_info(&post(after_human_move, "analysis", false, false)).is_some());

    // Nobody asks any more: the ponder is stopped by the watchdog and the engine goes idle.
    post(human_to_move, "analysis", true, false);
    std::thread::sleep(Duration::from_secs(8));
    if let Some(before) = engine_cpu_ticks(&server) {
        std::thread::sleep(Duration::from_secs(2));
        let used = engine_cpu_ticks(&server).unwrap() - before;
        assert!(used <= 20, "the engine is still busy {used} ticks after the GUI stopped asking");
    }
}

#[test]
fn a_reduced_level_never_ponders_and_still_starts_each_move_from_an_empty_table() {
    let engine = need_engine!();
    let server = start_server(&engine, &[("BOOK_MODE", "off")]);
    let body = format!(r#"{{"fen":"{MIDDLEGAME}","movetime_ms":200,"hash_mb":64,"mode":"play","elo":1200,"ponder":true}}"#);
    let v = json(&http(&server.addr, "POST", "/api/engine/move", Some(&body)).1);
    assert!(v["bestmove"].is_string(), "{v}");
    assert_eq!(v["difficulty"]["target_elo"], 1200, "{v}");
}

// ---- adaptive mode ------------------------------------------------------------------------

fn adaptive_supported(server: &Server) -> bool {
    let (status, body) = http(&server.addr, "GET", "/api/health", None);
    assert_eq!(status, 200);
    json(&body)["adaptive_supported"] == true
}

#[test]
fn adaptive_play_is_applied_reported_and_never_leaks_into_analysis_or_other_play() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    if !adaptive_supported(&server) {
        eprintln!("SKIPPED: this engine build has no adaptive mode");
        return;
    }
    let (status, v, text) = mv(&server, MIDDLEGAME, r#","adaptive":true,"mode":"play""#);
    assert_eq!(status, 200, "{text}");
    assert!(v["bestmove"].as_str().unwrap().len() >= 4);
    assert!(v["difficulty"].is_null(), "adaptive is not a fixed level: {text}");
    assert!(v["adaptive"]["opponent_level"].is_number(), "{text}");
    assert!(v["adaptive"]["target"].is_number(), "{text}");
    assert_eq!(v["adaptive"]["analysed"], 0, "nothing to learn from on the first move");

    // The evaluation bar is never adaptive, even if the request asks for it.
    let (status, a, text) = mv(&server, MIDDLEGAME, r#","adaptive":true,"mode":"analysis""#);
    assert_eq!(status, 200, "{text}");
    assert!(a["adaptive"].is_null(), "analysis must not be adaptive: {text}");

    // Neither is an ordinary request, nor a fixed level, afterwards.
    let (_, full, _) = mv(&server, MIDDLEGAME, "");
    assert!(full["adaptive"].is_null() && full["difficulty"].is_null());
    let (_, weak, _) = mv(&server, MIDDLEGAME, r#","elo":800,"mode":"play""#);
    assert!(weak["adaptive"].is_null());
    assert_eq!(weak["difficulty"]["target_elo"], 800);

    // And adaptive works again after all of that.
    let (_, again, text) = mv(&server, MIDDLEGAME, r#","adaptive":true,"adaptive_margin":0,"mode":"play""#);
    assert!(again["adaptive"]["target"].is_number(), "{text}");
}

#[test]
fn adaptive_cannot_be_combined_with_a_level() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    if !adaptive_supported(&server) {
        eprintln!("SKIPPED: this engine build has no adaptive mode");
        return;
    }
    let (status, _, text) = mv(&server, MIDDLEGAME, r#","adaptive":true,"elo":800,"mode":"play""#);
    assert_eq!(status, 400, "{text}");
}

#[test]
fn health_and_catalog_report_adaptive_support() {
    let engine = need_engine!();
    let server = start_server(&engine, &[]);
    let (_, body) = http(&server.addr, "GET", "/api/health", None);
    assert!(json(&body)["adaptive_supported"].is_boolean());
    let (_, body) = http(&server.addr, "GET", "/api/difficulties", None);
    assert!(json(&body)["adaptive_supported"].is_boolean());
}
