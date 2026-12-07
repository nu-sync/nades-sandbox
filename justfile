pool := "de_ancient de_anubis de_cache de_dust2 de_inferno de_mirage de_nuke"

# List available commands.
default:
    @just --list --unsorted

# --- Use ---

# Open the simulator on a packed map (the 3D view; --ui or F1 for the developer shell); extra flags go to nades-sandbox.
run $map='de_cache' *args:
    cargo run --release --bin nades-sandbox -- --map "$map" {{ args }}

# Open a scene file (map and throws, docs/simulator.md) in the window, on its map.
scene $file *args:
    cargo run --release --bin nades-sandbox -- --scene "$file" {{ args }}

# Simulate a scene file offscreen: its moment at `time` seconds as a PNG from a view (orbit, follow, thrower) of throw `throw`, and what each throw did as JSON.
simulate $file $time='4' $output='scene.png' $view='orbit' $throw='0' *args: build
    ./target/release/nades-sandbox --scene "$file" --time "$time" --render "$output" --view "$view" --throw "$throw" {{ args }}

# What each throw of a scene file did (release, bounces, landing, detonation), simulated with no GPU.
report $file: build
    ./target/release/nades-sandbox --scene "$file" --report

# A scene's video from a request file (docs/mcp-spec.md: scene, shot or camera, size, fps) to an MP4, with FFmpeg.
video $request $output='scene.mp4': build
    #!/usr/bin/env bash
    set -euo pipefail
    read -r w h fps <<< "$(python3 -c 'import json,sys; r=json.load(open(sys.argv[1])); print(r.get("width",1280), r.get("height",720), r.get("fps",30))' "$request")"
    NADES_RAW_FRAMES=nv12 ./target/release/nades-sandbox --render-video "$request" | ffmpeg -hide_banner -loglevel error -y -f rawvideo -pix_fmt nv12 -s "${w}x${h}" -framerate "$fps" -i pipe:0 -an -c:v libx264 -preset faster -crf 19 -refs 1 -subq 3 -bf 2 -pix_fmt nv12 -movflags +faststart "$output"

# A demo's grenade throws, numbered: round, time, side, player, grenade, where it went off. Filters: --player, --grenade, --round.
demo-throws $demo *args:
    cargo run --release --bin nades-demo -- list "$demo" {{ args }}

# One of a demo's throws as a video from its player's perspective, their hands and weapon as the game draws them (needs `just viewmodel` once), the round's other grenades on the map: from 5 s before the throw through their eye, then, as it leaves the hand, the close-up of the aim and the grenade followed to what it leaves.
demo-video $demo $throw $output='throw.mp4' $size='1280x720' $fps='30': build
    #!/usr/bin/env bash
    set -euo pipefail
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT
    ./target/release/nades-demo scene "$demo" --throw "$throw" --out "$work/scene.json"
    python3 -c 'import json,sys; w,h=sys.argv[2].split("x"); json.dump({"scene": json.load(open(sys.argv[1])), "shot": [{"move": "player", "throw": 0, "until_aim": True}, {"move": "lineup", "throw": 0, "after_player": True}], "width": int(w), "height": int(h), "fps": int(sys.argv[3])}, open(sys.argv[4], "w"))' "$work/scene.json" "$size" "$fps" "$work/request.json"
    NADES_RAW_FRAMES=nv12 ./target/release/nades-sandbox --render-video "$work/request.json" | ffmpeg -hide_banner -loglevel error -y -f rawvideo -pix_fmt nv12 -s "$size" -framerate "$fps" -i pipe:0 -an -c:v libx264 -preset faster -crf 19 -refs 1 -subq 3 -bf 2 -pix_fmt nv12 -movflags +faststart "$output"

# Render the bare map from a CS2 console camera (comma-separated position and angles).
render $output $setpos $setang $map='de_cache':
    cargo run --release --bin nades-sandbox -- --render "$output" --map "$map" --setpos "$setpos" --setang "$setang"

# --- Prepare maps (Valve's files stay on this machine) ---

# Fetch and pack maps from the game's files in one step, e.g. `just map de_vertigo de_train`.
map +maps: build
    #!/usr/bin/env bash
    set -euo pipefail
    ./target/release/nades-pack setup {{ maps }}
    for m in {{ maps }}; do ./target/release/nades-pack "$m"; done

# Fetch and pack every pool map, deduplicate shared textures, and build the shared effects pack.
maps: build
    ./target/release/nades-pack setup {{ pool }}
    for m in {{ pool }}; do ./target/release/nades-pack "$m"; done
    ./target/release/nades-pack --shared-textures
    ./target/release/nades-pack --effects

# Fetch what maps need from Steam's CS2 depot (DepotDownloader), once before their first pack.
setup +maps: build
    ./target/release/nades-pack setup {{ maps }}

# Build a map's pack from the game's files (after `just setup <map>`).
pack $map='de_cache': build
    ./target/release/nades-pack "$map"

# Build the shared effects pack (the smoke noise and the fire's flipbooks) from the game's pak01.
effects: build
    ./target/release/nades-pack --effects

# Deduplicate textures shared by 2+ packed maps into <packs>/shared/textures.pack.
shared-textures: build
    ./target/release/nades-pack --shared-textures

# Everything a player's view needs, from nothing: fetches the view models' archives and builds their pack. Run it again at any time; `just viewmodel --grenades-only` is the small one (4.3 GB instead of 17).
viewmodel *args: build
    ./target/release/nades-pack setup viewmodel {{ args }}

# Show the settings, the tools packing needs and the packed maps.
doctor:
    #!/usr/bin/env bash
    set -uo pipefail
    cfg=""
    for c in "$HOME/Library/Application Support/io.github.nu-sync.nades-sandbox/config.toml" "${XDG_CONFIG_HOME:-$HOME/.config}/nades-sandbox/config.toml"; do
        [ -f "$c" ] && cfg="$c" && break
    done
    get() { [ -n "$cfg" ] && sed -n "s/^$1 *= *\"\(.*\)\"/\1/p" "$cfg" | head -1 | sed "s|^~|$HOME|"; }
    ok() { if [ -n "$2" ] && [ -e "$2" ]; then echo "  ok      $1: $2"; else echo "  MISSING $1: ${2:-not set}"; fi; }
    echo "config:  ${cfg:-none (defaults; see docs/setup.md)}"
    echo "tools:"
    ok "Source 2 Viewer CLI ([tools] s2v)" "$(get s2v)"
    ok "DepotDownloader ([tools] depotdownloader)" "$(get depotdownloader)"
    ok "bunx (glTF-Transform)" "$(command -v bunx || true)"
    ok "python3 (benches)" "$(command -v python3 || true)"
    ok "CS2 files ([assets] game)" "$(get game)"
    packs="$(get packs)"; packs="${NADES_SANDBOX_PACKS:-${packs:-}}"
    ok "packs folder" "$packs"
    if [ -n "$packs" ] && [ -d "$packs" ]; then
        echo "packed maps:"
        for p in "$packs"/*.pack; do [ -e "$p" ] && printf '  %-12s %s\n' "$(basename "$p" .pack)" "$(du -h "$p" | cut -f1)"; done
        ok "shared effects pack" "$packs/shared/effects.pack"
        ok "shared textures pack (just shared-textures)" "$packs/shared/textures.pack"
        ok "shared view-model pack (just viewmodel)" "$packs/shared/viewmodel.pack"
    fi

# Build the macOS app bundle (target/release/bundle/macos/Nades Sandbox.app), signed for this machine.
bundle: build
    #!/usr/bin/env bash
    set -euo pipefail
    app="target/release/bundle/macos/Nades Sandbox.app"
    version="$(cargo pkgid -p nades-sandbox | sed 's/.*@//')"
    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS"
    sed "s/@VERSION@/$version/g" crates/sandbox/macos/Info.plist > "$app/Contents/Info.plist"
    cp target/release/nades-sandbox "$app/Contents/MacOS/nades-sandbox"
    codesign --force --sign - "$app"
    echo "$app"

# --- Agent control ---

# Serve the local application MCP over stdio.
mcp: build
    ./target/release/nades-mcp

# Verify the MCP tools against real local maps and the application (needs the window on screen).
verify-mcp: build
    cargo run --release -p nades-mcp --example verify

# Render four lineup integration cases and open their temporary review folder on macOS.
e2e: build
    uv run --locked scripts/lineup_integration.py --open

# --- Develop ---

# Build the release binaries.
build:
    cargo build --release

# Check justfile formatting, workspace tests, and Clippy.
check: format-check test lint

# Run workspace tests.
test:
    cargo test --release --workspace

# Run ignored checks against local packs, exports, and game files.
test-local:
    cargo test --release --workspace -- --ignored

# Run Clippy on every workspace target, warnings as errors.
lint:
    cargo clippy --release --workspace --all-targets -- -D warnings

# Check justfile formatting.
format-check:
    just --fmt --check

# Type-check and lint the workspace for Windows (DX12) from a Mac; the C++ libraries get stand-ins (scripts/check-windows.sh).
check-windows:
    scripts/check-windows.sh

# --- Measure ---

# Print one launch's startup stages as JSON.
first-frame $map='de_cache':
    cargo run --release --bin nades-sandbox -- --map "$map" --exit-after-first-frame

# Build and measure startup, steady frames, and memory (needs the window on screen).
startup $map='de_cache': build
    python3 bench/startup.py --map "$map"

# Map switches and memory with every packed map in one session (needs the window on screen).
resident: build
    python3 bench/resident.py

# --- Compare with show-me-the-nades (optional; its checkout is named, never assumed) ---

# Compare rendered maps with the game's shots and the web view.
realism $nades $note: build
    uv run bench/realism.py --nades "$nades" --note "$note"
