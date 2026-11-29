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
};

@group(0) @binding(0) var<uniform> camera: CameraUniforms;
@group(0) @binding(1) var<uniform> lighting: SceneLighting;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) ndc: vec2<f32>,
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
    out.ndc = positions[index];
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let near_h = camera.inv_view_proj * vec4<f32>(in.ndc, 0.0, 1.0);
    let far_h = camera.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let near_p = near_h.xyz / near_h.w;
    let far_p = far_h.xyz / far_h.w;
    let ray = normalize(far_p - near_p);
    let sun = normalize(lighting.sun_dir_and_intensity.xyz);

    let height = clamp(ray.y, 0.0, 1.0);
    let horizon = vec3<f32>(0.72, 0.82, 0.91);
    let zenith = vec3<f32>(0.19, 0.43, 0.77);
    var sky = mix(horizon, zenith, pow(height, 0.62));

    let sun_dot = dot(ray, sun);
    let disk = smoothstep(cos(0.013), cos(0.007), sun_dot);
    let halo = exp(-max(0.0, 1.0 - sun_dot) * 900.0) * 0.22;
    sky = mix(sky, vec3<f32>(1.0, 0.91, 0.68), clamp(disk + halo, 0.0, 1.0));
    return vec4<f32>(sky, 1.0);
}
