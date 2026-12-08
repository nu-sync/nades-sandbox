//! GPU frame and pass timing utilities.
//!
//! - [`FrameGpuTimer`] tracks non-blocking submit-to-completion GPU latency across frames using
//!   `Queue::on_submitted_work_done` (zero GPU stalls, works on Metal, Vulkan, and DX12).
//! - [`GpuPassTimer`] wraps `wgpu::QuerySet` (`QueryType::Timestamp`) for hardware per-pass GPU
//!   timings on backends with calibrated timestamps (Vulkan and DX12; intentionally disabled on
//!   Metal where `wgpu` 30 timestamp queries read stale/uncalibrated, S38).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Non-blocking tracker for the most recently completed frame's submit-to-GPU-complete latency.
#[derive(Clone, Default)]
pub struct FrameGpuTimer {
    /// Last completed GPU duration in `f64::to_bits()`, or `u64::MAX` when unmeasured.
    last_ms_bits: Arc<AtomicU64>,
}

const UNMEASURED: u64 = u64::MAX;

impl FrameGpuTimer {
    pub fn new() -> Self {
        Self { last_ms_bits: Arc::new(AtomicU64::new(UNMEASURED)) }
    }

    /// Arm a completion callback on `queue` for work submitted at `submitted_at`.
    pub fn record_submission(&self, queue: &wgpu::Queue, submitted_at: Instant) {
        let slot = self.last_ms_bits.clone();
        queue.on_submitted_work_done(move || {
            let ms = submitted_at.elapsed().as_secs_f64() * 1e3;
            slot.store(ms.to_bits(), Ordering::Relaxed);
        });
    }

    /// Most recently completed frame's submit-to-GPU-complete time in milliseconds, or `None` if no
    /// frame has completed yet.
    pub fn last_ms(&self) -> Option<f64> {
        let bits = self.last_ms_bits.load(Ordering::Relaxed);
        (bits != UNMEASURED).then(|| f64::from_bits(bits))
    }
}

/// Hardware per-pass GPU timestamp query collector (Vulkan / DX12).
pub struct GpuPassTimer {
    query_set: wgpu::QuerySet,
    resolve_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    max_passes: u32,
    passes: Vec<(&'static str, u32, u32)>,
}

impl GpuPassTimer {
    /// Returns `Some` when the adapter supports calibrated `TIMESTAMP_QUERY` (Vulkan / DX12).
    /// Returns `None` on Metal (where `wgpu` 30 timestamp queries read stale/uncalibrated, S38) or
    /// when `capabilities.timestamps` is false.
    pub fn new(gpu: &crate::Gpu, max_passes: u32) -> Option<Self> {
        if !gpu.capabilities.timestamps || gpu.adapter.get_info().backend == wgpu::Backend::Metal {
            return None;
        }
        let max_passes = max_passes.max(1);
        let query_count = max_passes * 2;
        let query_set = gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("gpu pass timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: query_count,
        });
        let size = u64::from(query_count) * 8;
        let resolve_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu pass timestamps resolve"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu pass timestamps readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Some(Self { query_set, resolve_buf, readback_buf, max_passes, passes: Vec::with_capacity(max_passes as usize) })
    }

    /// Clears recorded pass slots for a new frame.
    pub fn reset(&mut self) {
        self.passes.clear();
    }

    fn alloc_pair(&mut self, name: &'static str) -> Option<(u32, u32)> {
        let idx = self.passes.len() as u32;
        if idx >= self.max_passes {
            return None;
        }
        let begin = idx * 2;
        let end = begin + 1;
        self.passes.push((name, begin, end));
        Some((begin, end))
    }

    /// Allocates a timestamp pair for a render pass.
    pub fn render_pass_writes(&mut self, name: &'static str) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let (begin, end) = self.alloc_pair(name)?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(end),
        })
    }

    /// Allocates a timestamp pair for a compute pass.
    pub fn compute_pass_writes(&mut self, name: &'static str) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let (begin, end) = self.alloc_pair(name)?;
        Some(wgpu::ComputePassTimestampWrites {
            query_set: &self.query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(end),
        })
    }

    /// Resolves recorded timestamps into the CPU-readable staging buffer.
    pub fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        let count = (self.passes.len() as u32) * 2;
        if count == 0 {
            return;
        }
        encoder.resolve_query_set(&self.query_set, 0..count, &self.resolve_buf, 0);
        encoder.copy_buffer_to_buffer(&self.resolve_buf, 0, &self.readback_buf, 0, u64::from(count) * 8);
    }

    /// Blocks until the resolved buffer is readable and returns `(pass_name, duration_ms)` pairs.
    pub fn read_blocking(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<(&'static str, f64)> {
        let count = (self.passes.len() as u32) * 2;
        if count == 0 {
            return Vec::new();
        }
        let bytes = u64::from(count) * 8;
        let slice = self.readback_buf.slice(0..bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        if rx.recv().ok().and_then(Result::ok).is_none() {
            return Vec::new();
        }
        let period_ns = f64::from(queue.get_timestamp_period());
        let Ok(data) = slice.get_mapped_range() else {
            self.readback_buf.unmap();
            return Vec::new();
        };
        let ticks: &[u64] = bytemuck::cast_slice(&data);
        let result = self
            .passes
            .iter()
            .map(|&(name, begin, end)| {
                let delta = ticks[end as usize].saturating_sub(ticks[begin as usize]);
                (name, delta as f64 * period_ns / 1e6)
            })
            .collect();
        drop(data);
        self.readback_buf.unmap();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_gpu_timer_starts_unmeasured_and_stores_ms() {
        let timer = FrameGpuTimer::new();
        assert_eq!(timer.last_ms(), None);
        timer.last_ms_bits.store(4.25f64.to_bits(), Ordering::Relaxed);
        assert_eq!(timer.last_ms(), Some(4.25));
    }
}
