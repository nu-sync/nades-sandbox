//! The renderer: the GPU device, and a pack's map drawn in CS2's look ([`map`]): its materials, its baked light
//! (irradiance, directional irradiance and sun shadows), the sky and the 3D skybox, fog, then exposure, bloom, the tone
//! curve and the colour lookup table ([`post`]). Over it, the shown throw: its flight, bursts and fire ([`throw`]) and
//! its smoke ([`smoke`]). [`view`] holds the camera; [`yuv`] turns a presented frame into a video encoder's NV12.

pub mod hud;
pub mod viewmodel;
pub mod map;
pub mod memory;
pub mod post;
pub mod quality;
pub mod smoke;
pub mod throw;
pub mod timing;
pub mod upload;
pub mod view;
pub mod yuv;

pub use quality::{AoMode, Quality, QualityConfig};
pub use view::View;

use thiserror::Error;

/// What the device can do that the packs and the profiler rely on.
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    /// BC1–BC7 and BC6H textures: the game's own blocks, uploaded as they are stored.
    pub bc: bool,
    /// Texture binding arrays indexed per material: every texture of a map in one bind group.
    pub bindless: bool,
    /// Buffers the CPU writes straight into (Apple silicon's unified memory): no staging copy for geometry.
    pub mappable_primary: bool,
    /// GPU timestamps, for per-pass timings.
    pub timestamps: bool,
    /// Software/CPU fallback adapter (e.g. Mesa Lavapipe on headless Linux, WARP on Windows).
    pub software: bool,
}

#[derive(Debug, Error)]
pub enum GpuError {
    #[error("no GPU adapter: {0}")]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error("no hardware or software GPU adapter found (hardware: {hardware}; software fallback: {software}). On headless Linux, install a Vulkan ICD or Mesa Lavapipe (`mesa-vulkan-drivers`).")]
    NoAdapter {
        hardware: wgpu::RequestAdapterError,
        software: wgpu::RequestAdapterError,
    },
    #[error("the GPU refused the device: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("GPU adapter {adapter} ({backend:?}, {device_type:?}) is missing required rendering features: {missing}. {hint}")]
    MissingCapabilities {
        adapter: String,
        backend: wgpu::Backend,
        device_type: wgpu::DeviceType,
        missing: String,
        hint: &'static str,
    },
}

/// Options controlling GPU adapter selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuOptions {
    /// Request a software/CPU fallback adapter (`force_fallback_adapter: true`, e.g. Mesa Lavapipe) directly.
    pub force_software: bool,
}

static FORCE_SOFTWARE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets the process-wide software-adapter override (used by `--software`).
pub fn set_force_software(force: bool) {
    FORCE_SOFTWARE.store(force, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether software-adapter mode is enabled via [`set_force_software`] or `NADES_SANDBOX_SOFTWARE=1`.
pub fn force_software_enabled() -> bool {
    FORCE_SOFTWARE.load(std::sync::atomic::Ordering::Relaxed)
        || parse_env_bool(std::env::var("NADES_SANDBOX_SOFTWARE").ok().as_deref())
}

fn parse_env_bool(value: Option<&str>) -> bool {
    value.is_some_and(|raw| matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

impl GpuOptions {
    /// Reads adapter selection options from process-wide flags (`--software`) and `NADES_SANDBOX_SOFTWARE`.
    pub fn from_env() -> Self {
        Self { force_software: force_software_enabled() }
    }
}

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub capabilities: Capabilities,
}

/// The instance: Metal on macOS, DX12 or Vulkan on Windows, Vulkan on Linux. None of them needs the display handle (GL would).
pub fn instance() -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::PRIMARY;
    wgpu::Instance::new(descriptor)
}

impl Gpu {
    /// The high-performance adapter (that can present to `surface`, when there is one: on Metal every adapter
    /// presents, so the device need not wait for the window), and a device with the adapter's own limits (big
    /// textures and buffers) and every wanted feature it has.
    ///
    /// Automatically falls back to a software adapter (`force_fallback_adapter: true`, e.g. Mesa Lavapipe on
    /// GPU-less Linux containers) when no hardware adapter is available, or selects the software adapter directly
    /// when `--software` or `NADES_SANDBOX_SOFTWARE=1` is set.
    pub fn new(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Result<Self, GpuError> {
        Self::new_with_options(instance, surface, GpuOptions::from_env())
    }

    /// Like [`Gpu::new`], with explicit [`GpuOptions`].
    pub fn new_with_options(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>, options: GpuOptions) -> Result<Self, GpuError> {
        let adapter = if options.force_software {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: surface,
                force_fallback_adapter: true,
                ..Default::default()
            }))?
        } else {
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: surface,
                force_fallback_adapter: false,
                ..Default::default()
            })) {
                Ok(adapter) => adapter,
                Err(hardware) => {
                    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::LowPower,
                        compatible_surface: surface,
                        force_fallback_adapter: true,
                        ..Default::default()
                    }))
                    .map_err(|software| GpuError::NoAdapter { hardware, software })?;
                    let info = adapter.get_info();
                    eprintln!(
                        "nades-render: no hardware GPU adapter found; falling back to software adapter {} ({:?})",
                        info.name, info.backend
                    );
                    adapter
                }
            }
        };
        let bindless = wgpu::Features::TEXTURE_BINDING_ARRAY | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING;
        // BC volumes: the light probes' atlases
        let wanted = wgpu::Features::TEXTURE_COMPRESSION_BC | wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D | wgpu::Features::MAPPABLE_PRIMARY_BUFFERS | wgpu::Features::TIMESTAMP_QUERY | bindless;
        let features = adapter.features() & wanted;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("nades-sandbox"),
            required_features: features,
            required_limits: adapter.limits(),
            ..Default::default()
        }))?;
        let info = adapter.get_info();
        let capabilities = Capabilities {
            bc: features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            bindless: features.contains(bindless),
            mappable_primary: features.contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS),
            timestamps: features.contains(wgpu::Features::TIMESTAMP_QUERY),
            software: info.device_type == wgpu::DeviceType::Cpu,
        };
        Ok(Self { instance, adapter, device, queue, capabilities })
    }

    /// Checks that the adapter exposes the features required to render packed maps (`TEXTURE_BINDING_ARRAY`
    /// with non-uniform indexing, and `TEXTURE_COMPRESSION_BC`), returning an actionable error if any are missing.
    pub fn check_render_capabilities(&self) -> Result<(), GpuError> {
        let info = self.adapter.get_info();
        check_capabilities(self.capabilities, &info.name, info.backend, info.device_type)
    }

    /// The adapter's name, e.g. "Apple M5 Max".
    pub fn name(&self) -> String {
        self.adapter.get_info().name
    }

    /// Waits until the GPU has run everything submitted so far.
    pub fn wait_idle(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

fn check_capabilities(capabilities: Capabilities, adapter: &str, backend: wgpu::Backend, device_type: wgpu::DeviceType) -> Result<(), GpuError> {
    let mut missing = Vec::new();
    if !capabilities.bindless {
        missing.push("TEXTURE_BINDING_ARRAY / non-uniform texture indexing (per-material texture bind array)");
    }
    if !capabilities.bc {
        missing.push("TEXTURE_COMPRESSION_BC (BC1-BC7/BC6H packed map textures)");
    }
    if missing.is_empty() {
        return Ok(());
    }
    let hint = if device_type == wgpu::DeviceType::Cpu {
        "On headless Linux, install Mesa Lavapipe (`mesa-vulkan-drivers` >= 22.0) or run on a Vulkan-capable GPU."
    } else {
        "Update your Vulkan/Metal/DX12 driver, or retry with `--software` / `NADES_SANDBOX_SOFTWARE=1` on a host with Mesa Lavapipe."
    };
    Err(GpuError::MissingCapabilities {
        adapter: adapter.to_string(),
        backend,
        device_type,
        missing: missing.join("; "),
        hint,
    })
}

/// Waits until the GPU has run everything submitted so far, without holding wgpu's device lock ([`Submitted`]).
pub fn wait_unlocked(device: &wgpu::Device, queue: &wgpu::Queue) {
    Submitted::now(queue).wait(device);
}

/// The work submitted to the GPU until some moment, waited for without holding wgpu's device lock: for a thread that
/// waits beside a window's frames (a map opened in the background).
///
/// A blocking `Device::poll` holds the device's resource lock (wgpu-core's snatch lock, its read side) for as long as
/// it waits, and `Queue::present` takes its write side: while the other maps opened, the window's present waited for
/// the map thread's waits, up to 16–20 ms a frame and 48–95 ms in all. [`Submitted::wait`] polls without blocking,
/// which holds the lock an instant, and sleeps half a millisecond between polls. On macOS that sleep is 0.76 ms in the
/// user-initiated class; a utility thread's is stretched by the timers' coalescing (4.5 ms, median, up to 57 under load).
pub struct Submitted(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Submitted {
    /// Everything submitted to `queue` so far (and the writes it holds, which this submits).
    pub fn now(queue: &wgpu::Queue) -> Self {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        queue.on_submitted_work_done(move || flag.store(true, std::sync::atomic::Ordering::Release));
        Self(done)
    }

    /// Whether the GPU has run it, as of the device's last poll (by any thread: a submit polls too).
    pub fn done(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Waits until the GPU has run it.
    pub fn wait(&self, device: &wgpu::Device) {
        // a lost device fails the poll and runs no more callbacks
        while !self.done() && device.poll(wgpu::PollType::Poll).is_ok() && !self.done() {
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
    }
}

/// A swap-chain image taken straight from the window's layer, for the first frame. wgpu's Metal surface refuses to
/// hand one out until the window server reports the window visible (a guard against a stall when an occluded
/// window's drawables run out, gfx-rs/wgpu#8309), which a new window is only ≈40 ms after AppKit made it. A fresh
/// layer has every drawable free, so its first frame can be drawn and presented at once; the window then appears
/// with the map in it.
pub struct EarlyFrame {
    pub texture: wgpu::Texture,
    present: Box<dyn FnOnce()>,
    #[cfg(target_os = "macos")]
    drawable: objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_quartz_core::CAMetalDrawable>>,
}

impl EarlyFrame {
    /// The layer's next drawable as a texture `config` describes; None off macOS or where the layer has none.
    pub fn acquire(device: &wgpu::Device, surface: &wgpu::Surface<'_>, config: &wgpu::SurfaceConfiguration) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLDrawable as _, MTLTextureType};
            use objc2_quartz_core::CAMetalDrawable as _;
            use wgpu::hal::api::Metal;
            // SAFETY: the drawable's texture is the layer's configured format and size (`config`), it is only drawn
            // into by the frame it is acquired for, and `present` runs after that frame has finished on the GPU
            unsafe {
                let drawable = surface.as_hal::<Metal>()?.render_layer().lock().nextDrawable()?;
                let extent = wgpu::hal::CopyExtent { width: config.width, height: config.height, depth: 1 };
                let raw = wgpu::hal::metal::Device::texture_from_raw(drawable.texture(), config.format, MTLTextureType::Type2D, 1, 1, extent, None);
                let texture = device.create_texture_from_hal::<Metal>(
                    raw,
                    &wgpu::TextureDescriptor {
                        label: Some("first frame"),
                        size: wgpu::Extent3d { width: config.width, height: config.height, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: config.format,
                        usage: config.usage,
                        view_formats: &[],
                    },
                    // the frame clears it
                    wgpu::TextureUses::UNINITIALIZED,
                );
                let shown = drawable.clone();
                Some(Self { texture, present: Box::new(move || shown.present()), drawable })
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (device, surface, config);
            None
        }
    }

    /// Calls `seen` (on another thread) once the window server has put this frame on the display, with how long ago
    /// that was in ms, or None when it skipped the frame; never where that cannot be known. Call before
    /// [`EarlyFrame::present`].
    pub fn when_on_screen(&self, seen: impl Fn(Option<f64>) + Send + 'static) {
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::MTLDrawable;
            let handler = block2::RcBlock::new(move |drawable: std::ptr::NonNull<objc2::runtime::ProtocolObject<dyn MTLDrawable>>| {
                // SAFETY: Metal hands the handler the drawable it was added to, alive for the call
                let at = unsafe { drawable.as_ref() }.presentedTime();
                seen((at > 0.0).then(|| (objc2_quartz_core::CACurrentMediaTime() - at) * 1e3));
            });
            // SAFETY: the block is valid for the call, and Metal copies it to keep it
            unsafe { self.drawable.addPresentedHandler(block2::RcBlock::as_ptr(&handler)) };
        }
        #[cfg(not(target_os = "macos"))]
        let _ = seen;
    }

    /// Shows the frame; call once the GPU has finished drawing it.
    pub fn present(self) {
        (self.present)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_bool_parser_handles_truthy_and_falsy_values() {
        for truthy in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(parse_env_bool(Some(truthy)), "{truthy}");
        }
        for falsy in ["", "0", "false", "no", "off", "2"] {
            assert!(!parse_env_bool(Some(falsy)), "{falsy}");
        }
        assert!(!parse_env_bool(None));
    }

    #[test]
    fn capability_check_reports_missing_bindless_and_bc_clearly() {
        let full = Capabilities { bc: true, bindless: true, mappable_primary: false, timestamps: false, software: true };
        check_capabilities(full, "llvmpipe (LLVM 19.1.1, 256 bits)", wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu).unwrap();

        let no_bindless = Capabilities { bindless: false, ..full };
        let err = check_capabilities(no_bindless, "llvmpipe", wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu).unwrap_err().to_string();
        assert!(err.contains("TEXTURE_BINDING_ARRAY"), "{err}");
        assert!(!err.contains("TEXTURE_COMPRESSION_BC"), "{err}");
        assert!(err.contains("mesa-vulkan-drivers"), "{err}");

        let no_bc = Capabilities { bc: false, ..full };
        let err = check_capabilities(no_bc, "TestGPU", wgpu::Backend::Vulkan, wgpu::DeviceType::DiscreteGpu).unwrap_err().to_string();
        assert!(err.contains("TEXTURE_COMPRESSION_BC"), "{err}");
        assert!(!err.contains("TEXTURE_BINDING_ARRAY"), "{err}");
        assert!(err.contains("NADES_SANDBOX_SOFTWARE=1"), "{err}");

        let neither = Capabilities { bc: false, bindless: false, ..full };
        let err = check_capabilities(neither, "MinimalICD", wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu).unwrap_err().to_string();
        assert!(err.contains("TEXTURE_BINDING_ARRAY") && err.contains("TEXTURE_COMPRESSION_BC"), "{err}");
    }

    #[test]
    fn software_fallback_adapter_meets_render_capabilities_when_required() {
        let required = parse_env_bool(std::env::var("NADES_TEST_REQUIRE_SOFTWARE_GPU").ok().as_deref());
        let gpu = match Gpu::new_with_options(instance(), None, GpuOptions { force_software: true }) {
            Ok(gpu) => gpu,
            Err(e) if !required => {
                eprintln!("skipping software adapter check (no software adapter on host): {e}");
                return;
            }
            Err(e) => panic!("expected software fallback adapter (NADES_TEST_REQUIRE_SOFTWARE_GPU=1): {e}"),
        };
        gpu.check_render_capabilities().expect("software adapter must expose bindless + BC textures");
        assert!(gpu.capabilities.bindless);
        assert!(gpu.capabilities.bc);
    }
}
