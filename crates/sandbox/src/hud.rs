//! What a tracked player holds down, as keys on the frame (bottom left): W over A S D, jump, crouch and walk, the two
//! mouse buttons. A key held is light with dark letters, a key up a dim box. A demo records no keys: the direction
//! keys are the way the player moves against their view (`nades-demo`).

use nades_control::scene::{BombSample, BombState, Input, KillEvent, RoundMeta, ScenePlayer, Side, bomb_at};
use nades_render::hud::{Rect, text, text_width};

pub const T_COLOR: [u8; 3] = [245, 175, 55];
pub const CT_COLOR: [u8; 3] = [85, 165, 250];
const T_TEXT: [u8; 3] = [255, 210, 115];
const CT_TEXT: [u8; 3] = [150, 205, 255];
const BOMB_RED: [u8; 3] = [245, 70, 65];
const DEFUSED_COLOR: [u8; 3] = [80, 220, 145];
const EXPLODED_COLOR: [u8; 3] = [245, 145, 55];
const WHITE: [u8; 3] = [240, 240, 240];
const MUTED: [u8; 3] = [145, 152, 165];
const PILL_BG: [u8; 3] = [10, 12, 16];
const BLIND_BG: [u8; 3] = [255, 242, 130];
const BLIND_FG: [u8; 3] = [20, 20, 20];
const WEAPON_BG: [u8; 3] = [46, 54, 70];
const WEAPON_FG: [u8; 3] = [218, 228, 242];
const HS_BG: [u8; 3] = [212, 52, 48];
const SMOKE_BG: [u8; 3] = [172, 184, 200];
const SMOKE_FG: [u8; 3] = [16, 20, 26];
const WALL_BG: [u8; 3] = [225, 128, 48];
const WALL_FG: [u8; 3] = [18, 18, 18];
const DEFUSE_CYAN: [u8; 3] = [65, 215, 240];
const DEFUSE_LATE: [u8; 3] = [245, 95, 65];
const TRACK_BG: [u8; 3] = [28, 34, 44];
const KIT_BG: [u8; 3] = [56, 198, 222];
const KIT_FG: [u8; 3] = [12, 20, 26];
// Matches `nades_scene::stage::nade_color` so utility dots stay consistent across 3D and HUD.
const UTIL_SMOKE: [u8; 3] = [217, 221, 227];
const UTIL_FLASH: [u8; 3] = [255, 227, 107];
const UTIL_HE: [u8; 3] = [255, 90, 79];
const UTIL_MOLLY: [u8; 3] = [255, 138, 42];
const UTIL_DECOY: [u8; 3] = [154, 166, 178];

/// How long a kill stays visible in the top-right killfeed (seconds).
pub const KILLFEED_HOLD_SECONDS: f64 = 5.0;
/// Fade-out duration at the tail of [`KILLFEED_HOLD_SECONDS`].
const KILLFEED_FADE_SECONDS: f64 = 0.7;
/// Maximum simultaneous rows in the top-right killfeed stack.
const MAX_KILLFEED_ROWS: usize = 5;

/// Remaining blind seconds below which CS2's flash-blind whiteout fades smoothly out to clear.
pub const FLASH_FADE_SECONDS: f32 = 1.8;

/// Computes the linear-space alpha (`0.0..=1.0`) for a full-screen CS2 flash-blind whiteout overlay
/// from remaining blind duration `flashed` (seconds).
///
/// Matches CS2's blind curve: fully opaque white (`1.0`) while remaining blind time is high
/// (`>= FLASH_FADE_SECONDS`), smoothly fading out over the final ~1.8 s. Uses a quadratic curve (`u²`)
/// because HUD quads blend in linear light onto an sRGB render target, producing a perceptually
/// smooth fade-out across mid-fade frames.
pub fn flash_blind_alpha(flashed: f32) -> f32 {
    if !flashed.is_finite() || flashed <= 0.0 {
        return 0.0;
    }
    if flashed >= FLASH_FADE_SECONDS {
        return 1.0;
    }
    let u = (flashed / FLASH_FADE_SECONDS).clamp(0.0, 1.0);
    u * u
}

/// Composites a full-screen white flash-blind overlay in first-person POV when `flashed > 0.0`.
/// Returns the applied alpha (`0.0` when nothing was emitted).
pub fn flash_whiteout(out: &mut Vec<Rect>, flashed: f32, size: (u32, u32)) -> f32 {
    let alpha = flash_blind_alpha(flashed);
    if alpha <= 0.001 || size.0 == 0 || size.1 == 0 {
        return 0.0;
    }
    out.push(Rect { at: [0.0, 0.0, size.0 as f32, size.1 as f32], color: [255, 255, 255], alpha });
    alpha
}

/// Geometry summary of the 2D circular sniper scope aperture for a frame of `size` pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScopeGeometry {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
    pub crosshair_thickness: f32,
}

/// Computes the centered circular aperture radius and hairline thickness for a sniper scope on `size`.
pub fn scope_geometry(size: (u32, u32)) -> ScopeGeometry {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let min_dim = w.min(h);
    let radius = (min_dim * 0.48).max(1.0);
    let u = unit(size);
    let crosshair_thickness = (1.25 * u).round().max(1.0);
    ScopeGeometry { cx: w * 0.5, cy: h * 0.5, radius, crosshair_thickness }
}

/// Draws CS2's 2D black circular sniper scope mask (full black surround, smooth anti-aliased inner lens rim,
/// and crisp thin black center crosshairs across the aperture) for `awp`, `ssg08`, `g3sg1`, and `scar20`.
pub fn sniper_scope(out: &mut Vec<Rect>, size: (u32, u32)) {
    if size.0 == 0 || size.1 == 0 {
        return;
    }
    let (w, h) = (size.0 as f32, size.1 as f32);
    let g = scope_geometry(size);
    let (cx, cy, r) = (g.cx, g.cy, g.radius);
    let black = [0, 0, 0];

    // Thin black center crosshairs spanning the circular aperture (drawn before rim mask so edges stay clean).
    let half_t = g.crosshair_thickness * 0.5;
    let hx0 = (cx - r).max(0.0);
    let hx1 = (cx + r).min(w);
    let hy0 = (cy - half_t).max(0.0);
    let hy1 = (cy + half_t).min(h);
    out.push(Rect { at: [hx0, hy0, hx1, hy1], color: black, alpha: 0.96 });

    let vx0 = (cx - half_t).max(0.0);
    let vx1 = (cx + half_t).min(w);
    let vy0 = (cy - r).max(0.0);
    let vy1 = (cy + r).min(h);
    out.push(Rect { at: [vx0, vy0, vx1, vy1], color: black, alpha: 0.96 });

    // Top and bottom solid black bars outside the circle's vertical span.
    let top_end = (cy - r).floor().clamp(0.0, h);
    let bot_start = (cy + r).ceil().clamp(0.0, h);
    if top_end > 0.0 {
        out.push(Rect { at: [0.0, 0.0, w, top_end], color: black, alpha: 1.0 });
    }
    if bot_start < h {
        out.push(Rect { at: [0.0, bot_start, w, h], color: black, alpha: 1.0 });
    }

    // 1-px scanline circular mask with a subtle dark inner lens vignette ring for a crisp, smooth aperture.
    let rim_w = (r * 0.025).clamp(2.0, 8.0);
    let r_inner = (r - rim_w).max(0.0);
    let r2 = r * r;
    let r_inner2 = r_inner * r_inner;
    let y0 = top_end as u32;
    let y1 = (bot_start as u32).min(size.1);
    for y in y0..y1 {
        let yf = y as f32;
        let dy = (yf + 0.5) - cy;
        let dy2 = dy * dy;
        if dy2 >= r2 {
            out.push(Rect { at: [0.0, yf, w, yf + 1.0], color: black, alpha: 1.0 });
            continue;
        }
        let dx = (r2 - dy2).sqrt();
        let left_x = (cx - dx).clamp(0.0, w);
        let right_x = (cx + dx).clamp(0.0, w);
        if left_x > 0.0 {
            out.push(Rect { at: [0.0, yf, left_x, yf + 1.0], color: black, alpha: 1.0 });
        }
        if right_x < w {
            out.push(Rect { at: [right_x, yf, w, yf + 1.0], color: black, alpha: 1.0 });
        }
        // Subtle inner shadow ring along the scope bevel.
        let inner_dx = (r_inner2 - dy2).max(0.0).sqrt();
        let inner_left = (cx - inner_dx).clamp(left_x, w);
        let inner_right = (cx + inner_dx).clamp(0.0, right_x);
        if inner_left > left_x + 0.25 {
            out.push(Rect { at: [left_x, yf, inner_left, yf + 1.0], color: black, alpha: 0.42 });
        }
        if right_x > inner_right + 0.25 {
            out.push(Rect { at: [inner_right, yf, right_x, yf + 1.0], color: black, alpha: 0.42 });
        }
    }
}

/// The keys' cells, in key widths from the block's left and rows from its top, and how wide each is.
const KEYS: [(Input, &str, f32, f32, f32); 9] = [
    (Input::Forward, "W", 1.0, 0.0, 1.0),
    (Input::Left, "A", 0.0, 1.0, 1.0),
    (Input::Back, "S", 1.0, 1.0, 1.0),
    (Input::Right, "D", 2.0, 1.0, 1.0),
    (Input::Jump, "JUMP", 3.4, 0.0, 2.2),
    (Input::Crouch, "DUCK", 3.4, 1.0, 2.2),
    (Input::Walk, "WALK", 5.7, 1.0, 2.2),
    (Input::Attack, "M1", 8.3, 0.0, 1.5),
    (Input::Attack2, "M2", 9.9, 0.0, 1.5),
];

/// A frame's unit: a pixel of a 720-row frame.
fn unit(size: (u32, u32)) -> f32 {
    (size.1 as f32 / 720.0).max(0.5)
}

/// The keys for a frame `size` pixels across, those in `held` lit.
pub fn keys(held: &[Input], size: (u32, u32)) -> Vec<Rect> {
    let u = unit(size);
    let (key, gap, dot) = (34.0 * u, 4.0 * u, (2.0 * u).round().max(1.0));
    let (left, top) = (28.0 * u, size.1 as f32 - 28.0 * u - 2.0 * key - gap);
    let mut rects = Vec::new();
    for (input, name, column, row, width) in KEYS {
        let on = held.contains(&input);
        let (x, y) = (left + column * (key + gap), top + row * (key + gap));
        let w = width * key;
        rects.push(Rect { at: [x, y, x + w, y + key], color: if on { [245, 245, 245] } else { [0, 0, 0] }, alpha: if on { 0.95 } else { 0.68 } });
        let at = ((x + (w - text_width(name, dot)) / 2.0).round(), (y + (key - 7.0 * dot) / 2.0).round());
        text(&mut rects, name, at, dot, if on { [20, 20, 20] } else { [225, 225, 225] }, if on { 1.0 } else { 0.9 });
    }
    rects
}

/// A line of text at the frame's top left, on a dim strip.
pub fn label(out: &mut Vec<Rect>, line: &str, size: (u32, u32)) {
    let u = unit(size);
    let dot = (2.0 * u).round().max(1.0);
    let (x, y, pad) = (28.0 * u, 24.0 * u, 7.0 * u);
    out.push(Rect { at: [x - pad, y - pad, x + text_width(line, dot) + pad, y + 7.0 * dot + pad], color: [0, 0, 0], alpha: 0.68 });
    text(out, line, (x, y), dot, [240, 240, 240], 0.95);
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    s.trim().chars().take(max_chars).collect()
}

fn format_clock(seconds: f64) -> String {
    let total = seconds.max(0.0).ceil() as u32;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Top-center compact round HUD pill: round number, live round / bomb countdown clock (or `DEFUSED` / `EXPLODED`
/// status from `bomb` at `t`), and T vs CT scores/alive counts. Returns the placed bounding rect `[x0, y0, x1, y1]`
/// when drawn so projected overlays can avoid colliding with it.
pub fn round_pill(out: &mut Vec<Rect>, round: Option<&RoundMeta>, players: &[ScenePlayer], bomb: &[BombSample], t: f64, size: (u32, u32)) -> Option<[f32; 4]> {
    if round.is_none() && players.is_empty() && bomb.is_empty() {
        return None;
    }
    let (mut t_alive, mut ct_alive) = (0u32, 0u32);
    for p in players {
        if p.at(t).is_some_and(|s| s.alive) {
            match p.side {
                Side::T => t_alive += 1,
                Side::Ct => ct_alive += 1,
            }
        }
    }
    let has_players = !players.is_empty();
    let t_team = round.and_then(|r| r.t_team.as_deref()).map(|s| truncate_label(s, 14)).filter(|s| !s.is_empty());
    let ct_team = round.and_then(|r| r.ct_team.as_deref()).map(|s| truncate_label(s, 14)).filter(|s| !s.is_empty());
    let t_score = round.and_then(|r| r.t_score);
    let ct_score = round.and_then(|r| r.ct_score);

    let t_part = match (t_team, t_score, has_players.then_some(t_alive)) {
        (Some(tm), Some(sc), Some(al)) => Some(format!("{tm} {sc} ({al})")),
        (None, Some(sc), Some(al)) => Some(format!("T {sc} ({al})")),
        (Some(tm), Some(sc), None) => Some(format!("{tm} {sc}")),
        (None, Some(sc), None) => Some(format!("T {sc}")),
        (Some(tm), None, Some(al)) => Some(format!("{tm} {al}")),
        (None, None, Some(al)) => Some(format!("T {al}")),
        (Some(tm), None, None) => Some(tm),
        (None, None, None) => None,
    };
    let ct_part = match (ct_team, ct_score, has_players.then_some(ct_alive)) {
        (Some(tm), Some(sc), Some(al)) => Some(format!("({al}) {sc} {tm}")),
        (None, Some(sc), Some(al)) => Some(format!("({al}) {sc} CT")),
        (Some(tm), Some(sc), None) => Some(format!("{sc} {tm}")),
        (None, Some(sc), None) => Some(format!("{sc} CT")),
        (Some(tm), None, Some(al)) => Some(format!("{al} {tm}")),
        (None, None, Some(al)) => Some(format!("CT {al}")),
        (Some(tm), None, None) => Some(tm),
        (None, None, None) => None,
    };

    let bomb_state = bomb_at(bomb, t).map(|b| b.state);
    let (center_text, center_color, center_accent) = match bomb_state {
        Some(BombState::Defused) => {
            let prefix = round.and_then(|r| r.number).map(|n| format!("R{n}  ")).unwrap_or_default();
            (format!("{prefix}DEFUSED"), DEFUSED_COLOR, DEFUSED_COLOR)
        }
        Some(BombState::Exploded) => {
            let prefix = round.and_then(|r| r.number).map(|n| format!("R{n}  ")).unwrap_or_default();
            (format!("{prefix}EXPLODED"), EXPLODED_COLOR, EXPLODED_COLOR)
        }
        _ => {
            if let Some(r) = round {
                let prefix = r.number.map(|n| format!("R{n}  ")).unwrap_or_default();
                if let Some(bomb_rem) = r.bomb_remaining(t) {
                    let pulse = 0.5 + 0.5 * (t * std::f64::consts::TAU * 1.5).sin() as f32;
                    let col = [
                        (225.0 + 30.0 * pulse).round() as u8,
                        (55.0 + 55.0 * pulse).round() as u8,
                        (50.0 + 45.0 * pulse).round() as u8,
                    ];
                    (format!("{prefix}BOMB {}", format_clock(bomb_rem)), col, BOMB_RED)
                } else {
                    (format!("{prefix}{}", format_clock(r.round_remaining(t))), WHITE, [80, 86, 98])
                }
            } else {
                (format!("{:.1}S", t.max(0.0)), WHITE, [80, 86, 98])
            }
        }
    };

    let mut segments: Vec<(String, [u8; 3], [u8; 3])> = Vec::with_capacity(3);
    if let Some(tp) = t_part {
        segments.push((tp, T_COLOR, T_COLOR));
    }
    segments.push((center_text, center_color, center_accent));
    if let Some(cp) = ct_part {
        segments.push((cp, CT_COLOR, CT_COLOR));
    }

    let u = unit(size);
    let dot = (2.0 * u).round().max(1.0);
    let pad_x = (12.0 * u).round();
    let pad_y = (7.0 * u).round();
    let sep_gap = (10.0 * u).round();
    let sep_w = (1.5 * u).round().max(1.0);
    let accent_h = (2.0 * u).round().max(1.0);

    let widths: Vec<f32> = segments.iter().map(|(s, _, _)| text_width(s, dot)).collect();
    let total_inner: f32 = widths.iter().sum::<f32>() + (segments.len().saturating_sub(1) as f32) * (2.0 * sep_gap + sep_w);
    let total_w = total_inner + 2.0 * pad_x;
    let pill_h = 7.0 * dot + 2.0 * pad_y + accent_h;
    let x0 = ((size.0 as f32 - total_w) * 0.5).round().max(8.0 * u);
    let y0 = (14.0 * u).round();

    out.push(Rect { at: [x0, y0, x0 + total_w, y0 + pill_h], color: PILL_BG, alpha: 0.78 });

    let mut cursor = x0 + pad_x;
    for (i, ((seg_text, fg, accent), &w)) in segments.iter().zip(&widths).enumerate() {
        let seg_left = if i == 0 { x0 } else { cursor - sep_gap };
        let seg_right = if i + 1 == segments.len() { x0 + total_w } else { cursor + w + sep_gap };
        out.push(Rect { at: [seg_left, y0 + pill_h - accent_h, seg_right, y0 + pill_h], color: *accent, alpha: 0.9 });
        text(out, seg_text, (cursor.round(), (y0 + pad_y).round()), dot, *fg, 0.98);
        cursor += w;
        if i + 1 < segments.len() {
            cursor += sep_gap;
            out.push(Rect { at: [cursor, y0 + pad_y * 0.7, cursor + sep_w, y0 + pill_h - accent_h - pad_y * 0.7], color: MUTED, alpha: 0.35 });
            cursor += sep_w + sep_gap;
        }
    }
    Some([x0, y0, x0 + total_w, y0 + pill_h])
}

/// Exact bottom Y pixel coordinate of [`round_pill`] at `size`, so elements anchored beneath it never collide across rounding steps.
fn round_pill_bottom(size: (u32, u32)) -> f32 {
    let u = unit(size);
    let dot = (2.0 * u).round().max(1.0);
    let pad_y = (7.0 * u).round();
    let accent_h = (2.0 * u).round().max(1.0);
    (14.0 * u).round() + 7.0 * dot + 2.0 * pad_y + accent_h
}

/// Top-center active defuse progress bar/pill directly under `round_pill` while a CT is sticking a defuse
/// (`DEFUSING 0:04` + progress bar fill). Returns the pill's screen bounding box `[x0, y0, x1, y1]` when drawn.
pub fn defuse_bar(out: &mut Vec<Rect>, round: Option<&RoundMeta>, bomb: &[BombSample], t: f64, size: (u32, u32)) -> Option<[f32; 4]> {
    let sample = bomb_at(bomb, t)?;
    if !sample.is_defusing() {
        return None;
    }
    let len = sample.defuse_length.unwrap_or(10.0).max(0.1);
    let rem = sample.defuse_remaining.unwrap_or(len).clamp(0.0, len);
    let progress = ((len - rem) / len).clamp(0.0, 1.0) as f32;
    let has_kit = len <= 5.5;
    let no_time = round.and_then(|r| r.bomb_remaining(t)).is_some_and(|b_rem| b_rem + 0.05 < rem);
    let accent = if no_time { DEFUSE_LATE } else { DEFUSE_CYAN };

    let u = unit(size);
    let dot = (1.7 * u).round().max(1.0);
    let badge_dot = (1.3 * u).round().max(1.0);
    let pad_x = (10.0 * u).round();
    let pad_y = (5.0 * u).round();
    let accent_w = (3.0 * u).round().max(2.0);
    let bar_h = (5.0 * u).round().max(3.0);
    let bar_gap = (5.0 * u).round();
    let elem_gap = (7.0 * u).round();
    let badge_pad_x = (4.0 * u).round();
    let badge_pad_y = (2.0 * u).round();

    let status_text = format!("DEFUSING {}", format_clock(rem));
    let badge_text = if has_kit { "KIT" } else { "10S" };
    let status_w = text_width(&status_text, dot);
    let badge_w = text_width(badge_text, badge_dot) + 2.0 * badge_pad_x;

    let raw_defuser = sample.defuser.as_deref().map(|s| truncate_label(s, 10)).filter(|s| !s.is_empty());
    let max_pill_w = (size.0 as f32 * 0.28).max(200.0 * u);
    let defuser = raw_defuser.filter(|name| {
        let w = accent_w + pad_x + text_width(name, dot) + elem_gap + status_w + elem_gap + badge_w + pad_x;
        w <= max_pill_w
    });
    let defuser_w = defuser.as_deref().map_or(0.0, |n| text_width(n, dot) + elem_gap);

    let inner_w = (defuser_w + status_w + elem_gap + badge_w).max(170.0 * u);
    let total_w = accent_w + pad_x + inner_w + pad_x;
    let text_h = 7.0 * dot;
    let pill_h = pad_y + text_h + bar_gap + bar_h + pad_y;
    let x0 = ((size.0 as f32 - total_w) * 0.5).round().max(8.0 * u);
    // Sits cleanly 4u below round_pill at every resolution.
    let y0 = (round_pill_bottom(size) + (4.0 * u).round().max(2.0)).round();
    let x1 = x0 + total_w;
    let y1 = y0 + pill_h;

    out.push(Rect { at: [x0, y0, x1, y1], color: PILL_BG, alpha: 0.86 });
    out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: accent, alpha: 0.98 });

    let text_y = (y0 + pad_y).round();
    let mut cursor = (x0 + accent_w + pad_x).round();
    if let Some(name) = defuser.as_deref() {
        text(out, name, (cursor, text_y), dot, CT_TEXT, 0.98);
        cursor = (cursor + text_width(name, dot) + elem_gap).round();
    }
    text(out, &status_text, (cursor, text_y), dot, if no_time { DEFUSE_LATE } else { WHITE }, 0.98);

    let badge_h = 7.0 * badge_dot + 2.0 * badge_pad_y;
    let bx0 = (x1 - pad_x - badge_w).round();
    let by0 = (text_y + (text_h - badge_h) * 0.5).round();
    let (badge_bg, badge_fg) = if has_kit { (KIT_BG, KIT_FG) } else { (WEAPON_BG, MUTED) };
    out.push(Rect { at: [bx0, by0, bx0 + badge_w, by0 + badge_h], color: badge_bg, alpha: 0.95 });
    text(out, badge_text, ((bx0 + badge_pad_x).round(), (by0 + badge_pad_y).round()), badge_dot, badge_fg, 1.0);

    let bar_x0 = (x0 + accent_w + pad_x).round();
    let bar_x1 = (x1 - pad_x).round();
    let bar_y0 = (text_y + text_h + bar_gap).round();
    let bar_y1 = bar_y0 + bar_h;
    out.push(Rect { at: [bar_x0, bar_y0, bar_x1, bar_y1], color: TRACK_BG, alpha: 0.92 });
    let fill_w = ((bar_x1 - bar_x0) * progress).round();
    if fill_w > 0.5 {
        out.push(Rect { at: [bar_x0, bar_y0, bar_x0 + fill_w, bar_y1], color: accent, alpha: 0.98 });
    }
    Some([x0, y0, x1, y1])
}

/// A projected 3D player nameplate to lay out on the frame.
#[derive(Debug, Clone)]
pub struct Nameplate {
    pub name: String,
    pub health: u8,
    pub side: Side,
    pub flashed: f32,
    pub weapon: Option<String>,
    pub screen_x: f32,
    pub screen_y: f32,
    pub depth: f32,
}

/// Draws compact projected player nameplates (`<NAME> <HP>`, optional `[WEAPON]` tag when `show_weapons` is true,
/// plus `BLIND` badge when flashed), vertically de-overlapped against each other and any `avoid` HUD rects.
/// Returns the placed bounding rects so later projected labels (such as 3D annotations) can avoid overlapping them.
pub fn nameplates(out: &mut Vec<Rect>, mut plates: Vec<Nameplate>, size: (u32, u32), show_weapons: bool, avoid: &[[f32; 4]]) -> Vec<[f32; 4]> {
    if plates.is_empty() {
        return Vec::new();
    }
    plates.sort_by(|a, b| a.depth.total_cmp(&b.depth).then_with(|| a.name.cmp(&b.name)));
    let u = unit(size);
    let dot = (1.7 * u).round().max(1.0);
    let pad_x = (6.0 * u).round();
    let pad_y = (4.0 * u).round();
    let accent_w = (3.0 * u).round().max(2.0);
    let gap_x = (4.0 * u).round();
    let gap_y = (3.0 * u).round();
    let badge_gap = (3.0 * u).round();
    let wbadge_gap = (5.0 * u).round();
    let wbadge_pad_x = (4.0 * u).round();
    let wbadge_pad_y = (2.0 * u).round();
    let pill_h = 7.0 * dot + 2.0 * pad_y;
    let margin_x = (12.0 * u).round();
    let top_margin = (52.0 * u).round();
    let bottom_margin = (size.1 as f32 - 14.0 * u).round().max(top_margin + pill_h);
    let frame_w = size.0 as f32;

    let mut placed: Vec<[f32; 4]> = Vec::with_capacity(plates.len() + avoid.len());
    placed.extend_from_slice(avoid);
    for plate in plates {
        let name = truncate_label(&plate.name, 12);
        let hp = format!("{}", plate.health);
        let name_w = text_width(&name, dot);
        let space_w = if name.is_empty() { 0.0 } else { 6.0 * dot };
        let hp_w = text_width(&hp, dot);
        let wtag = if show_weapons {
            plate.weapon.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(weapon_tag)
        } else {
            None
        };
        let wtag_w = wtag.as_deref().map_or(0.0, |t| text_width(t, dot) + 2.0 * wbadge_pad_x);
        let main_w = accent_w + pad_x + name_w + space_w + hp_w + if wtag.is_some() { wbadge_gap + wtag_w } else { 0.0 } + pad_x;
        let blinded = plate.flashed > 0.1;
        let blind_w = if blinded { text_width("BLIND", dot) + 2.0 * pad_x } else { 0.0 };
        let total_w = main_w + if blinded { badge_gap + blind_w } else { 0.0 };

        let x0 = (plate.screen_x - total_w * 0.5).clamp(margin_x, (frame_w - margin_x - total_w).max(margin_x)).round();
        let x1 = x0 + total_w;
        let mut y1 = plate.screen_y.clamp(top_margin + pill_h, bottom_margin).round();
        let mut y0 = y1 - pill_h;

        let overlaps = |a: [f32; 4], b: [f32; 4]| a[0] < b[2] + gap_x && a[2] > b[0] - gap_x && a[1] < b[3] + gap_y && a[3] > b[1] - gap_y;
        for _ in 0..16 {
            let cur = [x0, y0, x1, y1];
            let Some(hit) = placed.iter().copied().find(|&b| overlaps(cur, b)) else {
                break;
            };
            let up_y1 = (hit[1] - gap_y).round();
            let up_y0 = up_y1 - pill_h;
            if up_y0 >= top_margin {
                y0 = up_y0;
                y1 = up_y1;
            } else {
                let dn_y0 = (hit[3] + gap_y).round();
                let dn_y1 = dn_y0 + pill_h;
                if dn_y1 <= bottom_margin {
                    y0 = dn_y0;
                    y1 = dn_y1;
                } else {
                    break;
                }
            }
        }
        placed.push([x0, y0, x1, y1]);

        let (accent_col, name_col) = match plate.side {
            Side::T => (T_COLOR, T_TEXT),
            Side::Ct => (CT_COLOR, CT_TEXT),
        };
        let hp_col = if plate.health <= 25 { BOMB_RED } else { WHITE };

        // Main pill + left team bar
        out.push(Rect { at: [x0, y0, x0 + main_w, y1], color: PILL_BG, alpha: 0.76 });
        out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: accent_col, alpha: 0.96 });
        let text_y = (y0 + pad_y).round();
        let name_x = (x0 + accent_w + pad_x).round();
        if !name.is_empty() {
            text(out, &name, (name_x, text_y), dot, name_col, 0.98);
        }
        let hp_x = (name_x + name_w + space_w).round();
        text(out, &hp, (hp_x, text_y), dot, hp_col, 0.98);

        if let Some(tag) = wtag.as_deref() {
            let wx0 = (hp_x + hp_w + wbadge_gap).round();
            let wy0 = (text_y - wbadge_pad_y).max(y0 + 1.0);
            let wy1 = (text_y + 7.0 * dot + wbadge_pad_y).min(y1 - 1.0);
            out.push(Rect { at: [wx0, wy0, wx0 + wtag_w, wy1], color: WEAPON_BG, alpha: 0.94 });
            text(out, tag, ((wx0 + wbadge_pad_x).round(), text_y), dot, WEAPON_FG, 0.98);
        }

        if blinded {
            let bx0 = x0 + main_w + badge_gap;
            out.push(Rect { at: [bx0, y0, bx0 + blind_w, y1], color: BLIND_BG, alpha: 0.94 });
            text(out, "BLIND", ((bx0 + pad_x).round(), text_y), dot, BLIND_FG, 1.0);
        }
    }
    placed.split_off(avoid.len())
}

/// Compact broadcast-style team roster strips (left edge = T, right edge = CT), positioned cleanly below the
/// top-right killfeed (`y >= 204u`) and well above the bottom-left caption. Lists each alive player's HP, primary
/// weapon tag, colored utility dots, and CT defuse kit indicator (`KIT`). Returns the outer bounding boxes of
/// any drawn team strips so projected nameplates can avoid them.
pub fn team_rosters(out: &mut Vec<Rect>, players: &[ScenePlayer], t: f64, size: (u32, u32)) -> Vec<[f32; 4]> {
    if players.is_empty() || !t.is_finite() {
        return Vec::new();
    }
    struct RosterRow {
        name: String,
        health: u8,
        weapon: Option<String>,
        smokes: u8,
        flashes: u8,
        hes: u8,
        mollies: u8,
        decoys: u8,
        has_kit: bool,
        flashed: bool,
    }
    let mut t_rows: Vec<RosterRow> = Vec::with_capacity(5);
    let mut ct_rows: Vec<RosterRow> = Vec::with_capacity(5);
    for p in players {
        let Some(s) = p.at(t) else { continue };
        if !s.alive {
            continue;
        }
        let weapon = s
            .primary_weapon
            .as_deref()
            .or(s.weapon.as_deref())
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(weapon_tag);
        let row = RosterRow {
            name: truncate_label(&p.name, 10),
            health: s.health,
            weapon,
            smokes: s.utility.smokes,
            flashes: s.utility.flashes,
            hes: s.utility.hes,
            mollies: s.utility.mollies,
            decoys: s.utility.decoys,
            has_kit: s.utility.has_kit,
            flashed: s.flashed > 0.1,
        };
        match p.side {
            Side::T => t_rows.push(row),
            Side::Ct => ct_rows.push(row),
        }
    }
    if t_rows.is_empty() && ct_rows.is_empty() {
        return Vec::new();
    }

    let u = unit(size);
    let dot = (1.5 * u).round().max(1.0);
    let mini_dot = (1.2 * u).round().max(1.0);
    let accent_w = (3.0 * u).round().max(2.0);
    let pad_x = (7.0 * u).round();
    let pad_y = (5.0 * u).round();
    let hp_bar_h = (2.5 * u).round().max(2.0);
    let wpad_x = (4.0 * u).round();
    let wpad_y = (1.5 * u).round().max(1.0);
    let elem_gap = (6.0 * u).round();
    let util_sz = (8.0 * u).round().max(5.0);
    let util_gap = (4.0 * u).round().max(2.0);
    let text_h = 7.0 * dot;
    let bot_h = (7.0 * mini_dot + 2.0 * wpad_y).max(util_sz);
    let row_h = (pad_y + text_h + (5.0 * u).round() + bot_h + (4.0 * u).round() + hp_bar_h).round();
    let row_gap = (4.0 * u).round();
    let margin_x = (14.0 * u).round();
    let strip_w = (204.0 * u).round().min((size.0 as f32 * 0.22).round()).max(150.0 * u);
    // Anchored strictly below worst-case 5-row top-right killfeed (y ≈ 54..174u) and well above bottom-left caption.
    let start_y = (204.0 * u).round();
    let max_bottom = (size.1 as f32 - 58.0 * u).round();

    let draw_side = |out: &mut Vec<Rect>, rows: &[RosterRow], side: Side| -> Option<[f32; 4]> {
        let is_left = side == Side::T;
        let x0 = if is_left { margin_x } else { (size.0 as f32 - margin_x - strip_w).round().max(margin_x) };
        let x1 = x0 + strip_w;
        let (accent_col, name_col) = match side {
            Side::T => (T_COLOR, T_TEXT),
            Side::Ct => (CT_COLOR, CT_TEXT),
        };
        let inner_x0 = if is_left { x0 + accent_w + pad_x } else { x0 + pad_x };
        let inner_x1 = if is_left { x1 - pad_x } else { x1 - accent_w - pad_x };
        let bar_x0 = if is_left { x0 + accent_w } else { x0 };
        let bar_x1 = if is_left { x1 } else { x1 - accent_w };

        let mut y = start_y;
        let mut drawn_bottom = start_y;
        for row in rows {
            let y0 = y;
            let y1 = y0 + row_h;
            if y1 > max_bottom {
                break;
            }
            drawn_bottom = y1;
            // Background + outer team accent bar.
            out.push(Rect { at: [x0, y0, x1, y1], color: PILL_BG, alpha: 0.78 });
            if is_left {
                out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: accent_col, alpha: 0.96 });
            } else {
                out.push(Rect { at: [x1 - accent_w, y0, x1, y1], color: accent_col, alpha: 0.96 });
            }

            // Bottom HP progress bar.
            let hp_y0 = y1 - hp_bar_h;
            out.push(Rect { at: [bar_x0, hp_y0, bar_x1, y1], color: TRACK_BG, alpha: 0.85 });
            let frac = (f32::from(row.health) / 100.0).clamp(0.0, 1.0);
            let fill_w = ((bar_x1 - bar_x0) * frac).round();
            let hp_bar_col = if row.health <= 25 { BOMB_RED } else { accent_col };
            if fill_w > 0.5 {
                if is_left {
                    out.push(Rect { at: [bar_x0, hp_y0, bar_x0 + fill_w, y1], color: hp_bar_col, alpha: 0.92 });
                } else {
                    out.push(Rect { at: [bar_x1 - fill_w, hp_y0, bar_x1, y1], color: hp_bar_col, alpha: 0.92 });
                }
            }

            // Top sub-row: HP, player name, and primary weapon badge.
            let top_y = (y0 + pad_y).round();
            let hp_str = format!("{}", row.health);
            let hp_w = text_width(&hp_str, dot);
            let hp_slot_w = text_width("100", dot).max(hp_w);
            let hp_col = if row.health <= 25 { BOMB_RED } else { WHITE };
            let w_badge_w = row.weapon.as_deref().map_or(0.0, |w| text_width(w, mini_dot) + 2.0 * wpad_x);
            let avail_name_w = (inner_x1 - inner_x0 - hp_slot_w - elem_gap - if w_badge_w > 0.0 { w_badge_w + elem_gap } else { 0.0 }).max(0.0);
            let mut disp_name = row.name.clone();
            while !disp_name.is_empty() && text_width(&disp_name, dot) > avail_name_w {
                disp_name.pop();
            }
            let disp_name_w = text_width(&disp_name, dot);

            let badge_h = 7.0 * mini_dot + 2.0 * wpad_y;
            let wby0 = (top_y + (text_h - badge_h) * 0.5).round();
            if is_left {
                text(out, &hp_str, (inner_x0.round(), top_y), dot, hp_col, 0.98);
                let nx = (inner_x0 + hp_slot_w + elem_gap).round();
                if !disp_name.is_empty() {
                    text(out, &disp_name, (nx, top_y), dot, name_col, 0.98);
                }
                if let Some(w) = row.weapon.as_deref() {
                    let wx0 = (inner_x1 - w_badge_w).round();
                    out.push(Rect { at: [wx0, wby0, wx0 + w_badge_w, wby0 + badge_h], color: WEAPON_BG, alpha: 0.94 });
                    text(out, w, ((wx0 + wpad_x).round(), (wby0 + wpad_y).round()), mini_dot, WEAPON_FG, 0.98);
                }
            } else {
                if let Some(w) = row.weapon.as_deref() {
                    let wx0 = inner_x0.round();
                    out.push(Rect { at: [wx0, wby0, wx0 + w_badge_w, wby0 + badge_h], color: WEAPON_BG, alpha: 0.94 });
                    text(out, w, ((wx0 + wpad_x).round(), (wby0 + wpad_y).round()), mini_dot, WEAPON_FG, 0.98);
                }
                let hx = (inner_x1 - hp_w).round();
                text(out, &hp_str, (hx, top_y), dot, hp_col, 0.98);
                if !disp_name.is_empty() {
                    let nx = (inner_x1 - hp_slot_w - elem_gap - disp_name_w).round();
                    text(out, &disp_name, (nx, top_y), dot, name_col, 0.98);
                }
            }

            // Bottom sub-row: colored utility dots + KIT badge + optional BLIND badge.
            let bot_y0 = (top_y + text_h + (5.0 * u).round()).round();
            let dot_y0 = (bot_y0 + (bot_h - util_sz) * 0.5).round();
            let mut dots: Vec<[u8; 3]> = Vec::with_capacity(6);
            for (count, col) in [(row.smokes, UTIL_SMOKE), (row.flashes, UTIL_FLASH), (row.hes, UTIL_HE), (row.mollies, UTIL_MOLLY), (row.decoys, UTIL_DECOY)] {
                dots.extend(std::iter::repeat_n(col, usize::from(count)));
            }

            let kit_w = if row.has_kit { text_width("KIT", mini_dot) + 2.0 * wpad_x } else { 0.0 };
            let blind_w = if row.flashed { text_width("BLIND", mini_dot) + 2.0 * wpad_x } else { 0.0 };
            let by0 = (bot_y0 + (bot_h - badge_h) * 0.5).round();

            if is_left {
                let mut cx = inner_x0.round();
                for col in &dots {
                    if cx + util_sz > inner_x1 {
                        break;
                    }
                    out.push(Rect { at: [cx, dot_y0, cx + util_sz, dot_y0 + util_sz], color: *col, alpha: 0.96 });
                    cx += util_sz + util_gap;
                }
                if row.has_kit && cx + kit_w <= inner_x1 {
                    if !dots.is_empty() {
                        cx += (2.0 * u).round();
                    }
                    out.push(Rect { at: [cx, by0, cx + kit_w, by0 + badge_h], color: KIT_BG, alpha: 0.95 });
                    text(out, "KIT", ((cx + wpad_x).round(), (by0 + wpad_y).round()), mini_dot, KIT_FG, 1.0);
                    cx += kit_w + util_gap;
                }
                if row.flashed && cx + blind_w <= inner_x1 {
                    out.push(Rect { at: [cx, by0, cx + blind_w, by0 + badge_h], color: BLIND_BG, alpha: 0.95 });
                    text(out, "BLIND", ((cx + wpad_x).round(), (by0 + wpad_y).round()), mini_dot, BLIND_FG, 1.0);
                }
            } else {
                let mut cx = inner_x1.round();
                if row.has_kit && cx - kit_w >= inner_x0 {
                    cx -= kit_w;
                    out.push(Rect { at: [cx, by0, cx + kit_w, by0 + badge_h], color: KIT_BG, alpha: 0.95 });
                    text(out, "KIT", ((cx + wpad_x).round(), (by0 + wpad_y).round()), mini_dot, KIT_FG, 1.0);
                    cx -= util_gap + (2.0 * u).round();
                }
                for col in dots.iter().rev() {
                    if cx - util_sz < inner_x0 {
                        break;
                    }
                    cx -= util_sz;
                    out.push(Rect { at: [cx, dot_y0, cx + util_sz, dot_y0 + util_sz], color: *col, alpha: 0.96 });
                    cx -= util_gap;
                }
                if row.flashed && cx - blind_w >= inner_x0 {
                    cx -= blind_w;
                    out.push(Rect { at: [cx, by0, cx + blind_w, by0 + badge_h], color: BLIND_BG, alpha: 0.95 });
                    text(out, "BLIND", ((cx + wpad_x).round(), (by0 + wpad_y).round()), mini_dot, BLIND_FG, 1.0);
                }
            }

            y = y1 + row_gap;
        }
        (drawn_bottom > start_y).then_some([x0, start_y, x1, drawn_bottom])
    };

    let mut bounds = Vec::with_capacity(2);
    if !t_rows.is_empty()
        && let Some(b) = draw_side(out, &t_rows, Side::T)
    {
        bounds.push(b);
    }
    if !ct_rows.is_empty()
        && let Some(b) = draw_side(out, &ct_rows, Side::Ct)
    {
        bounds.push(b);
    }
    bounds
}

/// Top-left compact spectator POV badge (`<NAME> <HP|DEAD> [<WEAPON>]` plus `BLIND` badge when flashed),
/// aligned vertically with [`round_pill`] so it never overlaps the center pill or bottom-left caption.
#[allow(clippy::too_many_arguments)]
pub fn spectate_badge(
    out: &mut Vec<Rect>,
    name: &str,
    side: Side,
    alive: bool,
    health: u8,
    weapon: Option<&str>,
    flashed: f32,
    size: (u32, u32),
) {
    let u = unit(size);
    let dot = (1.6 * u).round().max(1.0);
    let pad_x = (8.0 * u).round();
    let pad_y = (6.0 * u).round();
    let accent_w = (3.0 * u).round().max(2.0);
    let badge_gap = (4.0 * u).round();
    let space_w = 5.0 * dot;

    let clean_name = truncate_label(name, 14);
    let status = if alive { format!("{health}HP") } else { "DEAD".to_string() };
    let weapon_tag = weapon.filter(|w| alive && !w.is_empty()).map(|w| truncate_label(w, 10));

    let pov_w = text_width("POV", dot);
    let name_w = text_width(&clean_name, dot);
    let status_w = text_width(&status, dot);
    let weapon_w = weapon_tag.as_deref().map_or(0.0, |w| text_width(w, dot));

    let mut inner_w = pov_w + space_w + name_w + space_w + status_w;
    if weapon_tag.is_some() {
        inner_w += space_w + weapon_w;
    }
    let main_w = accent_w + pad_x + inner_w + pad_x;
    let blind_w = if alive && flashed > 0.1 { text_width("BLIND", dot) + 2.0 * pad_x } else { 0.0 };
    let total_w = main_w + if blind_w > 0.0 { badge_gap + blind_w } else { 0.0 };
    let pill_h = 7.0 * dot + 2.0 * pad_y;
    let x0 = (20.0 * u).round();
    // Stay aligned with top-center `round_pill` when there is clear horizontal margin; step below it on narrow frames.
    let round_pill_left = (size.0 as f32 * 0.25).max(x0 + 160.0 * u);
    let y0 = if x0 + total_w + 10.0 * u > round_pill_left {
        (52.0 * u).round()
    } else {
        (14.0 * u).round()
    };
    let y1 = y0 + pill_h;
    let text_y = (y0 + pad_y).round();

    let (accent_col, name_col) = match side {
        Side::T => (T_COLOR, T_TEXT),
        Side::Ct => (CT_COLOR, CT_TEXT),
    };
    let status_col = if !alive || health <= 25 { BOMB_RED } else { WHITE };

    out.push(Rect { at: [x0, y0, x0 + main_w, y1], color: PILL_BG, alpha: 0.78 });
    out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: accent_col, alpha: 0.96 });

    let mut cursor = (x0 + accent_w + pad_x).round();
    text(out, "POV", (cursor, text_y), dot, MUTED, 0.95);
    cursor += pov_w + space_w;
    if !clean_name.is_empty() {
        text(out, &clean_name, (cursor.round(), text_y), dot, name_col, 0.98);
        cursor += name_w + space_w;
    }
    text(out, &status, (cursor.round(), text_y), dot, status_col, 0.98);
    cursor += status_w;
    if let Some(w) = weapon_tag {
        cursor += space_w;
        text(out, &w, (cursor.round(), text_y), dot, MUTED, 0.95);
    }

    if blind_w > 0.0 {
        let bx0 = x0 + main_w + badge_gap;
        out.push(Rect { at: [bx0, y0, bx0 + blind_w, y1], color: BLIND_BG, alpha: 0.94 });
        text(out, "BLIND", ((bx0 + pad_x).round(), text_y), dot, BLIND_FG, 1.0);
    }
}

/// A projected 3D teaching annotation label to lay out on the frame.
#[derive(Debug, Clone)]
pub struct AnnotationLabel {
    pub text: String,
    pub color: [u8; 3],
    pub screen_x: f32,
    pub screen_y: f32,
    pub depth: f32,
}

/// Draws projected 3D annotation callout pills, avoiding collisions with `obstacles` (such as `round_pill`,
/// `nameplates`, and `caption`) and with each other. Returns the placed bounding rects.
pub fn annotation_labels(out: &mut Vec<Rect>, mut labels: Vec<AnnotationLabel>, obstacles: &[[f32; 4]], size: (u32, u32)) -> Vec<[f32; 4]> {
    if labels.is_empty() {
        return Vec::new();
    }
    labels.sort_by(|a, b| a.depth.total_cmp(&b.depth).then_with(|| a.text.cmp(&b.text)));
    let u = unit(size);
    let dot = (1.8 * u).round().max(1.0);
    let pad_x = (7.0 * u).round();
    let pad_y = (4.5 * u).round();
    let accent_w = (3.5 * u).round().max(2.0);
    let accent_h = (1.5 * u).round().max(1.0);
    let gap_x = (5.0 * u).round();
    let gap_y = (4.0 * u).round();
    let pill_h = 7.0 * dot + 2.0 * pad_y + accent_h;
    let margin_x = (12.0 * u).round();
    let top_margin = (14.0 * u).round();
    let bottom_margin = (size.1 as f32 - 14.0 * u).round().max(top_margin + pill_h);
    let max_y0 = (bottom_margin - pill_h).max(top_margin);
    let frame_w = size.0 as f32;

    let overlaps = |a: [f32; 4], b: [f32; 4]| a[0] < b[2] + gap_x && a[2] > b[0] - gap_x && a[1] < b[3] + gap_y && a[3] > b[1] - gap_y;

    let mut occupied: Vec<[f32; 4]> = obstacles.to_vec();
    let mut placed: Vec<[f32; 4]> = Vec::with_capacity(labels.len());

    for label in labels {
        let text_str = truncate_label(&label.text, 48);
        if text_str.is_empty() {
            continue;
        }
        let total_w = accent_w + pad_x + text_width(&text_str, dot) + pad_x;
        let x0 = (label.screen_x - total_w * 0.5).clamp(margin_x, (frame_w - margin_x - total_w).max(margin_x)).round();
        let x1 = x0 + total_w;
        let desired_y0 = (label.screen_y - pill_h * 0.5).clamp(top_margin, max_y0).round();

        let fits = |cand_y0: f32, occ: &[[f32; 4]]| {
            let rect = [x0, cand_y0, x1, cand_y0 + pill_h];
            cand_y0 >= top_margin && cand_y0 <= max_y0 && !occ.iter().any(|&b| overlaps(rect, b))
        };

        let y0 = if fits(desired_y0, &occupied) {
            desired_y0
        } else {
            // Search the closest non-overlapping vertical slot above or below every horizontally overlapping obstacle.
            let mut candidates: Vec<f32> = Vec::with_capacity(occupied.len() * 2 + 2);
            for &b in &occupied {
                if x0 < b[2] + gap_x && x1 > b[0] - gap_x {
                    candidates.push((b[3] + gap_y).round());
                    candidates.push((b[1] - gap_y - pill_h).round());
                }
            }
            candidates.push(top_margin);
            candidates.push(max_y0);
            candidates
                .into_iter()
                .filter(|&c| fits(c, &occupied))
                .min_by(|a, b| (a - desired_y0).abs().total_cmp(&(b - desired_y0).abs()))
                .unwrap_or(desired_y0)
        };
        let y1 = y0 + pill_h;
        let rect = [x0, y0, x1, y1];
        occupied.push(rect);
        placed.push(rect);

        out.push(Rect { at: [x0, y0, x1, y1], color: PILL_BG, alpha: 0.82 });
        out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: label.color, alpha: 0.98 });
        out.push(Rect { at: [x0, y1 - accent_h, x1, y1], color: label.color, alpha: 0.85 });
        text(out, &text_str, ((x0 + accent_w + pad_x).round(), (y0 + pad_y).round()), dot, WHITE, 0.98);
    }
    placed
}

/// Bottom-left translucent scenario caption pill. Returns its placed bounding rect when drawn.
pub fn caption(out: &mut Vec<Rect>, line: &str, size: (u32, u32)) -> Option<[f32; 4]> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let u = unit(size);
    let mut dot = (1.8 * u).round().max(1.0);
    let max_text_w = size.0 as f32 * 0.72;
    if text_width(trimmed, dot) > max_text_w && dot > 1.0 {
        dot = 1.0;
    }
    let pad_x = (10.0 * u).round();
    let pad_y = (6.0 * u).round();
    let accent_w = (3.0 * u).round().max(2.0);
    let w = accent_w + pad_x + text_width(trimmed, dot) + pad_x;
    let h = 7.0 * dot + 2.0 * pad_y;
    let x = (20.0 * u).round();
    let y = (size.1 as f32 - 18.0 * u - h).round().max(8.0 * u);

    out.push(Rect { at: [x, y, x + w, y + h], color: PILL_BG, alpha: 0.74 });
    out.push(Rect { at: [x, y, x + accent_w, y + h], color: [195, 202, 214], alpha: 0.85 });
    text(out, trimmed, ((x + accent_w + pad_x).round(), (y + pad_y).round()), dot, WHITE, 0.95);
    Some([x, y, x + w, y + h])
}

/// Crisp uppercase short weapon tag for killfeed pills (`AK47`, `M4A1-S`, `AWP`, `HE`, `MOLLY`, ...).
pub fn weapon_tag(weapon: &str) -> String {
    let lower = weapon.trim().to_ascii_lowercase();
    let base = lower.strip_prefix("weapon_").unwrap_or(&lower);
    let known = match base {
        "ak47" | "ak-47" => Some("AK47"),
        "m4a1_silencer" | "m4a1_silencer_off" | "m4a1-s" => Some("M4A1-S"),
        "m4a1" | "m4a4" => Some("M4A4"),
        "usp_silencer" | "usp_silencer_off" | "usp-s" => Some("USP-S"),
        "hkp2000" => Some("P2000"),
        "glock" => Some("GLOCK"),
        "deagle" => Some("DEAGLE"),
        "awp" => Some("AWP"),
        "ssg08" => Some("SSG08"),
        "galilar" => Some("GALIL"),
        "famas" => Some("FAMAS"),
        "aug" => Some("AUG"),
        "sg556" => Some("SG553"),
        "mp9" => Some("MP9"),
        "mac10" => Some("MAC10"),
        "mp7" => Some("MP7"),
        "mp5sd" => Some("MP5"),
        "ump45" => Some("UMP45"),
        "p90" => Some("P90"),
        "bizon" => Some("BIZON"),
        "p250" => Some("P250"),
        "tec9" => Some("TEC9"),
        "fiveseven" => Some("5-7"),
        "cz75a" => Some("CZ75"),
        "elite" => Some("DUALS"),
        "revolver" => Some("R8"),
        "xm1014" => Some("XM1014"),
        "mag7" => Some("MAG7"),
        "nova" => Some("NOVA"),
        "sawedoff" => Some("SAWED"),
        "m249" => Some("M249"),
        "negev" => Some("NEGEV"),
        "scar20" => Some("SCAR20"),
        "g3sg1" => Some("G3SG1"),
        "taser" => Some("ZEUS"),
        "hegrenade" => Some("HE"),
        "inferno" | "molotov" => Some("MOLLY"),
        "incgrenade" | "incendiary" => Some("INC"),
        "flashbang" => Some("FLASH"),
        "smokegrenade" => Some("SMOKE"),
        "decoy" => Some("DECOY"),
        "planted_c4" | "c4" => Some("C4"),
        "world" | "worldent" => Some("WORLD"),
        s if s.starts_with("knife") || s.starts_with("bayonet") => Some("KNIFE"),
        _ => None,
    };
    if let Some(tag) = known {
        tag.to_string()
    } else {
        base.replace('_', "-").to_ascii_uppercase().chars().take(8).collect()
    }
}

/// Top-right compact killfeed stack (auto-expiring after [`KILLFEED_HOLD_SECONDS`], up to 5 rows):
/// `<ATTACKER> [WEAPON] [HS] [SMOKE] [FLASH] [WALL] <VICTIM>` with team colors.
/// Anchored cleanly top-right below `round_pill` so it never collides with the top-center pill,
/// future top-center defuse bar, or future mid-right roster strips.
pub fn killfeed(out: &mut Vec<Rect>, kills: &[KillEvent], t: f64, size: (u32, u32)) {
    if kills.is_empty() || !t.is_finite() {
        return;
    }
    let active: Vec<&KillEvent> = kills
        .iter()
        .filter(|k| k.t <= t && (t - k.t) <= KILLFEED_HOLD_SECONDS)
        .collect();
    if active.is_empty() {
        return;
    }
    let visible = if active.len() > MAX_KILLFEED_ROWS {
        &active[active.len() - MAX_KILLFEED_ROWS..]
    } else {
        &active[..]
    };

    let u = unit(size);
    let dot = (1.6 * u).round().max(1.0);
    let pad_x = (7.0 * u).round();
    let pad_y = (4.0 * u).round();
    let badge_pad_x = (4.0 * u).round();
    let badge_pad_y = (2.0 * u).round();
    let elem_gap = (6.0 * u).round();
    let badge_gap = (3.0 * u).round();
    let accent_w = (3.0 * u).round().max(2.0);
    let row_h = 7.0 * dot + 2.0 * pad_y;
    let row_gap = (4.0 * u).round();
    let right_edge = (size.0 as f32 - 16.0 * u).round();
    // Placed cleanly below top-center round_pill (y ≈ 14..46 * u) so long rows never touch it.
    let mut y = (54.0 * u).round();
    let max_row_w = (size.0 as f32 * 0.46).max(160.0 * u);

    let side_text = |s: Option<Side>| match s {
        Some(Side::T) => T_TEXT,
        Some(Side::Ct) => CT_TEXT,
        None => WHITE,
    };
    let side_accent = |s: Option<Side>| match s {
        Some(Side::T) => T_COLOR,
        Some(Side::Ct) => CT_COLOR,
        None => MUTED,
    };

    for k in visible {
        let age = (t - k.t).max(0.0);
        let remaining = (KILLFEED_HOLD_SECONDS - age).max(0.0);
        let fade = if remaining < KILLFEED_FADE_SECONDS {
            (remaining / KILLFEED_FADE_SECONDS).clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        if fade <= 0.02 {
            continue;
        }

        let wtag = weapon_tag(&k.weapon);
        let mut badges: Vec<(&str, [u8; 3], [u8; 3])> = Vec::with_capacity(5);
        badges.push((&wtag, WEAPON_BG, WHITE));
        if k.headshot {
            badges.push(("HS", HS_BG, WHITE));
        }
        if k.thrusmoke {
            badges.push(("SMOKE", SMOKE_BG, SMOKE_FG));
        }
        if k.assisted_flash {
            badges.push(("FLASH", BLIND_BG, BLIND_FG));
        }
        if k.penetrated {
            badges.push(("WALL", WALL_BG, WALL_FG));
        }

        let badge_widths: Vec<f32> = badges.iter().map(|(label, _, _)| text_width(label, dot) + 2.0 * badge_pad_x).collect();
        let badges_total_w: f32 = badge_widths.iter().sum::<f32>() + (badges.len().saturating_sub(1) as f32) * badge_gap;

        let raw_attacker = k.attacker.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mut name_cap = 12usize;
        let (attacker_str, victim_str) = loop {
            let att = raw_attacker.map(|s| truncate_label(s, name_cap));
            let vic = truncate_label(&k.victim, name_cap);
            let att_w = att.as_deref().map_or(0.0, |s| text_width(s, dot) + elem_gap);
            let vic_w = text_width(&vic, dot);
            let row_w = accent_w + pad_x + att_w + badges_total_w + elem_gap + vic_w + pad_x;
            if row_w <= max_row_w || name_cap <= 6 {
                break (att, vic);
            }
            name_cap -= 2;
        };

        let att_w = attacker_str.as_deref().map_or(0.0, |s| text_width(s, dot));
        let vic_w = text_width(&victim_str, dot);
        let row_w = accent_w
            + pad_x
            + if attacker_str.is_some() { att_w + elem_gap } else { 0.0 }
            + badges_total_w
            + elem_gap
            + vic_w
            + pad_x;
        let x0 = (right_edge - row_w).round().max(8.0 * u);
        let x1 = x0 + row_w;
        let y0 = y;
        let y1 = y0 + row_h;
        if y1 > size.1 as f32 - 8.0 * u {
            break;
        }

        // Row pill + left attacker team accent bar.
        out.push(Rect { at: [x0, y0, x1, y1], color: PILL_BG, alpha: 0.80 * fade });
        out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: side_accent(k.attacker_side), alpha: 0.96 * fade });

        let text_y = (y0 + pad_y).round();
        let mut cursor = x0 + accent_w + pad_x;
        if let Some(att) = attacker_str.as_deref() {
            text(out, att, (cursor.round(), text_y), dot, side_text(k.attacker_side), 0.98 * fade);
            cursor += att_w + elem_gap;
        }

        let badge_y0 = (text_y - badge_pad_y).max(y0 + 1.0);
        let badge_y1 = (text_y + 7.0 * dot + badge_pad_y).min(y1 - 1.0);
        for (i, ((label, bg, fg), &bw)) in badges.iter().zip(&badge_widths).enumerate() {
            let bx0 = cursor.round();
            out.push(Rect { at: [bx0, badge_y0, bx0 + bw, badge_y1], color: *bg, alpha: 0.92 * fade });
            text(out, label, ((bx0 + badge_pad_x).round(), text_y), dot, *fg, 0.98 * fade);
            cursor += bw;
            if i + 1 < badges.len() {
                cursor += badge_gap;
            }
        }

        cursor += elem_gap;
        text(out, &victim_str, (cursor.round(), text_y), dot, side_text(k.victim_side), 0.98 * fade);
        y = y1 + row_gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_key_is_lit_and_every_key_stays_on_the_frame() {
        let size = (1280, 720);
        let up = keys(&[], size);
        let held = keys(&[Input::Forward, Input::Jump], size);
        // a box a key, in the same places either way; W's and JUMP's lit
        let boxes = |rects: &[Rect]| rects.iter().filter(|r| r.at[3] - r.at[1] > 30.0).copied().collect::<Vec<_>>();
        let (up, held) = (boxes(&up), boxes(&held));
        assert_eq!((up.len(), held.len()), (9, 9));
        assert!(up.iter().all(|r| r.color == [0, 0, 0]));
        let lit: Vec<usize> = held.iter().enumerate().filter(|(_, r)| r.color == [245, 245, 245]).map(|(k, _)| k).collect();
        assert_eq!(lit, [0, 4]);
        assert!(held.iter().zip(&up).all(|(a, b)| a.at == b.at));
        assert!(held.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));
    }

    #[test]
    fn tactical_hud_draws_round_pill_deoverlapped_nameplates_and_caption() {
        let size = (1280, 720);
        let round = RoundMeta {
            number: Some(18),
            clock_offset: 30.0,
            round_time: 115.0,
            bomb_planted_at: Some(20.0),
            bomb_timer: 40.0,
            t_score: Some(8),
            ct_score: Some(9),
            t_team: Some("Spirit".into()),
            ct_team: Some("G2".into()),
            label: Some("Nuke Outside Split".into()),
        };
        let mut rects = Vec::new();
        round_pill(&mut rects, Some(&round), &[], &[], 25.0, size);
        assert!(!rects.is_empty());
        assert!(rects.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));

        // Two overlapping nameplates at the exact same screen point must de-overlap vertically
        let mut plate_rects = Vec::new();
        nameplates(
            &mut plate_rects,
            vec![
                Nameplate { name: "donk".into(), health: 100, side: Side::T, flashed: 1.5, weapon: Some("ak47".into()), screen_x: 640.0, screen_y: 360.0, depth: 5.0 },
                Nameplate { name: "huNter-".into(), health: 22, side: Side::Ct, flashed: 0.0, weapon: Some("m4a1_silencer".into()), screen_x: 640.0, screen_y: 360.0, depth: 8.0 },
            ],
            size,
            true,
            &[],
        );
        let bgs: Vec<&Rect> = plate_rects.iter().filter(|r| r.color == PILL_BG).collect();
        assert_eq!(bgs.len(), 2);
        assert!(bgs[0].at[1] >= bgs[1].at[3] || bgs[1].at[1] >= bgs[0].at[3], "overlapping pills must separate vertically: {bgs:?}");
        assert!(plate_rects.iter().any(|r| r.color == BLIND_BG), "flashed player gets a BLIND badge");

        let mut cap = Vec::new();
        caption(&mut cap, round.label.as_deref().unwrap(), size);
        assert!(!cap.is_empty());
        assert!(cap.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));

        let mut badge = Vec::new();
        spectate_badge(&mut badge, "m0NESY", Side::Ct, true, 100, Some("M4A1-S"), 1.2, size);
        assert!(!badge.is_empty());
        assert!(badge.iter().any(|r| r.color == CT_COLOR));
        assert!(badge.iter().any(|r| r.color == BLIND_BG));
        assert!(badge.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));
    }
    #[test]
    fn round_pill_reflects_defused_and_exploded_bomb_states() {
        let size = (1280, 720);
        let round = RoundMeta {
            number: Some(6),
            clock_offset: 80.0,
            round_time: 115.0,
            bomb_planted_at: Some(-5.0),
            bomb_timer: 40.0,
            t_score: Some(0),
            ct_score: Some(5),
            t_team: Some("Spirit".into()),
            ct_team: Some("Nemiga".into()),
            label: None,
        };
        let sample = |t: f64, state: BombState| BombSample { t, pos: [0.0; 3], state, carrier: None, site: Some("A".into()), defuser: None, defuse_length: None, defuse_remaining: None };
        let bomb = vec![sample(0.0, BombState::Planted), sample(10.0, BombState::Defused), sample(36.0, BombState::Exploded)];

        // While planted: red countdown accent is active.
        let mut planted = Vec::new();
        round_pill(&mut planted, Some(&round), &[], &bomb, 5.0, size);
        assert!(planted.iter().any(|r| r.color == BOMB_RED));
        assert!(!planted.iter().any(|r| r.color == DEFUSED_COLOR));

        // After defuse: displays DEFUSED with green/CT tint instead of red BOMB countdown.
        let mut defused = Vec::new();
        round_pill(&mut defused, Some(&round), &[], &bomb, 12.0, size);
        assert!(defused.iter().any(|r| r.color == DEFUSED_COLOR));
        assert!(!defused.iter().any(|r| r.color == BOMB_RED));
        assert!(defused.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));

        // After explosion: stops red BOMB countdown and shows EXPLODED status.
        let mut exploded = Vec::new();
        round_pill(&mut exploded, Some(&round), &[], &bomb, 38.0, size);
        assert!(exploded.iter().any(|r| r.color == EXPLODED_COLOR));
        assert!(!exploded.iter().any(|r| r.color == BOMB_RED));
        assert!(exploded.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));
    }

    #[test]
    fn killfeed_stacks_top_right_expires_after_hold_and_clears_round_pill() {
        let size = (1280, 720);
        assert_eq!(weapon_tag("weapon_m4a1_silencer"), "M4A1-S");
        assert_eq!(weapon_tag("ak47"), "AK47");
        assert_eq!(weapon_tag("knife_karambit"), "KNIFE");
        assert_eq!(weapon_tag("hegrenade"), "HE");

        let mk = |t: f64, att: Option<&str>, vic: &str, weapon: &str, hs: bool, smoke: bool, flash: bool, wall: bool| KillEvent {
            t,
            attacker: att.map(str::to_string),
            attacker_side: att.map(|_| Side::T),
            victim: vic.into(),
            victim_side: Some(Side::Ct),
            weapon: weapon.into(),
            headshot: hs,
            thrusmoke: smoke,
            assisted_flash: flash,
            penetrated: wall,
        };
        let kills = vec![
            mk(1.0, Some("donk"), "NiKo", "ak47", true, true, true, true),
            mk(4.0, Some("sh1ro"), "m0NESY", "awp", false, false, false, false),
            mk(5.0, None, "huNter-", "planted_c4", false, false, false, false),
            mk(5.2, Some("chopper"), "malbsMd", "m4a1_silencer", true, false, false, false),
            mk(5.4, Some("magixx"), "Snax", "deagle", true, false, true, false),
            mk(5.6, Some("zont1x"), "HeavyGod", "mp9", false, true, false, false),
            mk(5.8, Some("donk"), "karrigan", "ak47", true, false, false, false),
        ];

        // At t = 2.0: only first kill is active, showing HS, SMOKE, FLASH, WALL badges.
        let mut r1 = Vec::new();
        killfeed(&mut r1, &kills, 2.0, size);
        let bgs1: Vec<&Rect> = r1.iter().filter(|r| r.color == PILL_BG).collect();
        assert_eq!(bgs1.len(), 1);
        assert!(r1.iter().any(|r| r.color == HS_BG));
        assert!(r1.iter().any(|r| r.color == SMOKE_BG));
        assert!(r1.iter().any(|r| r.color == BLIND_BG));
        assert!(r1.iter().any(|r| r.color == WALL_BG));
        assert!(r1.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 50.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));

        // Verify zero overlap with top-center round_pill.
        let mut pill = Vec::new();
        let round = RoundMeta { number: Some(9), t_team: Some("Natus Vincere".into()), ct_team: Some("FURIA".into()), t_score: Some(0), ct_score: Some(8), ..RoundMeta::default() };
        round_pill(&mut pill, Some(&round), &[], &[], 2.0, size);
        let pill_bg = pill.iter().find(|r| r.color == PILL_BG).unwrap();
        assert!(bgs1[0].at[1] > pill_bg.at[3], "killfeed must sit strictly below round_pill: kf={:?} pill={:?}", bgs1[0].at, pill_bg.at);

        // At t = 5.9: 7 kills happened within 5s, capped to MAX_KILLFEED_ROWS (5), strictly stacked vertically.
        let mut r2 = Vec::new();
        killfeed(&mut r2, &kills, 5.9, size);
        let bgs2: Vec<&Rect> = r2.iter().filter(|r| r.color == PILL_BG).collect();
        assert_eq!(bgs2.len(), MAX_KILLFEED_ROWS);
        assert!(bgs2.windows(2).all(|w| w[1].at[1] > w[0].at[3]), "killfeed rows stack without overlap");
        assert!(r2.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));

        // At t = 12.0 (> 5s after last kill at 5.8): all expired.
        let mut r3 = Vec::new();
        killfeed(&mut r3, &kills, 12.0, size);
        assert!(r3.is_empty());
    }

    #[test]
    fn weapon_tags_toggle_on_nameplates_and_deoverlap_defuse_bar() {
        let size = (1280, 720);
        assert_eq!(weapon_tag("awp"), "AWP");
        assert_eq!(weapon_tag("ak-47"), "AK47");
        assert_eq!(weapon_tag("weapon_mp9"), "MP9");
        assert_eq!(weapon_tag("smokegrenade"), "SMOKE");
        assert_eq!(weapon_tag("flashbang"), "FLASH");
        assert_eq!(weapon_tag("incendiary"), "INC");

        let mk_plate = || Nameplate {
            name: "ZywOo".into(),
            health: 85,
            side: Side::T,
            flashed: 0.0,
            weapon: Some("awp".into()),
            screen_x: 640.0,
            screen_y: 66.0,
            depth: 4.0,
        };
        let mut with_weap = Vec::new();
        nameplates(&mut with_weap, vec![mk_plate()], size, true, &[]);
        assert!(with_weap.iter().any(|r| r.color == WEAPON_BG), "weapon tag badge drawn when show_weapons=true");

        let mut without_weap = Vec::new();
        nameplates(&mut without_weap, vec![mk_plate()], size, false, &[]);
        assert!(!without_weap.iter().any(|r| r.color == WEAPON_BG), "weapon tag omitted when show_weapons=false");

        // Nameplate near top-center must nudge cleanly below an active defuse_bar rect.
        let avoid = [[510.0, 48.0, 770.0, 78.0]];
        let mut nudged = Vec::new();
        nameplates(&mut nudged, vec![mk_plate()], size, true, &avoid);
        let bg = nudged.iter().find(|r| r.color == PILL_BG).unwrap();
        assert!(bg.at[1] >= avoid[0][3], "nameplate must clear defuse_bar: plate={:?} avoid={:?}", bg.at, avoid[0]);
    }

    #[test]
    fn defuse_bar_tracks_kit_vs_nokit_progress_and_late_warning() {
        let size = (1280, 720);
        let round = RoundMeta {
            number: Some(18),
            clock_offset: 116.0,
            round_time: 115.0,
            bomb_planted_at: Some(-2.0),
            bomb_timer: 40.0,
            t_score: Some(9),
            ct_score: Some(8),
            t_team: Some("Team Vitality".into()),
            ct_team: Some("G2 Esports".into()),
            label: None,
        };
        let bomb = vec![
            BombSample { t: 0.0, pos: [0.0; 3], state: BombState::Planted, carrier: None, site: Some("A".into()), defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample {
                t: 26.0,
                pos: [0.0; 3],
                state: BombState::Planted,
                carrier: None,
                site: Some("A".into()),
                defuser: Some("NertZ".into()),
                defuse_length: Some(5.0),
                defuse_remaining: Some(5.0),
            },
            BombSample { t: 31.0, pos: [0.0; 3], state: BombState::Defused, carrier: None, site: Some("A".into()), defuser: None, defuse_length: None, defuse_remaining: None },
        ];

        // Before defuse starts or after defuse finishes: nothing drawn.
        let mut r_before = Vec::new();
        assert!(defuse_bar(&mut r_before, Some(&round), &bomb, 20.0, size).is_none());
        assert!(r_before.is_empty());
        let mut r_after = Vec::new();
        assert!(defuse_bar(&mut r_after, Some(&round), &bomb, 31.5, size).is_none());

        // Mid-defuse with kit (on time: 10s bomb remaining vs 3s defuse remaining): cyan progress + KIT badge.
        let mut r_early = Vec::new();
        let rect_early = defuse_bar(&mut r_early, Some(&round), &bomb, 27.0, size).unwrap();
        let mut r_late_prog = Vec::new();
        let _ = defuse_bar(&mut r_late_prog, Some(&round), &bomb, 30.0, size).unwrap();
        assert!(r_early.iter().any(|r| r.color == DEFUSE_CYAN));
        assert!(r_early.iter().any(|r| r.color == KIT_BG));
        let fill_w = |rects: &[Rect]| {
            rects
                .iter()
                .filter(|r| r.color == DEFUSE_CYAN && (r.at[3] - r.at[1]) <= 8.0)
                .map(|r| r.at[2] - r.at[0])
                .fold(0.0f32, f32::max)
        };
        assert!(fill_w(&r_late_prog) > fill_w(&r_early), "progress bar grows as defuse advances");

        // Too-late no-kit defuse (bomb remaining 3s < defuse remaining 8s): urgent DEFUSE_LATE color, no KIT badge.
        let late_bomb = vec![BombSample {
            t: 35.0,
            pos: [0.0; 3],
            state: BombState::Planted,
            carrier: None,
            site: Some("A".into()),
            defuser: Some("MATYS".into()),
            defuse_length: Some(10.0),
            defuse_remaining: Some(8.0),
        }];
        let mut r_too_late = Vec::new();
        assert!(defuse_bar(&mut r_too_late, Some(&round), &late_bomb, 35.0, size).is_some());
        assert!(r_too_late.iter().any(|r| r.color == DEFUSE_LATE));
        assert!(!r_too_late.iter().any(|r| r.color == KIT_BG));
        assert!(rect_early[1] >= 46.0 && rect_early[3] <= 90.0);
    }

    #[test]
    fn full_tactical_hud_has_zero_collisions_across_round_pill_defuse_killfeed_rosters_and_caption() {
        use nades_control::scene::{PlayerUtility, WorldPlayerSample};

        let round = RoundMeta {
            number: Some(18),
            clock_offset: 116.0,
            round_time: 115.0,
            bomb_planted_at: Some(-2.0),
            bomb_timer: 40.0,
            t_score: Some(9),
            ct_score: Some(8),
            t_team: Some("Team Vitality".into()),
            ct_team: Some("G2 Esports".into()),
            label: Some("Team Vitality vs G2 Esports, round 18".into()),
        };
        let bomb = vec![BombSample {
            t: 26.0,
            pos: [0.0; 3],
            state: BombState::Planted,
            carrier: None,
            site: Some("A".into()),
            defuser: Some("NertZ".into()),
            defuse_length: Some(5.0),
            defuse_remaining: Some(5.0),
        }];
        let mk_player = |name: &str, side: Side, alive: bool, hp: u8, prim: &str, util: PlayerUtility| ScenePlayer {
            name: name.into(),
            side,
            samples: vec![WorldPlayerSample {
                t: 0.0,
                feet: [0.0; 3],
                eye: 64.0,
                pitch: 0.0,
                yaw: 0.0,
                alive,
                health: hp,
                flashed: 0.0,
                weapon: Some(prim.into()),
                primary_weapon: Some(prim.into()),
                utility: util,
                scoped: false,
                fov: None,
            }],
        };
        let full_util = PlayerUtility { smokes: 1, flashes: 2, hes: 1, mollies: 1, decoys: 0, has_kit: false };
        let ct_kit = PlayerUtility { smokes: 1, flashes: 1, hes: 0, mollies: 1, decoys: 1, has_kit: true };
        let players = vec![
            mk_player("ZywOo", Side::T, true, 85, "awp", full_util),
            mk_player("ropz", Side::T, true, 14, "ak47", PlayerUtility::default()),
            mk_player("flameZ", Side::T, true, 100, "ak47", full_util),
            mk_player("mezii", Side::T, true, 66, "galilar", PlayerUtility::default()),
            mk_player("apEX", Side::T, true, 52, "mac10", full_util),
            mk_player("NertZ", Side::Ct, true, 34, "m4a1_silencer", ct_kit),
            mk_player("MATYS", Side::Ct, true, 100, "m4a1", ct_kit),
            mk_player("huNter-", Side::Ct, true, 78, "mp9", PlayerUtility::default()),
            mk_player("HeavyGod", Side::Ct, true, 90, "famas", ct_kit),
            mk_player("r1nkle", Side::Ct, true, 41, "awp", PlayerUtility::default()),
            mk_player("DeadPlayer", Side::Ct, false, 0, "usp_silencer", ct_kit),
        ];
        let kills: Vec<KillEvent> = (0..5)
            .map(|i| KillEvent {
                t: 25.0 + i as f64 * 0.4,
                attacker: Some(format!("Attacker{i}")),
                attacker_side: Some(Side::Ct),
                victim: format!("Victim{i}"),
                victim_side: Some(Side::T),
                weapon: "m4a1_silencer".into(),
                headshot: true,
                thrusmoke: i == 0,
                assisted_flash: i == 1,
                penetrated: i == 2,
            })
            .collect();

        let bbox = |rects: &[Rect]| -> [f32; 4] {
            rects.iter().fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |acc, r| {
                [acc[0].min(r.at[0]), acc[1].min(r.at[1]), acc[2].max(r.at[2]), acc[3].max(r.at[3])]
            })
        };
        let overlaps = |a: [f32; 4], b: [f32; 4]| a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1];

        for size in [(1280u32, 720u32), (960u32, 540u32)] {
            let (mut r_pill, mut r_def, mut r_kf, mut r_ros, mut r_cap) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            round_pill(&mut r_pill, Some(&round), &players, &bomb, 28.0, size);
            let def_box = defuse_bar(&mut r_def, Some(&round), &bomb, 28.0, size).unwrap();
            killfeed(&mut r_kf, &kills, 28.0, size);
            let roster_boxes = team_rosters(&mut r_ros, &players, 28.0, size);
            caption(&mut r_cap, round.label.as_deref().unwrap(), size);

            // Roster renders all 10 alive players (skipping DeadPlayer), plus utility dots and KIT badges.
            let roster_cards: Vec<&Rect> = r_ros.iter().filter(|r| r.color == PILL_BG).collect();
            assert_eq!(roster_cards.len(), 10, "5 T + 5 CT alive cards (dead skipped)");
            assert_eq!(roster_boxes.len(), 2, "left T + right CT strips");
            assert!(r_ros.iter().any(|r| r.color == UTIL_SMOKE));
            assert!(r_ros.iter().any(|r| r.color == UTIL_FLASH));
            assert!(r_ros.iter().any(|r| r.color == UTIL_HE));
            assert!(r_ros.iter().any(|r| r.color == UTIL_MOLLY));
            assert!(r_ros.iter().any(|r| r.color == UTIL_DECOY));
            assert!(r_ros.iter().any(|r| r.color == KIT_BG));

            let pill_box = bbox(&r_pill);
            let kf_box = bbox(&r_kf);
            let cap_box = bbox(&r_cap);
            let t_box = roster_boxes[0];
            let ct_box = roster_boxes[1];
            let zones = [("round_pill", pill_box), ("defuse_bar", def_box), ("killfeed", kf_box), ("t_roster", t_box), ("ct_roster", ct_box), ("caption", cap_box)];
            for (i, &(name, z)) in zones.iter().enumerate() {
                assert!(z[0] >= 0.0 && z[1] >= 0.0 && z[2] <= size.0 as f32 && z[3] <= size.1 as f32, "{name} out of bounds on {size:?}: {z:?}");
                for &(other_name, oz) in zones.iter().skip(i + 1) {
                    assert!(!overlaps(z, oz), "{name} {z:?} overlaps {other_name} {oz:?} on {size:?}");
                }
            }
        }
    }

    #[test]
    fn flash_blind_curve_holds_opaque_then_fades_smoothly_to_clear() {
        assert_eq!(flash_blind_alpha(0.0), 0.0);
        assert_eq!(flash_blind_alpha(-1.0), 0.0);
        assert_eq!(flash_blind_alpha(f32::NAN), 0.0);
        assert_eq!(flash_blind_alpha(FLASH_FADE_SECONDS), 1.0);
        assert_eq!(flash_blind_alpha(3.75), 1.0);
        let mid = flash_blind_alpha(FLASH_FADE_SECONDS * 0.5);
        assert!((mid - 0.25).abs() < 1e-5, "mid={mid}");
        assert!(flash_blind_alpha(0.4) < flash_blind_alpha(0.9));
        assert!(flash_blind_alpha(0.9) < flash_blind_alpha(1.5));

        let mut rects = Vec::new();
        assert_eq!(flash_whiteout(&mut rects, 0.0, (1280, 720)), 0.0);
        assert!(rects.is_empty());
        let alpha = flash_whiteout(&mut rects, 2.8, (1280, 720));
        assert_eq!(alpha, 1.0);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].color, [255, 255, 255]);
        assert_eq!(rects[0].at, [0.0, 0.0, 1280.0, 720.0]);
    }

    #[test]
    fn sniper_scope_masks_corners_preserves_aperture_and_draws_center_crosshairs() {
        let size = (1280, 720);
        let g = scope_geometry(size);
        assert_eq!((g.cx, g.cy), (640.0, 360.0));
        assert!((g.radius - 720.0 * 0.48).abs() < 1e-3);

        let mut rects = Vec::new();
        sniper_scope(&mut rects, size);
        assert!(!rects.is_empty());
        assert!(rects.iter().all(|r| r.color == [0, 0, 0]));
        assert!(rects.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));

        let covered_opaque = |x: f32, y: f32| rects.iter().any(|r| r.alpha >= 0.99 && x >= r.at[0] && x <= r.at[2] && y >= r.at[1] && y <= r.at[3]);
        // All four corners and far-left/right letterbox areas are fully masked black
        assert!(covered_opaque(10.0, 10.0));
        assert!(covered_opaque(1270.0, 710.0));
        assert!(covered_opaque(100.0, 360.0));
        assert!(covered_opaque(1180.0, 360.0));
        // Inside the circular aperture off the crosshair axes stays clear
        assert!(!covered_opaque(700.0, 420.0));
        assert!(!covered_opaque(580.0, 300.0));
        // Center crosshairs pass cleanly through (cx, cy)
        assert!(rects.iter().any(|r| r.alpha >= 0.9 && r.at[0] <= 400.0 && r.at[2] >= 880.0 && r.at[1] <= 360.0 && r.at[3] >= 360.0));
        assert!(rects.iter().any(|r| r.alpha >= 0.9 && r.at[1] <= 100.0 && r.at[3] >= 620.0 && r.at[0] <= 640.0 && r.at[2] >= 640.0));
    }

    #[test]
    fn annotation_labels_avoid_round_pill_and_each_other() {
        let size = (1280, 720);
        let round = RoundMeta {
            number: Some(7),
            t_score: Some(1),
            ct_score: Some(5),
            t_team: Some("G2 Esports".into()),
            ct_team: Some("Team Vitality".into()),
            ..RoundMeta::default()
        };
        let mut rects = Vec::new();
        let pill = round_pill(&mut rects, Some(&round), &[], &[], 7.5, size).expect("round pill drawn");
        let pill_cx = (pill[0] + pill[2]) * 0.5;
        let pill_cy = (pill[1] + pill[3]) * 0.5;

        // Place two annotation labels dead-center on top of round_pill
        let mut ann_rects = Vec::new();
        let placed = annotation_labels(
            &mut ann_rects,
            vec![
                AnnotationLabel { text: "AWP sightline".into(), color: [255, 75, 75], screen_x: pill_cx, screen_y: pill_cy, depth: 5.0 },
                AnnotationLabel { text: "248 u spacing".into(), color: [80, 235, 255], screen_x: pill_cx, screen_y: pill_cy, depth: 8.0 },
            ],
            &[pill],
            size,
        );
        assert_eq!(placed.len(), 2);
        // Neither annotation label may overlap round_pill
        for r in &placed {
            assert!(r[1] >= pill[3] || r[3] <= pill[1] || r[0] >= pill[2] || r[2] <= pill[0], "annotation {r:?} collided with round_pill {pill:?}");
            assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[2] <= 1280.0 && r[3] <= 720.0);
        }
        // And the two annotation labels must not overlap each other
        assert!(placed[0][1] >= placed[1][3] || placed[1][1] >= placed[0][3], "annotations overlapped each other: {placed:?}");
    }
}
