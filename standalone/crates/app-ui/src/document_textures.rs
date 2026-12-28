//! Giving materials their textures by hand (ADR-0076 amendment): set a
//! material's base colour texture from an image file, or fill every
//! missing image from a chosen folder. Each is one undo step
//! (`Cmd::SetImage` / `Cmd::SetMaterial` in a batch).

use crate::document::Document;
use bw_builtins::folder;
use bw_core::{Cmd, FidelityReport};
use bw_ir::{IrImage, IrTextureRef, MeshId};
use std::path::Path;

/// A material a mesh uses, for the Inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshMaterial {
    pub index: usize,
    pub name: String,
    /// The base colour texture's image: (index, name, has pixels).
    pub base_color: Option<(usize, String, bool)>,
}

impl Document {
    /// The materials `mesh`'s submeshes use, in index order, each once.
    pub fn mesh_materials(&self, mesh: MeshId) -> Vec<MeshMaterial> {
        let scene = &self.scene;
        let Some(m) = scene.mesh(mesh) else { return Vec::new() };
        let mut idx: Vec<usize> = m.submeshes.iter().filter_map(|s| s.material).map(|k| k as usize).filter(|k| *k < scene.materials.len()).collect();
        idx.sort_unstable();
        idx.dedup();
        idx.into_iter()
            .map(|index| {
                let mat = &scene.materials[index];
                let base_color = mat.base_color_texture.and_then(|r| {
                    let i = r.image as usize;
                    scene.images.get(i).map(|img| (i, img.name.clone(), !img.data.is_empty()))
                });
                MeshMaterial { index, name: mat.name.clone(), base_color }
            })
            .collect()
    }

    /// Make the image file `path` material `index`'s base colour texture,
    /// as one undo step. A base colour image without pixels is filled in
    /// place (every material using it gets it); otherwise the image is
    /// added and the material points at it, keeping its UV set, sampler
    /// and transform.
    pub fn set_base_color_texture(&mut self, index: usize, path: &Path) -> Result<(), String> {
        let mat = self.scene.materials.get(index).cloned().ok_or_else(|| format!("no material {index}"))?;
        let size = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        if size > folder::MAX_IMAGE_BYTES {
            return Err(format!("{} is larger than {} MiB", path.display(), folder::MAX_IMAGE_BYTES >> 20));
        }
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mime = IrImage::sniff_mime(&data).ok_or_else(|| format!("{} is not a PNG, JPEG, WebP, GIF or BMP image", path.display()))?;
        let name = path.file_name().map_or_else(|| "texture".to_string(), |n| n.to_string_lossy().into_owned());
        let image = IrImage { name: name.clone(), mime_type: mime.to_string(), data, uri: Some(name) };
        let missing = mat.base_color_texture.map(|r| r.image as usize).filter(|&i| self.scene.images.get(i).is_some_and(|img| img.data.is_empty()));
        let cmds = match missing {
            Some(i) => vec![Cmd::SetImage { index: i, image: Some(image) }],
            None => {
                let at = self.scene.images.len();
                let r = mat.base_color_texture.map_or_else(|| IrTextureRef::new(at as u32), |r| IrTextureRef { image: at as u32, ..r });
                vec![Cmd::SetImage { index: at, image: Some(image) }, Cmd::SetMaterial { index, material: bw_ir::IrMaterial { base_color_texture: Some(r), ..mat } }]
            }
        };
        self.run(Cmd::Batch { label: "set base colour texture".into(), cmds })
    }

    /// Fill every image without pixels from image files in `dir` with the
    /// same name (ignoring case), as one undo step. Returns how many were
    /// filled; the report goes to [`Document::reports`].
    pub fn fill_missing_textures(&mut self, dir: &Path) -> Result<usize, String> {
        let (found, entries) = folder::find_missing_in(&self.scene, dir)?;
        let mut rep = FidelityReport::new("find textures", folder::ADAPTER);
        rep.entries = entries;
        self.reports.push(rep);
        if found.is_empty() {
            return Ok(0);
        }
        let n = found.len();
        let cmds = found.into_iter().map(|(index, image)| Cmd::SetImage { index, image: Some(image) }).collect();
        self.run(Cmd::Batch { label: "find missing textures".into(), cmds })?;
        Ok(n)
    }

    /// Images without pixels.
    pub fn missing_images(&self) -> usize {
        self.scene.images.iter().filter(|i| i.data.is_empty()).count()
    }
}
