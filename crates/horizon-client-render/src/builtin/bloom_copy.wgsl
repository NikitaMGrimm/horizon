// The frame as it is, into a float target the composite can add the glow to: the frame
// itself is also the composite's render target, and a texture cannot be read and written by
// one pass.
fn post(input: PostInput) -> vec4<f32> {
    return input.color;
}
