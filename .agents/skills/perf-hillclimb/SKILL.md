---
name: perf-hillclimb
description: Pick which nades-sandbox performance number to improve and climb it with measured, alternated runs. Use for "make it faster", "speed up the video/stills/start-up/map switch", "cut memory", "what should we optimize next", a suspected performance regression, or any change justified by speed or memory, even when no metric is named.
---

# Climb a performance number

Most of the app's headline numbers already meet their targets with margin. Choosing the number comes first, because
effort on one that is at its floor (a clip whose limit is x264, a first frame whose last 25 ms are the window
server's) buys nothing a person notices.

[SPEC.md §9](../../../SPEC.md) holds the current measured values and targets. Read it before starting: the values
below are from 2026-11-29 and only show the shape.

## Which number

Climb, in this order unless the request names one:

| Number | Now | Where the time goes | Measure with |
|---|---|---|---|
| A still (`--scene … --render`, the MCP's renders) | 64–86 ms at 1080p, 126 ms at 4K | the start: the map on the GPU (its texture copies, the pipelines), the process's own launch | alternated launches timed whole; a 64×36 still isolates the start |
| What the throws did (`--report`, no GPU) | 9–12 ms warm; a map's first use builds its trees (135 ms Inferno) | the process's launch; a smoke's grid; the first, cold use | alternated launches |
| Frame time's tail | p95 17 ms, worst 21 ms while the other maps open (S63); a steady frame's p95 ≈8 ms in the window | background uploads, first-visit frames | `bench/resident.py`, `bench/startup.py` |
| Memory | ≈420 MB less GPU over the seven maps after S64; a lineup clip's renderer 1.3 GB | textures as Metal allocates them | `bench/startup.py`, the `upload_memory` example |
| A lineup video through the MCP | 3.6–4.2 s a call by load; ten take 45.6–49.8 s (the one target not met) | x264: see below | `bench/video.py --baseline <dir>` |

The video is last because it is at its floor with this encoder. x264 alone takes 3.1 s on a clip's frames and the
renderer alone 2.2 s; piped together the limit changes hands (the renderer for the aim's frames, the encoder after), so
the call is 3.8–4.2 s and does not follow either part. A faster renderer no longer shortens it (S53). What is left is
a different encoder or fewer frames to encode, which changes what the video is: ask before going there.

Guard (measure before and after any climb that touches their path; they may not get worse):

| Number | Now | Target | Why it is a guard |
|---|---|---|---|
| Map's first frame on screen | 110–140 ms by load (S62); Inferno ≈120–160 ms | ≤ 200 ms | ≈25–30 ms after the present is the window server's; AppKit takes ≈75 ms before the window exists |
| Steady frame, whole map | 2.8 ms in the window, 3.8–4.0 ms offscreen at 2880×1800 | ≤ 8.3 ms | a third of the 120 Hz budget |
| Map and lineup switch | resident: the next frame; a map that must load: 52–106 ms | ≤ one frame resident | already the floor |

If the request names a guard number, say what its floor is and what is left of ours before working on it. If it names
none, propose the top climb row whose path the person cares about and proceed.

## Before changing anything

1. Read the decisions that already tried things on that path, so the climb does not repeat one:
   `grep -n '^## S' docs/decisions.md`. Video: S46–S53 (S53 lists what was tried and dropped: renderer priority, a
   writer thread, more frames in flight, culling by the pack's draws). Stills and starts: S54–S61 (parallel scans of
   the tree's wide nodes were dropped twice; S61 lists exact sim changes that moved nothing). Trees on disk: S57.
   Window start and background loads: S62–S63. Memory: S64. Encoders: S65. Residency, memory and the first frame: S19–S21.
2. Keep the baseline build: `cargo build --release`, then copy `target/release/nades-sandbox` and `nades-mcp` to
   `.runs/baseline-<short sha>/`. Launch each copy once and discard that run (macOS checks a new executable, 0.3–14 s).
3. Take the baseline and read its stages, not only its total. The next hypothesis is whichever stage is largest and
   ours to change. Record `sysctl -n vm.loadavg`.
4. Set the stopping condition: the target, a budget of rounds, or two rounds in a row inside the noise.

When the end-to-end number is bounded by a stage that is not being changed, measure the changed stage alone as well and
report both. The renderer alone: `NADES_RAW_FRAMES=nv12 nades-sandbox --render-video <request.json> >/dev/null`, whose
last `video_timings` line on stderr has every stage and the setup's marks. A request is what nades-mcp writes for a
`lineup_render`; `.runs/s51-encoder/req-1920.json` is one if it is still there.

## This machine lies when it is busy

- Another process may hold the GPU: a clip took 12.9 s instead of 4.2 s under a local model server. Start every bench
  through `scripts/quiet.sh` (beside this file), which waits for the GPU to be idle and the load to fall.
- Clips run back to back drift (3.9 → 4.7 s over seven). Only alternated pairs mean anything; never compare a number
  with one from an earlier run.
- Benches that open a window need it on screen and rewrite the remembered view: point `NADES_SANDBOX_STATE` at a
  scratch file. If one reports the window hidden or covered, run it again; do not read a headless number for it.

## Each round

One hypothesis, one change. Then:

- Estimate before building when an estimate is cheap (how many triangles would culling skip? how long is the encode
  alone?). A round that ends in "not worth building" is a round well spent.
- Alternate baseline and candidate, n ≥ 5 pairs (`bench/video.py --baseline <dir>` does this; for the others alternate
  the binaries by hand). Report the median, the ranges and how many of n improved. A difference inside the baseline's
  own range is no result, and a change with no result is reverted, however reasonable it looked.
- Keep it only if the output is still right. Pictures: the same scenes rendered by both builds and compared pixel by
  pixel (every grenade kind, two maps; decode the PNGs, their bytes may differ). Clips: `ffprobe`, and the frames
  hashed one by one (a build differs from itself in 1–4 of 1,276). Trees and other derived data: a digest from both
  builds.
- Re-test an early change on the final build before keeping it: a later round may have taken away what it gained.
- When a stage stops shrinking, change mechanism rather than tuning further, or stop.

## Finishing

- Run the guards for both builds, alternated (`bench/startup.py --binary …`; for the first frame, alternated
  `--exit-after-first-frame` launches and their marks). Say plainly if one moved.
- `cargo test --release --workspace`, the same with `-- --ignored`, clippy, `just check-windows`, and the MCP
  verifier, as AGENTS.md gives them.
- Add rows to SPEC.md §9 with the median, n, the ranges, the load and the `.runs/` folder; add a decision to
  `docs/decisions.md` (the next `S` number) for each change kept, with what was tried beside it and dropped. Update the
  tables above when the order changes.
- Report: each number before and after, the per-pair result, the guards, what was rejected and why, and what was not
  measured. A quieter machine is not an improvement.
