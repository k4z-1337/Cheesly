use crate::CaptureRect;
use std::f32::consts::{PI, TAU};

/// Visual lifecycle phase of the live move arrow drawn over the chessboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowPhase {
    /// Engine is actively deepening (`Thinking dX...`):
    /// Electric sky-blue/cyan arrow with flowing energy wave pulses and a rotating
    /// 4-arc orbital beacon ring on the source square.
    Thinking,
    /// Engine settled on this best move (`Final dX`):
    /// Luminous emerald-to-mint gradient arrow with specular inner core highlight,
    /// crisp corner-bracket square reticles, lock-in flash sweep, expanding destination
    /// shockwave ripple ring, and calm breathing aura.
    Finalized,
    /// Forced checkmate (`+M1`, `+M2`, ...):
    /// Radiant solar-gold gradient arrow with golden bloom, rapid shimmer sweep,
    /// and double concentric target lock rings on the mating square.
    Checkmate,
    /// Strong #2 alternate candidate move:
    /// Sleek royal-blue gradient arrow, slightly slimmer & softly translucent so it stays
    /// cleanly distinct from the primary green/gold arrow without visual clutter.
    Alternate2,
    /// Playable #3 alternate candidate move:
    /// Subtle lavender-purple gradient arrow, slimmer & lighter beneath #1 and #2.
    Alternate3,
}

/// Visual description of a recommended chess move arrow drawn directly over the live browser board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayArrow {
    /// Physical screen coordinates of the detected 8x8 chessboard.
    pub board_rect: CaptureRect,
    /// Visual 0..7 column (left-to-right) and 0..7 row (top-to-bottom) of the source square.
    pub from_col: u8,
    pub from_row: u8,
    /// Visual 0..7 column (left-to-right) and 0..7 row (top-to-bottom) of the destination square.
    pub to_col: u8,
    pub to_row: u8,
    /// Base tint RGBA color (used for custom tint fallback; phase palettes drive primary styling).
    pub color_rgba: [u8; 4],
    /// Current animation phase (Thinking / Finalized / Checkmate).
    pub phase: ArrowPhase,
}

/// Animation clock & transition state passed to the procedural SDF arrow renderer.
#[derive(Debug, Clone, Copy)]
pub struct ArrowAnimState {
    /// Continuous animation clock in seconds (drives flowing waves, beacon rotation, breathing glow).
    pub time_sec: f32,
    /// Draw-in reveal progress `0.0..=1.0` when an arrow first appears or changes square.
    pub reveal: f32,
    /// Lock-in celebration progress `0.0..=1.0` after entering `Finalized` or `Checkmate`
    /// (`>= 1.0` means lock-in shockwave burst finished and arrow is in calm settled state).
    pub lock_in: f32,
}

impl ArrowAnimState {
    pub const fn settled() -> Self {
        Self {
            time_sec: 0.0,
            reveal: 1.0,
            lock_in: 1.0,
        }
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
    ]
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
fn blend_over(dst: &mut [u8], r: f32, g: f32, b: f32, a: f32) {
    if a <= 0.001 {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let ob = dst[0] as f32;
    let og = dst[1] as f32;
    let or_ = dst[2] as f32;
    let oa = dst[3] as f32 / 255.0;

    let out_a = (a + oa * inv).clamp(0.0, 1.0);
    let out_b = (b * a + ob * inv).clamp(0.0, 255.0);
    let out_g = (g * a + og * inv).clamp(0.0, 255.0);
    let out_r = (r * a + or_ * inv).clamp(0.0, 255.0);

    let a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    dst[0] = (out_b.round() as u8).min(a_u8);
    dst[1] = (out_g.round() as u8).min(a_u8);
    dst[2] = (out_r.round() as u8).min(a_u8);
    dst[3] = a_u8;
}

/// Renders a settled anti-aliased fancy arrow into a premultiplied-alpha BGRA8888 pixel buffer.
pub fn render_arrow_bgra(arrow: &OverlayArrow) -> Vec<u8> {
    render_arrow_bgra_animated(arrow, &ArrowAnimState::settled())
}

/// Renders a single animated frame of the fancy Thinking / Finalized / Checkmate arrow +
/// orbital beacon / corner reticles / lock-in shockwave ripple into a premultiplied-alpha
/// BGRA8888 pixel buffer suitable for Win32 `UpdateLayeredWindow`.
pub fn render_arrow_bgra_animated(arrow: &OverlayArrow, anim: &ArrowAnimState) -> Vec<u8> {
    let w = arrow.board_rect.width as usize;
    let h = arrow.board_rect.height as usize;
    let mut buf = vec![0u8; w * h * 4];
    render_arrow_bgra_into(arrow, anim, &mut buf);
    buf
}

/// Renders a single animated frame of multiple arrows (`#3`, `#2`, `#1` in bottom-to-top painter order)
/// into a premultiplied-alpha BGRA8888 pixel buffer suitable for Win32 `UpdateLayeredWindow`.
pub fn render_arrows_bgra_animated(arrows: &[OverlayArrow], anim: &ArrowAnimState) -> Vec<u8> {
    let Some(first) = arrows.first() else {
        return Vec::new();
    };
    let w = first.board_rect.width as usize;
    let h = first.board_rect.height as usize;
    let mut buf = vec![0u8; w * h * 4];
    render_arrows_bgra_into(arrows, anim, &mut buf);
    buf
}

/// Zero-allocation multi-arrow renderer clearing `buf` once and compositing every arrow in order
/// (`arrows[0]` at bottom -> `arrows.last()` on top) into a premultiplied BGRA8888 buffer.
pub fn render_arrows_bgra_into(arrows: &[OverlayArrow], anim: &ArrowAnimState, buf: &mut [u8]) {
    let Some(first) = arrows.first() else {
        return;
    };
    let w = first.board_rect.width as usize;
    let h = first.board_rect.height as usize;
    if w < 32 || h < 32 || buf.len() < w * h * 4 {
        return;
    }
    buf[..w * h * 4].fill(0);
    for arrow in arrows {
        render_single_arrow_over(arrow, anim, w, h, buf);
    }
}

/// Zero-allocation inner renderer writing a single arrow into an existing `w * h * 4` premultiplied BGRA buffer.
pub fn render_arrow_bgra_into(arrow: &OverlayArrow, anim: &ArrowAnimState, buf: &mut [u8]) {
    render_arrows_bgra_into(std::slice::from_ref(arrow), anim, buf);
}

fn render_single_arrow_over(
    arrow: &OverlayArrow,
    anim: &ArrowAnimState,
    w: usize,
    h: usize,
    buf: &mut [u8],
) {
    let sq_w = w as f32 / 8.0;
    let sq_h = h as f32 / 8.0;
    let sq = sq_w.min(sq_h);

    let x0 = (arrow.from_col.min(7) as f32 + 0.5) * sq_w;
    let y0 = (arrow.from_row.min(7) as f32 + 0.5) * sq_h;
    let x1 = (arrow.to_col.min(7) as f32 + 0.5) * sq_w;
    let y1 = (arrow.to_row.min(7) as f32 + 0.5) * sq_h;

    let dx = x1 - x0;
    let dy = y1 - y0;
    let full_len = (dx * dx + dy * dy).sqrt();
    if full_len < 4.0 {
        return;
    }
    let ux = dx / full_len;
    let uy = dy / full_len;
    let px_n = -uy;
    let py_n = ux;

    let t = anim.time_sec;
    let is_alt = matches!(arrow.phase, ArrowPhase::Alternate2 | ArrowPhase::Alternate3);
    let reveal_eased = ease_out_cubic(anim.reveal.clamp(0.05, 1.0));
    let lock_t = anim.lock_in.clamp(0.0, 1.0);
    let lock_active = !is_alt && arrow.phase != ArrowPhase::Thinking && lock_t < 0.999;

    // Phase-driven premium color palettes: (tail_rgb, mid_rgb, tip_rgb, glow_rgb, rim_rgb, core_rgb, alpha)
    let (tail_col, mid_col, tip_col, glow_col, rim_col, core_col, base_alpha) = match arrow.phase {
        ArrowPhase::Thinking => (
            [14.0f32, 116.0, 214.0], // Deep electric blue
            [56.0, 189.0, 248.0],    // Luminous sky cyan
            [165.0, 243.0, 252.0],   // Bright aqua-cyan tip
            [56.0, 189.0, 248.0],    // Cyan bloom
            [8.0, 22.0, 42.0],       // Crisp dark navy contrast rim
            [236.0, 254.0, 255.0],   // Energy wave core
            0.78f32,
        ),
        ArrowPhase::Finalized => (
            [5.0f32, 150.0, 105.0], // Deep rich emerald
            [34.0, 211.0, 102.0],   // Vibrant emerald green
            [134.0, 239.0, 172.0],  // Radiant mint highlight
            [34.0, 211.0, 102.0],   // Emerald bloom
            [6.0, 24.0, 14.0],      // Crisp dark forest rim
            [236.0, 253.0, 245.0],  // Glass specular sheen
            0.91f32,
        ),
        ArrowPhase::Checkmate => (
            [217.0f32, 119.0, 6.0], // Deep royal amber
            [250.0, 204.0, 21.0],   // Radiant gold
            [254.0, 249.0, 195.0],  // Incandescent ivory-gold tip
            [251.0, 191.0, 36.0],   // Solar gold bloom
            [38.0, 18.0, 4.0],      // Deep bronze rim
            [255.0, 255.0, 240.0],  // Crown glint
            0.94f32,
        ),
        ArrowPhase::Alternate2 => (
            [29.0f32, 78.0, 216.0], // Deep cobalt blue
            [59.0, 130.0, 246.0],   // Vivid royal blue
            [147.0, 197.0, 253.0],  // Crisp sky-blue tip
            [59.0, 130.0, 246.0],   // Royal blue bloom
            [10.0, 20.0, 46.0],     // Deep navy rim
            [219.0, 234.0, 254.0],  // Soft blue sheen
            0.74f32,
        ),
        ArrowPhase::Alternate3 => (
            [109.0f32, 40.0, 217.0], // Deep violet
            [168.0, 85.0, 247.0],    // Rich lavender-purple
            [216.0, 180.0, 254.0],   // Soft orchid tip
            [168.0, 85.0, 247.0],    // Violet bloom
            [24.0, 12.0, 44.0],      // Deep plum rim
            [243.0, 232.0, 255.0],   // Subtle lilac sheen
            0.58f32,
        ),
    };

    let aa = 1.35f32;
    let breath = match arrow.phase {
        ArrowPhase::Thinking => 0.72 + 0.28 * (t * 4.6).sin(),
        ArrowPhase::Finalized => 0.86 + 0.14 * (t * 2.1).sin(),
        ArrowPhase::Checkmate => 0.78 + 0.22 * (t * 5.2).sin(),
        ArrowPhase::Alternate2 => 0.90 + 0.10 * (t * 1.7).sin(),
        ArrowPhase::Alternate3 => 0.92 + 0.08 * (t * 1.4).sin(),
    };

    // -------------------------------------------------------------------------
    // PASS 1: Fancy Source & Destination Square Reticles + Lock-In Shockwave
    // -------------------------------------------------------------------------
    let from_rx0 = arrow.from_col.min(7) as f32 * sq_w;
    let from_ry0 = arrow.from_row.min(7) as f32 * sq_h;
    let to_rx0 = arrow.to_col.min(7) as f32 * sq_w;
    let to_ry0 = arrow.to_row.min(7) as f32 * sq_h;

    match arrow.phase {
        ArrowPhase::Thinking => {
            // Rotating 4-arc orbital cyan beacon around source piece
            let orbit_r = sq * 0.42;
            let ring_w = (sq * 0.048).clamp(2.0, 4.8);
            let pad = (orbit_r + ring_w + 8.0).ceil();
            let min_x = (x0 - pad).floor().max(0.0) as usize;
            let max_x = (x0 + pad).ceil().min(w as f32) as usize;
            let min_y = (y0 - pad).floor().max(0.0) as usize;
            let max_y = (y0 + pad).ceil().min(h as f32) as usize;
            let rot = t * 2.4;
            for y in min_y..max_y {
                let ry = y as f32 + 0.5 - y0;
                for x in min_x..max_x {
                    let rx = x as f32 + 0.5 - x0;
                    let dist = (rx * rx + ry * ry).sqrt();
                    let dr = (dist - orbit_r).abs();
                    if dr <= ring_w + 6.0 {
                        let ang = ry.atan2(rx) - rot;
                        // 4 smooth orbiting segments
                        let seg = (ang * 4.0).cos();
                        let seg_cov = ((seg - 0.08) * 3.2).clamp(0.0, 1.0);
                        if seg_cov > 0.01 {
                            let idx = (y * w + x) * 4;
                            let glow = (-dr / 4.2).exp() * 0.28 * seg_cov * breath;
                            if glow > 0.004 {
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    glow_col[0],
                                    glow_col[1],
                                    glow_col[2],
                                    glow,
                                );
                            }
                            let cov = ((ring_w * 0.5 - dr) / aa + 0.5).clamp(0.0, 1.0) * seg_cov;
                            if cov > 0.004 {
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    tip_col[0],
                                    tip_col[1],
                                    tip_col[2],
                                    cov * 0.74,
                                );
                            }
                        }
                    }
                }
            }

            // Soft pulsing cyan target ring on destination square
            let target_r = sq * (0.34 + 0.04 * (t * 4.6).sin());
            let t_ring_w = (sq * 0.042).clamp(1.8, 4.2);
            let t_pad = (target_r + t_ring_w + 8.0).ceil();
            let min_x = (x1 - t_pad).floor().max(0.0) as usize;
            let max_x = (x1 + t_pad).ceil().min(w as f32) as usize;
            let min_y = (y1 - t_pad).floor().max(0.0) as usize;
            let max_y = (y1 + t_pad).ceil().min(h as f32) as usize;
            for y in min_y..max_y {
                let ry = y as f32 + 0.5 - y1;
                for x in min_x..max_x {
                    let rx = x as f32 + 0.5 - x1;
                    let dist = (rx * rx + ry * ry).sqrt();
                    let dr = (dist - target_r).abs();
                    if dr <= t_ring_w + 6.0 {
                        let idx = (y * w + x) * 4;
                        let glow = (-dr / 4.5).exp() * 0.24 * breath;
                        if glow > 0.004 {
                            blend_over(
                                &mut buf[idx..idx + 4],
                                glow_col[0],
                                glow_col[1],
                                glow_col[2],
                                glow,
                            );
                        }
                        let cov = ((t_ring_w * 0.5 - dr) / aa + 0.5).clamp(0.0, 1.0);
                        if cov > 0.004 {
                            blend_over(
                                &mut buf[idx..idx + 4],
                                mid_col[0],
                                mid_col[1],
                                mid_col[2],
                                cov * 0.62,
                            );
                        }
                    }
                }
            }
        }
        ArrowPhase::Finalized | ArrowPhase::Checkmate => {
            // Crisp glowing corner-bracket reticles on both `from` and `to` squares
            let bracket_thick = (sq * 0.058).clamp(2.5, 5.8);
            let bracket_len = sq * 0.27;
            let inset = (sq * 0.04).clamp(1.5, 4.0);
            for &(rx0, ry0, is_dest) in &[(from_rx0, from_ry0, false), (to_rx0, to_ry0, true)] {
                let alpha_scale = if is_dest { 0.88 } else { 0.54 } * breath;
                let col = if is_dest { mid_col } else { tail_col };
                let min_x = (rx0.floor() as isize).max(0) as usize;
                let max_x = ((rx0 + sq_w).ceil() as isize).min(w as isize) as usize;
                let min_y = (ry0.floor() as isize).max(0) as usize;
                let max_y = ((ry0 + sq_h).ceil() as isize).min(h as isize) as usize;
                for y in min_y..max_y {
                    let fy = y as f32 + 0.5 - ry0;
                    let dy_edge = fy.min(sq_h - fy);
                    if dy_edge > bracket_len + 4.0 {
                        continue;
                    }
                    for x in min_x..max_x {
                        let fx = x as f32 + 0.5 - rx0;
                        let dx_edge = fx.min(sq_w - fx);
                        // Keep only the 4 L-shaped corner brackets
                        let in_horiz_arm = (dy_edge - inset).abs() <= bracket_thick * 0.5 + aa
                            && dx_edge >= inset
                            && dx_edge <= bracket_len;
                        let in_vert_arm = (dx_edge - inset).abs() <= bracket_thick * 0.5 + aa
                            && dy_edge >= inset
                            && dy_edge <= bracket_len;
                        if in_horiz_arm || in_vert_arm {
                            let d_h = if dx_edge >= inset && dx_edge <= bracket_len {
                                (dy_edge - inset).abs()
                            } else {
                                99.0
                            };
                            let d_v = if dy_edge >= inset && dy_edge <= bracket_len {
                                (dx_edge - inset).abs()
                            } else {
                                99.0
                            };
                            let d = d_h.min(d_v);
                            let cov = ((bracket_thick * 0.5 - d) / aa + 0.5).clamp(0.0, 1.0);
                            if cov > 0.004 {
                                let idx = (y * w + x) * 4;
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    col[0],
                                    col[1],
                                    col[2],
                                    cov * alpha_scale,
                                );
                            }
                        }
                    }
                }
            }

            // Checkmate: extra radiant concentric golden target lock ring on mating square
            if arrow.phase == ArrowPhase::Checkmate {
                let r1 = sq * (0.37 + 0.025 * (t * 5.2).sin());
                let ring_w = (sq * 0.044).clamp(2.0, 4.5);
                let pad = (r1 + ring_w + 8.0).ceil();
                let min_x = (x1 - pad).floor().max(0.0) as usize;
                let max_x = (x1 + pad).ceil().min(w as f32) as usize;
                let min_y = (y1 - pad).floor().max(0.0) as usize;
                let max_y = (y1 + pad).ceil().min(h as f32) as usize;
                for y in min_y..max_y {
                    let ry = y as f32 + 0.5 - y1;
                    for x in min_x..max_x {
                        let rx = x as f32 + 0.5 - x1;
                        let dist = (rx * rx + ry * ry).sqrt();
                        let dr = (dist - r1).abs();
                        if dr <= ring_w + 6.0 {
                            let idx = (y * w + x) * 4;
                            let glow = (-dr / 4.2).exp() * 0.34 * breath;
                            if glow > 0.004 {
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    glow_col[0],
                                    glow_col[1],
                                    glow_col[2],
                                    glow,
                                );
                            }
                            let cov = ((ring_w * 0.5 - dr) / aa + 0.5).clamp(0.0, 1.0);
                            if cov > 0.004 {
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    tip_col[0],
                                    tip_col[1],
                                    tip_col[2],
                                    cov * 0.85,
                                );
                            }
                        }
                    }
                }
            }

            // Lock-In Shockwave Impact Ripple blooming outward from destination square!
            if lock_active {
                let eased = ease_out_cubic(lock_t);
                let fade = (1.0 - lock_t).powf(1.4);
                let ripple_r = sq * lerp(0.16, 0.58, eased);
                let ripple_w = (sq * lerp(0.085, 0.025, eased)).clamp(1.6, 8.0);
                let pad = (ripple_r + ripple_w + 8.0).ceil();
                let min_x = (x1 - pad).floor().max(0.0) as usize;
                let max_x = (x1 + pad).ceil().min(w as f32) as usize;
                let min_y = (y1 - pad).floor().max(0.0) as usize;
                let max_y = (y1 + pad).ceil().min(h as f32) as usize;
                for y in min_y..max_y {
                    let ry = y as f32 + 0.5 - y1;
                    for x in min_x..max_x {
                        let rx = x as f32 + 0.5 - x1;
                        let dist = (rx * rx + ry * ry).sqrt();
                        let dr = (dist - ripple_r).abs();
                        if dr <= ripple_w + 6.0 {
                            let idx = (y * w + x) * 4;
                            let glow = (-dr / 5.0).exp() * 0.45 * fade;
                            if glow > 0.004 {
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    core_col[0],
                                    core_col[1],
                                    core_col[2],
                                    glow,
                                );
                            }
                            let cov = ((ripple_w * 0.5 - dr) / aa + 0.5).clamp(0.0, 1.0);
                            if cov > 0.004 {
                                blend_over(
                                    &mut buf[idx..idx + 4],
                                    tip_col[0],
                                    tip_col[1],
                                    tip_col[2],
                                    cov * 0.90 * fade,
                                );
                            }
                        }
                    }
                }
            }
        }
        ArrowPhase::Alternate2 | ArrowPhase::Alternate3 => {
            // Subtle destination ring only (keeps alternate moves ultra-clean & never clutters #1's reticles!)
            let target_r = sq
                * if arrow.phase == ArrowPhase::Alternate2 {
                    0.31
                } else {
                    0.28
                };
            let t_ring_w = (sq * 0.032).clamp(1.5, 3.2);
            let ring_alpha = if arrow.phase == ArrowPhase::Alternate2 {
                0.48
            } else {
                0.36
            };
            let t_pad = (target_r + t_ring_w + 5.0).ceil();
            let min_x = (x1 - t_pad).floor().max(0.0) as usize;
            let max_x = (x1 + t_pad).ceil().min(w as f32) as usize;
            let min_y = (y1 - t_pad).floor().max(0.0) as usize;
            let max_y = (y1 + t_pad).ceil().min(h as f32) as usize;
            for y in min_y..max_y {
                let ry = y as f32 + 0.5 - y1;
                for x in min_x..max_x {
                    let rx = x as f32 + 0.5 - x1;
                    let dist = (rx * rx + ry * ry).sqrt();
                    let dr = (dist - target_r).abs();
                    if dr <= t_ring_w + 3.0 {
                        let cov = ((t_ring_w * 0.5 - dr) / aa + 0.5).clamp(0.0, 1.0);
                        if cov > 0.004 {
                            let idx = (y * w + x) * 4;
                            blend_over(
                                &mut buf[idx..idx + 4],
                                mid_col[0],
                                mid_col[1],
                                mid_col[2],
                                cov * ring_alpha,
                            );
                        }
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // PASS 2: Sleek Tapered Barbed SDF Arrow + Neon Bloom + Energy Shimmer
    // -------------------------------------------------------------------------
    let rank_scale = match arrow.phase {
        ArrowPhase::Alternate2 => 0.78f32,
        ArrowPhase::Alternate3 => 0.66f32,
        _ => 1.0f32,
    };
    let lock_pop = if lock_active {
        1.0 + 0.14 * (lock_t * PI).sin() * (1.0 - lock_t)
    } else {
        1.0
    };

    let start_trim = (sq * 0.11).min(full_len * 0.18);
    let tip_trim = (sq * 0.05).min(full_len * 0.10);
    let max_span = (full_len - start_trim - tip_trim).max(6.0);
    let cur_span = (max_span * reveal_eased).max(6.0);

    let ax0 = x0 + ux * start_trim;
    let ay0 = y0 + uy * start_trim;
    let tip_x = ax0 + ux * cur_span;
    let tip_y = ay0 + uy * cur_span;

    let shaft_half_tail = (sq * 0.095).clamp(3.6, 11.5) * rank_scale;
    let shaft_half_neck = (sq * 0.122).clamp(4.6, 14.5) * lock_pop * rank_scale;
    let head_len = (sq * 0.42 * lock_pop * rank_scale)
        .min(cur_span * 0.58)
        .max(shaft_half_neck * 2.3);
    let head_half = (sq * 0.285 * lock_pop * rank_scale).max(shaft_half_neck * 2.05);
    let notch_depth = head_len * 0.22; // sleek barbed chevron notch!

    let wing_base_x = tip_x - ux * head_len;
    let wing_base_y = tip_y - uy * head_len;
    let notch_x = wing_base_x + ux * notch_depth;
    let notch_y = wing_base_y + uy * notch_depth;

    let v_tip = (tip_x, tip_y);
    let v_left = (
        wing_base_x + px_n * head_half,
        wing_base_y + py_n * head_half,
    );
    let v_right = (
        wing_base_x - px_n * head_half,
        wing_base_y - py_n * head_half,
    );
    let v_notch = (notch_x, notch_y);

    let outline_w = (sq * 0.032).clamp(1.7, 3.6);
    let glow_radius = (sq * 0.17).clamp(7.0, 20.0);
    let pad = (head_half + outline_w + glow_radius + 4.0).ceil();

    let bb_min_x = (ax0.min(tip_x).min(v_left.0).min(v_right.0) - pad)
        .floor()
        .max(0.0) as usize;
    let bb_max_x = (ax0.max(tip_x).max(v_left.0).max(v_right.0) + pad)
        .ceil()
        .min(w as f32) as usize;
    let bb_min_y = (ay0.min(tip_y).min(v_left.1).min(v_right.1) - pad)
        .floor()
        .max(0.0) as usize;
    let bb_max_y = (ay0.max(tip_y).max(v_left.1).max(v_right.1) + pad)
        .ceil()
        .min(h as f32) as usize;

    let shaft_len = (cur_span - head_len + notch_depth * 0.85).max(1.0);
    let shaft_end_x = ax0 + ux * shaft_len;
    let shaft_end_y = ay0 + uy * shaft_len;

    // Periodic sheen / energy wave positions along u in 0.0..=1.0
    let wave_pos_1 = (t * 1.35).fract();
    let wave_pos_2 = (t * 1.35 + 0.5).fract();
    let settled_glint = ((t * 0.36).fract()) * 1.65 - 0.3;
    let lock_flash_pos = lock_t * 1.5 - 0.2;
    let mate_glint = ((t * 0.95).fract()) * 1.4 - 0.2;

    for y in bb_min_y..bb_max_y {
        let py = y as f32 + 0.5;
        for x in bb_min_x..bb_max_x {
            let px = x as f32 + 0.5;

            // Project onto full arrow axis for tapered shaft & gradient shading
            let rel_x = px - ax0;
            let rel_y = py - ay0;
            let proj = rel_x * ux + rel_y * uy;
            let u = (proj / cur_span).clamp(0.0, 1.0);
            let lat = (rel_x * px_n + rel_y * py_n).abs();

            // Tapered shaft SDF + barbed arrowhead (union of left & right chevron triangles)
            let shaft_u = (proj / shaft_len).clamp(0.0, 1.0);
            let r_shaft = lerp(shaft_half_tail, shaft_half_neck, shaft_u);
            let d_shaft = sd_segment(px, py, ax0, ay0, shaft_end_x, shaft_end_y) - r_shaft;
            let d_head_l = sd_triangle(px, py, v_tip, v_left, v_notch);
            let d_head_r = sd_triangle(px, py, v_tip, v_notch, v_right);
            let d = d_shaft.min(d_head_l).min(d_head_r);

            if d < glow_radius {
                let idx = (y * w + x) * 4;

                // Layer 1: Outer neon bloom halo
                if d > -1.0 {
                    let g_dist = d.max(0.0);
                    let glow_strength = match arrow.phase {
                        ArrowPhase::Thinking => 0.36 * breath,
                        ArrowPhase::Finalized => {
                            let boost = if lock_active {
                                (1.0 - lock_t) * 0.35
                            } else {
                                0.0
                            };
                            (0.32 + boost) * breath
                        }
                        ArrowPhase::Checkmate => 0.48 * breath,
                        ArrowPhase::Alternate2 => 0.18 * breath,
                        ArrowPhase::Alternate3 => 0.13 * breath,
                    };
                    let glow_a = (-g_dist / (glow_radius * 0.36)).exp() * glow_strength;
                    if glow_a > 0.004 {
                        blend_over(
                            &mut buf[idx..idx + 4],
                            glow_col[0],
                            glow_col[1],
                            glow_col[2],
                            glow_a,
                        );
                    }
                }

                // Layer 2: Crisp dark contrast rim
                if d < outline_w + aa {
                    let rim_cov = ((outline_w - d) / aa + 0.5).clamp(0.0, 1.0);
                    let rim_a = match arrow.phase {
                        ArrowPhase::Alternate2 => 0.54,
                        ArrowPhase::Alternate3 => 0.42,
                        _ => 0.72,
                    };
                    if rim_cov > 0.004 {
                        blend_over(
                            &mut buf[idx..idx + 4],
                            rim_col[0],
                            rim_col[1],
                            rim_col[2],
                            rim_cov * rim_a,
                        );
                    }
                }

                // Layer 3: Gradient body + specular core + animated energy pulses
                if d < aa {
                    let fill_cov = ((-d) / aa + 0.5).clamp(0.0, 1.0);
                    if fill_cov > 0.004 {
                        // Longitudinal 3-stop gradient (tail -> mid -> tip)
                        let mut rgb = if u < 0.55 {
                            lerp_rgb(tail_col, mid_col, u / 0.55)
                        } else {
                            lerp_rgb(mid_col, tip_col, (u - 0.55) / 0.45)
                        };

                        // Sleek 3D glass centerline highlight along shaft & head spine
                        let core_width = (r_shaft * 0.46).max(2.2);
                        let spine = (1.0 - (lat / core_width).clamp(0.0, 1.0)).powf(2.0);
                        rgb = lerp_rgb(rgb, core_col, spine * 0.28);

                        let alpha = match arrow.phase {
                            ArrowPhase::Thinking => {
                                // Dual flowing energy waves + subtle diagonal chevron shimmer!
                                let chevron_u = (u - (lat / sq) * 0.55).rem_euclid(1.0);
                                let d1 =
                                    ((chevron_u - wave_pos_1 + 0.5).rem_euclid(1.0) - 0.5).abs();
                                let d2 =
                                    ((chevron_u - wave_pos_2 + 0.5).rem_euclid(1.0) - 0.5).abs();
                                let pulse = (-((d1 / 0.11).powi(2))).exp()
                                    + 0.55 * (-((d2 / 0.09).powi(2))).exp();
                                let p = pulse.clamp(0.0, 1.0);
                                rgb = lerp_rgb(rgb, core_col, p * 0.62);
                                // Soft wave modulation on opacity so energy visibly flows
                                let flow_mod = 0.84 + 0.16 * ((u * 3.0 - t * 2.2) * TAU).sin();
                                (base_alpha * flow_mod + p * 0.16).clamp(0.0, 0.96)
                            }
                            ArrowPhase::Finalized => {
                                // Gentle periodic glass glint + bright lock-in flash burst!
                                let d_glint = (u - settled_glint).abs();
                                let glint = (-((d_glint / 0.10).powi(2))).exp() * 0.36;
                                let lock_flash = if lock_active {
                                    let df = (u - lock_flash_pos).abs();
                                    (-((df / 0.16).powi(2))).exp() * (1.0 - lock_t) * 0.85
                                } else {
                                    0.0
                                };
                                let hi = (glint + lock_flash).clamp(0.0, 0.95);
                                rgb = lerp_rgb(rgb, core_col, hi);
                                (base_alpha + lock_flash * 0.08).clamp(0.0, 0.98)
                            }
                            ArrowPhase::Checkmate => {
                                // Energetic golden shimmer + lock-in flash burst!
                                let dm = (u - mate_glint).abs();
                                let glint = (-((dm / 0.12).powi(2))).exp() * 0.58;
                                let lock_flash = if lock_active {
                                    let df = (u - lock_flash_pos).abs();
                                    (-((df / 0.18).powi(2))).exp() * (1.0 - lock_t) * 0.90
                                } else {
                                    0.0
                                };
                                rgb =
                                    lerp_rgb(rgb, core_col, (glint + lock_flash).clamp(0.0, 0.95));
                                (base_alpha + glint * 0.06).clamp(0.0, 0.98)
                            }
                            ArrowPhase::Alternate2 | ArrowPhase::Alternate3 => {
                                let d_glint = (u - settled_glint).abs();
                                let glint = (-((d_glint / 0.12).powi(2))).exp() * 0.22;
                                rgb = lerp_rgb(rgb, core_col, glint);
                                base_alpha
                            }
                        };

                        blend_over(
                            &mut buf[idx..idx + 4],
                            rgb[0],
                            rgb[1],
                            rgb[2],
                            fill_cov * alpha,
                        );
                    }
                }
            }
        }
    }
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    let rx = pax - bax * h;
    let ry = pay - bay * h;
    (rx * rx + ry * ry).sqrt()
}

#[inline]
fn sd_triangle(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let e0 = (b.0 - a.0, b.1 - a.1);
    let e1 = (c.0 - b.0, c.1 - b.1);
    let e2 = (a.0 - c.0, a.1 - c.1);

    let v0 = (px - a.0, py - a.1);
    let v1 = (px - b.0, py - b.1);
    let v2 = (px - c.0, py - c.1);

    let d0 = sd_segment(px, py, a.0, a.1, b.0, b.1);
    let d1 = sd_segment(px, py, b.0, b.1, c.0, c.1);
    let d2 = sd_segment(px, py, c.0, c.1, a.0, a.1);
    let dist = d0.min(d1).min(d2);

    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let c0 = s * (v0.0 * e0.1 - v0.1 * e0.0);
    let c1 = s * (v1.0 * e1.1 - v1.1 * e1.0);
    let c2 = s * (v2.0 * e2.1 - v2.1 * e2.0);
    if c0 <= 0.0 && c1 <= 0.0 && c2 <= 0.0 {
        -dist
    } else {
        dist
    }
}

#[cfg(windows)]
mod win_overlay {
    use super::*;
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
        PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, SetWindowDisplayAffinity,
        SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA,
        WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_DESTROY, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const WM_CHEESLY_UPDATE: u32 = WM_APP + 1;
    const WM_CHEESLY_QUIT: u32 = WM_APP + 2;
    const TIMER_ANIM_ID: usize = 1;
    const TIMER_FRAME_MS: u32 = 33; // Smooth ~30 FPS animation while arrow visible; 0% CPU when hidden!

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Reusable Win32 DIB surface cached across 30 FPS animation frames (zero per-frame GDI allocs!).
    struct CachedDib {
        w: i32,
        h: i32,
        screen_dc: HDC,
        mem_dc: HDC,
        hbm: HBITMAP,
        old_obj: HGDIOBJ,
        bits_ptr: *mut u8,
        pixel_buf: Vec<u8>,
    }

    impl CachedDib {
        unsafe fn ensure(&mut self, w: i32, h: i32) -> bool {
            if self.w == w && self.h == h && !self.bits_ptr.is_null() {
                return true;
            }
            self.release();
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return false;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return false;
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bits_raw: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbm = CreateDIBSection(
                screen_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_raw,
                std::ptr::null_mut(),
                0,
            );
            if hbm.is_null() || bits_raw.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return false;
            }
            let old_obj = SelectObject(mem_dc, hbm as HGDIOBJ);
            self.w = w;
            self.h = h;
            self.screen_dc = screen_dc;
            self.mem_dc = mem_dc;
            self.hbm = hbm;
            self.old_obj = old_obj;
            self.bits_ptr = bits_raw as *mut u8;
            self.pixel_buf.resize((w as usize) * (h as usize) * 4, 0);
            true
        }

        unsafe fn release(&mut self) {
            if !self.mem_dc.is_null() {
                if !self.old_obj.is_null() {
                    SelectObject(self.mem_dc, self.old_obj);
                }
                if !self.hbm.is_null() {
                    DeleteObject(self.hbm as HGDIOBJ);
                }
                DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), self.screen_dc);
            }
            self.w = 0;
            self.h = 0;
            self.screen_dc = std::ptr::null_mut();
            self.mem_dc = std::ptr::null_mut();
            self.hbm = std::ptr::null_mut();
            self.old_obj = std::ptr::null_mut();
            self.bits_ptr = std::ptr::null_mut();
        }
    }

    impl Drop for CachedDib {
        fn drop(&mut self) {
            unsafe { self.release() };
        }
    }

    /// Click-through, always-on-top, capture-excluded Windows overlay that draws animated
    /// primary (#1 Thinking / Finalized / Checkmate) + alternate (#2 Blue, #3 Purple) move arrows
    /// directly over the live browser chessboard without blocking mouse input or polluting capture.
    pub struct BoardOverlay {
        desired: Arc<Mutex<Vec<OverlayArrow>>>,
        hwnd: Arc<AtomicIsize>,
        capture_excluded: Arc<AtomicBool>,
        last_sent: Vec<OverlayArrow>,
        thread: Option<JoinHandle<()>>,
    }

    impl BoardOverlay {
        pub fn new() -> Self {
            let desired: Arc<Mutex<Vec<OverlayArrow>>> = Arc::new(Mutex::new(Vec::new()));
            let hwnd_atomic = Arc::new(AtomicIsize::new(0));
            let capture_excluded = Arc::new(AtomicBool::new(false));
            let ready = Arc::new(AtomicBool::new(false));

            let d_clone = desired.clone();
            let h_clone = hwnd_atomic.clone();
            let ex_clone = capture_excluded.clone();
            let r_clone = ready.clone();

            let handle = thread::spawn(move || unsafe {
                let hinstance = GetModuleHandleW(std::ptr::null());
                let class_name = to_wide("CheeslyBoardOverlayClass");
                let title = to_wide("CheeslyBoardOverlay");

                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    style: 0,
                    lpfnWndProc: Some(overlay_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: std::ptr::null_mut(),
                    hCursor: std::ptr::null_mut(),
                    hbrBackground: std::ptr::null_mut(),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: std::ptr::null_mut(),
                };
                let _ = RegisterClassExW(&wc);

                let ex_style = WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE;

                let hwnd = CreateWindowExW(
                    ex_style,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinstance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    r_clone.store(true, Ordering::SeqCst);
                    return;
                }

                let ok_excl = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) != 0;
                ex_clone.store(ok_excl, Ordering::SeqCst);
                h_clone.store(hwnd as isize, Ordering::SeqCst);
                r_clone.store(true, Ordering::SeqCst);

                let mut dib = CachedDib {
                    w: 0,
                    h: 0,
                    screen_dc: std::ptr::null_mut(),
                    mem_dc: std::ptr::null_mut(),
                    hbm: std::ptr::null_mut(),
                    old_obj: std::ptr::null_mut(),
                    bits_ptr: std::ptr::null_mut(),
                    pixel_buf: Vec::new(),
                };
                let anim_epoch = Instant::now();
                let mut current_arrows: Vec<OverlayArrow> = Vec::new();
                let mut reveal_start = Instant::now();
                let mut lock_in_start: Option<Instant> = None;
                let mut timer_active = false;

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_CHEESLY_QUIT {
                        if timer_active {
                            KillTimer(hwnd, TIMER_ANIM_ID);
                        }
                        dib.release();
                        DestroyWindow(hwnd);
                        break;
                    }
                    if msg.message == WM_CHEESLY_UPDATE {
                        let next_vec = d_clone.lock().unwrap().clone();
                        let prev_top = current_arrows.last().copied();
                        let next_top = next_vec.last().copied();
                        let prev_move =
                            prev_top.map(|a| (a.from_col, a.from_row, a.to_col, a.to_row));
                        let next_move =
                            next_top.map(|a| (a.from_col, a.from_row, a.to_col, a.to_row));
                        let prev_phase = prev_top.map(|a| a.phase);
                        let next_phase = next_top.map(|a| a.phase);

                        if next_move != prev_move && next_top.is_some() {
                            reveal_start = Instant::now();
                        }
                        if let Some(np) = next_phase {
                            if np != ArrowPhase::Thinking
                                && (prev_phase != Some(np) || next_move != prev_move)
                            {
                                lock_in_start = Some(Instant::now());
                            } else if np == ArrowPhase::Thinking {
                                lock_in_start = None;
                            }
                        } else {
                            lock_in_start = None;
                        }
                        current_arrows = next_vec;

                        if !current_arrows.is_empty() && !timer_active {
                            SetTimer(hwnd, TIMER_ANIM_ID, TIMER_FRAME_MS, None);
                            timer_active = true;
                        } else if current_arrows.is_empty() && timer_active {
                            KillTimer(hwnd, TIMER_ANIM_ID);
                            timer_active = false;
                        }

                        let anim = compute_anim_state(anim_epoch, reveal_start, lock_in_start);
                        apply_overlay_frame(hwnd, &mut dib, &current_arrows, &anim, true);
                        continue;
                    }
                    if msg.message == WM_TIMER && msg.wParam == TIMER_ANIM_ID {
                        if !current_arrows.is_empty() {
                            let anim = compute_anim_state(anim_epoch, reveal_start, lock_in_start);
                            apply_overlay_frame(hwnd, &mut dib, &current_arrows, &anim, false);
                        }
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                h_clone.store(0, Ordering::SeqCst);
            });

            for _ in 0..50 {
                if ready.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(5));
            }

            Self {
                desired,
                hwnd: hwnd_atomic,
                capture_excluded,
                last_sent: Vec::new(),
                thread: Some(handle),
            }
        }

        pub fn is_capture_excluded(&self) -> bool {
            self.capture_excluded.load(Ordering::Relaxed)
        }

        /// Updates the on-screen board overlay with 0..N layered arrows (`arrows[0]` at bottom,
        /// `arrows.last()` as primary `#1` arrow on top). No-op if unchanged. Pass empty vec to hide.
        pub fn set_arrows(&mut self, arrows: Vec<OverlayArrow>) {
            if self.last_sent == arrows {
                return;
            }
            self.last_sent = arrows.clone();
            if let Ok(mut guard) = self.desired.lock() {
                *guard = arrows;
            }
            let raw = self.hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    PostMessageW(raw as HWND, WM_CHEESLY_UPDATE, 0, 0);
                }
            }
        }

        /// Convenience wrapper for displaying a single arrow (or hiding when `None`).
        pub fn set_arrow(&mut self, arrow: Option<OverlayArrow>) {
            self.set_arrows(arrow.into_iter().collect());
        }

        pub fn clear(&mut self) {
            self.set_arrows(Vec::new());
        }
    }

    fn compute_anim_state(
        epoch: Instant,
        reveal_start: Instant,
        lock_in_start: Option<Instant>,
    ) -> ArrowAnimState {
        let time_sec = epoch.elapsed().as_secs_f32();
        let reveal = (reveal_start.elapsed().as_secs_f32() / 0.24).clamp(0.05, 1.0);
        let lock_in = match lock_in_start {
            Some(ts) => (ts.elapsed().as_secs_f32() / 0.55).clamp(0.0, 1.0),
            None => 1.0,
        };
        ArrowAnimState {
            time_sec,
            reveal,
            lock_in,
        }
    }

    impl Default for BoardOverlay {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for BoardOverlay {
        fn drop(&mut self) {
            let raw = self.hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    PostMessageW(raw as HWND, WM_CHEESLY_QUIT, 0, 0);
                }
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    unsafe fn apply_overlay_frame(
        hwnd: HWND,
        dib: &mut CachedDib,
        arrows: &[OverlayArrow],
        anim: &ArrowAnimState,
        ensure_zorder: bool,
    ) {
        let Some(first) = arrows.first() else {
            ShowWindow(hwnd, SW_HIDE);
            return;
        };
        let board_rect = first.board_rect;
        let w = board_rect.width as i32;
        let h = board_rect.height as i32;
        if w < 32 || h < 32 || w > 4096 || h > 4096 {
            ShowWindow(hwnd, SW_HIDE);
            return;
        }
        if !dib.ensure(w, h) {
            return;
        }

        render_arrows_bgra_into(arrows, anim, &mut dib.pixel_buf);
        std::ptr::copy_nonoverlapping(dib.pixel_buf.as_ptr(), dib.bits_ptr, dib.pixel_buf.len());

        let dst_pt = POINT {
            x: board_rect.x,
            y: board_rect.y,
        };
        let src_pt = POINT { x: 0, y: 0 };
        let size = SIZE { cx: w, cy: h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        if ensure_zorder {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                board_rect.x,
                board_rect.y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let _ = UpdateLayeredWindow(
            hwnd,
            dib.screen_dc,
            &dst_pt,
            &size,
            dib.mem_dc,
            &src_pt,
            0,
            &blend,
            ULW_ALPHA,
        );
    }
}

#[cfg(not(windows))]
mod win_overlay {
    use super::*;

    pub struct BoardOverlay;

    impl BoardOverlay {
        pub fn new() -> Self {
            Self
        }

        pub fn is_capture_excluded(&self) -> bool {
            true
        }

        pub fn set_arrows(&mut self, _arrows: Vec<OverlayArrow>) {}

        pub fn set_arrow(&mut self, _arrow: Option<OverlayArrow>) {}

        pub fn clear(&mut self) {}
    }

    impl Default for BoardOverlay {
        fn default() -> Self {
            Self::new()
        }
    }
}

pub use win_overlay::BoardOverlay;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_premultiplied_antialiased_arrow_pixels_cleanly() {
        let base_rect = CaptureRect {
            x: 100,
            y: 100,
            width: 320,
            height: 320,
        };
        // Verify ALL 3 animation phases (Thinking, Finalized with lock-in ripple, Checkmate)!
        for (phase, anim, expect_green) in [
            (
                ArrowPhase::Thinking,
                ArrowAnimState {
                    time_sec: 0.45,
                    reveal: 0.75,
                    lock_in: 1.0,
                },
                false,
            ),
            (
                ArrowPhase::Finalized,
                ArrowAnimState {
                    time_sec: 1.2,
                    reveal: 1.0,
                    lock_in: 0.35,
                },
                true,
            ),
            (
                ArrowPhase::Checkmate,
                ArrowAnimState {
                    time_sec: 2.0,
                    reveal: 1.0,
                    lock_in: 0.20,
                },
                false,
            ),
        ] {
            let arrow = OverlayArrow {
                board_rect: base_rect,
                from_col: 4, // e2
                from_row: 6,
                to_col: 4, // e4
                to_row: 4,
                color_rgba: [34, 211, 102, 225],
                phase,
            };
            let bgra = render_arrow_bgra_animated(&arrow, &anim);
            assert_eq!(bgra.len(), 320 * 320 * 4);

            let mut non_empty = 0usize;
            for chunk in bgra.chunks_exact(4) {
                let (b, g, r, a) = (chunk[0], chunk[1], chunk[2], chunk[3]);
                // Premultiplied alpha invariant required by Win32 UpdateLayeredWindow!
                assert!(
                    b <= a && g <= a && r <= a,
                    "Premultiplied alpha violation in phase {:?}: bgra=({b},{g},{r},{a})",
                    phase
                );
                if a > 0 {
                    non_empty += 1;
                }
            }
            assert!(
                non_empty > 700,
                "phase {:?} arrow + glow + reticles should draw rich visible pixels",
                phase
            );

            if expect_green {
                // Midpoint of e2->e4 (col 4.5 = x 180, row 5.5 = y 220) must be bright emerald
                let mid_idx = (220 * 320 + 180) * 4;
                assert!(
                    bgra[mid_idx + 3] > 180,
                    "finalized arrow shaft midpoint must be vibrant"
                );
                assert!(
                    bgra[mid_idx + 1] > bgra[mid_idx + 2],
                    "finalized shaft must be emerald green"
                );
            }

            // Far corner (a8, pixel 5,5) must stay completely transparent!
            let corner_idx = (5 * 320 + 5) * 4;
            assert_eq!(bgra[corner_idx + 3], 0);
        }
    }

    #[test]
    fn renders_layered_multi_arrows_with_distinct_colors_and_valid_premultiplied_alpha() {
        let base_rect = CaptureRect {
            x: 0,
            y: 0,
            width: 320,
            height: 320,
        };
        // Bottom-to-top painter order: #3 (c2->c4 purple), #2 (d2->d4 blue), #1 (e2->e4 green)
        let arrows = vec![
            OverlayArrow {
                board_rect: base_rect,
                from_col: 2,
                from_row: 6,
                to_col: 2,
                to_row: 4,
                color_rgba: [168, 85, 247, 150],
                phase: ArrowPhase::Alternate3,
            },
            OverlayArrow {
                board_rect: base_rect,
                from_col: 3,
                from_row: 6,
                to_col: 3,
                to_row: 4,
                color_rgba: [59, 130, 246, 190],
                phase: ArrowPhase::Alternate2,
            },
            OverlayArrow {
                board_rect: base_rect,
                from_col: 4,
                from_row: 6,
                to_col: 4,
                to_row: 4,
                color_rgba: [34, 211, 102, 232],
                phase: ArrowPhase::Finalized,
            },
        ];
        let bgra = render_arrows_bgra_animated(&arrows, &ArrowAnimState::settled());
        assert_eq!(bgra.len(), 320 * 320 * 4);
        for chunk in bgra.chunks_exact(4) {
            let (b, g, r, a) = (chunk[0], chunk[1], chunk[2], chunk[3]);
            assert!(b <= a && g <= a && r <= a);
        }

        // #3 midpoint (col 2.5 = x 100, row 5.5 = y 220): purple (B > G, R > G)
        let i3 = (220 * 320 + 100) * 4;
        assert!(bgra[i3 + 3] > 90 && bgra[i3] > bgra[i3 + 1] && bgra[i3 + 2] > bgra[i3 + 1]);

        // #2 midpoint (col 3.5 = x 140, row 5.5 = y 220): royal blue (B > R and B > G)
        let i2 = (220 * 320 + 140) * 4;
        assert!(bgra[i2 + 3] > 120 && bgra[i2] > bgra[i2 + 2] && bgra[i2] > bgra[i2 + 1]);

        // #1 midpoint (col 4.5 = x 180, row 5.5 = y 220): emerald green (G > B and G > R)
        let i1 = (220 * 320 + 180) * 4;
        assert!(bgra[i1 + 3] > 180 && bgra[i1 + 1] > bgra[i1] && bgra[i1 + 1] > bgra[i1 + 2]);
    }

    #[cfg(windows)]
    #[test]
    fn win32_layered_overlay_creates_updates_excludes_from_capture_and_cleans_up() {
        let mut overlay = BoardOverlay::new();
        assert!(
            overlay.is_capture_excluded(),
            "WDA_EXCLUDEFROMCAPTURE should succeed on Windows 10/11 so BitBlt never captures our arrow"
        );
        // Transition Thinking -> Finalized -> Checkmate -> Clear to exercise animation timer & CachedDib!
        for phase in [
            ArrowPhase::Thinking,
            ArrowPhase::Finalized,
            ArrowPhase::Checkmate,
        ] {
            overlay.set_arrow(Some(OverlayArrow {
                board_rect: CaptureRect {
                    x: 40,
                    y: 40,
                    width: 240,
                    height: 240,
                },
                from_col: 4,
                from_row: 6,
                to_col: 4,
                to_row: 4,
                color_rgba: [34, 211, 102, 225],
                phase,
            }));
            std::thread::sleep(std::time::Duration::from_millis(45));
        }
        overlay.clear();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
