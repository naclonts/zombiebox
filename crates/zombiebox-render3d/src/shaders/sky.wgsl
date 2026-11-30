struct CameraUniforms {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,
    forward_dir: vec4<f32>,
    right_dir: vec4<f32>,
    up_dir: vec4<f32>,
    viewport_and_internal: vec4<f32>,
};

struct SceneLighting {
    sky_ambient: vec4<f32>,
    ground_ambient: vec4<f32>,
    sun_dir_and_intensity: vec4<f32>,
    sun_color: vec4<f32>,
    shroud_and_dim: vec4<f32>,
    fog_color_and_density: vec4<f32>,
    counts_and_flags: vec4<u32>,
};

@group(0) @binding(0) var<uniform> camera: CameraUniforms;
@group(0) @binding(1) var<uniform> lighting: SceneLighting;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) near_h: vec4<f32>,
    @location(1) far_h: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    var out: VertexOutput;
    out.position = vec4<f32>(positions[index], 1.0, 1.0);
    out.near_h = camera.inv_view_proj * vec4<f32>(positions[index], 0.0, 1.0);
    out.far_h = camera.inv_view_proj * vec4<f32>(positions[index], 1.0, 1.0);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let near_p = in.near_h.xyz / in.near_h.w;
    let far_p = in.far_h.xyz / in.far_h.w;
    let ray = normalize(far_p - near_p);
    let sun = normalize(lighting.sun_dir_and_intensity.xyz);

    let height = clamp(ray.y, 0.0, 1.0);
    let cloud = f32(lighting.counts_and_flags.w & 255u) / 255.0;
    let daylight = f32((lighting.counts_and_flags.w >> 8u) & 255u) / 255.0;
    let horizon = lighting.fog_color_and_density.xyz;
    let zenith = mix(vec3<f32>(0.035, 0.055, 0.10), vec3<f32>(0.19, 0.43, 0.77), daylight);
    var sky = mix(horizon, zenith, pow(height, 0.62));
    if cloud > 0.0 {
        let pattern = 0.5 + 0.22 * sin(ray.x * 8.0 + sin(ray.z * 6.0) * 1.7) + 0.16 * sin(ray.z * 12.0 + ray.y * 7.0 + sin(ray.x * 9.0)) + 0.08 * sin(ray.x * 23.0 + ray.z * 19.0);
        let mask = smoothstep(0.43, 0.72, pattern) * cloud;
        let overcast = mix(vec3<f32>(0.10, 0.12, 0.16), vec3<f32>(0.68, 0.71, 0.73), daylight);
        sky = mix(sky, overcast, clamp(cloud * 0.55 + mask * 0.45, 0.0, 1.0));
    }
    let sun_dot = dot(ray, sun);
    let disk = smoothstep(cos(0.013), cos(0.007), sun_dot);
    let halo = exp(-max(0.0, 1.0 - sun_dot) * 900.0) * 0.22;
    sky = mix(sky, vec3<f32>(1.0, 0.91, 0.68), clamp((disk + halo) * lighting.sun_dir_and_intensity.w * (1.0-cloud), 0.0, 1.0));
    return vec4<f32>(sky, 1.0);
}
