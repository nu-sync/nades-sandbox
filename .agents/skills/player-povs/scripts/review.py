#!/usr/bin/env python3
"""Record player POVs from demos and lay them out on one page to review.

    review.py --out target/pov-review  <match.dem>:<throw> [<match.dem>:<throw> ...]

For each throw: the scene file (nades-demo scene), the video from the player's eye (nades-sandbox --render-video
into ffmpeg), a strip of twelve frames, and a card on index.html with what the player held and when. A throw already
recorded in --out is kept, so the page can grow a few throws at a time; --redo records them again. Everything
written is a rendering or the user's demo data: keep --out out of git (target/ is ignored).

Run from the repository's root, after `cargo build --release`. Needs ffmpeg and ffprobe.
"""
import argparse, html, json, pathlib, subprocess, sys, time

ROOT = pathlib.Path(__file__).resolve().parents[4]
BIN = ROOT / "target" / "release"

CHECKS = [
    "Up to 0.0 s the camera is the player's eye: it moves and turns as they did, and the keys at the bottom left follow.",
    "Arms and gloves are in frame whenever something is held; the item is the one the timeline names.",
    "The round's other grenades are on the map: smokes and fires that stood then are in view where the player looked.",
    "The picture stops on the lineup and closes in: at the release, or before the jump or run-up of a throw that has one.",
    "After the close-up a jump or run-up plays through their eye; once the grenade has left the hand, no hands, keys or label.",
    "Then the camera follows the grenade through the air to where it goes off, and turns once round what it left.",
    "Nothing is grey or missing a texture, apart from the Push and Skeleton knives (and a camera inside a smoke).",
]
LIMITS = "Not drawn, by design so far: weapon skins and glove finishes, agent sleeves (arms are bare), bob and sway, shots, reloads and inspects, other players."


def run(args, **kw):
    return subprocess.run([str(a) for a in args], check=True, **kw)


def record(demo, throw, out, size, fps, redo):
    scratch = out / f".{demo.stem}-{throw}.json"
    said = run([BIN / "nades-demo", "scene", demo, "--throw", throw, "--out", scratch], capture_output=True, text=True).stderr.strip().splitlines()[-1]
    scene = json.loads(scratch.read_text())
    name = f"{scene['map']}-{int(throw):03d}"
    scratch.rename(out / f"{name}.json")
    video, strip = out / f"{name}.mp4", out / f"{name}.jpg"
    seconds = None
    if redo or not (video.is_file() and strip.is_file()):
        width, height = (int(x) for x in size.split("x"))
        request = out / f".{name}.request.json"
        request.write_text(json.dumps({"scene": scene, "shot": [{"move": "player", "throw": 0, "until_aim": True}, {"move": "lineup", "throw": 0, "after_player": True}], "width": width, "height": height, "fps": fps}))
        began = time.time()
        frames = subprocess.Popen([str(BIN / "nades-sandbox"), "--render-video", str(request)], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "image2pipe", "-vcodec", "png", "-framerate", fps, "-i", "pipe:0", "-an", "-c:v", "libx264", "-crf", "23", "-pix_fmt", "yuv420p", "-movflags", "+faststart", video], stdin=frames.stdout)
        errors = frames.stderr.read().decode()
        if frames.wait() != 0:
            sys.exit(f"{name}: the render failed: {errors.strip()[-600:]}")
        if "view models:" in errors:
            sys.exit(f"{name}: no view-model pack, so no hands. Run: ./target/release/nades-pack setup viewmodel")
        seconds = time.time() - began
        request.unlink()
        count = int(run(["ffprobe", "-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0", video], capture_output=True, text=True).stdout)
        run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", video, "-vf", f"select='not(mod(n\\,{max(count // 12, 1)}))',scale=480:-1,tile=4x3", "-frames:v", "1", "-q:v", "4", strip])
    print(f"{name}: {said}" + (f" ({seconds:.0f} s to record)" if seconds else " (kept)"), file=sys.stderr)
    return name, demo.name, said, scene


def card(name, demo, said, scene):
    throw = scene["throws"][0]
    track = throw["player"]
    held = track.get("held", [])
    spans = "".join(f'<li><b>{h["t"]:+.1f} s</b> {html.escape(h["item"])}</li>' for h in held)
    around = "".join(f'<li><b>{t["start"] - throw["start"]:+.1f} s</b> {html.escape(t.get("label") or t["grenade"])}</li>' for t in scene["throws"][1:])
    others = len(scene["throws"]) - 1
    return f"""
<section class="card" id="{name}">
  <h2>{html.escape(said.split(':')[0])} <span>{html.escape(said.split(':', 1)[1].split(',')[0].strip())}</span></h2>
  <p class="meta">{html.escape(scene['map'])} · throw {int(name.rsplit('-', 1)[1])} of {html.escape(demo)} · gloves {html.escape(str(track.get('gloves')))} · {html.escape(said.split(': ', 2)[-1])}</p>
  <video src="{name}.mp4" controls loop muted playsinline preload="metadata"></video>
  <a href="{name}.jpg"><img src="{name}.jpg" loading="lazy" alt="twelve frames of {name}"></a>
  <details open><summary>In the hand, seconds from the release</summary><ul class="held">{spans}</ul></details>
  <details><summary>{others} other throw(s) of the round on the map</summary><ul class="held">{around}</ul></details>
</section>"""


PAGE = """<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Player POVs to review</title>
<style>
  :root {{ color-scheme: light dark; --line: #8884; --dim: #888; }}
  body {{ font: 15px/1.5 system-ui, sans-serif; margin: 0 auto; max-width: 1500px; padding: 24px; }}
  h1 {{ margin: 0 0 4px; }} h2 {{ margin: 0; font-size: 18px; }} h2 span {{ color: var(--dim); font-weight: 400; }}
  .meta, .dim {{ color: var(--dim); font-size: 13px; margin: 2px 0 10px; }}
  nav a {{ margin-right: 12px; white-space: nowrap; }}
  .grid {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(560px, 1fr)); gap: 20px; margin-top: 20px; }}
  .card {{ border: 1px solid var(--line); border-radius: 10px; padding: 14px; }}
  video, img {{ width: 100%; border-radius: 6px; display: block; margin-bottom: 8px; background: #000; }}
  .held {{ display: flex; flex-wrap: wrap; gap: 4px 14px; list-style: none; padding: 0; margin: 6px 0 0; font-size: 13px; }}
  .held b {{ font-variant-numeric: tabular-nums; }}
  .box {{ border: 1px solid var(--line); border-radius: 10px; padding: 12px 16px; margin-top: 16px; }}
  .box ol {{ margin: 6px 0; padding-left: 22px; }}
  table {{ border-collapse: collapse; font-size: 13px; }} td, th {{ border: 1px solid var(--line); padding: 4px 10px; text-align: left; }}
</style>
<h1>Player POVs to review</h1>
<p class="dim">{count} throws, recorded {when}. Each video is the player's eye from 5 s before the grenade leaves the hand, then the aim and the grenade followed to what it leaves. Click a strip to open it full size.</p>
<nav>{links}</nav>
<div class="box"><b>What a right one looks like</b><ol>{checks}</ol><p class="dim">{limits}</p></div>
{notes}
<div class="grid">{cards}</div>
</html>
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("throws", nargs="+", metavar="DEMO:THROW")
    parser.add_argument("--out", required=True, type=pathlib.Path)
    parser.add_argument("--size", default="1280x720")
    parser.add_argument("--fps", default=30, type=int)
    parser.add_argument("--redo", action="store_true")
    parser.add_argument("--notes", type=pathlib.Path, help="an HTML fragment to put above the cards (what was done, what to look for)")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    done = []
    for spec in args.throws:
        demo, throw = spec.rsplit(":", 1)
        done.append(record(pathlib.Path(demo), throw, args.out, args.size, args.fps, args.redo))
    page = PAGE.format(
        count=len(done),
        when=time.strftime("%Y-%m-%d %H:%M"),
        links="".join(f'<a href="#{n}">{n}</a>' for n, *_ in done),
        checks="".join(f"<li>{html.escape(c)}</li>" for c in CHECKS),
        limits=html.escape(LIMITS),
        notes=args.notes.read_text() if args.notes else "",
        cards="".join(card(*d) for d in done),
    )
    (args.out / "index.html").write_text(page)
    print(args.out / "index.html")


if __name__ == "__main__":
    main()
