// A nine-tap tent one texel wide around each pixel; `radius` sets the falloff, from only
// the centre (0.5) to almost an even 3x3 average (4). The host runs this `levels` times,
// ping-ponging between the half and quarter targets.
override radius: f32 = 2.45;

fn tent(offset: vec2<f32>) -> f32 {
    let x = max(0.0, 1.0 - abs(offset.x) / radius);
    let y = max(0.0, 1.0 - abs(offset.y) / radius);
    return x * y;
}

fn post(input: PostInput) -> vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(previous));
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let offset = vec2<f32>(f32(x), f32(y));
            let w = tent(offset);
            sum += textureSampleLevel(previous, linear_sampler, input.uv + offset * texel, 0.0) * w;
            weight += w;
        }
    }
    return sum / weight;
}
