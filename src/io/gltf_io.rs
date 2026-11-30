use super::file_name;
use crate::math::Vec3;
use crate::mesh::{PolyMesh, bbox};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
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

fn transform(m: &Mat4, p: [f64; 3]) -> Vec3 {
    let [x, y, z] = p;
    Vec3::new(
        m[0][0] * x + m[1][0] * y + m[2][0] * z + m[3][0],
        m[0][1] * x + m[1][1] * y + m[2][1] * z + m[3][1],
        m[0][2] * x + m[1][2] * y + m[2][2] * z + m[3][2],
    )
}

/// Lecteur glTF / GLB maison : on ne lit que la géométrie (positions + faces).
///
/// Les extensions de matériaux, textures, lumières… (par exemple
/// `KHR_materials_pbrSpecularGlossiness`, fréquente sur Sketchfab) sont ignorées,
/// même quand le fichier les déclare « requises ». Les maillages compressés en Draco
/// sont décodés, et les positions quantifiées (`KHR_mesh_quantization`) sont lues.
pub fn load(path: &Path) -> Result<PolyMesh> {
    let bytes = std::fs::read(path).with_context(|| format!("impossible de lire {}", file_name(path)))?;
    let (json, blob) = split_glb(&bytes)?;
    let doc: Value = serde_json::from_slice(json).context("fichier glTF invalide (JSON illisible)")?;

    let required: Vec<&str> = arr(&doc, "extensionsRequired").iter().filter_map(|v| v.as_str()).collect();
    for ext in &required {
        if *ext == "EXT_meshopt_compression" || *ext == "KHR_meshopt_compression" {
            bail!(
                "ce fichier est compressé avec meshopt ({ext}), pas encore supporté. \
                 Ré-exporte-le sans compression (dans Blender : Fichier > Exporter > glTF, sans « Compression »)."
            );
        }
    }

    let base = path.parent().unwrap_or(Path::new("."));
    let buffers: Vec<Vec<u8>> =
        arr(&doc, "buffers").iter().enumerate().map(|(i, b)| load_buffer(b, i, blob, base)).collect::<Result<_>>()?;
    let ctx = Ctx { doc: &doc, buffers };

    let identity: Mat4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let nodes = arr(&doc, "nodes");
    let roots: Vec<usize> = {
        let scene = doc.get("scene").and_then(Value::as_u64).unwrap_or(0) as usize;
        match arr(&doc, "scenes").get(scene) {
            Some(s) => arr(s, "nodes").iter().filter_map(|v| v.as_u64().map(|x| x as usize)).collect(),
            None => {
                // Pas de scène : toutes les racines.
                let mut is_child = vec![false; nodes.len()];
                for n in nodes {
                    for c in arr(n, "children") {
                        if let Some(c) = c.as_u64().and_then(|c| is_child.get_mut(c as usize)) {
                            *c = true;
                        }
                    }
                }
                (0..nodes.len()).filter(|&i| !is_child[i]).collect()
            }
        }
    };

    let mut out = PolyMesh::default();
    let mut stack: Vec<(usize, Mat4, usize)> = roots.into_iter().map(|n| (n, identity, 0)).collect();
    while let Some((ni, parent, depth)) = stack.pop() {
        let Some(node) = nodes.get(ni) else { continue };
        if depth > 256 {
            bail!("hiérarchie de nœuds trop profonde (boucle ?)");
        }
        let world = mat_mul(&parent, &node_matrix(node));
        if let Some(mi) = node.get("mesh").and_then(Value::as_u64) {
            let mesh = arr(&doc, "meshes").get(mi as usize).ok_or_else(|| anyhow!("maillage {mi} introuvable"))?;
            for prim in arr(mesh, "primitives") {
                read_primitive(&ctx, prim, &world, &mut out)?;
            }
        }
        for c in arr(node, "children") {
            if let Some(c) = c.as_u64() {
                stack.push((c as usize, world, depth + 1));
            }
        }
    }
    if out.faces.is_empty() {
        bail!("aucun maillage triangulaire trouvé dans {}", file_name(path));
    }
    Ok(out)
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[])
}

fn num(v: &Value, key: &str) -> Option<usize> {
    v.get(key).and_then(Value::as_u64).map(|x| x as usize)
}

fn floats<const N: usize>(v: &Value, key: &str) -> Option<[f64; N]> {
    let a = v.get(key)?.as_array()?;
    if a.len() != N {
        return None;
    }
    let mut r = [0.0; N];
    for (i, x) in a.iter().enumerate() {
        r[i] = x.as_f64()?;
    }
    Some(r)
}

/// Sépare un GLB en (JSON, bloc binaire). Un .gltf texte est renvoyé tel quel.
fn split_glb(bytes: &[u8]) -> Result<(&[u8], Option<&[u8]>)> {
    if bytes.len() < 12 || &bytes[0..4] != b"glTF" {
        return Ok((bytes, None));
    }
    let u32_at = |o: usize| -> Result<usize> {
        let b = bytes.get(o..o + 4).ok_or_else(|| anyhow!("fichier GLB tronqué"))?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let mut json = None;
    let mut bin = None;
    let mut o = 12;
    while o + 8 <= bytes.len() {
        let len = u32_at(o)?;
        let kind = &bytes[o + 4..o + 8];
        let data = bytes.get(o + 8..o + 8 + len).ok_or_else(|| anyhow!("fichier GLB tronqué"))?;
        match kind {
            b"JSON" => json = Some(data),
            b"BIN\0" if bin.is_none() => bin = Some(data),
            _ => {}
        }
        o += 8 + len;
    }
    Ok((json.ok_or_else(|| anyhow!("GLB sans partie JSON"))?, bin))
}

fn load_buffer(b: &Value, index: usize, blob: Option<&[u8]>, base: &Path) -> Result<Vec<u8>> {
    match b.get("uri").and_then(Value::as_str) {
        None => Ok(blob.map(|x| x.to_vec()).unwrap_or_default()),
        Some(uri) if uri.starts_with("data:") => {
            let data =
                uri.split_once(";base64,").map(|x| x.1).ok_or_else(|| anyhow!("URI de données non supportée"))?;
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.decode(data).context("données base64 invalides dans le glTF")
        }
        Some(uri) => {
            let decoded = percent_decode(uri);
            let p = base.join(&decoded);
            std::fs::read(&p).with_context(|| format!("fichier de données {decoded} introuvable (buffer {index})"))
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn node_matrix(n: &Value) -> Mat4 {
    if let Some(m) = floats::<16>(n, "matrix") {
        return std::array::from_fn(|c| std::array::from_fn(|r| m[c * 4 + r]));
    }
    let t = floats::<3>(n, "translation").unwrap_or([0.0; 3]);
    let [x, y, z, w] = floats::<4>(n, "rotation").unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let s = floats::<3>(n, "scale").unwrap_or([1.0; 3]);
    let r = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + z * w), 2.0 * (x * z - y * w)],
        [2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + x * w)],
        [2.0 * (x * z + y * w), 2.0 * (y * z - x * w), 1.0 - 2.0 * (x * x + y * y)],
    ];
    [
        [r[0][0] * s[0], r[0][1] * s[0], r[0][2] * s[0], 0.0],
        [r[1][0] * s[1], r[1][1] * s[1], r[1][2] * s[1], 0.0],
        [r[2][0] * s[2], r[2][1] * s[2], r[2][2] * s[2], 0.0],
        [t[0], t[1], t[2], 1.0],
    ]
}

struct Ctx<'a> {
    doc: &'a Value,
    buffers: Vec<Vec<u8>>,
}

impl Ctx<'_> {
    fn buffer_view(&self, index: usize) -> Result<(&[u8], Option<usize>)> {
        let bv = arr(self.doc, "bufferViews").get(index).ok_or_else(|| anyhow!("bufferView {index} introuvable"))?;
        let buf = self.buffers.get(num(bv, "buffer").unwrap_or(0)).ok_or_else(|| anyhow!("buffer introuvable"))?;
        let off = num(bv, "byteOffset").unwrap_or(0);
        let len = num(bv, "byteLength").unwrap_or(0);
        let data = buf.get(off..off + len).ok_or_else(|| anyhow!("bufferView {index} hors du buffer"))?;
        Ok((data, num(bv, "byteStride")))
    }

    /// Lit un accesseur sous forme de flottants (gère tous les types d'entiers,
    /// normalisés ou non, et les accesseurs « sparse »).
    fn read_accessor(&self, index: usize) -> Result<(Vec<f64>, usize)> {
        let acc = arr(self.doc, "accessors").get(index).ok_or_else(|| anyhow!("accessor {index} introuvable"))?;
        let count = num(acc, "count").unwrap_or(0);
        let ncomp = match acc.get("type").and_then(Value::as_str).unwrap_or("SCALAR") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            t => bail!("type d'accessor non supporté : {t}"),
        };
        let ctype = num(acc, "componentType").unwrap_or(5126);
        let normalized = acc.get("normalized").and_then(Value::as_bool).unwrap_or(false);
        let csize = match ctype {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            c => bail!("type de composante inconnu : {c}"),
        };
        let mut out = vec![0.0; count * ncomp];
        if let Some(bvi) = num(acc, "bufferView") {
            let (data, stride) = self.buffer_view(bvi)?;
            let stride = stride.unwrap_or(csize * ncomp);
            let off = num(acc, "byteOffset").unwrap_or(0);
            for i in 0..count {
                for c in 0..ncomp {
                    let o = off + i * stride + c * csize;
                    out[i * ncomp + c] = read_component(data, o, ctype, normalized)?;
                }
            }
        }
        if let Some(sp) = acc.get("sparse") {
            let n = num(sp, "count").unwrap_or(0);
            let (ind, val) = (sp.get("indices"), sp.get("values"));
            if let (Some(ind), Some(val)) = (ind, val) {
                let (idata, _) = self.buffer_view(num(ind, "bufferView").unwrap_or(0))?;
                let (vdata, _) = self.buffer_view(num(val, "bufferView").unwrap_or(0))?;
                let (ioff, voff) = (num(ind, "byteOffset").unwrap_or(0), num(val, "byteOffset").unwrap_or(0));
                let itype = num(ind, "componentType").unwrap_or(5125);
                let isize = if itype == 5121 {
                    1
                } else if itype == 5123 {
                    2
                } else {
                    4
                };
                for k in 0..n {
                    let target = read_component(idata, ioff + k * isize, itype, false)? as usize;
                    for c in 0..ncomp {
                        if let Some(slot) = out.get_mut(target * ncomp + c) {
                            *slot = read_component(vdata, voff + (k * ncomp + c) * csize, ctype, normalized)?;
                        }
                    }
                }
            }
        }
        Ok((out, ncomp))
    }
}

fn read_component(data: &[u8], o: usize, ctype: usize, normalized: bool) -> Result<f64> {
    let b = |n: usize| data.get(o..o + n).ok_or_else(|| anyhow!("données d'accessor hors limites"));
    Ok(match ctype {
        5120 => {
            let v = b(1)?[0] as i8 as f64;
            if normalized { (v / 127.0).max(-1.0) } else { v }
        }
        5121 => {
            let v = b(1)?[0] as f64;
            if normalized { v / 255.0 } else { v }
        }
        5122 => {
            let x = b(2)?;
            let v = i16::from_le_bytes([x[0], x[1]]) as f64;
            if normalized { (v / 32767.0).max(-1.0) } else { v }
        }
        5123 => {
            let x = b(2)?;
            let v = u16::from_le_bytes([x[0], x[1]]) as f64;
            if normalized { v / 65535.0 } else { v }
        }
        5125 => {
            let x = b(4)?;
            u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as f64
        }
        _ => {
            let x = b(4)?;
            f32::from_le_bytes([x[0], x[1], x[2], x[3]]) as f64
        }
    })
}

fn read_primitive(ctx: &Ctx, prim: &Value, world: &Mat4, out: &mut PolyMesh) -> Result<()> {
    let mode = num(prim, "mode").unwrap_or(4);
    if !(4..=6).contains(&mode) {
        return Ok(()); // points ou lignes : pas de surface
    }
    let base = out.positions.len() as u32;

    // Maillage compressé en Draco.
    if let Some(draco) = prim.get("extensions").and_then(|e| e.get("KHR_draco_mesh_compression")) {
        let (data, _) = ctx.buffer_view(num(draco, "bufferView").ok_or_else(|| anyhow!("Draco sans bufferView"))?)?;
        let uid = draco
            .get("attributes")
            .and_then(|a| a.get("POSITION"))
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Draco sans attribut POSITION"))?;
        let mut buffer = draco_core::DecoderBuffer::new(data);
        let mut decoder = draco_core::MeshDecoder::new();
        let mut mesh = draco_core::Mesh::new();
        decoder.decode(&mut buffer, &mut mesh).map_err(|e| anyhow!("décodage Draco impossible : {e:?}"))?;
        let att =
            mesh.attribute_by_unique_id(uid as u32).ok_or_else(|| anyhow!("attribut Draco POSITION introuvable"))?;
        let np = mesh.num_points();
        let pos = att.read_f32s(np, 3);
        out.positions.extend(pos.chunks_exact(3).map(|p| transform(world, [p[0] as f64, p[1] as f64, p[2] as f64])));
        for f in mesh.faces() {
            out.faces.push(vec![f[0].0 + base, f[1].0 + base, f[2].0 + base]);
        }
        return Ok(());
    }

    let Some(pi) = prim.get("attributes").and_then(|a| num(a, "POSITION")) else { return Ok(()) };
    let (pos, nc) = ctx.read_accessor(pi)?;
    if nc != 3 {
        bail!("positions qui ne sont pas en 3D");
    }
    let count = (pos.len() / 3) as u32;
    out.positions.extend(pos.chunks_exact(3).map(|p| transform(world, [p[0], p[1], p[2]])));
    let idx: Vec<u32> = match num(prim, "indices") {
        Some(ii) => ctx.read_accessor(ii)?.0.into_iter().map(|x| x as u32).collect(),
        None => (0..count).collect(),
    };
    let tris: Vec<[u32; 3]> = match mode {
        4 => idx.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect(),
        5 => (2..idx.len())
            .map(|i| if i % 2 == 0 { [idx[i - 2], idx[i - 1], idx[i]] } else { [idx[i - 1], idx[i - 2], idx[i]] })
            .collect(),
        _ => (2..idx.len()).map(|i| [idx[0], idx[i - 1], idx[i]]).collect(),
    };
    for t in tris {
        if t.iter().all(|&v| v < count) {
            out.faces.push(vec![t[0] + base, t[1] + base, t[2] + base]);
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn glb(json: serde_json::Value, bin: &[u8]) -> Vec<u8> {
        let mut js = serde_json::to_vec(&json).unwrap();
        while !js.len().is_multiple_of(4) {
            js.push(b' ');
        }
        let mut bin = bin.to_vec();
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let mut out = b"glTF".to_vec();
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&((12 + 8 + js.len() + 8 + bin.len()) as u32).to_le_bytes());
        out.extend_from_slice(&(js.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&js);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    fn load_bytes(name: &str, bytes: &[u8]) -> Result<PolyMesh> {
        let dir = std::env::temp_dir().join(format!("remesh-gltf-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(format!("{name}.glb"));
        std::fs::write(&p, bytes).unwrap();
        let r = load(&p);
        std::fs::remove_dir_all(&dir).ok();
        r
    }

    const POS: [[f32; 3]; 4] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
    const IDX: [u16; 6] = [0, 1, 2, 0, 2, 3];

    fn float_buffer() -> Vec<u8> {
        let mut bin: Vec<u8> = POS.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
        bin.extend(IDX.iter().flat_map(|v| v.to_le_bytes()));
        bin
    }

    #[test]
    fn ignores_material_extensions_and_applies_node_transforms() {
        // Comme un scan Sketchfab : extension de matériau « requise » + nœud parent avec rotation.
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "extensionsUsed": ["KHR_materials_pbrSpecularGlossiness", "KHR_texture_transform"],
            "extensionsRequired": ["KHR_materials_pbrSpecularGlossiness", "KHR_texture_transform"],
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [
                {"children": [1], "rotation": [std::f64::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2], "scale": [2.0, 2.0, 2.0], "translation": [10.0, 0.0, 0.0]},
                {"mesh": 0}
            ],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "material": 0}]}],
            "materials": [{"extensions": {"KHR_materials_pbrSpecularGlossiness": {"diffuseFactor": [1, 1, 1, 1]}}}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 48},
                {"buffer": 0, "byteOffset": 48, "byteLength": 12}
            ],
            "buffers": [{"byteLength": 60}]
        });
        let m = load_bytes("specgloss", &glb(json, &float_buffer())).unwrap();
        assert_eq!(m.faces.len(), 2);
        // Rotation de 90° autour de X : (x, y, z) -> (x, -z, y), puis échelle 2 et translation.
        let p = m.positions[2];
        assert!((p - Vec3::new(12.0, 0.0, 2.0)).norm() < 1e-5, "{p:?}");
    }

    #[test]
    fn reads_quantized_positions() {
        // KHR_mesh_quantization : positions en int16 normalisés.
        let mut bin: Vec<u8> = Vec::new();
        for p in POS {
            for c in [p[0], p[1], p[2], 0.0] {
                bin.extend_from_slice(&((c * 32767.0) as i16).to_le_bytes());
            }
        }
        bin.extend(IDX.iter().flat_map(|v| v.to_le_bytes()));
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "extensionsRequired": ["KHR_mesh_quantization"],
            "nodes": [{"mesh": 0}],
            "scenes": [{"nodes": [0]}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5122, "normalized": true, "count": 4, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 32, "byteStride": 8},
                {"buffer": 0, "byteOffset": 32, "byteLength": 12}
            ],
            "buffers": [{"byteLength": 44}]
        });
        let m = load_bytes("quant", &glb(json, &bin)).unwrap();
        assert_eq!(m.faces.len(), 2);
        for (a, b) in m.positions.iter().zip(POS) {
            assert!((*a - Vec3::new(b[0] as f64, b[1] as f64, b[2] as f64)).norm() < 1e-4);
        }
    }

    #[test]
    fn decodes_draco_meshes() {
        use draco_core::{
            DataType, EncoderBuffer, EncoderOptions, FaceIndex, GeometryAttributeType, Mesh, MeshEncoder,
            PointAttribute, PointIndex,
        };
        let mut mesh = Mesh::new();
        let mut att = PointAttribute::new();
        att.init(GeometryAttributeType::Position, 3, DataType::Float32, false, 4);
        for (i, p) in POS.iter().enumerate() {
            let bytes: Vec<u8> = p.iter().flat_map(|v| v.to_le_bytes()).collect();
            att.buffer_mut().write(i * 12, &bytes);
        }
        let uid = mesh.add_attribute(att);
        mesh.set_num_faces(2);
        mesh.set_face(FaceIndex(0), [PointIndex(0), PointIndex(1), PointIndex(2)]);
        mesh.set_face(FaceIndex(1), [PointIndex(0), PointIndex(2), PointIndex(3)]);
        let mut enc = MeshEncoder::new();
        enc.set_mesh(mesh);
        let mut buf = EncoderBuffer::new();
        enc.encode(&EncoderOptions::new(), &mut buf).unwrap();
        let data = buf.data().to_vec();
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "extensionsUsed": ["KHR_draco_mesh_compression"],
            "extensionsRequired": ["KHR_draco_mesh_compression"],
            "nodes": [{"mesh": 0}],
            "scenes": [{"nodes": [0]}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0},
                "indices": 1,
                "extensions": {"KHR_draco_mesh_compression": {"bufferView": 0, "attributes": {"POSITION": uid}}}
            }]}],
            "accessors": [
                {"componentType": 5126, "count": 4, "type": "VEC3"},
                {"componentType": 5123, "count": 6, "type": "SCALAR"}
            ],
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": data.len()}],
            "buffers": [{"byteLength": data.len()}]
        });
        let m = load_bytes("draco", &glb(json, &data)).unwrap();
        assert_eq!(m.faces.len(), 2);
        assert_eq!(m.positions.len(), 4);
        // Draco quantifie les positions : on compare avec une petite tolérance.
        let mut area = 0.0;
        for f in &m.faces {
            let (a, b, c) = (m.positions[f[0] as usize], m.positions[f[1] as usize], m.positions[f[2] as usize]);
            area += 0.5 * (b - a).cross(c - a).norm();
        }
        assert!((area - 1.0).abs() < 1e-2, "aire {area}");
    }

    #[test]
    fn meshopt_gives_a_clear_error() {
        let json = serde_json::json!({"asset": {"version": "2.0"}, "extensionsRequired": ["EXT_meshopt_compression"]});
        let e = load_bytes("meshopt", &glb(json, &[])).unwrap_err().to_string();
        assert!(e.contains("meshopt"), "{e}");
    }
}
