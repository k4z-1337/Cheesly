use cheesly_capture::{
    capture_monitor, capture_region, list_monitors, list_own_window_rects, list_visible_windows,
    CaptureRect, CapturedFrame,
};
use cheesly_core::{Board, CastlingRights, ChessMove, Color, Piece, PieceKind, Square};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;

/// Calibrated 16x16 Classic/Staunton silhouette+edge descriptors (loaded once).
fn builtin_neo_templates() -> &'static VisionTemplateSet {
    static CLASSIC: OnceLock<VisionTemplateSet> = OnceLock::new();
    CLASSIC.get_or_init(|| {
        serde_json::from_str(include_str!("neo_templates.json"))
            .expect("bundled neo_templates.json must parse cleanly")
    })
}

/// Calibrated 16x16 Chess.com Default Neo silhouette+edge descriptors (loaded once).
fn builtin_neo_default_templates() -> &'static VisionTemplateSet {
    static NEO_DEFAULT: OnceLock<VisionTemplateSet> = OnceLock::new();
    NEO_DEFAULT.get_or_init(|| {
        serde_json::from_str(include_str!("neo_default_templates.json"))
            .expect("bundled neo_default_templates.json must parse cleanly")
    })
}

/// Calibrated 16x16 Chess.com Light/Modern silhouette+edge descriptors (loaded once).
fn builtin_light_templates() -> &'static VisionTemplateSet {
    static LIGHT: OnceLock<VisionTemplateSet> = OnceLock::new();
    LIGHT.get_or_init(|| {
        serde_json::from_str(include_str!("light_templates.json"))
            .expect("bundled light_templates.json must parse cleanly")
    })
}

/// Detected 8x8 chessboard region on screen (works across Chess.com, Lichess, stone/wood/flat themes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedBoard {
    pub rect: CaptureRect,
    pub light_square_rgb: [u8; 3],
    pub dark_square_rgb: [u8; 3],
    pub confidence: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrientationMode {
    Auto,
    WhiteAtBottom,
    BlackAtBottom,
}

/// 16x16 normalized patch template for a single piece learned from the user's active browser theme.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PieceTemplate {
    pub fen_char: char,
    pub mask: Vec<f32>,
    /// Internal detail/edge pattern (cross on King/Bishop, crown spikes on Queen, etc.) — square-color invariant!
    #[serde(default)]
    pub edge: Vec<f32>,
    pub luma: Vec<f32>,
    pub fill_ratio: f32,
}

/// Calibration template set capturing exact piece shapes & board colors for any browser theme.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VisionTemplateSet {
    pub theme_label: String,
    pub light_square_rgb: [u8; 3],
    pub dark_square_rgb: [u8; 3],
    pub templates: BTreeMap<char, PieceTemplate>,
}

#[derive(Debug, Clone)]
pub struct RecognitionOutput {
    pub squares: [Option<Piece>; 64],
    pub white_at_bottom: bool,
    pub board: Board,
    pub fen: String,
    pub confidence: f32,
    pub last_move_uci: Option<String>,
    pub auto_calibrated: bool,
}

/// Scans whichever browser window is currently open (Chrome, Edge, Firefox, Brave, Opera, Vivaldi,
/// etc.) in Z-order first, then falls back to scanning all connected monitors.
/// Runs strictly locally in RAM; window titles are NEVER transmitted remotely.
pub fn find_board_across_open_windows() -> Option<(DetectedBoard, String)> {
    let monitors = list_monitors();
    let windows = list_visible_windows();
    let own_rects = list_own_window_rects();

    let mut browser_windows: Vec<_> = windows.iter().filter(|w| w.is_browser).collect();
    browser_windows.sort_by_key(|w| {
        let lower = w.title.to_ascii_lowercase();
        if lower.contains("chess.com") || lower.contains("lichess") || lower.contains("chess") {
            0
        } else {
            1
        }
    });

    for win in browser_windows {
        if let Some(clamped) = clamp_rect_to_monitors(win.rect, &monitors) {
            if let Ok(frame) = capture_region(clamped) {
                if let Some(board) = detect_board_region_excluding(&frame, &own_rects) {
                    return Some((board, win.title.clone()));
                }
            }
        }
    }

    for mon in &monitors {
        if let Ok(frame) = capture_monitor(mon.index) {
            if let Some(board) = detect_board_region_excluding(&frame, &own_rects) {
                return Some((board, format!("Monitor {}", mon.index + 1)));
            }
        }
    }

    None
}

fn rects_overlap_significantly(a: CaptureRect, b: CaptureRect) -> bool {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width as i32).min(b.x + b.width as i32);
    let y2 = (a.y + a.height as i32).min(b.y + b.height as i32);
    if x2 <= x1 || y2 <= y1 {
        return false;
    }
    let inter_area = (x2 - x1) as u64 * (y2 - y1) as u64;
    let a_area = (a.width as u64 * a.height as u64).max(1);
    // Reject if >= 25% of candidate board lies inside Cheesly's own window
    inter_area * 4 >= a_area
}

/// Fast check verifying whether a previously locked `CapturedFrame` still shows a valid 8x8
/// alternating checkerboard (prevents losing lock during animations/drags, while triggering
/// automatic re-scan if the browser tab was closed or moved).
pub fn is_still_chessboard(board_frame: &CapturedFrame) -> bool {
    let size = board_frame.width.min(board_frame.height);
    if size < 120 {
        return false;
    }
    validate_checkerboard_candidate(board_frame, 0, 0, size).is_some()
}

/// Diagnostic helper dumping all 64 squares' raw features & classifications.
pub fn debug_dump_board(board_frame: &CapturedFrame, white_at_bottom: bool) -> String {
    let size = board_frame.width.min(board_frame.height);
    let mut patches_vec = Vec::with_capacity(64);
    for r in 0..8u32 {
        for c in 0..8u32 {
            patches_vec.push(extract_square_patch(board_frame, 0, 0, size, r, c));
        }
    }
    let patches: [SquarePatch; 64] = match patches_vec.try_into() {
        Ok(arr) => arr,
        Err(_) => return String::new(),
    };
    let color_thresh = compute_board_color_threshold(&patches);
    let mut out = format!("color_thresh={color_thresh:.1}\n");
    for r in 0..8u32 {
        for c in 0..8u32 {
            let p = &patches[(r * 8 + c) as usize];
            let sq = visual_to_square(r, c, white_at_bottom);
            let (piece, _) = classify_patch(p, None, color_thresh);
            let ch = piece.map(|x| x.to_fen_char()).unwrap_or('.');
            out.push_str(&format!(
                "{}:{} (occ={} raw={:.2} fill={:.2} L={:.0} h={:.2} w={:.2} sym={:.2} pk={}) ",
                sq.to_algebraic(),
                ch,
                if p.is_occupied() { 1 } else { 0 },
                p.raw_fg_ratio,
                p.fill_ratio,
                p.core_luma,
                p.bbox_h,
                p.bbox_w,
                p.symmetry,
                p.top_peaks
            ));
        }
        out.push('\n');
    }
    out
}

fn clamp_rect_to_monitors(
    rect: CaptureRect,
    monitors: &[cheesly_capture::MonitorInfo],
) -> Option<CaptureRect> {
    if monitors.is_empty() {
        return Some(rect);
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for m in monitors {
        min_x = min_x.min(m.rect.x);
        min_y = min_y.min(m.rect.y);
        max_x = max_x.max(m.rect.x + m.rect.width as i32);
        max_y = max_y.max(m.rect.y + m.rect.height as i32);
    }
    let x1 = rect.x.max(min_x);
    let y1 = rect.y.max(min_y);
    let x2 = (rect.x + rect.width as i32).min(max_x);
    let y2 = (rect.y + rect.height as i32).min(max_y);
    if x2 - x1 < 200 || y2 - y1 < 200 {
        return None;
    }
    Some(CaptureRect {
        x: x1,
        y: y1,
        width: (x2 - x1) as u32,
        height: (y2 - y1) as u32,
    })
}

#[derive(Debug, Clone, Copy)]
struct ColorRun {
    start: u32,
    end: u32,
    rgb: [u8; 3],
}

impl ColorRun {
    #[inline]
    fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }
}

/// Automatically detects an 8x8 alternating-color chessboard anywhere in a captured browser or
/// monitor frame — works on flat, textured stone, wood, beveled borders, arbitrary board sizes,
/// yellow/green/blue last-move highlights, and cluttered browser UIs.
pub fn detect_board_region(frame: &CapturedFrame) -> Option<DetectedBoard> {
    detect_board_region_excluding(frame, &[])
}

/// Detects an 8x8 chessboard while strictly ignoring any candidate overlapping `exclude_rects`
/// (e.g. Cheesly's own always-on-top window!).
pub fn detect_board_region_excluding(
    frame: &CapturedFrame,
    exclude_rects: &[CaptureRect],
) -> Option<DetectedBoard> {
    if frame.width < 180 || frame.height < 180 {
        return None;
    }

    let mut clusters: Vec<(u32, u32, Vec<u32>)> = Vec::new();
    let y_step = if frame.height > 900 { 6 } else { 4 };

    let mut y = 4u32;
    while y + 4 < frame.height {
        let runs = extract_horizontal_runs(frame, y);
        if runs.len() >= 8 {
            for i in 0..=(runs.len() - 8) {
                if let Some((x0, board_w)) = match_alternating_8_runs(&runs[i..i + 8]) {
                    if let Some(c) = clusters
                        .iter_mut()
                        .find(|(cx, cw, _)| cx.abs_diff(x0) <= 8 && cw.abs_diff(board_w) <= 14)
                    {
                        c.2.push(y);
                    } else {
                        clusters.push((x0, board_w, vec![y]));
                    }
                }
            }
        }
        y += y_step;
    }

    clusters.sort_by_key(|b| std::cmp::Reverse(b.2.len()));

    let mut best_board: Option<DetectedBoard> = None;

    for (x0, board_w, y_hits) in clusters.into_iter().take(12) {
        if board_w < 192 || board_w > frame.width || board_w > frame.height {
            continue;
        }
        let sq = (board_w as f32) / 8.0;

        let mut y0_candidates: Vec<u32> = Vec::new();
        // Sample clean vertical strips at 12% and 88% of each column (inside stone bevels, clear of piece centers!)
        for col in 0..8u32 {
            for edge_frac in [0.13f32, 0.87f32] {
                let sample_x = (x0 as f32 + (col as f32 + edge_frac) * sq) as u32;
                if sample_x >= frame.width {
                    continue;
                }
                let v_runs = extract_vertical_runs(frame, sample_x);
                if v_runs.len() >= 8 {
                    for i in 0..=(v_runs.len() - 8) {
                        if let Some((vy0, vh)) = match_alternating_8_runs(&v_runs[i..i + 8]) {
                            if vh.abs_diff(board_w) <= ((sq * 0.30) as u32).max(16) {
                                y0_candidates.push(vy0);
                            }
                        }
                    }
                }
            }
        }

        if let (Some(&min_y), Some(&max_y)) = (y_hits.first(), y_hits.last()) {
            let approx_top = min_y.saturating_sub((sq * 0.2) as u32);
            y0_candidates.push(approx_top);
            if max_y + (sq * 0.2) as u32 >= board_w {
                y0_candidates.push((max_y + (sq * 0.2) as u32).saturating_sub(board_w));
            }
        }

        y0_candidates.sort_unstable();
        y0_candidates.dedup_by(|a, b| a.abs_diff(*b) <= 4);

        for y0 in y0_candidates {
            if x0 + board_w > frame.width || y0 + board_w > frame.height {
                continue;
            }
            let cand_rect = CaptureRect {
                x: frame.origin_x + x0 as i32,
                y: frame.origin_y + y0 as i32,
                width: board_w,
                height: board_w,
            };
            if exclude_rects
                .iter()
                .any(|&ex| rects_overlap_significantly(cand_rect, ex))
            {
                continue;
            }
            if let Some(cand) = validate_and_refine_candidate(frame, x0, y0, board_w) {
                let replace = best_board.as_ref().is_none_or(|b| {
                    // Prefer real browser-sized boards over tiny preview thumbnails
                    let score_new = cand.confidence + (cand.rect.width as f32 / 1200.0).min(0.25);
                    let score_old = b.confidence + (b.rect.width as f32 / 1200.0).min(0.25);
                    score_new > score_old
                });
                if replace {
                    best_board = Some(cand);
                }
            }
        }
    }

    best_board
}

fn extract_horizontal_runs(frame: &CapturedFrame, y: u32) -> Vec<ColorRun> {
    let mut runs = Vec::with_capacity(64);
    let w = frame.width;
    let mut x = 0u32;
    while x < w {
        let anchor = frame.pixel_rgb(x, y);
        let start = x;
        x += 1;
        // Tolerance 34 handles subtle stone/wood/marble grain without splitting a chess tile
        while x < w && color_dist_l1(frame.pixel_rgb(x, y), anchor) <= 34 {
            x += 1;
        }
        let len = x - start;
        if len >= 18 {
            let mid = frame.pixel_rgb(start + len / 2, y);
            runs.push(ColorRun {
                start,
                end: x,
                rgb: mid,
            });
        }
    }
    runs
}

fn extract_vertical_runs(frame: &CapturedFrame, x: u32) -> Vec<ColorRun> {
    let mut runs = Vec::with_capacity(64);
    let h = frame.height;
    let mut y = 0u32;
    while y < h {
        let anchor = frame.pixel_rgb(x, y);
        let start = y;
        y += 1;
        while y < h && color_dist_l1(frame.pixel_rgb(x, y), anchor) <= 34 {
            y += 1;
        }
        let len = y - start;
        if len >= 18 {
            let mid = frame.pixel_rgb(x, start + len / 2);
            runs.push(ColorRun {
                start,
                end: y,
                rgb: mid,
            });
        }
    }
    runs
}

/// Checks if 8 consecutive runs represent 8 regularly spaced alternating chessboard tiles.
/// Tolerates decorative square bevels/borders up to ~25% of square size (e.g. Chess.com Stone/Grook
/// and Wood themes) as well as up to 2 highlighted squares on the scanline!
fn match_alternating_8_runs(slice: &[ColorRun]) -> Option<(u32, u32)> {
    debug_assert_eq!(slice.len(), 8);

    // Compute center-to-center pitch between adjacent tiles (immune to inner bevel width!)
    let mut centers = [0u32; 8];
    for (i, r) in slice.iter().enumerate() {
        centers[i] = (r.start + r.end) / 2;
    }
    let mut pitches = [0u32; 7];
    for i in 0..7 {
        pitches[i] = centers[i + 1].saturating_sub(centers[i]);
    }
    let mut sorted_p = pitches;
    sorted_p.sort_unstable();
    let med_pitch = sorted_p[3];
    if !(24..=320).contains(&med_pitch) {
        return None;
    }

    let pitch_tol = (med_pitch / 6).max(5);
    for &p in &pitches {
        if p.abs_diff(med_pitch) > pitch_tol {
            return None;
        }
    }

    // Also ensure runs cover most of each square (not tiny unrelated UI badges spaced evenly)
    let min_fill = (med_pitch * 55) / 100;
    for r in slice {
        if r.len() < min_fill {
            return None;
        }
    }

    let evens = [slice[0].rgb, slice[2].rgb, slice[4].rgb, slice[6].rgb];
    let odds = [slice[1].rgb, slice[3].rgb, slice[5].rgb, slice[7].rgb];
    let c_even = median_rgb(&evens);
    let c_odd = median_rgb(&odds);

    if color_dist_l1(c_even, c_odd) < 36 {
        return None;
    }

    let even_matches = evens
        .iter()
        .filter(|&&c| color_dist_l1(c, c_even) <= 32)
        .count();
    let odd_matches = odds
        .iter()
        .filter(|&&c| color_dist_l1(c, c_odd) <= 32)
        .count();

    if even_matches >= 3 && odd_matches >= 3 {
        // Compute exact outer board bounds using pitch (accounts cleanly for outer stone borders!)
        let half_pitch = med_pitch / 2;
        let start = centers[0].saturating_sub(half_pitch);
        let end = centers[7] + half_pitch;
        let total = end.saturating_sub(start);
        Some((start, total))
    } else {
        None
    }
}

fn validate_and_refine_candidate(
    frame: &CapturedFrame,
    bx: u32,
    by: u32,
    size: u32,
) -> Option<DetectedBoard> {
    let mut best = validate_checkerboard_candidate(frame, bx, by, size)?;

    let mut best_edge = grid_edge_score(frame, bx, by, size);
    let mut best_x = bx;
    let mut best_y = by;
    for dy in -5i32..=5 {
        for dx in -5i32..=5 {
            let nx = bx as i32 + dx;
            let ny = by as i32 + dy;
            if nx < 0 || ny < 0 {
                continue;
            }
            let (nx, ny) = (nx as u32, ny as u32);
            if nx + size > frame.width || ny + size > frame.height {
                continue;
            }
            let sc = grid_edge_score(frame, nx, ny, size);
            if sc > best_edge {
                best_edge = sc;
                best_x = nx;
                best_y = ny;
            }
        }
    }

    if best_x != bx || best_y != by {
        if let Some(refined) = validate_checkerboard_candidate(frame, best_x, best_y, size) {
            best = refined;
        }
    }
    Some(best)
}

fn grid_edge_score(frame: &CapturedFrame, bx: u32, by: u32, size: u32) -> u64 {
    let mut score = 0u64;
    for k in 1..8u32 {
        let lx = bx + (k * size) / 8;
        let ly = by + (k * size) / 8;
        if lx > 1 && lx + 1 < frame.width {
            for s in 0..16u32 {
                let py = (by + (s * size) / 16).min(frame.height - 1);
                score +=
                    color_dist_l1(frame.pixel_rgb(lx - 1, py), frame.pixel_rgb(lx + 1, py)) as u64;
            }
        }
        if ly > 1 && ly + 1 < frame.height {
            for s in 0..16u32 {
                let px = (bx + (s * size) / 16).min(frame.width - 1);
                score +=
                    color_dist_l1(frame.pixel_rgb(px, ly - 1), frame.pixel_rgb(px, ly + 1)) as u64;
            }
        }
    }
    score
}

fn validate_checkerboard_candidate(
    frame: &CapturedFrame,
    bx: u32,
    by: u32,
    size: u32,
) -> Option<DetectedBoard> {
    let mut parity0_colors = Vec::with_capacity(32);
    let mut parity1_colors = Vec::with_capacity(32);
    let mut grid_bgs = [[0u8; 3]; 64];

    for r in 0..8u32 {
        for c in 0..8u32 {
            let bg = sample_square_background(frame, bx, by, size, r, c);
            grid_bgs[(r * 8 + c) as usize] = bg;
            if (r + c) % 2 == 0 {
                parity0_colors.push(bg);
            } else {
                parity1_colors.push(bg);
            }
        }
    }

    let c0 = median_rgb(&parity0_colors);
    let c1 = median_rgb(&parity1_colors);
    let sep = color_dist_l1(c0, c1);
    if sep < 36 {
        return None;
    }

    let mut matches = 0u32;
    let mut row0_ok = 0u32;
    let mut row7_ok = 0u32;
    let mut col0_ok = 0u32;
    let mut col7_ok = 0u32;
    for r in 0..8usize {
        for c in 0..8usize {
            let expected = if (r + c) % 2 == 0 { c0 } else { c1 };
            if color_dist_l1(grid_bgs[r * 8 + c], expected) <= 38 {
                matches += 1;
                if r == 0 {
                    row0_ok += 1;
                }
                if r == 7 {
                    row7_ok += 1;
                }
                if c == 0 {
                    col0_ok += 1;
                }
                if c == 7 {
                    col7_ok += 1;
                }
            }
        }
    }

    // Require BOTH >= 50/64 overall agreement AND >= 5/8 agreement on all 4 outer board edges so
    // scrolling or shifting the browser window by even 1 rank/file immediately unlocks & re-locks!
    if matches < 50 || row0_ok < 5 || row7_ok < 5 || col0_ok < 5 || col7_ok < 5 {
        return None;
    }

    let (light_rgb, dark_rgb) = if luma(c0) >= luma(c1) {
        (c0, c1)
    } else {
        (c1, c0)
    };

    let match_ratio = matches as f32 / 64.0;
    let contrast_bonus = ((sep as f32) / 255.0).clamp(0.0, 1.0) * 0.12;
    let edge_norm = (grid_edge_score(frame, bx, by, size) as f32 / (224.0 * 255.0)).clamp(0.0, 1.0);
    let size_bonus = ((size as f32) / 800.0).clamp(0.0, 1.0) * 0.08;

    Some(DetectedBoard {
        rect: CaptureRect {
            x: frame.origin_x + bx as i32,
            y: frame.origin_y + by as i32,
            width: size,
            height: size,
        },
        light_square_rgb: light_rgb,
        dark_square_rgb: dark_rgb,
        confidence: (match_ratio * 0.65 + edge_norm * 0.15 + contrast_bonus + size_bonus)
            .clamp(0.0, 1.0),
    })
}

/// Samples the TRUE interior background color of square `(row, col)` using inset bands at
/// 13%–21% inside the square — skipping BOTH decorative outer stone/bevel borders (0–11%)
/// AND Chess.com coordinate digits AND centered piece silhouettes!
fn sample_square_background(
    frame: &CapturedFrame,
    bx: u32,
    by: u32,
    board_size: u32,
    row: u32,
    col: u32,
) -> [u8; 3] {
    let x0 = bx + (col * board_size) / 8;
    let y0 = by + (row * board_size) / 8;
    let sq = (board_size / 8).max(16);

    let mut samples = Vec::with_capacity(20);
    // Safe inset top-right patch (13..20% from top, 78..87% from left)
    for dy_pct in [13u32, 16, 20] {
        for dx_pct in [78u32, 83, 87] {
            let px = (x0 + (sq * dx_pct) / 100).min(frame.width - 1);
            let py = (y0 + (sq * dy_pct) / 100).min(frame.height - 1);
            samples.push(frame.pixel_rgb(px, py));
        }
    }
    // Safe inset top-left & bottom-left strips (skipping coordinate labels)
    for dy_pct in [13u32, 17] {
        for dx_pct in [14u32, 18] {
            let px = (x0 + (sq * dx_pct) / 100).min(frame.width - 1);
            let py = (y0 + (sq * dy_pct) / 100).min(frame.height - 1);
            samples.push(frame.pixel_rgb(px, py));
        }
    }
    for dy_pct in [80u32, 85] {
        for dx_pct in [14u32, 18] {
            let px = (x0 + (sq * dx_pct) / 100).min(frame.width - 1);
            let py = (y0 + (sq * dy_pct) / 100).min(frame.height - 1);
            samples.push(frame.pixel_rgb(px, py));
        }
    }
    median_rgb(&samples)
}

#[derive(Debug, Clone)]
struct SquarePatch {
    bg_rgb: [u8; 3],
    /// 16x16 filled silhouette mask (2D outside-in flood-fill closure preserves Knight throat/Rook turrets
    /// while solidly closing White-on-Light piece interiors!)
    fg_mask: Vec<f32>,
    /// 16x16 box-pooled local edge magnitude (resolution-invariant internal cross/crown/mane details!)
    edge_mask: Vec<f32>,
    /// 16x16 box-pooled raw luminance in [0.0, 1.0] across the ROI
    fg_luma: Vec<f32>,
    /// Fraction of pixels with strong foreground deviation or sharp piece outline edges
    raw_fg_ratio: f32,
    fill_ratio: f32,
    bbox_h: f32,
    bbox_w: f32,
    band_widths: [f32; 5],
    /// Bilateral symmetry around the piece's bottom-base centroid (`base_cx`)
    symmetry: f32,
    /// Horizontal centroid skew between top half and base (`|top_cx - base_cx|`; ~0.0-0.3 for symmetric pieces, >=0.9 for Knights!)
    top_skew: f32,
    /// Max horizontal row-centroid drift from `base_cx` across multi-cell rows (`<=0.9` for symmetric pieces, `>=2.0` for Knights!)
    max_row_drift: f32,
    top_peaks: u8,
    /// Median luminance of the interior core of the closed silhouette (cleanly separates White vs Black pieces
    /// even on white-on-light squares or green-highlighted squares!)
    core_luma: f32,
    center_dot_only: bool,
    low_contrast_overlay: bool,
}

impl SquarePatch {
    fn is_occupied(&self) -> bool {
        self.raw_fg_ratio >= 0.08
            && self.fill_ratio >= 0.10
            && !self.center_dot_only
            && !self.low_contrast_overlay
    }

    fn estimated_color_with_threshold(&self, threshold: f32) -> Color {
        if self.core_luma >= threshold {
            Color::White
        } else {
            Color::Black
        }
    }
}

/// Computes an adaptive per-board White-vs-Black piece brightness threshold using exact 1D Otsu
/// clustering across all occupied squares' interior `core_luma`.
/// Cleanly separates standard Black (`~15..90`) AND light-gray/pastel Black (`~140..165`) from
/// White pieces (`~215..255`), while falling back safely to `132.0` if no two-cluster gap exists.
fn compute_board_color_threshold(patches: &[SquarePatch; 64]) -> f32 {
    let mut lumas: Vec<f32> = patches
        .iter()
        .filter(|p| p.is_occupied())
        .map(|p| p.core_luma)
        .collect();
    let n = lumas.len();
    if n < 2 {
        return 132.0;
    }
    lumas.sort_by(|a, b| a.total_cmp(b));
    if lumas[n - 1] - lumas[0] < 35.0 {
        return 132.0;
    }

    let total_sum: f64 = lumas.iter().map(|&v| v as f64).sum();
    let nf = n as f64;
    let mut left_sum = 0.0f64;
    let mut best_var = -1.0f64;
    let mut best_k = 0usize;
    let mut best_mu0 = 0.0f64;
    let mut best_mu1 = 0.0f64;

    for k in 1..n {
        left_sum += lumas[k - 1] as f64;
        let w0 = (k as f64) / nf;
        let w1 = ((n - k) as f64) / nf;
        let mu0 = left_sum / (k as f64);
        let mu1 = (total_sum - left_sum) / ((n - k) as f64);
        let diff = mu1 - mu0;
        let var_between = w0 * w1 * diff * diff;
        if var_between > best_var {
            best_var = var_between;
            best_k = k;
            best_mu0 = mu0;
            best_mu1 = mu1;
        }
    }

    if best_k > 0 && (best_mu1 - best_mu0) >= 35.0 && best_mu1 >= 120.0 && best_mu0 <= 205.0 {
        0.5 * (lumas[best_k - 1] + lumas[best_k])
    } else {
        132.0
    }
}

fn extract_square_patch(
    frame: &CapturedFrame,
    bx: u32,
    by: u32,
    board_size: u32,
    row: u32,
    col: u32,
) -> SquarePatch {
    let x0 = bx + (col * board_size) / 8;
    let y0 = by + (row * board_size) / 8;
    let sq = (board_size / 8).max(16);

    let bg = sample_square_background(frame, bx, by, board_size, row, col);

    // Inspect inner 72% ROI (14% inset skips stone bevel borders & coordinate digits cleanly!)
    let margin = (sq * 14) / 100;
    let roi_w = (sq - 2 * margin).max(10);
    let roi_h = roi_w;

    const G: usize = 16;
    let mut raw_mask = vec![0.0f32; G * G];
    let mut edge_mask = vec![0.0f32; G * G];
    let mut fg_luma = vec![0.0f32; G * G];
    let mut max_fg_dist = 0u32;
    let mut max_fg_grad = 0u32;
    let mut max_fg_luma = 0.0f32;
    let mut min_fg_luma = 255.0f32;

    for gy in 0..G {
        let py0 = y0 + margin + ((gy as u32) * roi_h) / (G as u32);
        let py1 = (y0 + margin + (((gy + 1) as u32) * roi_h) / (G as u32))
            .max(py0 + 1)
            .min(frame.height.saturating_sub(1));
        for gx in 0..G {
            let px0 = x0 + margin + ((gx as u32) * roi_w) / (G as u32);
            let px1 = (x0 + margin + (((gx + 1) as u32) * roi_w) / (G as u32))
                .max(px0 + 1)
                .min(frame.width.saturating_sub(1));
            let mut hits = 0u32;
            let mut tot = 0u32;
            let mut grad_sum = 0.0f32;
            let mut grad_max = 0u32;
            let mut cell_max_dist = 0u32;
            let mut lum_sum = 0.0f32;
            let mut cell_max_fg_luma = 0.0f32;
            let mut cell_min_fg_luma = 255.0f32;

            for py in py0..py1 {
                for px in px0..px1 {
                    let rgb = frame.pixel_rgb(px, py);
                    let lum = luma(rgb);
                    lum_sum += lum;

                    let dist = color_dist_l1(rgb, bg);
                    let grad_x = color_dist_l1(rgb, frame.pixel_rgb(px + 1, py));
                    let grad_y = color_dist_l1(rgb, frame.pixel_rgb(px, py + 1));
                    let grad = grad_x.max(grad_y);

                    max_fg_dist = max_fg_dist.max(dist);
                    max_fg_grad = max_fg_grad.max(grad);
                    cell_max_dist = cell_max_dist.max(dist);
                    grad_sum += (grad as f32 / 180.0).clamp(0.0, 1.0);
                    grad_max = grad_max.max(grad);

                    if dist > 44 || grad > 52 {
                        hits += 1;
                        cell_max_fg_luma = cell_max_fg_luma.max(lum);
                        cell_min_fg_luma = cell_min_fg_luma.min(lum);
                    }
                    tot += 1;
                }
            }

            let idx = gy * G + gx;
            if tot > 0 {
                fg_luma[idx] = (lum_sum / tot as f32) / 255.0;
                let mean_grad = grad_sum / tot as f32;
                let max_grad_norm = (grad_max as f32 / 180.0).clamp(0.0, 1.0);
                edge_mask[idx] = (0.55 * mean_grad + 0.45 * max_grad_norm).clamp(0.0, 1.0);
                let cell_side = (py1 - py0).min(px1 - px0).max(1);
                let thin_stroke_min = ((cell_side * 2) / 3).max(1);
                if hits * 4 >= tot
                    || (hits >= thin_stroke_min && (grad_max > 75 || cell_max_dist > 140))
                {
                    raw_mask[idx] = 1.0;
                    max_fg_luma = max_fg_luma.max(cell_max_fg_luma);
                    min_fg_luma = min_fg_luma.min(cell_min_fg_luma);
                }
            }
        }
    }

    // Strip isolated corner glyphs (e.g. Chess.com inside-square rank digits `1..8` in top-left of
    // col 0 and file letters `a..h` in bottom-right of row 7) using 8-connected component filtering.
    // Real chess pieces always touch the inner core (gx in 3..=12, gy in 3..=13).
    {
        let mut visited = [false; G * G];
        let mut kept = vec![0.0f32; G * G];
        let mut queue = Vec::with_capacity(G * G);
        let mut comp = Vec::with_capacity(G * G);
        for start in 0..(G * G) {
            if raw_mask[start] > 0.5 && !visited[start] {
                visited[start] = true;
                queue.clear();
                comp.clear();
                queue.push(start);
                let mut head = 0usize;
                let mut touches_core = false;
                while head < queue.len() {
                    let cur = queue[head];
                    head += 1;
                    comp.push(cur);
                    let cx = cur % G;
                    let cy = cur / G;
                    if (3..=12).contains(&cx) && (3..=13).contains(&cy) {
                        touches_core = true;
                    }
                    let y_lo = cy.saturating_sub(1);
                    let y_hi = (cy + 1).min(G - 1);
                    let x_lo = cx.saturating_sub(1);
                    let x_hi = (cx + 1).min(G - 1);
                    for ny in y_lo..=y_hi {
                        for nx in x_lo..=x_hi {
                            let ni = ny * G + nx;
                            if raw_mask[ni] > 0.5 && !visited[ni] {
                                visited[ni] = true;
                                queue.push(ni);
                            }
                        }
                    }
                }
                if touches_core || comp.len() >= 14 {
                    for &idx in &comp {
                        kept[idx] = 1.0;
                    }
                } else {
                    for &idx in &comp {
                        edge_mask[idx] = 0.0;
                    }
                }
            }
        }
        // On bottom row (`row == 7`), file coordinate letters `a..h` in the bottom-right corner can
        // touch a wide piece's base at gx in 14..=15, gy >= 13; strip asymmetric right-corner bleed.
        if row == 7 {
            for gy in 13..G {
                for gx in [14usize, 15] {
                    let idx = gy * G + gx;
                    let mirror_idx = gy * G + (G - 1 - gx);
                    if kept[idx] > 0.5 && kept[mirror_idx] <= 0.5 {
                        kept[idx] = 0.0;
                        edge_mask[idx] = 0.0;
                    }
                }
            }
        }
        raw_mask = kept;
    }
    let raw_count = raw_mask.iter().filter(|&&v| v > 0.5).count();

    // 2D outside-in border flood-fill closure on an 18x18 padded grid:
    // Any 0-cell NOT reachable from the outside border is an enclosed interior hole (e.g. bright
    // White piece body on a Pure-White/Light square enclosed by its dark/gray outline) -> fill to 1.0!
    // Unlike 1D horizontal closure, this preserves concave exterior features (Knight chin/throat
    // undercut, Rook battlements, Queen crown valleys, Bishop head-to-neck pinch)!
    // Additionally, when a piece's base extends just past the 14% bottom ROI margin (`y = 86%..96%`,
    // common on Chess.com Light/Modern Pawns), inspect that thin floor strip in the real image to
    // seal the bottom pad strictly between the piece's base walls so exterior flood-fill never leaks up!
    let mut bottom_floor_sealed = [false; G];
    {
        let mut r15_min = G;
        let mut r15_max = 0usize;
        for gx in 0..G {
            if raw_mask[(G - 1) * G + gx] > 0.5 {
                r15_min = r15_min.min(gx);
                r15_max = r15_max.max(gx);
            }
        }
        if r15_min < G && r15_max >= r15_min + 2 {
            let floor_y0 = (y0 + margin + roi_h).min(frame.height.saturating_sub(1));
            let floor_y1 = (y0 + sq).max(floor_y0 + 1).min(frame.height);
            let mut floor_hits = 0usize;
            let span = r15_max - r15_min + 1;
            for gx in r15_min..=r15_max {
                let px0 = x0 + margin + ((gx as u32) * roi_w) / (G as u32);
                let px1 = (x0 + margin + (((gx + 1) as u32) * roi_w) / (G as u32))
                    .max(px0 + 1)
                    .min(frame.width);
                let mut col_hit = false;
                'col_scan: for py in floor_y0..floor_y1 {
                    for px in px0..px1 {
                        let rgb = frame.pixel_rgb(px, py);
                        // Use pure color deviation from this square's own bg (never cross-square grad_y!)
                        if color_dist_l1(rgb, bg) > 44 {
                            col_hit = true;
                            break 'col_scan;
                        }
                    }
                }
                if col_hit {
                    floor_hits += 1;
                }
            }
            if floor_hits * 2 >= span {
                for cell in &mut bottom_floor_sealed[r15_min..=r15_max] {
                    *cell = true;
                }
            }
        }
    }

    let mut fg_mask = vec![0.0f32; G * G];
    let mut fill_count = 0usize;
    let mut min_x = G;
    let mut max_x = 0usize;
    let mut min_y = G;
    let mut max_y = 0usize;
    {
        const P: usize = G + 2;
        let mut ext = [false; P * P];
        let mut dq = VecDeque::with_capacity(P * P);
        ext[0] = true;
        dq.push_back(0usize);
        while let Some(cur) = dq.pop_front() {
            let cx = cur % P;
            let cy = cur / P;
            let neighbors = [
                (cx.wrapping_sub(1), cy),
                (cx + 1, cy),
                (cx, cy.wrapping_sub(1)),
                (cx, cy + 1),
            ];
            for (nx, ny) in neighbors {
                if nx < P && ny < P {
                    let ni = ny * P + nx;
                    if !ext[ni] {
                        let is_fg = if (1..=G).contains(&nx) && (1..=G).contains(&ny) {
                            raw_mask[(ny - 1) * G + (nx - 1)] > 0.5
                        } else if ny == P - 1 && (1..=G).contains(&nx) {
                            bottom_floor_sealed[nx - 1]
                        } else {
                            false
                        };
                        if !is_fg {
                            ext[ni] = true;
                            dq.push_back(ni);
                        }
                    }
                }
            }
        }
        for gy in 0..G {
            for gx in 0..G {
                let idx = gy * G + gx;
                if raw_mask[idx] > 0.5 || !ext[(gy + 1) * P + (gx + 1)] {
                    fg_mask[idx] = 1.0;
                    fill_count += 1;
                    min_x = min_x.min(gx);
                    max_x = max_x.max(gx);
                    min_y = min_y.min(gy);
                    max_y = max_y.max(gy);
                }
            }
        }
    }

    let raw_fg_ratio = raw_count as f32 / (G * G) as f32;
    let fill_ratio = fill_count as f32 / (G * G) as f32;

    let (bbox_w, bbox_h) = if fill_count > 0 {
        (
            (max_x - min_x + 1) as f32 / G as f32,
            (max_y - min_y + 1) as f32 / G as f32,
        )
    } else {
        (0.0, 0.0)
    };

    // Reject Chess.com / Lichess legal-move center circles (small centered circles <= 58% of ROI,
    // never tall like a piece and never reaching bottom base rows 13..15!)
    let center_dot_only = fill_count > 0
        && fill_ratio < 0.28
        && bbox_w <= 0.58
        && bbox_h <= 0.58
        && min_x >= 3
        && max_x <= 12
        && min_y >= 3
        && max_y <= 12;

    // Reject faint translucent dark overlays (e.g. Chess.com rgba(0,0,0,0.14) legal-move dots & hover tints):
    // strictly darker than square bg (never bright like a white piece on light square) and never dark/crisp like a piece!
    let bg_luma = luma(bg);
    let low_contrast_overlay = max_fg_dist < 110
        && max_fg_grad < 105
        && max_fg_luma <= bg_luma + 10.0
        && min_fg_luma >= 65.0;

    // Compute piece color strictly from the ERODED INTERIOR of the closed 2D silhouette (`fg_mask`)
    // in the lower/mid body (`gy = 5..15`), WITHOUT discarding pixels matching square `bg`!
    // This accurately reads pure-white `#FFFFFF` piece bodies even when sitting on pure-white `#FFFFFF`
    // light squares (where outline-only `dist > 28` used to misread White pieces as gray/Black!),
    // while excluding dark outer outlines and hollow crown valleys across all Chess.com & Lichess themes!
    let mut interior_lumas = Vec::with_capacity(96);
    if fill_count > 0 {
        for gy in 5..(G - 1) {
            for gx in 1..(G - 1) {
                let idx = gy * G + gx;
                if fg_mask[idx] > 0.5
                    && fg_mask[idx - 1] > 0.5
                    && fg_mask[idx + 1] > 0.5
                    && fg_mask[idx - G] > 0.5
                    && fg_mask[idx + G] > 0.5
                {
                    interior_lumas.push(fg_luma[idx] * 255.0);
                }
            }
        }
        if interior_lumas.len() < 4 {
            interior_lumas.clear();
            for gy in 2..(G - 1) {
                for gx in 1..(G - 1) {
                    let idx = gy * G + gx;
                    if fg_mask[idx] > 0.5
                        && fg_mask[idx - 1] > 0.5
                        && fg_mask[idx + 1] > 0.5
                        && fg_mask[idx - G] > 0.5
                        && fg_mask[idx + G] > 0.5
                    {
                        interior_lumas.push(fg_luma[idx] * 255.0);
                    }
                }
            }
        }
        if interior_lumas.len() < 4 {
            interior_lumas.clear();
            for gy in 4..G {
                for gx in 0..G {
                    let idx = gy * G + gx;
                    if fg_mask[idx] > 0.5 {
                        interior_lumas.push(fg_luma[idx] * 255.0);
                    }
                }
            }
        }
        if interior_lumas.is_empty() {
            for i in 0..(G * G) {
                if fg_mask[i] > 0.5 {
                    interior_lumas.push(fg_luma[i] * 255.0);
                }
            }
        }
    }
    interior_lumas.sort_by(|a, b| a.total_cmp(b));
    let core_luma = if interior_lumas.is_empty() {
        128.0
    } else {
        interior_lumas[(interior_lumas.len() * 60) / 100]
    };

    let mut band_widths = [0.0f32; 5];
    let bands = [(0, 3), (3, 6), (6, 9), (9, 12), (12, 16)];
    for (bi, &(y_start, y_end)) in bands.iter().enumerate() {
        let mut band_sum = 0.0f32;
        for gy in y_start..y_end {
            let row_cnt: f32 = (0..G).map(|gx| fg_mask[gy * G + gx]).sum();
            band_sum += row_cnt / G as f32;
        }
        band_widths[bi] = band_sum / (y_end - y_start) as f32;
    }

    // Compute bilateral symmetry around the piece's BOTTOM-BASE centroid (`base_cx`), plus
    // upper-half horizontal skew (`top_skew`) and max row-centroid drift (`max_row_drift`).
    // Every non-Knight (P/B/R/Q/K) is balanced right over its base (`top_skew <= 0.30, drift <= 0.90`),
    // while every Knight head leans sharply off-axis (`top_skew >= 0.95, drift >= 2.00`) across all themes!
    let mut sym_matches = 0usize;
    let mut sym_total = 0usize;
    let mut top_skew = 0.0f32;
    let mut max_row_drift = 0.0f32;
    if fill_count > 0 {
        let base_start = max_y.saturating_sub(3).max(min_y);
        let mut base_x_sum = 0usize;
        let mut base_cnt = 0usize;
        for gy in base_start..=max_y {
            for gx in 0..G {
                if fg_mask[gy * G + gx] > 0.5 {
                    base_x_sum += gx;
                    base_cnt += 1;
                }
            }
        }
        let base_cx = if base_cnt > 0 {
            base_x_sum as f32 / base_cnt as f32
        } else {
            7.5
        };
        let cx2 = ((2.0 * base_cx).round() as isize).clamp(0, (2 * (G - 1)) as isize) as usize;
        for gy in 0..G {
            for gx in min_x..=max_x {
                if gx > cx2 {
                    continue;
                }
                let mx = cx2 - gx;
                if mx >= G || gx > mx {
                    continue;
                }
                let a = fg_mask[gy * G + gx] > 0.5;
                let b = fg_mask[gy * G + mx] > 0.5;
                if a || b {
                    sym_total += 1;
                    if a == b {
                        sym_matches += 1;
                    }
                }
            }
        }

        let h_span = (max_y - min_y + 1).max(1);
        let top_end = min_y + (h_span / 2).max(2);
        let mut top_x_sum = 0usize;
        let mut top_cnt = 0usize;
        for gy in min_y..=max_y {
            let mut rx_sum = 0usize;
            let mut r_cnt = 0usize;
            for gx in 0..G {
                if fg_mask[gy * G + gx] > 0.5 {
                    rx_sum += gx;
                    r_cnt += 1;
                    if gy < top_end {
                        top_x_sum += gx;
                        top_cnt += 1;
                    }
                }
            }
            if r_cnt >= 2 {
                let rcx = rx_sum as f32 / r_cnt as f32;
                max_row_drift = max_row_drift.max((rcx - base_cx).abs());
            }
        }
        if top_cnt > 0 {
            let top_cx = top_x_sum as f32 / top_cnt as f32;
            top_skew = (top_cx - base_cx).abs();
        }
    }
    let symmetry = if sym_total > 0 {
        sym_matches as f32 / sym_total as f32
    } else {
        1.0
    };

    let mut top_peaks = 0u8;
    if fill_count > 0 && min_y < G {
        let mut in_peak = false;
        let peak_row = (min_y + 1).min(G - 1);
        for gx in 0..G {
            let filled = fg_mask[peak_row * G + gx] > 0.5 || fg_mask[min_y * G + gx] > 0.5;
            if filled && !in_peak {
                top_peaks += 1;
                in_peak = true;
            } else if !filled {
                in_peak = false;
            }
        }
    }

    SquarePatch {
        bg_rgb: bg,
        fg_mask,
        edge_mask,
        fg_luma,
        raw_fg_ratio,
        fill_ratio,
        bbox_h,
        bbox_w,
        band_widths,
        symmetry,
        top_skew,
        max_row_drift,
        top_peaks,
        core_luma,
        center_dot_only,
        low_contrast_overlay,
    }
}

/// Checks whether the visual occupancy grid matches the starting board
/// (top 2 ranks = 16 pieces of one color, middle 4 ranks = 32 empty, bottom 2 ranks = 16 opposite).
fn detect_starting_position_signature(
    patches: &[SquarePatch; 64],
    color_thresh: f32,
) -> Option<bool> {
    let mut top_white = 0u8;
    let mut top_black = 0u8;
    for r in 0..2usize {
        for c in 0..8usize {
            let p = &patches[r * 8 + c];
            if !p.is_occupied() {
                return None;
            }
            match p.estimated_color_with_threshold(color_thresh) {
                Color::White => top_white += 1,
                Color::Black => top_black += 1,
            }
        }
    }

    let mut middle_empty = 0u8;
    for r in 2..6usize {
        for c in 0..8usize {
            if !patches[r * 8 + c].is_occupied() {
                middle_empty += 1;
            }
        }
    }
    if middle_empty < 30 {
        return None;
    }

    let mut bot_white = 0u8;
    let mut bot_black = 0u8;
    for r in 6..8usize {
        for c in 0..8usize {
            let p = &patches[r * 8 + c];
            if !p.is_occupied() {
                return None;
            }
            match p.estimated_color_with_threshold(color_thresh) {
                Color::White => bot_white += 1,
                Color::Black => bot_black += 1,
            }
        }
    }

    if bot_white >= 15 && top_black >= 15 {
        Some(true)
    } else if bot_black >= 15 && top_white >= 15 {
        Some(false)
    } else {
        None
    }
}

struct TemplateAccum {
    mask: Vec<f32>,
    edge: Vec<f32>,
    luma: Vec<f32>,
    fill_sum: f32,
    count: usize,
}

impl TemplateAccum {
    fn new() -> Self {
        Self {
            mask: vec![0.0; 256],
            edge: vec![0.0; 256],
            luma: vec![0.0; 256],
            fill_sum: 0.0,
            count: 0,
        }
    }

    fn add(&mut self, patch: &SquarePatch) {
        for i in 0..256 {
            self.mask[i] += patch.fg_mask[i];
            self.edge[i] += patch.edge_mask[i];
            self.luma[i] += patch.fg_luma[i];
        }
        self.fill_sum += patch.fill_ratio;
        self.count += 1;
    }

    fn finish(mut self, fen_char: char) -> PieceTemplate {
        let inv = 1.0 / (self.count.max(1) as f32);
        for v in &mut self.mask {
            *v *= inv;
        }
        for v in &mut self.edge {
            *v *= inv;
        }
        for v in &mut self.luma {
            *v *= inv;
        }
        PieceTemplate {
            fen_char,
            mask: self.mask,
            edge: self.edge,
            luma: self.luma,
            fill_ratio: self.fill_sum * inv,
        }
    }
}

/// Learns all 12 exact piece templates directly from a captured starting-position chessboard.
pub fn calibrate_from_starting_board(
    board_frame: &CapturedFrame,
    white_at_bottom: bool,
    theme_label: impl Into<String>,
) -> VisionTemplateSet {
    calibrate_from_known_board(
        board_frame,
        &Board::starting_position(),
        white_at_bottom,
        theme_label,
    )
}

/// Learns exact piece templates from a captured chessboard with known piece placements.
pub fn calibrate_from_known_board(
    board_frame: &CapturedFrame,
    board: &Board,
    white_at_bottom: bool,
    theme_label: impl Into<String>,
) -> VisionTemplateSet {
    let size = board_frame.width.min(board_frame.height);

    let mut light_samples = Vec::new();
    let mut dark_samples = Vec::new();
    let mut accum: BTreeMap<char, TemplateAccum> = BTreeMap::new();

    for row in 0..8u32 {
        for col in 0..8u32 {
            let bg = sample_square_background(board_frame, 0, 0, size, row, col);
            if (row + col) % 2 == 0 {
                light_samples.push(bg);
            } else {
                dark_samples.push(bg);
            }
            let sq = visual_to_square(row, col, white_at_bottom);
            if let Some(piece) = board.get(sq) {
                let patch = extract_square_patch(board_frame, 0, 0, size, row, col);
                accum
                    .entry(piece.to_fen_char())
                    .or_insert_with(TemplateAccum::new)
                    .add(&patch);
            }
        }
    }

    let mut templates = BTreeMap::new();
    for (ch, acc) in accum {
        templates.insert(ch, acc.finish(ch));
    }

    let c0 = median_rgb(&light_samples);
    let c1 = median_rgb(&dark_samples);
    let (light_rgb, dark_rgb) = if luma(c0) >= luma(c1) {
        (c0, c1)
    } else {
        (c1, c0)
    };

    VisionTemplateSet {
        theme_label: theme_label.into(),
        light_square_rgb: light_rgb,
        dark_square_rgb: dark_rgb,
        templates,
    }
}

fn visual_to_square(row: u32, col: u32, white_at_bottom: bool) -> Square {
    let (file, rank) = if white_at_bottom {
        (col as u8, 7u8 - row as u8)
    } else {
        (7u8 - col as u8, row as u8)
    };
    Square(rank * 8 + file)
}

fn classify_patch(
    patch: &SquarePatch,
    templates: Option<&VisionTemplateSet>,
    color_thresh: f32,
) -> (Option<Piece>, f32) {
    if !patch.is_occupied() {
        return (None, 0.96);
    }

    if let Some(tset) = templates {
        if !tset.templates.is_empty() {
            let mut best_char = None;
            let mut best_score = -1.0f32;
            for (&ch, tpl) in &tset.templates {
                let score = template_similarity(patch, tpl);
                if score > best_score {
                    best_score = score;
                    best_char = Some(ch);
                }
            }
            if let Some(ch) = best_char {
                if best_score > 0.45 {
                    return (Piece::from_fen_char(ch), best_score.clamp(0.0, 1.0));
                }
            }
        }
    }

    let color = patch.estimated_color_with_threshold(color_thresh);
    let b = patch.band_widths;
    let kind = if patch.bbox_h <= 0.68
        && patch.bbox_w < 0.72
        && b[0] < 0.08
        && patch.fill_ratio < 0.36
    {
        PieceKind::Pawn
    } else if patch.top_skew >= 0.65
        || patch.max_row_drift >= 1.55
        || (patch.symmetry < 0.76 && b[1] > 0.28)
    {
        PieceKind::Knight
    } else if patch.top_peaks >= 3 && b[0] >= 0.16 && b[1] >= 0.30 {
        if b[2] >= 0.38 && (b[1] - b[2]).abs() < 0.16 && patch.bbox_h < 0.85 {
            PieceKind::Rook
        } else {
            PieceKind::Queen
        }
    } else if b[0] >= 0.25 && b[1] >= 0.32 && (b[0] - b[3]).abs() < 0.25 && patch.symmetry >= 0.84 {
        PieceKind::Rook
    } else if patch.bbox_h >= 0.82 && b[0] >= 0.12 && b[1] >= 0.36 && patch.fill_ratio >= 0.36 {
        PieceKind::King
    } else if patch.bbox_h >= 0.74 && b[0] < 0.26 && b[2] >= 0.24 {
        PieceKind::Bishop
    } else if patch.fill_ratio < 0.34 {
        PieceKind::Pawn
    } else {
        PieceKind::Queen
    };

    (Some(Piece::new(color, kind)), 0.72)
}

/// Square-color-invariant template similarity combining silhouette overlap (cosine + IoU),
/// internal detail edges (cross, crown spikes, mane), and fill ratio!
fn template_similarity(patch: &SquarePatch, tpl: &PieceTemplate) -> f32 {
    let sil = silhouette_similarity(&patch.fg_mask, patch.fill_ratio, &tpl.mask, tpl.fill_ratio);
    if tpl.edge.len() == 256 {
        let mut dot_e = 0.0f32;
        let mut na = 0.0f32;
        let mut nb = 0.0f32;
        for i in 0..256 {
            let a = patch.edge_mask[i];
            let b = tpl.edge[i];
            dot_e += a * b;
            na += a * a;
            nb += b * b;
        }
        let edge_cos = if na > 0.0 && nb > 0.0 {
            dot_e / (na.sqrt() * nb.sqrt())
        } else {
            0.0
        };
        sil * 0.65 + edge_cos * 0.35
    } else {
        sil
    }
}

/// Infers whether White is visually at the bottom of the board across opening, mid-game, and
/// endgame positions using weighted vertical center-of-mass (heavier weight on back/pawn ranks 0,1,6,7).
/// Falls back to `fallback_white_bottom` only when vertical center-of-mass is genuinely ambiguous (`< 0.65` rank gap).
fn detect_white_at_bottom(
    patches: &[SquarePatch; 64],
    color_thresh: f32,
    fallback_white_bottom: bool,
) -> bool {
    let mut white_w_sum = 0.0f32;
    let mut white_w_tot = 0.0f32;
    let mut black_w_sum = 0.0f32;
    let mut black_w_tot = 0.0f32;

    for r in 0..8usize {
        // Ranks 0/1 and 6/7 are strongest home-rank signals; middle ranks still contribute cleanly in endgames
        let weight = match r {
            0 | 7 => 2.2f32,
            1 | 6 => 1.6f32,
            _ => 1.0f32,
        };
        for c in 0..8usize {
            let p = &patches[r * 8 + c];
            if p.is_occupied() {
                match p.estimated_color_with_threshold(color_thresh) {
                    Color::White => {
                        white_w_sum += (r as f32) * weight;
                        white_w_tot += weight;
                    }
                    Color::Black => {
                        black_w_sum += (r as f32) * weight;
                        black_w_tot += weight;
                    }
                }
            }
        }
    }
    if white_w_tot == 0.0 || black_w_tot == 0.0 {
        return fallback_white_bottom;
    }
    let white_mean_row = white_w_sum / white_w_tot;
    let black_mean_row = black_w_sum / black_w_tot;
    if (white_mean_row - black_mean_row).abs() < 0.65 {
        return fallback_white_bottom;
    }
    // Larger row index = closer to bottom of screen
    white_mean_row >= black_mean_row
}

fn rotate_color_grid_180(grid: &[Option<Color>; 64]) -> [Option<Color>; 64] {
    let mut out = [None; 64];
    for (sq, &col) in grid.iter().enumerate() {
        out[63 - sq] = col;
    }
    out
}

/// Builds a 64-square occupancy+color grid `[Option<Color>; 64]`.
/// Matching legal moves against occupancy+color is 99.9%+ accurate even on stylized/fantasy
/// Chess.com piece themes (Grook, Space, Neon, 3D, etc.) and bright colored move highlights!
fn board_color_grid(board: &Board) -> [Option<Color>; 64] {
    let mut out = [None; 64];
    for (i, p) in board.squares.iter().enumerate() {
        out[i] = p.map(|piece| piece.color);
    }
    out
}

fn find_legal_move_by_occupancy(
    board: &Board,
    observed_colors: &[Option<Color>; 64],
    highlight_uci: Option<&str>,
) -> Option<(ChessMove, Board)> {
    let mut best: Option<(i32, ChessMove, Board)> = None;
    for mv in board.legal_moves() {
        if let Ok(next) = board.apply_move(mv) {
            if board_color_grid(&next) == *observed_colors {
                let mut priority = 0i32;
                if let Some(huci) = highlight_uci {
                    let uci = mv.to_uci();
                    if uci.starts_with(huci) || huci.starts_with(&uci[..4]) {
                        priority += 100;
                    }
                }
                if mv.promotion.is_none() || mv.promotion == Some(PieceKind::Queen) {
                    priority += 10;
                }
                if best.as_ref().map(|b| priority > b.0).unwrap_or(true) {
                    best = Some((priority, mv, next));
                }
            }
        }
    }
    best.map(|(_, mv, next)| (mv, next))
}

fn find_2ply_move_by_occupancy(
    board: &Board,
    observed_colors: &[Option<Color>; 64],
    highlight_uci: Option<&str>,
) -> Option<(ChessMove, Board)> {
    let mut fallback: Option<(ChessMove, Board)> = None;
    for mv1 in board.legal_moves() {
        if mv1.promotion.is_some() && mv1.promotion != Some(PieceKind::Queen) {
            continue;
        }
        if let Ok(mid) = board.apply_move(mv1) {
            if let Some((mv2, next)) =
                find_legal_move_by_occupancy(&mid, observed_colors, highlight_uci)
            {
                if let Some(huci) = highlight_uci {
                    let uci2 = mv2.to_uci();
                    if uci2.starts_with(huci) || huci.starts_with(&uci2[..4]) {
                        return Some((mv2, next));
                    }
                }
                if fallback.is_none() {
                    fallback = Some((mv2, next));
                }
            }
        }
    }
    fallback
}

/// Tolerant 1-ply matcher for when an enemy move clearly happened (`highlight_uci` matches a
/// legal move's `from`/`to` squares and occupancy changed properly) while 1 unrelated square
/// was momentarily occluded by the user's mouse cursor or tooltip (63/64 agreement).
fn find_legal_move_by_highlight_tolerant(
    board: &Board,
    observed_colors: &[Option<Color>; 64],
    highlight_uci: Option<&str>,
) -> Option<(ChessMove, Board)> {
    let huci = highlight_uci?;
    if huci.len() < 4 {
        return None;
    }
    let mut best: Option<(usize, ChessMove, Board)> = None;
    for mv in board.legal_moves() {
        if mv.promotion.is_some() && mv.promotion != Some(PieceKind::Queen) {
            continue;
        }
        let uci = mv.to_uci();
        if !(uci.starts_with(huci) || huci.starts_with(&uci[..4])) {
            continue;
        }
        if let Ok(next) = board.apply_move(mv) {
            let next_grid = board_color_grid(&next);
            // Source square MUST now be empty and destination MUST match the moved color!
            if observed_colors[mv.from.0 as usize].is_some()
                || observed_colors[mv.to.0 as usize] != Some(board.side_to_move)
            {
                continue;
            }
            let diffs = next_grid
                .iter()
                .zip(observed_colors.iter())
                .filter(|(a, b)| a != b)
                .count();
            if diffs <= 1 && best.as_ref().map(|b| diffs < b.0).unwrap_or(true) {
                best = Some((diffs, mv, next));
            }
        }
    }
    best.map(|(_, mv, next)| (mv, next))
}

/// Stateful vision recognizer with temporal stability filtering, zero-click automatic
/// starting-board self-calibration, mid-drag immunity, continuity anchoring, and
/// occupancy+color legal move tracking.
pub struct BoardRecognizer {
    pub templates: Option<VisionTemplateSet>,
    pub orientation_mode: OrientationMode,
    pub forced_side_to_move: Option<Color>,
    last_stable_board: Option<Board>,
    /// Last confirmed 64 square patches indexed by Chess `Square(0..64)` (flip-invariant!).
    last_patches: Option<[SquarePatch; 64]>,
    pending_colors: Option<[Option<Color>; 64]>,
    pending_streak: u8,
    required_stable_frames: u8,
    last_white_at_bottom: bool,
    last_reject_reason: Option<String>,
}

impl Default for BoardRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardRecognizer {
    pub fn new() -> Self {
        Self {
            templates: None,
            orientation_mode: OrientationMode::Auto,
            forced_side_to_move: None,
            last_stable_board: None,
            last_patches: None,
            pending_colors: None,
            pending_streak: 0,
            required_stable_frames: 2,
            last_white_at_bottom: true,
            last_reject_reason: None,
        }
    }

    pub fn last_reject_reason(&self) -> Option<&str> {
        self.last_reject_reason.as_deref()
    }

    pub fn set_required_stable_frames(&mut self, n: u8) {
        self.required_stable_frames = n.max(1);
    }

    pub fn reset_game(&mut self) {
        self.last_stable_board = None;
        self.last_patches = None;
        self.pending_colors = None;
        self.pending_streak = 0;
        self.last_reject_reason = None;
    }

    pub fn set_known_board(&mut self, board: Board) {
        self.pending_colors = Some(board_color_grid(&board));
        self.pending_streak = self.required_stable_frames;
        self.last_stable_board = Some(board);
        self.last_patches = None;
    }

    pub fn flip_turn(&mut self) -> Option<Board> {
        if let Some(ref mut b) = self.last_stable_board {
            let mut flipped = b.clone();
            flipped.side_to_move = flipped.side_to_move.opposite();
            if Board::from_fen(&flipped.to_fen()).is_ok() {
                *b = flipped.clone();
                return Some(flipped);
            }
        }
        None
    }

    pub fn has_locked_board(&self) -> bool {
        self.last_stable_board.is_some()
    }

    /// Recognizes a cropped chessboard image (`board_frame` should contain ONLY the 8x8 board).
    pub fn recognize_board_frame(
        &mut self,
        board_frame: &CapturedFrame,
    ) -> Option<RecognitionOutput> {
        let size = board_frame.width.min(board_frame.height);
        if size < 64 {
            self.last_reject_reason = Some(format!("board_too_small({size}px)"));
            return None;
        }

        let mut patches_vec = Vec::with_capacity(64);
        for r in 0..8u32 {
            for c in 0..8u32 {
                patches_vec.push(extract_square_patch(board_frame, 0, 0, size, r, c));
            }
        }
        let patches: [SquarePatch; 64] = patches_vec.try_into().ok()?;
        let color_thresh = compute_board_color_threshold(&patches);
        let fallback_white_bottom = self
            .forced_side_to_move
            .map(|c| c == Color::White)
            .unwrap_or(self.last_white_at_bottom);

        // 1. Zero-click starting-position detection & automatic 12-piece theme self-calibration!
        if let Some(inferred_white_bottom) =
            detect_starting_position_signature(&patches, color_thresh)
        {
            let white_at_bottom = match self.orientation_mode {
                OrientationMode::Auto => inferred_white_bottom,
                OrientationMode::WhiteAtBottom => true,
                OrientationMode::BlackAtBottom => false,
            };
            self.last_white_at_bottom = white_at_bottom;
            let start = Board::starting_position();

            let just_calibrated = self.templates.is_none()
                || self.last_stable_board.as_ref().map(|b| &b.squares) != Some(&start.squares);
            if just_calibrated {
                self.templates = Some(calibrate_from_starting_board(
                    board_frame,
                    white_at_bottom,
                    "Auto-Calibrated Live Browser Theme",
                ));
            }
            self.last_stable_board = Some(start.clone());
            self.last_patches = Some(reindex_patches_by_square(&patches, white_at_bottom));
            self.pending_colors = Some(board_color_grid(&start));
            self.pending_streak = self.required_stable_frames;
            self.last_reject_reason = None;

            return Some(RecognitionOutput {
                squares: start.squares,
                white_at_bottom,
                fen: start.to_fen(),
                board: start,
                confidence: 0.99,
                last_move_uci: None,
                auto_calibrated: just_calibrated,
            });
        }

        let mut white_at_bottom = match self.orientation_mode {
            OrientationMode::WhiteAtBottom => true,
            OrientationMode::BlackAtBottom => false,
            OrientationMode::Auto => {
                if self.last_stable_board.is_none() {
                    let inferred =
                        detect_white_at_bottom(&patches, color_thresh, fallback_white_bottom);
                    self.last_white_at_bottom = inferred;
                    inferred
                } else {
                    self.last_white_at_bottom
                }
            }
        };

        let (live_light, live_dark) = estimate_board_square_colors(&patches);

        let mut observed_colors = [None; 64];
        let mut obs_white = 0usize;
        let mut obs_black = 0usize;
        for r in 0..8u32 {
            for c in 0..8u32 {
                let p = &patches[(r * 8 + c) as usize];
                let sq = visual_to_square(r, c, white_at_bottom);
                if p.is_occupied() {
                    let col = p.estimated_color_with_threshold(color_thresh);
                    observed_colors[sq.0 as usize] = Some(col);
                    match col {
                        Color::White => obs_white += 1,
                        Color::Black => obs_black += 1,
                    }
                }
            }
        }

        // Hard chess legality invariant: a legal board ALWAYS has 1..=16 pieces of each color!
        // Rejects mid-drag / popup / overlay frames cleanly without disturbing tracking or crashing the engine!
        if obs_white == 0 || obs_black == 0 || obs_white > 16 || obs_black > 16 {
            self.last_reject_reason = Some(format!(
                "invalid_piece_counts(white={obs_white},black={obs_black},color_thresh={color_thresh:.1})"
            ));
            return None;
        }

        // Instant live Flip-Board detection in Auto mode:
        // If the user clicked "Flip Board" on Chess.com, the exact same 64-square position appears
        // rotated 180 degrees (`sq -> 63 - sq`). Flip `white_at_bottom` seamlessly BEFORE debouncing/tracking!
        if self.orientation_mode == OrientationMode::Auto {
            if let Some(ref prev) = self.last_stable_board {
                let prev_grid = board_color_grid(prev);
                if prev_grid != observed_colors {
                    let flipped_colors = rotate_color_grid_180(&observed_colors);
                    let flip_exact = prev_grid == flipped_colors;
                    let flip_move = !flip_exact
                        && find_legal_move_by_occupancy(prev, &observed_colors, None).is_none()
                        && (find_legal_move_by_occupancy(prev, &flipped_colors, None).is_some()
                            || find_2ply_move_by_occupancy(prev, &flipped_colors, None).is_some());
                    if flip_exact || flip_move {
                        white_at_bottom = !white_at_bottom;
                        self.last_white_at_bottom = white_at_bottom;
                        observed_colors = flipped_colors;
                        if flip_exact {
                            self.pending_colors = Some(observed_colors);
                            self.pending_streak = self.required_stable_frames;
                        }
                    }
                }
            }
        }

        // Validate saved templates by BOTH square colors AND actual live piece silhouette fit (>= 0.84)!
        // Prevents an old profile from a different piece set (e.g. Classic saved profile on a Neo board)
        // from ever poisoning classification!
        let patches_by_sq = reindex_patches_by_square(&patches, white_at_bottom);
        let matching_saved = self.templates.as_ref().filter(|t| {
            color_dist_l1(t.light_square_rgb, live_light) <= 45
                && color_dist_l1(t.dark_square_rgb, live_dark) <= 45
                && templates_match_live_pieces(t, &patches_by_sq, &observed_colors) >= 0.84
        });

        let mut conf_sum = 0.0f32;
        for p in &patches {
            let (_, conf) = classify_patch(p, matching_saved, color_thresh);
            conf_sum += conf;
        }
        let confidence = conf_sum / 64.0;

        // Temporal debounce on the robust occupancy+color grid.
        // On a cold start (no locked board yet), emit immediately on frame 1 so pressing START feels instant!
        if self.pending_colors.as_ref() == Some(&observed_colors) {
            self.pending_streak = self.pending_streak.saturating_add(1);
        } else {
            self.pending_colors = Some(observed_colors);
            self.pending_streak = 1;
        }

        // Piece counts in an ongoing game can NEVER increase (only stay equal or decrease via captures).
        let (count_increased, looks_like_drag) =
            self.last_stable_board
                .as_ref()
                .map_or((false, false), |prev| {
                    let prev_grid = board_color_grid(prev);
                    let prev_w = prev_grid
                        .iter()
                        .filter(|&&c| c == Some(Color::White))
                        .count();
                    let prev_b = prev_grid
                        .iter()
                        .filter(|&&c| c == Some(Color::Black))
                        .count();
                    let inc = obs_white > prev_w || obs_black > prev_b;

                    // Detect mid-drag: exactly 1 piece disappeared while all other 63 squares stayed
                    // identical (human lifted a piece with the mouse and hasn't dropped it yet!).
                    let mut removed = 0usize;
                    let mut added_or_changed = 0usize;
                    for sq in 0..64 {
                        if prev_grid[sq] != observed_colors[sq] {
                            if prev_grid[sq].is_some() && observed_colors[sq].is_none() {
                                removed += 1;
                            } else {
                                added_or_changed += 1;
                            }
                        }
                    }
                    let drag = removed == 1 && added_or_changed == 0;
                    (inc, drag)
                });

        // Always inspect board move highlights (yellow/green/blue, excluding red check squares!)
        let (highlight_side_to_move, highlight_last_move, highlight_unambiguous) =
            infer_turn_from_highlights(&patches, &observed_colors, white_at_bottom);
        let huci = highlight_last_move.as_deref();

        // Check whether an observed 1-ply occupancy match agrees with (or is actively contradicted by)
        // the board's live last-move highlight `huci`:
        //   - Same board OR 1-ply move matching `huci` (or no highlight on board): INSTANT Frame 1!
        //   - 1-ply move actively CONTRADICTED by `huci` (e.g. player dragging King `e1->f1->g1`
        //     to castle O-O, or Queen `c4->c6->c7`, while opponent's previous move is still highlighted
        //     yellow!): require 4 steady frames (~1.3s) so mid-drag hovers NEVER record phantom moves
        //     or swap King/Rook (`5KR1`)!
        let uci_matches_highlight = |mv: ChessMove, h: &str| -> bool {
            let uci = mv.to_uci();
            uci.starts_with(h) || h.starts_with(&uci[..4])
        };
        let (is_same_or_confirmed_1ply, move_contradicts_highlight) = if count_increased {
            (false, false)
        } else if let Some(ref prev) = self.last_stable_board {
            let prev_grid = board_color_grid(prev);
            if prev_grid == observed_colors {
                (true, false)
            } else if let Some((mv, _)) = find_legal_move_by_occupancy(prev, &observed_colors, huci)
            {
                match huci {
                    None => (true, false),
                    Some(h) if uci_matches_highlight(mv, h) => (true, false),
                    Some(_) => (false, true),
                }
            } else {
                // Also check if `flipped_prev` 1-ply contradicts an active highlight (e.g. `h1g1` vs `e1g1`)
                let mut fp = prev.clone();
                fp.side_to_move = prev.side_to_move.opposite();
                let contra = find_legal_move_by_occupancy(&fp, &observed_colors, huci)
                    .is_some_and(|(mv, _)| huci.is_some_and(|h| !uci_matches_highlight(mv, h)));
                (false, contra)
            }
        } else {
            (false, false)
        };

        let needed = if self.last_stable_board.is_none() || is_same_or_confirmed_1ply {
            1
        } else if count_increased {
            6
        } else if move_contradicts_highlight && self.required_stable_frames > 1 {
            4.max(self.required_stable_frames)
        } else {
            self.required_stable_frames
        };
        if self.pending_streak < needed {
            self.last_reject_reason = Some(format!(
                "debounce_waiting({}/{needed},count_inc={count_increased},drag_contra={move_contradicts_highlight})",
                self.pending_streak
            ));
            return None;
        }

        // 2. Track legal moves from previous stable board!
        if let Some(ref prev) = self.last_stable_board {
            if board_color_grid(prev) == observed_colors {
                let mut current = prev.clone();
                // Self-heal stale turn ONLY when an UNAMBIGUOUS 2-square last-move highlight
                // (or castling) clearly disagrees with `prev.side_to_move` — clicking your own piece
                // while the opponent's last move is still highlighted creates 3 highlighted squares
                // (`!highlight_unambiguous`) and MUST NEVER flip whose turn it is!
                if highlight_unambiguous {
                    if let Some(h_side) = highlight_side_to_move {
                        if current.side_to_move != h_side {
                            let mut fixed = current.clone();
                            fixed.side_to_move = h_side;
                            if Board::from_fen(&fixed.to_fen()).is_ok() {
                                current = fixed;
                                self.last_stable_board = Some(current.clone());
                            }
                        }
                    }
                }
                self.last_patches = Some(patches_by_sq);
                self.last_reject_reason = None;
                return Some(RecognitionOutput {
                    squares: current.squares,
                    white_at_bottom,
                    fen: current.to_fen(),
                    board: current,
                    confidence: 0.98,
                    last_move_uci: if highlight_unambiguous {
                        highlight_last_move
                    } else {
                        None
                    },
                    auto_calibrated: false,
                });
            }

            // 2a. Exact 64/64 1-ply legal move from `prev`:
            // Mathematically unambiguous — a move by `prev.side_to_move` can NEVER match the exact
            // 64-square color grid of an opposite-color move, so NEVER reject it over a noisy highlight!
            if let Some((mv, next)) = find_legal_move_by_occupancy(prev, &observed_colors, huci) {
                self.last_stable_board = Some(next.clone());
                self.last_patches = Some(patches_by_sq);
                self.last_reject_reason = None;
                return Some(RecognitionOutput {
                    squares: next.squares,
                    white_at_bottom,
                    fen: next.to_fen(),
                    board: next,
                    confidence: 0.98,
                    last_move_uci: Some(mv.to_uci()),
                    auto_calibrated: false,
                });
            }

            // 2b. Exact 2-ply legal move (e.g. you moved + opponent replied fast between frames)
            if let Some((mv2, next)) = find_2ply_move_by_occupancy(prev, &observed_colors, huci) {
                self.last_stable_board = Some(next.clone());
                self.last_patches = Some(patches_by_sq);
                self.last_reject_reason = None;
                return Some(RecognitionOutput {
                    squares: next.squares,
                    white_at_bottom,
                    fen: next.to_fen(),
                    board: next,
                    confidence: 0.96,
                    last_move_uci: Some(mv2.to_uci()),
                    auto_calibrated: false,
                });
            }

            // 2c. Flipped-turn 1-ply (recovers cleanly if previous frame had wrong turn).
            // Never accept a flipped-turn move that actively contradicts an unambiguous last-move
            // highlight (e.g. prevents matching fake `h1g1` when Chess.com's castling highlight is `e1g1`!).
            let mut flipped_prev = prev.clone();
            flipped_prev.side_to_move = prev.side_to_move.opposite();
            if let Some((mv, next)) =
                find_legal_move_by_occupancy(&flipped_prev, &observed_colors, huci)
            {
                let allowed =
                    !highlight_unambiguous || huci.is_none_or(|h| uci_matches_highlight(mv, h));
                if allowed {
                    self.last_stable_board = Some(next.clone());
                    self.last_patches = Some(patches_by_sq);
                    self.last_reject_reason = None;
                    return Some(RecognitionOutput {
                        squares: next.squares,
                        white_at_bottom,
                        fen: next.to_fen(),
                        board: next,
                        confidence: 0.95,
                        last_move_uci: Some(mv.to_uci()),
                        auto_calibrated: false,
                    });
                }
            }

            // 2d. Cursor-occlusion tolerant 1-ply match (63/64 squares + exact highlight from/to!)
            // Handles enemy moving while mouse cursor or tooltip temporarily covers 1 unrelated square.
            if let Some((mv, next)) =
                find_legal_move_by_highlight_tolerant(prev, &observed_colors, huci)
            {
                let next_grid = board_color_grid(&next);
                let mut merged_patches = patches_by_sq;
                if let Some(ref old_p) = self.last_patches {
                    for sq in 0..64 {
                        if observed_colors[sq] != next_grid[sq] {
                            merged_patches[sq] = old_p[sq].clone();
                        }
                    }
                }
                self.pending_colors = Some(next_grid);
                self.last_stable_board = Some(next.clone());
                self.last_patches = Some(merged_patches);
                self.last_reject_reason = None;
                return Some(RecognitionOutput {
                    squares: next.squares,
                    white_at_bottom,
                    fen: next.to_fen(),
                    board: next,
                    confidence: 0.94,
                    last_move_uci: Some(mv.to_uci()),
                    auto_calibrated: false,
                });
            }
            if let Some((mv, next)) =
                find_legal_move_by_highlight_tolerant(&flipped_prev, &observed_colors, huci)
            {
                let next_grid = board_color_grid(&next);
                let mut merged_patches = patches_by_sq;
                if let Some(ref old_p) = self.last_patches {
                    for sq in 0..64 {
                        if observed_colors[sq] != next_grid[sq] {
                            merged_patches[sq] = old_p[sq].clone();
                        }
                    }
                }
                self.pending_colors = Some(next_grid);
                self.last_stable_board = Some(next.clone());
                self.last_patches = Some(merged_patches);
                self.last_reject_reason = None;
                return Some(RecognitionOutput {
                    squares: next.squares,
                    white_at_bottom,
                    fen: next.to_fen(),
                    board: next,
                    confidence: 0.93,
                    last_move_uci: Some(mv.to_uci()),
                    auto_calibrated: false,
                });
            }

            // Mid-drag & transient-occlusion shield BEFORE ever abandoning legal move tracking!
            // If we already have a locked game and a frame didn't match 1-ply/2-ply/tolerant:
            //   - 1 lifted piece (`looks_like_drag`): require 8 steady frames (~2.7s) so dragging NEVER breaks tracking!
            //   - General multi-ply jump / new position: require 4 steady frames (~1.3s) in live mode.
            let cold_needed = if self.required_stable_frames <= 1 {
                1
            } else if looks_like_drag {
                8
            } else if count_increased {
                6
            } else {
                4.max(self.required_stable_frames)
            };
            if self.pending_streak < cold_needed {
                self.last_reject_reason = Some(format!(
                    "recovery_shield({}/{cold_needed},drag={looks_like_drag},w={obs_white},b={obs_black})",
                    self.pending_streak
                ));
                return None;
            }
        }

        // 3. Cold / Recovery Mid-Match Board Solver (works on ANY theme, with Continuity Anchoring!)
        // In Auto mode, re-verify visual orientation from the live pieces so a flipped mid-match jump
        // never gets solved upside-down!
        if self.orientation_mode == OrientationMode::Auto {
            let fresh_orient =
                detect_white_at_bottom(&patches, color_thresh, fallback_white_bottom);
            if fresh_orient != white_at_bottom {
                white_at_bottom = fresh_orient;
                self.last_white_at_bottom = fresh_orient;
                observed_colors = rotate_color_grid_180(&observed_colors);
            }
        }
        let patches_by_sq_final = reindex_patches_by_square(&patches, white_at_bottom);
        let (highlight_side_to_move, highlight_last_move, highlight_unambiguous) =
            infer_turn_from_highlights(&patches, &observed_colors, white_at_bottom);
        let preferred_side = highlight_side_to_move
            .or(self.forced_side_to_move)
            .unwrap_or(Color::White);

        // Piece counts can NEVER increase during the same chess game: if `count_increased` is true,
        // a brand-new game started (e.g., jumping straight from Game 1's 15-piece endgame to Game 2's
        // 32-piece `1. d4`), so NEVER carry `prev_ctx` anchors across games!
        let prev_ctx = if count_increased {
            None
        } else {
            self.last_stable_board
                .as_ref()
                .zip(self.last_patches.as_ref())
        };

        let Some((solved_board, learned_opt)) = solve_midgame_board(
            &patches_by_sq_final,
            &observed_colors,
            preferred_side,
            highlight_side_to_move.is_some() && highlight_unambiguous,
            matching_saved,
            prev_ctx,
            live_light,
            live_dark,
        ) else {
            self.last_reject_reason = Some(format!(
                "midgame_solver_failed(white={obs_white},black={obs_black},thresh={color_thresh:.1})"
            ));
            return None;
        };
        if matching_saved.is_none() {
            if let Some(learned) = learned_opt {
                self.templates = Some(learned);
            }
        }
        self.last_stable_board = Some(solved_board.clone());
        self.last_patches = Some(patches_by_sq_final);
        self.last_reject_reason = None;
        Some(RecognitionOutput {
            squares: solved_board.squares,
            white_at_bottom,
            fen: solved_board.to_fen(),
            board: solved_board,
            confidence: confidence.max(0.85),
            last_move_uci: highlight_last_move,
            auto_calibrated: false,
        })
    }
}

fn reindex_patches_by_square(
    patches: &[SquarePatch; 64],
    white_at_bottom: bool,
) -> [SquarePatch; 64] {
    let mut by_sq: Vec<SquarePatch> = vec![patches[0].clone(); 64];
    for r in 0..8u32 {
        for c in 0..8u32 {
            let sq = visual_to_square(r, c, white_at_bottom);
            by_sq[sq.0 as usize] = patches[(r * 8 + c) as usize].clone();
        }
    }
    by_sq.try_into().expect("always 64 patches")
}

/// Evaluates how well a template set's silhouettes fit the live pieces on screen (apples-to-apples,
/// color-invariant across same-color and opposite-color templates!).
fn templates_match_live_pieces(
    tset: &VisionTemplateSet,
    patches_by_sq: &[SquarePatch; 64],
    observed_colors: &[Option<Color>; 64],
) -> f32 {
    if tset.templates.is_empty() {
        return 0.0;
    }
    let kinds = [
        PieceKind::Pawn,
        PieceKind::Knight,
        PieceKind::Bishop,
        PieceKind::Rook,
        PieceKind::Queen,
        PieceKind::King,
    ];
    let mut sum = 0.0f32;
    let mut cnt = 0usize;
    for (sq_idx, &obs_col) in observed_colors.iter().enumerate() {
        let Some(col) = obs_col else {
            continue;
        };
        let p = &patches_by_sq[sq_idx];
        let best = kinds
            .iter()
            .filter_map(|&k| {
                let same = tset.templates.get(&Piece::new(col, k).to_fen_char());
                let opp = tset
                    .templates
                    .get(&Piece::new(col.opposite(), k).to_fen_char());
                same.or(opp)
                    .map(|t| silhouette_similarity(&p.fg_mask, p.fill_ratio, &t.mask, t.fill_ratio))
            })
            .fold(0.0f32, f32::max);
        sum += best;
        cnt += 1;
    }
    if cnt == 0 {
        0.0
    } else {
        sum / cnt as f32
    }
}

fn edge_cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != 256 || b.len() != 256 {
        return 0.0;
    }
    let mut dot_e = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..256 {
        dot_e += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na > 0.0 && nb > 0.0 {
        dot_e / (na.sqrt() * nb.sqrt())
    } else {
        0.0
    }
}

fn estimate_board_square_colors(patches: &[SquarePatch; 64]) -> ([u8; 3], [u8; 3]) {
    let mut p0 = Vec::with_capacity(32);
    let mut p1 = Vec::with_capacity(32);
    for r in 0..8usize {
        for c in 0..8usize {
            let bg = patches[r * 8 + c].bg_rgb;
            if (r + c) % 2 == 0 {
                p0.push(bg);
            } else {
                p1.push(bg);
            }
        }
    }
    let c0 = median_rgb(&p0);
    let c1 = median_rgb(&p1);
    if luma(c0) >= luma(c1) {
        (c0, c1)
    } else {
        (c1, c0)
    }
}

/// Color-invariant silhouette similarity (cosine + IoU + fill closeness) between two 16x16 masks.
/// White and Black pieces share identical silhouettes across every chess set, so opposite-color
/// home pieces (e.g. Black King on e8) accurately identify castled/moved pieces (e.g. White King on g1).
fn silhouette_similarity(a: &[f32], fill_a: f32, b: &[f32], fill_b: f32) -> f32 {
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    let mut inter = 0.0f32;
    let mut union = 0.0f32;
    for i in 0..256 {
        let va = a[i];
        let vb = b[i];
        dot += va * vb;
        na += va * va;
        nb += vb * vb;
        inter += va.min(vb);
        union += va.max(vb);
    }
    let cos = if na > 0.0 && nb > 0.0 {
        dot / (na.sqrt() * nb.sqrt())
    } else {
        0.0
    };
    let iou = if union > 0.0 { inter / union } else { 0.0 };
    let fill_sim = 1.0 - (fill_a - fill_b).abs().min(0.5) * 2.0;
    cos * 0.45 + iou * 0.40 + fill_sim * 0.15
}

/// Canonical 16x16 Staunton/Neo 2D piece silhouettes for deep endgames with zero home anchors.
fn builtin_piece_silhouette(kind: PieceKind) -> (Vec<f32>, f32) {
    let rows: [&str; 16] = match kind {
        PieceKind::Pawn => [
            "................",
            "................",
            "................",
            "......XXXX......",
            ".....XXXXXX.....",
            ".....XXXXXX.....",
            "......XXXX......",
            ".....XXXXXX.....",
            ".....XXXXXX.....",
            ".....XXXXXX.....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "................",
        ],
        PieceKind::Knight => [
            "................",
            "......XXXX......",
            "....XXXXXXXX....",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXX..XXXXXX..",
            ".......XXXXXXX..",
            "......XXXXXXXX..",
            ".....XXXXXXXXX..",
            "....XXXXXXXXXX..",
            "....XXXXXXXXXX..",
            "...XXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "................",
        ],
        PieceKind::Bishop => [
            ".......XX.......",
            "......XXXX......",
            ".....XXXXXX.....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            ".....XXXXXX.....",
            ".....XXXXXX.....",
            ".....XXXXXX.....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            ".XXXXXXXXXXXXXX.",
            "..XXXXXXXXXXXX..",
            "................",
        ],
        PieceKind::Rook => [
            "................",
            "..XXX..XX..XXX..",
            "..XXX..XX..XXX..",
            "..XXXXXXXXXXXX..",
            "...XXXXXXXXXX...",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "....XXXXXXXX....",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "................",
        ],
        PieceKind::Queen => [
            "..X...X..X...X..",
            "..X...X..X...X..",
            ".XX..XXXXXX..XX.",
            ".XXXXXXXXXXXXXX.",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "...XXXXXXXXXX...",
            "...XXXXXXXXXX...",
            "...XXXXXXXXXX...",
            "...XXXXXXXXXX...",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "................",
        ],
        PieceKind::King => [
            ".......XX.......",
            ".....XXXXXX.....",
            ".......XX.......",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            ".XXXXXXXXXXXXXX.",
            ".XXXXXXXXXXXXXX.",
            ".XXXXXXXXXXXXXX.",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "...XXXXXXXXXX...",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "..XXXXXXXXXXXX..",
            "................",
        ],
    };
    let mut mask = Vec::with_capacity(256);
    let mut count = 0usize;
    for r in rows {
        for b in r.bytes() {
            if b == b'X' {
                mask.push(1.0);
                count += 1;
            } else {
                mask.push(0.0);
            }
        }
    }
    (mask, count as f32 / 256.0)
}

/// Horizontally mirrors a 16x16 mask (so left-facing and right-facing Knights both match!).
fn mirror_mask_16x16(mask: &[f32]) -> Vec<f32> {
    let mut out = vec![0.0f32; 256];
    for y in 0..16 {
        for x in 0..16 {
            out[y * 16 + (15 - x)] = mask[y * 16 + x];
        }
    }
    out
}

/// Exact Maximum-Weight Bipartite Matching (Hungarian / Kuhn-Munkres algorithm).
/// Assigns each of `n_rows` pieces to a distinct column in `0..n_cols` (`n_rows <= n_cols`)
/// maximizing total weight `sum_r weights[r][assigned_col[r]]` in O(n_rows^2 * n_cols) (~20 us for <= 17).
fn hungarian_max_weight(weights: &[Vec<f32>]) -> Vec<usize> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let m = weights[0].len();
    assert!(m >= n);

    let max_w = weights
        .iter()
        .flat_map(|row| row.iter().copied())
        .fold(f32::NEG_INFINITY, f32::max);

    let mut u = vec![0.0f64; n + 1];
    let mut v = vec![0.0f64; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];

    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=m {
                if !used[j] {
                    let cost = (max_w - weights[i0 - 1][j - 1]) as f64;
                    let cur = cost - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }

    let mut assignment = vec![0usize; n];
    for j in 1..=m {
        if p[j] > 0 {
            assignment[p[j] - 1] = j - 1;
        }
    }
    assignment
}

/// Solves a cold or recovery mid-match board into a 100% legal chess position by combining:
/// 1. Dual built-in presets (Chess.com Classic/Staunton + Chess.com Default Neo), shape-validated
///    saved templates, live home-square self-templates, AND `prev_ctx` live continuity templates.
/// 2. Apples-to-apples pure silhouette scoring + centered same-color edge tiebreaker (zero mixed-metric bias)
///    + theme-independent Knight asymmetry geometry (`top_skew`, `max_row_drift`, `symmetry`).
/// 3. Continuity anchoring (`+2.40` stationary piece lock + `+0.85` disappeared-piece identity transfer)
///    when recovering from missed plies in an ongoing game, plus exact Hungarian maximum-weight
///    bipartite matching over legal material capacities & automatic check-validity repair.
#[allow(clippy::too_many_arguments)]
fn solve_midgame_board(
    patch_by_sq: &[SquarePatch; 64],
    observed_colors: &[Option<Color>; 64],
    preferred_side: Color,
    has_strong_highlight_turn: bool,
    saved_templates: Option<&VisionTemplateSet>,
    prev_ctx: Option<(&Board, &[SquarePatch; 64])>,
    live_light: [u8; 3],
    live_dark: [u8; 3],
) -> Option<(Board, Option<VisionTemplateSet>)> {
    let mut self_templates: BTreeMap<char, PieceTemplate> = BTreeMap::new();
    let start = Board::starting_position();
    let mut accum: BTreeMap<char, TemplateAccum> = BTreeMap::new();

    // Estimate median Pawn fill_ratio & bbox_h on ranks 2 and 7 (filtering out non-pawns sitting on rank 2/7!)
    let mut white_pawn_fills = Vec::new();
    let mut white_pawn_hs = Vec::new();
    let mut black_pawn_fills = Vec::new();
    let mut black_pawn_hs = Vec::new();
    for file in 0..8usize {
        if observed_colors[8 + file] == Some(Color::White) {
            let p = &patch_by_sq[8 + file];
            if p.symmetry >= 0.84 && p.top_skew < 0.55 {
                white_pawn_fills.push(p.fill_ratio);
                white_pawn_hs.push(p.bbox_h);
            }
        }
        if observed_colors[48 + file] == Some(Color::Black) {
            let p = &patch_by_sq[48 + file];
            if p.symmetry >= 0.84 && p.top_skew < 0.55 {
                black_pawn_fills.push(p.fill_ratio);
                black_pawn_hs.push(p.bbox_h);
            }
        }
    }
    white_pawn_fills.sort_by(|a, b| a.total_cmp(b));
    white_pawn_hs.sort_by(|a, b| a.total_cmp(b));
    black_pawn_fills.sort_by(|a, b| a.total_cmp(b));
    black_pawn_hs.sort_by(|a, b| a.total_cmp(b));
    let wp_med_fill = white_pawn_fills.get(white_pawn_fills.len() / 2).copied();
    let wp_med_h = white_pawn_hs.get(white_pawn_hs.len() / 2).copied();
    let bp_med_fill = black_pawn_fills.get(black_pawn_fills.len() / 2).copied();
    let bp_med_h = black_pawn_hs.get(black_pawn_hs.len() / 2).copied();

    let is_likely_home_pawn = |sq_idx: usize, color: Color| -> bool {
        let p = &patch_by_sq[sq_idx];
        if p.symmetry < 0.84 || p.top_skew >= 0.55 {
            return false;
        }
        let (ref_fill, ref_h) = if color == Color::White {
            (wp_med_fill, wp_med_h)
        } else {
            (bp_med_fill, bp_med_h)
        };
        if let Some(rf) = ref_fill {
            if p.fill_ratio > rf + 0.08 {
                return false;
            }
        }
        if let Some(rh) = ref_h {
            if p.bbox_h > rh + 0.12 {
                return false;
            }
        }
        true
    };

    let kinds = [
        PieceKind::Pawn,
        PieceKind::Knight,
        PieceKind::Bishop,
        PieceKind::Rook,
        PieceKind::Queen,
        PieceKind::King,
    ];
    let builtins: Vec<(Vec<f32>, f32)> =
        kinds.iter().map(|&k| builtin_piece_silhouette(k)).collect();
    let knight_mirror = mirror_mask_16x16(&builtins[1].0);

    let kind_to_idx = |k: PieceKind| -> usize {
        match k {
            PieceKind::Pawn => 0,
            PieceKind::Knight => 1,
            PieceKind::Bishop => 2,
            PieceKind::Rook => 3,
            PieceKind::Queen => 4,
            PieceKind::King => 5,
        }
    };

    let builtin_sim = |p: &SquarePatch, ki: usize| -> f32 {
        let (ref bmask, bfill) = builtins[ki];
        let mut s = silhouette_similarity(&p.fg_mask, p.fill_ratio, bmask, bfill);
        if ki == 1 {
            s = s.max(silhouette_similarity(
                &p.fg_mask,
                p.fill_ratio,
                &knight_mirror,
                bfill,
            ));
        }
        s
    };

    let sil_pair = |a: &SquarePatch, b: &SquarePatch| -> f32 {
        silhouette_similarity(&a.fg_mask, a.fill_ratio, &b.fg_mask, b.fill_ratio)
    };

    let patch_sim = |sq_a: usize, sq_b: usize| -> f32 {
        let a = &patch_by_sq[sq_a];
        let b = &patch_by_sq[sq_b];
        let sil = sil_pair(a, b);
        if observed_colors[sq_a] == observed_colors[sq_b] {
            sil * 0.65 + edge_cosine(&a.edge_mask, &b.edge_mask) * 0.35
        } else {
            sil
        }
    };

    // Continuity Analysis from `prev_ctx`:
    // If >= 55% of `prev_board`'s pieces are still sitting on the exact same squares with the same color,
    // we are recovering from missed plies in the SAME game! Harvest live ground-truth templates from
    // stationary pieces, anchor stationary pieces (+2.40) so they NEVER mutate, and track disappeared
    // pieces so moved pieces carry their exact identity onto their new squares!
    let mut stationary_anchor: [Option<PieceKind>; 64] = [None; 64];
    let mut live_prev_templates: BTreeMap<char, PieceTemplate> = BTreeMap::new();
    let mut disappeared_white: Vec<(PieceKind, &SquarePatch)> = Vec::new();
    let mut disappeared_black: Vec<(PieceKind, &SquarePatch)> = Vec::new();
    let mut appeared_white_cnt = 0usize;
    let mut appeared_black_cnt = 0usize;
    let mut has_prev_continuity = false;

    if let Some((prev_board, prev_patches)) = prev_ctx {
        let mut prev_w = 0usize;
        let mut prev_b = 0usize;
        let mut obs_w = 0usize;
        let mut obs_b = 0usize;
        let mut same_col_overlap = 0usize;
        for (prev_sq, obs_sq) in prev_board.squares.iter().zip(observed_colors.iter()) {
            if let Some(pc) = prev_sq {
                match pc.color {
                    Color::White => prev_w += 1,
                    Color::Black => prev_b += 1,
                }
                if *obs_sq == Some(pc.color) {
                    same_col_overlap += 1;
                }
            }
            match obs_sq {
                Some(Color::White) => obs_w += 1,
                Some(Color::Black) => obs_b += 1,
                None => {}
            }
        }
        let prev_total = prev_w + prev_b;
        let obs_total = obs_w + obs_b;
        // Strict same-game invariant: piece counts can NEVER increase in the same chess game,
        // and overlap must be >= 65% of the LARGER piece count (stops a 15-piece Game 1 endgame
        // from ever falsely overlapping with a 32-piece Game 2 opening!).
        if obs_w <= prev_w
            && obs_b <= prev_b
            && prev_total >= 4
            && obs_total >= 4
            && same_col_overlap * 100 >= prev_total.max(obs_total) * 65
        {
            has_prev_continuity = true;
            let mut prev_accum: BTreeMap<char, TemplateAccum> = BTreeMap::new();
            for sq in 0..64 {
                match (prev_board.squares[sq], observed_colors[sq]) {
                    (Some(pc), Some(obs_c)) if obs_c == pc.color => {
                        let cur_p = &patch_by_sq[sq];
                        let old_p = &prev_patches[sq];
                        let s = sil_pair(cur_p, old_p);
                        let ec = edge_cosine(&cur_p.edge_mask, &old_p.edge_mask);
                        let knight_consistent =
                            (cur_p.top_skew >= 0.65) == (old_p.top_skew >= 0.65);
                        if s >= 0.90 && ec >= 0.78 && knight_consistent {
                            stationary_anchor[sq] = Some(pc.kind);
                            prev_accum
                                .entry(pc.to_fen_char())
                                .or_insert_with(TemplateAccum::new)
                                .add(cur_p);
                        } else {
                            // Different piece of the same color replaced this square (e.g. R moved to K's square)
                            match pc.color {
                                Color::White => {
                                    disappeared_white.push((pc.kind, old_p));
                                    appeared_white_cnt += 1;
                                }
                                Color::Black => {
                                    disappeared_black.push((pc.kind, old_p));
                                    appeared_black_cnt += 1;
                                }
                            }
                        }
                    }
                    (Some(pc), _) => match pc.color {
                        Color::White => disappeared_white.push((pc.kind, &prev_patches[sq])),
                        Color::Black => disappeared_black.push((pc.kind, &prev_patches[sq])),
                    },
                    (None, Some(Color::White)) => appeared_white_cnt += 1,
                    (None, Some(Color::Black)) => appeared_black_cnt += 1,
                    (None, None) => {}
                }
            }
            for (ch, acc) in prev_accum {
                live_prev_templates.insert(ch, acc.finish(ch));
            }
        }
    }

    // Detect likely castled configurations so we don't learn Knight/Bishop from castled K/R!
    let white_castled_k = observed_colors[4].is_none() && observed_colors[6] == Some(Color::White);
    let white_castled_q = observed_colors[4].is_none() && observed_colors[2] == Some(Color::White);
    let black_castled_k =
        observed_colors[60].is_none() && observed_colors[62] == Some(Color::Black);
    let black_castled_q =
        observed_colors[60].is_none() && observed_colors[58] == Some(Color::Black);

    // Stage 1: Gather raw home-square candidates per PieceKind and find each kind's consensus medoid!
    let mut home_cands: [Vec<usize>; 6] = Default::default();
    for (sq_idx, &obs_col) in observed_colors.iter().enumerate() {
        let Some(expected) = start.squares[sq_idx] else {
            continue;
        };
        if obs_col != Some(expected.color) {
            continue;
        }
        if (white_castled_k && matches!(sq_idx, 5 | 6))
            || (white_castled_q && matches!(sq_idx, 2 | 3))
            || (black_castled_k && matches!(sq_idx, 61 | 62))
            || (black_castled_q && matches!(sq_idx, 58 | 59))
        {
            continue;
        }
        if expected.kind == PieceKind::Pawn && !is_likely_home_pawn(sq_idx, expected.color) {
            continue;
        }
        home_cands[kind_to_idx(expected.kind)].push(sq_idx);
    }

    // Multi-Preset Selection:
    // Automatically detects Chess.com Classic/Staunton, Default Neo, AND Light/Modern piece sets
    // (enabling instant 64/64 cold mid-match / endgame hot-starts even with zero home pieces!),
    // while cleanly rejecting all presets (< 0.80) on Grook/custom/block themes so live self-templates take control!
    let presets = [
        builtin_neo_templates(),
        builtin_neo_default_templates(),
        builtin_light_templates(),
    ];
    let best_preset: Option<&VisionTemplateSet> = presets
        .into_iter()
        .map(|preset| {
            (
                templates_match_live_pieces(preset, patch_by_sq, observed_colors),
                preset,
            )
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|(fit, _)| *fit >= 0.80)
        .map(|(_, preset)| preset);

    let mut kind_medoid: [Option<usize>; 6] = [None; 6];
    for ki in 0..6usize {
        let cands = &home_cands[ki];
        if cands.is_empty() {
            continue;
        }
        let best = cands.iter().copied().max_by(|&a, &b| {
            let score_cand = |sq: usize| -> f32 {
                let pa = &patch_by_sq[sq];
                let peer_avg = if cands.len() > 1 {
                    let sum: f32 = cands
                        .iter()
                        .filter(|&&o| o != sq)
                        .map(|&o| patch_sim(sq, o))
                        .sum();
                    sum / ((cands.len() - 1) as f32)
                } else {
                    0.0
                };
                let mut sc = peer_avg + 0.75 * builtin_sim(pa, ki);
                if ki == 1 && (pa.top_skew >= 0.65 || pa.max_row_drift >= 1.55) {
                    sc += 0.35;
                }
                sc
            };
            score_cand(a).total_cmp(&score_cand(b))
        });
        kind_medoid[ki] = best;
    }

    // Stage 2: Reject any home-square intruder whose silhouette matches a DIFFERENT legal kind's medoid better!
    let mut verified_home_sq = [false; 64];
    for ki in 0..6usize {
        for &sq_idx in &home_cands[ki] {
            let p = &patch_by_sq[sq_idx];
            let rank = sq_idx / 8;
            let (own_sim, is_singleton) = match kind_medoid[ki] {
                Some(msq) if msq == sq_idx => {
                    let peers: Vec<f32> = home_cands[ki]
                        .iter()
                        .filter(|&&o| o != sq_idx)
                        .map(|&o| sil_pair(p, &patch_by_sq[o]))
                        .collect();
                    if peers.is_empty() {
                        (0.92, true)
                    } else {
                        (peers.iter().copied().fold(0.0f32, f32::max), false)
                    }
                }
                Some(msq) => (sil_pair(p, &patch_by_sq[msq]), false),
                None => (0.0, false),
            };

            let best_other = (0..6usize)
                .filter(|&ok| ok != ki && !(ok == 0 && (rank == 0 || rank == 7)))
                .filter_map(|ok| kind_medoid[ok].map(|msq| (ok, sil_pair(p, &patch_by_sq[msq]))))
                .max_by(|a, b| a.1.total_cmp(&b.1));

            if let Some((other_ki, best_other_sim)) = best_other {
                let is_intruder = if is_singleton {
                    best_other_sim > 0.94 && builtin_sim(p, other_ki) > builtin_sim(p, ki) + 0.08
                } else {
                    best_other_sim > own_sim + 0.05
                };
                if is_intruder {
                    continue;
                }
            }

            // On recognized Classic/Neo boards, also reject any home-square intruder (like Black Rook on f8
            // when zero home Rooks remain!) that strongly matches a DIFFERENT preset piece kind!
            if let Some(preset) = best_preset {
                let expected = start.squares[sq_idx].unwrap();
                let preset_sil_for = |kind_check: PieceKind| -> f32 {
                    let same = preset
                        .templates
                        .get(&Piece::new(expected.color, kind_check).to_fen_char());
                    let opp = preset
                        .templates
                        .get(&Piece::new(expected.color.opposite(), kind_check).to_fen_char());
                    same.or(opp)
                        .map(|t| {
                            silhouette_similarity(&p.fg_mask, p.fill_ratio, &t.mask, t.fill_ratio)
                        })
                        .unwrap_or(0.0)
                };
                let preset_own = preset_sil_for(expected.kind);
                let preset_best_other = kinds
                    .iter()
                    .enumerate()
                    .filter(|&(ok, _)| ok != ki && !(ok == 0 && (rank == 0 || rank == 7)))
                    .map(|(_, &ok_kind)| preset_sil_for(ok_kind))
                    .fold(0.0f32, f32::max);
                if preset_best_other > preset_own + 0.06 {
                    continue;
                }
            }

            verified_home_sq[sq_idx] = true;
            let expected = start.squares[sq_idx].unwrap();
            accum
                .entry(expected.to_fen_char())
                .or_insert_with(TemplateAccum::new)
                .add(p);
        }
    }

    for (ch, acc) in accum {
        self_templates.insert(ch, acc.finish(ch));
    }

    // Safe template precedence (lowest -> highest):
    //   1. Best built-in preset (Classic or Default Neo)
    //   2. Shape-validated saved_templates
    //   3. Fresh verified live home self_templates
    //   4. Fresh live prev_templates (from this exact ongoing game!)
    let mut active_templates: BTreeMap<char, PieceTemplate> = match best_preset {
        Some(preset) => preset.templates.clone(),
        None => BTreeMap::new(),
    };
    if let Some(saved) = saved_templates {
        for (&ch, tpl) in &saved.templates {
            active_templates.insert(ch, tpl.clone());
        }
    }
    for (&ch, tpl) in &self_templates {
        active_templates.insert(ch, tpl.clone());
    }
    for (&ch, tpl) in &live_prev_templates {
        active_templates.insert(ch, tpl.clone());
    }

    let mut squares = [None; 64];
    let mut all_piece_scores: BTreeMap<usize, [f32; 6]> = BTreeMap::new();

    for color in [Color::White, Color::Black] {
        let occ_sqs: Vec<usize> = (0..64)
            .filter(|&i| observed_colors[i] == Some(color))
            .collect();
        if occ_sqs.is_empty() {
            return None;
        }

        let (med_pawn_fill, med_pawn_h) = if color == Color::White {
            (wp_med_fill.or(bp_med_fill), wp_med_h.or(bp_med_h))
        } else {
            (bp_med_fill.or(wp_med_fill), bp_med_h.or(wp_med_h))
        };
        let (disappeared_list, appeared_cnt) = if color == Color::White {
            (&disappeared_white, appeared_white_cnt)
        } else {
            (&disappeared_black, appeared_black_cnt)
        };

        let mut scores: Vec<(usize, [f32; 6])> = Vec::with_capacity(occ_sqs.len());
        for &sq_idx in &occ_sqs {
            let p = &patch_by_sq[sq_idx];
            let rank = sq_idx / 8;
            let mut sc = [0.0f32; 6];
            let mut edge_vals: [Option<f32>; 6] = [None; 6];
            let mut edge_sum = 0.0f32;
            let mut edge_cnt = 0usize;

            // Step A: Apples-to-apples pure silhouette scoring across ALL 6 kinds (zero mixed-metric bias!)
            for (ki, &kind) in kinds.iter().enumerate() {
                let same_ch = Piece::new(color, kind).to_fen_char();
                let opp_ch = Piece::new(color.opposite(), kind).to_fen_char();

                if let Some(tpl) = active_templates.get(&same_ch) {
                    let sil =
                        silhouette_similarity(&p.fg_mask, p.fill_ratio, &tpl.mask, tpl.fill_ratio);
                    sc[ki] = sil * 2.50;
                    if tpl.edge.len() == 256 {
                        let ec = edge_cosine(&p.edge_mask, &tpl.edge);
                        edge_vals[ki] = Some(ec);
                        edge_sum += ec;
                        edge_cnt += 1;
                    }
                } else if let Some(opp_tpl) = active_templates.get(&opp_ch) {
                    let sil = silhouette_similarity(
                        &p.fg_mask,
                        p.fill_ratio,
                        &opp_tpl.mask,
                        opp_tpl.fill_ratio,
                    );
                    sc[ki] = sil * 2.48;
                } else {
                    let sil = builtin_sim(p, ki);
                    sc[ki] = sil * 2.35;
                }
            }

            // Step B: Centered same-color edge tiebreaker (separates King/Bishop cross & Queen crown
            // cleanly when nearly all kinds for `color` have same-color edge templates, without EVER
            // biasing a subset of same-color templates against opposite-color silhouette templates!)
            if edge_cnt >= 5 {
                let mean_edge = edge_sum / edge_cnt as f32;
                for ki in 0..6usize {
                    if let Some(ec) = edge_vals[ki] {
                        sc[ki] += (ec - mean_edge) * 0.65;
                    }
                }
            }

            // Step C: Universal theme-independent geometry cues!
            // Across Classic, Default Neo, Grook, and synthetic sprites:
            //   Knights have `top_skew >= 0.95` & `max_row_drift >= 2.00` (`base_sym <= 0.84`)
            //   Symmetric pieces (P/B/R/Q/K) have `top_skew <= 0.30` & `max_row_drift <= 0.90` (`base_sym >= 0.85`)
            let strong_knight_shape = p.top_skew >= 0.65 || p.max_row_drift >= 1.55;
            let moderate_knight_shape = !strong_knight_shape
                && p.symmetry < 0.83
                && (p.top_skew >= 0.45 || p.max_row_drift >= 1.25);
            let strong_symmetric_shape =
                p.symmetry >= 0.88 && p.top_skew <= 0.35 && p.max_row_drift <= 1.00;

            for (ki, &kind) in kinds.iter().enumerate() {
                if kind == PieceKind::Knight {
                    if strong_knight_shape {
                        sc[ki] += 0.55;
                    } else if moderate_knight_shape {
                        sc[ki] += 0.30;
                    } else if strong_symmetric_shape {
                        sc[ki] -= 0.35;
                    }
                } else if strong_knight_shape {
                    sc[ki] -= 0.35;
                } else if moderate_knight_shape {
                    sc[ki] -= 0.18;
                }

                if kind == PieceKind::Pawn {
                    if rank == 0 || rank == 7 {
                        sc[ki] = -1000.0;
                    } else {
                        if let Some(rf) = med_pawn_fill {
                            if p.fill_ratio > rf + 0.11 {
                                sc[ki] -= 0.25;
                            }
                        }
                        if let Some(rh) = med_pawn_h {
                            if p.bbox_h > rh + 0.14 {
                                sc[ki] -= 0.25;
                            }
                        }
                    }
                }

                if verified_home_sq[sq_idx]
                    && start.squares[sq_idx] == Some(Piece::new(color, kind))
                {
                    sc[ki] += 0.10;
                }
                if kind == PieceKind::King {
                    let king_home_or_castled = (color == Color::White
                        && matches!(sq_idx, 2 | 4 | 6))
                        || (color == Color::Black && matches!(sq_idx, 58 | 60 | 62));
                    if king_home_or_castled {
                        sc[ki] += 0.14;
                    }
                }
            }

            // Step D: Continuity Anchor & Disappeared-Piece Identity Transfer!
            if let Some(anchored_kind) = stationary_anchor[sq_idx] {
                sc[kind_to_idx(anchored_kind)] += 2.40;
            } else if has_prev_continuity && !disappeared_list.is_empty() {
                if disappeared_list.len() == 1 && appeared_cnt == 1 {
                    // Unambiguous single moved piece of `color` -> carry exact identity ONLY when
                    // both silhouette AND Knight-asymmetry match (prevents propagating a misread piece)!
                    let (moved_kind, prev_p) = disappeared_list[0];
                    let knight_consistent = (p.top_skew >= 0.65) == (prev_p.top_skew >= 0.65);
                    if sil_pair(p, prev_p) >= 0.85 && knight_consistent {
                        sc[kind_to_idx(moved_kind)] += 1.25;
                    }
                } else {
                    let mut best_by_kind = [0.0f32; 6];
                    for &(dkind, prev_p) in disappeared_list {
                        if (p.top_skew >= 0.65) != (prev_p.top_skew >= 0.65) {
                            continue;
                        }
                        let s = sil_pair(p, prev_p);
                        let dki = kind_to_idx(dkind);
                        if s > best_by_kind[dki] {
                            best_by_kind[dki] = s;
                        }
                    }
                    for ki in 0..6usize {
                        if best_by_kind[ki] >= 0.86 {
                            sc[ki] += best_by_kind[ki] * 0.85;
                        }
                    }
                }
            }

            all_piece_scores.insert(sq_idx, sc);
            scores.push((sq_idx, sc));
        }

        // 1. Assign EXACTLY 1 King using King-score + King-vs-best-other margin (never adjacent to opponent King!)
        let opponent_king =
            (0..64).find(|&i| squares[i] == Some(Piece::new(color.opposite(), PieceKind::King)));
        let king_pos = scores
            .iter()
            .enumerate()
            .filter(|(_, (sq_idx, _))| {
                if let Some(ok) = opponent_king {
                    let df = ((sq_idx % 8) as i32 - (ok % 8) as i32).abs();
                    let dr = ((sq_idx / 8) as i32 - (ok / 8) as i32).abs();
                    df > 1 || dr > 1
                } else {
                    true
                }
            })
            .max_by(|(_, (_, a)), (_, (_, b))| {
                let best_other_a = a[..5].iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let best_other_b = b[..5].iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let ka = a[5] + (a[5] - best_other_a) * 0.7;
                let kb = b[5] + (b[5] - best_other_b) * 0.7;
                ka.total_cmp(&kb)
            })
            .map(|(idx, _)| idx)?;

        let king_sq = scores.remove(king_pos).0;
        squares[king_sq] = Some(Piece::new(color, PieceKind::King));

        // 2. Globally optimal exact Hungarian matching for all remaining non-King pieces!
        #[derive(Clone, Copy)]
        struct Slot {
            ki: usize,
            bishop_light: Option<bool>,
            penalty: f32,
        }
        let mut slots: Vec<Slot> = Vec::with_capacity(18);
        for _ in 0..8 {
            slots.push(Slot {
                ki: 0,
                bishop_light: None,
                penalty: 0.0,
            });
        }
        for _ in 0..2 {
            slots.push(Slot {
                ki: 1,
                bishop_light: None,
                penalty: 0.0,
            });
        }
        slots.push(Slot {
            ki: 2,
            bishop_light: Some(true),
            penalty: 0.0,
        });
        slots.push(Slot {
            ki: 2,
            bishop_light: Some(false),
            penalty: 0.0,
        });
        for _ in 0..2 {
            slots.push(Slot {
                ki: 3,
                bishop_light: None,
                penalty: 0.0,
            });
        }
        slots.push(Slot {
            ki: 4,
            bishop_light: None,
            penalty: 0.0,
        });
        while slots.len() < scores.len().max(17) {
            slots.push(Slot {
                ki: 4,
                bishop_light: None,
                penalty: -0.35,
            });
        }

        let mut weights: Vec<Vec<f32>> = Vec::with_capacity(scores.len());
        for &(sq_idx, sc) in &scores {
            let file = sq_idx % 8;
            let rank = sq_idx / 8;
            let is_light_sq = (file + rank) % 2 == 1;
            let mut row = Vec::with_capacity(slots.len());
            for slot in &slots {
                let mut w = sc[slot.ki] + slot.penalty;
                if let Some(want_light) = slot.bishop_light {
                    w += if is_light_sq == want_light {
                        0.04
                    } else {
                        -0.06
                    };
                }
                row.push(w);
            }
            weights.push(row);
        }

        let assigned = hungarian_max_weight(&weights);
        for (i, &(sq_idx, _)) in scores.iter().enumerate() {
            let slot = slots[assigned[i]];
            squares[sq_idx] = Some(Piece::new(color, kinds[slot.ki]));
        }
    }

    let board = build_valid_board_with_repair(
        squares,
        preferred_side,
        has_strong_highlight_turn,
        &all_piece_scores,
        patch_by_sq,
    )?;
    let learned = if self_templates.len() >= 10 {
        Some(VisionTemplateSet {
            theme_label: "Auto-Learned Mid-Game Theme".into(),
            light_square_rgb: live_light,
            dark_square_rgb: live_dark,
            templates: self_templates,
        })
    } else {
        None
    };

    Some((board, learned))
}

/// Returns `true` if `from` -> `to` follows valid chess piece movement geometry
/// (rank, file, diagonal, or knight L-jump) so a randomly clicked own piece isn't paired
/// with an unrelated empty `from` square!
fn is_plausible_move_geometry(from: Square, to: Square) -> bool {
    let df = (from.file() as i32 - to.file() as i32).abs();
    let dr = (from.rank() as i32 - to.rank() as i32).abs();
    if df == 0 && dr == 0 {
        return false;
    }
    df == 0 || dr == 0 || df == dr || (df == 1 && dr == 2) || (df == 2 && dr == 1)
}

/// Detects Chess.com / Lichess bright red check-king / right-click arrow-square highlights
/// so a checked King is NEVER mistaken for the piece that just moved!
/// Uses true red hue (`R >> G` and `R >> B` in absolute RGB) so yellow (`R ≈ G`) on dark green
/// squares is NEVER misclassified as red!
fn is_red_check_highlight(bg: [u8; 3]) -> bool {
    bg[0] >= 160 && (bg[0] as i32) >= (bg[1] as i32) + 50 && (bg[0] as i32) >= (bg[2] as i32) + 50
}

/// Inspects square background colors for Chess.com / Lichess last-move highlights (yellow, green,
/// blue, etc.). Returns `(next_turn, last_move_uci, is_unambiguous)`.
/// `is_unambiguous` is `true` ONLY for a clean 2-square single move (1 empty + 1 occupied) or castling,
/// and `false` when 2+ occupied squares are highlighted (e.g., last enemy move + user clicking own piece)
/// so clicking your own piece can NEVER flip an already-locked game's turn!
fn infer_turn_from_highlights(
    patches: &[SquarePatch; 64],
    observed_colors: &[Option<Color>; 64],
    white_at_bottom: bool,
) -> (Option<Color>, Option<String>, bool) {
    let mut p0 = Vec::with_capacity(32);
    let mut p1 = Vec::with_capacity(32);
    for r in 0..8usize {
        for c in 0..8usize {
            let bg = patches[r * 8 + c].bg_rgb;
            if (r + c) % 2 == 0 {
                p0.push(bg);
            } else {
                p1.push(bg);
            }
        }
    }
    let c0 = median_rgb(&p0);
    let c1 = median_rgb(&p1);

    let mut highlighted_empty: Vec<(Square, [i32; 3], u32)> = Vec::new();
    let mut highlighted_occupied: Vec<(Square, Color, [i32; 3], u32)> = Vec::new();

    for r in 0..8u32 {
        for c in 0..8u32 {
            let idx = (r * 8 + c) as usize;
            let expected = if (r + c) % 2 == 0 { c0 } else { c1 };
            let bg = patches[idx].bg_rgb;
            let dist = color_dist_l1(bg, expected);
            if dist > 34 {
                let delta = [
                    bg[0] as i32 - expected[0] as i32,
                    bg[1] as i32 - expected[1] as i32,
                    bg[2] as i32 - expected[2] as i32,
                ];
                // Ignore red check-king highlights completely!
                if is_red_check_highlight(bg) {
                    continue;
                }
                let sq = visual_to_square(r, c, white_at_bottom);
                if let Some(color) = observed_colors[sq.0 as usize] {
                    highlighted_occupied.push((sq, color, delta, dist));
                } else {
                    highlighted_empty.push((sq, delta, dist));
                }
            }
        }
    }

    if highlighted_occupied.is_empty() {
        return (None, None, false);
    }

    let delta_dist = |a: [i32; 3], b: [i32; 3]| -> i32 {
        (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()
    };

    // Check castling first (Chess.com highlights king+rook landing squares g1/f1, c1/d1, g8/f8, c8/d8)
    let castling_match = |sqs: &[(Square, Color, [i32; 3], u32)]| -> Option<(Color, String)> {
        let has = |name: &str, col: Color| {
            sqs.iter()
                .any(|(s, c, _, _)| *c == col && s.to_algebraic() == name)
        };
        if has("g1", Color::White) && has("f1", Color::White) {
            Some((Color::Black, "e1g1".to_string()))
        } else if has("c1", Color::White) && has("d1", Color::White) {
            Some((Color::Black, "e1c1".to_string()))
        } else if has("g8", Color::Black) && has("f8", Color::Black) {
            Some((Color::White, "e8g8".to_string()))
        } else if has("c8", Color::Black) && has("d8", Color::Black) {
            Some((Color::White, "e8c8".to_string()))
        } else {
            None
        }
    };

    // A genuine single-piece move ALWAYS leaves an empty `from` square highlighted!
    // If NO empty square is highlighted, only castling is a real move — a single clicked piece
    // sitting in place must NEVER flip whose turn it is!
    if highlighted_empty.is_empty() {
        if let Some((next_turn, castle_uci)) = castling_match(&highlighted_occupied) {
            return (Some(next_turn), Some(castle_uci), true);
        }
        return (None, None, false);
    }

    if highlighted_occupied.len() == 1 {
        let (to_sq, moved_color, to_delta, _) = highlighted_occupied[0];
        // Prefer geometrically reachable empty `from` square with closest highlight color
        let best_from = highlighted_empty
            .iter()
            .filter(|(from_sq, _, _)| is_plausible_move_geometry(*from_sq, to_sq))
            .min_by_key(|(_, ed, _)| delta_dist(*ed, to_delta))
            .or_else(|| {
                highlighted_empty
                    .iter()
                    .min_by_key(|(_, ed, _)| delta_dist(*ed, to_delta))
            });
        if let Some((from_sq, _, _)) = best_from {
            return (
                Some(moved_color.opposite()),
                Some(format!(
                    "{}{}",
                    from_sq.to_algebraic(),
                    to_sq.to_algebraic()
                )),
                highlighted_empty.len() == 1,
            );
        }
        return (None, None, false);
    }

    // Multiple occupied squares highlighted (castling OR last move + user clicked their own piece!):
    if let Some((next_turn, castle_uci)) = castling_match(&highlighted_occupied) {
        return (Some(next_turn), Some(castle_uci), true);
    }

    // Score every `(from_empty, to_occupied)` pair by BOTH chess move geometry AND highlight tint match,
    // marked `is_unambiguous = false` because 2+ occupied squares are highlighted simultaneously!
    let mut best_pair: Option<(i32, Square, Square, Color)> = None;
    for &(from_sq, from_delta, _) in &highlighted_empty {
        for &(to_sq, moved_color, to_delta, _) in &highlighted_occupied {
            if !is_plausible_move_geometry(from_sq, to_sq) {
                continue;
            }
            let cost = delta_dist(from_delta, to_delta);
            if best_pair.map(|b| cost < b.0).unwrap_or(true) {
                best_pair = Some((cost, from_sq, to_sq, moved_color));
            }
        }
    }
    if let Some((_, from_sq, to_sq, moved_color)) = best_pair {
        return (
            Some(moved_color.opposite()),
            Some(format!(
                "{}{}",
                from_sq.to_algebraic(),
                to_sq.to_algebraic()
            )),
            false,
        );
    }

    // Fallback: if all highlighted occupied squares share one color, infer opposite turn (ambiguous)
    let first_col = highlighted_occupied[0].1;
    if highlighted_occupied
        .iter()
        .all(|(_, c, _, _)| *c == first_col)
    {
        return (Some(first_col.opposite()), None, false);
    }

    (None, None, false)
}

fn build_valid_board_with_repair(
    squares: [Option<Piece>; 64],
    preferred_side: Color,
    has_strong_highlight_turn: bool,
    all_scores: &BTreeMap<usize, [f32; 6]>,
    patch_by_sq: &[SquarePatch; 64],
) -> Option<Board> {
    let try_build = |sqs: [Option<Piece>; 64], side: Color| -> Option<Board> {
        let castling = CastlingRights {
            white_kingside: sqs[4] == Some(Piece::new(Color::White, PieceKind::King))
                && sqs[7] == Some(Piece::new(Color::White, PieceKind::Rook)),
            white_queenside: sqs[4] == Some(Piece::new(Color::White, PieceKind::King))
                && sqs[0] == Some(Piece::new(Color::White, PieceKind::Rook)),
            black_kingside: sqs[60] == Some(Piece::new(Color::Black, PieceKind::King))
                && sqs[63] == Some(Piece::new(Color::Black, PieceKind::Rook)),
            black_queenside: sqs[60] == Some(Piece::new(Color::Black, PieceKind::King))
                && sqs[56] == Some(Piece::new(Color::Black, PieceKind::Rook)),
        };
        let candidate = Board {
            squares: sqs,
            side_to_move: side,
            castling,
            en_passant: None,
            halfmove_clock: 0,
            fullmove_number: 1,
        };
        if Board::from_fen(&candidate.to_fen()).is_ok() {
            Some(candidate)
        } else {
            None
        }
    };

    if let Some(b) = try_build(squares, preferred_side) {
        return Some(b);
    }
    if !has_strong_highlight_turn {
        if let Some(b) = try_build(squares, preferred_side.opposite()) {
            return Some(b);
        }
    }

    // Repair 1 misclassified checking piece (e.g. a Pawn misread as Bishop checking the non-active King)
    // while strictly penalizing impossible extra Queens/Rooks or mutating unmistakable Knights!
    let kinds = [
        PieceKind::Pawn,
        PieceKind::Knight,
        PieceKind::Bishop,
        PieceKind::Rook,
        PieceKind::Queen,
    ];
    let std_caps = [8usize, 2, 2, 2, 1];
    let mut counts = [[0usize; 5]; 2];
    for pc in squares.iter().flatten() {
        let ci = if pc.color == Color::White { 0 } else { 1 };
        match pc.kind {
            PieceKind::Pawn => counts[ci][0] += 1,
            PieceKind::Knight => counts[ci][1] += 1,
            PieceKind::Bishop => counts[ci][2] += 1,
            PieceKind::Rook => counts[ci][3] += 1,
            PieceKind::Queen => counts[ci][4] += 1,
            PieceKind::King => {}
        }
    }

    let mut best_repair: Option<(f32, Board)> = None;
    for sq_idx in 0..64usize {
        let Some(orig_piece) = squares[sq_idx] else {
            continue;
        };
        if orig_piece.kind == PieceKind::King {
            continue;
        }
        let ci = if orig_piece.color == Color::White {
            0
        } else {
            1
        };
        let rank = sq_idx / 8;
        let sc = all_scores.get(&sq_idx).copied().unwrap_or([0.0; 6]);
        let orig_ki = match orig_piece.kind {
            PieceKind::Pawn => 0,
            PieceKind::Knight => 1,
            PieceKind::Bishop => 2,
            PieceKind::Rook => 3,
            PieceKind::Queen => 4,
            PieceKind::King => 5,
        };
        let strong_knight = patch_by_sq[sq_idx].top_skew >= 0.65;
        for (ki, &alt_kind) in kinds.iter().enumerate() {
            if alt_kind == orig_piece.kind
                || (alt_kind == PieceKind::Pawn && (rank == 0 || rank == 7))
            {
                continue;
            }
            let mut repaired = squares;
            repaired[sq_idx] = Some(Piece::new(orig_piece.color, alt_kind));
            if let Some(b) = try_build(repaired, preferred_side) {
                let mut delta = sc[ki] - sc[orig_ki];
                // Never invent a 2nd Queen / 3rd Rook / 3rd Knight lightly during check-repair!
                if counts[ci][ki] >= std_caps[ki] {
                    delta -= 1.50;
                }
                if strong_knight && alt_kind != PieceKind::Knight {
                    delta -= 1.00;
                }
                if best_repair.as_ref().map(|r| delta > r.0).unwrap_or(true) {
                    best_repair = Some((delta, b));
                }
            }
        }
    }
    if let Some((delta, b)) = best_repair {
        if delta >= -1.25 {
            return Some(b);
        }
        if let Some(flipped) = try_build(squares, preferred_side.opposite()) {
            return Some(flipped);
        }
        return Some(b);
    }

    try_build(squares, preferred_side.opposite())
}

#[inline]
fn color_dist_l1(a: [u8; 3], b: [u8; 3]) -> u32 {
    a[0].abs_diff(b[0]) as u32 + a[1].abs_diff(b[1]) as u32 + a[2].abs_diff(b[2]) as u32
}

#[inline]
fn luma(rgb: [u8; 3]) -> f32 {
    0.299 * (rgb[0] as f32) + 0.587 * (rgb[1] as f32) + 0.114 * (rgb[2] as f32)
}

fn median_rgb(samples: &[[u8; 3]]) -> [u8; 3] {
    if samples.is_empty() {
        return [128, 128, 128];
    }
    let mut rs: Vec<u8> = samples.iter().map(|c| c[0]).collect();
    let mut gs: Vec<u8> = samples.iter().map(|c| c[1]).collect();
    let mut bs: Vec<u8> = samples.iter().map(|c| c[2]).collect();
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = samples.len() / 2;
    [rs[mid], gs[mid], bs[mid]]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_cluttered_browser_screen(
        board: &Board,
        bx: u32,
        by: u32,
        sq: u32,
        highlight_sq: Option<Square>,
    ) -> CapturedFrame {
        let sw = 1920u32;
        let sh = 1080u32;
        let mut rgba = vec![48u8; (sw * sh * 4) as usize];

        let fill_rect = |rgba: &mut [u8], x0: u32, y0: u32, rw: u32, rh: u32, rgb: [u8; 3]| {
            for y in y0..(y0 + rh).min(sh) {
                for x in x0..(x0 + rw).min(sw) {
                    let idx = ((y * sw + x) as usize) * 4;
                    rgba[idx] = rgb[0];
                    rgba[idx + 1] = rgb[1];
                    rgba[idx + 2] = rgb[2];
                    rgba[idx + 3] = 255;
                }
            }
        };

        fill_rect(&mut rgba, 0, 0, sw, 40, [32, 33, 36]);
        fill_rect(&mut rgba, 0, 40, sw, 46, [53, 54, 58]);
        fill_rect(&mut rgba, 180, 48, 1200, 30, [241, 243, 244]);
        fill_rect(&mut rgba, 0, 86, 160, sh - 86, [38, 37, 34]);
        fill_rect(&mut rgba, 1180, 86, 740, sh - 86, [33, 31, 29]);

        for r in 0..8u32 {
            for c in 0..8u32 {
                let b_sq = visual_to_square(r, c, true);
                let mut bg = if (r + c) % 2 == 0 {
                    [235, 236, 208]
                } else {
                    [119, 149, 86]
                };
                if highlight_sq == Some(b_sq) {
                    bg = [246, 246, 105];
                }
                fill_rect(&mut rgba, bx + c * sq, by + r * sq, sq, sq, bg);
                if let Some(piece) = board.get(b_sq) {
                    let fill = match piece.color {
                        Color::White => [248, 248, 248],
                        Color::Black => [28, 28, 28],
                    };
                    draw_piece_shape(
                        &mut rgba,
                        sw,
                        bx + c * sq,
                        by + r * sq,
                        sq,
                        piece.kind,
                        fill,
                    );
                }
            }
        }

        CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: sw,
            height: sh,
            rgba,
        }
    }

    fn draw_piece_shape(
        rgba: &mut [u8],
        sw: u32,
        x0: u32,
        y0: u32,
        sq: u32,
        kind: PieceKind,
        rgb: [u8; 3],
    ) {
        let outline = [20u8, 20, 20];
        let paint_outlined = |rgba: &mut [u8], rx0: u32, ry0: u32, rx1: u32, ry1: u32| {
            for y in ry0..ry1 {
                for x in rx0..rx1 {
                    let is_border = x == rx0 || x + 1 == rx1 || y == ry0 || y + 1 == ry1;
                    let col = if is_border { outline } else { rgb };
                    let px = x0 + x;
                    let py = y0 + y;
                    let idx = ((py * sw + px) as usize) * 4;
                    rgba[idx] = col[0];
                    rgba[idx + 1] = col[1];
                    rgba[idx + 2] = col[2];
                }
            }
        };
        let s = sq;
        match kind {
            PieceKind::Pawn => {
                paint_outlined(rgba, s * 36 / 100, s * 34 / 100, s * 64 / 100, s * 55 / 100);
                paint_outlined(rgba, s * 28 / 100, s * 55 / 100, s * 72 / 100, s * 82 / 100);
            }
            PieceKind::Rook => {
                paint_outlined(rgba, s * 24 / 100, s * 20 / 100, s * 76 / 100, s * 84 / 100);
            }
            PieceKind::Knight => {
                paint_outlined(rgba, s * 22 / 100, s * 24 / 100, s * 68 / 100, s * 46 / 100);
                paint_outlined(rgba, s * 40 / 100, s * 46 / 100, s * 74 / 100, s * 84 / 100);
            }
            PieceKind::Bishop => {
                paint_outlined(rgba, s * 32 / 100, s * 18 / 100, s * 68 / 100, s * 84 / 100);
            }
            PieceKind::Queen => {
                paint_outlined(rgba, s * 22 / 100, s * 16 / 100, s * 78 / 100, s * 84 / 100);
            }
            PieceKind::King => {
                paint_outlined(rgba, s * 24 / 100, s * 14 / 100, s * 76 / 100, s * 84 / 100);
            }
        }
    }

    #[test]
    fn auto_detects_chesscom_board_in_noisy_1080p_browser_self_calibrates_and_tracks_moves() {
        let start = Board::starting_position();
        let screen = render_cluttered_browser_screen(&start, 283, 147, 89, None);
        let detected =
            detect_board_region(&screen).expect("should detect board inside noisy 1080p browser");
        assert!((detected.rect.x - 283).abs() <= 6);
        assert!((detected.rect.y - 147).abs() <= 6);
        assert!((detected.rect.width as i32 - 712).abs() <= 14);

        let crop1 = screen
            .crop(
                detected.rect.x as u32,
                detected.rect.y as u32,
                detected.rect.width,
                detected.rect.height,
            )
            .unwrap();
        let mut recognizer = BoardRecognizer::new();
        recognizer.set_required_stable_frames(1);
        let out1 = recognizer.recognize_board_frame(&crop1).unwrap();
        assert!(out1.auto_calibrated);
        assert_eq!(out1.fen, start.to_fen());

        // Fast 2-ply update: 1. d4 Nf6!
        let after_nf6 = start.apply_uci("d2d4").unwrap().apply_uci("g8f6").unwrap();
        let screen2 = render_cluttered_browser_screen(
            &after_nf6,
            283,
            147,
            89,
            Some(Square::from_algebraic("f6").unwrap()),
        );
        let crop2 = screen2
            .crop(
                detected.rect.x as u32,
                detected.rect.y as u32,
                detected.rect.width,
                detected.rect.height,
            )
            .unwrap();
        let out2 = recognizer.recognize_board_frame(&crop2).unwrap();
        assert_eq!(out2.fen, after_nf6.to_fen());
        assert_eq!(out2.last_move_uci.as_deref(), Some("g8f6"));
    }

    #[test]
    fn cold_midmatch_start_detects_pieces_and_turn_for_black_and_white() {
        // Mid-game position after 1. e4 e5 2. Nf3 Nc6 3. Bb5 a6 (White to move, Black just moved a7->a6)
        let mid = Board::starting_position()
            .apply_uci("e2e4")
            .unwrap()
            .apply_uci("e7e5")
            .unwrap()
            .apply_uci("g1f3")
            .unwrap()
            .apply_uci("b8c6")
            .unwrap()
            .apply_uci("f1b5")
            .unwrap()
            .apply_uci("a7a6")
            .unwrap();
        let screen = render_cluttered_browser_screen(
            &mid,
            240,
            120,
            76,
            Some(Square::from_algebraic("a6").unwrap()),
        );
        let det = detect_board_region(&screen).expect("detect midgame board");
        let crop = screen
            .crop(
                det.rect.x as u32,
                det.rect.y as u32,
                det.rect.width,
                det.rect.height,
            )
            .unwrap();

        // Brand-new recognizer with ZERO prior frames!
        let mut cold = BoardRecognizer::new();
        cold.set_required_stable_frames(1);
        cold.orientation_mode = OrientationMode::WhiteAtBottom;
        let out = cold
            .recognize_board_frame(&crop)
            .expect("cold midgame recognition");
        assert_eq!(out.board.side_to_move, Color::White);
        assert_eq!(out.board.squares, mid.squares);
    }

    fn render_board_crop_with_highlights(
        board: &Board,
        sq: u32,
        highlights: &[(Square, [u8; 3])],
    ) -> CapturedFrame {
        let size = sq * 8;
        let mut rgba = vec![255u8; (size * size * 4) as usize];
        for r in 0..8u32 {
            for c in 0..8u32 {
                let b_sq = visual_to_square(r, c, true);
                let mut bg = if (r + c) % 2 == 0 {
                    [235, 236, 208]
                } else {
                    [119, 149, 86]
                };
                if let Some((_, hcol)) = highlights.iter().find(|(s, _)| *s == b_sq) {
                    bg = *hcol;
                }
                for y in (r * sq)..((r + 1) * sq) {
                    for x in (c * sq)..((c + 1) * sq) {
                        let idx = ((y * size + x) as usize) * 4;
                        rgba[idx] = bg[0];
                        rgba[idx + 1] = bg[1];
                        rgba[idx + 2] = bg[2];
                        rgba[idx + 3] = 255;
                    }
                }
                if let Some(piece) = board.get(b_sq) {
                    let fill = match piece.color {
                        Color::White => [248, 248, 248],
                        Color::Black => [28, 28, 28],
                    };
                    draw_piece_shape(&mut rgba, size, c * sq, r * sq, sq, piece.kind, fill);
                }
            }
        }
        CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: size,
            height: size,
            rgba,
        }
    }

    #[test]
    fn self_heals_stuck_opponent_turn_and_handles_castling_and_check_highlights() {
        let yellow = [246, 246, 105];
        let red_check = [235, 80, 75];

        // 1. Stuck opponent-turn self-healing: recognizer mistakenly thinks Black to move,
        //    but Chess.com's highlight shows Black just moved a7->a6 -> MUST self-heal to White!
        let mut stale = Board::starting_position()
            .apply_uci("e2e4")
            .unwrap()
            .apply_uci("e7e5")
            .unwrap()
            .apply_uci("g1f3")
            .unwrap()
            .apply_uci("a7a6")
            .unwrap();
        assert_eq!(stale.side_to_move, Color::White);
        let mut broken = stale.clone();
        broken.side_to_move = Color::Black;

        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(1);
        rec.orientation_mode = OrientationMode::WhiteAtBottom;
        rec.set_known_board(broken);

        let crop = render_board_crop_with_highlights(
            &stale,
            80,
            &[
                (Square::from_algebraic("a7").unwrap(), yellow),
                (Square::from_algebraic("a6").unwrap(), yellow),
            ],
        );
        let healed = rec.recognize_board_frame(&crop).expect("healed frame");
        assert_eq!(
            healed.board.side_to_move,
            Color::White,
            "Must self-heal stuck Opponent Turn when highlight shows Black moved last"
        );
        assert_eq!(healed.last_move_uci.as_deref(), Some("a7a6"));

        // Verify synced flip_turn() toggles cleanly
        let flipped = rec.flip_turn().expect("flip_turn should succeed");
        assert_eq!(flipped.side_to_move, Color::Black);
        let back = rec.flip_turn().expect("flip_turn back");
        assert_eq!(back.side_to_move, Color::White);

        // 2. Castling 2-square highlight (g1 + f1 both occupied & highlighted -> Black to move, e1g1!)
        let mut b = Board::starting_position();
        for uci in ["e2e4", "e7e5", "g1f3", "b8c6", "f1c4", "g8f6", "e1g1"] {
            b = b.apply_uci(uci).unwrap();
        }
        let castle_crop = render_board_crop_with_highlights(
            &b,
            80,
            &[
                (Square::from_algebraic("e1").unwrap(), yellow),
                (Square::from_algebraic("g1").unwrap(), yellow),
                (Square::from_algebraic("f1").unwrap(), yellow),
            ],
        );
        let mut cold_castle = BoardRecognizer::new();
        cold_castle.set_required_stable_frames(1);
        cold_castle.orientation_mode = OrientationMode::WhiteAtBottom;
        let out_c = cold_castle
            .recognize_board_frame(&castle_crop)
            .expect("cold castling");
        assert_eq!(out_c.board.side_to_move, Color::Black);
        assert_eq!(out_c.last_move_uci.as_deref(), Some("e1g1"));

        // 3. Mixed highlight (yellow move d1->h5 giving check + RED check highlight on e8 King!)
        stale = Board::starting_position()
            .apply_uci("e2e4")
            .unwrap()
            .apply_uci("f7f6")
            .unwrap()
            .apply_uci("d1h5")
            .unwrap();
        let check_crop = render_board_crop_with_highlights(
            &stale,
            80,
            &[
                (Square::from_algebraic("d1").unwrap(), yellow),
                (Square::from_algebraic("h5").unwrap(), yellow),
                (Square::from_algebraic("e8").unwrap(), red_check),
            ],
        );
        let mut cold_chk = BoardRecognizer::new();
        cold_chk.set_required_stable_frames(1);
        cold_chk.orientation_mode = OrientationMode::WhiteAtBottom;
        let out_chk = cold_chk
            .recognize_board_frame(&check_crop)
            .expect("cold check");
        assert_eq!(out_chk.board.side_to_move, Color::Black);
        assert_eq!(out_chk.last_move_uci.as_deref(), Some("d1h5"));
    }

    #[test]
    fn tracks_full_8ply_sequence_and_deep_endgame_cold_start() {
        let yellow = [246, 246, 105];
        let mut b = Board::starting_position();
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(1);
        rec.orientation_mode = OrientationMode::WhiteAtBottom;

        let start_crop = render_board_crop_with_highlights(&b, 80, &[]);
        let o0 = rec.recognize_board_frame(&start_crop).unwrap();
        assert_eq!(o0.fen, b.to_fen());

        // Track 8 plies including capture and kingside castling
        let seq = [
            "e2e4", "e7e5", "g1f3", "b8c6", "f1c4", "g8f6", "e1g1", "f6e4",
        ];
        for uci in seq {
            let from = Square::from_algebraic(&uci[0..2]).unwrap();
            let to = Square::from_algebraic(&uci[2..4]).unwrap();
            b = b.apply_uci(uci).unwrap();
            let crop = render_board_crop_with_highlights(&b, 80, &[(from, yellow), (to, yellow)]);
            let out = rec
                .recognize_board_frame(&crop)
                .expect("should track every move");
            assert_eq!(out.board.squares, b.squares, "mismatch after {uci}");
            assert_eq!(
                out.board.side_to_move, b.side_to_move,
                "turn mismatch after {uci}"
            );
            assert_eq!(out.last_move_uci.as_deref(), Some(uci));
        }

        // Deep endgame cold start with ZERO home pieces remaining!
        let endgame = Board::from_fen("6k1/5p2/8/8/8/8/5P2/3R2K1 w - - 0 35").unwrap();
        let eg_crop = render_board_crop_with_highlights(
            &endgame,
            80,
            &[
                (Square::from_algebraic("g7").unwrap(), yellow),
                (Square::from_algebraic("g8").unwrap(), yellow),
            ],
        );
        let mut cold_eg = BoardRecognizer::new();
        cold_eg.set_required_stable_frames(1);
        cold_eg.orientation_mode = OrientationMode::WhiteAtBottom;
        let out_eg = cold_eg
            .recognize_board_frame(&eg_crop)
            .expect("deep endgame cold start must return a legal board");
        assert!(Board::from_fen(&out_eg.fen).is_ok());
        assert_eq!(out_eg.board.side_to_move, Color::White);

        // Legal-move circles (both translucent Chess.com gray dots AND bolder Lichess green dots)
        // on empty squares MUST NEVER be detected as pieces!
        let mut with_dots = render_board_crop_with_highlights(&b, 80, &[]);
        let sq = 80u32;
        for (r, c, dark_circle) in [
            (3u32, 0u32, false), // Chess.com rgba(0,0,0,0.14) on empty a5
            (3, 1, false),       // Chess.com dot on empty b5
            (4, 3, true),        // Bold Lichess-style dark green dot on empty d4
            (4, 5, true),        // Bold dot on empty f4
        ] {
            let cx = c * sq + sq / 2;
            let cy = r * sq + sq / 2;
            let rad = (sq * 17) / 100;
            for dy in 0..sq {
                for dx in 0..sq {
                    let px = c * sq + dx;
                    let py = r * sq + dy;
                    let ddx = px as i32 - cx as i32;
                    let ddy = py as i32 - cy as i32;
                    if ddx * ddx + ddy * ddy <= (rad * rad) as i32 {
                        let idx = ((py * with_dots.width + px) as usize) * 4;
                        if dark_circle {
                            with_dots.rgba[idx] = 20;
                            with_dots.rgba[idx + 1] = 85;
                            with_dots.rgba[idx + 2] = 30;
                        } else {
                            with_dots.rgba[idx] = ((with_dots.rgba[idx] as u32) * 86 / 100) as u8;
                            with_dots.rgba[idx + 1] =
                                ((with_dots.rgba[idx + 1] as u32) * 86 / 100) as u8;
                            with_dots.rgba[idx + 2] =
                                ((with_dots.rgba[idx + 2] as u32) * 86 / 100) as u8;
                        }
                    }
                }
            }
        }
        let out_dots = rec
            .recognize_board_frame(&with_dots)
            .expect("board with legal-move circles must recognize cleanly");
        assert_eq!(out_dots.board.squares, b.squares);
    }

    fn render_board_crop_oriented(
        board: &Board,
        sq: u32,
        white_at_bottom: bool,
        highlights: &[(Square, [u8; 3])],
    ) -> CapturedFrame {
        let size = sq * 8;
        let mut rgba = vec![255u8; (size * size * 4) as usize];
        for r in 0..8u32 {
            for c in 0..8u32 {
                let b_sq = visual_to_square(r, c, white_at_bottom);
                let mut bg = if (r + c) % 2 == 0 {
                    [235, 236, 208]
                } else {
                    [119, 149, 86]
                };
                if let Some((_, hcol)) = highlights.iter().find(|(s, _)| *s == b_sq) {
                    bg = *hcol;
                }
                for y in (r * sq)..((r + 1) * sq) {
                    for x in (c * sq)..((c + 1) * sq) {
                        let idx = ((y * size + x) as usize) * 4;
                        rgba[idx] = bg[0];
                        rgba[idx + 1] = bg[1];
                        rgba[idx + 2] = bg[2];
                        rgba[idx + 3] = 255;
                    }
                }
                if let Some(piece) = board.get(b_sq) {
                    let fill = match piece.color {
                        Color::White => [248, 248, 248],
                        Color::Black => [28, 28, 28],
                    };
                    draw_piece_shape(&mut rgba, size, c * sq, r * sq, sq, piece.kind, fill);
                }
            }
        }
        CapturedFrame {
            origin_x: 0,
            origin_y: 0,
            width: size,
            height: size,
            rgba,
        }
    }

    #[test]
    fn detects_live_board_flip_midgame_and_continues_tracking_cleanly() {
        let yellow = [246, 246, 105];
        let mut b = Board::starting_position();
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(1);
        rec.orientation_mode = OrientationMode::Auto;

        // 1. Start normal (White at bottom) and play 1. e4 e5 2. Nf3
        let f0 = render_board_crop_oriented(&b, 80, true, &[]);
        let o0 = rec.recognize_board_frame(&f0).unwrap();
        assert!(o0.white_at_bottom);
        for uci in ["e2e4", "e7e5", "g1f3"] {
            let from = Square::from_algebraic(&uci[0..2]).unwrap();
            let to = Square::from_algebraic(&uci[2..4]).unwrap();
            b = b.apply_uci(uci).unwrap();
            let f = render_board_crop_oriented(&b, 80, true, &[(from, yellow), (to, yellow)]);
            let o = rec.recognize_board_frame(&f).unwrap();
            assert!(o.white_at_bottom);
            assert_eq!(o.board.squares, b.squares);
        }

        // 2. User clicks "Flip Board" on Chess.com mid-game (Black now at bottom!)
        let f_flipped = render_board_crop_oriented(
            &b,
            80,
            false,
            &[
                (Square::from_algebraic("g1").unwrap(), yellow),
                (Square::from_algebraic("f3").unwrap(), yellow),
            ],
        );
        let o_flip = rec
            .recognize_board_frame(&f_flipped)
            .expect("live mid-game flip should succeed immediately");
        assert!(
            !o_flip.white_at_bottom,
            "must detect board flipped to Black at bottom"
        );
        assert_eq!(o_flip.board.squares, b.squares);
        assert_eq!(o_flip.board.side_to_move, Color::Black);

        // 3. Continue playing while flipped (2...Nc6)
        b = b.apply_uci("b8c6").unwrap();
        let f_after_nc6 = render_board_crop_oriented(
            &b,
            80,
            false,
            &[
                (Square::from_algebraic("b8").unwrap(), yellow),
                (Square::from_algebraic("c6").unwrap(), yellow),
            ],
        );
        let o_nc6 = rec.recognize_board_frame(&f_after_nc6).unwrap();
        assert!(!o_nc6.white_at_bottom);
        assert_eq!(o_nc6.board.squares, b.squares);
        assert_eq!(o_nc6.last_move_uci.as_deref(), Some("b8c6"));

        // 4. Simultaneous Flip Board back to White-at-bottom + White plays 3. Bb5 in ONE frame!
        b = b.apply_uci("f1b5").unwrap();
        let f_flip_and_move = render_board_crop_oriented(
            &b,
            80,
            true,
            &[
                (Square::from_algebraic("f1").unwrap(), yellow),
                (Square::from_algebraic("b5").unwrap(), yellow),
            ],
        );
        let o_both = rec
            .recognize_board_frame(&f_flip_and_move)
            .expect("simultaneous flip + move should succeed");
        assert!(o_both.white_at_bottom, "must flip back to White at bottom");
        assert_eq!(o_both.board.squares, b.squares);
        assert_eq!(o_both.last_move_uci.as_deref(), Some("f1b5"));

        // 5. Cold mid-match start on a flipped board in Auto mode (no orientation hint!)
        let mut cold_flipped = BoardRecognizer::new();
        cold_flipped.set_required_stable_frames(1);
        cold_flipped.orientation_mode = OrientationMode::Auto;
        let f_cold_blk = render_board_crop_oriented(
            &b,
            80,
            false,
            &[
                (Square::from_algebraic("f1").unwrap(), yellow),
                (Square::from_algebraic("b5").unwrap(), yellow),
            ],
        );
        let o_cold_blk = cold_flipped
            .recognize_board_frame(&f_cold_blk)
            .expect("cold flipped auto-orientation");
        assert!(!o_cold_blk.white_at_bottom);
        assert_eq!(o_cold_blk.board.squares, b.squares);
        assert_eq!(o_cold_blk.board.side_to_move, Color::Black);
    }

    #[test]
    fn ignores_inside_square_coordinate_digits_on_edge_pawns() {
        // Simulates Chess.com inside-square rank digits ("7", "3") in top-left of col 0 and
        // file letters ("h".."a") in bottom-right of row 7 on a Black-at-bottom board.
        let b =
            Board::from_fen("2kr1b1r/ppp3pp/8/3qppN1/3n4/3P3P/PPP2PP1/R1BQK2R b KQ - 0 1").unwrap();
        let yellow = [246, 246, 105];
        let mut frame = render_board_crop_oriented(
            &b,
            80,
            false,
            &[
                (Square::from_algebraic("e4").unwrap(), yellow),
                (Square::from_algebraic("g5").unwrap(), yellow),
            ],
        );
        // Paint crisp dark green coordinate glyphs into top-left of every col-0 square (at 10..18% inside)
        // and bottom-right of every row-7 square (at 84..94% inside), matching Chess.com's exact placement.
        let size = frame.width;
        let sq = 80u32;
        for r in 0..8u32 {
            let x0 = 0;
            let y0 = r * sq;
            for py in (y0 + 10)..(y0 + 18) {
                for px in (x0 + 10)..(x0 + 15) {
                    let idx = ((py * size + px) as usize) * 4;
                    frame.rgba[idx] = 115;
                    frame.rgba[idx + 1] = 149;
                    frame.rgba[idx + 2] = 82;
                }
            }
        }
        for c in 0..8u32 {
            let x0 = c * sq;
            let y0 = 7 * sq;
            for py in (y0 + 68)..(y0 + 76) {
                for px in (x0 + 68)..(x0 + 76) {
                    let idx = ((py * size + px) as usize) * 4;
                    frame.rgba[idx] = 115;
                    frame.rgba[idx + 1] = 149;
                    frame.rgba[idx + 2] = 82;
                }
            }
        }

        // Verify h7 pawn patch keeps high symmetry (>0.85) and cold solver classifies h7 as Black Pawn (NOT Knight!)
        let h7_patch = extract_square_patch(&frame, 0, 0, size, 6, 0);
        assert!(
            h7_patch.symmetry >= 0.85,
            "h7 pawn symmetry should stay high despite col-0 coordinate digit; got {}",
            h7_patch.symmetry
        );

        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(1);
        rec.orientation_mode = OrientationMode::Auto;
        let out = rec
            .recognize_board_frame(&frame)
            .expect("cold solve with inside-square coordinates");
        assert!(!out.white_at_bottom);
        assert_eq!(
            out.board.get(Square::from_algebraic("h7").unwrap()),
            Some(Piece::new(Color::Black, PieceKind::Pawn)),
            "h7 must be recognized as Black Pawn, never Knight!"
        );
    }

    #[test]
    fn enemy_move_with_red_check_clicked_own_piece_or_cursor_occlusion_never_sticks_turn() {
        let mut rec = BoardRecognizer::new();
        // Default 2-frame debounce: exact 1-ply enemy moves must STILL register on Frame 1!
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;

        // Start game & calibrate on starting board
        let start = Board::starting_position();
        let f0 = render_board_crop_oriented(&start, 80, true, &[]);
        rec.recognize_board_frame(&f0).expect("start lock");

        let yellow = [246, 246, 105];
        let red_check = [235, 64, 52];

        // 1. White plays 1. f3 (Frame 1 immediate!) -> now Black (opponent) turn
        let b1 = start
            .apply_move(ChessMove::from_uci("f2f3").unwrap())
            .unwrap();
        let f1 = render_board_crop_oriented(
            &b1,
            80,
            true,
            &[
                (Square::from_algebraic("f2").unwrap(), yellow),
                (Square::from_algebraic("f3").unwrap(), yellow),
            ],
        );
        let o1 = rec.recognize_board_frame(&f1).expect("1. f3 frame-1");
        assert_eq!(o1.board.side_to_move, Color::Black);

        // 2. Enemy (Black) plays 1... e5 while user's mouse cursor occludes an unrelated square (a2)!
        //    Verify cursor-occlusion tolerant matcher STILL catches e7e5 and switches to White's turn!
        let b2 = b1.apply_move(ChessMove::from_uci("e7e5").unwrap()).unwrap();
        let mut f2 = render_board_crop_oriented(
            &b2,
            80,
            true,
            &[
                (Square::from_algebraic("e7").unwrap(), yellow),
                (Square::from_algebraic("e5").unwrap(), yellow),
            ],
        );
        // Erase white pawn on a2 (row 6, col 0) to simulate cursor/tooltip occlusion
        let sq = 80u32;
        for py in (6 * sq)..(7 * sq) {
            for px in 0..sq {
                let idx = ((py * f2.width + px) as usize) * 4;
                f2.rgba[idx] = 238;
                f2.rgba[idx + 1] = 238;
                f2.rgba[idx + 2] = 210;
            }
        }
        // Frame 1 & Frame 2 (tolerant match runs after normal 2-frame debounce)
        let _ = rec.recognize_board_frame(&f2);
        let o2 = rec
            .recognize_board_frame(&f2)
            .expect("enemy 1...e5 detected even with a2 occluded");
        assert_eq!(o2.board.side_to_move, Color::White);
        assert_eq!(o2.last_move_uci.as_deref(), Some("e7e5"));

        // 3. User clicks their OWN White pawn on g2 (single yellow highlight, NO empty from-square!)
        //    Must NEVER flip turn back to Black!
        let f2_clicked = render_board_crop_oriented(
            &b2,
            80,
            true,
            &[(Square::from_algebraic("g2").unwrap(), yellow)],
        );
        let o2c = rec
            .recognize_board_frame(&f2_clicked)
            .expect("clicked own piece");
        assert_eq!(
            o2c.board.side_to_move,
            Color::White,
            "Clicking own White piece must NEVER flip turn back to Opponent Turn!"
        );

        // 4. White plays 2. g4, then Black plays 2... Qh4# / check with BRIGHT RED highlight under White King e1
        //    AND user clicks White piece a2 -> must IMMEDIATELY detect d8h4 and set side_to_move == White!
        let b3 = b2.apply_move(ChessMove::from_uci("g2g4").unwrap()).unwrap();
        let f3 = render_board_crop_oriented(&b3, 80, true, &[]);
        let o3 = rec.recognize_board_frame(&f3).expect("2. g4 frame-1");
        assert_eq!(o3.board.side_to_move, Color::Black);

        let b4 = b3.apply_move(ChessMove::from_uci("d8h4").unwrap()).unwrap();
        // Paint ONLY red check highlight under White king + user clicking own White rook a1!
        let f4 = render_board_crop_oriented(
            &b4,
            80,
            true,
            &[
                (Square::from_algebraic("e1").unwrap(), red_check),
                (Square::from_algebraic("a1").unwrap(), yellow),
            ],
        );
        let o4 = rec.recognize_board_frame(&f4).expect(
            "enemy 2...Qh4+ detected immediately on Frame 1 despite red check + clicked own piece",
        );
        assert_eq!(o4.board.side_to_move, Color::White);
        assert_eq!(o4.last_move_uci.as_deref(), Some("d8h4"));
    }

    #[test]
    fn mid_drag_lifted_piece_never_triggers_cold_resolve_or_loses_game() {
        let yellow = [246, 246, 105];
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;

        let mut b = Board::starting_position();
        rec.recognize_board_frame(&render_board_crop_oriented(&b, 80, true, &[]))
            .expect("start lock");
        for uci in ["e2e4", "e7e5", "g1f3", "b8c6"] {
            b = b.apply_uci(uci).unwrap();
            let from = Square::from_algebraic(&uci[0..2]).unwrap();
            let to = Square::from_algebraic(&uci[2..4]).unwrap();
            let out = rec
                .recognize_board_frame(&render_board_crop_oriented(
                    &b,
                    80,
                    true,
                    &[(from, yellow), (to, yellow)],
                ))
                .expect("track opening move");
            assert_eq!(out.board.squares, b.squares);
        }

        // Simulate human picking up White Knight on f3 and holding it mid-drag for 6 frames (~2.0s)!
        let mut lifted = b.clone();
        lifted.squares[Square::from_algebraic("f3").unwrap().0 as usize] = None;
        let drag_frame = render_board_crop_oriented(&lifted, 80, true, &[]);
        for frame_i in 0..6 {
            assert!(
                rec.recognize_board_frame(&drag_frame).is_none(),
                "mid-drag frame {frame_i} must NOT trigger cold re-solve!"
            );
        }

        // Now user drops the Knight on e5 (capture Nxe5): MUST track immediately on Frame 1!
        let after_drop = b.apply_uci("f3e5").unwrap();
        let drop_frame = render_board_crop_oriented(
            &after_drop,
            80,
            true,
            &[
                (Square::from_algebraic("f3").unwrap(), yellow),
                (Square::from_algebraic("e5").unwrap(), yellow),
            ],
        );
        let out_drop = rec
            .recognize_board_frame(&drop_frame)
            .expect("dropping dragged Knight on e5 must register immediately on Frame 1");
        assert_eq!(out_drop.board.squares, after_drop.squares);
        assert_eq!(out_drop.board.side_to_move, Color::Black);
        assert_eq!(out_drop.last_move_uci.as_deref(), Some("f3e5"));
    }

    #[test]
    fn continuity_anchor_preserves_stationary_pieces_and_moved_knight_across_3ply_jump() {
        let yellow = [246, 246, 105];
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;

        let mut b = Board::starting_position();
        rec.recognize_board_frame(&render_board_crop_oriented(&b, 80, true, &[]))
            .expect("start lock");
        for uci in ["e2e4", "e7e5", "g1f3", "b8c6", "f1c4", "g8f6"] {
            b = b.apply_uci(uci).unwrap();
            let out = rec
                .recognize_board_frame(&render_board_crop_oriented(&b, 80, true, &[]))
                .expect("track opening");
            assert_eq!(out.board.squares, b.squares);
        }

        // Jump 3 full plies at once (d2d3, f8c5, b1c3) — bypasses 1-ply & 2-ply legal matchers!
        let jumped = b
            .apply_uci("d2d3")
            .unwrap()
            .apply_uci("f8c5")
            .unwrap()
            .apply_uci("b1c3")
            .unwrap();
        let f_jump = render_board_crop_oriented(
            &jumped,
            80,
            true,
            &[
                (Square::from_algebraic("b1").unwrap(), yellow),
                (Square::from_algebraic("c3").unwrap(), yellow),
            ],
        );
        // Frames 1..3 wait out transient shield; Frame 4 recovers cleanly via Continuity Anchor!
        assert!(rec.recognize_board_frame(&f_jump).is_none());
        assert!(rec.recognize_board_frame(&f_jump).is_none());
        assert!(rec.recognize_board_frame(&f_jump).is_none());
        let recovered = rec
            .recognize_board_frame(&f_jump)
            .expect("Frame 4 should recover 3-ply jump cleanly");
        assert_eq!(
            recovered.board.squares, jumped.squares,
            "Continuity Anchor must preserve ALL stationary pieces & moved Knight/Bishop exactly!"
        );
        assert_eq!(recovered.board.side_to_move, Color::Black);
    }

    #[test]
    fn rejects_poisoned_saved_templates_from_mismatched_piece_set() {
        let mid = Board::starting_position()
            .apply_uci("e2e4")
            .unwrap()
            .apply_uci("e7e5")
            .unwrap()
            .apply_uci("g1f3")
            .unwrap()
            .apply_uci("b8c6")
            .unwrap()
            .apply_uci("f1b5")
            .unwrap()
            .apply_uci("a7a6")
            .unwrap();
        let crop = render_board_crop_oriented(
            &mid,
            80,
            true,
            &[
                (Square::from_algebraic("a7").unwrap(), [246, 246, 105]),
                (Square::from_algebraic("a6").unwrap(), [246, 246, 105]),
            ],
        );

        // Build deliberately poisoned saved templates with IDENTICAL green/beige board colors
        // but incompatible tiny corner-bar masks (simulating a stale profile from another theme!)
        let mut poisoned_map = BTreeMap::new();
        for ch in ['P', 'N', 'B', 'R', 'Q', 'K', 'p', 'n', 'b', 'r', 'q', 'k'] {
            let mut m = vec![0.0f32; 256];
            for cell in m.iter_mut().take(16) {
                *cell = 1.0;
            }
            poisoned_map.insert(
                ch,
                PieceTemplate {
                    fen_char: ch,
                    mask: m.clone(),
                    edge: m.clone(),
                    luma: m,
                    fill_ratio: 16.0 / 256.0,
                },
            );
        }
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(1);
        rec.orientation_mode = OrientationMode::WhiteAtBottom;
        rec.templates = Some(VisionTemplateSet {
            theme_label: "Poisoned Stale Theme".into(),
            light_square_rgb: [235, 236, 208],
            dark_square_rgb: [119, 149, 86],
            templates: poisoned_map,
        });

        let out = rec
            .recognize_board_frame(&crop)
            .expect("must reject poisoned saved templates and still solve accurately");
        assert_eq!(out.board.squares, mid.squares);
    }

    #[test]
    fn is_still_chessboard_rejects_one_rank_scrolled_or_shifted_board() {
        let start = Board::starting_position();
        let screen = render_cluttered_browser_screen(&start, 280, 160, 80, None);
        let exact = screen.crop(280, 160, 640, 640).unwrap();
        assert!(
            is_still_chessboard(&exact),
            "exact aligned 8x8 board must pass is_still_chessboard"
        );

        // Scrolled vertically by 1 full square (rows 1..7 still have 56/64 valid chessboard squares,
        // while row 0 is now dark browser chrome!) -> MUST return false!
        let scrolled_up = screen.crop(280, 80, 640, 640).unwrap();
        assert!(
            !is_still_chessboard(&scrolled_up),
            "1-rank vertically scrolled board must fail border check and trigger re-lock!"
        );

        // Shifted horizontally by 1 full square -> MUST return false!
        let shifted_left = screen.crop(200, 160, 640, 640).unwrap();
        assert!(
            !is_still_chessboard(&shifted_left),
            "1-file horizontally shifted board must fail border check and trigger re-lock!"
        );
    }

    #[test]
    fn high_brightness_pure_white_board_light_gray_black_pieces_and_thin_outlines() {
        // Simulates Chess.com's high-brightness Light/Modern theme (pure white [255,255,255] light
        // squares, bright pastel green [190,243,137] dark squares, light-gray [152,152,152] Black
        // pieces, and pure-white [255,255,255] White pieces with thin [120,120,120] outlines whose
        // bottom base extends to 98% of square height — just past the 14% ROI margin!).
        let render_light_theme = |board: &Board,
                                  sq: u32,
                                  white_at_bottom: bool,
                                  highlights: &[(Square, [u8; 3])],
                                  dot_squares: &[Square]|
         -> CapturedFrame {
            let size = sq * 8;
            let mut rgba = vec![255u8; (size * size * 4) as usize];
            for r in 0..8u32 {
                for c in 0..8u32 {
                    let b_sq = visual_to_square(r, c, white_at_bottom);
                    let mut bg = if (r + c) % 2 == 0 {
                        [255u8, 255, 255]
                    } else {
                        [190u8, 243, 137]
                    };
                    if let Some((_, hcol)) = highlights.iter().find(|(s, _)| *s == b_sq) {
                        bg = *hcol;
                    }
                    let x0 = c * sq;
                    let y0 = r * sq;
                    for dy in 0..sq {
                        for dx in 0..sq {
                            let idx = (((y0 + dy) * size + (x0 + dx)) as usize) * 4;
                            rgba[idx] = bg[0];
                            rgba[idx + 1] = bg[1];
                            rgba[idx + 2] = bg[2];
                            rgba[idx + 3] = 255;
                        }
                    }
                    if dot_squares.contains(&b_sq) {
                        let cx = sq / 2;
                        let cy = sq / 2;
                        let rad = (sq * 17) / 100;
                        for dy in 0..sq {
                            for dx in 0..sq {
                                let ddx = dx as i32 - cx as i32;
                                let ddy = dy as i32 - cy as i32;
                                if ddx * ddx + ddy * ddy <= (rad * rad) as i32 {
                                    let idx = (((y0 + dy) * size + (x0 + dx)) as usize) * 4;
                                    rgba[idx] = ((rgba[idx] as u32) * 86 / 100) as u8;
                                    rgba[idx + 1] = ((rgba[idx + 1] as u32) * 86 / 100) as u8;
                                    rgba[idx + 2] = ((rgba[idx + 2] as u32) * 86 / 100) as u8;
                                }
                            }
                        }
                    }
                    if let Some(piece) = board.get(b_sq) {
                        let fill = match piece.color {
                            Color::White => [255u8, 255, 255],
                            Color::Black => [152u8, 152, 152],
                        };
                        let outline = match piece.color {
                            Color::White => [120u8, 120, 120],
                            Color::Black => [68u8, 68, 68],
                        };
                        let paint_box =
                            |rgba: &mut [u8], rx0: u32, ry0: u32, rx1: u32, ry1: u32| {
                                for y in ry0..ry1.min(sq) {
                                    for x in rx0..rx1.min(sq) {
                                        let is_border = x <= rx0 + 1
                                            || x + 2 >= rx1
                                            || y <= ry0 + 1
                                            || y + 2 >= ry1;
                                        let col = if is_border { outline } else { fill };
                                        let idx = (((y0 + y) * size + (x0 + x)) as usize) * 4;
                                        rgba[idx] = col[0];
                                        rgba[idx + 1] = col[1];
                                        rgba[idx + 2] = col[2];
                                    }
                                }
                            };
                        match piece.kind {
                            // Pawn base extends to 98% of square height (past 14% ROI bottom!)
                            PieceKind::Pawn => {
                                paint_box(
                                    &mut rgba,
                                    sq * 36 / 100,
                                    sq * 34 / 100,
                                    sq * 64 / 100,
                                    sq * 55 / 100,
                                );
                                paint_box(
                                    &mut rgba,
                                    sq * 26 / 100,
                                    sq * 54 / 100,
                                    sq * 74 / 100,
                                    sq * 98 / 100,
                                );
                            }
                            PieceKind::Rook => {
                                paint_box(
                                    &mut rgba,
                                    sq * 24 / 100,
                                    sq * 20 / 100,
                                    sq * 76 / 100,
                                    sq * 96 / 100,
                                );
                            }
                            PieceKind::Knight => {
                                paint_box(
                                    &mut rgba,
                                    sq * 22 / 100,
                                    sq * 24 / 100,
                                    sq * 68 / 100,
                                    sq * 46 / 100,
                                );
                                paint_box(
                                    &mut rgba,
                                    sq * 40 / 100,
                                    sq * 45 / 100,
                                    sq * 74 / 100,
                                    sq * 96 / 100,
                                );
                            }
                            PieceKind::Bishop => {
                                paint_box(
                                    &mut rgba,
                                    sq * 32 / 100,
                                    sq * 18 / 100,
                                    sq * 68 / 100,
                                    sq * 96 / 100,
                                );
                            }
                            PieceKind::Queen => {
                                paint_box(
                                    &mut rgba,
                                    sq * 22 / 100,
                                    sq * 16 / 100,
                                    sq * 78 / 100,
                                    sq * 96 / 100,
                                );
                            }
                            PieceKind::King => {
                                paint_box(
                                    &mut rgba,
                                    sq * 24 / 100,
                                    sq * 14 / 100,
                                    sq * 76 / 100,
                                    sq * 96 / 100,
                                );
                            }
                        }
                    }
                }
            }
            CapturedFrame {
                origin_x: 0,
                origin_y: 0,
                width: size,
                height: size,
                rgba,
            }
        };

        let yellow = [255u8, 255, 110];
        let mid = Board::from_fen("rnbqkbnr/ppp2ppp/8/3pp3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq - 0 1")
            .unwrap();
        let dot_sqs = [
            Square::from_algebraic("d3").unwrap(),
            Square::from_algebraic("f3").unwrap(),
            Square::from_algebraic("e3").unwrap(),
            Square::from_algebraic("c4").unwrap(),
            Square::from_algebraic("b5").unwrap(),
            Square::from_algebraic("a6").unwrap(),
        ];

        // 1. Cold hot-start at 128px/sq (1024x1024) WITH legal-move circles on Pure-White & Green squares!
        let f_hot = render_light_theme(
            &mid,
            128,
            true,
            &[
                (Square::from_algebraic("e7").unwrap(), yellow),
                (Square::from_algebraic("e5").unwrap(), yellow),
            ],
            &dot_sqs,
        );
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;
        let out = rec
            .recognize_board_frame(&f_hot)
            .expect("must hot-start immediately on Pure-White/Light-Gray theme!");
        assert!(out.white_at_bottom);
        assert_eq!(out.board.squares, mid.squares);
        assert_eq!(out.board.side_to_move, Color::White);
        assert_eq!(out.last_move_uci.as_deref(), Some("e7e5"));

        // 2. Continue hot with legal moves (exd5, Qxd5, Nc3)!
        let mut cur = mid;
        for uci in ["e4d5", "d8d5", "b1c3"] {
            cur = cur.apply_uci(uci).unwrap();
            let from = Square::from_algebraic(&uci[0..2]).unwrap();
            let to = Square::from_algebraic(&uci[2..4]).unwrap();
            let nf = render_light_theme(&cur, 128, true, &[(from, yellow), (to, yellow)], &[]);
            let step = rec
                .recognize_board_frame(&nf)
                .unwrap_or_else(|| panic!("hot continuation {uci} must succeed on Frame 1"));
            assert_eq!(step.board.squares, cur.squares);
            assert_eq!(step.last_move_uci.as_deref(), Some(uci));
        }

        // 3. Cold hot-start directly on flipped board (Black at bottom, Auto orientation)!
        let f_blk = render_light_theme(
            &cur,
            128,
            false,
            &[
                (Square::from_algebraic("b1").unwrap(), yellow),
                (Square::from_algebraic("c3").unwrap(), yellow),
            ],
            &[],
        );
        let mut rec_blk = BoardRecognizer::new();
        rec_blk.set_required_stable_frames(2);
        rec_blk.orientation_mode = OrientationMode::Auto;
        let out_blk = rec_blk
            .recognize_board_frame(&f_blk)
            .expect("cold hot-start on flipped Pure-White/Light-Gray board");
        assert!(!out_blk.white_at_bottom);
        assert_eq!(out_blk.board.squares, cur.squares);
        assert_eq!(out_blk.board.side_to_move, Color::Black);
    }

    #[test]
    fn new_game_after_endgame_never_leaks_castled_king_continuity_into_next_game() {
        // Exact production scenario from cheesly-debug.log:
        // Game 1 ends (White at bottom, 15 pieces, White King castled on g1!):
        //   4k2Q/pp2n2p/4p3/q7/2P2B2/7P/P4PP1/3R2K1 b - - 0 27
        // Game 2 starts immediately (Black at bottom, 32 pieces, 1. d4) WITHOUT pressing STOP/START!
        // Prior bug: Game 1's 15 pieces overlapped 9/15 = 60% with Game 2's 32 pieces, falsely triggering
        // `has_prev_continuity` and anchoring Game 1's White King on g1 onto Game 2's White Knight (`RNBQQBKR`)!
        let yellow = [246, 246, 105];
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;

        let game1_end =
            Board::from_fen("4k2Q/pp2n2p/4p3/q7/2P2B2/7P/P4PP1/3R2K1 b - - 0 27").unwrap();
        let f_g1 = render_board_crop_oriented(
            &game1_end,
            80,
            true,
            &[
                (Square::from_algebraic("g7").unwrap(), yellow),
                (Square::from_algebraic("h8").unwrap(), yellow),
            ],
        );
        let o1 = rec
            .recognize_board_frame(&f_g1)
            .expect("Game 1 endgame should lock");
        assert_eq!(
            o1.board.get(Square::from_algebraic("g1").unwrap()),
            Some(Piece::new(Color::White, PieceKind::King))
        );

        // Now Game 2 starts as Black at bottom with 1. d4 (32 pieces > 15 pieces!)
        let game2_m1 = Board::starting_position().apply_uci("d2d4").unwrap();
        let f_g2 = render_board_crop_oriented(
            &game2_m1,
            80,
            false,
            &[
                (Square::from_algebraic("d2").unwrap(), yellow),
                (Square::from_algebraic("d4").unwrap(), yellow),
            ],
        );
        // Debounces 6 frames because piece count increased, then solves fresh with ZERO stale continuity!
        let mut o2 = None;
        for _ in 0..6 {
            o2 = rec.recognize_board_frame(&f_g2);
        }
        let o2 = o2.expect("Game 2 Move 1 must recognize after 6-frame new-game debounce");
        assert!(!o2.white_at_bottom, "Game 2 must flip to Black at bottom");
        assert_eq!(
            o2.board.squares,
            game2_m1.squares,
            "Game 2 Move 1 MUST be exact RNBQKBNR (never poisoned RNBQQBKR from Game 1's Kg1!)\n  got: {}",
            o2.fen
        );
        assert_eq!(o2.board.side_to_move, Color::Black);
        assert_eq!(o2.last_move_uci.as_deref(), Some("d2d4"));
    }

    #[test]
    fn clicking_own_piece_with_last_move_highlight_never_flips_turn_and_drag_hover_debounces() {
        let yellow = [246, 246, 105];
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;

        // Start game & play 1. d4 e6
        let start = Board::starting_position();
        rec.recognize_board_frame(&render_board_crop_oriented(&start, 80, false, &[]))
            .expect("start lock");
        let b1 = start.apply_uci("d2d4").unwrap();
        rec.recognize_board_frame(&render_board_crop_oriented(
            &b1,
            80,
            false,
            &[
                (Square::from_algebraic("d2").unwrap(), yellow),
                (Square::from_algebraic("d4").unwrap(), yellow),
            ],
        ))
        .expect("1. d4");
        let b2 = b1.apply_uci("e7e6").unwrap();
        let o2 = rec
            .recognize_board_frame(&render_board_crop_oriented(
                &b2,
                80,
                false,
                &[
                    (Square::from_algebraic("e7").unwrap(), yellow),
                    (Square::from_algebraic("e6").unwrap(), yellow),
                ],
            ))
            .expect("1... e6");
        assert_eq!(o2.board.side_to_move, Color::White);

        // 1. Mid-drag hover test: White drags Bishop c1->f4, pausing 1 frame over intermediate legal
        //    square `e3` while Black's previous move (`e7e6`) is STILL highlighted yellow!
        //    Frame 1 hover MUST NOT register a phantom `Be3` move!
        let hover_e3 = b2.apply_uci("c1e3").unwrap();
        let f_hover = render_board_crop_oriented(
            &hover_e3,
            80,
            false,
            &[
                (Square::from_algebraic("e7").unwrap(), yellow),
                (Square::from_algebraic("e6").unwrap(), yellow),
            ],
        );
        assert!(
            rec.recognize_board_frame(&f_hover).is_none(),
            "1-frame mid-drag hover over e3 while e7e6 is still highlighted must NOT emit phantom Be3!"
        );

        // Now White drops Bishop on f4 -> Chess.com highlights c1f4 -> registers IMMEDIATELY on Frame 1!
        let b3 = b2.apply_uci("c1f4").unwrap();
        let o3 = rec
            .recognize_board_frame(&render_board_crop_oriented(
                &b3,
                80,
                false,
                &[
                    (Square::from_algebraic("c1").unwrap(), yellow),
                    (Square::from_algebraic("f4").unwrap(), yellow),
                ],
            ))
            .expect("2. Bf4 must register immediately on Frame 1");
        assert_eq!(o3.board.squares, b3.squares);
        assert_eq!(o3.board.side_to_move, Color::Black);
        assert_eq!(o3.last_move_uci.as_deref(), Some("c1f4"));

        // 2. Clicking own piece while last move is still highlighted (3 yellow squares: c1 empty + f4 White + a8/b8 Black!)
        //    Must NEVER flip turn from Black back to White!
        let f_click_own = render_board_crop_oriented(
            &b3,
            80,
            false,
            &[
                (Square::from_algebraic("c1").unwrap(), yellow),
                (Square::from_algebraic("f4").unwrap(), yellow),
                (Square::from_algebraic("a8").unwrap(), yellow),
            ],
        );
        let o3_click = rec
            .recognize_board_frame(&f_click_own)
            .expect("board with clicked own piece should still emit cleanly");
        assert_eq!(
            o3_click.board.side_to_move,
            Color::Black,
            "Clicking own Black piece while White's last move is highlighted must NEVER flip turn to White!"
        );
    }

    #[test]
    fn slow_castling_drag_over_f1_never_swaps_king_and_rook() {
        // Exact production scenario from cheesly-debug.log (16:11:01 -> 16:11:02):
        // White has `2RQK2R` and drags White King `e1 -> g1` to castle O-O, hovering over `f1` for
        // 3 frames (~1.0s) while Black's previous move (`d5b7`) is still highlighted yellow!
        // Prior bug: Frame 1 hover logged `Kf1` (`2RQ1K1R`), then landing O-O logged `Rg1` (`2RQ1KR1`),
        // permanently swapping White's King and Rook (`5KR1`) so the engine later suggested `Rg6 (g1->g6)`!
        let yellow = [246, 246, 105];
        let mut rec = BoardRecognizer::new();
        rec.set_required_stable_frames(2);
        rec.orientation_mode = OrientationMode::Auto;

        let pre_castle =
            Board::from_fen("rn3rk1/pbp2pp1/1p2pq1p/8/1b1PP3/2NB1N2/PP3PPP/2RQK2R w K - 1 13")
                .unwrap();
        rec.set_known_board(pre_castle.clone());
        let f_pre = render_board_crop_oriented(
            &pre_castle,
            80,
            true,
            &[
                (Square::from_algebraic("d5").unwrap(), yellow),
                (Square::from_algebraic("b7").unwrap(), yellow),
            ],
        );
        let o_pre = rec
            .recognize_board_frame(&f_pre)
            .expect("pre-castle position should lock");
        assert_eq!(o_pre.board.squares, pre_castle.squares);

        // User drags White King across `f1` for 3 consecutive frames while `d5b7` is STILL highlighted!
        let hover_f1 = pre_castle.apply_uci("e1f1").unwrap();
        let f_hover = render_board_crop_oriented(
            &hover_f1,
            80,
            true,
            &[
                (Square::from_algebraic("d5").unwrap(), yellow),
                (Square::from_algebraic("b7").unwrap(), yellow),
                (Square::from_algebraic("e1").unwrap(), yellow),
            ],
        );
        for frame_i in 0..3 {
            assert!(
                rec.recognize_board_frame(&f_hover).is_none(),
                "slow castling drag frame {frame_i} hovering over f1 must NOT commit phantom Kf1!"
            );
        }

        // Now user drops King on g1 -> Chess.com completes O-O and highlights e1 + g1!
        let post_castle = pre_castle.apply_uci("e1g1").unwrap();
        let f_post = render_board_crop_oriented(
            &post_castle,
            80,
            true,
            &[
                (Square::from_algebraic("e1").unwrap(), yellow),
                (Square::from_algebraic("g1").unwrap(), yellow),
            ],
        );
        let o_post = rec
            .recognize_board_frame(&f_post)
            .expect("dropping O-O must register IMMEDIATELY on Frame 1!");
        assert_eq!(
            o_post.board.get(Square::from_algebraic("f1").unwrap()),
            Some(Piece::new(Color::White, PieceKind::Rook)),
            "f1 MUST be White Rook (not swapped King!)"
        );
        assert_eq!(
            o_post.board.get(Square::from_algebraic("g1").unwrap()),
            Some(Piece::new(Color::White, PieceKind::King)),
            "g1 MUST be White King (not swapped Rook!)"
        );
        assert_eq!(o_post.last_move_uci.as_deref(), Some("e1g1"));
        assert_eq!(o_post.board.side_to_move, Color::Black);
    }
}
