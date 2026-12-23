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
    color: vec4<f32>,
};
@group(1) @binding(0) var<uniform> o: Object;

struct MeshOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
};

@vertex
fn vs_mesh(@location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) c: vec4<f32>) -> MeshOut {
    var out: MeshOut;
    let w = o.model * vec4<f32>(p, 1.0);
    out.clip = g.view_proj * w;
    out.world = w.xyz;
    out.normal = (o.model * vec4<f32>(n, 0.0)).xyz;
    out.color = c;
    return out;
}

@fragment
fn fs_mesh(i: MeshOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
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
    let base = o.color * i.color;
    return vec4<f32>(base.rgb * (ambient + (1.0 - ambient) * l), base.a);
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
