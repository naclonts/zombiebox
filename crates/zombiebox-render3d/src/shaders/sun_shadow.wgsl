struct ShadowMatrices {
    relative_view_proj: mat4x4<f32>,
    absolute_view_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> shadow: ShadowMatrices;

@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(4) model_col0: vec4<f32>,
    @location(5) model_col1: vec4<f32>,
    @location(6) model_col2: vec4<f32>,
    @location(7) model_col3: vec4<f32>,
) -> @builtin(position) vec4<f32> {
    let model = mat4x4<f32>(model_col0, model_col1, model_col2, model_col3);
    return shadow.absolute_view_proj * (model * vec4<f32>(position, 1.0));
}
