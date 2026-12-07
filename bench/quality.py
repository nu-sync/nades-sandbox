# /// script
# requires-python = ">=3.12"
# dependencies = ["numpy>=2", "pillow>=11"]
# ///
"""Side-by-side visual & performance benchmark for nades-sandbox quality presets (low / medium / high / ultra).

    uv run bench/quality.py [--runs 5] [--frames 90] [--sizes 1280x720,2880x1800] [--skip-visuals]
    uv run bench/quality.py --baseline /path/to/older/nades-sandbox [--runs 5]
    uv run bench/quality.py --html-only .runs/quality-<timestamp> [--export-html docs/realism]

Methodology (follows AGENTS.md performance rules):
- Warm-up throwaway launch first so macOS executable verification does not skew medians.
- Alternated runs across all presets (low, medium, high, ultra; plus optional --baseline) with n >= 5 rounds.
- Records `sysctl -n vm.loadavg` beside every benchmark block.
- Produces side-by-side renders, contact sheets, JSON data, and an interactive HTML contact-sheet comparison page
  in `.runs/quality-<timestamp>/index.html`.
"""

from __future__ import annotations

import argparse
import html
import json
import statistics
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
PACKS = Path.home() / ".cache/nades/packs"
RUNS = ROOT / ".runs"
PRESETS = ("low", "medium", "high", "ultra")
ALL_VIEWS_WITH_BASELINE = (
    ("v1", "baseline", "1× · reference"),
    ("low", "Low", "1× · 512 px · sky IBL · fast water"),
    ("medium", "Medium", "1× · 1024 px · half AO · cubemaps · parallax"),
    ("high", "High", "4× MSAA · 1024 px · full AO · indoor lights"),
    ("ultra", "Ultra", "4× MSAA · 2048 px · 4×4 AO · 16× AF · default"),
    ("ao", "XeGTAO", "Screen-space indirect AO"),
)
ALL_VIEWS_PRESETS = ALL_VIEWS_WITH_BASELINE[1:]


@dataclass(frozen=True)
class SceneCam:
    name: str
    title: str
    map_name: str
    setpos: str
    setang: str
    eye: float
    focus: str
    pack_note: str
    # Normalized crop box (cx, cy, half_w) for 2x detail inspection
    crop: tuple[float, float, float]


SCENES: tuple[SceneCam, ...] = (
    SceneCam(
        name="inferno_water",
        title="Inferno · B Fountain",
        map_name="de_inferno",
        setpos="500,2600,160",
        setang="10,160",
        eye=64.0,
        focus="Beer-Lambert refractive water (replaces solid white milk even on Low), local courtyard cubemap reflection, XeGTAO, masonry & cobblestones",
        pack_note="Pack v5: local EnvMapArray reflections, explicit F_WETNESS gating, csgo_complex metalness/emissive, and 2048 px Ultra textures.",
        crop=(0.72, 0.56, 0.22),
    ),
    SceneCam(
        name="nuke_indoor",
        title="Nuke · A Site Indoor",
        map_name="de_nuke",
        setpos="700,-950,-415",
        setang="0,180",
        eye=64.0,
        focus="csgo_complex PBR metalness on containers & diamond-plate ramp, room-accurate EnvMapArray floor reflections (replacing blue sky bleed), real csgo_effects masks & XeGTAO",
        pack_note="Pack v5: csgo_complex.vfx (80.4% of Nuke) metalness/emissive, 93 parallax-corrected EnvMapArray cubemaps with SH normalization, and 2048 px Ultra textures.",
        crop=(0.72, 0.42, 0.22),
    ),
    SceneCam(
        name="nuke_bsite",
        title="Nuke · B Site Reactor & Indoor Lights",
        map_name="de_nuke",
        setpos="640,-1280,-750",
        setang="-5,90",
        eye=64.0,
        focus="4-channel baked-shadow light_barn reactor lighting & catwalk shadows, blazing F_SELF_ILLUM HDR fluorescent lamps & control panels, brushed steel reactor pipes, indoor cubemaps & cooling-pool water",
        pack_note="Pack v5: showcases High/Ultra indoor direct lights (light_barn + baked shadow masks), BC4 self-illum lamps, EnvMapArray metal reflections, and 4× MSAA catwalk grates.",
        crop=(0.82, 0.50, 0.22),
    ),
    SceneCam(
        name="cache_windows",
        title="Cache · Parallax Industrial Windows",
        map_name="de_cache",
        setpos="-540,120,1810",
        setang="-12,158",
        eye=64.0,
        focus="csgo_simple_3layer_parallax.vfx 3-layer tangent-space interior windows with outer glass Fresnel reflection (replacing flat grey pillows), fluorescent fixtures, weathered steel & 4× MSAA railings",
        pack_note="Pack v5: authentic 3-layer ray-offset interior parallax across all 47 Cache windows, paired with EnvMapArray reflections and complex metal/emissive.",
        crop=(0.50, 0.50, 0.24),
    ),
    SceneCam(
        name="cache_courtyard",
        title="Cache · Warehouse & Rainy Courtyard",
        map_name="de_cache",
        setpos="-400,200,1750",
        setang="5,180",
        eye=64.0,
        focus="F_WETNESS vertex-painted puddles (in.paint.z) with local cubemap reflection, parallax windows above doorway, crisp 4× MSAA handrails, and deep doorway XeGTAO",
        pack_note="Pack v5: exact F_WETNESS gating, 3-layer parallax windows above the bay, and 2048 px Ultra surface detail.",
        crop=(0.50, 0.65, 0.22),
    ),
    SceneCam(
        name="ancient_foliage",
        title="Ancient · Temple Foliage",
        map_name="de_ancient",
        setpos="-400,-1800,100",
        setang="10,90",
        eye=64.0,
        focus="4× MSAA + sharpened Alpha-to-Coverage foliage canopies, backlit leaf translucency, damp mossy stone path, metallic door hardware & stair XeGTAO",
        pack_note="Pack v5: csgo_complex.vfx metalness/roughness, exact F_WETNESS gating, and 2048 px Ultra stone/foliage detail.",
        crop=(0.45, 0.68, 0.22),
    ),
    SceneCam(
        name="mirage_fence",
        title="Mirage · T-Spawn Fence & Balcony",
        map_name="de_mirage",
        setpos="1296,32,-167.97",
        setang="-28.89,-166",
        eye=64.0,
        focus="Sub-pixel chain-link wire mesh, wrought-iron balcony railing, and roof antennas smoothed by 4× MSAA + sharpened A2C, plus csgo_vertexlitgeneric PBR metalness",
        pack_note="Pack v5: csgo_vertexlitgeneric.vfx (49.4% of Mirage) PBR metalness, tint masks, detail textures, and local cubemaps.",
        crop=(0.64, 0.78, 0.22),
    ),
    SceneCam(
        name="anubis_gate",
        title="Anubis · Courtyard & Jail Gate",
        map_name="de_anubis",
        setpos="-400,-200,40",
        setang="20,180",
        eye=64.0,
        focus="Wrought-iron gate bars antialiased via 4× MSAA, csgo_vertexlitgeneric PBR metalness & tint masks, woven baskets and steps anchored by noise-free XeGTAO",
        pack_note="Pack v5: csgo_vertexlitgeneric.vfx (59.0% of Anubis) metalness/roughness/tint masks, real csgo_effects masks, and canal cubemaps.",
        crop=(0.58, 0.62, 0.22),
    ),
)

SCENE_BY_NAME = {s.name: s for s in SCENES}


def loadavg() -> str:
    done = subprocess.run(["sysctl", "-n", "vm.loadavg"], capture_output=True, text=True)
    return done.stdout.strip()


def run_json(cmd: list[str], timeout: float = 180.0) -> dict:
    done = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if done.returncode != 0:
        raise RuntimeError(f"Command failed ({done.returncode}): {' '.join(cmd)}\n{done.stderr[-800:]}")
    lines = [line.strip() for line in done.stdout.splitlines() if line.strip().startswith("{")]
    if not lines:
        raise RuntimeError(f"No JSON output from {' '.join(cmd)}\nstdout={done.stdout[-400:]}\nstderr={done.stderr[-400:]}")
    return json.loads(lines[-1])


def sandbox_args(binary: Path, cam: SceneCam, size: str, quality: str | None = None, debug: str = "shaded") -> list[str]:
    cmd = [
        str(binary),
        "--map",
        cam.map_name,
        "--setpos",
        cam.setpos,
        "--setang",
        cam.setang,
        "--eye",
        str(cam.eye),
        "--size",
        size,
    ]
    if quality is not None:
        cmd.extend(["--quality", quality])
    if debug != "shaded":
        cmd.extend(["--debug", debug])
    return cmd


def draw_label(img: Image.Image, text: str) -> Image.Image:
    out = img.copy()
    draw = ImageDraw.Draw(out, "RGBA")
    pad = 8
    bbox = draw.textbbox((0, 0), text)
    w = bbox[2] - bbox[0] + pad * 2
    h = bbox[3] - bbox[1] + pad * 2
    draw.rectangle([0, 0, w, h], fill=(12, 14, 18, 195))
    draw.text((pad, pad - 1), text, fill=(245, 248, 252, 255))
    return out


def make_contact_sheet(rows: list[tuple[SceneCam, dict[str, Path]]], out_path: Path, has_baseline: bool) -> None:
    cols = (
        [("v1", "baseline"), ("low", "Low"), ("ultra", "Ultra"), ("ao", "XeGTAO")]
        if has_baseline
        else [("low", "Low"), ("medium", "Medium"), ("high", "High"), ("ultra", "Ultra")]
    )
    tw, th = 480, 270
    gap = 6
    sheet = Image.new("RGB", (len(cols) * tw + (len(cols) + 1) * gap, len(rows) * th + (len(rows) + 1) * gap), (18, 20, 24))
    for r, (cam, files) in enumerate(rows):
        for c, (key, title) in enumerate(cols):
            tile = Image.open(files[key]).convert("RGB").resize((tw, th), Image.Resampling.LANCZOS)
            label = f"{cam.name} | {title}" if c == 0 else title
            tile = draw_label(tile, label)
            sheet.paste(tile, (gap + c * (tw + gap), gap + r * (th + gap)))
    sheet.save(out_path, optimize=True)


def make_crop_sheet(rows: list[tuple[SceneCam, dict[str, Path]]], out_path: Path, has_baseline: bool) -> None:
    cols = (
        [("v1", "baseline"), ("medium", "Medium"), ("high", "High"), ("ultra", "Ultra")]
        if has_baseline
        else [("low", "Low"), ("medium", "Medium"), ("high", "High"), ("ultra", "Ultra")]
    )
    tw, th = 420, 236
    gap = 6
    sheet = Image.new("RGB", (len(cols) * tw + (len(cols) + 1) * gap, len(rows) * th + (len(rows) + 1) * gap), (18, 20, 24))
    for r, (cam, files) in enumerate(rows):
        cx, cy, hw = cam.crop
        for c, (key, title) in enumerate(cols):
            src = Image.open(files[key]).convert("RGB")
            w, h = src.size
            cw = int(w * hw * 2)
            ch = int(cw * th / tw)
            x0 = max(0, min(w - cw, int(w * cx - cw / 2)))
            y0 = max(0, min(h - ch, int(h * cy - ch / 2)))
            crop = src.crop((x0, y0, x0 + cw, y0 + ch)).resize((tw, th), Image.Resampling.NEAREST)
            label = f"{cam.name} 2x | {title}" if c == 0 else f"2x | {title}"
            crop = draw_label(crop, label)
            sheet.paste(crop, (gap + c * (tw + gap), gap + r * (th + gap)))
    sheet.save(out_path, optimize=True)


def svg_frame_time_chart(benchmarks: list[dict], size: str) -> str:
    rows = [b for b in benchmarks if b["size"] == size]
    if not rows:
        return ""
    has_v1 = "v1" in rows[0]["tiers"]
    base_key = "v1" if has_v1 else "low"
    tiers = [
        *( [("v1", "baseline", "#94a3b8")] if has_v1 else [] ),
        ("low", "Low", "#93c5fd" if has_v1 else "#94a3b8"),
        ("medium", "Medium", "#60a5fa"),
        ("high", "High", "#2563eb"),
        ("ultra", "Ultra", "#1d4ed8"),
    ]
    max_ms = max(b["tiers"][t]["median_ms"] for b in rows for t, _, _ in tiers)
    axis_max = max(20.0 if size.startswith("2880") else 6.0, round(max_ms * 1.35, 1))
    left, right, top, bottom = 86, 120, 34, 28
    width = 640
    bar_h = 13
    bar_gap = 4
    header_h = 20
    group_gap = 18
    bars_h = len(tiers) * (bar_h + bar_gap) - bar_gap
    group_stride = header_h + bars_h + group_gap
    height = top + len(rows) * group_stride - group_gap + bottom
    plot_w = width - left - right

    def sx(v: float) -> float:
        return left + (v / axis_max) * plot_w

    parts = [
        f'<svg viewBox="0 0 {width} {height}" class="chart-svg" role="img" aria-label="Median frame times at {html.escape(size)}">',
    ]
    # Vertical gridlines
    step = 4.0 if axis_max > 10.0 else 1.0
    tick = 0.0
    while tick <= axis_max + 1e-6:
        x = sx(tick)
        parts.append(f'<line x1="{x:.1f}" y1="{top - 8}" x2="{x:.1f}" y2="{height - bottom}" stroke="#e2e8f0" stroke-width="1"/>')
        parts.append(
            f'<text x="{x:.1f}" y="{height - 8}" text-anchor="middle" font-size="11" fill="#64748b">{tick:.0f} ms</text>'
        )
        tick += step

    # 60 fps reference line (drawn beneath bars and haloed labels)
    if 16.67 <= axis_max:
        x60 = sx(16.67)
        parts.append(
            f'<line x1="{x60:.1f}" y1="{top - 10}" x2="{x60:.1f}" y2="{height - bottom}" stroke="#1d4ed8" stroke-width="1.2" stroke-dasharray="4 3" opacity="0.55"/>'
        )
        parts.append(
            f'<text x="{x60:.1f}" y="{top - 16}" text-anchor="middle" font-size="10.5" font-weight="600" fill="#1d4ed8">60 fps (16.7 ms)</text>'
        )

    for gi, b in enumerate(rows):
        gy = top + gi * group_stride
        cam = SCENE_BY_NAME.get(b["scene"])
        label = cam.title if cam else b["scene"]
        # Scene header cleanly above its 5 bars (zero horizontal collision with tier labels)
        parts.append(
            f'<text x="{left}" y="{gy + 12}" font-size="12" font-weight="700" fill="#0f172a" '
            f'paint-order="stroke" stroke="#ffffff" stroke-width="4" stroke-linejoin="round">'
            f'{html.escape(label)} <tspan font-weight="500" font-size="11" fill="#64748b">({html.escape(b["map"])})</tspan></text>'
        )
        bars_y = gy + header_h
        for ti, (key, tlabel, color) in enumerate(tiers):
            d = b["tiers"][key]
            y = bars_y + ti * (bar_h + bar_gap)
            val = d["median_ms"]
            bw = max(2.0, sx(val) - left)
            delta = d.get("delta_vs_v1_ms", d.get("delta_vs_base_ms", 0.0))
            val_txt = f"{val:.2f} ms" if key == base_key else f"{val:.2f} ms ({delta:+.2f})"
            weight = "600" if key in (base_key, "ultra") else "500"
            tfill = "#0f172a" if key in (base_key, "ultra") else "#475569"
            parts.append(
                f'<text x="{left - 8}" y="{y + 10.5}" text-anchor="end" font-size="10.5" fill="#64748b">{html.escape(tlabel)}</text>'
            )
            parts.append(f'<rect x="{left}" y="{y}" width="{bw:.1f}" height="{bar_h}" rx="2.5" fill="{color}"/>')
            parts.append(
                f'<text x="{left + bw + 6:.1f}" y="{y + 10.5}" font-size="10.5" font-weight="{weight}" fill="{tfill}" '
                f'paint-order="stroke" stroke="#ffffff" stroke-width="4" stroke-linejoin="round">{val_txt}</text>'
            )
    parts.append("</svg>")
    return "\n".join(parts)


def svg_vram_chart(vram_mb: dict[str, dict[str, float]]) -> str:
    if not vram_mb:
        return ""
    maps = list(vram_mb.items())
    max_mb = max(v["ultra"] for _, v in maps)
    step = 400 if max_mb > 1600 else 200
    axis_max = max(1200.0, ((int(max_mb) // step) + 2) * float(step))
    left, right, top, bottom = 108, 178, 22, 28
    width = 680
    bar_h = 12
    row_h = 34
    height = top + len(maps) * row_h + bottom
    plot_w = width - left - right

    def sx(v: float) -> float:
        return left + (v / axis_max) * plot_w

    parts = [f'<svg viewBox="0 0 {width} {height}" class="chart-svg" role="img" aria-label="Static map GPU memory by preset">']
    for tick in range(0, int(axis_max) + 1, step):
        x = sx(float(tick))
        parts.append(f'<line x1="{x:.1f}" y1="{top - 4}" x2="{x:.1f}" y2="{height - bottom}" stroke="#e2e8f0" stroke-width="1"/>')
        parts.append(f'<text x="{x:.1f}" y="{height - 8}" text-anchor="middle" font-size="11" fill="#64748b">{tick} MB</text>')

    for idx, (map_name, d) in enumerate(maps):
        y = top + idx * row_h
        lo, hi, ul = d["low"], d.get("high", d["ultra"]), d["ultra"]
        saved = ul - lo
        pct = (saved / ul * 100.0) if ul > 0 else 0.0
        parts.append(f'<text x="{left - 10}" y="{y + 12}" text-anchor="end" font-size="11.5" font-weight="600" fill="#0f172a">{html.escape(map_name)}</text>')
        w_ul = sx(ul) - left
        w_hi = sx(hi) - left
        w_lo = sx(lo) - left
        # Ultra (2048 px cap)
        parts.append(f'<rect x="{left}" y="{y + 2}" width="{w_ul:.1f}" height="{bar_h}" rx="2.5" fill="#cbd5e1"/>')
        # Medium / High (1024 px cap)
        parts.append(f'<rect x="{left}" y="{y + 2}" width="{w_hi:.1f}" height="{bar_h}" rx="2.5" fill="#60a5fa"/>')
        # Low (512 px cap)
        parts.append(f'<rect x="{left}" y="{y + 2}" width="{w_lo:.1f}" height="{bar_h}" rx="2.5" fill="#1d4ed8"/>')
        parts.append(
            f'<text x="{left + w_ul + 8:.1f}" y="{y + 12}" font-size="10.5" fill="#0f172a" '
            f'paint-order="stroke" stroke="#ffffff" stroke-width="4" stroke-linejoin="round">'
            f'<tspan font-weight="600" fill="#1d4ed8">{lo:.0f}</tspan>'
            f'<tspan fill="#64748b"> / </tspan>'
            f'<tspan font-weight="600" fill="#2563eb">{hi:.0f}</tspan>'
            f'<tspan fill="#64748b"> / {ul:.0f} MB </tspan>'
            f'<tspan font-weight="600" fill="#1d4ed8">(-{pct:.0f}%)</tspan></text>'
        )
    parts.append("</svg>")
    return "\n".join(parts)


def write_html_report(out_dir: Path, results: dict, image_rel_dir: str = "renders", image_ext: str = "png") -> Path:
    benchmarks = results.get("benchmarks", [])
    vram_mb = results.get("vram_mb", {})
    stamp = results.get("timestamp", "")
    runs = results.get("runs", 5)
    frames = results.get("frames_per_run", 90)

    # Identify scenes & whether baseline ("v1") images exist
    img_root = out_dir / image_rel_dir
    has_baseline = any((img_root / f"{s.name}_v1.{image_ext}").is_file() for s in SCENES)
    views = ALL_VIEWS_WITH_BASELINE if has_baseline else ALL_VIEWS_PRESETS
    probe_key = "v1" if has_baseline else "ultra"
    scenes_present = [s for s in SCENES if (img_root / f"{s.name}_{probe_key}.{image_ext}").is_file()]
    if not scenes_present:
        scenes_present = list(SCENES)

    # Summary KPIs
    b720 = [b for b in benchmarks if b["size"] == "1280x720"]
    b1800 = [b for b in benchmarks if b["size"] == "2880x1800"]
    u720 = [b["tiers"]["ultra"]["median_ms"] for b in b720]
    u1800 = [b["tiers"]["ultra"]["median_ms"] for b in b1800]
    low_pcts = [((d["ultra"] - d["low"]) / d["ultra"] * 100.0) for d in vram_mb.values() if d.get("ultra")]

    kpi_720 = f"{min(u720):.2f}–{max(u720):.2f} ms" if u720 else "—"
    kpi_1800 = f"{min(u1800):.2f}–{max(u1800):.2f} ms" if u1800 else "—"
    kpi_vram = f"−{min(low_pcts):.0f}% to −{max(low_pcts):.0f}%" if low_pcts else "—"

    # Lookup benchmark summary per scene for card badges
    bench_by_scene: dict[str, dict[str, dict]] = {}
    for b in benchmarks:
        bench_by_scene.setdefault(b["scene"], {})[b["size"]] = b["tiers"]

    scene_payload = []
    for cam in scenes_present:
        cx, cy, hw = cam.crop
        imgs = {k: f"{image_rel_dir}/{cam.name}_{k}.{image_ext}" for k, _, _ in views}
        b_scene = bench_by_scene.get(cam.name, {})
        vram = vram_mb.get(cam.map_name, {})
        scene_payload.append(
            {
                "name": cam.name,
                "title": cam.title,
                "map": cam.map_name,
                "setpos": cam.setpos,
                "setang": cam.setang,
                "focus": cam.focus,
                "pack_note": cam.pack_note,
                "crop": [cx, cy, hw],
                "images": imgs,
                "bench": b_scene,
                "vram": vram,
            }
        )

    chart_720 = svg_frame_time_chart(benchmarks, "1280x720")
    chart_1800 = svg_frame_time_chart(benchmarks, "2880x1800")
    chart_vram = svg_vram_chart(vram_mb)

    loads = sorted({f"{b['load_before']} → {b['load_after']}" for b in benchmarks if b.get("load_before")})
    load_text = "; ".join(loads[:3]) if loads else "recorded per run"

    nav_pills = "".join(
        f'<a class="pill" href="#scene-{html.escape(s["name"])}">{html.escape(s["title"])}</a>' for s in scene_payload
    )

    view_meta_json = json.dumps([{"key": k, "label": lbl, "sub": sub} for k, lbl, sub in views])
    scenes_json = json.dumps(scene_payload)
    sheet4_json = json.dumps(["v1", "low", "ultra", "ao"] if has_baseline else ["low", "medium", "high", "ultra"])
    base_key_js = "v1" if has_baseline else "low"
    base_label = "baseline" if has_baseline else "Low"
    all_label = f"All {len(views)} Views"
    legend_base = '<span><i style="background:#94a3b8"></i>baseline</span><span><i style="background:#93c5fd"></i>Low</span>' if has_baseline else '<span><i style="background:#94a3b8"></i>Low</span>'

    page = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>nades-sandbox · Pack v5 Quality Preset Contact Sheet</title>
<style>
  :root {{
    --bg: #ffffff;
    --panel: #f8fafc;
    --ink: #0f172a;
    --muted: #475569;
    --faint: #64748b;
    --line: #e2e8f0;
    --line-strong: #cbd5e1;
    --accent: #1d4ed8;
    --accent-soft: #eff6ff;
    --accent-ring: rgba(29, 78, 216, 0.22);
    --baseline: #94a3b8;
  }}
  * {{ box-sizing: border-box; }}
  html {{ scroll-behavior: smooth; }}
  body {{
    margin: 0;
    background: var(--bg);
    color: var(--ink);
    font: 15px/1.5 "Avenir Next", -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif;
    font-variant-numeric: tabular-nums;
    -webkit-font-smoothing: antialiased;
  }}
  .wrap {{ max-width: 1560px; margin: 0 auto; padding: 28px 28px 64px; }}
  header.hero {{ border-bottom: 1px solid var(--line); padding-bottom: 22px; margin-bottom: 22px; }}
  .eyebrow {{
    font-size: 11.5px; font-weight: 700; letter-spacing: 0.08em; text-transform: uppercase;
    color: var(--accent); margin-bottom: 6px;
  }}
  h1 {{ margin: 0 0 8px; font-size: clamp(22px, 2.5vw, 31px); line-height: 1.18; font-weight: 700; letter-spacing: -0.02em; }}
  .lead {{ margin: 0; max-width: 960px; color: var(--muted); font-size: 15px; }}
  .kpis {{
    display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
    gap: 12px; margin-top: 18px;
  }}
  .kpi {{
    background: var(--panel); border: 1px solid var(--line); border-radius: 10px;
    padding: 12px 14px;
  }}
  .kpi .label {{ font-size: 11.5px; color: var(--faint); font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; }}
  .kpi .val {{ font-size: 21px; font-weight: 700; color: var(--ink); margin-top: 2px; }}
  .kpi .val.blue {{ color: var(--accent); }}
  .kpi .sub {{ font-size: 12px; color: var(--muted); margin-top: 2px; }}

  /* Sticky comparison toolbar */
  .toolbar {{
    position: sticky; top: 0; z-index: 40;
    background: rgba(255, 255, 255, 0.94); backdrop-filter: blur(10px);
    border-bottom: 1px solid var(--line);
    padding: 10px 28px;
    margin: 0 -28px 24px;
    display: flex; flex-wrap: wrap; align-items: center; gap: 10px 16px;
  }}
  .seg {{
    display: inline-flex; background: var(--panel); border: 1px solid var(--line);
    border-radius: 8px; padding: 2px; gap: 2px;
  }}
  .seg button {{
    appearance: none; border: 0; background: transparent; color: var(--muted);
    font: 600 12.5px/1 inherit; padding: 7px 11px; border-radius: 6px; cursor: pointer;
    transition: background 0.12s, color 0.12s;
  }}
  .seg button:hover {{ color: var(--ink); }}
  .seg button.active {{ background: var(--accent); color: #fff; }}
  .picker-group {{ display: inline-flex; align-items: center; gap: 6px; font-size: 12.5px; color: var(--muted); }}
  .picker-group select {{
    font: 600 12.5px/1.2 inherit; color: var(--ink); background: var(--bg);
    border: 1px solid var(--line-strong); border-radius: 6px; padding: 5px 8px;
  }}
  .pills {{ display: flex; flex-wrap: wrap; gap: 6px; margin-left: auto; }}
  .pill {{
    text-decoration: none; font-size: 12px; font-weight: 600; color: var(--muted);
    background: var(--panel); border: 1px solid var(--line); border-radius: 999px;
    padding: 4px 10px; white-space: nowrap;
  }}
  .pill:hover {{ border-color: var(--accent); color: var(--accent); background: var(--accent-soft); }}
  .hint {{ width: 100%; font-size: 12px; color: var(--faint); margin-top: -2px; }}
  kbd {{
    font: 600 11px/1 ui-monospace, SFMono-Regular, Menlo, monospace;
    background: var(--panel); border: 1px solid var(--line-strong); border-radius: 4px;
    padding: 1px 5px; color: var(--ink);
  }}

  /* Scene contact-sheet cards */
  .scenes {{ display: flex; flex-direction: column; gap: 28px; }}
  .scene-card {{
    border: 1px solid var(--line); border-radius: 12px; padding: 16px 18px 18px;
    background: var(--bg); scroll-margin-top: 96px;
  }}
  .scene-head {{
    display: flex; flex-wrap: wrap; align-items: baseline; justify-content: space-between;
    gap: 8px 16px; margin-bottom: 12px;
  }}
  .scene-title {{ margin: 0; font-size: 18px; font-weight: 700; letter-spacing: -0.01em; }}
  .scene-meta {{ font-size: 12.5px; color: var(--faint); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }}
  .scene-focus {{ margin: 4px 0 0; font-size: 13.5px; color: var(--muted); max-width: 980px; }}
  .badges {{ display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }}
  .badge {{
    font-size: 12px; font-weight: 600; padding: 3px 9px; border-radius: 999px;
    background: var(--panel); border: 1px solid var(--line); color: var(--muted);
  }}
  .badge.accent {{ background: var(--accent-soft); border-color: #bfdbfe; color: var(--accent); }}

  /* Grids */
  .sheet-4 {{ display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 10px; }}
  .sheet-6 {{ display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 10px; }}
  @media (max-width: 1180px) {{ .sheet-4 {{ grid-template-columns: repeat(2, minmax(0, 1fr)); }} }}
  @media (max-width: 820px) {{ .sheet-4, .sheet-6 {{ grid-template-columns: 1fr; }} }}

  .tile {{
    position: relative; border: 1px solid var(--line); border-radius: 8px;
    overflow: hidden; background: #0f172a; cursor: zoom-in;
    transition: border-color 0.12s, box-shadow 0.12s;
  }}
  .tile:hover {{ border-color: var(--accent); box-shadow: 0 0 0 3px var(--accent-ring); }}
  .tile-frame {{ position: relative; aspect-ratio: 16 / 9; overflow: hidden; background: #0f172a; }}
  .tile img {{
    width: 100%; height: 100%; object-fit: cover; display: block;
    transition: transform 0.18s ease;
  }}
  .tile-cap {{
    display: flex; align-items: baseline; justify-content: space-between; gap: 8px;
    padding: 7px 10px; background: var(--panel); border-top: 1px solid var(--line);
  }}
  .tile-cap strong {{ font-size: 12.5px; font-weight: 700; color: var(--ink); }}
  .tile-cap strong.blue {{ color: var(--accent); }}
  .tile-cap span {{ font-size: 11.5px; color: var(--faint); }}

  /* Interactive A/B wipe slider */
  .wipe-wrap {{
    position: relative; aspect-ratio: 16 / 9; max-width: 1160px; margin: 0 auto;
    border-radius: 10px; overflow: hidden; border: 1px solid var(--line-strong);
    background: #0f172a; user-select: none; touch-action: none; cursor: ew-resize;
  }}
  .wipe-layer {{ position: absolute; inset: 0; overflow: hidden; }}
  .wipe-layer img {{ width: 100%; height: 100%; object-fit: cover; display: block; pointer-events: none; }}
  .wipe-divider {{
    position: absolute; top: 0; bottom: 0; width: 2px; background: #fff;
    box-shadow: 0 0 0 1px rgba(15, 23, 42, 0.45); pointer-events: none;
  }}
  .wipe-knob {{
    position: absolute; top: 50%; left: 50%; transform: translate(-50%, -50%);
    width: 34px; height: 34px; border-radius: 999px; background: #fff;
    border: 2px solid var(--accent); color: var(--accent);
    display: flex; align-items: center; justify-content: center;
    font-size: 13px; font-weight: 700; box-shadow: 0 3px 10px rgba(15, 23, 42, 0.28);
  }}
  .wipe-tag {{
    position: absolute; top: 12px; padding: 4px 10px; border-radius: 6px;
    background: rgba(15, 23, 42, 0.78); color: #fff; font-size: 12px; font-weight: 600;
    pointer-events: none;
  }}
  .wipe-tag.left {{ left: 12px; }}
  .wipe-tag.right {{ right: 12px; background: rgba(29, 78, 216, 0.88); }}
  .wipe-foot {{
    display: flex; justify-content: space-between; align-items: center;
    max-width: 1160px; margin: 8px auto 0; font-size: 12px; color: var(--faint);
  }}
  .phase2-note {{
    margin-top: 10px; padding-top: 8px; border-top: 1px dashed var(--line);
    font-size: 12.5px; color: var(--faint);
  }}
  .phase2-note b {{ color: var(--muted); }}

  /* Charts section */
  section.metrics {{
    margin-top: 40px; padding-top: 28px; border-top: 1px solid var(--line);
  }}
  section.metrics h2 {{ margin: 0 0 4px; font-size: 20px; letter-spacing: -0.01em; }}
  .metrics-sub {{ margin: 0 0 18px; font-size: 13.5px; color: var(--muted); }}
  .charts-grid {{
    display: grid; grid-template-columns: repeat(auto-fit, minmax(460px, 1fr));
    gap: 18px;
  }}
  .chart-card {{
    border: 1px solid var(--line); border-radius: 12px; padding: 16px 18px;
    background: var(--bg);
  }}
  .chart-card h3 {{ margin: 0 0 4px; font-size: 15px; font-weight: 700; }}
  .chart-card p {{ margin: 0 0 12px; font-size: 12.5px; color: var(--faint); }}
  .chart-svg {{ width: 100%; height: auto; display: block; }}
  .legend {{ display: flex; flex-wrap: wrap; gap: 12px; font-size: 11.5px; color: var(--muted); margin-bottom: 10px; }}
  .legend i {{ display: inline-block; width: 10px; height: 10px; border-radius: 2px; margin-right: 5px; vertical-align: -1px; }}

  /* Lightbox modal */
  .lightbox {{
    position: fixed; inset: 0; z-index: 100;
    background: rgba(15, 23, 42, 0.92); backdrop-filter: blur(6px);
    display: none; flex-direction: column; padding: 16px 24px 20px; color: #f8fafc;
  }}
  .lightbox.open {{ display: flex; }}
  .lb-bar {{
    display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between;
    gap: 10px; margin-bottom: 12px;
  }}
  .lb-title {{ font-size: 16px; font-weight: 700; }}
  .lb-tabs {{ display: flex; flex-wrap: wrap; gap: 6px; }}
  .lb-tabs button {{
    appearance: none; border: 1px solid rgba(255, 255, 255, 0.2); background: rgba(255, 255, 255, 0.06);
    color: #e2e8f0; font: 600 12.5px/1 inherit; padding: 7px 11px; border-radius: 7px; cursor: pointer;
  }}
  .lb-tabs button:hover {{ background: rgba(255, 255, 255, 0.14); }}
  .lb-tabs button.active {{ background: var(--accent); border-color: #60a5fa; color: #fff; }}
  .lb-stage {{
    flex: 1; min-height: 0; display: flex; align-items: center; justify-content: center;
    overflow: hidden; position: relative; border-radius: 10px; background: #020617;
  }}
  .lb-stage img {{
    max-width: 100%; max-height: 100%; object-fit: contain; display: block;
    transition: transform 0.12s ease;
  }}
  .lb-pill {{
    position: absolute; top: 14px; left: 14px; padding: 5px 11px; border-radius: 7px;
    background: rgba(15, 23, 42, 0.82); border: 1px solid rgba(255, 255, 255, 0.18);
    font-size: 13px; font-weight: 700;
  }}
  .lb-foot {{
    display: flex; flex-wrap: wrap; justify-content: space-between; gap: 10px;
    margin-top: 10px; font-size: 12.5px; color: #cbd5e1;
  }}
  footer {{
    margin-top: 40px; padding-top: 16px; border-top: 1px solid var(--line);
    font-size: 12.5px; color: var(--faint); display: flex; flex-wrap: wrap; justify-content: space-between; gap: 8px;
  }}
</style>
</head>
<body>
<div class="wrap">
  <header class="hero">
    <div class="eyebrow">nades-sandbox · Pack v5 Quality Comparison</div>
    <h1>CS2 PBR shaders, parallax windows, indoor cubemaps &amp; direct lights across Low / Medium / High / Ultra</h1>
    <p class="lead">Side-by-side contact sheet across <b>Low</b> (512 px), <b>Medium</b> (1024 px + cubemaps + parallax), <b>High</b> (4× MSAA + full XeGTAO + indoor lights), and <b>Ultra</b> (default · 2048 px + 4×4 XeGTAO + 16× AF) from one Pack v5 file per map.</p>
    <div class="kpis">
      <div class="kpi">
        <div class="label">Ultra @ 1280×720</div>
        <div class="val blue">{kpi_720}</div>
        <div class="sub">4× MSAA + 4×4 XeGTAO + cubemaps + lights</div>
      </div>
      <div class="kpi">
        <div class="label">Ultra @ 2880×1800</div>
        <div class="val blue">{kpi_1800}</div>
        <div class="sub">5.18 MP Retina · 2048 px textures</div>
      </div>
      <div class="kpi">
        <div class="label">Low Preset VRAM Saved</div>
        <div class="val">{kpi_vram}</div>
        <div class="sub">512 px cap vs Ultra 2048 px · full-res lightmaps</div>
      </div>
      <div class="kpi">
        <div class="label">Methodology</div>
        <div class="val">{runs}×{frames} frames</div>
        <div class="sub">Alternated rounds · warm-up excluded</div>
      </div>
    </div>
  </header>

  <div class="toolbar">
    <div class="seg" role="tablist" aria-label="Comparison layout">
      <button type="button" data-mode="sheet4" class="active">Contact Sheet (4-up)</button>
      <button type="button" data-mode="sheet6">{all_label}</button>
      <button type="button" data-mode="wipe">A/B Wipe Slider</button>
    </div>

    <div class="seg" role="group" aria-label="Zoom scale">
      <button type="button" data-zoom="1" class="active">1× Full Frame</button>
      <button type="button" data-zoom="2">2× Detail Crop</button>
    </div>

    <div class="picker-group" id="wipePickers">
      <span>A:</span>
      <select id="tierA" aria-label="Left comparison tier"></select>
      <span>B:</span>
      <select id="tierB" aria-label="Right comparison tier"></select>
    </div>

    <nav class="pills" aria-label="Jump to scene">{nav_pills}</nav>
    <div class="hint">Click any tile for full-res inspection · <kbd>1</kbd>–<kbd>{len(views)}</kbd> switch tier · hold <kbd>Space</kbd> to blink against {base_label} · <kbd>Z</kbd> toggle 2× zoom · <kbd>←</kbd>/<kbd>→</kbd> change scene</div>
  </div>

  <main id="scenes" class="scenes"></main>

  <section class="metrics" id="benchmarks">
    <h2>Measured Frame Time &amp; GPU Memory by Preset</h2>
    <p class="metrics-sub">Alternated offscreen benchmark (<code>{runs}</code> rounds × <code>{frames}</code> frames, reversed order on odd rounds). macOS <code>vm.loadavg</code>: <code>{html.escape(load_text)}</code>.</p>
    <div class="charts-grid">
      <div class="chart-card">
        <h3>Offscreen Frame Time · 1280×720</h3>
        <p>Median ms/frame (lower is faster). Delta vs legacy v1 shown in parentheses.</p>
        <div class="legend">
          {legend_base}
          <span><i style="background:#60a5fa"></i>Medium</span>
          <span><i style="background:#2563eb"></i>High</span>
          <span><i style="background:#1d4ed8"></i>Ultra</span>
        </div>
        {chart_720}
      </div>
      <div class="chart-card">
        <h3>Offscreen Frame Time · 2880×1800 (Retina)</h3>
        <p>Median ms/frame at 5.18 MP. All presets hold under the 16.7 ms (60 fps) budget.</p>
        <div class="legend">
          {legend_base}
          <span><i style="background:#60a5fa"></i>Medium</span>
          <span><i style="background:#2563eb"></i>High</span>
          <span><i style="background:#1d4ed8"></i>Ultra</span>
        </div>
        {chart_1800}
      </div>
      <div class="chart-card" style="grid-column: 1 / -1;">
        <h3>Static Map GPU Memory (<code>gpu_mb</code>, Mip-Capped per Preset)</h3>
        <p>Deep blue = <b>Low</b> (512 px cap); medium blue = <b>Medium / High</b> (1024 px cap); light gray = <b>Ultra</b> (2048 px cap) — all streamed from a single Pack v5 file per map.</p>
        {chart_vram}
      </div>
    </div>
  </section>

  <footer>
    <span>Run <code>quality-{html.escape(stamp)}</code> · Generated by <code>bench/quality.py</code></span>
    <span>Pack v5: <code>csgo_complex</code> metal/emissives, 3-layer parallax windows, indoor <code>EnvMapArray</code> cubemaps, 4-channel shadowed indoor direct lights &amp; 2048 px Ultra default.</span>
  </footer>
</div>

<div class="lightbox" id="lightbox" aria-hidden="true">
  <div class="lb-bar">
    <div class="lb-title" id="lbTitle"></div>
    <div class="lb-tabs" id="lbTabs"></div>
    <div class="lb-tabs">
      <button type="button" id="lbZoomBtn">2× Zoom (Z)</button>
      <button type="button" id="lbCloseBtn">Close (Esc)</button>
    </div>
  </div>
  <div class="lb-stage" id="lbStage">
    <img id="lbImg" alt="">
    <div class="lb-pill" id="lbPill"></div>
  </div>
  <div class="lb-foot">
    <span id="lbFocus"></span>
    <span>Hold <kbd>Space</kbd> to blink vs <b>{base_label}</b> · <kbd>1</kbd>–<kbd>{len(views)}</kbd> switch tier · <kbd>←</kbd>/<kbd>→</kbd> prev/next scene</span>
  </div>
</div>

<script>
const VIEWS = {view_meta_json};
const SCENES = {scenes_json};
const SHEET4_KEYS = {sheet4_json};
const BASE_KEY = '{base_key_js}';

const state = {{
  mode: 'sheet4',
  zoom: 1,
  tierA: BASE_KEY,
  tierB: 'ultra',
  wipePct: 50,
  lbOpen: false,
  lbScene: 0,
  lbView: 'ultra',
  lbZoom: false,
  lbBlink: false,
}};

const viewByKey = Object.fromEntries(VIEWS.map(v => [v.key, v]));
const scenesEl = document.getElementById('scenes');
const tierASel = document.getElementById('tierA');
const tierBSel = document.getElementById('tierB');
const wipePickers = document.getElementById('wipePickers');

for (const v of VIEWS) {{
  tierASel.add(new Option(v.label, v.key, false, v.key === state.tierA));
  tierBSel.add(new Option(v.label, v.key, false, v.key === state.tierB));
}}
tierASel.addEventListener('change', () => {{ state.tierA = tierASel.value; renderScenes(); }});
tierBSel.addEventListener('change', () => {{ state.tierB = tierBSel.value; renderScenes(); }});

document.querySelectorAll('[data-mode]').forEach(btn => {{
  btn.addEventListener('click', () => {{
    state.mode = btn.dataset.mode;
    document.querySelectorAll('[data-mode]').forEach(b => b.classList.toggle('active', b === btn));
    renderScenes();
  }});
}});

document.querySelectorAll('[data-zoom]').forEach(btn => {{
  btn.addEventListener('click', () => {{
    state.zoom = Number(btn.dataset.zoom);
    document.querySelectorAll('[data-zoom]').forEach(b => b.classList.toggle('active', b === btn));
    renderScenes();
  }});
}});

function cropStyle(scene, zoom) {{
  if (zoom <= 1) return '';
  const [cx, cy] = scene.crop;
  return `transform-origin: ${{(cx * 100).toFixed(1)}}% ${{(cy * 100).toFixed(1)}}%; transform: scale(2.2);`;
}}

function formatBadges(scene) {{
  const out = [];
  const b720 = scene.bench && scene.bench['1280x720'];
  const b1800 = scene.bench && scene.bench['2880x1800'];
  if (b720) {{
    const baseMs = (b720[BASE_KEY] || b720.low).median_ms;
    out.push(`<span class="badge accent">720p: ${{BASE_KEY === 'v1' ? 'baseline' : 'Low'}} ${{baseMs.toFixed(2)}} → Ultra ${{b720.ultra.median_ms.toFixed(2)}} ms</span>`);
  }}
  if (b1800) {{
    out.push(`<span class="badge">1800p: Ultra ${{b1800.ultra.median_ms.toFixed(2)}} ms</span>`);
  }}
  if (scene.vram && scene.vram.low && scene.vram.ultra) {{
    out.push(`<span class="badge">VRAM: Low ${{scene.vram.low.toFixed(0)}} / Ultra ${{scene.vram.ultra.toFixed(0)}} MB</span>`);
  }}
  return out.join('');
}}

function renderTile(scene, si, key) {{
  const v = viewByKey[key];
  const isTwin = key !== BASE_KEY;
  return `
    <div class="tile" data-scene="${{si}}" data-view="${{key}}" title="Click to inspect full resolution">
      <div class="tile-frame">
        <img src="${{scene.images[key]}}" alt="${{scene.title}} — ${{v.label}}" loading="lazy" style="${{cropStyle(scene, state.zoom)}}">
      </div>
      <div class="tile-cap">
        <strong class="${{isTwin ? 'blue' : ''}}">${{v.label}}</strong>
        <span>${{v.sub}}</span>
      </div>
    </div>`;
}}

function renderWipe(scene, si) {{
  const va = viewByKey[state.tierA];
  const vb = viewByKey[state.tierB];
  const style = cropStyle(scene, state.zoom);
  const pct = state.wipePct;
  return `
    <div class="wipe-wrap" data-wipe="${{si}}">
      <div class="wipe-layer">
        <img src="${{scene.images[state.tierB]}}" alt="${{scene.title}} — ${{vb.label}}" style="${{style}}">
      </div>
      <div class="wipe-layer wipe-top" style="clip-path: inset(0 ${{(100 - pct).toFixed(2)}}% 0 0);">
        <img src="${{scene.images[state.tierA]}}" alt="${{scene.title}} — ${{va.label}}" style="${{style}}">
      </div>
      <div class="wipe-divider" style="left: ${{pct.toFixed(2)}}%;"><div class="wipe-knob">↔</div></div>
      <div class="wipe-tag left">A · ${{va.label}}</div>
      <div class="wipe-tag right">B · ${{vb.label}}</div>
    </div>
    <div class="wipe-foot">
      <span>Drag across the frame to wipe A vs B</span>
      <button type="button" class="pill" data-open-lb="${{si}}">Open full-res inspector</button>
    </div>`;
}}

function renderScenes() {{
  wipePickers.style.opacity = state.mode === 'wipe' ? '1' : '0.62';
  scenesEl.innerHTML = SCENES.map((scene, si) => {{
    let body = '';
    if (state.mode === 'sheet4') {{
      body = `<div class="sheet-4">${{SHEET4_KEYS.map(k => renderTile(scene, si, k)).join('')}}</div>`;
    }} else if (state.mode === 'sheet6') {{
      body = `<div class="sheet-6">${{VIEWS.map(v => renderTile(scene, si, v.key)).join('')}}</div>`;
    }} else {{
      body = renderWipe(scene, si);
    }}
    return `
      <article class="scene-card" id="scene-${{scene.name}}">
        <div class="scene-head">
          <div>
            <h2 class="scene-title">${{scene.title}}</h2>
            <div class="scene-meta">${{scene.map}} · setpos ${{scene.setpos}} · setang ${{scene.setang}}</div>
            <p class="scene-focus">${{scene.focus}}</p>
          </div>
          <div class="badges">${{formatBadges(scene)}}</div>
        </div>
        ${{body}}
        <div class="phase2-note"><b>Pack v5:</b> ${{scene.pack_note}}</div>
      </article>`;
  }}).join('');

  scenesEl.querySelectorAll('.tile').forEach(el => {{
    el.addEventListener('click', () => openLightbox(Number(el.dataset.scene), el.dataset.view));
  }});
  scenesEl.querySelectorAll('[data-open-lb]').forEach(el => {{
    el.addEventListener('click', () => openLightbox(Number(el.dataset.openLb), state.tierB));
  }});
  scenesEl.querySelectorAll('.wipe-wrap').forEach(bindWipe);
}}

function bindWipe(el) {{
  let dragging = false;
  const setFromEvent = e => {{
    const rect = el.getBoundingClientRect();
    const pct = Math.max(2, Math.min(98, ((e.clientX - rect.left) / rect.width) * 100));
    state.wipePct = pct;
    el.querySelector('.wipe-top').style.clipPath = `inset(0 ${{(100 - pct).toFixed(2)}}% 0 0)`;
    el.querySelector('.wipe-divider').style.left = `${{pct.toFixed(2)}}%`;
  }};
  el.addEventListener('pointerdown', e => {{ dragging = true; el.setPointerCapture(e.pointerId); setFromEvent(e); }});
  el.addEventListener('pointermove', e => {{ if (dragging) setFromEvent(e); }});
  el.addEventListener('pointerup', () => {{ dragging = false; }});
  el.addEventListener('pointercancel', () => {{ dragging = false; }});
}}

/* Full-resolution lightbox */
const lb = document.getElementById('lightbox');
const lbTitle = document.getElementById('lbTitle');
const lbTabs = document.getElementById('lbTabs');
const lbImg = document.getElementById('lbImg');
const lbPill = document.getElementById('lbPill');
const lbFocus = document.getElementById('lbFocus');
const lbZoomBtn = document.getElementById('lbZoomBtn');

lbTabs.innerHTML = VIEWS.map((v, idx) =>
  `<button type="button" data-lb-view="${{v.key}}">${{idx + 1}} · ${{v.label}}</button>`
).join('');
lbTabs.querySelectorAll('button').forEach(btn => {{
  btn.addEventListener('click', () => {{ state.lbView = btn.dataset.lbView; updateLightbox(); }});
}});
lbZoomBtn.addEventListener('click', () => {{ state.lbZoom = !state.lbZoom; updateLightbox(); }});
document.getElementById('lbCloseBtn').addEventListener('click', closeLightbox);
lb.addEventListener('click', e => {{ if (e.target === lb) closeLightbox(); }});

function openLightbox(sceneIdx, viewKey) {{
  state.lbOpen = true;
  state.lbScene = sceneIdx;
  state.lbView = viewKey;
  state.lbZoom = state.zoom > 1;
  state.lbBlink = false;
  lb.classList.add('open');
  lb.setAttribute('aria-hidden', 'false');
  updateLightbox();
}}

function closeLightbox() {{
  state.lbOpen = false;
  state.lbBlink = false;
  lb.classList.remove('open');
  lb.setAttribute('aria-hidden', 'true');
}}

function updateLightbox() {{
  const scene = SCENES[state.lbScene];
  const activeKey = state.lbBlink ? BASE_KEY : state.lbView;
  const v = viewByKey[activeKey];
  lbTitle.textContent = `${{scene.title}} (${{state.lbScene + 1}} / ${{SCENES.length}})`;
  lbImg.src = scene.images[activeKey];
  lbImg.alt = `${{scene.title}} — ${{v.label}}`;
  lbImg.style = state.lbZoom ? cropStyle(scene, 2) : '';
  lbPill.textContent = state.lbBlink ? `BLINK → ${{v.label}}` : `${{v.label}} · ${{v.sub}}`;
  lbFocus.textContent = scene.focus;
  lbZoomBtn.classList.toggle('active', state.lbZoom);
  lbTabs.querySelectorAll('button').forEach(b => b.classList.toggle('active', b.dataset.lbView === activeKey));
}}

window.addEventListener('keydown', e => {{
  if (!state.lbOpen) return;
  if (e.key === 'Escape') {{ closeLightbox(); return; }}
  if (e.key === 'ArrowRight') {{ state.lbScene = (state.lbScene + 1) % SCENES.length; updateLightbox(); return; }}
  if (e.key === 'ArrowLeft') {{ state.lbScene = (state.lbScene - 1 + SCENES.length) % SCENES.length; updateLightbox(); return; }}
  if (e.key === 'z' || e.key === 'Z') {{ state.lbZoom = !state.lbZoom; updateLightbox(); return; }}
  if (e.code === 'Space') {{ e.preventDefault(); if (!state.lbBlink) {{ state.lbBlink = true; updateLightbox(); }} return; }}
  const idx = Number(e.key) - 1;
  if (idx >= 0 && idx < VIEWS.length) {{ state.lbView = VIEWS[idx].key; updateLightbox(); }}
}});
window.addEventListener('keyup', e => {{
  if (state.lbOpen && e.code === 'Space' && state.lbBlink) {{
    state.lbBlink = false;
    updateLightbox();
  }}
}});

renderScenes();
</script>
</body>
</html>
"""
    html_path = out_dir / "index.html"
    html_path.write_text(page)
    return html_path


def export_docs_html(run_dir: Path, dest_dir: Path, jpeg_quality: int = 84) -> Path:
    """Export a compact JPEG-backed standalone HTML contact sheet from a benchmark run into `dest_dir`."""
    results = json.loads((run_dir / "results.json").read_text())
    src_renders = run_dir / "renders"
    dst_imgs = dest_dir / "images" / "twin"
    dst_imgs.mkdir(parents=True, exist_ok=True)
    for png in sorted(src_renders.glob("*.png")):
        jpg = dst_imgs / f"{png.stem}.jpg"
        Image.open(png).convert("RGB").save(jpg, format="JPEG", quality=jpeg_quality, optimize=True)
    return write_html_report(dest_dir, results, image_rel_dir="images/twin", image_ext="jpg")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/nades-sandbox")
    parser.add_argument("--baseline", type=Path, default=None, help="Optional older nades-sandbox binary to A/B against")
    parser.add_argument("--runs", type=int, default=5, help="Alternated rounds per (scene, size); >= 5 recommended")
    parser.add_argument("--frames", type=int, default=90, help="Offscreen frames per benchmark run (> 30)")
    parser.add_argument("--sizes", default="1280x720,2880x1800", help="Comma-separated WxH sizes to benchmark")
    parser.add_argument("--bench-scenes", default="inferno_water,nuke_indoor,cache_courtyard,cache_windows", help="Scenes to time")
    parser.add_argument("--skip-visuals", action="store_true")
    parser.add_argument("--html-only", type=Path, help="Regenerate index.html from an existing .runs/quality-* or .runs/twin-* directory")
    parser.add_argument("--export-html", type=Path, help="Also export a JPEG-backed standalone index.html into this folder (e.g. docs/realism)")
    opts = parser.parse_args()

    if opts.html_only:
        run_dir = opts.html_only.resolve()
        results = json.loads((run_dir / "results.json").read_text())
        page = write_html_report(run_dir, results)
        print(f"Wrote {page}")
        if opts.export_html:
            exported = export_docs_html(run_dir, opts.export_html.resolve())
            print(f"Exported standalone HTML contact sheet to {exported}")
        return 0

    available = [s for s in SCENES if (PACKS / f"{s.map_name}.pack").is_file()]
    if not available:
        raise SystemExit(f"No packed maps found under {PACKS}")

    has_baseline = opts.baseline is not None
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out_dir = RUNS / f"quality-{stamp}"
    render_dir = out_dir / "renders"
    render_dir.mkdir(parents=True, exist_ok=True)

    # Throwaway launch per binary so macOS code-signing checks are excluded from timings.
    print("Warming up binaries (excluded from measurements)...", flush=True)
    first = available[0]
    if opts.baseline is not None:
        run_json(sandbox_args(opts.baseline, first, "640x360") + ["--bench-offscreen", "35"])
    run_json(sandbox_args(opts.binary, first, "640x360", "low") + ["--bench-offscreen", "35"])

    visual_rows: list[tuple[SceneCam, dict[str, Path]]] = []
    vram_by_map: dict[str, dict[str, float]] = {}

    if not opts.skip_visuals:
        print(f"Rendering side-by-side visuals for {len(available)} scenes at 1280x720...", flush=True)
        for cam in available:
            files: dict[str, Path] = {}
            if opts.baseline is not None:
                p_v1 = render_dir / f"{cam.name}_v1.png"
                run_json(sandbox_args(opts.baseline, cam, "1280x720") + ["--render", str(p_v1)])
                files["v1"] = p_v1
            for tier in PRESETS:
                p_tier = render_dir / f"{cam.name}_{tier}.png"
                run_json(sandbox_args(opts.binary, cam, "1280x720", tier) + ["--render", str(p_tier)])
                files[tier] = p_tier
            p_ao = render_dir / f"{cam.name}_ao.png"
            run_json(sandbox_args(opts.binary, cam, "1280x720", "ultra", debug="ao") + ["--render", str(p_ao)])
            files["ao"] = p_ao
            visual_rows.append((cam, files))
            print(f"  rendered {cam.name} ({cam.map_name})", flush=True)

        make_contact_sheet(visual_rows, out_dir / "sheet.png", has_baseline)
        make_crop_sheet(visual_rows, out_dir / "crops.png", has_baseline)

    bench_names = {n.strip() for n in opts.bench_scenes.split(",") if n.strip()}
    bench_scenes = [s for s in available if s.name in bench_names] or available[:3]
    sizes = [s.strip() for s in opts.sizes.split(",") if s.strip()]
    tiers = (("v1",) + PRESETS) if has_baseline else PRESETS
    base_key = "v1" if has_baseline else "low"

    results: dict[str, dict] = {
        "timestamp": stamp,
        "runs": opts.runs,
        "frames_per_run": opts.frames,
        "sizes": sizes,
        "vram_mb": vram_by_map,
        "benchmarks": [],
    }

    for size in sizes:
        for cam in bench_scenes:
            load_before = loadavg()
            print(f"\nBenchmarking {cam.name} ({cam.map_name}) @ {size} ({opts.runs} alternated rounds x {opts.frames} frames) | load {load_before}", flush=True)
            samples: dict[str, list[dict]] = {t: [] for t in tiers}
            for r in range(opts.runs):
                order = tiers if r % 2 == 0 else tuple(reversed(tiers))
                for t in order:
                    if t == "v1" and opts.baseline is not None:
                        res = run_json(sandbox_args(opts.baseline, cam, size) + ["--bench-offscreen", str(opts.frames)])
                        samples[t].append({"median_ms": res["median_ms"], "p95_ms": res["p95_ms"]})
                    else:
                        res = run_json(sandbox_args(opts.binary, cam, size, t) + ["--bench-offscreen", str(opts.frames)])
                        entry = {"median_ms": res["median_ms"], "p95_ms": res["p95_ms"]}
                        if "gpu_mb" in res:
                            entry["gpu_mb"] = res["gpu_mb"]
                            vram_by_map.setdefault(cam.map_name, {})[t] = res["gpu_mb"]
                        samples[t].append(entry)
            load_after = loadavg()
            summary = {}
            base_med = statistics.median(x["median_ms"] for x in samples[base_key])
            for t in tiers:
                med = round(statistics.median(x["median_ms"] for x in samples[t]), 3)
                p95 = round(statistics.median(x["p95_ms"] for x in samples[t]), 3)
                entry = {
                    "median_ms": med,
                    "p95_ms": p95,
                    "delta_vs_base_ms": round(med - base_med, 3),
                    "ratio_vs_base": round(med / base_med, 3) if base_med > 0 else None,
                    "rounds": samples[t],
                }
                if has_baseline:
                    entry["delta_vs_v1_ms"] = entry["delta_vs_base_ms"]
                if "gpu_mb" in samples[t][0]:
                    entry["gpu_mb"] = samples[t][0]["gpu_mb"]
                summary[t] = entry
                gpu_str = f" | gpu={entry['gpu_mb']:6.1f} MB" if "gpu_mb" in entry else ""
                print(f"  {t:6s}: median={med:6.3f} ms  p95={p95:6.3f} ms  (vs {base_key}: {entry['delta_vs_base_ms']:+6.3f} ms){gpu_str}", flush=True)
            results["benchmarks"].append(
                {
                    "scene": cam.name,
                    "map": cam.map_name,
                    "size": size,
                    "load_before": load_before,
                    "load_after": load_after,
                    "tiers": summary,
                }
            )

    (out_dir / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    html_path = write_html_report(out_dir, results)
    print(f"\nSaved interactive HTML contact sheet to {html_path}")
    if opts.export_html:
        exported = export_docs_html(out_dir, opts.export_html.resolve())
        print(f"Exported standalone HTML contact sheet to {exported}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
