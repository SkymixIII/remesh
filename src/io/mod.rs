//! Lecture et écriture des fichiers 3D (OBJ, GLB/glTF, FBX).

mod fbx;
mod gltf_io;
mod obj;

use crate::mesh::PolyMesh;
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
