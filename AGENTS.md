# AGENTS.md

## Intent

nades-sandbox is a generic CS2 map and grenade simulator, driven by an agent through its MCP server (`crates/mcp`, S34):
the person says what they want, the agent places throws (CS2 console strings work), asks what they did, and renders
images and videos; the window shows only the 3D view (`--ui` or F1 for the developer shell). Pick a map, stand
somewhere, aim, choose how to throw, and see the grenade fly through the map, bounce and go off — the smoke filling around walls, the fire spreading over the floor,
the flash, the HE. The app depends on no recorded match; lineup libraries, statistics and demo analysis belong to
other applications ([docs/simulator.md](docs/simulator.md), decision S31). One of them is in this workspace:
`nades-demo` (`crates/demo`, S66) reads a CS2 demo with awpy and writes one of its throws as a scene file with the
player's track, which the app plays from the player's eye as the game shows it: the game's own arms, gloves and
weapon in their hands (the shared view-model pack, `nades-pack setup viewmodel`, S67, S68), their inputs on the frame. The maps are packed on this machine from
CS2's files (`nades-pack setup <map>`, `nades-pack <map>`). The one generic port is the scene file (JSON: a map and its
throws, `crates/control/src/scene.rs`), which other applications may write. The physics (`crates/physics`) and the
effects (`crates/effects`) are used through their public API (`release`, `fly`, `practice_command`; `smoke_grid`,
`fire_flames`); the smoke and fire renderers are ports of show-me-the-nades' web view (`nades_scene::smoke`,
`nades_scene::fire`), whose `Grid`, `fill_cloud`, `Flame` and `build_fire` are the effects crate's contract.
[SPEC.md](SPEC.md) is the plan (scope, architecture, milestones and their acceptance checks);
[docs/decisions.md](docs/decisions.md) holds each decision with its evidence. Add a decision there when you make one
that a reader would otherwise have to reconstruct.

## Commands

```bash
cargo build --release
cargo test --release --workspace
cargo clippy --release --workspace --all-targets -- -D warnings
./target/release/nades-sandbox --exit-after-first-frame    # start-up stages as JSON; run it several times, report the median
./target/release/nades-sandbox --scene <file.json>          # the simulator on a scene file's map, with its throws
./target/release/nades-sandbox --scene <file.json> --time 4 --view orbit --throw 0 --render out.png   # a moment offscreen; what each throw did as JSON
./target/release/nades-sandbox --scene <file.json> --report       # what each throw did, no GPU (the MCP's throws_simulate)
./target/release/nades-sandbox --scene <file.json> --time 14 --size 2880x1800 --bench-offscreen 330   # a scene's frame time, its smoke in view
./target/release/nades-demo list <match.dem> --player donk --grenade smoke   # a demo's throws, numbered
./target/release/nades-demo scene <match.dem> --throw 22 --out throw.json    # one as a scene: the throw, its player's track, its recorded flight
./target/release/nades-sandbox --scene throw.json --time 4.6 --view player --render pov.png   # the player's eye at a moment, their inputs on it
just demo-video <match.dem> 22 throw.mp4                    # that throw: the player's eye for 5 s, then the aim and the grenade followed, the round's other grenades on the map
./target/release/nades-demo rounds <match.dem> [--json]      # every round's score, utility counts, kills and bomb plant time
./target/release/nades-demo round <match.dem> --round 2 --from 34 --to 50 --out round.json   # a round or window as Scene v3: all throws, players, bomb, clock
./target/release/nades-sandbox --scene round.json --time 10 --tactical --frame-active --render tactical.png   # tactical overview with 3D players, X-ray and round HUD
./target/release/nades-pack de_cache                        # a map's pack (after any change to crates/pack or crates/packer)
./target/release/nades-pack --effects                       # the shared effects pack: the smoke noise and fire flipbooks
./target/release/nades-pack setup viewmodel                 # the shared view-model pack, from nothing: fetches its archives, builds it; run again, it does what is left
./target/release/nades-pack --viewmodel                     # the view-model pack's build alone, from archives already fetched
./target/release/nades-pack setup de_vertigo                # fetch a map's files from Steam (DepotDownloader), once
cargo run --release -p nades-packer --example physics_vs_awpy -- de_cache   # the pack's collider against awpy's mesh
cargo run --release -p nades-packer --example lump_vs_export -- de_cache    # entities, post, sky, skybox against export_map.py's
cargo run --release -p nades-packer --example effects_vs_web                # the effects against cs2_effects.py's
cargo run --release -p nades-effects --example fire_drops -- <export>      # fires that fall off edges, simulated against recorded (S70)
cargo run --release -p nades-render --example nv12_vs_ffmpeg                # a video's NV12 from the GPU against FFmpeg's, byte for byte
cargo run --release -p nades-packer --example pack_diff -- <a.pack> <b.pack>  # what differs between two packs of a map
python3 bench/startup.py                                    # first frame (median of 9), steady frames, memory, load averages
uv run bench/realism.py --nades <checkout> --note "what changed"   # every map rendered beside the game's shots and the web view
./target/release/nades-sandbox --bench-maps de_mirage,de_cache   # each map picked in turn, timed until it shows
./target/release/nades-sandbox --bench-maps all:2           # every packed map picked twice, once all are on the GPU
python3 bench/resident.py                                   # every map in one session: switches, memory, the budget
python3 bench/video.py --baseline <dir>                     # a lineup video through the MCP, two builds alternated, every stage
cargo run --release -p nades-mcp --example verify           # every MCP tool against the real app (window on screen)
just bundle                                                 # the macOS app: target/release/bundle/macos/Nades Sandbox.app
just check-windows                                          # type-check and lint the workspace for Windows (DX12)
cargo run --release -p nades-render --example upload_memory -- <packs>/de_cache.pack   # where a map's memory goes
```

## Working rules

- **Valve's assets stay on this machine.** The game's files (the `[assets] game` folder), the geometry exports (the
  platform cache's `exports/`) and anything built from them (packs, the effects pack) are never committed, uploaded or shared. Rendered
  images at most. `.gitignore` refuses packs, glbs and `.vtex_c` files; keep it that way.
- **The app reads no recorded match.** No demo, cs2-throws file or show-me-the-nades database is read by the app
  (`crates/sandbox`, `crates/mcp`, and what they depend on) or by any test; throws come from the throw tool, scene files
  and the MCP tools. Demos are read by `nades-demo` alone, which only writes scene files (`crates/sandbox/tests/standalone.rs`
  fails if another crate takes the demo parser or the app takes `nades-demo`); a demo is the user's data and is never
  committed (`.gitignore` refuses `*.dem`). Measuring the physics or effects against
  recorded throws is those crates' own benches' business, with the recorded data local and uncommitted.
- **Nothing names a sibling checkout.** No path dependency leaves the workspace and no default points at a
  show-me-the-nades checkout beside this one (`crates/sandbox/tests/standalone.rs` fails otherwise); a comparison with
  its web view takes the checkout as `--nades`.
- **The scene file is a contract.** `crates/control/src/scene.rs` defines versions 1–3 (2 adds a throw's `player`
  track; 3 adds mid-round `players`, `bomb`, `round` metadata and per-throw `side`/`effect_duration`/`ignites`); a
  change of meaning is a new version, and readers refuse versions newer than they know.
- **Simulation stays off the first frame.** The collider, the effects files and every throw's simulation start after
  the first frame is presented; `--exit-after-first-frame` must not move.
- **Numbers are measured, not assumed.** A performance claim needs alternated runs (n ≥ 5), the load average beside
  them (`sysctl -n vm.loadavg`), and the stage marks. A newly built binary's first launch includes macOS checking the
  executable (0.3–14 s here, longer under load); leave that run out of medians.
- **Commit only when asked.**
- **A pull request carries its own evidence.** The repository (`nu-sync/nades-sandbox`) is public and has no CI, so
  the description is the record: the result in the title, numbers as main beside the branch, each change by its
  decision's number (S53…), a "Checked" list of the commands run and a "Not run" list (`gh pr view 4` and `6` are the
  pattern). A change to what the app draws attaches a still or clip of it (`gh pr create --attach`); only the app's
  own renders are uploaded, and a reference from the game is linked, never uploaded.

## Before claiming a change works

Run the tests and clippy above; `cargo test --release --workspace -- --ignored` adds the checks against the local
packs, exports and game files. For anything in the simulator (`scene.rs`, `sim.rs`, `offscreen.rs`, the throws' layer),
render scenes of every grenade kind offscreen on several maps (`--scene … --render`) and look at them; for anything in
the player tracks (`crates/demo`, a throw's `player`, the player view and move, the view model, the inputs' overlay),
write a few throws of a local demo as scenes (`nades-demo scene`), render each from the eye, and look at frames; for anything in
the MCP or the shots (`shot.rs`), act as the agent over stdio (JSON-RPC, as `examples/verify.rs` does) and look at
frames of the video it makes; and run
`cargo run --release -p nades-mcp --example verify` with the window on screen. For anything on the start-up path, run
`python3 bench/startup.py` and compare its medians with the targets in SPEC.md §9 (with `NADES_SANDBOX_STATE` on a
scratch file, so the runs do not move the user's remembered view). For anything in the video path (`render_video`, `crates/mcp/src/video.rs`), run `python3 bench/video.py --baseline <dir>` with the previous build's binaries copied to `<dir>`, and read its stages. For anything that changes how maps are kept, loaded
or switched, run `python3 bench/resident.py` (the same scratch file) and compare it with SPEC.md §9; for anything
platform-specific, `just check-windows`. For anything that changes how a map looks, run `uv run bench/realism.py --nades
<checkout> --note …`, which compares every map with the in-game references show-me-the-nades keeps (its
`verify-scene-realism` skill), read in place. The game's shots come from jumpthrow.pro and stay in show-me-the-nades'
`.verify-runs/`: never copy them, or anything made from them, out of it. A change to the pack's Scene layout bumps
`nades_pack::VERSION` (the guard test says when) and needs every pack rebuilt.
