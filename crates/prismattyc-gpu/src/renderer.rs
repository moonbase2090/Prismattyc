//! Instanced pane renderer. The pane texture is kept between frames.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use bytemuck::{Pod, Zeroable};

use crate::atlas::{Atlas, Spot};
use crate::device::GpuDevice;
use crate::scene::{
    CellPaint, CursorPaint, CursorShape, Decoration, FramePaint, GlyphInk, ImagePaint, PanePaint,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Quad {
    rect: [f32; 4],
    color: [f32; 4],
    clip: [f32; 4],
    atlas: [u32; 4],
}

impl Quad {
    fn empty() -> Self {
        Self::zeroed()
    }

    fn solid(x: i32, y: i32, w: u32, h: u32, rgba: [u8; 4]) -> Self {
        Self {
            rect: [x as f32, y as f32, w as f32, h as f32],
            color: rgba.map(|channel| f32::from(channel) / 255.0),
            clip: [
                x as f32,
                y as f32,
                (x + w as i32) as f32,
                (y + h as i32) as f32,
            ],
            atlas: [0, 0, 0, 0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    size: [f32; 2],
    pad: [f32; 2],
}

const LAYERS: usize = 4;

struct PaneCache {
    columns: u16,
    rows: u16,
    quads: Vec<Quad>,
    buffer: wgpu::Buffer,
}

struct GpuImage {
    hash: u64,
    len: usize,
    width: u32,
    height: u32,
    /// Kept so the texture outlives the bind group that samples it.
    #[allow(dead_code)]
    view: wgpu::TextureView,
    bind: wgpu::BindGroup,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub rows_uploaded: u32,
    pub glyphs_uploaded: u32,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    #[allow(dead_code)]
    instance: wgpu::Instance,
    adapter_name: String,
    atlas: Atlas,
    panes: HashMap<u64, PaneCache>,
    images: HashMap<u64, GpuImage>,
    pane_tex: Option<wgpu::Texture>,
    pane_view: Option<wgpu::TextureView>,
    output: Option<wgpu::Texture>,
    output_view: Option<wgpu::TextureView>,
    size: (u32, u32),
    globals: wgpu::Buffer,
    atlas_layout: wgpu::BindGroupLayout,
    atlas_bind: Option<wgpu::BindGroup>,
    atlas_pipeline: wgpu::RenderPipeline,
    image_layout: wgpu::BindGroupLayout,
    image_pipeline: wgpu::RenderPipeline,
    blit_layout: wgpu::BindGroupLayout,
    blit_pipeline: wgpu::RenderPipeline,
    chrome_pipeline: wgpu::RenderPipeline,
    chrome_tex: Option<wgpu::Texture>,
    chrome_bind: Option<wgpu::BindGroup>,
    stats: FrameStats,
    present_format: wgpu::TextureFormat,
}

impl Renderer {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open() -> Result<Self> {
        Self::from_device(crate::device::open_present()?)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_headless() -> Result<Self> {
        Self::from_device(crate::device::open_headless()?)
    }

    pub fn from_device(gpu: GpuDevice) -> Result<Self> {
        let name = gpu.adapter.get_info().name;
        Self::from_parts(
            gpu.instance,
            gpu.device,
            gpu.queue,
            name,
            wgpu::TextureFormat::Rgba8Unorm,
        )
    }

    pub fn from_parts(
        instance: wgpu::Instance,
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_name: String,
        format: wgpu::TextureFormat,
    ) -> Result<Self> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pane quads"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(SHADER)),
        });
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pane globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let atlas_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pane atlas"),
            entries: &[uniform_entry(), texture_entry()],
        });
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pane image"),
            entries: &[uniform_entry(), texture_entry()],
        });
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pane blit"),
            entries: &[uniform_entry(), texture_entry()],
        });
        let atlas_pipeline = pipeline(
            &device,
            &shader,
            "fs_atlas",
            &atlas_layout,
            wgpu::TextureFormat::Rgba8Unorm,
            true,
        );
        let image_pipeline = pipeline(
            &device,
            &shader,
            "fs_image",
            &image_layout,
            wgpu::TextureFormat::Rgba8Unorm,
            true,
        );
        let blit_pipeline = pipeline(&device, &shader, "fs_blit", &blit_layout, format, false);
        let chrome_pipeline = pipeline(&device, &shader, "fs_chrome", &blit_layout, format, true);
        let atlas = Atlas::new(&device);
        Ok(Self {
            instance,
            device,
            queue,
            adapter_name,
            atlas,
            panes: HashMap::new(),
            images: HashMap::new(),
            pane_tex: None,
            pane_view: None,
            output: None,
            output_view: None,
            size: (0, 0),
            globals,
            atlas_layout,
            atlas_bind: None,
            atlas_pipeline,
            image_layout,
            image_pipeline,
            blit_layout,
            blit_pipeline,
            chrome_pipeline,
            chrome_tex: None,
            chrome_bind: None,
            stats: FrameStats::default(),
            present_format: format,
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }

    pub fn set_present_format(&mut self, format: wgpu::TextureFormat) {
        if self.present_format == format {
            return;
        }
        self.present_format = format;
        let shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("pane quads"),
                source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(SHADER)),
            });
        self.blit_pipeline = pipeline(
            &self.device,
            &shader,
            "fs_blit",
            &self.blit_layout,
            format,
            false,
        );
        self.chrome_pipeline = pipeline(
            &self.device,
            &shader,
            "fs_chrome",
            &self.blit_layout,
            format,
            true,
        );
    }

    pub fn stats(&self) -> FrameStats {
        self.stats
    }

    /// Record and submit a frame. The window present uses this cost: it does
    /// not wait for the device and it does not read the image back.
    pub fn submit(&mut self, frame: &FramePaint) -> Result<()> {
        self.prepare(frame)?;
        let mut encoder = self.encoder();
        let view = self
            .output_view
            .as_ref()
            .ok_or_else(|| anyhow!("output view"))?;
        self.composite(&mut encoder, view);
        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    /// Submit a frame and wait until the device is idle.
    pub fn draw(&mut self, frame: &FramePaint) -> Result<()> {
        self.submit(frame)?;
        self.device
            .poll(wgpu::PollType::wait())
            .map_err(|error| anyhow!("poll: {error:?}"))?;
        Ok(())
    }

    pub fn render(&mut self, frame: &FramePaint, target: &wgpu::TextureView) -> Result<()> {
        self.prepare(frame)?;
        let mut encoder = self.encoder();
        self.composite(&mut encoder, target);
        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    /// Render and read straight RGBA bytes in row-major order.
    pub fn read_rgba(&mut self, frame: &FramePaint) -> Result<Vec<u8>> {
        self.prepare(frame)?;
        let view = self
            .output_view
            .as_ref()
            .ok_or_else(|| anyhow!("output view"))?
            .clone();
        // Composite into the output texture, then copy it out.
        let mut encoder = self.encoder();
        self.composite(&mut encoder, &view);
        let width = frame.width.max(1);
        let height = frame.height.max(1);
        let padded = padded_stride(width);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pane readback"),
            size: u64::from(padded) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let output = self
            .output
            .as_ref()
            .ok_or_else(|| anyhow!("output texture"))?;
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));
        let slice = buffer.slice(..);
        let (send, recv) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        self.device
            .poll(wgpu::PollType::wait())
            .map_err(|error| anyhow!("poll: {error:?}"))?;
        recv.recv()
            .map_err(|_| anyhow!("readback dropped"))?
            .map_err(|error| anyhow!("map: {error:?}"))?;
        let mapped = slice.get_mapped_range();
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for row in 0..height as usize {
            let src = row * padded as usize;
            let dst = row * width as usize * 4;
            let row_bytes = width as usize * 4;
            rgba[dst..dst + row_bytes].copy_from_slice(&mapped[src..src + row_bytes]);
        }
        drop(mapped);
        buffer.unmap();
        Ok(rgba)
    }

    fn prepare(&mut self, frame: &FramePaint) -> Result<()> {
        self.stats = FrameStats::default();
        if frame.reset {
            self.atlas.clear();
            self.panes
                .retain(|id, _| frame.panes.iter().any(|p| p.id == *id));
        }
        self.atlas.reset_frame_count();
        self.ensure_targets(frame.width.max(1), frame.height.max(1));
        self.queue.write_buffer(
            &self.globals,
            0,
            bytemuck::bytes_of(&Globals {
                size: [frame.width.max(1) as f32, frame.height.max(1) as f32],
                pad: [0.0, 0.0],
            }),
        );
        self.preload(frame)?;
        self.atlas_bind = Some(self.texture_bind(&self.atlas_layout, self.atlas.view()));
        self.stats.glyphs_uploaded = self.atlas.inserted;
        let mut encoder = self.encoder();
        {
            let view = self
                .pane_view
                .as_ref()
                .ok_or_else(|| anyhow!("pane view"))?;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pane cells"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: if frame.reset {
                            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                        } else {
                            wgpu::LoadOp::Load
                        },
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            for pane in &frame.panes {
                self.draw_pane(&mut pass, pane)?;
            }
        }
        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    fn preload(&mut self, frame: &FramePaint) -> Result<()> {
        // Retained rows live in the pane texture. Only this frame's glyphs
        // need to coexist in the atlas before we encode its draws.
        let glyphs = frame.panes.iter().flat_map(|pane| {
            pane.cells
                .iter()
                .flat_map(|cell| &cell.glyphs)
                .chain(pane.cursor.iter().flat_map(|cursor| &cursor.glyphs))
        });
        let mut repacked = false;
        while !glyphs
            .clone()
            .all(|ink| self.atlas.spot(&self.queue, ink).is_some())
        {
            if repacked {
                let limit = self.device.limits().max_texture_dimension_2d.min(8192);
                let next = self.atlas.side().saturating_mul(2).min(limit);
                if next <= self.atlas.side() {
                    anyhow::bail!("visible glyphs exceed the device atlas capacity");
                }
                self.atlas = Atlas::with_side(&self.device, next);
            } else {
                self.atlas.clear();
                repacked = true;
            }
        }
        for pane in &frame.panes {
            for image in &pane.images {
                self.preload_image(image);
            }
        }
        Ok(())
    }

    fn draw_pane(&mut self, pass: &mut wgpu::RenderPass<'_>, pane: &PanePaint) -> Result<()> {
        let bind = self
            .atlas_bind
            .clone()
            .ok_or_else(|| anyhow!("atlas bind"))?;
        pass.set_pipeline(&self.atlas_pipeline);
        pass.set_bind_group(0, &bind, &[]);
        let columns = pane.columns.max(1) as usize;
        let rows = pane.rows.max(1) as usize;
        let cache = self.panes.entry(pane.id).or_insert_with(|| {
            let len = LAYERS * rows * columns;
            PaneCache {
                columns: pane.columns.max(1),
                rows: pane.rows.max(1),
                quads: vec![Quad::empty(); len],
                buffer: self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pane instances"),
                    size: (len * std::mem::size_of::<Quad>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            }
        });
        if cache.columns != pane.columns.max(1) || cache.rows != pane.rows.max(1) {
            let len = LAYERS * rows * columns;
            cache.columns = pane.columns.max(1);
            cache.rows = pane.rows.max(1);
            cache.quads = vec![Quad::empty(); len];
            cache.buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pane instances"),
                size: (len * std::mem::size_of::<Quad>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        let dirty: Vec<u16> = if pane.full {
            (0..pane.rows).collect()
        } else {
            pane.dirty_rows.clone()
        };
        let mut extras = Vec::new();
        let cells_per_row = columns;
        for (index, row) in dirty.iter().copied().enumerate() {
            if row as usize >= rows {
                continue;
            }
            let start = index * cells_per_row;
            let end = (start + cells_per_row).min(pane.cells.len());
            if start >= pane.cells.len() {
                continue;
            }
            self.write_row(pane, row, &pane.cells[start..end], &mut extras)?;
            self.stats.rows_uploaded = self.stats.rows_uploaded.saturating_add(1);
        }
        let cache = self
            .panes
            .get(&pane.id)
            .ok_or_else(|| anyhow!("pane cache"))?;
        pass.set_pipeline(&self.atlas_pipeline);
        pass.set_vertex_buffer(0, cache.buffer.slice(..));
        let stride = columns as u32;
        let total = (rows * columns) as u32;
        for row in &dirty {
            if *row as usize >= rows {
                continue;
            }
            for layer in 0..LAYERS {
                let first = layer as u32 * total + u32::from(*row) * stride;
                pass.draw(0..6, first..first + stride);
            }
        }
        if !extras.is_empty() {
            let vertices = self.extra_buffer(&extras);
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.draw(0..6, 0..extras.len() as u32);
        }
        if let Some(cursor) = &pane.cursor {
            let quads = cursor_quads(cursor, &mut |ink| {
                self.atlas.lookup(ink).unwrap_or(Spot {
                    x: 0,
                    y: 0,
                    color: false,
                })
            });
            let vertices = self.extra_buffer(&quads);
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.draw(0..6, 0..quads.len() as u32);
        }
        for image in &pane.images {
            self.draw_image(pass, image)?;
        }
        Ok(())
    }

    fn write_row(
        &mut self,
        pane: &PanePaint,
        row: u16,
        cells: &[CellPaint],
        extras: &mut Vec<Quad>,
    ) -> Result<()> {
        let columns = pane.columns.max(1) as usize;
        let rows = pane.rows.max(1) as usize;
        let total = rows * columns;
        let cache = self
            .panes
            .get_mut(&pane.id)
            .ok_or_else(|| anyhow!("pane"))?;
        for (col, cell) in cells.iter().enumerate().take(columns) {
            let index = row as usize * columns + col;
            let x = pane.origin_x + col as i32 * pane.cell_w as i32;
            let y = pane.origin_y + row as i32 * pane.cell_h as i32;
            let span = u32::from(cell.cols.max(1)).saturating_mul(pane.cell_w);
            let bg = Quad::solid(x, y, span, pane.cell_h, cell.bg);
            let underline =
                decoration_quad(x, y, span, pane.cell_h, cell.underline, cell.underline_rgb);
            let strike = if cell.strike {
                decoration_quad(x, y, span, pane.cell_h, Decoration::Single, [0, 0, 0])
            } else {
                Quad::empty()
            };
            // Strike uses its own kind so the shader draws the midline.
            let mut strike = strike;
            if cell.strike {
                strike.atlas[2] = 8;
                strike.color = [
                    f32::from(cell.fg[0]) / 255.0,
                    f32::from(cell.fg[1]) / 255.0,
                    f32::from(cell.fg[2]) / 255.0,
                    f32::from(cell.fg[3]) / 255.0,
                ];
                strike.rect = [x as f32, y as f32, span as f32, pane.cell_h as f32];
            }
            cache.quads[index] = bg;
            cache.quads[total + index] = Quad::empty();
            cache.quads[2 * total + index] = underline;
            cache.quads[3 * total + index] = strike;
        }
        // Glyph spots need the atlas, which cannot be borrowed with the cache.
        // Fill glyph quads in a second pass.
        let mut glyph_quads = Vec::with_capacity(cells.len());
        for (col, cell) in cells.iter().enumerate().take(columns) {
            let x = pane.origin_x + col as i32 * pane.cell_w as i32;
            let y = pane.origin_y + row as i32 * pane.cell_h as i32;
            if let Some(ink) = cell.glyphs.first() {
                let spot = self.atlas.lookup(ink).unwrap_or(Spot {
                    x: 0,
                    y: 0,
                    color: false,
                });
                glyph_quads.push(glyph_quad_at(x, y, &cell.fg, ink, spot));
            } else {
                glyph_quads.push(Quad::empty());
            }
            for ink in cell.glyphs.iter().skip(1) {
                let spot = self.atlas.lookup(ink).unwrap_or(Spot {
                    x: 0,
                    y: 0,
                    color: false,
                });
                extras.push(glyph_quad_at(x, y, &cell.fg, ink, spot));
            }
        }
        let cache = self
            .panes
            .get_mut(&pane.id)
            .ok_or_else(|| anyhow!("pane"))?;
        for (col, quad) in glyph_quads.into_iter().enumerate() {
            let index = row as usize * columns + col;
            cache.quads[total + index] = quad;
        }
        let quad_size = std::mem::size_of::<Quad>();
        for layer in 0..LAYERS {
            let index = layer * total + row as usize * columns;
            let byte = (index * quad_size) as u64;
            let slice = &cache.quads[index..index + cells.len().min(columns)];
            self.queue
                .write_buffer(&cache.buffer, byte, bytemuck::cast_slice(slice));
        }
        Ok(())
    }

    // Each draw keeps its own vertex data until the submission reaches the GPU.
    fn extra_buffer(&self, quads: &[Quad]) -> wgpu::Buffer {
        use wgpu::util::DeviceExt;
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("pane overlay quads"),
                contents: bytemuck::cast_slice(quads),
                usage: wgpu::BufferUsages::VERTEX,
            })
    }

    fn preload_image(&mut self, image: &ImagePaint) {
        let hash = fnv_image(&image.rgba);
        let stale = self.images.get(&image.id).is_none_or(|cached| {
            cached.hash != hash
                || cached.len != image.rgba.len()
                || cached.width != image.src_w
                || cached.height != image.src_h
        });
        if stale {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pane image"),
                size: wgpu::Extent3d {
                    width: image.src_w.max(1),
                    height: image.src_h.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &image.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(image.src_w.max(1).saturating_mul(4)),
                    rows_per_image: Some(image.src_h.max(1)),
                },
                wgpu::Extent3d {
                    width: image.src_w.max(1),
                    height: image.src_h.max(1),
                    depth_or_array_layers: 1,
                },
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = self.texture_bind(&self.image_layout, &view);
            self.images.insert(
                image.id,
                GpuImage {
                    hash,
                    len: image.rgba.len(),
                    width: image.src_w,
                    height: image.src_h,
                    view,
                    bind,
                },
            );
        }
    }

    fn draw_image(&mut self, pass: &mut wgpu::RenderPass<'_>, image: &ImagePaint) -> Result<()> {
        let quad = Quad {
            rect: [
                image.x as f32,
                image.y as f32,
                image.w as f32,
                image.h as f32,
            ],
            color: [1.0, 1.0, 1.0, 1.0],
            clip: [
                image.x as f32,
                image.y as f32,
                (image.x + image.w as i32) as f32,
                (image.y + image.h as i32) as f32,
            ],
            atlas: [
                image.src_x,
                image.src_y,
                image.src_span_w.max(1),
                image.src_span_h.max(1),
            ],
        };
        let vertices = self.extra_buffer(&[quad]);
        pass.set_pipeline(&self.image_pipeline);
        let bind = &self
            .images
            .get(&image.id)
            .ok_or_else(|| anyhow!("image"))?
            .bind;
        pass.set_bind_group(0, bind, &[]);
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.draw(0..6, 0..1);
        pass.set_pipeline(&self.atlas_pipeline);
        let atlas = self.atlas_bind.as_ref().ok_or_else(|| anyhow!("atlas"))?;
        pass.set_bind_group(0, atlas, &[]);
        Ok(())
    }

    fn composite(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let Some(pane) = self.pane_view.as_ref() else {
            return;
        };
        let blit_bind = self.texture_bind(&self.blit_layout, pane);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pane composite"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.blit_pipeline);
        pass.set_bind_group(0, &blit_bind, &[]);
        pass.draw(0..3, 0..1);
        if let Some(bind) = &self.chrome_bind {
            pass.set_pipeline(&self.chrome_pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Update a tightly packed rectangle of the retained window overlay.
    pub fn upload_chrome(
        &mut self,
        size: [u32; 2],
        origin: [u32; 2],
        extent: [u32; 2],
        rgba: &[u8],
    ) {
        let [width, height] = size;
        if self.chrome_tex.as_ref().map(|t| (t.width(), t.height())) != Some((width, height)) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pane chrome"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.chrome_bind = Some(self.texture_bind(&self.blit_layout, &view));
            self.chrome_tex = Some(texture);
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: self.chrome_tex.as_ref().unwrap(),
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: origin[0],
                    y: origin[1],
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(extent[0] * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: extent[0],
                height: extent[1],
                depth_or_array_layers: 1,
            },
        );
    }

    fn ensure_targets(&mut self, width: u32, height: u32) {
        if self.size == (width, height) && self.pane_tex.is_some() {
            return;
        }
        self.size = (width, height);
        let (pane, pane_view) = color_target(&self.device, width, height, "pane layer");
        let (output, output_view) = color_target(&self.device, width, height, "pane output");
        self.pane_tex = Some(pane);
        self.pane_view = Some(pane_view);
        self.output = Some(output);
        self.output_view = Some(output_view);
        self.panes.clear();
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pane frame"),
            })
    }

    fn texture_bind(
        &self,
        layout: &wgpu::BindGroupLayout,
        view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pane texture"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.globals.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(view),
                },
            ],
        })
    }
}

fn cursor_quads(cursor: &CursorPaint, spot: &mut impl FnMut(&GlyphInk) -> Spot) -> Vec<Quad> {
    let mut quads = Vec::new();
    match cursor.shape {
        CursorShape::Block => {
            quads.push(Quad::solid(
                cursor.x,
                cursor.y,
                cursor.cell_w,
                cursor.cell_h,
                [cursor.color[0], cursor.color[1], cursor.color[2], 255],
            ));
            let fg = [
                cursor.text_rgb[0],
                cursor.text_rgb[1],
                cursor.text_rgb[2],
                255,
            ];
            for ink in &cursor.glyphs {
                let placed = spot(ink);
                quads.push(glyph_quad_at(cursor.x, cursor.y, &fg, ink, placed));
            }
        }
        CursorShape::Underline => {
            let bar = (cursor.cell_h / 8).max(2).min(cursor.cell_h);
            quads.push(Quad::solid(
                cursor.x,
                cursor.y + cursor.cell_h as i32 - bar as i32,
                cursor.cell_w,
                bar,
                [cursor.color[0], cursor.color[1], cursor.color[2], 255],
            ));
        }
        CursorShape::Bar => {
            let bar = (cursor.cell_w / 8).max(2).min(cursor.cell_w);
            quads.push(Quad::solid(
                cursor.x,
                cursor.y,
                bar,
                cursor.cell_h,
                [cursor.color[0], cursor.color[1], cursor.color[2], 255],
            ));
        }
    }
    quads
}

fn glyph_quad_at(x: i32, y: i32, fg: &[u8; 4], ink: &GlyphInk, spot: Spot) -> Quad {
    let (ox, oy) = ink.origin();
    let clip = ink.clip();
    Quad {
        rect: [
            (x + ox) as f32,
            (y + oy) as f32,
            ink.width() as f32,
            ink.height() as f32,
        ],
        color: [
            f32::from(fg[0]) / 255.0,
            f32::from(fg[1]) / 255.0,
            f32::from(fg[2]) / 255.0,
            f32::from(fg[3]) / 255.0,
        ],
        clip: [
            (x + clip[0]) as f32,
            (y + clip[1]) as f32,
            (x + clip[2]) as f32,
            (y + clip[3]) as f32,
        ],
        atlas: [spot.x, spot.y, if spot.color { 2 } else { 1 }, 0],
    }
}

fn decoration_quad(x: i32, y: i32, w: u32, h: u32, kind: Decoration, rgb: [u8; 3]) -> Quad {
    let code = match kind {
        Decoration::None => return Quad::empty(),
        Decoration::Single => 3,
        Decoration::Double => 4,
        Decoration::Dotted => 5,
        Decoration::Dashed => 6,
        Decoration::Curly => 7,
    };
    Quad {
        rect: [x as f32, y as f32, w as f32, h as f32],
        color: [
            f32::from(rgb[0]) / 255.0,
            f32::from(rgb[1]) / 255.0,
            f32::from(rgb[2]) / 255.0,
            1.0,
        ],
        clip: [
            x as f32,
            y as f32,
            (x + w as i32) as f32,
            (y + h as i32) as f32,
        ],
        atlas: [0, 0, code, h],
    }
}

fn color_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    fragment: &str,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    blend: bool,
) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(fragment),
        bind_group_layouts: &[layout],
        push_constant_ranges: &[],
    });
    let blend_state = blend.then_some(wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    });
    let buffers: &[wgpu::VertexBufferLayout] = if fragment == "fs_blit" || fragment == "fs_chrome" {
        &[]
    } else {
        &[wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Quad>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Uint32x4,
                    offset: 48,
                    shader_location: 3,
                },
            ],
        }]
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if buffers.is_empty() {
                "vs_fullscreen"
            } else {
                "vs_quad"
            }),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: blend_state,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    })
}

fn uniform_entry() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn texture_entry() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 1,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn padded_stride(width: u32) -> u32 {
    let tight = width.saturating_mul(4);
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    tight.div_ceil(align).saturating_mul(align).max(align)
}

fn fnv_image(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

const SHADER: &str = r#"
struct Globals {
    size: vec2<f32>,
    pad: vec2<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) clip: vec4<f32>,
    @location(3) atlas: vec4<u32>,
}

struct FullOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_quad(
    @builtin(vertex_index) vertex: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) clip: vec4<f32>,
    @location(3) atlas: vec4<u32>,
) -> VsOut {
    var corner = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let pixel = rect.xy + corner[vertex] * rect.zw;
    var out: VsOut;
    out.pos = vec4<f32>(
        pixel.x / globals.size.x * 2.0 - 1.0,
        1.0 - pixel.y / globals.size.y * 2.0,
        0.0,
        1.0,
    );
    out.rect = rect;
    out.color = color;
    out.clip = clip;
    out.atlas = atlas;
    return out;
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) vertex: u32) -> FullOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: FullOut;
    out.pos = vec4<f32>(pos[vertex], 0.0, 1.0);
    out.uv = pos[vertex] * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5, 0.5);
    return out;
}

fn inside(pixel: vec2<i32>, clip: vec4<f32>) -> bool {
    return f32(pixel.x) >= clip.x && f32(pixel.y) >= clip.y && f32(pixel.x) < clip.z && f32(pixel.y) < clip.w;
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}

@fragment
fn fs_atlas(in: VsOut) -> @location(0) vec4<f32> {
    if (in.rect.z < 0.5 || in.rect.w < 0.5) {
        discard;
    }
    let pixel = vec2<i32>(floor(in.pos.xy));
    if (!inside(pixel, in.clip)) {
        discard;
    }
    let local = vec2<i32>(vec2<f32>(pixel) - in.rect.xy);
    let kind = in.atlas.z;
    if (kind == 0u) {
        if (in.color.a == 0.0) {
            discard;
        }
        return premultiply(in.color);
    }
    if (kind == 1u || kind == 2u) {
        let sample = vec2<i32>(in.atlas.xy) + local;
        let texel = textureLoad(tex, sample, 0);
        var alpha = texel.a * in.color.a;
        var rgb = in.color.rgb;
        if (kind == 2u) {
            rgb = texel.rgb;
            alpha = texel.a * in.color.a;
        } else {
            alpha = texel.r * in.color.a;
        }
        if (alpha == 0.0) {
            discard;
        }
        return vec4<f32>(rgb * alpha, alpha);
    }
    let cell_h = i32(in.atlas.w);
    let baseline = cell_h - 2;
    var paint = false;
    if (kind == 3u) {
        paint = local.y == baseline;
    } else if (kind == 4u) {
        paint = local.y == cell_h - 3 || local.y == cell_h - 1;
    } else if (kind == 5u) {
        paint = local.y == baseline && (local.x % 2) == 0;
    } else if (kind == 6u) {
        let start = local.x - (local.x % 5);
        let remaining = i32(in.rect.z) - start;
        let width = min(3, remaining);
        paint = local.y == baseline && (local.x - start) < width && start >= 0;
    } else if (kind == 7u) {
        var offset = 0;
        let phase = local.x % 4;
        if (phase == 0) { offset = -1; }
        else if (phase == 2) { offset = 1; }
        paint = local.y == max(baseline + offset, 0);
    } else if (kind == 8u) {
        paint = local.y == cell_h / 2;
    }
    if (!paint) {
        discard;
    }
    return premultiply(in.color);
}

@fragment
fn fs_image(in: VsOut) -> @location(0) vec4<f32> {
    if (in.rect.z < 0.5 || in.rect.w < 0.5) {
        discard;
    }
    let pixel = vec2<i32>(floor(in.pos.xy));
    if (!inside(pixel, in.clip)) {
        discard;
    }
    let local = vec2<i32>(vec2<f32>(pixel) - in.rect.xy);
    let src = vec2<i32>(
        i32(in.atlas.x) + local.x * i32(in.atlas.z) / i32(in.rect.z),
        i32(in.atlas.y) + local.y * i32(in.atlas.w) / i32(in.rect.w),
    );
    let texel = textureLoad(tex, src, 0);
    if (texel.a == 0.0) {
        discard;
    }
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

@fragment
fn fs_blit(in: FullOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(tex));
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0) - vec2<f32>(1e-6));
    let pixel = vec2<i32>(uv * vec2<f32>(dims));
    return textureLoad(tex, pixel, 0);
}

@fragment
fn fs_chrome(in: FullOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(tex));
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0) - vec2<f32>(1e-6));
    let pixel = vec2<i32>(uv * vec2<f32>(dims));
    let texel = textureLoad(tex, pixel, 0);
    if (texel.a == 0.0) {
        discard;
    }
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}
"#;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod retention_tests {
    use super::*;
    use crate::{CellPaint, CoverageInk, Decoration, GlyphInk};
    use std::sync::Arc;

    /// Tests that open a graphics device take this lock first, so the process
    /// never holds two devices at once. The software Vulkan driver on newer
    /// Mesa can crash the whole test binary when parallel tests each open one.
    /// Keep the guard alive until the renderer is dropped.
    static GPU_DEVICE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn gpu_device_lock() -> std::sync::MutexGuard<'static, ()> {
        GPU_DEVICE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn row(color: u8) -> CellPaint {
        CellPaint {
            cols: 1,
            bg: [0, 0, 0, 255],
            fg: [255; 4],
            glyphs: vec![GlyphInk::Coverage(CoverageInk {
                pixels: Arc::from([color; 4]),
                width: 2,
                height: 2,
                ox: 0,
                oy: 0,
                clip: [0, 0, 2, 2],
            })],
            underline: Decoration::None,
            underline_rgb: [0; 3],
            strike: false,
        }
    }

    #[test]
    fn atlas_pressure_rebuilds_the_current_draw_without_aliasing_glyphs() {
        let _device = gpu_device_lock();
        let Ok(mut r) = Renderer::open_headless() else {
            eprintln!("no graphics adapter; retention check skipped");
            return;
        };
        // One padded 2x2 glyph fits. The second requires a larger atlas.
        r.atlas = Atlas::with_side(&r.device, 3);
        let frame = FramePaint {
            width: 2,
            height: 4,
            reset: true,
            panes: vec![PanePaint {
                id: 1,
                origin_x: 0,
                origin_y: 0,
                cell_w: 2,
                cell_h: 2,
                columns: 1,
                rows: 2,
                dirty_rows: vec![0, 1],
                full: true,
                cells: vec![row(255), row(0)],
                cursor: None,
                images: vec![],
            }],
        };
        let pixels = r.read_rgba(&frame).unwrap();
        assert_eq!(&pixels[..4], &[255; 4]);
        assert_eq!(&pixels[16..20], &[0, 0, 0, 255]);
    }

    #[test]
    fn a_chrome_patch_keeps_the_pixels_outside_its_rectangle() {
        let _device = gpu_device_lock();
        let Ok(mut r) = Renderer::open_headless() else {
            eprintln!("no graphics adapter; retention check skipped");
            return;
        };
        let frame = FramePaint {
            width: 2,
            height: 1,
            reset: true,
            panes: vec![],
        };
        r.upload_chrome([2, 1], [0, 0], [2, 1], &[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(
            r.read_rgba(&frame).unwrap(),
            [255, 0, 0, 255, 0, 255, 0, 255]
        );
        r.upload_chrome([2, 1], [1, 0], [1, 1], &[0, 0, 255, 255]);
        assert_eq!(
            r.read_rgba(&frame).unwrap(),
            [255, 0, 0, 255, 0, 0, 255, 255]
        );
    }
}
