# The grenade simulator (the product, from 2026-10-27, S31)

nades-sandbox is a generic CS2 map and grenade simulator. You pick a map, stand somewhere, aim, choose how to throw,
and see the grenade fly through the map, bounce, and go off: the smoke filling around walls, the fire spreading over
the floor, the flash, the HE. Nothing in it depends on recorded matches or on show-me-the-nades. Lineup libraries,
team and player statistics and demo analysis belong to other applications.

## What went

S31 removed the recorded-data features from the app:
- the lineup library: grouping, the lineup list, its team, player, side and round-time filters;
- the data adapters: `crates/source-file` (cs2-throws), `crates/source-demo` (the demo reader), `nades-sandbox check`,
  `tools/cs2_throws.py`, the `--data` flag and the `[data]` setting;
- the round replay (M5);
- the opponent viewpoints chosen from recorded players, the landing callouts learned from player samples;
- `crates/model`'s facts, library, lineups, places, viewpoints, replay and features. `crates/model::smoke` stays (the
  scene's smoke types) and so does the release-model maths in `technique.rs` (moved where the physics needs it);
- MCP tools about recorded throws (`lineups_list`, video of a recorded throw), and benches that compare recorded
  throws with show-me-the-nades' web view (`cameras.py`, `effects.py`, `tag_parity`, `replay_check.py`).

`docs/standalone-api.md` and decisions S24, S25, S28 and S30 stay as history; S31 records the change.

## What the app is

- **Map selection.** Every packed map, resident as in M4 (`nades-pack setup` / `nades-pack` make packs, unchanged).
- **The throw tool.** Stand where the free camera stands, or click a floor point to stand there. Aim with the camera.
  Choose the grenade (smoke, flash, HE, molotov, incendiary, decoy), the movement (stand, walk, run, jump-throw,
  run-jump-throw), crouch, and the click (left, middle, right). A preview arc shows the flight live as you aim.
  Throw adds it to the scene.
- **The scene.** Every placed throw, listed: select, re-aim, change its settings, duplicate, delete. Play, pause and
  scrub time; every grenade flies and goes off at its own time (a throw has a start time, default 0).
- **Views.** Free fly camera; the thrower's eye at release; the grenade followed in flight; an orbit of the result.
- **The practice command** of the selected throw (`setpos …; setang …`), to copy into CS2.
- **Scenes as files.** Save and open a scene (JSON: map, throws, their start times): the one generic port. Other
  applications (a lineup library, show-me-the-nades) can write a scene file to show throws here.
- **Agent control (MCP).** The way the app is mainly used (S34): 22 tools ([mcp-spec.md](mcp-spec.md)) to pick a map, place
  and change throws (CS2 console strings work), report what each did without a window (`throws_simulate`), play time,
  and render images and videos, among them `lineup_render`, a lineup found online as an MP4 in one call. The window
  shows only the 3D view; `--ui` or F1 shows the developer shell with the throw tool and the scene's list.

## A throw from its player's perspective (S66)

A throw may carry a `player` track (scene file version 2): who threw it, where they stood and looked a sample at a
time (`t` seconds from the grenade leaving the hand, feet, eye height, pitch, yaw, what they held down), and the
grenade's recorded `flight` (`[t, x, y, z]` rows). The app then:

- follows the track with the `player` view (`--view player`, key 5) and the `player` shot move, through the player's
  eye with the crosshair; a video goes from that eye into the lineup's flow as the grenade leaves the hand (the
  `player` move `until_aim`, then the `lineup` move `after_player`: the clock held on a close-up of the aim, taken
  before a jump-throw's jump or a run-up, the player's eye again until the release, the grenade followed, what it
  leaves), with nothing of the player drawn once the grenade has left the hand (S69);
- shows the round's other grenades: `nades-demo scene` writes every throw of the round that is in the air, or whose
  smoke or fire could still stand, while the player is watched, each with its recorded flight at its own second on
  the scene's clock, which begins with the earliest of them (S69);
- draws what the game draws in their hands (S67): its first-person arms, the player's gloves, and the item the track's
  `held` rows say they hold, posed by the game's own clips. An item comes up (`draw`) and is held (`idle`); the thrown
  grenade's pin comes out while a mouse button is down (`pullpin`, then `throwcharge_high`, `_mid` or `_low` by the
  button), it is thrown when the button comes up (`throw_overhand`, `throw_underhand`) and leaves the hand at 0; then
  the next item comes up. The track's `viewmodel` (the player's `viewmodel_fov` and offsets) places the hands;
- paints what they hold down on the frame: W A S D, jump, duck, walk, the two mouse buttons;
- draws the grenade along the recorded flight and grows the smoke or fire where it ended, instead of simulating it
  (`"recorded": true` in the throw's report; its bounces are read off the flight's turns).

`nades-demo` (`crates/demo`) writes such scenes from a CS2 demo, read with [awpy](https://docs.rs/awpy):
`nades-demo list match.dem` numbers the demo's throws, `nades-demo scene match.dem --throw n` writes one, from
`--before` seconds (5) before the grenade leaves the hand until `--after` seconds (5) after it goes off, its track
starting at 0 s on the scene's clock. A demo records each tick's entities, not the keys: forward, back, left and right
are the way the player moves against their view (above 40 units a second), jump is the pawn's last jump, duck and walk
its movement state, and the mouse buttons the grenade in the hand (pin pulled; throw strength 1 left, 0 right, between
both). What is in the hand is the pawn's active weapon by its item number, the gloves the pawn's, the view model's
settings the pawn's. The app itself reads no demo; the scene file is still its one port.

The hands come from the shared view-model pack (`<packs>/shared/viewmodel.pack`, `nades-pack setup viewmodel`): the
arms (`weapons/models/shared/arms/weapon_arms`), ten pairs of gloves, six grenades, the guns, the knives and the C4,
each exported by Source 2 Viewer's CLI with its skin, and each one's `draw`, `idle`, `pullpin` and `throw` clips
(`animation/anims/viewmodel/…`), which the CLI decompiles to DMX and the packer samples a frame at a time. It is read
when a player's view is first shown, not at start-up. Its archives are not among those `nades-pack setup <map>`
fetches: `nades-pack setup viewmodel` fetches them and builds the pack in one command that can be run again at any
point (about 17 GB of archives for everything, 4.3 GB with `--grenades-only`; [docs/setup.md](setup.md)).

## Contracts (crates)

- `crates/physics` (`nades-physics`): `Throw` (grenade, feet, pitch, yaw, crouch, movement, click) → `release()` →
  `Release { t, p0, v0 }` → `fly(release, grenade, collider)` → `Path { points every tick, bounces, detonation }`;
  `practice_command()`. The collider is the pack's (`nades_scene::collider::Collider`).
- `crates/effects` (`nades-effects`): `smoke_grid(detonation, collider) -> nades_scene::smoke::Grid` (solid voxels
  from the collider; the scene's `fill_cloud`, the port of the web view's smoke, grows the cloud from it) and
  `fire_flames(detonation, normal, collider) -> Vec<nades_scene::fire::Flame>` (a molotov's; the scene's `build_fire`
  draws them), and `fire_flames_of(kind, detonation, collider)` for either grenade, since an incendiary's fire is
  smaller and shorter (S33).
- The app: `crates/sandbox` holds the scene, the throw tool and the views; `crates/control`/`crates/mcp` the agent
  tools. A scene file is versioned (`"format": "nades-sandbox-scene", "version": 2`; version 1 reads as before).

## Done when (per unit)

Met: the app by M6 and M7 (SPEC §10), the physics by S32 and the effects by S33. The criteria stay as the way to
re-check them.

- **Physics:** for recorded throws (a local, uncommitted cs2-throws export as the oracle; a small committed fixture
  of recorded p0/v0, flights and detonations for CI), the simulated flight from the recorded release lands where the
  game's did: report median and p90 landing error per grenade, and the share within 32 units; the release from the
  recorded setup (feet, angles, movement, click) matches recorded p0/v0. Bounce elasticity, friction, fuse times
  (flash/HE), smoke stop detection and molotov ground detonation (and its mid-air timeout) measured, not guessed.
- **Effects:** for recorded smokes, the simulated grid's cloud against the recorded log's cloud (voxel IoU at full
  size, per map); for recorded fires, simulated flames against recorded ones (coverage overlap). Report per map.
- **App:** the removals done; the throw tool, scene, views, practice command, scene files and MCP tools working;
  offscreen renders of placed throws on several maps; tests (debug and release) and clippy `-D warnings` clean;
  docs (README, SPEC, setup, AGENTS, justfile) describe the simulator. First frame unaffected.
