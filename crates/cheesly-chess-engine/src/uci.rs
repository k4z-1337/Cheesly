use crate::movegen::{parse_uci_move, perft};
use crate::position::{Position, STARTING_FEN};
use crate::search::{run_search, SearchLimits};
use crate::tt::TranspositionTable;
use crate::types::{Move, WHITE};
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const ENGINE_NAME: &str = "Cheesly Engine 4.0 (Rust BMI2/4-WayTT/Staged/CorrHist)";
pub const ENGINE_AUTHOR: &str = "Cheesly Contributors";

pub struct UciEngine {
    pos: Position,
    tt: Arc<TranspositionTable>,
    hash_mb: usize,
    threads: usize,
    multipv: usize,
    show_wdl: bool,
    stop: Arc<AtomicBool>,
    search_thread: Option<JoinHandle<()>>,
    stdout_lock: Arc<Mutex<()>>,
}

impl Default for UciEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl UciEngine {
    pub fn new() -> Self {
        let hash_mb = 64;
        Self {
            pos: Position::starting_position(),
            tt: Arc::new(TranspositionTable::new_mb(hash_mb)),
            hash_mb,
            threads: 1,
            multipv: 1,
            show_wdl: true,
            stop: Arc::new(AtomicBool::new(false)),
            search_thread: None,
            stdout_lock: Arc::new(Mutex::new(())),
        }
    }

    fn write_line(&self, line: &str) {
        let _guard = self.stdout_lock.lock().unwrap();
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    fn stop_active_search(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.search_thread.take() {
            let _ = handle.join();
        }
    }

    pub fn run_stdio_loop(&mut self) {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !self.handle_command(trimmed) {
                break;
            }
        }
        self.stop_active_search();
    }

    /// Processes a single UCI command. Returns `false` on `quit`.
    pub fn handle_command(&mut self, line: &str) -> bool {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.is_empty() {
            return true;
        }

        match tokens[0] {
            "uci" => {
                self.write_line(&format!("id name {ENGINE_NAME}"));
                self.write_line(&format!("id author {ENGINE_AUTHOR}"));
                self.write_line("option name Hash type spin default 64 min 1 max 4096");
                self.write_line("option name Threads type spin default 1 min 1 max 32");
                self.write_line("option name MultiPV type spin default 1 min 1 max 5");
                self.write_line("option name UCI_ShowWDL type check default true");
                self.write_line("uciok");
            }
            "isready" => {
                // Force lazy initialization of bitboard & zobrist tables before reporting ready
                let _ = crate::bitboard::tables();
                let _ = crate::zobrist::zobrist();
                self.write_line("readyok");
            }
            "ucinewgame" => {
                self.stop_active_search();
                self.tt.clear();
                self.pos = Position::starting_position();
            }
            "setoption" => {
                self.stop_active_search();
                self.handle_setoption(&tokens[1..]);
            }
            "position" => {
                self.stop_active_search();
                self.handle_position(&tokens[1..]);
            }
            "go" => {
                self.stop_active_search();
                self.handle_go(&tokens[1..]);
            }
            "stop" => {
                self.stop_active_search();
            }
            "perft" => {
                self.stop_active_search();
                let depth = tokens
                    .get(1)
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(4);
                let t0 = Instant::now();
                let mut p = self.pos.clone();
                let nodes = perft(&mut p, depth);
                let ms = t0.elapsed().as_millis().max(1);
                let nps = (nodes as u128 * 1000) / ms;
                self.write_line(&format!(
                    "info string perft depth {depth} nodes {nodes} time {ms}ms nps {nps}"
                ));
            }
            "bench" => {
                self.stop_active_search();
                let depth = tokens
                    .get(1)
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(8);
                let (nodes, ms) = self.run_bench(depth);
                let nps = (nodes * 1000).checked_div(ms).unwrap_or(nodes * 1000);
                self.write_line(&format!(
                    "info string bench depth {depth} nodes {nodes} time {ms}ms nps {nps}"
                ));
            }
            "d" => {
                self.write_line(&format!("info string fen {}", self.pos.to_fen()));
            }
            "quit" => {
                self.stop_active_search();
                return false;
            }
            _ => {}
        }
        true
    }

    fn handle_setoption(&mut self, args: &[&str]) {
        // Parse `name <name words...> value <val>`
        let Some(name_pos) = args.iter().position(|&t| t.eq_ignore_ascii_case("name")) else {
            return;
        };
        let value_pos = args.iter().position(|&t| t.eq_ignore_ascii_case("value"));
        let name_end = value_pos.unwrap_or(args.len());
        if name_pos + 1 >= name_end {
            return;
        }
        let name = args[name_pos + 1..name_end].join(" ").to_ascii_lowercase();
        let val = value_pos
            .and_then(|vp| args.get(vp + 1..))
            .map(|s| s.join(" "))
            .unwrap_or_default();

        match name.as_str() {
            "hash" => {
                if let Ok(mb) = val.trim().parse::<usize>() {
                    let clamped = mb.clamp(1, 4096);
                    if clamped != self.hash_mb {
                        self.hash_mb = clamped;
                        self.tt = Arc::new(TranspositionTable::new_mb(clamped));
                    }
                }
            }
            "threads" => {
                if let Ok(t) = val.trim().parse::<usize>() {
                    self.threads = t.clamp(1, 32);
                }
            }
            "multipv" => {
                if let Ok(m) = val.trim().parse::<usize>() {
                    self.multipv = m.clamp(1, 5);
                }
            }
            "uci_showwdl" => {
                self.show_wdl = val.trim().eq_ignore_ascii_case("true");
            }
            "clear hash" => {
                self.tt.clear();
            }
            _ => {}
        }
    }

    fn handle_position(&mut self, args: &[&str]) {
        if args.is_empty() {
            return;
        }
        let moves_idx = args.iter().position(|&t| t == "moves");
        if args[0] == "startpos" {
            self.pos = Position::starting_position();
        } else if args[0] == "fen" {
            let fen_end = moves_idx.unwrap_or(args.len());
            let fen = args[1..fen_end].join(" ");
            if let Ok(p) = Position::from_fen(&fen) {
                self.pos = p;
            }
        }

        if let Some(mi) = moves_idx {
            for &uci_mv in &args[mi + 1..] {
                if let Some(mv) = parse_uci_move(&self.pos, uci_mv) {
                    let _ = self.pos.make_move(mv);
                } else {
                    break;
                }
            }
        }
    }

    fn handle_go(&mut self, args: &[&str]) {
        let mut max_depth: u8 = 64;
        let mut max_time: Option<Duration> = None;
        let mut max_nodes: Option<u64> = None;
        let mut infinite = false;
        let mut wtime: Option<u64> = None;
        let mut btime: Option<u64> = None;
        let mut winc: u64 = 0;
        let mut binc: u64 = 0;
        let mut movestogo: Option<u64> = None;

        let mut i = 0;
        while i < args.len() {
            match args[i] {
                "depth" if i + 1 < args.len() => {
                    if let Ok(d) = args[i + 1].parse::<u8>() {
                        max_depth = d.clamp(1, 64);
                    }
                    i += 2;
                }
                "movetime" if i + 1 < args.len() => {
                    if let Ok(ms) = args[i + 1].parse::<u64>() {
                        max_time = Some(Duration::from_millis(ms.max(10)));
                    }
                    i += 2;
                }
                "nodes" if i + 1 < args.len() => {
                    if let Ok(n) = args[i + 1].parse::<u64>() {
                        max_nodes = Some(n.max(1));
                    }
                    i += 2;
                }
                "wtime" if i + 1 < args.len() => {
                    wtime = args[i + 1].parse().ok();
                    i += 2;
                }
                "btime" if i + 1 < args.len() => {
                    btime = args[i + 1].parse().ok();
                    i += 2;
                }
                "winc" if i + 1 < args.len() => {
                    winc = args[i + 1].parse().unwrap_or(0);
                    i += 2;
                }
                "binc" if i + 1 < args.len() => {
                    binc = args[i + 1].parse().unwrap_or(0);
                    i += 2;
                }
                "movestogo" if i + 1 < args.len() => {
                    movestogo = args[i + 1].parse().ok();
                    i += 2;
                }
                "infinite" => {
                    infinite = true;
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
        }

        if !infinite && max_time.is_none() {
            let my_time = if self.pos.side == WHITE { wtime } else { btime };
            let my_inc = if self.pos.side == WHITE { winc } else { binc };
            if let Some(t_ms) = my_time {
                let mtg = movestogo.unwrap_or(30).max(2);
                let alloc = (t_ms / mtg + (my_inc * 3) / 4).min(t_ms / 3).max(25);
                max_time = Some(Duration::from_millis(alloc));
            }
        }

        let limits = SearchLimits {
            max_depth,
            max_time: if infinite { None } else { max_time },
            max_nodes,
            multipv: self.multipv,
            threads: self.threads,
            show_wdl: self.show_wdl,
        };

        let pos = self.pos.clone();
        let pos_fen = pos.to_fen();
        let tt = self.tt.clone();
        // Create a fresh per-search stop signal BEFORE spawning the thread so a rapid `stop`
        // command can NEVER be raced or overwritten by the newly spawned search thread!
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let stdout_lock = self.stdout_lock.clone();

        self.search_thread = Some(thread::spawn(move || {
            let emit = |line: String| {
                let _guard = stdout_lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut out = io::stdout().lock();
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            };

            let stop_for_panic = stop.clone();
            let search_outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    run_search(&pos, tt, stop, &limits, emit)
                }));

            let best_str = match search_outcome {
                Ok(res) => {
                    if res.best_move == Move::NONE {
                        "0000".to_string()
                    } else if let Some(ponder) = res.ponder {
                        format!("{} ponder {}", res.best_move.to_uci(), ponder.to_uci())
                    } else {
                        res.best_move.to_uci()
                    }
                }
                Err(panic_payload) => {
                    stop_for_panic.store(true, Ordering::Relaxed);
                    let msg = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                        (*s).to_string()
                    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "unknown engine panic".to_string()
                    };
                    eprintln!("[cheesly-uci PANIC] fen={pos_fen} msg={msg}");
                    let _guard = stdout_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let mut out = io::stdout().lock();
                    let _ = writeln!(out, "info string engine_panic {msg}");
                    let _ = out.flush();
                    "0000".to_string()
                }
            };
            let _guard = stdout_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "bestmove {best_str}");
            let _ = out.flush();
        }));
    }

    fn run_bench(&mut self, depth: u8) -> (u64, u64) {
        const BENCH_FENS: [&str; 6] = [
            STARTING_FEN,
            "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
            "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1",
            "r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1",
            "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8",
            "1k3r2/p4p2/n1Q5/P5p1/3b3p/3B3P/P4PP1/2B2RK1 w - - 0 1",
        ];
        self.tt.clear();
        let t0 = Instant::now();
        let mut total_nodes = 0u64;
        let limits = SearchLimits {
            max_depth: depth,
            max_time: None,
            max_nodes: None,
            multipv: 1,
            threads: self.threads,
            show_wdl: false,
        };
        for fen in BENCH_FENS {
            if let Ok(p) = Position::from_fen(fen) {
                let fresh_stop = Arc::new(AtomicBool::new(false));
                let res = run_search(&p, self.tt.clone(), fresh_stop, &limits, |_| {});
                total_nodes += res.total_nodes;
            }
        }
        (total_nodes, t0.elapsed().as_millis() as u64)
    }
}
