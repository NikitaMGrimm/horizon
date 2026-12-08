// The frame copied for the composite to read while it writes the frame, then the shafts
// added to it, decoded and encoded around the addition in vanilla's gamma space.

struct Params {
    // Unused, unused, unused, the strength of the shafts.
    light_cap: vec4<f32>,
    // Unused.
    counts: vec4<u32>,
}
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var scene_color: texture_2d<f32>;
@group(0) @binding(2) var frame_sampler: sampler;
@group(0) @binding(3) var shafts: texture_2d<f32>;

struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
}
@vertex fn vs_post(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Out;
    out.clip = vec4(p * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2(p.x, 1.0 - p.y);
    return out;
}

@fragment fn fs_copy(in: Out) -> @location(0) vec4<f32> {
    return textureSampleLevel(scene_color, frame_sampler, in.uv, 0.0);
}

@fragment fn fs_composite(in: Out) -> @location(0) vec4<f32> {
    let frame = textureSampleLevel(scene_color, frame_sampler, in.uv, 0.0);
    let light = textureSampleLevel(shafts, frame_sampler, in.uv, 0.0).rgb;
    let scene = pow(max(frame.rgb, vec3(0.0)), vec3(2.2));
    let lit = scene + light * params.light_cap.w;
    let rgb = pow(max(lit, vec3(0.0)), vec3(1.0 / 2.2));
    return vec4(rgb, frame.a);
}
