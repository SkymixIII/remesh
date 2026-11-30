use super::file_name;
use crate::math::Vec3;
use crate::mesh::PolyMesh;
use anyhow::{Context, Result};
use std::io::{BufWriter, Write};
use std::path::Path;

pub fn load(path: &Path) -> Result<PolyMesh> {
    let opts = tobj::LoadOptions { single_index: false, triangulate: false, ignore_points: true, ignore_lines: true };
    let (models, _materials) =
        tobj::load_obj(path, &opts).with_context(|| format!("impossible de lire {}", file_name(path)))?;
    let mut out = PolyMesh::default();
    for m in models {
        let mesh = m.mesh;
        let base = out.positions.len() as u32;
        for p in mesh.positions.chunks_exact(3) {
            out.positions.push(Vec3::new(p[0] as f64, p[1] as f64, p[2] as f64));
        }
        if mesh.face_arities.is_empty() {
            for t in mesh.indices.chunks_exact(3) {
                out.faces.push(t.iter().map(|&i| i + base).collect());
            }
        } else {
            let mut k = 0usize;
            for &ar in &mesh.face_arities {
                let ar = ar as usize;
                out.faces.push(mesh.indices[k..k + ar].iter().map(|&i| i + base).collect());
                k += ar;
            }
        }
    }
    Ok(out)
}

pub fn save(path: &Path, mesh: &PolyMesh) -> Result<()> {
    let f = std::fs::File::create(path).with_context(|| format!("impossible de créer {}", file_name(path)))?;
    let mut w = BufWriter::new(f);
    writeln!(w, "# remesh : {} sommets, {} faces", mesh.positions.len(), mesh.faces.len())?;
    writeln!(w, "o remesh")?;
    for p in &mesh.positions {
        writeln!(w, "v {:.6} {:.6} {:.6}", p.x, p.y, p.z)?;
    }
    for f in &mesh.faces {
        write!(w, "f")?;
        for &i in f {
            write!(w, " {}", i + 1)?;
        }
        writeln!(w)?;
    }
    w.flush()?;
    Ok(())
}
