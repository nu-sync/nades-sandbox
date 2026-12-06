//! What a tracked player holds down, as keys on the frame (bottom left): W over A S D, jump, crouch and walk, the two
//! mouse buttons. A key held is light with dark letters, a key up a dim box. A demo records no keys: the direction
//! keys are the way the player moves against their view (`nades-demo`).

use nades_control::scene::Input;
use nades_render::hud::{Rect, text, text_width};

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
}
