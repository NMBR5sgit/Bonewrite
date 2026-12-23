//! Slicer vendor configs that carry object names the model part lacks:
//! PrusaSlicer `Metadata/Slic3r_PE_model.config` and Bambu Studio /
//! OrcaSlicer `Metadata/model_settings.config`. Both are
//! `<config><object id="N"><metadata key="name" value="…"/>…`, where `N` is
//! the root model part's object id. Only names are used; the rest is
//! counted so it can be reported as dropped.

use crate::archive::{Fail, fail};
use crate::limits::MAX_XML_DEPTH;
use crate::xml;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{BTreeMap, BTreeSet};

/// Vendor config parts tried, in order, with the slicer they come from.
pub(crate) const CONFIGS: [(&str, &str); 2] = [("Metadata/Slic3r_PE_model.config", "PrusaSlicer"), ("Metadata/model_settings.config", "Bambu Studio / OrcaSlicer")];

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct VendorConfig {
    /// Object id → name.
    pub names: BTreeMap<u32, String>,
    /// Volumes / parts (triangle ranges of an object) described.
    pub volumes: usize,
    /// Volume types other than a printable model part (modifiers, negative
    /// volumes, support blockers/enforcers): their triangles are imported
    /// as ordinary geometry.
    pub special_volumes: BTreeSet<String>,
    /// Other settings entries (per-object / per-volume / plate settings).
    pub settings: usize,
}

fn attr(e: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.as_ref() == key).and_then(|a| xml::text(&a).ok())
}

fn special(kind: &str) -> bool {
    !matches!(kind, "" | "ModelPart" | "normal_part")
}

pub(crate) fn parse(bytes: &[u8], part: &str) -> Result<VendorConfig, Fail> {
    let mut c = VendorConfig::default();
    let mut r = Reader::from_reader(bytes);
    r.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    // Element stack of local names; the current object id when inside one.
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut object: Option<u32> = None;
    loop {
        buf.clear();
        let ev = r.read_event_into(&mut buf).map_err(|e| fail("3MF_VENDOR_CONFIG", format!("{part}: malformed XML at byte {}: {e}", r.error_position())))?;
        let (e, empty) = match ev {
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(_) => {
                if stack.pop().is_some_and(|n| n == b"object") {
                    object = None;
                }
                continue;
            }
            Event::DocType(_) => return Err(fail("3MF_VENDOR_CONFIG", format!("{part}: DOCTYPE declarations are not accepted"))),
            Event::Eof => break,
            _ => continue,
        };
        if stack.len() >= MAX_XML_DEPTH {
            return Err(fail("3MF_VENDOR_CONFIG", format!("{part}: elements nest deeper than {MAX_XML_DEPTH} levels")));
        }
        let name = e.local_name().as_ref().to_vec();
        let parent = stack.last().map(Vec::as_slice);
        match (parent, name.as_slice()) {
            (Some(b"config"), b"object") => object = attr(&e, b"id").and_then(|v| xml::index(v.as_bytes())),
            (Some(b"object"), b"metadata") => {
                let key = attr(&e, b"key").unwrap_or_default();
                match (object, key.as_str()) {
                    (Some(id), "name") => {
                        let v = attr(&e, b"value").unwrap_or_default();
                        if !v.is_empty() {
                            c.names.entry(id).or_insert(v);
                        }
                    }
                    _ => c.settings += 1,
                }
            }
            (Some(b"object"), b"volume" | b"part") => {
                c.volumes += 1;
                if let Some(s) = attr(&e, b"subtype").filter(|s| special(s)) {
                    c.special_volumes.insert(s);
                }
            }
            (Some(b"volume" | b"part"), b"metadata") => {
                if attr(&e, b"key").as_deref() == Some("volume_type")
                    && let Some(v) = attr(&e, b"value").filter(|v| special(v))
                {
                    c.special_volumes.insert(v);
                }
                c.settings += 1;
            }
            (None, b"config") => {}
            _ => c.settings += 1,
        }
        if !empty {
            stack.push(name);
        }
    }
    Ok(c)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn prusa_and_bambu_names() {
        let prusa = br#"<?xml version="1.0" encoding="UTF-8"?>
<config>
 <object id="1" instances_count="2">
  <metadata type="object" key="name" value="elbow &amp; peg.stl"/>
  <metadata type="object" key="extruder" value="1"/>
  <volume firstid="0" lastid="11">
   <metadata type="volume" key="name" value="elbow"/>
   <metadata type="volume" key="volume_type" value="ModifierPart"/>
   <mesh edges_fixed="0"/>
  </volume>
 </object>
 <object id="3"><metadata type="object" key="name" value=""/></object>
</config>"#;
        let c = parse(prusa, "p").unwrap();
        assert_eq!(c.names.get(&1).map(String::as_str), Some("elbow & peg.stl"));
        assert!(!c.names.contains_key(&3), "empty names are ignored");
        assert_eq!(c.volumes, 1);
        assert_eq!(c.special_volumes.iter().map(String::as_str).collect::<Vec<_>>(), ["ModifierPart"]);
        // extruder, volume name, volume_type, mesh.
        assert_eq!(c.settings, 4);

        let bambu = br#"<config><object id="2"><metadata key="name" value="Cube"/><part id="1" subtype="normal_part"><metadata key="name" value="Cube"/></part></object><plate><metadata key="plater_id" value="1"/></plate></config>"#;
        let c = parse(bambu, "b").unwrap();
        assert_eq!(c.names.get(&2).map(String::as_str), Some("Cube"));
        assert!(c.special_volumes.is_empty());
        assert!(parse(b"<config></object>", "x").is_err());
    }
}
