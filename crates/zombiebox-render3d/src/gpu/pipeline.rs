//! GpuRenderer pipeline, static chunk pool drawing, instancing, and nearest-neighbor upscale pass (`T03`).

use glam::{Mat4, UVec2, Vec3};

use super::buffers::{
    ChunkGpuSlot, ChunkMeshPool, ChunkMeshSection, GpuMesh, InstanceBatch, InstanceRaw,
    PreparedInstanceBatch, PrototypeMeshId, SkinnedActorDraw, SkinnedGpuMesh,
    SkinnedPrototypeMeshId, instance_raw_layout, skinned_vertex_layout, world_vertex_layout,
};
use super::instance_buffer::DynamicInstanceBuffer;
use super::offscreen::download_texture_rgba8;
use super::sun_shadow::SunShadow;
use super::uniforms::{SceneLightingUniforms, UpscaleUniforms, shading_flags};
use super::{GpuContext, GpuError, OffscreenTarget};
use crate::RgbaImage;
use crate::camera::CameraFrame;
use crate::coords::{ChunkCoord, RenderAabb};
use crate::mesh::{MeshBuffer, WorldVertex};

/// Controls how internal low-resolution target dimensions relate to output viewport dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InternalResolutionPolicy {
    #[default]
    FromCameraFrame,
    AutoRetro {
        max_short_side: u32,
        max_long_side: u32,
    },
    Fixed(UVec2),
    Native1To1,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderPipelineConfig {
    pub clear_color_rgba: [f32; 4],
    pub resolution_policy: InternalResolutionPolicy,
    pub frustum_cull_chunks: bool,
}

impl Default for RenderPipelineConfig {
    fn default() -> Self {
        Self {
            clear_color_rgba: [18.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0],
            resolution_policy: InternalResolutionPolicy::FromCameraFrame,
            frustum_cull_chunks: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub internal_size: UVec2,
    pub output_size: UVec2,
    pub used_upscale_pass: bool,
    pub chunks_resident: u32,
    pub chunks_drawn: u32,
    pub chunks_culled: u32,
    pub prototype_batches_drawn: u32,
    pub instances_drawn: u32,
    pub triangles_submitted: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceFrameOutcome {
    Presented { suboptimal: bool, stats: FrameStats },
    SkippedTimeout,
    SkippedOccluded,
    NeedsReconfigure,
    SurfaceLost,
}

struct PrototypeRecord {
    mesh: GpuMesh,
}

struct SkinnedPrototypeRecord {
    mesh: SkinnedGpuMesh,
}

const SKIN_PALETTE_JOINTS: usize = 128;
const SKIN_PALETTE_BYTES: u64 = (SKIN_PALETTE_JOINTS * 64) as u64;

pub struct GpuRenderer {
    config: RenderPipelineConfig,
    world_pipeline: wgpu::RenderPipeline,
    effects_pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    skinned_pipeline: wgpu::RenderPipeline,
    skinned_palette_layout: wgpu::BindGroupLayout,
    upscale_pipeline_cache: std::collections::HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    world_bind_group: wgpu::BindGroup,
    sun_shadow: SunShadow,
    visibility: super::visibility::VisibilityTexture,
    upscale_bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,

    camera_uniform_buffer: wgpu::Buffer,
    lighting_uniform_buffer: wgpu::Buffer,
    upscale_uniform_buffer: wgpu::Buffer,

    identity_instance_buffer: wgpu::Buffer,
    chunk_pool: ChunkMeshPool,
    prototypes: Vec<PrototypeRecord>,
    dynamic_instance_buffer: DynamicInstanceBuffer,
    skinned_prototypes: Vec<SkinnedPrototypeRecord>,
    skinned_palette_buffer: Option<wgpu::Buffer>,
    skinned_palette_bind_group: Option<wgpu::BindGroup>,
    skinned_palette_capacity: usize,
    skinned_instance_buffer: Option<wgpu::Buffer>,
    skinned_instance_capacity: usize,

    internal_target: Option<OffscreenTarget>,
    upscale_readback_target: Option<UpscaleReadbackTarget>,
    last_stats: FrameStats,
}

struct UpscaleReadbackTarget {
    width: u32,
    height: u32,
    color_texture: wgpu::Texture,
    color_view: wgpu::TextureView,
    staging_buffer: wgpu::Buffer,
}

impl UpscaleReadbackTarget {
    fn new(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let color_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("upscale_readback_color"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[format],
        });
        let color_view = color_texture.create_view(&wgpu::TextureViewDescriptor::default());

        let unpadded = w * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = unpadded.div_ceil(align) * align;
        let staging_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("upscale_readback_staging"),
            size: (padded * h) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            width: w,
            height: h,
            color_texture,
            color_view,
            staging_buffer,
        }
    }
}

impl GpuRenderer {
    #[must_use]
    pub fn new(ctx: &GpuContext, config: RenderPipelineConfig) -> Self {
        let [shadow_matrices, shadow_texture, shadow_sampler] = SunShadow::WORLD_LAYOUT_ENTRIES;
        let bind_group_layout =
            ctx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("world_bind_group_layout"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: Some(
                                    wgpu::BufferSize::new(std::mem::size_of::<
                                        crate::camera::CameraGpuUniforms,
                                    >()
                                        as u64)
                                    .unwrap(),
                                ),
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: Some(
                                    wgpu::BufferSize::new(
                                        std::mem::size_of::<SceneLightingUniforms>() as u64,
                                    )
                                    .unwrap(),
                                ),
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Uint,
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        shadow_matrices,
                        shadow_texture,
                        shadow_sampler,
                    ],
                });

        let upscale_bind_group_layout =
            ctx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("upscale_bind_group_layout"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: Some(
                                    wgpu::BufferSize::new(
                                        std::mem::size_of::<UpscaleUniforms>() as u64
                                    )
                                    .unwrap(),
                                ),
                            },
                            count: None,
                        },
                    ],
                });

        let pipeline_layout = ctx
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("world_pipeline_layout"),
                bind_group_layouts: &[Some(&bind_group_layout)],
                immediate_size: 0,
            });

        let world_shader = ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("world_shader"),
                source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(include_str!(
                    "../shaders/world.wgsl"
                ))),
            });

        let vertex_buffers = [Some(world_vertex_layout()), Some(instance_raw_layout())];

        let world_descriptor = wgpu::RenderPipelineDescriptor {
            label: Some("world_render_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &world_shader,
                entry_point: Some("vs_main"),
                buffers: &vertex_buffers,
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &world_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: 1,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        };
        let world_pipeline = ctx.device.create_render_pipeline(&world_descriptor);
        let effects_pipeline = ctx
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("transient_effects_pipeline"),
                depth_stencil: Some(wgpu::DepthStencilState {
                    depth_write_enabled: Some(false),
                    ..world_descriptor.depth_stencil.clone().unwrap()
                }),
                ..world_descriptor
            });

        let sky_shader = ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("county_sky_shader"),
                source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/sky.wgsl").into()),
            });
        let sky_pipeline = ctx
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("county_sky_pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &sky_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &sky_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

        let skinned_palette_layout =
            ctx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("skinned_palette_layout"),
                    entries: &[wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: true,
                            min_binding_size: wgpu::BufferSize::new(SKIN_PALETTE_BYTES),
                        },
                        count: None,
                    }],
                });
        let skinned_pipeline_layout =
            ctx.device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("skinned_pipeline_layout"),
                    bind_group_layouts: &[Some(&bind_group_layout), Some(&skinned_palette_layout)],
                    immediate_size: 0,
                });
        let skinned_vertex_buffers = [Some(skinned_vertex_layout()), Some(instance_raw_layout())];
        let skinned_pipeline = ctx
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("skinned_actor_pipeline"),
                layout: Some(&skinned_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &world_shader,
                    entry_point: Some("vs_skinned"),
                    buffers: &skinned_vertex_buffers,
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &world_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: Some(wgpu::Face::Back),
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

        let sampler = ctx.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("nearest_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        use wgpu::util::DeviceExt;
        let camera_uniform_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera_uniform_buffer"),
            size: std::mem::size_of::<crate::camera::CameraGpuUniforms>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let lighting_uniform_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lighting_uniform_buffer"),
            size: std::mem::size_of::<SceneLightingUniforms>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let upscale_uniform_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("upscale_uniform_buffer"),
            size: std::mem::size_of::<UpscaleUniforms>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let identity_instance_buffer =
            ctx.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("identity_instance_buffer"),
                    contents: bytemuck::cast_slice(&[InstanceRaw::IDENTITY]),
                    usage: wgpu::BufferUsages::VERTEX,
                });

        let visibility = super::visibility::VisibilityTexture::new(&ctx.device);
        let sun_shadow = SunShadow::new(&ctx.device);
        let [shadow_matrices, shadow_texture, shadow_sampler] = sun_shadow.world_bindings();
        let world_bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("world_bind_group"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: lighting_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&visibility.view),
                },
                shadow_matrices,
                shadow_texture,
                shadow_sampler,
            ],
        });

        Self {
            config,
            world_pipeline,
            effects_pipeline,
            sky_pipeline,
            skinned_pipeline,
            skinned_palette_layout,
            upscale_pipeline_cache: std::collections::HashMap::new(),
            world_bind_group,
            sun_shadow,
            visibility,
            upscale_bind_group_layout,
            sampler,
            camera_uniform_buffer,
            lighting_uniform_buffer,
            upscale_uniform_buffer,
            identity_instance_buffer,
            chunk_pool: ChunkMeshPool::new(),
            prototypes: Vec::new(),
            dynamic_instance_buffer: DynamicInstanceBuffer::new(),
            skinned_prototypes: Vec::new(),
            skinned_palette_buffer: None,
            skinned_palette_bind_group: None,
            skinned_palette_capacity: 0,
            skinned_instance_buffer: None,
            skinned_instance_capacity: 0,
            internal_target: None,
            upscale_readback_target: None,
            last_stats: FrameStats::default(),
        }
    }

    #[must_use]
    pub const fn config(&self) -> &RenderPipelineConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut RenderPipelineConfig {
        &mut self.config
    }

    #[must_use]
    pub const fn last_frame_stats(&self) -> FrameStats {
        self.last_stats
    }

    #[must_use]
    pub const fn chunks(&self) -> &ChunkMeshPool {
        &self.chunk_pool
    }

    pub fn chunks_mut(&mut self) -> &mut ChunkMeshPool {
        &mut self.chunk_pool
    }

    pub(crate) fn update_visibility(
        &mut self,
        ctx: &GpuContext,
        scene: &crate::scene::DynamicSceneState,
    ) {
        self.visibility.update(&ctx.queue, scene);
    }

    pub fn upload_chunk(
        &mut self,
        ctx: &GpuContext,
        coord: ChunkCoord,
        revision: u64,
        aabb: RenderAabb,
        mesh: &MeshBuffer,
    ) -> bool {
        self.chunk_pool
            .upload_chunk(&ctx.device, coord, revision, aabb, mesh)
    }

    pub fn register_prototype(
        &mut self,
        ctx: &GpuContext,
        label: &str,
        mesh: &MeshBuffer,
    ) -> PrototypeMeshId {
        let gpu_mesh = GpuMesh::upload(&ctx.device, label, mesh).unwrap_or_else(|| {
            // Fallback degenerate mesh if empty
            let empty_mesh = MeshBuffer {
                vertices: vec![WorldVertex::new(Vec3::ZERO, Vec3::Y, [1.0; 4])],
                indices: vec![0, 0, 0],
            };
            GpuMesh::upload(&ctx.device, label, &empty_mesh).unwrap()
        });
        let id = self.prototypes.len() as u32;
        self.prototypes.push(PrototypeRecord { mesh: gpu_mesh });
        PrototypeMeshId(id)
    }

    pub fn update_prototype(
        &mut self,
        ctx: &GpuContext,
        id: PrototypeMeshId,
        label: &str,
        mesh: &MeshBuffer,
    ) {
        if let Some(record) = self.prototypes.get_mut(id.0 as usize) {
            if let Some(gpu_mesh) = GpuMesh::upload(&ctx.device, label, mesh) {
                record.mesh = gpu_mesh;
            }
        }
    }

    pub fn register_skinned_prototype(
        &mut self,
        ctx: &GpuContext,
        label: &str,
        mesh: &crate::mesh::zombie_asset::SkinnedZombieMesh,
    ) -> SkinnedPrototypeMeshId {
        let gpu_mesh = SkinnedGpuMesh::upload(&ctx.device, label, mesh).unwrap_or_else(|| {
            let fallback = crate::mesh::zombie_asset::SkinnedZombieMesh {
                vertices: vec![crate::mesh::zombie_asset::SkinnedZombieVertex {
                    position: Vec3::ZERO,
                    normal: Vec3::Y,
                    color: [255; 4],
                    joints: [0; 4],
                    weights: [u16::MAX, 0, 0, 0],
                }],
                indices: vec![0, 0, 0],
            };
            SkinnedGpuMesh::upload(&ctx.device, label, &fallback).unwrap()
        });
        let id = self.skinned_prototypes.len() as u32;
        self.skinned_prototypes
            .push(SkinnedPrototypeRecord { mesh: gpu_mesh });
        SkinnedPrototypeMeshId(id)
    }

    fn prepare_skinned_buffers(&mut self, ctx: &GpuContext, draws: &[SkinnedActorDraw<'_>]) {
        if draws.is_empty() {
            return;
        }
        let alignment = ctx
            .device
            .limits()
            .min_uniform_buffer_offset_alignment
            .max(1) as usize;
        let palette_stride = (SKIN_PALETTE_BYTES as usize).div_ceil(alignment) * alignment;
        let palette_required = palette_stride * draws.len();
        if palette_required > self.skinned_palette_capacity || self.skinned_palette_buffer.is_none()
        {
            self.skinned_palette_capacity =
                palette_required.max(palette_stride).next_power_of_two();
            self.skinned_palette_buffer = Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("skinned_palette_ring"),
                size: self.skinned_palette_capacity as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            let buffer = self.skinned_palette_buffer.as_ref().unwrap();
            self.skinned_palette_bind_group =
                Some(ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("skinned_palette_bind_group"),
                    layout: &self.skinned_palette_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer,
                            offset: 0,
                            size: wgpu::BufferSize::new(SKIN_PALETTE_BYTES),
                        }),
                    }],
                }));
        }
        let instance_required = std::mem::size_of::<InstanceRaw>() * draws.len();
        if instance_required > self.skinned_instance_capacity
            || self.skinned_instance_buffer.is_none()
        {
            self.skinned_instance_capacity = instance_required.max(96).next_power_of_two();
            self.skinned_instance_buffer =
                Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("skinned_instance_buffer"),
                    size: self.skinned_instance_capacity as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
        }
        let instances: Vec<_> = draws.iter().map(|draw| draw.instance).collect();
        ctx.queue.write_buffer(
            self.skinned_instance_buffer.as_ref().unwrap(),
            0,
            bytemuck::cast_slice(&instances),
        );
        let Some(mut upload) = ctx.queue.write_buffer_with(
            self.skinned_palette_buffer.as_ref().unwrap(),
            0,
            wgpu::BufferSize::new(palette_required as u64).unwrap(),
        ) else {
            return;
        };
        let identities = [Mat4::IDENTITY; SKIN_PALETTE_JOINTS];
        for (index, draw) in draws.iter().enumerate() {
            let start = index * palette_stride;
            let count = draw.palette.len().min(SKIN_PALETTE_JOINTS);
            let matrices = bytemuck::cast_slice(&draw.palette[..count]);
            upload
                .slice(start..start + matrices.len())
                .copy_from_slice(matrices);
            upload
                .slice(start + matrices.len()..start + SKIN_PALETTE_BYTES as usize)
                .copy_from_slice(bytemuck::cast_slice(&identities[count..]));
            upload
                .slice(start + SKIN_PALETTE_BYTES as usize..start + palette_stride)
                .fill(0);
        }
    }

    fn draw_skinned_actors(
        &self,
        ctx: &GpuContext,
        pass: &mut wgpu::RenderPass<'_>,
        draws: &[SkinnedActorDraw<'_>],
    ) -> (u32, u32, u64) {
        if draws.is_empty() {
            return (0, 0, 0);
        }
        pass.set_pipeline(&self.skinned_pipeline);
        pass.set_bind_group(0, &self.world_bind_group, &[]);
        let palette_group = self.skinned_palette_bind_group.as_ref().unwrap();
        let instance_buffer = self.skinned_instance_buffer.as_ref().unwrap();
        let alignment = ctx
            .device
            .limits()
            .min_uniform_buffer_offset_alignment
            .max(1) as usize;
        let palette_stride = (SKIN_PALETTE_BYTES as usize).div_ceil(alignment) * alignment;
        let mut instances_drawn = 0;
        let mut triangles_submitted = 0;
        for (index, draw) in draws.iter().enumerate() {
            let Some(proto) = self.skinned_prototypes.get(draw.mesh.0 as usize) else {
                continue;
            };
            pass.set_bind_group(1, palette_group, &[(index * palette_stride) as u32]);
            pass.set_vertex_buffer(0, proto.mesh.vertex_buffer.slice(..));
            let instance_start = (index * std::mem::size_of::<InstanceRaw>()) as u64;
            let instance_end = instance_start + std::mem::size_of::<InstanceRaw>() as u64;
            pass.set_vertex_buffer(1, instance_buffer.slice(instance_start..instance_end));
            pass.set_index_buffer(proto.mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..proto.mesh.index_count, 0, 0..1);
            instances_drawn += 1;
            triangles_submitted += (proto.mesh.index_count / 3) as u64;
        }
        (instances_drawn, instances_drawn, triangles_submitted)
    }

    fn draw_effects(
        &self,
        ctx: &GpuContext,
        pass: &mut wgpu::RenderPass<'_>,
        mesh: Option<&MeshBuffer>,
    ) -> u64 {
        let Some(mesh) = mesh.filter(|mesh| !mesh.is_empty()) else {
            return 0;
        };
        let Some(mesh) = GpuMesh::upload(&ctx.device, "transient_mesh", mesh) else {
            return 0;
        };
        // Test against opaque world and actors. A translucent puff must blend
        // over whatever is behind it without masking other effects in depth.
        pass.set_pipeline(&self.effects_pipeline);
        pass.set_bind_group(0, &self.world_bind_group, &[]);
        pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
        pass.set_vertex_buffer(1, self.identity_instance_buffer.slice(..));
        pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..mesh.index_count, 0, 0..1);
        (mesh.index_count / 3) as u64
    }

    /// Number of retained prototype slots (test-only budget assertion).
    #[cfg(test)]
    pub(crate) fn prototype_count(&self) -> usize {
        self.prototypes.len()
    }

    fn get_or_create_upscale_pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> &wgpu::RenderPipeline {
        self.upscale_pipeline_cache
            .entry(format)
            .or_insert_with(|| {
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("upscale_pipeline_layout"),
                    bind_group_layouts: &[Some(&self.upscale_bind_group_layout)],
                    immediate_size: 0,
                });
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("upscale_shader"),
                    source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(include_str!(
                        "../shaders/upscale.wgsl"
                    ))),
                });
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("upscale_render_pipeline"),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        buffers: &[],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: Some(wgpu::BlendState::REPLACE),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                })
            })
    }

    fn resolve_dimensions(&self, camera: &CameraFrame) -> (UVec2, UVec2) {
        let output_size = camera.viewport_size;
        let internal_size = match self.config.resolution_policy {
            InternalResolutionPolicy::FromCameraFrame => camera.internal_size,
            InternalResolutionPolicy::AutoRetro {
                max_short_side,
                max_long_side,
            } => crate::camera::compute_internal_resolution(
                output_size.x,
                output_size.y,
                max_short_side,
                max_long_side,
            ),
            InternalResolutionPolicy::Fixed(size) => size,
            InternalResolutionPolicy::Native1To1 => output_size,
        };
        (internal_size, output_size)
    }

    fn prepare_instance_batches(
        &mut self,
        ctx: &GpuContext,
        camera: &CameraFrame,
        batches: &[InstanceBatch<'_>],
    ) -> Vec<PreparedInstanceBatch> {
        self.dynamic_instance_buffer.prepare_filtered_batches(
            &ctx.device,
            &ctx.queue,
            batches,
            "instance_buffer",
            |id, instance| {
                let Some(proto) = self.prototypes.get(id.0 as usize) else {
                    return false;
                };
                let model = Mat4::from_cols_array_2d(&[
                    instance.model_col0,
                    instance.model_col1,
                    instance.model_col2,
                    instance.model_col3,
                ]);
                // First-person held meshes use a reserved depth slice in the
                // vertex shader, so their ordinary world bounds cannot cull them.
                let held = (instance.instance_meta[0] >> 16)
                    & u32::from(crate::mesh::MaterialFlags::FIRST_PERSON_HELD.0)
                    != 0;
                held || camera
                    .frustum
                    .intersects_aabb(crate::lod::transformed_actor_bounds(model, proto.mesh.aabb))
            },
        )
    }

    fn draw_chunks<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'_>,
        camera: &CameraFrame,
        glass: &mut Vec<(&'a ChunkGpuSlot, &'a GpuMesh, &'a ChunkMeshSection)>,
    ) -> (u32, u32, u64) {
        let mut drawn = 0;
        let mut culled = 0;
        let mut triangles = 0;
        for coord in self.chunk_pool.sorted_coords() {
            let Some(slot) = self.chunk_pool.get(coord) else {
                continue;
            };
            if self.config.frustum_cull_chunks && !camera.frustum.intersects_aabb(slot.aabb) {
                culled += 1;
                continue;
            }
            let Some(mesh) = &slot.gpu_mesh else {
                continue;
            };
            let frustum = self.config.frustum_cull_chunks.then_some(&camera.frustum);
            let ranges = slot.visible_ranges(frustum);
            let previous_glass_count = glass.len();
            glass.extend(
                slot.glass_sections
                    .iter()
                    .filter(|section| frustum.is_none_or(|f| f.intersects_aabb(section.bounds)))
                    .map(|section| (slot, mesh, section)),
            );
            let mut bound = false;
            for range in ranges {
                if !bound {
                    pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                    pass.set_vertex_buffer(1, slot.instance_buffer.slice(..));
                    pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    bound = true;
                }
                triangles += u64::from((range.end - range.start) / 3);
                pass.draw_indexed(range, 0, 0..1);
            }
            let visible = bound || glass.len() > previous_glass_count;
            drawn += u32::from(visible);
            culled += u32::from(!visible);
        }
        (drawn, culled, triangles)
    }

    fn draw_window_glass(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        camera: &CameraFrame,
        glass: &mut [(&ChunkGpuSlot, &GpuMesh, &ChunkMeshSection)],
    ) -> u64 {
        if glass.is_empty() {
            return 0;
        }
        // Use the same depth test and alpha blending as transient effects.
        // Draw distant sections first so nearby panes tint the scene behind them.
        let depth =
            |section: &ChunkMeshSection| (section.bounds.center() - camera.eye).dot(camera.forward);
        glass.sort_by(|a, b| depth(b.2).total_cmp(&depth(a.2)));
        pass.set_pipeline(&self.effects_pipeline);
        pass.set_bind_group(0, &self.world_bind_group, &[]);
        let mut triangles = 0;
        for &(slot, mesh, section) in glass.iter() {
            pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
            pass.set_vertex_buffer(1, slot.instance_buffer.slice(..));
            pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(section.indices.clone(), 0, 0..1);
            triangles += u64::from(section.indices.len() as u32 / 3);
        }
        triangles
    }

    pub fn render_offscreen_rgba8(
        &mut self,
        ctx: &GpuContext,
        camera: &CameraFrame,
        lighting: &SceneLightingUniforms,
        instances: &[InstanceBatch<'_>],
        transient_mesh: Option<&MeshBuffer>,
    ) -> Result<RgbaImage, GpuError> {
        self.render_offscreen_rgba8_with_skinned(
            ctx,
            camera,
            lighting,
            instances,
            transient_mesh,
            &[],
        )
    }

    pub fn render_offscreen_rgba8_with_skinned(
        &mut self,
        ctx: &GpuContext,
        camera: &CameraFrame,
        lighting: &SceneLightingUniforms,
        instances: &[InstanceBatch<'_>],
        transient_mesh: Option<&MeshBuffer>,
        skinned_draws: &[SkinnedActorDraw<'_>],
    ) -> Result<RgbaImage, GpuError> {
        let (internal_size, output_size) = self.resolve_dimensions(camera);

        if self
            .internal_target
            .as_ref()
            .is_none_or(|t| t.width != internal_size.x || t.height != internal_size.y)
        {
            self.internal_target = Some(OffscreenTarget::new(
                &ctx.device,
                internal_size.x,
                internal_size.y,
                "internal_render_target",
            ));
        }

        let needs_upscale = internal_size != output_size;
        if needs_upscale {
            if self
                .upscale_readback_target
                .as_ref()
                .is_none_or(|t| t.width != output_size.x || t.height != output_size.y)
            {
                self.upscale_readback_target = Some(UpscaleReadbackTarget::new(
                    &ctx.device,
                    output_size.x,
                    output_size.y,
                    wgpu::TextureFormat::Rgba8Unorm,
                ));
            }
            let _ =
                self.get_or_create_upscale_pipeline(&ctx.device, wgpu::TextureFormat::Rgba8Unorm);
        }

        // Write uniform buffers
        let cam_uniforms = camera.to_gpu_uniforms();
        ctx.queue.write_buffer(
            &self.camera_uniform_buffer,
            0,
            bytemuck::bytes_of(&cam_uniforms),
        );
        let local_lighting = lighting.relative_to(camera.render_origin());
        ctx.queue.write_buffer(
            &self.lighting_uniform_buffer,
            0,
            bytemuck::bytes_of(&local_lighting),
        );

        self.prepare_skinned_buffers(ctx, skinned_draws);
        let clear_color = self.config.clear_color_rgba;
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render_encoder"),
            });
        self.sun_shadow
            .draw(ctx, &mut encoder, camera, lighting, &self.chunk_pool);

        // Pack every instanced batch into one upload up front. Each draw call
        // below gets its own stable range, because command encoding does not
        // snapshot the buffer contents.
        let prepared_batches = self.prepare_instance_batches(ctx, camera, instances);
        let target = self.internal_target.as_ref().unwrap();

        let chunks_drawn;
        let chunks_culled;
        let mut prototype_batches_drawn = 0_u32;
        let mut instances_drawn = 0_u32;
        let mut triangles_submitted;
        let chunks_resident = self.chunk_pool.len() as u32;

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world_render_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: clear_color[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if lighting.counts_and_flags[1] & shading_flags::CLEAR_DAY_SKY != 0 {
                pass.set_pipeline(&self.sky_pipeline);
                pass.set_bind_group(0, &self.world_bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            pass.set_pipeline(&self.world_pipeline);
            pass.set_bind_group(0, &self.world_bind_group, &[]);

            let mut glass = Vec::new();
            (chunks_drawn, chunks_culled, triangles_submitted) =
                self.draw_chunks(&mut pass, camera, &mut glass);

            // Draw instanced batches from their own slices of the shared buffer
            if let Some(inst_buf) = self.dynamic_instance_buffer.buffer() {
                pass.set_vertex_buffer(1, inst_buf.slice(..));
                for batch in &prepared_batches {
                    let Some(proto) = self.prototypes.get(batch.mesh.0 as usize) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, proto.mesh.vertex_buffer.slice(..));
                    pass.set_index_buffer(
                        proto.mesh.index_buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    let inst_count = batch.instance_range.end - batch.instance_range.start;
                    pass.draw_indexed(0..proto.mesh.index_count, 0, batch.instance_range.clone());
                    prototype_batches_drawn += 1;
                    instances_drawn += inst_count;
                    triangles_submitted +=
                        ((proto.mesh.index_count / 3) as u64) * (inst_count as u64);
                }
            }

            let (skinned_batches, skinned_instances, skinned_triangles) =
                self.draw_skinned_actors(ctx, &mut pass, skinned_draws);
            prototype_batches_drawn += skinned_batches;
            instances_drawn += skinned_instances;
            triangles_submitted += skinned_triangles;
            triangles_submitted += self.draw_window_glass(&mut pass, camera, &mut glass);
            triangles_submitted += self.draw_effects(ctx, &mut pass, transient_mesh);
        }

        self.last_stats = FrameStats {
            internal_size,
            output_size,
            used_upscale_pass: needs_upscale,
            chunks_resident,
            chunks_drawn,
            chunks_culled,
            prototype_batches_drawn,
            instances_drawn,
            triangles_submitted,
        };

        if needs_upscale {
            let upscale_target = self.upscale_readback_target.as_ref().unwrap();
            let upscale_uniforms = UpscaleUniforms {
                output_is_srgb: 0,
                _pad: [0; 3],
            };
            ctx.queue.write_buffer(
                &self.upscale_uniform_buffer,
                0,
                bytemuck::bytes_of(&upscale_uniforms),
            );

            let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("upscale_bind_group"),
                layout: &self.upscale_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&target.color_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.upscale_uniform_buffer.as_entire_binding(),
                    },
                ],
            });

            let pipeline = &self.upscale_pipeline_cache[&wgpu::TextureFormat::Rgba8Unorm];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("upscale_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &upscale_target.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);

            download_texture_rgba8(
                &ctx.device,
                &ctx.queue,
                encoder,
                &upscale_target.color_texture,
                &upscale_target.staging_buffer,
                [upscale_target.width, upscale_target.height],
            )
        } else {
            download_texture_rgba8(
                &ctx.device,
                &ctx.queue,
                encoder,
                &target.color_texture,
                &target.staging_buffer,
                [target.width, target.height],
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_to_surface(
        &mut self,
        ctx: &GpuContext,
        surface: &wgpu::Surface<'_>,
        surface_config: &wgpu::SurfaceConfiguration,
        camera: &CameraFrame,
        lighting: &SceneLightingUniforms,
        instances: &[InstanceBatch<'_>],
        transient_mesh: Option<&MeshBuffer>,
    ) -> Result<SurfaceFrameOutcome, GpuError> {
        self.render_to_surface_with_skinned(
            ctx,
            surface,
            surface_config,
            camera,
            lighting,
            instances,
            transient_mesh,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_to_surface_with_skinned(
        &mut self,
        ctx: &GpuContext,
        surface: &wgpu::Surface<'_>,
        surface_config: &wgpu::SurfaceConfiguration,
        camera: &CameraFrame,
        lighting: &SceneLightingUniforms,
        instances: &[InstanceBatch<'_>],
        transient_mesh: Option<&MeshBuffer>,
        skinned_draws: &[SkinnedActorDraw<'_>],
    ) -> Result<SurfaceFrameOutcome, GpuError> {
        let (surface_texture, suboptimal) = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
            wgpu::CurrentSurfaceTexture::Timeout => return Ok(SurfaceFrameOutcome::SkippedTimeout),
            wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(SurfaceFrameOutcome::SkippedOccluded);
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                return Ok(SurfaceFrameOutcome::NeedsReconfigure);
            }
            wgpu::CurrentSurfaceTexture::Lost => return Ok(SurfaceFrameOutcome::SurfaceLost),
            wgpu::CurrentSurfaceTexture::Validation => return Ok(SurfaceFrameOutcome::SurfaceLost),
        };

        let (internal_size, output_size) = self.resolve_dimensions(camera);
        if self
            .internal_target
            .as_ref()
            .is_none_or(|t| t.width != internal_size.x || t.height != internal_size.y)
        {
            self.internal_target = Some(OffscreenTarget::new(
                &ctx.device,
                internal_size.x,
                internal_size.y,
                "internal_render_target",
            ));
        }
        let _ = self.get_or_create_upscale_pipeline(&ctx.device, surface_config.format);

        let cam_uniforms = camera.to_gpu_uniforms();
        ctx.queue.write_buffer(
            &self.camera_uniform_buffer,
            0,
            bytemuck::bytes_of(&cam_uniforms),
        );
        let local_lighting = lighting.relative_to(camera.render_origin());
        ctx.queue.write_buffer(
            &self.lighting_uniform_buffer,
            0,
            bytemuck::bytes_of(&local_lighting),
        );

        self.prepare_skinned_buffers(ctx, skinned_draws);
        let clear_color = self.config.clear_color_rgba;
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("surface_render_encoder"),
            });
        self.sun_shadow
            .draw(ctx, &mut encoder, camera, lighting, &self.chunk_pool);

        // Same single-upload scheme as the offscreen path: every batch draws from
        // its own range of the shared instance buffer.
        let prepared_batches = self.prepare_instance_batches(ctx, camera, instances);
        let target = self.internal_target.as_ref().unwrap();

        let chunks_drawn;
        let chunks_culled;
        let mut prototype_batches_drawn = 0_u32;
        let mut instances_drawn = 0_u32;
        let mut triangles_submitted;
        let chunks_resident = self.chunk_pool.len() as u32;

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world_render_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: clear_color[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if lighting.counts_and_flags[1] & shading_flags::CLEAR_DAY_SKY != 0 {
                pass.set_pipeline(&self.sky_pipeline);
                pass.set_bind_group(0, &self.world_bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            pass.set_pipeline(&self.world_pipeline);
            pass.set_bind_group(0, &self.world_bind_group, &[]);

            let mut glass = Vec::new();
            (chunks_drawn, chunks_culled, triangles_submitted) =
                self.draw_chunks(&mut pass, camera, &mut glass);

            if let Some(inst_buf) = self.dynamic_instance_buffer.buffer() {
                pass.set_vertex_buffer(1, inst_buf.slice(..));
                for batch in &prepared_batches {
                    let Some(proto) = self.prototypes.get(batch.mesh.0 as usize) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, proto.mesh.vertex_buffer.slice(..));
                    pass.set_index_buffer(
                        proto.mesh.index_buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    let inst_count = batch.instance_range.end - batch.instance_range.start;
                    pass.draw_indexed(0..proto.mesh.index_count, 0, batch.instance_range.clone());
                    prototype_batches_drawn += 1;
                    instances_drawn += inst_count;
                    triangles_submitted +=
                        ((proto.mesh.index_count / 3) as u64) * (inst_count as u64);
                }
            }

            let (skinned_batches, skinned_instances, skinned_triangles) =
                self.draw_skinned_actors(ctx, &mut pass, skinned_draws);
            prototype_batches_drawn += skinned_batches;
            instances_drawn += skinned_instances;
            triangles_submitted += skinned_triangles;
            triangles_submitted += self.draw_window_glass(&mut pass, camera, &mut glass);
            triangles_submitted += self.draw_effects(ctx, &mut pass, transient_mesh);
        }

        self.last_stats = FrameStats {
            internal_size,
            output_size,
            used_upscale_pass: internal_size != output_size,
            chunks_resident,
            chunks_drawn,
            chunks_culled,
            prototype_batches_drawn,
            instances_drawn,
            triangles_submitted,
        };

        // Upscale pass into surface texture view
        let surface_view = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let output_is_srgb = if surface_config.format.is_srgb() {
            1
        } else {
            0
        };
        let upscale_uniforms = UpscaleUniforms {
            output_is_srgb,
            _pad: [0; 3],
        };
        ctx.queue.write_buffer(
            &self.upscale_uniform_buffer,
            0,
            bytemuck::bytes_of(&upscale_uniforms),
        );

        let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface_upscale_bind_group"),
            layout: &self.upscale_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&target.color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.upscale_uniform_buffer.as_entire_binding(),
                },
            ],
        });

        let pipeline = &self.upscale_pipeline_cache[&surface_config.format];
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("surface_upscale_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &surface_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);

        ctx.queue.submit(Some(encoder.finish()));
        ctx.queue.present(surface_texture);

        Ok(SurfaceFrameOutcome::Presented {
            suboptimal,
            stats: self.last_stats,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::CameraRig;
    use crate::mesh::{MeshBuilder, VertexMeta};

    #[test]
    fn translucent_effects_blend_over_actors_and_respect_their_depth() {
        use crate::mesh::MaterialFlags;

        let ctx = GpuContext::new_headless().expect("GpuContext init failed");
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());
        let mut rig = CameraRig::new(96, 96);
        rig.set_mode(crate::CameraMode::Overhead);
        let camera = rig.update(crate::camera::CameraTarget::default(), 0.0);
        let lighting = SceneLightingUniforms::dusk_default();
        let quad = |y, color| {
            let mut mesh = MeshBuilder::new();
            mesh.push_quad(
                Vec3::new(-2.0, y, -2.0),
                Vec3::new(-2.0, y, 2.0),
                Vec3::new(2.0, y, 2.0),
                Vec3::new(2.0, y, -2.0),
                color,
                VertexMeta::DEFAULT.with_flags(MaterialFlags::UNLIT),
            );
            mesh.build()
        };
        let actor =
            renderer.register_prototype(&ctx, "opaque_actor", &quad(1.0, [0.0, 0.0, 1.0, 1.0]));
        let actors = [InstanceBatch {
            mesh: actor,
            instances: &[InstanceRaw::IDENTITY],
        }];
        let mut render_center = |effect: Option<&MeshBuffer>| {
            renderer
                .render_offscreen_rgba8(&ctx, &camera, &lighting, &actors, effect)
                .unwrap()
                .pixel(48, 48)
        };
        let baseline = render_center(None);
        let translucent = [1.0, 0.0, 0.0, 0.5];
        assert_eq!(render_center(Some(&quad(0.5, translucent))), baseline);
        let blended = render_center(Some(&quad(1.5, translucent)));
        assert!(blended[0] > baseline[0] + 50, "{blended:?}");
        assert!(
            blended[2] > 50 && blended[2] < baseline[2] - 50,
            "{blended:?}"
        );
    }

    #[test]
    fn window_glass_blends_over_actors_and_respects_their_depth() {
        use crate::mesh::{GeometryTag, MaterialFlags};

        let ctx = GpuContext::new_headless().unwrap();
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());
        let mut rig = CameraRig::new(96, 96);
        rig.set_mode(crate::CameraMode::Overhead);
        let camera = rig.update(crate::camera::CameraTarget::default(), 0.0);
        let lighting = SceneLightingUniforms::dusk_default();
        let quad = |y, color, tag| {
            let mut mesh = MeshBuilder::new();
            mesh.push_quad(
                Vec3::new(-0.5, y, -0.5),
                Vec3::new(-0.5, y, 0.5),
                Vec3::new(0.5, y, 0.5),
                Vec3::new(0.5, y, -0.5),
                color,
                VertexMeta::DEFAULT
                    .with_tag(tag)
                    .with_flags(MaterialFlags::UNLIT),
            );
            mesh.build()
        };
        let actor = renderer.register_prototype(
            &ctx,
            "opaque_actor",
            &quad(1.0, [0.0, 0.0, 1.0, 1.0], GeometryTag::Actor),
        );
        let actors = [InstanceBatch {
            mesh: actor,
            instances: &[InstanceRaw::IDENTITY],
        }];
        let mut render_center = |glass_height, revision| {
            let pane = quad(
                glass_height,
                [1.0, 0.0, 0.0, 0.22],
                GeometryTag::WindowGlass,
            );
            renderer.upload_chunk(
                &ctx,
                ChunkCoord::from_pos(zombiebox_core::Position::new(0, 0)),
                revision,
                pane.compute_aabb().unwrap(),
                &pane,
            );
            renderer
                .render_offscreen_rgba8(&ctx, &camera, &lighting, &actors, None)
                .unwrap()
                .pixel(48, 48)
        };
        assert_eq!(render_center(0.5, 1), [0, 0, 255, 255]);
        let blended = render_center(1.5, 2);
        assert!((50..=60).contains(&blended[0]), "{blended:?}");
        assert!((195..=205).contains(&blended[2]), "{blended:?}");
    }

    #[test]
    fn county_sun_shadow_falls_away_from_the_light_with_a_shifted_render_origin() {
        let ctx = GpuContext::new_headless().expect("GpuContext init failed");
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());
        let center = Vec3::new(36.0, 0.0, 52.0);
        let mut rig = CameraRig::new(128, 128);
        rig.set_mode(crate::CameraMode::Overhead);
        let camera = rig.update(
            crate::camera::CameraTarget {
                position: crate::coords::render_to_sim_point(center),
                ..Default::default()
            },
            0.0,
        );
        assert_ne!(camera.render_origin(), Vec3::ZERO);

        let mut mesh = MeshBuilder::new();
        let mut push_horizontal_quad = |half_width: f32, height: f32| {
            mesh.push_quad(
                center + Vec3::new(-half_width, height, -half_width),
                center + Vec3::new(-half_width, height, half_width),
                center + Vec3::new(half_width, height, half_width),
                center + Vec3::new(half_width, height, -half_width),
                [0.8, 0.8, 0.8, 1.0],
                VertexMeta::DEFAULT,
            );
        };
        push_horizontal_quad(5.0, 0.0);
        push_horizontal_quad(0.65, 2.0);
        renderer.upload_chunk(
            &ctx,
            ChunkCoord::new(2, 3),
            1,
            mesh.as_mesh().compute_aabb().unwrap(),
            mesh.as_mesh(),
        );

        let mut lighting = SceneLightingUniforms::dusk_default();
        let sun = Vec3::new(-1.0, 1.0, 0.0).normalize();
        lighting.sun_dir_and_intensity = sun.extend(0.85).to_array();
        lighting.player_position = center.extend(1.0).to_array();
        let direct = renderer
            .render_offscreen_rgba8(&ctx, &camera, &lighting, &[], None)
            .unwrap();
        lighting.counts_and_flags[1] |= shading_flags::CLEAR_DAY_SKY | shading_flags::SUN_SHADOW;
        let shaded = renderer
            .render_offscreen_rgba8(&ctx, &camera, &lighting, &[], None)
            .unwrap();
        let at = |image: &RgbaImage, dx| {
            let px = camera
                .project_to_screen(center + Vec3::new(dx, 0.0, 0.0))
                .unwrap()
                .px;
            image.pixel(px.x as u32, px.y as u32)[0]
        };
        assert!(at(&direct, 2.0).saturating_sub(at(&shaded, 2.0)) > 45);
        assert_eq!(at(&direct, -2.0), at(&shaded, -2.0));

        // Replacing a caster while the camera and sun stand still must refresh
        // the cached depth map on the very next frame.
        let mut ground_only = mesh.build();
        ground_only.vertices.truncate(4);
        ground_only.indices.truncate(6);
        renderer.upload_chunk(
            &ctx,
            ChunkCoord::new(2, 3),
            2,
            ground_only.compute_aabb().unwrap(),
            &ground_only,
        );
        let after = renderer
            .render_offscreen_rgba8(&ctx, &camera, &lighting, &[], None)
            .unwrap();
        assert_eq!(at(&direct, 2.0), at(&after, 2.0));
    }

    #[test]
    fn depth_occlusion_front_wins_regardless_of_draw_order() {
        let ctx = GpuContext::new_headless().expect("GpuContext init failed");
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());

        let mut rig = CameraRig::new(100, 100);
        rig.set_mode(crate::camera::CameraMode::Overhead);
        rig.set_viewport(100, 100);

        let red = [1.0, 0.1, 0.1, 1.0];
        let green = [0.1, 1.0, 0.1, 1.0];

        // M_red HIGHER (Y = 2.0, closer to overhead camera!), m_green LOWER (Y = 0.5, farther).
        let mut m_red = MeshBuilder::new();
        m_red.push_quad(
            Vec3::new(-1.0, 2.0, -1.0),
            Vec3::new(-1.0, 2.0, 1.0),
            Vec3::new(1.0, 2.0, 1.0),
            Vec3::new(1.0, 2.0, -1.0),
            red,
            VertexMeta::DEFAULT
                .with_tag(crate::mesh::GeometryTag::Terrain)
                .with_flags(crate::mesh::MaterialFlags::UNLIT),
        );

        let mut m_green = MeshBuilder::new();
        m_green.push_quad(
            Vec3::new(-1.0, 0.5, -1.0),
            Vec3::new(-1.0, 0.5, 1.0),
            Vec3::new(1.0, 0.5, 1.0),
            Vec3::new(1.0, 0.5, -1.0),
            green,
            VertexMeta::DEFAULT
                .with_tag(crate::mesh::GeometryTag::Terrain)
                .with_flags(crate::mesh::MaterialFlags::UNLIT),
        );

        let lighting = SceneLightingUniforms::unlit_test();

        // Case A: Red in chunk (0,0), Green in chunk (1,0)
        renderer.upload_chunk(
            &ctx,
            ChunkCoord::new(0, 0),
            1,
            m_red.as_mesh().compute_aabb().unwrap(),
            m_red.as_mesh(),
        );
        renderer.upload_chunk(
            &ctx,
            ChunkCoord::new(1, 0),
            1,
            m_green.as_mesh().compute_aabb().unwrap(),
            m_green.as_mesh(),
        );

        let frame = rig.update(crate::camera::CameraTarget::default(), 0.016);
        let img = renderer
            .render_offscreen_rgba8(&ctx, &frame, &lighting, &[], None)
            .unwrap();

        // Center pixel should be red
        let center_px = img.pixel(50, 50);
        assert!(
            center_px[0] > 200 && center_px[1] < 50,
            "Center pixel should be red, got {center_px:?}"
        );

        // Recenter the GPU frame without moving the view. Resident chunks must
        // stay put across a focus-chunk transition, including their depth.
        let mut recentered = frame;
        recentered.focus.x += 32.0;
        let img_recentered = renderer
            .render_offscreen_rgba8(&ctx, &recentered, &lighting, &[], None)
            .unwrap();
        assert_eq!(img_recentered.pixel(50, 50), center_px);

        // Case B: Green in chunk (0,0), Red in chunk (1,0) - Red should still win via Depth32Float LessEqual
        renderer.upload_chunk(
            &ctx,
            ChunkCoord::new(0, 0),
            2,
            m_green.as_mesh().compute_aabb().unwrap(),
            m_green.as_mesh(),
        );
        renderer.upload_chunk(
            &ctx,
            ChunkCoord::new(1, 0),
            2,
            m_red.as_mesh().compute_aabb().unwrap(),
            m_red.as_mesh(),
        );

        let img_b = renderer
            .render_offscreen_rgba8(&ctx, &frame, &lighting, &[], None)
            .unwrap();
        let center_px_b = img_b.pixel(50, 50);
        assert!(
            center_px_b[0] > 200 && center_px_b[1] < 50,
            "Center pixel should still be red due to depth test, got {center_px_b:?}"
        );
    }

    #[test]
    fn cutaway_removes_shrouded_upper_floor_before_depth_write() {
        use crate::mesh::{GeometryTag, MaterialFlags};
        use crate::scene::{BuildingCutawayState, SceneManager};
        use zombiebox_core::{ActionGame, Position};

        let ctx = GpuContext::new_headless().expect("GPU setup");
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());
        let mut rig = CameraRig::new(100, 100);
        rig.set_mode(crate::CameraMode::Overhead);
        let camera = rig.update(crate::CameraTarget::default(), 0.0);
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, Position::new(0, 0), 0.0)
            .dynamic;
        scene.building_cutaways = vec![BuildingCutawayState {
            building_id: 1,
            floors: 2,
            foundation_z: 0.0,
            player_inside: true,
            wants_cutaway: true,
            openness: 1.0,
            stipple_step: 0,
            dither_opacity_u8: 0,
        }];
        let lighting = SceneLightingUniforms::for_scene(&scene, &camera);
        let mut mesh = MeshBuilder::new();
        let mut floor = |height, color, meta| {
            mesh.push_quad(
                Vec3::new(-2.0, height, -2.0),
                Vec3::new(-2.0, height, 2.0),
                Vec3::new(2.0, height, 2.0),
                Vec3::new(2.0, height, -2.0),
                color,
                meta,
            );
        };
        floor(
            0.0,
            [0.1, 1.0, 0.2, 1.0],
            VertexMeta::DEFAULT
                .with_tag(GeometryTag::Terrain)
                .with_flags(MaterialFlags::UNLIT),
        );
        floor(
            crate::FLOOR_H,
            [1.0, 0.1, 0.2, 1.0],
            VertexMeta::DEFAULT
                .with_tag(GeometryTag::InteriorFloor)
                .with_floor(1)
                .with_building(1, 0)
                .with_flags(MaterialFlags::UNLIT),
        );
        let mesh = mesh.build();

        scene.building_cutaways[0].dither_opacity_u8 = 255;
        renderer.update_visibility(&ctx, &scene);
        let closed = renderer
            .render_offscreen_rgba8(&ctx, &camera, &lighting, &[], Some(&mesh))
            .unwrap()
            .pixel(50, 50);
        assert!(
            closed[0] < 30 && closed[1] < 30,
            "shroud leaked floor color {closed:?}"
        );

        scene.building_cutaways[0].dither_opacity_u8 = 0;
        renderer.update_visibility(&ctx, &scene);
        let open = renderer
            .render_offscreen_rgba8(&ctx, &camera, &lighting, &[], Some(&mesh))
            .unwrap()
            .pixel(50, 50);
        assert!(
            open[0] < 50 && open[1] > 200,
            "shroud blocked cutaway {open:?}"
        );

        let mut interior_rig = CameraRig::new(100, 100);
        for mode in [crate::CameraMode::Chase, crate::CameraMode::FirstPerson] {
            interior_rig.set_mode(mode);
            let interior = interior_rig.update(crate::CameraTarget::default(), 0.0);
            let interior_lighting = SceneLightingUniforms::for_scene(&scene, &interior);
            assert_ne!(
                interior_lighting.counts_and_flags[1]
                    & super::super::uniforms::shading_flags::KEEP_INTERIORS,
                0
            );
            // Use the same overhead pose for pixel comparisons across visibility policies.
            let closed = renderer
                .render_offscreen_rgba8(&ctx, &camera, &interior_lighting, &[], Some(&mesh))
                .unwrap()
                .pixel(50, 50);
            assert!(
                closed[0] < 30 && closed[1] < 30,
                "{mode:?} cutaway or shroud leaked floor color {closed:?}"
            );
        }

        let first_person = interior_rig.current_frame();
        let first_person_lighting = SceneLightingUniforms::for_scene(&scene, &first_person);

        // The underside belongs to the visible room below even if the floor
        // above has never been discovered.
        let grid = &mut scene.local_visibility;
        for (index, cell) in grid.cells.iter_mut().enumerate() {
            cell.visibility = if index < grid.side * grid.side {
                zombiebox_core::TileVisibility::Visible
            } else {
                zombiebox_core::TileVisibility::Hidden
            };
        }
        renderer.update_visibility(&ctx, &scene);
        let mut ceiling = MeshBuilder::new();
        ceiling.push_quad(
            Vec3::new(-2.0, crate::FLOOR_H, -2.0),
            Vec3::new(2.0, crate::FLOOR_H, -2.0),
            Vec3::new(2.0, crate::FLOOR_H, 2.0),
            Vec3::new(-2.0, crate::FLOOR_H, 2.0),
            [1.0, 0.1, 0.2, 1.0],
            VertexMeta::DEFAULT
                .with_tag(GeometryTag::InteriorFloor)
                .with_floor(1)
                .with_building(1, 0)
                .with_flags(MaterialFlags::UNLIT),
        );
        interior_rig.adjust_first_person_look(0.0, -1.3);
        let upward_camera = interior_rig.update(crate::CameraTarget::default(), 0.0);
        let ceiling_color = renderer
            .render_offscreen_rgba8(
                &ctx,
                &upward_camera,
                &first_person_lighting,
                &[],
                Some(&ceiling.build()),
            )
            .unwrap()
            .pixel(50, 50);
        assert!(
            ceiling_color[0] > 200 && ceiling_color[1] < 50,
            "visible room ceiling was shrouded: {ceiling_color:?}"
        );
    }

    #[test]
    fn high_floor_roofs_and_eighth_visibility_layer_use_the_active_floor() {
        use crate::mesh::{GeometryTag, MaterialFlags};
        use crate::scene::{BuildingCutawayState, SceneManager};
        use zombiebox_core::{ActionGame, Position, TileVisibility};

        let ctx = GpuContext::new_headless().expect("GPU setup");
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());
        let mut rig = CameraRig::new(100, 100);
        rig.set_mode(crate::CameraMode::Overhead);
        let camera = rig.update(crate::CameraTarget::default(), 0.0);
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, Position::new(0, 0), 0.0)
            .dynamic;
        scene.active_floor = 5;
        scene.local_visibility.floor_count = 8;
        let area = scene.local_visibility.side * scene.local_visibility.side;
        let visible = scene.local_visibility.cells[0];
        scene.local_visibility.cells.resize(area * 8, visible);
        for (index, cell) in scene.local_visibility.cells.iter_mut().enumerate() {
            cell.visibility = if index / area == 7 {
                TileVisibility::Visible
            } else {
                TileVisibility::Hidden
            };
        }
        scene.building_cutaways = vec![BuildingCutawayState {
            building_id: 1,
            floors: 6,
            foundation_z: 0.0,
            player_inside: true,
            wants_cutaway: true,
            openness: 1.0,
            stipple_step: 0,
            dither_opacity_u8: 0,
        }];
        renderer.update_visibility(&ctx, &scene);
        let lighting = SceneLightingUniforms::for_scene(&scene, &camera);
        let render = |renderer: &mut GpuRenderer, tag, floor| {
            let mut mesh = MeshBuilder::new();
            for (height, color, meta) in [
                (
                    0.0,
                    [0.1, 1.0, 0.2, 1.0],
                    VertexMeta::DEFAULT
                        .with_tag(GeometryTag::Terrain)
                        .with_flags(MaterialFlags::UNLIT),
                ),
                (
                    1.0,
                    [1.0, 0.1, 0.2, 1.0],
                    VertexMeta::DEFAULT
                        .with_tag(tag)
                        .with_floor(floor)
                        .with_building(1, 0)
                        .with_flags(MaterialFlags::UNLIT),
                ),
            ] {
                mesh.push_quad(
                    Vec3::new(-2.0, height, -2.0),
                    Vec3::new(-2.0, height, 2.0),
                    Vec3::new(2.0, height, 2.0),
                    Vec3::new(2.0, height, -2.0),
                    color,
                    meta,
                );
            }
            renderer
                .render_offscreen_rgba8(&ctx, &camera, &lighting, &[], Some(&mesh.build()))
                .unwrap()
                .pixel(50, 50)
        };
        let tower = render(&mut renderer, GeometryTag::Roof, 6);
        assert!(
            tower[1] > 200 && tower[0] < 50,
            "sixth floor roof should dissolve: {tower:?}"
        );
        let podium = render(&mut renderer, GeometryTag::Roof, 2);
        assert!(
            podium[0] > 130 && podium[1] < 50,
            "lower podium roof should remain: {podium:?}"
        );
        // Disable cutaway to inspect the eighth visibility page directly.
        scene.building_cutaways[0].dither_opacity_u8 = 255;
        renderer.update_visibility(&ctx, &scene);
        let eighth = render(&mut renderer, GeometryTag::InteriorFloor, 7);
        assert!(
            eighth[0] > 200 && eighth[1] < 50,
            "eighth-floor visibility page: {eighth:?}"
        );
        let hidden = render(&mut renderer, GeometryTag::InteriorFloor, 6);
        assert!(
            hidden[0] < 100 && hidden[1] < 100,
            "hidden seventh-floor visibility page: {hidden:?}"
        );
    }

    #[test]
    fn headless_terrain_renders_birch_street_and_county_scenes_seam_free() {
        use std::collections::HashSet;
        use zombiebox_core::{
            ActionGame, CHUNK_SIZE, Ground, LandmarkKind, Position, Tile3D, WATER_SURFACE_Z,
            WORLD_SIZE, Water, World,
        };

        let ctx = GpuContext::new_headless().expect("GpuContext init failed");
        let mut renderer = GpuRenderer::new(&ctx, RenderPipelineConfig::default());
        let lighting = SceneLightingUniforms::dusk_default();
        let mesh_cfg = crate::TerrainMeshConfig::default();

        // 1. Birch Street (640x360 Isometric)
        {
            let res_game = ActionGame::residential(42);
            let mut mgr = crate::SceneManager::new();
            let mut rig = CameraRig::new(640, 360);
            rig.set_mode(crate::camera::CameraMode::Isometric);
            let target = crate::camera::CameraTarget {
                position: res_game.player_body().position,
                ..Default::default()
            };
            let cam_frame = rig.update(target, 0.016);
            let scene_frame = mgr.prepare(&res_game, &cam_frame, 0.016);
            crate::sync_terrain_chunks_to_gpu(&ctx, &mut renderer, &scene_frame, &mesh_cfg);
            let img = renderer
                .render_offscreen_rgba8(&ctx, &cam_frame, &lighting, &[], None)
                .unwrap();
            let stats = renderer.last_frame_stats();
            assert!(stats.chunks_drawn >= 1);
            let colors: HashSet<[u8; 3]> = img
                .pixels
                .chunks_exact(4)
                .map(|c| [c[0], c[1], c[2]])
                .collect();
            assert!(
                colors.len() >= 8,
                "Birch Street expected >= 8 colors, got {}",
                colors.len()
            );
        }

        // 2. County Seed 42 scenes
        let world = World::new(42);
        let mut county = ActionGame::county_with_world(world.clone());
        let mut mgr = crate::SceneManager::new();

        let bridge_pos = {
            let center = WORLD_SIZE / 2;
            let mut best: Option<(usize, i64, Position)> = None;
            for y in 16..(WORLD_SIZE - 16) {
                for x in 16..(WORLD_SIZE - 16) {
                    let pos = Position::new(x, y);
                    if let Some(t) = world.tile_at(pos)
                        && t.ground == Ground::Bridge
                        && t.water == Some(Water::River)
                    {
                        let mut rc = 0usize;
                        for dy in -3..=3 {
                            for dx in -3..=3 {
                                if world
                                    .tile_at(Position::new(x + dx, y + dy))
                                    .is_some_and(|nt| nt.water == Some(Water::River))
                                {
                                    rc += 1;
                                }
                            }
                        }
                        let dist2 = i64::from(x - center).pow(2) + i64::from(y - center).pow(2);
                        if best.is_none_or(|(bc, bd, _)| rc > bc || (rc == bc && dist2 < bd)) {
                            best = Some((rc, dist2, pos));
                        }
                    }
                }
            }
            best.expect("county has river bridge").2
        };
        let downtown_pos = world
            .landmarks()
            .iter()
            .find(|l| l.kind == LandmarkKind::Downtown)
            .unwrap()
            .entrance;
        let mountain_pos = world
            .landmarks()
            .iter()
            .find(|l| l.kind == LandmarkKind::Mountain)
            .unwrap()
            .entrance;

        for (label, pos, mode) in [
            (
                "spawn",
                county.player_tile().pos(),
                crate::camera::CameraMode::Isometric,
            ),
            (
                "river-bridge-iso",
                bridge_pos,
                crate::camera::CameraMode::Isometric,
            ),
            (
                "river-bridge-orbit",
                bridge_pos,
                crate::camera::CameraMode::Orbit,
            ),
            (
                "downtown",
                downtown_pos,
                crate::camera::CameraMode::Isometric,
            ),
            (
                "mountains",
                mountain_pos,
                crate::camera::CameraMode::Isometric,
            ),
        ] {
            county.teleport(Tile3D::from_pos(pos, 0));
            mgr.notify_teleport();
            let mut rig = CameraRig::new(640, 360);
            rig.set_mode(mode);
            if mode == crate::camera::CameraMode::Orbit {
                rig.orbit_rotate(0.65, -0.05);
            }
            let target = crate::camera::CameraTarget {
                position: county.player_body().position,
                ..Default::default()
            };
            let cam_frame = rig.update(target, 0.016);
            let scene_frame = mgr.prepare(&county, &cam_frame, 0.016);
            crate::sync_terrain_chunks_to_gpu(&ctx, &mut renderer, &scene_frame, &mesh_cfg);
            let img = renderer
                .render_offscreen_rgba8(&ctx, &cam_frame, &lighting, &[], None)
                .unwrap();
            let stats = renderer.last_frame_stats();
            assert!(stats.chunks_drawn >= 1, "{label} drew 0 chunks");
            let colors: HashSet<[u8; 3]> = img
                .pixels
                .chunks_exact(4)
                .map(|c| [c[0], c[1], c[2]])
                .collect();
            assert!(
                colors.len() >= 8,
                "{label} expected >= 8 distinct colors, got {}",
                colors.len()
            );

            if label == "river-bridge-iso" {
                let bq = world.bridge_quad(bridge_pos).unwrap();
                let bz = (bq[0] + bq[1] + bq[2] + bq[3]) * 0.25;
                let sp_bridge = cam_frame
                    .project_sim_to_screen(zombiebox_core::Vec3::new(
                        bridge_pos.x as f32,
                        bridge_pos.y as f32,
                        bz,
                    ))
                    .unwrap();
                let bpx = img.pixel(
                    (sp_bridge.px.x as u32).min(639),
                    (sp_bridge.px.y as u32).min(359),
                );
                if world
                    .road_layout()
                    .and_then(|r| r.tile(bridge_pos))
                    .is_some()
                {
                    assert!(
                        bpx[0] < 150 && bpx[1] < 150 && bpx[2] < 150,
                        "classified bridge should have a dark asphalt deck, got {bpx:?}"
                    );
                } else {
                    assert!(
                        bpx[0] > bpx[2],
                        "unclassified bridge should retain warm timber, got {bpx:?}"
                    );
                }

                // Find adjacent open river water tile
                let mut water_tile = None;
                for dy in -4..=4 {
                    for dx in -4..=4 {
                        let p = Position::new(bridge_pos.x + dx, bridge_pos.y + dy);
                        if world.tile_at(p).is_some_and(|t| {
                            t.ground == Ground::River && t.water == Some(Water::River)
                        }) {
                            water_tile = Some(p);
                            break;
                        }
                    }
                    if water_tile.is_some() {
                        break;
                    }
                }
                let wp = water_tile.expect("open river tile near bridge");
                let sp_water = cam_frame
                    .project_sim_to_screen(zombiebox_core::Vec3::new(
                        wp.x as f32,
                        wp.y as f32,
                        WATER_SURFACE_Z,
                    ))
                    .unwrap();
                let wpx = img.pixel(
                    (sp_water.px.x as u32).min(639),
                    (sp_water.px.y as u32).min(359),
                );
                assert!(
                    wpx[2] > wpx[0],
                    "projected water pixel should be blue, got {wpx:?}"
                );
            }
        }

        // 3. Zero chunk-seam crack test with bright magenta sentinel clear color
        let mut crack_renderer = GpuRenderer::new(
            &ctx,
            RenderPipelineConfig {
                clear_color_rgba: [1.0, 0.0, 1.0, 1.0],
                ..Default::default()
            },
        );
        county.teleport(Tile3D::from_pos(downtown_pos, 0));
        mgr.notify_teleport();
        let fc = ChunkCoord::from_pos(downtown_pos);
        let seam_xy = zombiebox_core::Vec2::new(
            (fc.cx + 1) as f32 * CHUNK_SIZE as f32 - 0.5,
            (fc.cy + 1) as f32 * CHUNK_SIZE as f32 - 0.5,
        );
        let seam_z = world.elevation_at(seam_xy).unwrap_or(0.0);
        let mut rig = CameraRig::new(640, 360);
        rig.set_mode(crate::camera::CameraMode::Isometric);
        let cam_frame = rig.update(
            crate::camera::CameraTarget {
                position: seam_xy.extend(seam_z),
                ..Default::default()
            },
            0.016,
        );
        let scene_frame = mgr.prepare(&county, &cam_frame, 0.016);
        crate::sync_terrain_chunks_to_gpu(&ctx, &mut crack_renderer, &scene_frame, &mesh_cfg);
        let crack_img = crack_renderer
            .render_offscreen_rgba8(&ctx, &cam_frame, &lighting, &[], None)
            .unwrap();
        let x_lo = 640 / 8;
        let x_hi = 640 - x_lo;
        let y_lo = 360 / 8;
        let y_hi = 360 - y_lo;
        let mut magenta_hits = 0usize;
        for y in y_lo..y_hi {
            for x in x_lo..x_hi {
                let px = crack_img.pixel(x, y);
                if px[0] > 230 && px[1] < 25 && px[2] > 230 {
                    magenta_hits += 1;
                }
            }
        }
        assert_eq!(
            magenta_hits, 0,
            "detected {magenta_hits} magenta background crack pixels along chunk boundary!"
        );
    }
}
