// Downsample chain for the backdrop (tent filter), and the final present copy.

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;

struct VOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    let c = vec2f(f32((vi << 1u) & 2u), f32(vi & 2u));
    var o: VOut;
    o.pos = vec4f(c * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2f(c.x, 1.0 - c.y);
    return o;
}

@fragment
fn fs(in: VOut) -> @location(0) vec4f {
    let px = 1.0 / vec2f(textureDimensions(src));
    var c = textureSampleLevel(src, s, in.uv, 0.0) * 4.0;
    c += textureSampleLevel(src, s, in.uv + px * vec2f(-1.0, -1.0), 0.0);
    c += textureSampleLevel(src, s, in.uv + px * vec2f(1.0, -1.0), 0.0);
    c += textureSampleLevel(src, s, in.uv + px * vec2f(-1.0, 1.0), 0.0);
    c += textureSampleLevel(src, s, in.uv + px * vec2f(1.0, 1.0), 0.0);
    return c / 8.0;
}

// Copy to the swapchain with a dither from 10 to 8 bits, preserving premultiplied alpha.
@fragment
fn present(in: VOut) -> @location(0) vec4f {
    let p = in.pos.xy;
    let s_px = textureLoad(src, vec2i(p), 0);
    let a = clamp(s_px.a, 0.0, 1.0);
    let n = fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715)))) - 0.5;
    let rgb = clamp(s_px.rgb + (n / 255.0) * a, vec3f(0.0), vec3f(a));
    return vec4f(rgb, a);
}

@group(1) @binding(0) var bg_tex: texture_2d<f32>;

struct CompGlobals {
    size: vec2f,
    tex_size: vec2f,
    light: vec2f,
    time: f32,
    ppp: f32,
    quality: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
    refraction_uv: vec4f,
};
@group(2) @binding(0) var<uniform> comp_g: CompGlobals;

// Composite premultiplied scene pixels over an external desktop/refraction backdrop
// so transparent glass elements refract what sits behind the window.
@fragment
fn composite_backdrop(in: VOut) -> @location(0) vec4f {
    let sc = textureLoad(src, vec2i(in.pos.xy), 0);
    let win_uv = clamp(in.pos.xy / max(comp_g.size, vec2f(1.0)), vec2f(0.0), vec2f(1.0));
    let bg_uv = clamp(comp_g.refraction_uv.xy + win_uv * comp_g.refraction_uv.zw, vec2f(0.0), vec2f(1.0));
    let bg = textureSampleLevel(bg_tex, s, bg_uv, 0.0);
    let rgb = sc.rgb + bg.rgb * (1.0 - clamp(sc.a, 0.0, 1.0));
    return vec4f(rgb, 1.0);
}
