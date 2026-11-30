use super::file_name;
use crate::math::Vec3;
use crate::mesh::{Material, PolyMesh};
use crate::texture;
use anyhow::{Context, Result};
use std::io::{BufWriter, Write};
use std::path::Path;

pub fn load(path: &Path) -> Result<PolyMesh> {
    let opts = tobj::LoadOptions { single_index: false, triangulate: false, ignore_points: true, ignore_lines: true };
    let (models, materials) =
        tobj::load_obj(path, &opts).with_context(|| format!("impossible de lire {}", file_name(path)))?;
    let base = path.parent().unwrap_or(Path::new("."));
    let mut out = PolyMesh::default();

    // Matériaux du fichier .mtl (s'il existe) : couleur Kd et texture map_Kd.
    let materials = materials.unwrap_or_default();
    out.look.materials = materials
        .iter()
        .map(|m| {
            let kd = m.diffuse.unwrap_or([1.0; 3]);
            Material {
                name: m.name.clone(),
                color: [kd[0], kd[1], kd[2], 1.0],
                texture: m.diffuse_texture.as_deref().and_then(|t| texture::load_file(base, t)),
                normal_map: None,
            }
        })
        .collect();
    if out.look.materials.is_empty() {
        out.look.materials.push(Material::default());
    }
    let mut any_uv = false;
    let mut face_uv: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut face_mat: Vec<u32> = Vec::new();
    let mut colors: Vec<[f32; 3]> = Vec::new();
    for m in models {
        let mesh = m.mesh;
        let base_v = out.positions.len() as u32;
        for p in mesh.positions.chunks_exact(3) {
            out.positions.push(Vec3::new(p[0] as f64, p[1] as f64, p[2] as f64));
        }
        let nv = mesh.positions.len() / 3;
        if mesh.vertex_color.len() == mesh.positions.len() {
            colors.resize(base_v as usize, [1.0; 3]);
            // Les couleurs de sommets OBJ sont en sRGB : on passe en linéaire.
            colors.extend(
                mesh.vertex_color
                    .chunks_exact(3)
                    .map(|c| [texture::to_linear(c[0]), texture::to_linear(c[1]), texture::to_linear(c[2])]),
            );
        } else if !colors.is_empty() {
            colors.resize(base_v as usize + nv, [1.0; 3]);
        }
        let has_uv = !mesh.texcoords.is_empty() && mesh.texcoord_indices.len() == mesh.indices.len();
        any_uv |= has_uv;
        let uv_of = |k: usize| -> [f32; 2] {
            if has_uv {
                let t = mesh.texcoord_indices[k] as usize;
                [mesh.texcoords[2 * t], mesh.texcoords[2 * t + 1]]
            } else {
                [0.0, 0.0]
            }
        };
        let mat = mesh.material_id.unwrap_or(0).min(out.look.materials.len() - 1) as u32;
        let arities: Vec<usize> = if mesh.face_arities.is_empty() {
            vec![3; mesh.indices.len() / 3]
        } else {
            mesh.face_arities.iter().map(|&a| a as usize).collect()
        };
        let mut k = 0usize;
        for ar in arities {
            out.faces.push(mesh.indices[k..k + ar].iter().map(|&i| i + base_v).collect());
            face_uv.push((k..k + ar).map(uv_of).collect());
            face_mat.push(mat);
            k += ar;
        }
    }
    if any_uv {
        out.look.face_uv = face_uv;
    }
    out.look.face_material = face_mat;
    if !colors.is_empty() {
        colors.resize(out.positions.len(), [1.0; 3]);
        out.look.vertex_colors = colors;
    }
    Ok(out)
}

pub fn save(path: &Path, mesh: &PolyMesh) -> Result<()> {
    let f = std::fs::File::create(path).with_context(|| format!("impossible de créer {}", file_name(path)))?;
    let mut w = BufWriter::new(f);
    writeln!(w, "# remesh : {} sommets, {} faces", mesh.positions.len(), mesh.faces.len())?;
    let tex = super::textured(mesh);
    if let Some(t) = &tex {
        // Matériaux dans un .mtl à côté, textures en PNG.
        let files = super::write_texture_files(path, t.materials)?;
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("remesh");
        let mtl_name = format!("{stem}.mtl");
        let mut m = String::from("# remesh\n");
        for (i, (mat, tf)) in t.materials.iter().zip(&files).enumerate() {
            let c = mat.color.map(crate::texture::to_srgb);
            m += &format!(
                "\nnewmtl {}\nKd {:.4} {:.4} {:.4}\nKa 0 0 0\nKs 0 0 0\nNs 10\nd {:.4}\nillum 1\n",
                mtl_ident(mat, i),
                c[0],
                c[1],
                c[2],
                mat.color[3]
            );
            if let Some(n) = &tf.color {
                m += &format!("map_Kd {n}\n");
            }
            if let Some(n) = &tf.normal {
                // Pas de « map_Bump » : l'import OBJ de Blender lirait la carte en sRGB,
                // ce qui fausse les normales. On la signale seulement.
                m +=
                    &format!("# Carte de normales : {n} (à brancher en « Non-Color » ; le GLB la branche tout seul)\n");
            }
        }
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::write(dir.join(&mtl_name), m).with_context(|| format!("impossible d'écrire {mtl_name}"))?;
        writeln!(w, "mtllib {mtl_name}")?;
    }
    writeln!(w, "o remesh")?;
    for p in &mesh.positions {
        writeln!(w, "v {:.6} {:.6} {:.6}", p.x, p.y, p.z)?;
    }
    // Normales par coin (ombrage lisse, net ou automatique), en partageant les identiques.
    let mut nids: crate::math::HashMap<[u32; 3], usize> = Default::default();
    let mut vn: Vec<Vec<usize>> = Vec::with_capacity(mesh.faces.len());
    for fnrm in mesh.corner_normals() {
        vn.push(
            fnrm.iter()
                .map(|n| {
                    let n = [n.x as f32, n.y as f32, n.z as f32];
                    let k = nids.len();
                    let id = *nids.entry(n.map(|c| ((c * 1e5).round() as i32) as u32)).or_insert(k);
                    if id == k {
                        writeln!(w, "vn {:.5} {:.5} {:.5}", n[0], n[1], n[2])?;
                    }
                    Ok(id + 1)
                })
                .collect::<Result<_>>()?,
        );
    }
    // Coordonnées de texture, en partageant les valeurs identiques.
    let mut vt: Vec<Vec<usize>> = Vec::new();
    if let Some(t) = &tex {
        let mut ids: crate::math::HashMap<[u32; 2], usize> = Default::default();
        for fuv in t.uv {
            vt.push(
                fuv.iter()
                    .map(|q| {
                        let n = ids.len();
                        let id = *ids.entry([q[0].to_bits(), q[1].to_bits()]).or_insert(n);
                        if id == n {
                            writeln!(w, "vt {:.6} {:.6}", q[0], q[1])?;
                        }
                        Ok(id + 1)
                    })
                    .collect::<Result<_>>()?,
            );
        }
    }
    let smooth = mesh.look.shading != crate::mesh::Shading::Flat;
    writeln!(w, "s {}", if smooth { "1" } else { "off" })?;
    let mut current = u32::MAX;
    for (fi, f) in mesh.faces.iter().enumerate() {
        if let Some(t) = &tex
            && t.face_material[fi] != current
        {
            current = t.face_material[fi];
            writeln!(w, "usemtl {}", mtl_ident(&t.materials[current as usize], current as usize))?;
        }
        write!(w, "f")?;
        for (k, &i) in f.iter().enumerate() {
            if tex.is_some() {
                write!(w, " {}/{}/{}", i + 1, vt[fi][k], vn[fi][k])?;
            } else {
                write!(w, " {}//{}", i + 1, vn[fi][k])?;
            }
        }
        writeln!(w)?;
    }
    w.flush()?;
    Ok(())
}

/// Nom de matériau sans espaces (le format MTL ne les accepte pas).
fn mtl_ident(m: &crate::mesh::Material, i: usize) -> String {
    let n: String = m.name.chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect();
    if n.is_empty() {
        format!("material_{i}")
    } else if i > 0 {
        format!("{n}_{i}")
    } else {
        n
    }
}
