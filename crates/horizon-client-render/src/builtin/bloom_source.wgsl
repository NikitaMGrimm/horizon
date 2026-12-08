// The frame's bright parts, into the half-resolution target: decoded to linear light on an
// SDR frame (`linear` false), as they are on HDR.
override threshold: f32 = 0.05;
override linear: bool = false;

fn post(input: PostInput) -> vec4<f32> {
    let color = select(horizon_decode(input.color.rgb), input.color.rgb, linear);
    let bright = max(color - vec3<f32>(threshold), vec3<f32>(0.0));
    return vec4<f32>(bright, 1.0);
}
