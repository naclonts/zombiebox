//! wgpu vertex layouts, GpuMesh, and instance batch descriptors (`T03`).

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::ops::Range;

use crate::coords::{ChunkCoord, RenderAabb};
use crate::mesh::{
    GeometryTag, MeshBuffer, VertexMeta, WorldVertex, zombie_asset::SkinnedZombieMesh,
};

/// 96-byte per-instance payload (`@location(4..=9)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct InstanceRaw {
    pub model_col0: [f32; 4],    // @location(4) Float32x4
    pub model_col1: [f32; 4],    // @location(5) Float32x4
    pub model_col2: [f32; 4],    // @location(6) Float32x4
    pub model_col3: [f32; 4],    // @location(7) Float32x4
    pub color_tint: [f32; 4],    // @location(8) Float32x4
    pub instance_meta: [u32; 4], // @location(9) Uint32x4
}

impl Default for InstanceRaw {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl InstanceRaw {
    pub const IDENTITY: Self = Self {
        model_col0: [1.0, 0.0, 0.0, 0.0],
        model_col1: [0.0, 1.0, 0.0, 0.0],
        model_col2: [0.0, 0.0, 1.0, 0.0],
        model_col3: [0.0, 0.0, 0.0, 1.0],
        color_tint: [1.0, 1.0, 1.0, 1.0],
        instance_meta: [0, 0, 0, 255],
    };

    #[must_use]
    pub fn from_transform(model: Mat4) -> Self {
        let cols = model.to_cols_array_2d();
        Self {
            model_col0: cols[0],
            model_col1: cols[1],
            model_col2: cols[2],
            model_col3: cols[3],
            ..Self::IDENTITY
        }
    }

    #[must_use]
    pub fn from_trs(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self::from_transform(Mat4::from_scale_rotation_translation(
            scale,
            rotation,
            translation,
        ))
    }

    #[must_use]
    pub fn with_tint(mut self, rgba: [f32; 4]) -> Self {
        self.color_tint = rgba;
        self
    }

    #[must_use]
    pub fn with_meta_override(mut self, meta: VertexMeta) -> Self {
        let packed = meta.pack();
        self.instance_meta[0] = packed[0];
        self.instance_meta[1] = packed[1];
        self
    }

    #[must_use]
    pub fn with_dither_opacity(mut self, opacity_u8: u8) -> Self {
        self.instance_meta[3] = u32::from(opacity_u8);
        self
    }

    #[must_use]
    pub fn with_hit_flash_and_emissive(mut self, hit_flash_u8: u8, emissive_u8: u8) -> Self {
        self.instance_meta[2] = u32::from(hit_flash_u8) | (u32::from(emissive_u8) << 8);
        self
    }
}

#[must_use]
pub fn world_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRIBUTES: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 12,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 24,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Uint32x2,
            offset: 40,
            shader_location: 3,
        },
    ];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<WorldVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRIBUTES,
    }
}

#[must_use]
pub fn instance_raw_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRIBUTES: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 0,
            shader_location: 4,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 16,
            shader_location: 5,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 32,
            shader_location: 6,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 48,
            shader_location: 7,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: 64,
            shader_location: 8,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Uint32x4,
            offset: 80,
            shader_location: 9,
        },
    ];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<InstanceRaw>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: ATTRIBUTES,
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SkinnedGpuVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub color: [u8; 4],
    pub joints: [u16; 4],
    pub weights: [u16; 4],
}

#[must_use]
pub fn skinned_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRIBUTES: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 12,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm8x4,
            offset: 24,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Uint16x4,
            offset: 28,
            shader_location: 10,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm16x4,
            offset: 36,
            shader_location: 11,
        },
    ];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<SkinnedGpuVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRIBUTES,
    }
}

#[derive(Debug)]
pub struct SkinnedGpuMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub index_count: u32,
    pub aabb: RenderAabb,
}

impl SkinnedGpuMesh {
    #[must_use]
    pub fn upload(device: &wgpu::Device, label: &str, mesh: &SkinnedZombieMesh) -> Option<Self> {
        if mesh.vertices.is_empty() || mesh.indices.is_empty() {
            return None;
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        let vertices: Vec<_> = mesh
            .vertices
            .iter()
            .map(|vertex| {
                min = min.min(vertex.position);
                max = max.max(vertex.position);
                SkinnedGpuVertex {
                    position: vertex.position.to_array(),
                    normal: vertex.normal.to_array(),
                    color: vertex.color,
                    joints: vertex.joints,
                    weights: vertex.weights,
                }
            })
            .collect();
        use wgpu::util::DeviceExt;
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(&format!("{label}_vertex_buffer")),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(&format!("{label}_index_buffer")),
            contents: bytemuck::cast_slice(&mesh.indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        Some(Self {
            vertex_buffer,
            index_buffer,
            index_count: mesh.indices.len() as u32,
            aabb: RenderAabb::new(min, max),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SkinnedPrototypeMeshId(pub u32);

#[derive(Clone, Copy, Debug)]
pub struct SkinnedActorDraw<'a> {
    pub mesh: SkinnedPrototypeMeshId,
    pub instance: InstanceRaw,
    pub palette: &'a [glam::Mat4],
}

#[derive(Debug)]
pub struct GpuMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub vertex_count: u32,
    pub index_count: u32,
    pub aabb: RenderAabb,
}

impl GpuMesh {
    #[must_use]
    pub fn upload(device: &wgpu::Device, label: &str, mesh: &MeshBuffer) -> Option<Self> {
        if mesh.is_empty() || mesh.vertices.is_empty() {
            return None;
        }
        let aabb = mesh.compute_aabb()?;
        use wgpu::util::DeviceExt;
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(&format!("{label}_vertex_buffer")),
            contents: bytemuck::cast_slice(&mesh.vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(&format!("{label}_index_buffer")),
            contents: bytemuck::cast_slice(&mesh.indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        Some(Self {
            vertex_buffer,
            index_buffer,
            vertex_count: mesh.vertices.len() as u32,
            index_count: mesh.indices.len() as u32,
            aabb,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PrototypeMeshId(pub u32);

#[derive(Clone, Copy, Debug)]
pub struct InstanceBatch<'a> {
    pub mesh: PrototypeMeshId,
    pub instances: &'a [InstanceRaw],
}

/// A batch whose instances already live in a stable range of the GPU instance buffer.
///
/// Draw calls must reference this range instead of assuming the batch starts at
/// offset zero: every batch in a frame shares one buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedInstanceBatch {
    pub mesh: PrototypeMeshId,
    pub instance_range: Range<u32>,
}

#[derive(Debug)]
pub struct ChunkGpuSlot {
    pub coord: ChunkCoord,
    pub revision: u64,
    pub aabb: RenderAabb,
    pub gpu_mesh: Option<GpuMesh>,
    pub(super) sections: Vec<ChunkMeshSection>,
    pub(super) glass_sections: Vec<ChunkMeshSection>,
    pub instance_buffer: wgpu::Buffer,
}

impl ChunkGpuSlot {
    pub(super) fn visible_ranges<'a>(
        &'a self,
        frustum: Option<&'a crate::camera::Frustum>,
    ) -> impl Iterator<Item = Range<u32>> + 'a {
        let mut sections = self.sections.iter().peekable();
        std::iter::from_fn(move || {
            let visible = |section: &ChunkMeshSection| {
                frustum.is_none_or(|f| f.intersects_aabb(section.bounds))
            };
            let mut range = sections.find(|section| visible(section))?.indices.clone();
            while let Some(section) = sections.next_if(|section| visible(section)) {
                range.end = section.indices.end;
            }
            Some(range)
        })
    }
}

#[derive(Debug)]
pub(super) struct ChunkMeshSection {
    pub bounds: RenderAabb,
    pub indices: Range<u32>,
}

fn partition_chunk_mesh(
    mesh: &mut MeshBuffer,
    anchor: Vec3,
) -> (Vec<ChunkMeshSection>, Vec<ChunkMeshSection>) {
    // Smaller bounds let the view and light frusta reject off-screen geometry
    // in a chunk that straddles a frustum plane. Keep one GPU buffer per chunk.
    const SECTIONS_PER_AXIS: usize = 4;
    const SECTION_SIZE: f32 = zombiebox_core::CHUNK_SIZE as f32 / SECTIONS_PER_AXIS as f32;
    const BIN_COUNT: usize = SECTIONS_PER_AXIS * SECTIONS_PER_AXIS;
    let mut bins: [[_; BIN_COUNT]; 2] = std::array::from_fn(|_| {
        std::array::from_fn(|_| {
            (
                Vec::new(),
                Vec3::splat(f32::INFINITY),
                Vec3::splat(f32::NEG_INFINITY),
            )
        })
    });
    let section_at = |v: f32| (((v + 0.5) / SECTION_SIZE) as usize).min(SECTIONS_PER_AXIS - 1);
    for triangle in mesh.indices.chunks_exact(3) {
        let [a, b, c] =
            std::array::from_fn(|i| Vec3::from(mesh.vertices[triangle[i] as usize].position));
        let center = (a + b + c) / 3.0;
        let glass =
            mesh.vertices[triangle[0] as usize].unpacked_meta().tag == GeometryTag::WindowGlass;
        let (indices, min, max) = &mut bins[usize::from(glass)]
            [section_at(center.z) * SECTIONS_PER_AXIS + section_at(center.x)];
        indices.extend_from_slice(triangle);
        *min = min.min(a.min(b).min(c));
        *max = max.max(a.max(b).max(c));
    }
    mesh.indices.clear();
    let [opaque, glass] = bins.map(|bins| {
        let mut sections = Vec::new();
        for (indices, min, max) in bins {
            if indices.is_empty() {
                continue;
            }
            let start = mesh.indices.len() as u32;
            mesh.indices.extend(indices);
            sections.push(ChunkMeshSection {
                bounds: RenderAabb::new(min + anchor, max + anchor),
                indices: start..mesh.indices.len() as u32,
            });
        }
        sections
    });
    (opaque, glass)
}

#[derive(Debug, Default)]
pub struct ChunkMeshPool {
    slots: HashMap<ChunkCoord, ChunkGpuSlot>,
    generation: u64,
}

impl ChunkMeshPool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[must_use]
    pub fn get(&self, coord: ChunkCoord) -> Option<&ChunkGpuSlot> {
        self.slots.get(&coord)
    }

    #[must_use]
    pub fn has_revision(&self, coord: ChunkCoord, revision: u64) -> bool {
        self.slots
            .get(&coord)
            .is_some_and(|slot| slot.revision == revision)
    }

    pub fn upload_chunk(
        &mut self,
        device: &wgpu::Device,
        coord: ChunkCoord,
        revision: u64,
        aabb: RenderAabb,
        mesh: &MeshBuffer,
    ) -> bool {
        if self.has_revision(coord, revision) {
            return false;
        }
        // Keep resident vertices close to zero; the immutable instance restores the chunk anchor.
        let anchor = coord.min_tile();
        let mut local_mesh = mesh.clone();
        for vertex in &mut local_mesh.vertices {
            vertex.position[0] -= anchor.x as f32;
            vertex.position[2] -= anchor.y as f32;
        }
        let anchor = Vec3::new(anchor.x as f32, 0.0, anchor.y as f32);
        let (sections, glass_sections) = partition_chunk_mesh(&mut local_mesh, anchor);
        let gpu_mesh = GpuMesh::upload(
            device,
            &format!("chunk_{}_{}", coord.cx, coord.cy),
            &local_mesh,
        );
        use wgpu::util::DeviceExt;
        let instance = InstanceRaw::from_transform(Mat4::from_translation(anchor));
        let instance_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("chunk_anchor_instance"),
            contents: bytemuck::bytes_of(&instance),
            usage: wgpu::BufferUsages::VERTEX,
        });
        self.slots.insert(
            coord,
            ChunkGpuSlot {
                coord,
                revision,
                aabb,
                gpu_mesh,
                sections,
                glass_sections,
                instance_buffer,
            },
        );
        self.generation = self.generation.wrapping_add(1);
        true
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub fn remove_chunk(&mut self, coord: ChunkCoord) -> bool {
        let removed = self.slots.remove(&coord).is_some();
        self.generation = self.generation.wrapping_add(u64::from(removed));
        removed
    }

    pub fn retain_chunks(&mut self, mut keep: impl FnMut(ChunkCoord, &ChunkGpuSlot) -> bool) {
        let count = self.slots.len();
        self.slots.retain(|&coord, slot| keep(coord, slot));
        self.generation = self
            .generation
            .wrapping_add(u64::from(self.slots.len() != count));
    }

    pub fn clear(&mut self) {
        self.generation = self
            .generation
            .wrapping_add(u64::from(!self.slots.is_empty()));
        self.slots.clear();
    }

    #[must_use]
    pub fn sorted_coords(&self) -> Vec<ChunkCoord> {
        let mut coords: Vec<ChunkCoord> = self.slots.keys().copied().collect();
        coords.sort();
        coords
    }
}
