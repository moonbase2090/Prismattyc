//! Adapter selection: hardware APIs first, then GL, then a software adapter.

#[cfg(not(target_arch = "wasm32"))]
use anyhow::{anyhow, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Hardware,
    Gl,
    Software,
}

pub struct GpuDevice {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub kind: BackendKind,
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_present() -> Result<GpuDevice> {
    if let Ok(device) = open(
        wgpu::Backends::VULKAN | wgpu::Backends::METAL | wgpu::Backends::DX12,
        false,
    ) {
        return Ok(device);
    }
    open(wgpu::Backends::GL, false).map_err(|error| anyhow!("no GPU adapter: {error}"))
}

/// Headless device for tests. Tries a real adapter, then the software Vulkan
/// adapter, then GL.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_headless() -> Result<GpuDevice> {
    let hardware = wgpu::Backends::VULKAN | wgpu::Backends::METAL | wgpu::Backends::DX12;
    if let Ok(device) = open(hardware, false) {
        return Ok(device);
    }
    if let Ok(device) = open(hardware, true) {
        return Ok(device);
    }
    open(wgpu::Backends::GL, false)
}

#[cfg(not(target_arch = "wasm32"))]
fn open(backends: wgpu::Backends, fallback: bool) -> Result<GpuDevice> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: fallback,
    }))
    .map_err(|error| anyhow!("{error}"))?;
    let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    if software && !fallback && backends != wgpu::Backends::GL {
        return Err(anyhow!("software adapter on hardware pass"));
    }
    let (device, queue) = request_device(&adapter)?;
    let kind = if software {
        BackendKind::Software
    } else if backends == wgpu::Backends::GL {
        BackendKind::Gl
    } else {
        BackendKind::Hardware
    };
    Ok(GpuDevice {
        instance,
        adapter,
        device,
        queue,
        kind,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue)> {
    let mut limits = wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits());
    limits.min_subgroup_size = 0;
    limits.max_subgroup_size = 0;
    pollster::block_on(adapter.request_device(&descriptor(&limits)))
        .map_err(|error| anyhow!("device: {error}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn descriptor(limits: &wgpu::Limits) -> wgpu::DeviceDescriptor<'_> {
    wgpu::DeviceDescriptor {
        label: Some("prismattyc panes"),
        required_features: wgpu::Features::empty(),
        required_limits: limits.clone(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }
}
