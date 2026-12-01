//! Lecture et écriture des fichiers 3D (OBJ, GLB/glTF, FBX).

mod fbx;
mod gltf_io;
mod obj;

use crate::mesh::{Material, PolyMesh};
use anyhow::{Result, bail};
use std::path::Path;

/// Nom du fichier seul (les messages d'erreur restent courts).
pub(crate) fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Charge un maillage. Tous les objets du fichier sont fusionnés en un seul maillage.
pub fn load(path: &Path) -> Result<PolyMesh> {
    match extension(path).as_str() {
        "obj" => obj::load(path),
        "glb" | "gltf" => gltf_io::load(path),
        "fbx" => fbx::load(path),
        e => bail!("format d'entrée non supporté : .{e} (formats acceptés : .obj, .glb, .gltf, .fbx)"),
    }
}

/// Enregistre un maillage. Le format dépend de l'extension.
pub fn save(path: &Path, mesh: &PolyMesh) -> Result<()> {
    match extension(path).as_str() {
        "obj" => obj::save(path, mesh),
        "glb" => gltf_io::save_glb(path, mesh),
        "fbx" => fbx::save(path, mesh),
        e => bail!("format de sortie non supporté : .{e} (formats acceptés : .obj, .glb, .fbx)"),
    }
}

/// Vue « texturée » d'un maillage : UV complètes et matériau par face.
pub(crate) struct Textured<'a> {
    pub uv: &'a [Vec<[f32; 2]>],
    pub face_material: Vec<u32>,
    pub materials: &'a [Material],
}

/// Renvoie les UV et matériaux du maillage s'il en a pour toutes ses faces.
pub(crate) fn textured(mesh: &PolyMesh) -> Option<Textured<'_>> {
    let look = &mesh.look;
    let ok = !look.materials.is_empty()
        && look.face_uv.len() == mesh.faces.len()
        && look.face_uv.iter().zip(&mesh.faces).all(|(u, f)| u.len() == f.len());
    if !ok {
        return None;
    }
    let n = look.materials.len() as u32;
    let face_material =
        (0..mesh.faces.len()).map(|i| look.face_material.get(i).copied().unwrap_or(0).min(n - 1)).collect();
    Some(Textured { uv: &look.face_uv, face_material, materials: &look.materials })
}

/// Fichiers image d'un matériau (noms relatifs au fichier 3D).
pub(crate) struct TextureFiles {
    pub color: Option<String>,
    pub normal: Option<String>,
}

/// Écrit à côté de `path` les textures de chaque matériau en PNG
/// (`<nom>_color.png`, `<nom>_normal.png`).
pub(crate) fn write_texture_files(path: &Path, materials: &[Material]) -> Result<Vec<TextureFiles>> {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("remesh");
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for (i, m) in materials.iter().enumerate() {
        let tag = if materials.len() > 1 { format!("{stem}_{i}") } else { stem.to_string() };
        let write = |bytes: Option<Vec<u8>>, kind: &str| -> Result<Option<String>> {
            let Some(bytes) = bytes else { return Ok(None) };
            let name = format!("{tag}_{kind}.png");
            std::fs::write(dir.join(&name), bytes)
                .map_err(|e| anyhow::anyhow!("impossible d'écrire la texture {name} : {e}"))?;
            Ok(Some(name))
        };
        let color = write(m.texture.as_deref().map(crate::texture::encode_png).transpose()?, "color")?;
        let normal = write(m.normal_map.as_deref().map(crate::texture::encode_png).transpose()?, "normal")?;
        out.push(TextureFiles { color, normal });
    }
    Ok(out)
}
