//! Example Bonewrite WASM plugin (ABI `bonewrite-wasm/1`, ADR-0027): ASCII
//! PLY 1.0 importer and exporter for vertex positions, optional normals and
//! polygon faces.
//!
//! Build: `cargo build -p bw_example_wasm_ply --target wasm32-unknown-unknown --release`
//! and package `plugin.toml` + the `.wasm` renamed to `module.wasm`.
//!
//! PLY has no axis or unit convention; coordinates are taken as canonical
//! (Y-up, metres) times the `scale` option and that assumption is reported.
//! Polygons are fan-triangulated (reported). Unknown vertex properties and
//! elements are skipped and reported as dropped, never silently.

use bonewrite_wasm_guest::bw_ir::{IrMesh, IrNode, IrScene};
use bonewrite_wasm_guest::serde_json::Value;
use bonewrite_wasm_guest::{PluginError, Report, WasmExporter, WasmImporter, check_cancelled, host};

pub const PLUGIN_ID: &str = "com.bonewrite.example.wasm-ply";

pub struct Ply;

bonewrite_wasm_guest::export_plugin!(id: PLUGIN_ID, importer: Ply, exporter: Ply);

const IMPORT_SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"properties":{"scale":{"type":"number","default":1.0,"description":"Multiply coordinates (PLY has no unit)"}}}"#;

struct Element {
    name: String,
    count: usize,
    /// Scalar property names; `None` entry = a list property.
    props: Vec<Option<String>>,
}

fn bad(msg: impl Into<String>) -> PluginError {
    PluginError::format("PLY_MALFORMED", msg)
}

fn parse_header<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Result<Vec<Element>, PluginError> {
    if lines.next().map(str::trim) != Some("ply") {
        return Err(bad("missing 'ply' magic"));
    }
    let mut elements: Vec<Element> = Vec::new();
    for line in lines.by_ref() {
        let t: Vec<&str> = line.split_whitespace().collect();
        match t.as_slice() {
            ["format", "ascii", "1.0"] => {}
            ["format", other, ..] => return Err(PluginError::unsupported("PLY_BINARY_UNSUPPORTED", format!("PLY format '{other}' is not supported (ASCII only)"))),
            ["comment", ..] | ["obj_info", ..] | [] => {}
            ["element", name, count] => {
                let count = count.parse().map_err(|_| bad(format!("bad element count '{count}'")))?;
                elements.push(Element { name: name.to_string(), count, props: vec![] });
            }
            ["property", "list", _, _, _name] => elements.last_mut().ok_or_else(|| bad("property before element"))?.props.push(None),
            ["property", _ty, name] => elements.last_mut().ok_or_else(|| bad("property before element"))?.props.push(Some(name.to_string())),
            ["end_header"] => return Ok(elements),
            _ => return Err(bad(format!("unexpected header line '{line}'"))),
        }
    }
    Err(bad("missing end_header"))
}

impl WasmImporter for Ply {
    fn import_options_schema() -> &'static str {
        IMPORT_SCHEMA
    }
    fn can_read(head: &[u8], _ext: &str) -> bool {
        head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n")
    }
    fn probe(name: &str, head: &[u8]) -> u32 {
        match (Self::can_read(head, ""), name.to_ascii_lowercase().ends_with(".ply")) {
            (true, _) => 90,
            (false, true) => 10,
            _ => 0,
        }
    }

    fn import(input: &[u8], options: &Value, report: &mut Report) -> Result<IrScene, PluginError> {
        let scale = options.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
        if !(scale.is_finite() && scale > 0.0) {
            return Err(PluginError::new(bonewrite_wasm_guest::codes::RIG_ERR_INVALID, "PLY_SCALE_INVALID", format!("scale must be > 0, got {scale}")));
        }
        let text = std::str::from_utf8(input).map_err(|_| bad("ASCII PLY must be UTF-8 text"))?;
        let mut lines = text.lines();
        let elements = parse_header(&mut lines)?;
        let mut mesh = IrMesh { id: 0, name: "ply_mesh".into(), ..Default::default() };
        let (mut fanned, mut degenerate) = (0usize, 0usize);
        let mut data = lines.filter(|l| !l.trim().is_empty());
        for el in &elements {
            let col = |n: &str| el.props.iter().position(|p| p.as_deref() == Some(n));
            match el.name.as_str() {
                "vertex" => {
                    let (Some(x), Some(y), Some(z)) = (col("x"), col("y"), col("z")) else { return Err(bad("vertex element needs x, y and z")) };
                    let normal = match (col("nx"), col("ny"), col("nz")) {
                        (Some(a), Some(b), Some(c)) => Some([a, b, c]),
                        _ => None,
                    };
                    let used = 3 + if normal.is_some() { 3 } else { 0 };
                    if el.props.len() > used {
                        report.dropped("PLY_VERTEX_PROPERTIES_DROPPED", format!("{} vertex properties other than position/normal were skipped", el.props.len() - used));
                    }
                    for i in 0..el.count {
                        if i % 65536 == 0 {
                            check_cancelled()?;
                            host::progress(i as f32 / el.count.max(1) as f32 * 0.5, "reading vertices");
                        }
                        let line = data.next().ok_or_else(|| bad(format!("file ends at vertex {i} of {}", el.count)))?;
                        let v: Vec<f32> = line.split_whitespace().map(|t| t.parse::<f32>().map_err(|_| bad(format!("vertex {i}: '{t}' is not a number")))).collect::<Result<_, _>>()?;
                        let get = |c: usize| v.get(c).copied().ok_or_else(|| bad(format!("vertex {i} has {} values", v.len())));
                        mesh.positions.push([(get(x)? as f64 * scale) as f32, (get(y)? as f64 * scale) as f32, (get(z)? as f64 * scale) as f32]);
                        if let Some([a, b, c]) = normal {
                            mesh.normals.push([get(a)?, get(b)?, get(c)?]);
                        }
                    }
                }
                "face" => {
                    for i in 0..el.count {
                        let line = data.next().ok_or_else(|| bad(format!("file ends at face {i} of {}", el.count)))?;
                        let v: Vec<u32> = line.split_whitespace().map(|t| t.parse::<u32>().map_err(|_| bad(format!("face {i}: '{t}' is not an index")))).collect::<Result<_, _>>()?;
                        let n = *v.first().ok_or_else(|| bad(format!("face {i} is empty")))? as usize;
                        let idx = v.get(1..1 + n).ok_or_else(|| bad(format!("face {i} declares {n} indices but has {}", v.len() - 1)))?;
                        if n < 3 {
                            degenerate += 1;
                            continue;
                        }
                        fanned += usize::from(n > 3);
                        for k in 1..n - 1 {
                            mesh.indices.extend([idx[0], idx[k], idx[k + 1]]);
                        }
                    }
                }
                other => {
                    report.dropped("PLY_ELEMENT_DROPPED", format!("element '{other}' ({} records) is not supported and was skipped", el.count));
                    for _ in 0..el.count {
                        data.next().ok_or_else(|| bad(format!("file ends inside element '{other}'")))?;
                    }
                }
            }
        }
        if let Some(bad_i) = mesh.indices.iter().find(|&&i| i as usize >= mesh.positions.len()) {
            return Err(bad(format!("face index {bad_i} >= vertex count {}", mesh.positions.len())));
        }
        if fanned > 0 {
            report.converted("PLY_FACES_TRIANGULATED", format!("{fanned} polygons with more than 3 corners were fan-triangulated"));
        }
        if degenerate > 0 {
            report.dropped("PLY_DEGENERATE_FACES_DROPPED", format!("{degenerate} faces with fewer than 3 corners were skipped"));
        }
        report.read("PLY_AXIS_ASSUMED", "PLY has no axis/unit convention; read as Y-up metres");
        report.read("PLY_MESH", format!("{} vertices, {} triangles", mesh.positions.len(), mesh.indices.len() / 3));
        host::progress(1.0, "done");
        let mut scene = IrScene::default();
        let name = host::file_name();
        if let Some(stem) = name.rsplit_once('.').map(|(s, _)| s).filter(|s| !s.is_empty()) {
            mesh.name = stem.to_string();
        }
        scene.nodes.push(IrNode { id: 0, name: mesh.name.clone(), parent: None, local: Default::default(), mesh: Some(0), skeleton: None, tags: vec![], visible: true });
        scene.meshes.push(mesh);
        scene.source_metadata.format = Some("ply".into());
        Ok(scene)
    }
}

impl WasmExporter for Ply {
    fn validate(scene: &IrScene, report: &mut Report) -> Result<(), PluginError> {
        if scene.meshes.iter().all(|m| m.positions.is_empty()) {
            report.error("PLY_NO_MESH", "the scene has no mesh with vertices");
        }
        let n = |f: &dyn Fn(&IrMesh) -> bool| scene.meshes.iter().filter(|m| f(m)).count();
        let losses = [
            ("PLY_SKELETONS_DROPPED", scene.skeletons.len(), "skeleton(s)"),
            ("PLY_SKINS_DROPPED", n(&|m| m.skin.is_some()), "skin binding(s)"),
            ("PLY_UVS_DROPPED", n(&|m| !m.uvs.is_empty()), "mesh(es) with UVs"),
            ("PLY_COLORS_DROPPED", n(&|m| !m.colors.is_empty()), "mesh(es) with vertex colours"),
            ("PLY_MORPHS_DROPPED", n(&|m| !m.blend_shapes.is_empty()), "mesh(es) with blend shapes"),
            ("PLY_MATERIALS_DROPPED", scene.materials.len(), "material(s)"),
            ("PLY_NODE_TRANSFORMS_DROPPED", scene.nodes.iter().filter(|nd| nd.local != Default::default()).count(), "non-identity node transform(s) (vertices are written in mesh space)"),
            // PLY has no names; on import the mesh is named after the file.
            ("PLY_NAMES_DROPPED", n(&|m| !m.name.is_empty()) + scene.nodes.iter().filter(|nd| !nd.name.is_empty()).count(), "mesh/node name(s) (re-import names the mesh after the file)"),
        ];
        for (code, count, what) in losses {
            if count > 0 {
                report.dropped(code, format!("{count} {what}: not representable in PLY"));
            }
        }
        if scene.meshes.len() > 1 {
            report.approximated("PLY_MESHES_MERGED", format!("{} meshes are merged into one PLY vertex/face list", scene.meshes.len()));
        }
        Ok(())
    }

    fn export(scene: &IrScene, _options: &Value, report: &mut Report) -> Result<Vec<u8>, PluginError> {
        let normals = scene.meshes.iter().all(|m| m.normals.len() == m.positions.len()) && scene.meshes.iter().any(|m| !m.normals.is_empty());
        let verts: usize = scene.meshes.iter().map(|m| m.positions.len()).sum();
        let faces: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
        let mut s = format!("ply\nformat ascii 1.0\ncomment written by {PLUGIN_ID}\nelement vertex {verts}\nproperty float x\nproperty float y\nproperty float z\n");
        if normals {
            s.push_str("property float nx\nproperty float ny\nproperty float nz\n");
        }
        s.push_str(&format!("element face {faces}\nproperty list uchar int vertex_indices\nend_header\n"));
        for m in &scene.meshes {
            check_cancelled()?;
            for (i, p) in m.positions.iter().enumerate() {
                s.push_str(&format!("{} {} {}", p[0], p[1], p[2]));
                if normals {
                    let n = m.normals[i];
                    s.push_str(&format!(" {} {} {}", n[0], n[1], n[2]));
                }
                s.push('\n');
            }
        }
        let mut base = 0u32;
        for m in &scene.meshes {
            for t in m.indices.as_chunks::<3>().0 {
                s.push_str(&format!("3 {} {} {}\n", t[0] + base, t[1] + base, t[2] + base));
            }
            base += m.positions.len() as u32;
        }
        report.read("PLY_WRITTEN", format!("{verts} vertices, {faces} triangles"));
        Ok(s.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bonewrite_wasm_guest::serde_json::json;

    const QUAD: &str = "ply\nformat ascii 1.0\ncomment test\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nelement face 1\nproperty list uchar int vertex_indices\nelement edge 1\nproperty int vertex1\nproperty int vertex2\nend_header\n0 0 0 1\n1 0 0 1\n1 1 0 1\n0 1 0 1\n4 0 1 2 3\n0 1\n";

    #[test]
    fn imports_and_reports_losses() {
        let mut r = Report::default();
        let s = Ply::import(QUAD.as_bytes(), &json!({"scale": 2.0}), &mut r).unwrap();
        let m = &s.meshes[0];
        assert_eq!(m.positions[2], [2.0, 2.0, 0.0]);
        assert_eq!(m.indices, [0, 1, 2, 0, 2, 3]);
        let codes: Vec<&str> = r.entries.iter().map(|e| e.code.as_str()).collect();
        for c in ["PLY_VERTEX_PROPERTIES_DROPPED", "PLY_ELEMENT_DROPPED", "PLY_FACES_TRIANGULATED"] {
            assert!(codes.contains(&c), "{codes:?}");
        }
        assert!(bonewrite_wasm_guest::bw_ir::validate(&s).iter().all(|i| i.level != bonewrite_wasm_guest::bw_ir::IssueLevel::Error));
    }

    #[test]
    fn export_reimport_is_exact() {
        let mut r = Report::default();
        let mut s = Ply::import(QUAD.as_bytes(), &json!({}), &mut r).unwrap();
        s.meshes[0].positions[1] = [0.1, -1e-7, 123.456];
        s.meshes[0].normals = vec![[0.0, 0.0, 1.0]; 4];
        let bytes = Ply::export(&s, &json!({}), &mut r).unwrap();
        let back = Ply::import(&bytes, &json!({}), &mut Report::default()).unwrap();
        assert_eq!(back.meshes[0].positions, s.meshes[0].positions);
        assert_eq!(back.meshes[0].normals, s.meshes[0].normals);
        assert_eq!(back.meshes[0].indices, s.meshes[0].indices);
    }

    #[test]
    fn rejects_malformed_and_binary() {
        let opts = json!({});
        let e = |t: &str| Ply::import(t.as_bytes(), &opts, &mut Report::default()).unwrap_err();
        assert_eq!(e("nope").report_code, "PLY_MALFORMED");
        assert_eq!(e("ply\nformat binary_little_endian 1.0\nend_header\n").report_code, "PLY_BINARY_UNSUPPORTED");
        assert_eq!(e(&QUAD.replace("4 0 1 2 3", "3 0 1 9")).report_code, "PLY_MALFORMED");
        assert_eq!(e(&QUAD.replace("0 1\n", "")).report_code, "PLY_MALFORMED");
        assert!(Ply::import(QUAD.as_bytes(), &json!({"scale": 0.0}), &mut Report::default()).is_err());
        let mut r = Report::default();
        Ply::validate(&IrScene::default(), &mut r).unwrap();
        assert!(r.has_errors());
    }
}
