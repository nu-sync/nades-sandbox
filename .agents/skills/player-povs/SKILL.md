---
name: player-povs
description: Record a demo's grenade throw from its player's first-person view, set up what that needs on a new machine, and judge whether a recording looks right. Use for "show me X's smoke from their eyes", POV videos or frames from a .dem, a review page of several throws, or a player view with missing or wrong hands.
---

# Player POVs

A player POV is a throw from a CS2 demo replayed through the thrower's eyes: the camera follows their recorded
position and angles, and the game's own arms, gloves and held item are drawn in front of it, on a map that holds
the round's other grenades. It runs from 5 s before the grenade leaves the hand; at that moment it stops on what
they aimed at, then follows the grenade to what it leaves. The person asking usually wants to study how a pro threw
something, so what matters is that they can trust what they see: where the player stood, where they aimed, what
they pressed, and when.

## What a right one looks like

[reference.jpg](reference.jpg) is twelve frames of one (xertioN's flash on Mirage): the knife, the flash in the hand
with an enemy smoke ahead, the close-up of the aim, the flash followed through that smoke, the burst, the turn.

- The view moves and turns as the player did. The keys at the bottom left (W A S D, jump, duck, walk, M1, M2) are
  inferred from the recorded movement, since a demo holds no key presses.
- Hands are in frame whenever something is held, wearing the player's gloves, holding the item the demo says is
  active. A grenade comes up, its pin is pulled when a mouse button goes down, and it leaves the hand at 0.0 s on
  the label; then the next item comes up.
- The map is as the player saw it: smokes and fires other players threw that round stand where and when they did.
  This is often why the throw was made, so a missing one is a defect, not a detail.
- The picture stops on the lineup: what the player aimed at while they last stood still, which for a jump-throw or
  a run-up is before the jump or the first step, not the release. It closes in on that, with no hands. Then their
  eye plays again through the jump to the release, the hands, keys and label go, and the camera follows the grenade
  along its recorded flight to where it goes off and turns once round what it left.

Some things are absent on purpose and are not defects: weapon skins and glove finishes (default materials), agent
sleeves (arms are bare), bob and sway, shots, reloads, inspects, and other players. The Push and Skeleton knives
are grey because the exporter writes no texture for them. docs/decisions.md S67 has the full list and why.

Things that are defects: no hands at all, a grey item other than those two knives, hands frozen in one pose, an
item that does not match the timeline in the scene file (`throws[0].player.held`), or a camera inside a wall before the release, or
hands still showing after it. Grey frames are a camera inside a smoke: right when the player stood in one or threw
through one. The turn at the end may pass through walls or under the map, as it does in every lineup video (S36).
Not modelled: an HE opening a smoke, a smoke putting out a fire, other players.

Look at frames before saying a recording is good. The labels and the scene file say what should be on screen at
each moment; the picture says whether it is.

## Setting up a machine

Three things must exist, and each has one command. All of it is built locally from the game's own files, which
never leave the machine or enter git (AGENTS.md, the first working rule).

```sh
cargo build --release
./target/release/nades-pack setup viewmodel                  # hands, gloves, every held item: ~17 GB fetched, 270 MB pack
./target/release/nades-pack setup de_mirage && ./target/release/nades-pack de_mirage   # each map a demo is on
./target/release/nades-pack --effects                        # once: smoke and fire
```

`setup viewmodel` asks nothing and can be run again at any time: with the pack built it does nothing, and after
being stopped it does what is left. If a setting is missing it lists every one with what to put in `config.toml`.
`--grenades-only` fetches 4.3 GB instead, enough for the grenades but not the guns and knives players switch to.
`just doctor` shows what is in place. docs/setup.md explains the settings and what the setup guards against.

Recording also needs `ffmpeg`. Demos are the user's data: read them where they are, and keep them and anything
recorded from them out of git (`*.dem` is ignored; write recordings under `target/`).

## Getting a POV

```sh
./target/release/nades-demo list match.dem --player donk --grenade smoke   # numbered throws; also --round
just demo-video match.dem 22 throw.mp4                                     # that throw as a video
./target/release/nades-demo scene match.dem --throw 22 --out throw.json    # or the scene file, to render moments
./target/release/nades-sandbox --scene throw.json --time 4.6 --view player --render frame.png
```

The scene's first throw is the player's; the rest are the round's other grenades. Its clock starts with the earliest
of them, so the release is at `throws[0].start` seconds (plus 0.1 for a jump-throw), which is what `--time` takes. In the window, `--scene throw.json`
and key 5 give the same view live. A throw that left at a speed its movement does not
imply carries it as `speed`: a jump-throw with W held says 30 and "W jump-throw" in its label (S71). As a video request it is the shot `[{"move": "player", "throw": 0, "until_aim": true},
{"move": "lineup", "throw": 0, "after_player": true}]`; the player move alone plays the eye to the track's end.

For several throws, or to hand someone something to judge, make a review page:

```sh
python3 .agents/skills/player-povs/scripts/review.py --out target/pov-review match.dem:22 match.dem:65 other.dem:112
```

It records each throw, cuts a twelve-frame strip, and writes `index.html` with the video, the strip and the held-item
timeline per throw. Throws already recorded are kept, so a page can grow; `--notes` adds a fragment above the
cards for what the reader should know. Pick throws that differ (grenade kind, map, standing or jump-thrown, a
player who switches items a lot): a page of similar smokes shows little.

## Where it lives

`crates/demo` reads the demo and writes the scene; `crates/sandbox/src/shot.rs` and `lineup.rs` plan the video; `crates/control/src/scene.rs` is the track's contract;
`crates/sandbox/src/sim.rs` (`held`) picks the clip for each moment; `crates/render/src/viewmodel.rs` poses and
places the hands; `crates/packer/src/viewmodel.rs` and `setup.rs` build the pack. After changing any of them,
record a few throws again and look, as AGENTS.md asks.
