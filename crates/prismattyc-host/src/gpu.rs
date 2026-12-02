//! GPU window present. Terminal panes are drawn by the atlas renderer.
//! Chrome is the CPU framebuffer, with pane cells left transparent so the
//! pane layer shows through. Init failure is the caller's signal to fall
//! back to softbuffer.

use crate::frame_damage::{FrameDamage, PixelRect};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use winit::window::Window;

pub struct GpuPresent {
    surface: wgpu::Surface<'static>,
    renderer: prismattyc_gpu::Renderer,
    config: wgpu::SurfaceConfiguration,
    pixels: Vec<u32>,
    chrome_bytes: Vec<u8>,
    uploaded_pixels: Vec<u32>,
    panes: Vec<prismattyc_gpu::PanePaint>,
    reset: bool,
}

/// A wgpu instance, adapter and device made on a thread before the first
/// window exists, so its GPU present only has to make a surface.
struct Warm {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

static WARM: std::sync::Mutex<Option<std::thread::JoinHandle<Option<Warm>>>> =
    std::sync::Mutex::new(None);

/// Start making the GPU instance, adapter and device on a thread. The first
/// window's [`GpuPresent::try_init`] takes them.
pub fn start_warmup() {
    let thread = std::thread::Builder::new()
        .name("warmup-gpu".into())
        .spawn(|| {
            let instance = new_instance(hardware_backends());
            let adapter = request_adapter(&instance, None, false).ok()?;
            if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
                return None;
            }
            let (device, queue) = request_device(&adapter).ok()?;
            Some(Warm {
                instance,
                adapter,
                device,
                queue,
            })
        });
    if let (Ok(thread), Ok(mut warm)) = (thread, WARM.lock()) {
        *warm = Some(thread);
    }
}

fn take_warm() -> Option<Warm> {
    let thread = WARM.lock().ok()?.take()?;
    thread.join().ok().flatten()
}

fn new_instance(backends: wgpu::Backends) -> wgpu::Instance {
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    })
}

fn hardware_backends() -> wgpu::Backends {
    wgpu::Backends::VULKAN | wgpu::Backends::METAL | wgpu::Backends::DX12
}

fn request_adapter(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
    force_fallback_adapter: bool,
) -> Result<wgpu::Adapter> {
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: surface,
        force_fallback_adapter,
    }))
    .context("no wgpu adapter (Vulkan/GL)")
}

fn request_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue)> {
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("prismattyc-host"),
        required_features: wgpu::Features::empty(),
        required_limits:
            wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| anyhow!("wgpu device: {e}"))
}

impl GpuPresent {
    pub fn try_init(window: Arc<Window>) -> Result<Self> {
        match Self::try_init_backends(window.clone(), hardware_backends(), false) {
            Ok(present) => Ok(present),
            Err(error) => {
                eprintln!("prismattyc-host: hardware GPU unavailable ({error:#}); trying GL");
                Self::try_init_backends(window.clone(), wgpu::Backends::GL, false)
                    .or_else(|_| Self::try_init_backends(window, hardware_backends(), true))
            }
        }
    }

    fn try_init_backends(
        window: Arc<Window>,
        backends: wgpu::Backends,
        allow_software: bool,
    ) -> Result<Self> {
        let started = Instant::now();
        // Use the warmed device when its adapter can present to this window.
        let warmed = take_warm().and_then(|warm| {
            let surface = warm.instance.create_surface(window.clone()).ok()?;
            warm.adapter.is_surface_supported(&surface).then_some((
                surface,
                warm.instance,
                warm.adapter,
                warm.device,
                warm.queue,
            ))
        });
        let (surface, instance, adapter, device, queue) = match warmed {
            Some(warmed) => warmed,
            None => {
                let instance = new_instance(backends);
                let surface = instance
                    .create_surface(window.clone())
                    .map_err(|e| anyhow!("wgpu surface: {e}"))?;
                let adapter = request_adapter(&instance, Some(&surface), allow_software)?;
                if !allow_software && adapter.get_info().device_type == wgpu::DeviceType::Cpu {
                    anyhow::bail!("software adapter on hardware pass");
                }
                let (device, queue) = request_device(&adapter)?;
                (surface, instance, adapter, device, queue)
            }
        };
        let info = adapter.get_info();

        let caps = surface.get_capabilities(&adapter);
        let format = pick_present_format(&caps.formats)
            .ok_or_else(|| anyhow!("no usable surface format in {:?}", caps.formats))?;
        let present_mode = pick_present_mode(&caps.present_modes);
        let alpha_mode = caps
            .alpha_modes
            .iter()
            .copied()
            .find(|mode| *mode == wgpu::CompositeAlphaMode::Opaque)
            .or_else(|| caps.alpha_modes.first().copied())
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &config);
        let renderer = prismattyc_gpu::Renderer::from_parts(
            instance,
            device,
            queue,
            info.name.clone(),
            format,
        )?;

        eprintln!(
            "prismattyc-host: GPU panes {} / {:?} / {:?} / {format:?} / {present_mode:?} in {:?}",
            info.name,
            info.backend,
            info.device_type,
            started.elapsed()
        );
        if !info.driver.is_empty() {
            eprintln!("prismattyc-host: GPU driver {}", info.driver);
        }

        Ok(Self {
            surface,
            renderer,
            config,
            pixels: vec![0; width as usize * height as usize],
            chrome_bytes: Vec::new(),
            uploaded_pixels: Vec::new(),
            panes: Vec::new(),
            reset: true,
        })
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    pub fn set_panes(&mut self, panes: Vec<prismattyc_gpu::PanePaint>, reset: bool) {
        self.panes = panes;
        self.reset = reset;
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let width = width.max(1);
        let height = height.max(1);
        if self.config.width == width && self.config.height == height {
            return Ok(());
        }
        self.uploaded_pixels.clear();
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(self.renderer.device(), &self.config);
        self.pixels
            .resize(width as usize * height as usize, 0x0012_1214);
        self.reset = true;
        Ok(())
    }

    pub fn present(&mut self, damage: &FrameDamage) -> Result<(u32, usize)> {
        let width = self.config.width;
        let height = self.config.height;
        let full = [PixelRect::new(0, 0, width as usize, height as usize)];
        let initial = self.uploaded_pixels.is_empty();
        if initial {
            self.uploaded_pixels.resize(self.pixels.len(), 0);
        }
        let rects = match damage {
            _ if initial => &full[..],
            FrameDamage::Full => &full[..],
            FrameDamage::Rects(rects) => rects.as_slice(),
        };
        let mut uploaded = 0;
        for rect in rects {
            let Some(r) = rect.clipped(width as usize, height as usize) else {
                continue;
            };
            let r = if initial {
                r
            } else if let Some(changed) =
                changed_chrome(&self.pixels, &self.uploaded_pixels, width as usize, r)
            {
                changed
            } else {
                continue;
            };
            for y in r.y..r.y + r.height {
                let start = y * width as usize + r.x;
                let span = start..start + r.width;
                self.uploaded_pixels[span.clone()].copy_from_slice(&self.pixels[span]);
            }
            pack_chrome(&self.pixels, width as usize, r, &mut self.chrome_bytes);
            uploaded += self.chrome_bytes.len();
            self.renderer.upload_chrome(
                [width, height],
                [r.x as u32, r.y as u32],
                [r.width as u32, r.height as u32],
                &self.chrome_bytes,
            );
        }
        let frame = prismattyc_gpu::FramePaint {
            width,
            height,
            reset: self.reset,
            panes: std::mem::take(&mut self.panes),
        };
        self.reset = false;
        let gpu_frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(self.renderer.device(), &self.config);
                self.surface
                    .get_current_texture()
                    .map_err(|e| anyhow!("wgpu surface after reconfigure: {e}"))?
            }
            Err(e) => return Err(anyhow!("wgpu surface: {e}")),
        };
        let view = gpu_frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.renderer.render(&frame, &view)?;
        gpu_frame.present();
        Ok((self.renderer.stats().rows_uploaded, uploaded))
    }
}

fn pick_present_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    const PREFERRED: [wgpu::TextureFormat; 4] = [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ];
    for want in PREFERRED {
        if formats.contains(&want) {
            return Some(want);
        }
    }
    formats.first().copied()
}

fn pick_present_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    // On-demand present only — never pick a mode that implies a vsync poll loop.
    // We only submit when host.dirty. AutoNoVsync / Immediate avoid blocking the
    // event thread on the compositor clock.
    // Mailbox keeps the newest frame and does not block the commit on the
    // next vertical blank. Fifo is the fallback when the surface has no
    // low-latency mode.
    const PREFERRED: [wgpu::PresentMode; 4] = [
        wgpu::PresentMode::Mailbox,
        wgpu::PresentMode::AutoNoVsync,
        wgpu::PresentMode::Immediate,
        wgpu::PresentMode::Fifo,
    ];
    for want in PREFERRED {
        if modes.contains(&want) {
            return want;
        }
    }
    wgpu::PresentMode::Fifo
}

/// Damage from a chrome painter is conservative. Compare its rectangle with
/// the pixels already on the device before converting or queuing an upload.
fn changed_chrome(
    current: &[u32],
    previous: &[u32],
    stride: usize,
    r: PixelRect,
) -> Option<PixelRect> {
    let mut left = r.x + r.width;
    let mut right = r.x;
    let mut top = r.y + r.height;
    let mut bottom = r.y;
    for y in r.y..r.y + r.height {
        let start = y * stride + r.x;
        let range = start..start + r.width;
        let old = &previous[range.clone()];
        let new = &current[range];
        if new == old {
            continue;
        }
        let mut differences = new.iter().zip(old).enumerate().filter(|(_, (a, b))| a != b);
        if let Some((first, _)) = differences.next() {
            left = left.min(r.x + first);
            right = right.max(r.x + differences.next_back().map_or(first, |(i, _)| i) + 1);
            top = top.min(y);
            bottom = y + 1;
        }
    }
    (bottom > top).then(|| PixelRect::new(left, top, right - left, bottom - top))
}

fn pack_chrome(pixels: &[u32], stride: usize, rect: PixelRect, bytes: &mut Vec<u8>) {
    bytes.clear();
    for y in rect.y..rect.y + rect.height {
        let start = y * stride + rect.x;
        for pixel in &pixels[start..start + rect.width] {
            let [alpha, red, green, blue] = pixel.to_be_bytes();
            bytes.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_upload_copies_only_the_damaged_column_and_preserves_alpha() {
        let pixels = [0, 0x80112233, 0, 0, 0x00445566, 0];
        let mut packed = vec![0xff; 40];
        pack_chrome(&pixels, 3, PixelRect::new(1, 0, 1, 2), &mut packed);
        assert_eq!(packed, [0x11, 0x22, 0x33, 0x80, 0x44, 0x55, 0x66, 0x00]);
    }

    #[test]
    fn chrome_upload_bounds_exclude_unchanged_pixels_and_outside_damage() {
        let previous = [0; 12];
        let mut current = previous;
        let rect = PixelRect::new(1, 0, 3, 3);
        current[4] = 5;
        assert_eq!(changed_chrome(&current, &previous, 4, rect), None);
        current[6] = 1;
        current[11] = 2;
        assert_eq!(
            changed_chrome(&current, &previous, 4, rect),
            Some(PixelRect::new(2, 1, 2, 2))
        );
    }

    #[test]
    fn present_mode_prefers_no_vsync() {
        assert_eq!(
            pick_present_mode(&[wgpu::PresentMode::Fifo, wgpu::PresentMode::Mailbox]),
            wgpu::PresentMode::Mailbox
        );
        assert_eq!(
            pick_present_mode(&[wgpu::PresentMode::Fifo, wgpu::PresentMode::AutoNoVsync]),
            wgpu::PresentMode::AutoNoVsync
        );
        assert_eq!(
            pick_present_mode(&[wgpu::PresentMode::Fifo]),
            wgpu::PresentMode::Fifo
        );
    }

    #[test]
    fn format_prefers_linear_bgra() {
        assert_eq!(
            pick_present_format(&[
                wgpu::TextureFormat::Bgra8UnormSrgb,
                wgpu::TextureFormat::Bgra8Unorm,
            ]),
            Some(wgpu::TextureFormat::Bgra8Unorm)
        );
    }

    #[cfg(feature = "noop")]
    #[test]
    fn instance_enumerates_adapters_without_a_window() {
        let backends = wgpu::Backends::NOOP;
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions { enable: true },
                ..Default::default()
            },
            ..Default::default()
        });
        let adapters = instance.enumerate_adapters(backends);
        assert_eq!(
            adapters.len(),
            1,
            "the enabled noop backend has one adapter"
        );
        assert_eq!(adapters[0].get_info().backend, wgpu::Backend::Noop);
    }
}
