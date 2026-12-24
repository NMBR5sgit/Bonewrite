// Bonewrite viewport: lit triangle meshes and coloured line overlays.
// Colours are linear; the target is an sRGB texture.

struct Globals {
    view_proj: mat4x4<f32>,
    // xyz: direction the light travels (world), w unused.
    light_dir: vec4<f32>,
};
@group(0) @binding(0) var<uniform> g: Globals;

struct Object {
    model: mat4x4<f32>,
    // Linear RGBA; multiplies the material (white for material draws).
    color: vec4<f32>,
    // rgb: highlight colour, a: how far the base colour moves towards it.
    highlight: vec4<f32>,
    // x: textures enabled (1) or not (0).
    params: vec4<f32>,
};
@group(1) @binding(0) var<uniform> o: Object;

// Rows of the 2x3 UV matrices are stored as vec4 (a, b, translation, 0).
struct Material {
    factor: vec4<f32>,
    // rgb: emissive factor.
    emissive: vec4<f32>,
    base_row0: vec4<f32>,
    base_row1: vec4<f32>,
    emissive_row0: vec4<f32>,
    emissive_row1: vec4<f32>,
    // x: alpha mode (0 opaque, 1 mask, 2 blend), y: alpha cutoff,
    // z: base colour UV set, w: emissive UV set (0 or 1).
    params: vec4<f32>,
    // x: base colour texture bound, y: emissive texture bound.
    flags: vec4<f32>,
};
@group(2) @binding(0) var<uniform> m: Material;
@group(2) @binding(1) var base_tex: texture_2d<f32>;
@group(2) @binding(2) var base_sampler: sampler;
@group(2) @binding(3) var emissive_tex: texture_2d<f32>;
@group(2) @binding(4) var emissive_sampler: sampler;

struct MeshOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
};

@vertex
fn vs_mesh(
    @location(0) p: vec3<f32>,
    @location(1) n: vec3<f32>,
    @location(2) c: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
) -> MeshOut {
    var out: MeshOut;
    let w = o.model * vec4<f32>(p, 1.0);
    out.clip = g.view_proj * w;
    out.world = w.xyz;
    out.normal = (o.model * vec4<f32>(n, 0.0)).xyz;
    out.color = c;
    out.uv0 = uv0;
    out.uv1 = uv1;
    return out;
}

fn pick_uv(i: MeshOut, uv_set: f32) -> vec2<f32> {
    return select(i.uv0, i.uv1, uv_set > 0.5);
}

fn transform_uv(row0: vec4<f32>, row1: vec4<f32>, uv: vec2<f32>) -> vec2<f32> {
    let p = vec3<f32>(uv, 1.0);
    return vec2<f32>(dot(row0.xyz, p), dot(row1.xyz, p));
}

@fragment
fn fs_mesh(i: MeshOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    // Texture sampling stays in uniform control flow; the flags only choose
    // whether the sample is used. The textures are sRGB, so the samples are
    // already linear.
    let base_sample = textureSample(base_tex, base_sampler, transform_uv(m.base_row0, m.base_row1, pick_uv(i, m.params.z)));
    let emissive_sample = textureSample(emissive_tex, emissive_sampler, transform_uv(m.emissive_row0, m.emissive_row1, pick_uv(i, m.params.w)));
    let textured = o.params.x > 0.5;
    let tex_base = select(vec4<f32>(1.0), base_sample, textured && m.flags.x > 0.5);
    let tex_emissive = select(vec3<f32>(1.0), emissive_sample.rgb, textured && m.flags.y > 0.5);

    // Derivatives first (uniform control flow): flat normal for meshes
    // without normals (zero vectors).
    let flat_n = cross(dpdx(i.world), dpdy(i.world));
    let to_light = -normalize(g.light_dir.xyz);
    var l: f32;
    if (dot(i.normal, i.normal) < 1e-12) {
        // Orientation of a derivative normal is arbitrary: light both sides.
        l = abs(dot(flat_n * inverseSqrt(max(dot(flat_n, flat_n), 1e-30)), to_light));
    } else {
        var n = normalize(i.normal);
        if (!front) {
            n = -n;
        }
        l = max(dot(n, to_light), 0.0);
    }
    let ambient = 0.3;
    var base = o.color * i.color * m.factor * tex_base;
    base = vec4<f32>(mix(base.rgb, o.highlight.rgb, o.highlight.a), base.a);
    let mode = m.params.x;
    // Mask: discard below the cutoff. Opaque and Mask write alpha 1.
    if (mode > 0.5 && mode < 1.5 && base.a < m.params.y) {
        discard;
    }
    var alpha = base.a;
    if (mode < 1.5) {
        alpha = 1.0;
    }
    let emissive = m.emissive.rgb * tex_emissive;
    return vec4<f32>(base.rgb * (ambient + (1.0 - ambient) * l) + emissive, alpha);
}

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_line(@location(0) p: vec3<f32>, @location(1) c: vec4<f32>) -> LineOut {
    var out: LineOut;
    out.clip = g.view_proj * vec4<f32>(p, 1.0);
    out.color = c;
    return out;
}

@fragment
fn fs_line(i: LineOut) -> @location(0) vec4<f32> {
    return i.color;
}
