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
}

#[derive(Debug, Error)]
pub enum GpuError {
    #[error("no GPU adapter: {0}")]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error("the GPU refused the device: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
}

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub capabilities: Capabilities,
}

/// The instance: Metal on macOS, DX12 or Vulkan on Windows. None of them needs the display handle (GL would).
pub fn instance() -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::PRIMARY;
    wgpu::Instance::new(descriptor)
}

impl Gpu {
    /// The high-performance adapter (that can present to `surface`, when there is one: on Metal every adapter
    /// presents, so the device need not wait for the window), and a device with the adapter's own limits (big
    /// textures and buffers) and every wanted feature it has.
    pub fn new(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Result<Self, GpuError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: surface,
            ..Default::default()
        }))?;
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
        let capabilities = Capabilities {
            bc: features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            bindless: features.contains(bindless),
            mappable_primary: features.contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS),
            timestamps: features.contains(wgpu::Features::TIMESTAMP_QUERY),
        };
        Ok(Self { instance, adapter, device, queue, capabilities })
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
