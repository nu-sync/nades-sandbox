# Headless Linux Rendering

`nades-sandbox` supports pure headless rendering on Linux servers and containers with **no `$DISPLAY`, no X11, no Wayland, and no desktop dev headers**. Both discrete Vulkan GPUs (NVIDIA, AMD, Intel) and GPU-less CPU hosts (via Mesa Lavapipe software Vulkan) are supported through the same unified Vulkan/`wgpu` pipeline.

## 1. Build a Pure Headless Binary

Desktop window and UI dependencies (`winit`, `egui`, `egui-wgpu`, `egui-winit`, `base64`) are gated behind the default `gui` Cargo feature in `crates/sandbox/Cargo.toml`. Disabling default features compiles a standalone headless renderer with zero X11, Wayland, or `libxkbcommon` dependencies:

```sh
cargo build --release -p nades-sandbox --no-default-features
```

To also build the MCP server (`nades-mcp`) and demo reader (`nades-demo`) without GUI headers:

```sh
cargo build --release -p nades-sandbox --no-default-features
cargo build --release -p nades-mcp -p nades-demo
```

Running the headless binary without an offscreen flag (`--render`, `--render-video`, `--report`, or `--bench-offscreen`) exits with a clear message instead of touching any display server.

## 2. Portable `.pack` Transfer

Map packs (`<map>.pack`) and shared packs (`shared/effects.pack`, `shared/textures.pack`, `shared/viewmodel.pack`) use a portable little-endian binary format (`crates/pack`). Build them once on a machine with CS2 files (macOS, Windows, or Linux), then copy the `packs/` directory to your Linux host and point `nades-sandbox` at it:

```sh
export NADES_SANDBOX_PACKS=/data/packs
```

Required layout inside `$NADES_SANDBOX_PACKS`:

```text
/data/packs/
├── de_mirage.pack
├── de_nuke.pack
└── shared/
    ├── effects.pack        # smoke noise, fire flipbooks, grenade models
    ├── textures.pack       # deduplicated map textures (if built with --shared-textures)
    └── viewmodel.pack      # optional: first-person POV arms/gloves/weapons
```

Valve's game files and packs remain private on your own machines; never commit or distribute them.

## 3. Runtime Setup: GPU Vulkan vs. CPU Lavapipe

`nades-render` creates a display-less Vulkan instance (`wgpu::InstanceDescriptor::new_without_display_handle()`) and automatically selects the best available adapter:

1. Tries a hardware Vulkan adapter first (`PowerPreference::HighPerformance`).
2. If no hardware GPU is present, automatically retries with `force_fallback_adapter: true` (Mesa Lavapipe on Linux) and prints the fallback adapter to stderr.
3. Passing `--software` or setting `NADES_SANDBOX_SOFTWARE=1` selects the software Vulkan adapter directly.

Before loading a map, the renderer verifies `TEXTURE_BINDING_ARRAY` (non-uniform texture indexing) and `TEXTURE_COMPRESSION_BC` (BC1–BC7/BC6H packed textures) and reports any missing capabilities with driver guidance.

### Option A: Linux Host or Container with a Vulkan GPU (NVIDIA / AMD / Intel)

Install the Vulkan loader, vendor ICD, and FFmpeg:

```sh
# Ubuntu / Debian (AMD / Intel Mesa Vulkan + VAAPI)
sudo apt-get update && sudo apt-get install -y --no-install-recommends \
  libvulkan1 mesa-vulkan-drivers ffmpeg libva2 va-driver-all

# NVIDIA container (using NVIDIA Container Toolkit)
docker run --rm --gpus all \
  -e NVIDIA_DRIVER_CAPABILITIES=compute,graphics,utility,video \
  -v /path/to/packs:/packs:ro \
  -v /path/to/out:/out \
  <your-image> \
  nades-sandbox --packs /packs --scene /out/scene.json --time 10 --render /out/still.png
```

For AMD/Intel containers with VAAPI hardware H.264 encode, pass the DRI render node:

```sh
docker run --rm --device /dev/dri:/dev/dri \
  -v /path/to/packs:/packs:ro \
  -v /path/to/out:/out \
  <your-image> ...
```

### Option B: GPU-less Linux VM or Container (CPU Software Vulkan via Mesa Lavapipe)

Install Mesa Lavapipe (`mesa-vulkan-drivers` >= 22.0; Ubuntu 24.04 ships Mesa 24+ with full `VK_EXT_descriptor_indexing` and `textureCompressionBC` support) and FFmpeg (`libx264`):

```sh
sudo apt-get update && sudo apt-get install -y --no-install-recommends \
  libvulkan1 mesa-vulkan-drivers ffmpeg
```

Render a still or video on CPU (no `$DISPLAY` needed):

```sh
# Automatic Lavapipe fallback (or force explicitly with --software / NADES_SANDBOX_SOFTWARE=1)
NADES_SANDBOX_PACKS=/data/packs \
  ./target/release/nades-sandbox \
  --software \
  --samples 1 \
  --quality medium \
  --scene scene.json --time 10 --view orbit --render still.png --size 1280x720
```

**Fast CPU rendering tips:**
- When a software adapter is active, `nades-sandbox` automatically defaults smoke raymarching to `--samples 1` (instead of `16` for stills / `4` for video on hardware GPUs) unless `--samples <1..=16>`, `NADES_SANDBOX_SAMPLES`, or `VideoRequest.samples` overrides it.
- Pair `--samples 1` with `--quality low` or `--quality medium` and `--size 1280x720` for fast CPU batch rendering.

## 4. Video Encoding on Linux (`nades-mcp` & Direct Pipe)

When `nades-mcp` renders an MP4 (`encoder: "hardware"`, the default), it probes available encoders once per server process in priority order:

1. **`h264_nvenc`** — NVIDIA NVENC hardware H.264.
2. **`h264_vaapi`** — AMD/Intel VAAPI hardware H.264 when `/dev/dri/renderD128` (or `$NADES_VAAPI_DEVICE`) exists and FFmpeg encodes a probe frame cleanly (`-vaapi_device ... -vf format=nv12,hwupload`).
3. **`libx264`** — Universal CPU fallback (`-preset faster -crf 19`).

You can also pipe `nades-sandbox --render-video` straight into `ffmpeg` without `nades-mcp`:

```sh
NADES_SANDBOX_PACKS=/data/packs NADES_RAW_FRAMES=nv12 \
  ./target/release/nades-sandbox --render-video request.json \
| ffmpeg -hide_banner -loglevel error -y \
  -f rawvideo -pix_fmt nv12 -s 1280x720 -framerate 30 -i pipe:0 \
  -an -c:v libx264 -preset faster -crf 19 -pix_fmt nv12 -movflags +faststart out.mp4
```

## 5. Minimal Headless Dockerfile Reference

```dockerfile
FROM rust:1.95-bookworm AS builder
WORKDIR /src
COPY . .
RUN cargo build --release -p nades-sandbox --no-default-features \
 && cargo build --release -p nades-mcp -p nades-demo

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates ffmpeg libvulkan1 mesa-vulkan-drivers \
 && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/nades-sandbox /usr/local/bin/
COPY --from=builder /src/target/release/nades-mcp /usr/local/bin/
COPY --from=builder /src/target/release/nades-demo /usr/local/bin/
ENV NADES_SANDBOX_PACKS=/packs
ENTRYPOINT ["nades-sandbox"]
```
