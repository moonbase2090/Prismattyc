//! Shelf atlas for coverage and color glyphs.

use std::collections::HashMap;

use crate::scene::GlyphInk;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    hash: u64,
    len: u32,
    width: u32,
    height: u32,
    color: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Spot {
    pub x: u32,
    pub y: u32,
    pub color: bool,
}

struct Shelf {
    y: u32,
    height: u32,
    x: u32,
}

pub(crate) struct Atlas {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    shelves: Vec<Shelf>,
    cursor_y: u32,
    map: HashMap<Key, Spot>,
    pub inserted: u32,
}

impl Atlas {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let (texture, view) = make_texture(device, 1024, 1024);
        Self {
            texture,
            view,
            width: 1024,
            height: 1024,
            shelves: Vec::new(),
            cursor_y: 0,
            map: HashMap::new(),
            inserted: 0,
        }
    }

    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    pub(crate) fn reset_frame_count(&mut self) {
        self.inserted = 0;
    }

    pub(crate) fn lookup(&self, ink: &GlyphInk) -> Option<Spot> {
        self.map.get(&key_of(ink)).copied()
    }

    pub(crate) fn spot(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        ink: &GlyphInk,
    ) -> Spot {
        let key = key_of(ink);
        if let Some(spot) = self.map.get(&key) {
            return *spot;
        }
        let (x, y) = self.allocate(device, encoder, ink.width().max(1), ink.height().max(1));
        upload(queue, &self.texture, x, y, ink);
        let spot = Spot {
            x,
            y,
            color: ink.is_color(),
        };
        self.map.insert(key, spot);
        self.inserted += 1;
        spot
    }

    fn allocate(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        width: u32,
        height: u32,
    ) -> (u32, u32) {
        if let Some(pos) = self.try_place(width, height) {
            return pos;
        }
        self.grow(device, encoder);
        if let Some(pos) = self.try_place(width, height) {
            return pos;
        }
        self.grow(device, encoder);
        self.try_place(width, height).unwrap_or((0, 0))
    }

    fn try_place(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let width = width.saturating_add(1);
        let height = height.saturating_add(1);
        if width > self.width || height > self.height {
            return None;
        }
        for shelf in &mut self.shelves {
            if shelf.height >= height && shelf.x.saturating_add(width) <= self.width {
                let pos = (shelf.x, shelf.y);
                shelf.x = shelf.x.saturating_add(width);
                return Some(pos);
            }
        }
        if self.cursor_y.saturating_add(height) > self.height {
            return None;
        }
        let pos = (0, self.cursor_y);
        self.shelves.push(Shelf {
            y: self.cursor_y,
            height,
            x: width,
        });
        self.cursor_y = self.cursor_y.saturating_add(height);
        Some(pos)
    }

    fn grow(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder) {
        let width = (self.width.saturating_mul(2)).min(8192).max(self.width);
        let height = (self.height.saturating_mul(2)).min(8192).max(self.height);
        if width == self.width && height == self.height {
            return;
        }
        let (texture, view) = make_texture(device, width, height);
        encoder.copy_texture_to_texture(
            self.texture.as_image_copy(),
            texture.as_image_copy(),
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.texture = texture;
        self.view = view;
        self.width = width;
        self.height = height;
    }
}

fn make_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pane glyph atlas"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn upload(queue: &wgpu::Queue, texture: &wgpu::Texture, x: u32, y: u32, ink: &GlyphInk) {
    let width = ink.width().max(1);
    let height = ink.height().max(1);
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    match ink {
        GlyphInk::Coverage(coverage) => {
            for (index, cover) in coverage.pixels.iter().enumerate() {
                let offset = index * 4;
                if offset + 3 < rgba.len() {
                    rgba[offset] = *cover;
                    rgba[offset + 3] = *cover;
                }
            }
        }
        GlyphInk::Color(color) => {
            let bytes = color.pixels.len().min(rgba.len());
            rgba[..bytes].copy_from_slice(&color.pixels[..bytes]);
        }
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d { x, y, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width.saturating_mul(4)),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

fn key_of(ink: &GlyphInk) -> Key {
    let pixels = ink.pixels();
    Key {
        hash: fnv(pixels),
        len: pixels.len() as u32,
        width: ink.width(),
        height: ink.height(),
        color: ink.is_color(),
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}
