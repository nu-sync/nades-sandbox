//! What a tracked player holds down, as keys on the frame (bottom left): W over A S D, jump, crouch and walk, the two
//! mouse buttons. A key held is light with dark letters, a key up a dim box. A demo records no keys: the direction
//! keys are the way the player moves against their view (`nades-demo`).

use nades_control::scene::{BombSample, BombState, Input, RoundMeta, ScenePlayer, Side, bomb_at};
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
/// status from `bomb` at `t`), and T vs CT scores/alive counts.
pub fn round_pill(out: &mut Vec<Rect>, round: Option<&RoundMeta>, players: &[ScenePlayer], bomb: &[BombSample], t: f64, size: (u32, u32)) {
    if round.is_none() && players.is_empty() && bomb.is_empty() {
        return;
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
}

/// A projected 3D player nameplate to lay out on the frame.
#[derive(Debug, Clone)]
pub struct Nameplate {
    pub name: String,
    pub health: u8,
    pub side: Side,
    pub flashed: f32,
    pub screen_x: f32,
    pub screen_y: f32,
    pub depth: f32,
}

/// Draws compact projected player nameplates (`<NAME> <HP>` plus `BLIND` badge when flashed), vertically de-overlapped.
pub fn nameplates(out: &mut Vec<Rect>, mut plates: Vec<Nameplate>, size: (u32, u32)) {
    if plates.is_empty() {
        return;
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
    let pill_h = 7.0 * dot + 2.0 * pad_y;
    let margin_x = (12.0 * u).round();
    let top_margin = (52.0 * u).round();
    let bottom_margin = (size.1 as f32 - 14.0 * u).round().max(top_margin + pill_h);
    let frame_w = size.0 as f32;

    let mut placed: Vec<[f32; 4]> = Vec::with_capacity(plates.len());
    for plate in plates {
        let name = truncate_label(&plate.name, 12);
        let hp = format!("{}", plate.health);
        let name_w = text_width(&name, dot);
        let space_w = if name.is_empty() { 0.0 } else { 6.0 * dot };
        let hp_w = text_width(&hp, dot);
        let main_w = accent_w + pad_x + name_w + space_w + hp_w + pad_x;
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
        out.push(Rect { at: [x0, y0, x0 + main_w, y1], color: PILL_BG, alpha: 0.74 });
        out.push(Rect { at: [x0, y0, x0 + accent_w, y1], color: accent_col, alpha: 0.96 });
        let text_y = (y0 + pad_y).round();
        let name_x = (x0 + accent_w + pad_x).round();
        if !name.is_empty() {
            text(out, &name, (name_x, text_y), dot, name_col, 0.98);
        }
        let hp_x = (name_x + name_w + space_w).round();
        text(out, &hp, (hp_x, text_y), dot, hp_col, 0.98);

        if blinded {
            let bx0 = x0 + main_w + badge_gap;
            out.push(Rect { at: [bx0, y0, bx0 + blind_w, y1], color: BLIND_BG, alpha: 0.94 });
            text(out, "BLIND", ((bx0 + pad_x).round(), text_y), dot, BLIND_FG, 1.0);
        }
    }
}

/// Bottom-left translucent scenario caption pill.
pub fn caption(out: &mut Vec<Rect>, line: &str, size: (u32, u32)) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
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
                Nameplate { name: "donk".into(), health: 100, side: Side::T, flashed: 1.5, screen_x: 640.0, screen_y: 360.0, depth: 5.0 },
                Nameplate { name: "huNter-".into(), health: 22, side: Side::Ct, flashed: 0.0, screen_x: 640.0, screen_y: 360.0, depth: 8.0 },
            ],
            size,
        );
        let bgs: Vec<&Rect> = plate_rects.iter().filter(|r| r.color == PILL_BG).collect();
        assert_eq!(bgs.len(), 2);
        assert!(bgs[0].at[1] >= bgs[1].at[3] || bgs[1].at[1] >= bgs[0].at[3], "overlapping pills must separate vertically: {bgs:?}");
        assert!(plate_rects.iter().any(|r| r.color == BLIND_BG), "flashed player gets a BLIND badge");

        let mut cap = Vec::new();
        caption(&mut cap, round.label.as_deref().unwrap(), size);
        assert!(!cap.is_empty());
        assert!(cap.iter().all(|r| r.at[0] >= 0.0 && r.at[1] >= 0.0 && r.at[2] <= 1280.0 && r.at[3] <= 720.0));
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
        let sample = |t: f64, state: BombState| BombSample { t, pos: [0.0; 3], state, carrier: None, site: Some("A".into()) };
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
}
