//! GPU window present. Terminal panes are drawn by the atlas renderer.
//! Chrome is the CPU framebuffer, with pane cells left transparent so the
//! pane layer shows through. Init failure is the caller's signal to fall
//! back to softbuffer.

use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use winit::window::Window;

/// CPU pixel layout is `0xAARRGGBB`.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadOrder {
    Bgra,
    /// Kept for the packing test and if the cpu texture ever becomes RGBA.
    #[allow(dead_code)]
    Rgba,
}

pub struct GpuPresent {
    surface: wgpu::Surface<'static>,
    renderer: prismattyc_gpu::Renderer,
    config: wgpu::SurfaceConfiguration,
    pixels: Vec<u32>,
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
            let adapter = request_adapter(&instance, None).ok()?;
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
) -> Result<wgpu::Adapter> {
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: surface,
        force_fallback_adapter: false,
    }))
    .context("no wgpu adapter (Vulkan/GL)")
}

fn request_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue)> {
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("prismattyc-host"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| anyhow!("wgpu device: {e}"))
}

impl GpuPresent {
    pub fn try_init(window: Arc<Window>) -> Result<Self> {
        match Self::try_init_backends(window.clone(), hardware_backends()) {
            Ok(present) => Ok(present),
            Err(error) => {
                eprintln!("prismattyc-host: hardware GPU unavailable ({error:#}); trying GL");
                Self::try_init_backends(window, wgpu::Backends::GL)
            }
        }
    }

    fn try_init_backends(window: Arc<Window>, backends: wgpu::Backends) -> Result<Self> {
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
                let adapter = request_adapter(&instance, Some(&surface))?;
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
            "prismattyc-host: GPU panes {} / {:?} / {format:?} / {present_mode:?} in {:?}",
            info.name,
            info.backend,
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
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(self.renderer.device(), &self.config);
        self.pixels
            .resize(width as usize * height as usize, 0x0012_1214);
        self.reset = true;
        Ok(())
    }

    pub fn present(&mut self) -> Result<()> {
        let width = self.config.width;
        let height = self.config.height;
        let mut chrome = Vec::with_capacity(width as usize * height as usize * 4);
        for pixel in &self.pixels {
            chrome.push(((*pixel >> 16) & 0xff) as u8);
            chrome.push(((*pixel >> 8) & 0xff) as u8);
            chrome.push((*pixel & 0xff) as u8);
            chrome.push(((*pixel >> 24) & 0xff) as u8);
        }
        let frame = prismattyc_gpu::FramePaint {
            width,
            height,
            reset: self.reset,
            panes: std::mem::take(&mut self.panes),
            chrome_rgba: Some(chrome),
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
        let _ = self.renderer.device().poll(wgpu::PollType::Poll);
        Ok(())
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
    const PREFERRED: [wgpu::PresentMode; 4] = [
        wgpu::PresentMode::AutoNoVsync,
        wgpu::PresentMode::Immediate,
        wgpu::PresentMode::Mailbox,
        wgpu::PresentMode::Fifo,
    ];
    for want in PREFERRED {
        if modes.contains(&want) {
            return want;
        }
    }
    wgpu::PresentMode::Fifo
}

#[cfg(test)]
fn prepare_upload(pixels: &mut [u32], order: UploadOrder) {
    match order {
        UploadOrder::Bgra => {
            for px in pixels {
                *px |= 0xFF00_0000;
            }
        }
        UploadOrder::Rgba => {
            for px in pixels {
                let r = (*px >> 16) & 0xFF;
                let g = (*px >> 8) & 0xFF;
                let b = *px & 0xFF;
                *px = r | (g << 8) | (b << 16) | 0xFF00_0000;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xrgb_with_alpha_is_bgra_le_bytes() {
        let mut px = [0x00AA_BBCC];
        prepare_upload(&mut px, UploadOrder::Bgra);
        assert_eq!(px[0], 0xFFAA_BBCC);
        assert_eq!(px[0].to_le_bytes(), [0xCC, 0xBB, 0xAA, 0xFF]);
    }

    #[test]
    fn rgba_swizzle_is_rgba_le_bytes() {
        let mut px = [0x00AA_BBCC];
        prepare_upload(&mut px, UploadOrder::Rgba);
        assert_eq!(px[0].to_le_bytes(), [0xAA, 0xBB, 0xCC, 0xFF]);
    }

    #[test]
    fn present_mode_prefers_no_vsync() {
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
