// The first pass reads the actual composited scene. Later passes sample
// only the local intermediate texture. Rect is in source pixels.
struct Params {
    rect: vec4f,
    // filter (copy, Gaussian, down, up), dx, dy, center weight
    filter_data: vec4f,
    taps: array<vec4f, 8>,
}
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var linear_clamp: sampler;
@group(0) @binding(2) var<uniform> u: Params;

struct Vertex {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}
@vertex fn vs(@builtin(vertex_index) i: u32) -> Vertex {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Vertex(vec4f(uv * vec2f(2,-2) + vec2f(-1,1), 0, 1), uv);
}
fn read_pixel(p: vec2f) -> vec4f {
    return textureSampleLevel(src, linear_clamp, p, 0.);
}
@fragment fn fs(v: Vertex) -> @location(0) vec4f {
    let inv = 1. / vec2f(textureDimensions(src));
    let p = (u.rect.xy + v.uv * u.rect.zw) * inv;
    let d = u.filter_data.yz * inv;
    let x = vec2f(d.x, 0);
    let y = vec2f(0, d.y);
    let mode = u.filter_data.x;
    if mode == 0. { return read_pixel(p); }
    if mode == 1. {
        var sum = read_pixel(p) * u.filter_data.w;
        for (var i = 0; i < 8; i++) {
            let tap = u.taps[i];
            sum += (read_pixel(p + d * tap.x) + read_pixel(p - d * tap.x)) * tap.y;
        }
        return sum;
    }
    let corners = read_pixel(p+x+y) + read_pixel(p+x-y) + read_pixel(p-x+y) + read_pixel(p-x-y);
    if mode == 2. { return (4. * read_pixel(p) + corners) / 8.; }
    let cross_sum = read_pixel(p+2.*x) + read_pixel(p-2.*x) + read_pixel(p+2.*y) + read_pixel(p-2.*y);
    return (2. * corners + cross_sum) / 12.;
}
