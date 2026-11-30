//! Per-frame visibility and cutaway data, independent of resident chunk meshes.

use crate::scene::DynamicSceneState;
use zombiebox_core::TileVisibility;

const PAGE_SIDE: u32 = 256;
pub(super) const CUTAWAY_ROWS: u32 = PAGE_SIDE;

pub(super) struct VisibilityTexture {
    texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    cutaways: Vec<u8>,
    cells: Vec<u8>,
    cutaway_scratch: Vec<u8>,
    cell_scratch: Vec<u8>,
    grid_size: (u32, u32),
}

impl VisibilityTexture {
    pub fn new(device: &wgpu::Device) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("world_visibility"),
            size: wgpu::Extent3d {
                width: PAGE_SIDE,
                height: CUTAWAY_ROWS + PAGE_SIDE * crate::scene::MAX_SNAPSHOT_FLOORS as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture,
            view,
            cutaways: Vec::new(),
            cells: Vec::new(),
            cutaway_scratch: vec![255; (PAGE_SIDE * CUTAWAY_ROWS) as usize],
            cell_scratch: Vec::new(),
            grid_size: (0, 0),
        }
    }

    pub fn update(&mut self, queue: &wgpu::Queue, scene: &DynamicSceneState) {
        self.cutaway_scratch
            .resize((PAGE_SIDE * CUTAWAY_ROWS) as usize, 255);
        self.cutaway_scratch.fill(255);
        for building in &scene.building_cutaways {
            self.cutaway_scratch[usize::from(building.building_id)] = building.dither_opacity_u8;
        }
        if self.cutaways != self.cutaway_scratch {
            std::mem::swap(&mut self.cutaways, &mut self.cutaway_scratch);
            self.write(queue, 0, PAGE_SIDE, CUTAWAY_ROWS, &self.cutaways);
        }

        let grid = &scene.local_visibility;
        debug_assert!(grid.side <= PAGE_SIDE as usize);
        self.cell_scratch.clear();
        self.cell_scratch
            .extend(grid.cells.iter().map(|cell| match cell.visibility {
                TileVisibility::Hidden => 0,
                TileVisibility::Explored => 1,
                TileVisibility::Visible => 2,
            }));
        let width = grid.side as u32;
        let size = (width, width * u32::from(grid.floor_count));
        if self.grid_size != size || self.cells != self.cell_scratch {
            self.grid_size = size;
            std::mem::swap(&mut self.cells, &mut self.cell_scratch);
            if size.0 != 0 && size.1 != 0 {
                self.write(queue, CUTAWAY_ROWS, size.0, size.1, &self.cells);
            }
        }
    }

    fn write(&self, queue: &wgpu::Queue, row: u32, width: u32, height: u32, data: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}
