use crate::math::Vec3;
use crate::mesh::{PolyMesh, bbox};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::Path;

type Mat4 = [[f64; 4]; 4]; // colonnes (convention glTF)

fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut r = [[0.0; 4]; 4];
    for c in 0..4 {
        for row in 0..4 {
            r[c][row] = (0..4).map(|k| a[k][row] * b[c][k]).sum();
        }
    }
    r
}

fn transform(m: &Mat4, p: [f32; 3]) -> Vec3 {
    let (x, y, z) = (p[0] as f64, p[1] as f64, p[2] as f64);
    Vec3::new(
        m[0][0] * x + m[1][0] * y + m[2][0] * z + m[3][0],
        m[0][1] * x + m[1][1] * y + m[2][1] * z + m[3][1],
        m[0][2] * x + m[1][2] * y + m[2][2] * z + m[3][2],
    )
}

pub fn load(path: &Path) -> Result<PolyMesh> {
    let gltf = gltf::Gltf::open(path).with_context(|| format!("impossible de lire {}", path.display()))?;
    for ext in gltf.document.extensions_required() {
        if ext == "KHR_draco_mesh_compression" || ext == "EXT_meshopt_compression" {
            bail!(
                "ce fichier utilise la compression {ext}, non supportée. Ré-exporte-le sans compression \
                 (dans Blender : décocher « Compression » à l'export glTF)."
            );
        }
    }
    let buffers = gltf::import_buffers(&gltf.document, path.parent(), gltf.blob.clone())
        .context("impossible de charger les données binaires du glTF")?;

    let mut out = PolyMesh::default();
    let identity: Mat4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

    let scene = gltf.document.default_scene().or_else(|| gltf.document.scenes().next());
    let mut stack: Vec<(gltf::Node, Mat4)> = match &scene {
        Some(s) => s.nodes().map(|n| (n, identity)).collect(),
        None => Vec::new(),
    };
    while let Some((node, parent)) = stack.pop() {
        let local = node.transform().matrix();
        let local: Mat4 = std::array::from_fn(|c| std::array::from_fn(|r| local[c][r] as f64));
        let world = mat_mul(&parent, &local);
        if let Some(mesh) = node.mesh() {
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                let reader = prim.reader(|b| Some(&buffers[b.index()]));
                let Some(pos) = reader.read_positions() else { continue };
                let base = out.positions.len() as u32;
                out.positions.extend(pos.map(|p| transform(&world, p)));
                let count = out.positions.len() as u32 - base;
                let idx: Vec<u32> = match reader.read_indices() {
                    Some(i) => i.into_u32().collect(),
                    None => (0..count).collect(),
                };
                for t in idx.chunks_exact(3) {
                    out.faces.push(vec![t[0] + base, t[1] + base, t[2] + base]);
                }
            }
        }
        for child in node.children() {
            stack.push((child, world));
        }
    }
    if out.faces.is_empty() {
        bail!("aucun maillage triangulaire trouvé dans {}", path.display());
    }
    Ok(out)
}

/// Écrit un GLB. Le glTF ne connaît que les triangles : les quads sont coupés en deux
/// le long d'une diagonale (dans Blender, « Triangles en quadrilatères » / Alt+J les recompose).
pub fn save_glb(path: &Path, mesh: &PolyMesh) -> Result<()> {
    let tri = mesh.triangulate();
    let mut bin: Vec<u8> = Vec::new();
    for p in &tri.positions {
        for c in [p.x, p.y, p.z] {
            bin.extend_from_slice(&(c as f32).to_le_bytes());
        }
    }
    let pos_len = bin.len();
    for t in &tri.tris {
        for &i in t {
            bin.extend_from_slice(&i.to_le_bytes());
        }
    }
    let idx_len = bin.len() - pos_len;
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let (lo, hi) = bbox(&tri.positions);
    let json = serde_json::json!({
        "asset": {"version": "2.0", "generator": "remesh"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "remesh"}],
        "meshes": [{"name": "remesh", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": tri.positions.len(), "type": "VEC3",
             "min": [lo.x as f32, lo.y as f32, lo.z as f32], "max": [hi.x as f32, hi.y as f32, hi.z as f32]},
            {"bufferView": 1, "componentType": 5125, "count": tri.tris.len() * 3, "type": "SCALAR"}
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": pos_len, "target": 34962},
            {"buffer": 0, "byteOffset": pos_len, "byteLength": idx_len, "target": 34963}
        ],
        "buffers": [{"byteLength": bin.len()}]
    });
    let mut js = serde_json::to_vec(&json)?;
    while !js.len().is_multiple_of(4) {
        js.push(b' ');
    }
    let total = 12 + 8 + js.len() + 8 + bin.len();
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"glTF")?;
    f.write_all(&2u32.to_le_bytes())?;
    f.write_all(&(total as u32).to_le_bytes())?;
    f.write_all(&(js.len() as u32).to_le_bytes())?;
    f.write_all(b"JSON")?;
    f.write_all(&js)?;
    f.write_all(&(bin.len() as u32).to_le_bytes())?;
    f.write_all(b"BIN\0")?;
    f.write_all(&bin)?;
    f.flush()?;
    Ok(())
}
