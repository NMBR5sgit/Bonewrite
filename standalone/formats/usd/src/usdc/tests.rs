//! Crate layers against the USDA text pxr saved from the same stage.

use super::*;
use crate::usda::{self, Layer, Meta, Prim, Prop, Value};

fn fixture(name: &str) -> Vec<u8> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/usdc").join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Text and Crate spell some values differently; fold those away.
fn norm(v: &Value) -> Value {
    match v {
        Value::Ident(s) if s == "true" => Value::Num(1.0, false),
        Value::Ident(s) if s == "false" => Value::Num(0.0, false),
        Value::Num(x, _) => Value::Num(*x, false),
        Value::List(xs) if xs.len() == 1 => norm(&xs[0]),
        Value::List(xs) => Value::List(xs.iter().map(norm).collect()),
        Value::Tuple(xs) => Value::Tuple(xs.iter().map(norm).collect()),
        Value::Dict(es) => {
            let mut es: Vec<_> = es.iter().map(|e| usda::DictEntry { ty: e.ty.clone(), key: e.key.clone(), value: norm(&e.value) }).collect();
            es.sort_by(|a, b| a.key.cmp(&b.key));
            Value::Dict(es)
        }
        v => v.clone(),
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x, _), Value::Num(y, _)) => x == y || (x.is_nan() && y.is_nan()) || (x - y).abs() <= 1e-6 * x.abs().max(y.abs()).max(1e-30),
        (Value::List(x), Value::List(y)) | (Value::Tuple(x), Value::Tuple(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b)),
        (Value::Dict(x), Value::Dict(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| a.key == b.key && a.ty == b.ty && same(&a.value, &b.value)),
        (a, b) => a == b,
    }
}

fn metas(m: &[Meta]) -> Vec<(String, String, Value)> {
    let mut v: Vec<_> = m.iter().map(|m| (m.key.clone(), m.op.clone(), norm(&m.value))).collect();
    v.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    v
}

fn diff_meta(at: &str, a: &[Meta], b: &[Meta], out: &mut Vec<String>) {
    let (a, b) = (metas(a), metas(b));
    if a.len() != b.len() || !a.iter().zip(&b).all(|(x, y)| x.0 == y.0 && x.1 == y.1 && same(&x.2, &y.2)) {
        out.push(format!("{at} meta:\n  crate {a:?}\n  text  {b:?}"));
    }
}

fn opt(v: &Option<Value>) -> Option<Value> {
    v.as_ref().map(norm)
}

fn diff_prop(at: &str, a: &Prop, b: &Prop, out: &mut Vec<String>) {
    let head = |p: &Prop| (p.is_rel, p.ty.clone(), p.array, p.uniform, p.custom);
    if head(a) != head(b) {
        out.push(format!("{at}: header {:?} vs {:?}", head(a), head(b)));
    }
    for (what, x, y) in [("default", &a.default, &b.default), ("connect", &a.connect, &b.connect), ("targets", &a.targets, &b.targets)] {
        let (x, y) = (opt(x), opt(y));
        let ok = match (&x, &y) {
            (Some(x), Some(y)) => same(x, y),
            (None, None) => true,
            _ => false,
        };
        if !ok {
            out.push(format!("{at} {what}: {x:?} vs {y:?}"));
        }
    }
    let s = |p: &Prop| p.samples.as_ref().map(|s| s.iter().map(|(t, v)| (*t, norm(v))).collect::<Vec<_>>());
    match (s(a), s(b)) {
        (Some(x), Some(y)) if x.len() == y.len() && x.iter().zip(&y).all(|(a, b)| a.0 == b.0 && same(&a.1, &b.1)) => {}
        (None, None) => {}
        (x, y) => out.push(format!("{at} samples: {x:?} vs {y:?}")),
    }
    diff_meta(at, &a.meta, &b.meta, out);
}

fn diff_prim(at: &str, a: &Prim, b: &Prim, out: &mut Vec<String>) {
    if (a.spec, &a.ty, &a.name) != (b.spec, &b.ty, &b.name) {
        out.push(format!("{at}: {:?} {} {} vs {:?} {} {}", a.spec, a.ty, a.name, b.spec, b.ty, b.name));
    }
    diff_meta(at, &a.meta, &b.meta, out);
    let names = |p: &Prim| {
        let mut v: Vec<_> = p.props.iter().map(|p| p.name.clone()).collect();
        v.sort();
        v
    };
    if names(a) != names(b) {
        out.push(format!("{at}: props {:?} vs {:?}", names(a), names(b)));
    }
    for pa in &a.props {
        if let Some(pb) = b.prop(&pa.name) {
            diff_prop(&format!("{at}.{}", pa.name), pa, pb, out);
        }
    }
    let kids = |p: &Prim| p.children.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    if kids(a) != kids(b) {
        out.push(format!("{at}: children {:?} vs {:?}", kids(a), kids(b)));
    }
    for (ca, cb) in a.children.iter().zip(&b.children) {
        diff_prim(&format!("{at}/{}", ca.name), ca, cb, out);
    }
    // pxr's text writer sorts variants by name; Crate keeps authored order.
    let sets = |p: &Prim| {
        p.variant_sets
            .iter()
            .map(|s| {
                let mut v: Vec<_> = s.variants.iter().map(|v| v.0.clone()).collect();
                v.sort();
                (s.name.clone(), v)
            })
            .collect::<Vec<_>>()
    };
    if sets(a) != sets(b) {
        out.push(format!("{at}: variant sets {:?} vs {:?}", sets(a), sets(b)));
    }
    for (sa, sb) in a.variant_sets.iter().zip(&b.variant_sets) {
        for (na, va) in &sa.variants {
            if let Some((_, vb)) = sb.variants.iter().find(|v| &v.0 == na) {
                diff_prim(&format!("{at}{{{}={na}}}", sa.name), va, vb, out);
            }
        }
    }
}

/// Every difference between two layers (empty when equal).
pub(crate) fn diff_layers(a: &Layer, b: &Layer) -> Vec<String> {
    let mut out = Vec::new();
    diff_meta("/", &a.meta, &b.meta, &mut out);
    let names = |l: &Layer| l.prims.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    if names(a) != names(b) {
        out.push(format!("roots {:?} vs {:?}", names(a), names(b)));
    }
    for (pa, pb) in a.prims.iter().zip(&b.prims) {
        diff_prim(&format!("/{}", pa.name), pa, pb, &mut out);
    }
    out
}

fn check(stem: &str) -> Parsed {
    let parsed = parse(&fixture(&format!("{stem}.usdc"))).unwrap_or_else(|e| panic!("{stem}: {e}"));
    let text = usda::parse(&fixture(&format!("{stem}.usda"))).unwrap();
    let d = diff_layers(&parsed.layer, &text);
    assert!(d.is_empty(), "{stem}: {} differences:\n{}", d.len(), d.join("\n"));
    parsed
}

#[test]
fn every_supported_version_reads_like_its_usda() {
    for v in ["0.4.0", "0.5.0", "0.6.0", "0.7.0", "0.8.0", "0.9.0", "0.10.0", "0.11.0", "0.12.0", "0.13.0", "default"] {
        let p = check(&format!("values_{v}"));
        assert!(p.notes.is_empty(), "{v}: {:?}", p.notes);
    }
}

#[test]
fn scene_fixtures_read_like_their_usda() {
    for stem in ["skinned_anim", "hierarchy"] {
        let p = check(stem);
        assert_eq!(p.version, (0, 8, 0));
        assert!(p.notes.is_empty(), "{stem}: {:?}", p.notes);
    }
}

/// The writer's output reads back as the layer it encoded, for every value
/// kind the coverage fixtures hold, and is deterministic.
#[test]
fn written_layers_read_back_identically() {
    for stem in ["values_default", "values_0.8.0", "skinned_anim", "hierarchy"] {
        let text = usda::parse(&fixture(&format!("{stem}.usda"))).unwrap();
        let (bytes, notes) = write(&text).unwrap();
        assert!(notes.is_empty(), "{stem}: {notes:?}");
        let back = parse(&bytes).unwrap_or_else(|e| panic!("{stem}: {e}"));
        assert!(back.notes.is_empty(), "{stem}: {:?}", back.notes);
        let d = diff_layers(&back.layer, &text);
        assert!(d.is_empty(), "{stem}: {} differences:\n{}", d.len(), d.join("\n"));
        assert_eq!(write(&text).unwrap().0, bytes, "{stem}: deterministic");
        // BW_USDC_DUMP=<dir> keeps the output for the pxr check (ADR-0075).
        if let Ok(dir) = std::env::var("BW_USDC_DUMP") {
            std::fs::write(std::path::Path::new(&dir).join(format!("{stem}.usdc")), &bytes).unwrap();
            std::fs::write(std::path::Path::new(&dir).join(format!("{stem}.usda")), fixture(&format!("{stem}.usda"))).unwrap();
        }
        // Crate → layer → Crate is a fixed point after the first pass.
        let again = write(&back.layer).unwrap().0;
        assert_eq!(parse(&again).unwrap().layer, back.layer, "{stem}");
    }
    let text = usda::parse(&fixture("values_default.usda")).unwrap();
    let b = write(&text).unwrap().0;
    assert_eq!(&b[..11], b"PXR-USDC\x00\x09\x00", "timecode values raise the version to 0.9.0");
    let text = usda::parse(&fixture("skinned_anim.usda")).unwrap();
    assert_eq!(&write(&text).unwrap().0[8..11], &[0, 8, 0]);
}

/// Truncated and byte-flipped files fail with an error (or still parse),
/// never panic, hang or allocate without bound. Deterministic (fixed LCG).
#[test]
fn corrupt_and_truncated_files_never_panic() {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    let mut errors = 0usize;
    for name in ["values_default.usdc", "values_0.4.0.usdc", "skinned_anim.usdc"] {
        let good = fixture(name);
        for len in (0..good.len()).step_by(13) {
            errors += usize::from(parse(&good[..len]).is_err());
        }
        // BW_USDC_FUZZ raises the mutation count for longer local runs.
        let rounds = std::env::var("BW_USDC_FUZZ").ok().and_then(|v| v.parse().ok()).unwrap_or(1500usize);
        for _ in 0..rounds {
            let mut b = good.clone();
            for _ in 0..1 + rnd() % 4 {
                let at = rnd() % b.len();
                b[at] = match rnd() % 4 {
                    0 => 0xFF,
                    1 => 0,
                    2 => b[at] ^ (1 << (rnd() % 8)),
                    _ => rnd() as u8,
                };
            }
            if let Err(e) = parse(&b) {
                assert!(!e.message.is_empty());
                errors += 1;
            }
        }
    }
    assert!(errors > 1000, "corruption is detected ({errors} errors)");
}

#[test]
fn old_versions_are_reported_not_guessed() {
    let e = parse(&fixture("values_0.3.0.usdc")).err().unwrap();
    assert!(e.unsupported && e.message.contains("0.3.0") && e.message.contains("not supported"), "{e}");
    let mut b = fixture("values_default.usdc");
    b[9] = 14;
    let e = parse(&b).err().unwrap();
    assert!(e.unsupported && e.message.contains("0.14.0"), "{e}");
}
