use cheesly_core::Color;
use cheesly_protocol::WdlScore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UciInfo {
    pub depth: u8,
    pub seldepth: u8,
    pub multipv: u8,
    pub evaluation_cp: Option<i32>,
    pub mate: Option<i32>,
    pub wdl: Option<WdlScore>,
    pub nodes: u64,
    pub nps: u64,
    pub time_ms: u64,
    pub hashfull: Option<u16>,
    pub tbhits: Option<u64>,
    pub pv: Vec<String>,
}

/// Parses a Stockfish UCI `info ...` line and normalizes scores to standard White perspective
/// (`+` favors White, `-` favors Black; WDL = White win / Draw / Black win per-mille).
pub fn parse_info_line(line: &str, side_to_move: Color) -> Option<UciInfo> {
    let line = line.trim();
    if !line.starts_with("info ") {
        return None;
    }

    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut i = 1usize;

    let mut depth: Option<u8> = None;
    let mut seldepth: u8 = 0;
    let mut multipv: u8 = 1;
    let mut evaluation_cp: Option<i32> = None;
    let mut mate: Option<i32> = None;
    let mut wdl: Option<WdlScore> = None;
    let mut nodes: u64 = 0;
    let mut nps: u64 = 0;
    let mut time_ms: u64 = 0;
    let mut hashfull: Option<u16> = None;
    let mut tbhits: Option<u64> = None;
    let mut pv: Vec<String> = Vec::new();

    while i < tokens.len() {
        match tokens[i] {
            "string" => return None, // diagnostic text, not evaluation info
            "depth" if i + 1 < tokens.len() => {
                depth = tokens[i + 1].parse().ok();
                i += 2;
            }
            "seldepth" if i + 1 < tokens.len() => {
                seldepth = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "multipv" if i + 1 < tokens.len() => {
                multipv = tokens[i + 1].parse().unwrap_or(1);
                i += 2;
            }
            "score" if i + 2 < tokens.len() => {
                match tokens[i + 1] {
                    "cp" => {
                        if let Ok(raw_cp) = tokens[i + 2].parse::<i32>() {
                            evaluation_cp = Some(match side_to_move {
                                Color::White => raw_cp,
                                Color::Black => -raw_cp,
                            });
                            mate = None;
                        }
                    }
                    "mate" => {
                        if let Ok(raw_mate) = tokens[i + 2].parse::<i32>() {
                            mate = Some(match side_to_move {
                                Color::White => raw_mate,
                                Color::Black => -raw_mate,
                            });
                            evaluation_cp = None;
                        }
                    }
                    _ => {}
                }
                i += 3;
                // Skip optional lowerbound / upperbound token
                if i < tokens.len() && (tokens[i] == "lowerbound" || tokens[i] == "upperbound") {
                    i += 1;
                }
            }
            "wdl" if i + 3 < tokens.len() => {
                if let (Ok(w), Ok(d), Ok(l)) = (
                    tokens[i + 1].parse::<u16>(),
                    tokens[i + 2].parse::<u16>(),
                    tokens[i + 3].parse::<u16>(),
                ) {
                    wdl = Some(match side_to_move {
                        Color::White => WdlScore {
                            win: w,
                            draw: d,
                            loss: l,
                        },
                        Color::Black => WdlScore {
                            win: l,
                            draw: d,
                            loss: w,
                        },
                    });
                }
                i += 4;
            }
            "nodes" if i + 1 < tokens.len() => {
                nodes = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "nps" if i + 1 < tokens.len() => {
                nps = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "time" if i + 1 < tokens.len() => {
                time_ms = tokens[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "hashfull" if i + 1 < tokens.len() => {
                hashfull = tokens[i + 1].parse().ok();
                i += 2;
            }
            "tbhits" if i + 1 < tokens.len() => {
                tbhits = tokens[i + 1].parse().ok();
                i += 2;
            }
            "pv" => {
                pv = tokens[i + 1..].iter().map(|s| (*s).to_string()).collect();
                break;
            }
            _ => {
                i += 1;
            }
        }
    }

    let depth = depth?;
    if pv.is_empty() {
        return None;
    }

    Some(UciInfo {
        depth,
        seldepth,
        multipv,
        evaluation_cp,
        mate,
        wdl,
        nodes,
        nps,
        time_ms,
        hashfull,
        tbhits,
        pv,
    })
}

/// Parses `bestmove <move> [ponder <move>]`.
pub fn parse_bestmove_line(line: &str) -> Option<(String, Option<String>)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.first().copied() != Some("bestmove") || tokens.len() < 2 {
        return None;
    }
    let best = tokens[1].to_string();
    let ponder = if tokens.len() >= 4 && tokens[2] == "ponder" {
        Some(tokens[3].to_string())
    } else {
        None
    };
    Some((best, ponder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_stockfish_uci_info_with_wdl() {
        let line = "info depth 22 seldepth 31 multipv 1 score cp 85 wdl 412 520 68 nodes 1200000 nps 2500000 hashfull 45 tbhits 0 time 480 pv e2e4 e7e5 g1f3";
        let parsed = parse_info_line(line, Color::White).unwrap();
        assert_eq!(parsed.depth, 22);
        assert_eq!(parsed.seldepth, 31);
        assert_eq!(parsed.multipv, 1);
        assert_eq!(parsed.evaluation_cp, Some(85));
        assert_eq!(parsed.wdl.unwrap().win, 412);
        assert_eq!(parsed.nodes, 1_200_000);
        assert_eq!(parsed.pv, vec!["e2e4", "e7e5", "g1f3"]);

        // Black to move normalizes score to White perspective
        let black_pov = parse_info_line(line, Color::Black).unwrap();
        assert_eq!(black_pov.evaluation_cp, Some(-85));
        assert_eq!(black_pov.wdl.unwrap().win, 68);
        assert_eq!(black_pov.wdl.unwrap().loss, 412);
    }

    #[test]
    fn parses_bestmove() {
        assert_eq!(
            parse_bestmove_line("bestmove e2e4 ponder e7e5"),
            Some(("e2e4".into(), Some("e7e5".into())))
        );
    }
}
