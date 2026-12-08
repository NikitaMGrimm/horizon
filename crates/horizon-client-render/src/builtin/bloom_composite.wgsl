// The glow added to the frame: decoded and encoded around the addition on an SDR frame
// (`linear` false), added in linear light on HDR.
override intensity: f32 = 0.55;
override linear: bool = false;

fn post(input: PostInput) -> vec4<f32> {
    let scene = textureSampleLevel(scene_color, linear_sampler, input.uv, 0.0);
    let frame = select(horizon_decode(scene.rgb), scene.rgb, linear);
    let out = frame + input.color.rgb * intensity;
    return vec4<f32>(select(horizon_encode(out), out, linear), 1.0);
}
