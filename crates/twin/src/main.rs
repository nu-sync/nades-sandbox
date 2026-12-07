//! `nades-twin`: standalone CLI for the clean-room digital twin map renderer.
//!
//! Mirrors `nades-sandbox`'s offscreen camera/render flags and adds `--quality low|medium|high|ultra`
//! and `--debug ao|normals|depth|albedo` so both renderers can be compared pixel-for-pixel and
//! millisecond-for-millisecond on identical cameras.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use nades_pack::Pack;
use nades_render::map::SharedTextureSource;
use nades_render::{Gpu, View};
use nades_twin::{DebugView, Quality, TwinMap};

const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const WARM_UP_FRAMES: usize = 20;

#[derive(Default)]
struct Args {
    map: String,
    packs: Option<PathBuf>,
    setpos: Option<[f32; 3]>,
    setang: Option<[f32; 2]>,
    eye: f32,
    size: (u32, u32),
    quality: Quality,
    debug: DebugView,
    render: Option<PathBuf>,
    bench_offscreen: Option<usize>,
    time: f32,
}

fn parse_args() -> Result<Args> {
    let mut args = Args { map: "de_cache".into(), eye: 64.0, size: (1280, 720), ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let next = |it: &mut std::iter::Skip<std::env::Args>, name: &str| -> Result<String> {
            it.next().with_context(|| format!("{name} requires a value"))
        };
        match flag.as_str() {
            "--map" => args.map = next(&mut it, "--map")?,
            "--packs" => args.packs = Some(PathBuf::from(next(&mut it, "--packs")?)),
            "--setpos" => {
                let raw = next(&mut it, "--setpos")?;
                let v: Vec<f32> = raw.split(',').map(str::trim).map(str::parse).collect::<Result<_, _>>().context("--setpos expects x,y,z")?;
                if v.len() != 3 {
                    bail!("--setpos needs 3 numbers, comma-separated");
                }
                args.setpos = Some([v[0], v[1], v[2]]);
            }
            "--setang" => {
                let raw = next(&mut it, "--setang")?;
                let v: Vec<f32> = raw.split(',').map(str::trim).map(str::parse).collect::<Result<_, _>>().context("--setang expects pitch,yaw")?;
                if v.len() != 2 {
                    bail!("--setang needs 2 numbers, comma-separated");
                }
                args.setang = Some([v[0], v[1]]);
            }
            "--eye" => args.eye = next(&mut it, "--eye")?.parse().context("--eye expects a float")?,
            "--size" => {
                let raw = next(&mut it, "--size")?;
                let (w, h) = raw.split_once('x').context("--size expects WxH")?;
                args.size = (w.parse().context("width")?, h.parse().context("height")?);
            }
            "--quality" => {
                args.quality = next(&mut it, "--quality")?.parse().map_err(anyhow::Error::msg)?;
            }
            "--debug" => {
                args.debug = match next(&mut it, "--debug")?.as_str() {
                    "shaded" | "none" => DebugView::Shaded,
                    "ao" => DebugView::Ao,
                    "normals" => DebugView::Normals,
                    "depth" => DebugView::Depth,
                    "albedo" => DebugView::Albedo,
                    "ibl" | "cubemaps" => DebugView::Ibl,
                    "lights" => DebugView::Lights,
                    other => bail!("unknown --debug '{other}' (expected shaded, ao, normals, depth, albedo, ibl, lights)"),
                };
            }
            "--render" => args.render = Some(PathBuf::from(next(&mut it, "--render")?)),
            "--bench-offscreen" => args.bench_offscreen = Some(next(&mut it, "--bench-offscreen")?.parse().context("--bench-offscreen expects an integer")?),
            "--time" => args.time = next(&mut it, "--time")?.parse().context("--time expects seconds")?,
            "--help" | "-h" => {
                eprintln!("usage: nades-twin --map <de_map> --setpos x,y,z --setang pitch,yaw [--eye 64] [--size 1280x720] [--quality low|medium|high|ultra] [--debug shaded|ao|normals|depth|albedo|ibl|lights] [--render out.png] [--bench-offscreen N]");
                std::process::exit(0);
            }
            other => bail!("unknown argument '{other}'"),
        }
    }
    if args.render.is_none() && args.bench_offscreen.is_none() {
        bail!("pass --render <out.png> and/or --bench-offscreen <n>");
    }
    Ok(args)
}

fn save_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    Ok(())
}

fn main() -> Result<()> {
    let start = Instant::now();
    let args = parse_args()?;
    let packs_dir = nades_config::packs(args.packs.as_deref())?.path;
    let pack_path = packs_dir.join(format!("{}.pack", args.map));
    let pack: &'static Pack = Box::leak(Box::new(Pack::open(&pack_path).with_context(|| format!("opening {}", pack_path.display()))?));
    let scene = pack.scene().context("reading pack scene")?;

    let shared_source = if scene.has_shared_textures() {
        let shared_path = nades_config::shared_textures_pack(&packs_dir);
        if !shared_path.is_file() {
            bail!("{} uses shared textures, but {} is missing", args.map, shared_path.display());
        }
        let sp: &'static Pack = Box::leak(Box::new(Pack::open(&shared_path).with_context(|| format!("opening {}", shared_path.display()))?));
        Some(SharedTextureSource::open(sp)?)
    } else {
        None
    };

    let gpu = Gpu::new(nades_render::instance(), None)?;
    if !gpu.capabilities.bindless {
        bail!("{} lacks texture binding arrays", gpu.name());
    }
    let cfg = args.quality.config();
    let t_load = start.elapsed().as_secs_f64() * 1e3;
    let map = TwinMap::new(&gpu.device, &gpu.queue, pack, &scene, shared_source.as_deref(), OFFSCREEN_FORMAT, cfg);
    let t_upload = start.elapsed().as_secs_f64() * 1e3;

    let (width, height) = args.size;
    let targets = map.targets(&gpu.device, &gpu.queue, width, height);
    let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("twin output"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let output_view = output.create_view(&Default::default());

    let setpos = args.setpos.unwrap_or([0.0, 0.0, 0.0]);
    let setang = args.setang.unwrap_or([0.0, 0.0]);
    let view = View::from_setpos(setpos, setang[0], setang[1], args.eye);

    let draw_once = |encoder: &mut wgpu::CommandEncoder| {
        map.render(&gpu.queue, encoder, &targets, &view, args.time, args.debug);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("twin present"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        map.present(&mut pass, &targets);
    };

    if let Some(out_path) = &args.render {
        // Two frames: first primes exposure/driver caches, second writes the crisp output (matches sandbox parity).
        let mut enc0 = gpu.device.create_command_encoder(&Default::default());
        draw_once(&mut enc0);
        gpu.queue.submit([enc0.finish()]);
        gpu.wait_idle();

        let padded_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("twin readback"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        draw_once(&mut enc);
        enc.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        gpu.queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        gpu.wait_idle();
        rx.recv()??;
        let mapped = slice.get_mapped_range()?;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height as usize {
            let at = row * padded_row as usize;
            rgba.extend_from_slice(&mapped[at..at + (width * 4) as usize]);
        }
        drop(mapped);
        readback.unmap();
        save_png(out_path, width, height, &rgba)?;
    }

    let mut bench_json = serde_json::Value::Null;
    if let Some(n) = args.bench_offscreen {
        let total = WARM_UP_FRAMES + n;
        let mut times = Vec::with_capacity(n);
        for k in 0..total {
            let t0 = Instant::now();
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            draw_once(&mut enc);
            gpu.queue.submit([enc.finish()]);
            gpu.wait_idle();
            if k >= WARM_UP_FRAMES {
                times.push(t0.elapsed().as_secs_f64() * 1e3);
            }
        }
        times.sort_by(f64::total_cmp);
        let median = times.get(times.len() / 2).copied().unwrap_or(0.0);
        let p95 = times.get((times.len() * 95) / 100).copied().unwrap_or(median);
        bench_json = serde_json::json!({
            "frames": n,
            "median_ms": (median * 100.0).round() / 100.0,
            "p95_ms": (p95 * 100.0).round() / 100.0,
        });
    }

    let report = serde_json::json!({
        "map": args.map,
        "quality": args.quality.name(),
        "size": [width, height],
        "msaa": cfg.msaa_samples,
        "ao": format!("{:?}", cfg.ao).to_lowercase(),
        "anisotropy": cfg.anisotropy,
        "max_texture_size": cfg.max_texture_size,
        "gpu_mb": ((map.gpu_bytes as f64) / (1024.0 * 1024.0) * 10.0).round() / 10.0,
        "water_draws": map.water_draws,
        "glass_draws": map.glass_draws,
        "env_maps": map.env_map_count,
        "indoor_lights": map.indoor_light_count,
        "load_ms": (t_load * 10.0).round() / 10.0,
        "upload_ms": ((t_upload - t_load) * 10.0).round() / 10.0,
        "total_ms": (start.elapsed().as_secs_f64() * 1e3 * 10.0).round() / 10.0,
        "bench": bench_json,
    });
    println!("{report}");
    Ok(())
}
