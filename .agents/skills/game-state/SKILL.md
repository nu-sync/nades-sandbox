---
name: game-state
description: Extract and visualize CS2 mid-round game states from .dem files or Scene v3 JSONs — scouting tight simultaneous-utility windows (nades-demo rounds / round, or local DuckDB), rendering tactical overview and ground sightline stills or H.264 videos with 3D players, X-ray, bomb state, lingering flashes, and round HUD, and assembling video contact sheets. Use for mid-round utility exchanges, site executes, multi-smoke/fire/HE interactions, post-plants, or tactical replays. Do not use for single-throw first-person POVs (use player-povs) or online setpos/setang lineup videos (use nades-lineup-camera).
---

# Mid-round CS2 game-state visualization

A game-state render shows a live tactical slice of a CS2 round — every overlapping smoke, fire, flash, HE, player position, bomb state, and live round clock together — rather than one isolated throw. `nades-demo` turns a `.dem` round or time window into a standalone Scene v3 JSON, and `nades-sandbox` (CLI or MCP) renders tactical stills and MP4s from it without ever touching the demo.

## Framing & workflow defaults

- **Overview first.** Default to an elevated tactical overview (`orbit_point` or `overview`) so paired smokes, fires, flashes, and player positioning read together in one frame. Treat ground-level sightlines (`hold`) as optional companions — and in HTML review contact sheets, put the overview front and center and tuck ground sightlines under a collapsed secondary toggle.
- **Center on the primary utility landing zone.** Aim every camera — especially ground sightlines — directly at the centroid of the main utility exchange (e.g. the center of paired Outside smokes or the Mirage Mid choke), letting secondary landmarks (Secret molotov, Red Box, staging players) frame cleanly toward the edges. Never let a ground camera drift off-axis or park behind blocking foreground smoke, chain-link fences, or pillars.
- **Scout tight 12–18 s simultaneous-overlap windows.** Pick moments where multiple utilities and players overlap simultaneously (paired smokes + fire + flashes/HE + active positions) rather than dragging through quiet setup seconds.
  - When a local `.duckdb` / `series.duckdb` index is available, query it first to spot dense multi-utility rounds; always pass `-dark-mode` to the `duckdb` CLI so it does not stall waiting on terminal background-color probes.
  - Otherwise scout directly with `nades-demo rounds <match.dem> --json` and `nades-demo list <match.dem> --round <n> --json`.
- **Inspect stills before video, and frames after video.** Render and open 2–3 quick `--tactical` stills (setup + peak) to verify framing, obstructions, and timing before spending time on a full MP4. After rendering a video, extract a few key frames with `ffmpeg` and inspect them before sharing.
- **Keep tactical mode on.** Leave `--tactical` / `"tactical": true` enabled unless the user asks for a bare map view: it turns on T/CT smoke tints, CT cyan incendiary vs T orange molotov, 2 s lingering flash stars + `BLIND` badges, 3D + occluded-only X-ray players, de-overlapped nameplates, the C4 beacon, and the top-center round/bomb HUD.

## Recipes

### 1. Scout rounds and export a Scene v3 window

```bash
./target/release/nades-demo rounds <match.dem> --json
./target/release/nades-demo list <match.dem> --round 2 --json

# Explicit round-clock range (seconds since freeze-end; stderr reports scene window & peak t)
./target/release/nades-demo round <match.dem> --round 2 --from 34 --to 50 --out .runs/r2_exec.json

# Or centered on a key moment (--before defaults to 8 s, --after to 6 s)
./target/release/nades-demo round <match.dem> --round 2 --at 42 --before 8 --after 6 --out .runs/r2_exec.json
```

`nades-demo round` includes every throw overlapping the window (even smokes thrown earlier that are still blooming), with recorded `side`, `effect_duration` (including extinguished fires), `ignites`, all 10 player tracks, bomb state transitions, and round/score/team metadata.

### 2. Verify framing with quick tactical stills

```bash
# Auto-framed tactical overview at peak scene time
./target/release/nades-sandbox --scene .runs/r2_exec.json --time 10.0 \
  --tactical --frame-active --size 1280x720 --render .runs/r2_peak.png

# Exact camera (ground sightline or tuned overview; --eye 0 treats --setpos as eye coords)
./target/release/nades-sandbox --scene .runs/r2_exec.json --time 10.0 \
  --tactical --setpos 550,-2520,-330 --setang 6,52 --eye 0 \
  --size 1280x720 --render .runs/r2_ground.png
```

Useful overrides when testing: `--flash-hold <sec>` (default `2.0` with `--tactical`), `--no-players`, `--no-xray`, `--no-hud`.

### 3. Render an H.264 tactical video

Write a `VideoRequest` JSON embedding the exported scene (`scene`, `start_seconds`, `end_seconds`, `tactical: true`, `shot`) and pipe `nv12` frames straight into H.264 `yuv420p` with `-movflags +faststart` so clips play smoothly in browsers and HTML contact sheets:

```json
{
  "scene": { "...": "contents of .runs/r2_exec.json" },
  "start_seconds": 0.0,
  "end_seconds": 14.0,
  "width": 1280,
  "height": 720,
  "fps": 30,
  "samples": 4,
  "tactical": true,
  "shot": [
    {
      "move": "orbit_point",
      "focus": [780.0, -1620.0, -400.0],
      "radius": 620.0,
      "height": 340.0,
      "seconds": 14.0,
      "degrees": 60.0,
      "start_degrees": 230.0,
      "fov": 74.0
    }
  ]
}
```

Alternative `shot` moves for mid-round clips:
- Auto-framed overview (great first pass): `{"move": "overview", "throws": [], "include_players": true, "seconds": 14.0, "degrees": 55.0}`
- Ground sightline companion: `{"move": "hold", "camera": {"position": [550, -2520, -330], "pitch_degrees": 6, "yaw_degrees": 52, "eye_height_units": 0, "vertical_fov_degrees": 72}, "seconds": 14.0}`

```bash
NADES_RAW_FRAMES=nv12 ./target/release/nades-sandbox --render-video .runs/req.json \
  | ffmpeg -y -f rawvideo -pix_fmt nv12 -s 1280x720 -r 30 -i pipe:0 \
    -c:v libx264 -preset fast -crf 20 -pix_fmt yuv420p -movflags +faststart .runs/r2_overview.mp4
```

**Via MCP:** `view_render` accepts `tactical`, `frame_active`, `flash_hold_seconds`, `show_players`, `xray_players`, and `show_hud` inside `scene`, and `video_render` accepts the same tactical fields plus `shot` (`orbit_point`, `overview`, `hold`) and encodes the MP4 directly.

## What a right one looks like

Check every still and extracted video frame against these before sharing:

- **Utility fidelity:** T smokes read subtly warm vs CT cool; CT incendiaries show a distinct cyan-white core vs T orange molotovs; overlapping multi-smokes blend smoothly without hard seam lines or orbit pop; HE blast holes cut cleanly through smoke and reveal players/fire behind them; extinguished or unignited molotovs match the demo (no lingering phantom fire).
- **Depth ordering:** fire in front of smoke renders crisply in front of the smoke cloud while still respecting solid walls, boxes, and fences in front of the fire.
- **Tactical overlays:** players render as crisp 3D figures in open air (including through HE blast holes) and occluded-only X-ray silhouettes behind walls or thick smoke; nameplates stay legible and vertically de-overlapped; flashed players show both the pulsing crown and `BLIND` badge; flash pops linger for ~2 s as 3D stars + rings; planted/dropped C4 shows its pulsing beacon; the top-center HUD pill shows round number, live clock (switching to red `BOMB 0:XX` post-plant), team names, scores, and alive counts.
- **Clean camera:** zero wall/roof/prop clipping, no foreground smoke or fence swallowing the frame, and primary utility landing zone centered.

## Hygiene & where it lives

- Keep `.dem` files, Scene v3 JSONs, `VideoRequest` files, stills, MP4s, and HTML contact sheets under gitignored `.runs/` (never commit demos, packs, or Valve assets).
- Scene v3 & tactical video contract: `crates/control/src/scene.rs`, `crates/control/src/video.rs`.
- Demo round/window extractor: `crates/demo/` (the only crate allowed to depend on `awpy`; enforced by `crates/sandbox/tests/standalone.rs`).
- Joint multi-smoke, fire-vs-smoke depth, multi-lights, tactical 3D & HUD rendering: `crates/render/src/{smoke,map,throw,hud}.rs`, `crates/sandbox/src/{sim,hud,shot,offscreen,main}.rs`, `crates/mcp/src/{lib,backend}.rs`, and decision **S77** in `docs/decisions.md`.
