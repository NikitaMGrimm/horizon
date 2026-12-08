// Radial god rays: how much of the sky is visible along each pixel's way to the sun or
// moon, weighted towards the light. One sample per step through the depth buffer.
struct Params {
    // The light's position (UV, y down), the reversed-Z depth of the furthest shaft,
    // and the strength the composite adds with.
    light_cap: vec4<f32>,
    // March samples, unused, unused, unused.
    counts: vec4<u32>,
}
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var scene_depth: texture_depth_2d;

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

fn depth_at(dims: vec2<i32>, uv: vec2<f32>) -> f32 {
    // A depth texture cannot be filtered or sampled at a level: load the nearest texel.
    let p = clamp(vec2<i32>(uv * vec2<f32>(dims)), vec2<i32>(0), dims - 1);
    return textureLoad(scene_depth, p, 0);
}

@fragment fn fs_shafts(in: Out) -> @location(0) vec4<f32> {
    let light = params.light_cap.xy;
    let dims = vec2<i32>(textureDimensions(scene_depth));
    let scene = depth_at(dims, in.uv);
    let samples = max(params.counts.x, 1u);
    var shafts = 0.0;
    for (var i = 0u; i < samples; i = i + 1u) {
        let t = (f32(i) + 0.5) / f32(samples);
        let at = mix(in.uv, light, t);
        let depth = depth_at(dims, at);
        // A tight falloff around the light: a wide one lifts the whole screen to white.
        let d = distance(at, light);
        let weight = exp(-d * d * 24.0) * 0.5;
        // Geometry within the cap and nearer than the pixel blocks the shaft; reversed-Z,
        // so a nearer surface has the larger depth.
        let blocked = depth > scene && depth >= params.light_cap.z;
        shafts += select(weight, 0.0, blocked);
    }
    return vec4(vec3(shafts / f32(samples)), 1.0);
}
