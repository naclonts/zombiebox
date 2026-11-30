//! Local directional depth map for resident county terrain and structures.

use glam::{Mat4, Vec3};

use super::GpuContext;
use super::buffers::{ChunkMeshPool, instance_raw_layout, world_vertex_layout};
use super::uniforms::{SceneLightingUniforms, shading_flags};
use crate::camera::{CameraFrame, Frustum};

const MAP_SIZE: u32 = 1024;
const HALF_WIDTH: f32 = 28.0;
const DEPTH_RANGE: f32 = 144.0;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24Plus;

pub(super) struct SunShadow {
    view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    caster_bind_group: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    cached: Option<CachedShadow>,
}

struct CachedShadow {
    player: Vec3,
    light: Vec3,
    render_origin: Vec3,
    chunk_generation: u64,
    view_proj: Mat4,
}

impl SunShadow {
    pub(super) const WORLD_LAYOUT_ENTRIES: [wgpu::BindGroupLayoutEntry; 3] = [
        wgpu::BindGroupLayoutEntry {
            binding: 3,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(64),
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 5,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
            count: None,
        },
    ];

    pub(super) fn new(device: &wgpu::Device) -> Self {
        let view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("sun_shadow_depth"),
                size: wgpu::Extent3d {
                    width: MAP_SIZE,
                    height: MAP_SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sun_shadow_compare"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        // First matrix projects origin-relative world vertices from the lighting pass.
        // The second projects the chunk transforms, which store absolute positions.
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sun_shadow_matrices"),
            size: 128,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let caster_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sun_shadow_caster_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(128),
                },
                count: None,
            }],
        });
        let caster_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sun_shadow_caster_bind_group"),
            layout: &caster_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sun_shadow_pipeline_layout"),
            bind_group_layouts: &[Some(&caster_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sun_shadow_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/sun_shadow.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sun_shadow_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(world_vertex_layout()), Some(instance_raw_layout())],
                compilation_options: Default::default(),
            },
            fragment: None,
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            view,
            sampler,
            uniforms,
            caster_bind_group,
            pipeline,
            cached: None,
        }
    }

    pub(super) fn world_bindings(&self) -> [wgpu::BindGroupEntry<'_>; 3] {
        [
            wgpu::BindGroupEntry {
                binding: 3,
                resource: self.uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&self.view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::Sampler(&self.sampler),
            },
        ]
    }

    pub(super) fn draw(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        camera: &CameraFrame,
        lighting: &SceneLightingUniforms,
        chunks: &ChunkMeshPool,
    ) {
        if lighting.counts_and_flags[1] & shading_flags::SUN_SHADOW == 0 {
            return;
        }
        let [x, y, z, _] = lighting.sun_dir_and_intensity;
        let light = Vec3::new(x, y, z);
        let [x, y, z, _] = lighting.player_position;
        let player = Vec3::new(x, y, z);
        let render_origin = camera.render_origin();
        let chunk_generation = chunks.generation();
        // Static casters only need a refresh when the geometry changes, the
        // player moves half a metre, or the sun moves about a tenth of a degree.
        // When the camera's floating origin moves, rebase the receiver matrix
        // against the existing texture.
        if let Some(cached) = &mut self.cached
            && cached.chunk_generation == chunk_generation
            && cached.player.distance_squared(player) < 0.5_f32.powi(2)
            && cached.light.distance_squared(light) < 0.00175_f32.powi(2)
        {
            if cached.render_origin != render_origin {
                let relative_view_proj = cached.view_proj * Mat4::from_translation(render_origin);
                ctx.queue.write_buffer(
                    &self.uniforms,
                    0,
                    bytemuck::bytes_of(&relative_view_proj.to_cols_array()),
                );
                cached.render_origin = render_origin;
            }
            return;
        }
        let up = if light.dot(Vec3::Y).abs() > 0.98 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let light_view = Mat4::look_to_rh(Vec3::ZERO, -light, up);
        let center = light_view.transform_point3(player);
        let texel_size = 2.0 * HALF_WIDTH / MAP_SIZE as f32;
        let center_x = (center.x / texel_size).round() * texel_size;
        let center_y = (center.y / texel_size).round() * texel_size;
        let sun_view_proj = Mat4::orthographic_rh(
            center_x - HALF_WIDTH,
            center_x + HALF_WIDTH,
            center_y - HALF_WIDTH,
            center_y + HALF_WIDTH,
            -center.z - DEPTH_RANGE / 2.0,
            -center.z + DEPTH_RANGE / 2.0,
        ) * light_view;
        let relative_view_proj = sun_view_proj * Mat4::from_translation(render_origin);
        let matrices = [
            relative_view_proj.to_cols_array(),
            sun_view_proj.to_cols_array(),
        ];
        ctx.queue
            .write_buffer(&self.uniforms, 0, bytemuck::cast_slice(&matrices));

        self.cached = Some(CachedShadow {
            player,
            light,
            render_origin,
            chunk_generation,
            view_proj: sun_view_proj,
        });
        let frustum = Frustum::from_view_proj(sun_view_proj);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sun_shadow_pass"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.view,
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
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.caster_bind_group, &[]);
        for coord in chunks.sorted_coords() {
            let Some(slot) = chunks
                .get(coord)
                .filter(|slot| frustum.intersects_aabb(slot.aabb))
            else {
                continue;
            };
            let Some(mesh) = &slot.gpu_mesh else {
                continue;
            };
            let mut ranges = slot.visible_ranges(Some(&frustum)).peekable();
            if ranges.peek().is_none() {
                continue;
            }
            pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
            pass.set_vertex_buffer(1, slot.instance_buffer.slice(..));
            pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            for range in ranges {
                pass.draw_indexed(range, 0, 0..1);
            }
        }
    }
}
