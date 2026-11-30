use super::file_name;
use crate::math::HashMap;
use crate::math::Vec3;
use crate::mesh::{Image, Material, PolyMesh, bbox};
use crate::texture;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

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
    let ctx = Ctx { doc: &doc, buffers, base };
    let (materials, mat_infos) = read_materials(&ctx);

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
                read_primitive(&ctx, prim, &world, &mat_infos, &mut out)?;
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
    out.look.materials = materials;
    if !out.look.face_uv.is_empty() {
        out.look.face_uv.resize(out.faces.len(), vec![[0.0, 0.0]; 3]);
    }
    if !out.look.vertex_colors.is_empty() {
        out.look.vertex_colors.resize(out.positions.len(), [1.0; 3]);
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
    base: &'a Path,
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

/// Matériau glTF lu : couleur, texture, et canal UV / transformation à utiliser.
struct GltfMat {
    tex_coord: usize,
    /// Transformation KHR_texture_transform : (u, v) -> (a u + b v + c, d u + e v + f).
    transform: Option<[f32; 6]>,
}

fn texture_ref(
    ctx: &Ctx,
    info: &Value,
    cache: &mut HashMap<usize, Option<Arc<Image>>>,
) -> (Option<Arc<Image>>, usize, Option<[f32; 6]>) {
    let mut tex_coord = num(info, "texCoord").unwrap_or(0);
    let mut transform = None;
    if let Some(t) = info.get("extensions").and_then(|e| e.get("KHR_texture_transform")) {
        let off = floats::<2>(t, "offset").unwrap_or([0.0, 0.0]);
        let sc = floats::<2>(t, "scale").unwrap_or([1.0, 1.0]);
        let rot = t.get("rotation").and_then(Value::as_f64).unwrap_or(0.0);
        let (c, s) = (rot.cos(), rot.sin());
        transform = Some([
            (c * sc[0]) as f32,
            (s * sc[1]) as f32,
            off[0] as f32,
            (-s * sc[0]) as f32,
            (c * sc[1]) as f32,
            off[1] as f32,
        ]);
        if let Some(tc) = num(t, "texCoord") {
            tex_coord = tc;
        }
    }
    let image = num(info, "index")
        .and_then(|ti| arr(ctx.doc, "textures").get(ti))
        .and_then(|t| {
            // Source standard, ou extensions d'images (WebP…).
            num(t, "source").or_else(|| t.get("extensions")?.as_object()?.values().find_map(|e| num(e, "source")))
        })
        .and_then(|ii| cache.entry(ii).or_insert_with(|| load_image(ctx, ii)).clone());
    (image, tex_coord, transform)
}

fn load_image(ctx: &Ctx, index: usize) -> Option<Arc<Image>> {
    let img = arr(ctx.doc, "images").get(index)?;
    if let Some(bv) = num(img, "bufferView") {
        return texture::decode(ctx.buffer_view(bv).ok()?.0);
    }
    let uri = img.get("uri")?.as_str()?;
    if uri.starts_with("data:") {
        use base64::Engine;
        let data = uri.split_once(";base64,")?.1;
        return texture::decode(&base64::engine::general_purpose::STANDARD.decode(data).ok()?);
    }
    texture::load_file(ctx.base, &percent_decode(uri))
}

/// Lit les matériaux : couleur de base (metal/roughness ou spéculaire/brillance de Sketchfab).
fn read_materials(ctx: &Ctx) -> (Vec<Material>, Vec<GltfMat>) {
    let mut cache = HashMap::default();
    let mut mats = Vec::new();
    let mut infos = Vec::new();
    for m in arr(ctx.doc, "materials") {
        let pbr = m.get("pbrMetallicRoughness");
        let sg = m.get("extensions").and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness"));
        let (factor, tex_info) = match (sg, pbr) {
            (Some(sg), _)
                if sg.get("diffuseTexture").is_some() || pbr.and_then(|p| p.get("baseColorTexture")).is_none() =>
            {
                (floats::<4>(sg, "diffuseFactor"), sg.get("diffuseTexture"))
            }
            (_, Some(p)) => (floats::<4>(p, "baseColorFactor"), p.get("baseColorTexture")),
            _ => (None, None),
        };
        let f = factor.unwrap_or([1.0; 4]);
        let (texture, tex_coord, transform) = match tex_info {
            Some(t) => texture_ref(ctx, t, &mut cache),
            None => (None, 0, None),
        };
        mats.push(Material {
            name: m.get("name").and_then(Value::as_str).unwrap_or("material").to_string(),
            color: [f[0] as f32, f[1] as f32, f[2] as f32, f[3] as f32],
            texture,
            normal_map: None,
        });
        infos.push(GltfMat { tex_coord, transform });
    }
    // Matériau par défaut (primitives sans matériau).
    mats.push(Material::default());
    infos.push(GltfMat { tex_coord: 0, transform: None });
    (mats, infos)
}

/// Données lues pour une primitive avant de l'ajouter au maillage.
struct Prim {
    positions: Vec<[f64; 3]>,
    uv: Option<Vec<[f32; 2]>>,
    colors: Option<Vec<[f32; 3]>>,
    tris: Vec<[u32; 3]>,
}

fn read_primitive(ctx: &Ctx, prim: &Value, world: &Mat4, mats: &[GltfMat], out: &mut PolyMesh) -> Result<()> {
    let mode = num(prim, "mode").unwrap_or(4);
    if !(4..=6).contains(&mode) {
        return Ok(()); // points ou lignes : pas de surface
    }
    let mat_index = num(prim, "material").filter(|&m| m < mats.len() - 1).unwrap_or(mats.len() - 1);
    let info = &mats[mat_index];
    let uv_name = format!("TEXCOORD_{}", info.tex_coord);

    let p = if let Some(draco) = prim.get("extensions").and_then(|e| e.get("KHR_draco_mesh_compression")) {
        read_draco(ctx, draco, &uv_name)?
    } else {
        let attrs = prim.get("attributes");
        let Some(pi) = attrs.and_then(|a| num(a, "POSITION")) else { return Ok(()) };
        let (pos, nc) = ctx.read_accessor(pi)?;
        if nc != 3 {
            bail!("positions qui ne sont pas en 3D");
        }
        let positions: Vec<[f64; 3]> = pos.chunks_exact(3).map(|p| [p[0], p[1], p[2]]).collect();
        let count = positions.len() as u32;
        let uv = match attrs.and_then(|a| num(a, &uv_name)) {
            Some(ui) => {
                let (v, _) = ctx.read_accessor(ui)?;
                Some(v.chunks_exact(2).map(|t| [t[0] as f32, t[1] as f32]).collect())
            }
            None => None,
        };
        let colors = match attrs.and_then(|a| num(a, "COLOR_0")) {
            Some(ci) => {
                let (v, n) = ctx.read_accessor(ci)?;
                Some(
                    v.chunks_exact(n.max(1))
                        .map(|c| [c[0] as f32, c[1.min(n - 1)] as f32, c[2.min(n - 1)] as f32])
                        .collect(),
                )
            }
            None => None,
        };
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
        let tris = tris.into_iter().filter(|t| t.iter().all(|&v| v < count)).collect();
        Prim { positions, uv, colors, tris }
    };

    // Ajout au maillage commun.
    let base = out.positions.len() as u32;
    out.positions.extend(p.positions.iter().map(|&q| transform(world, q)));
    let n = p.positions.len();
    match &p.colors {
        Some(c) if c.len() == n => {
            out.look.vertex_colors.resize(base as usize, [1.0; 3]);
            out.look.vertex_colors.extend_from_slice(c);
        }
        _ if !out.look.vertex_colors.is_empty() => out.look.vertex_colors.resize(base as usize + n, [1.0; 3]),
        _ => {}
    }
    let uv_at = |v: u32| -> [f32; 2] {
        let Some(uv) = &p.uv else { return [0.0, 0.0] };
        let [u, w] = uv.get(v as usize).copied().unwrap_or([0.0, 0.0]);
        let [u, w] = match info.transform {
            Some(t) => [t[0] * u + t[1] * w + t[2], t[3] * u + t[4] * w + t[5]],
            None => [u, w],
        };
        [u, 1.0 - w] // glTF : v vers le bas ; ici : v vers le haut (OBJ / Blender)
    };
    if p.uv.is_some() && out.look.face_uv.len() < out.faces.len() {
        out.look.face_uv.resize(out.faces.len(), vec![[0.0, 0.0]; 3]);
    }
    for t in &p.tris {
        out.faces.push(vec![t[0] + base, t[1] + base, t[2] + base]);
        out.look.face_material.push(mat_index as u32);
        if p.uv.is_some() || !out.look.face_uv.is_empty() {
            out.look.face_uv.push(t.iter().map(|&v| uv_at(v)).collect());
        }
    }
    Ok(())
}

fn read_draco(ctx: &Ctx, draco: &Value, uv_name: &str) -> Result<Prim> {
    let (data, _) = ctx.buffer_view(num(draco, "bufferView").ok_or_else(|| anyhow!("Draco sans bufferView"))?)?;
    let attr_id = |name: &str| draco.get("attributes").and_then(|a| a.get(name)).and_then(Value::as_u64);
    let uid = attr_id("POSITION").ok_or_else(|| anyhow!("Draco sans attribut POSITION"))?;
    let mut buffer = draco_core::DecoderBuffer::new(data);
    let mut decoder = draco_core::MeshDecoder::new();
    let mut mesh = draco_core::Mesh::new();
    decoder.decode(&mut buffer, &mut mesh).map_err(|e| anyhow!("décodage Draco impossible : {e:?}"))?;
    let np = mesh.num_points();
    let att = mesh.attribute_by_unique_id(uid as u32).ok_or_else(|| anyhow!("attribut Draco POSITION introuvable"))?;
    let positions = att.read_f32s(np, 3).chunks_exact(3).map(|p| [p[0] as f64, p[1] as f64, p[2] as f64]).collect();
    let uv = attr_id(uv_name)
        .and_then(|id| mesh.attribute_by_unique_id(id as u32))
        .map(|a| a.read_f32s(np, 2).chunks_exact(2).map(|t| [t[0], t[1]]).collect());
    let colors = attr_id("COLOR_0").and_then(|id| mesh.attribute_by_unique_id(id as u32)).map(|a| {
        let scale = match a.data_type() {
            draco_core::DataType::Uint8 => 1.0 / 255.0,
            draco_core::DataType::Uint16 => 1.0 / 65535.0,
            _ => 1.0,
        };
        let nc = (a.num_components() as usize).max(1);
        a.read_f32s(np, nc)
            .chunks_exact(nc)
            .map(|c| [c[0] * scale, c[1.min(nc - 1)] * scale, c[2.min(nc - 1)] * scale])
            .collect()
    });
    let tris = mesh.faces().iter().map(|f| [f[0].0, f[1].0, f[2].0]).collect();
    Ok(Prim { positions, uv, colors, tris })
}

/// Écrit un GLB. Le glTF ne connaît que les triangles : les quads sont coupés en deux
/// le long d'une diagonale (dans Blender, « Triangles en quadrilatères » / Alt+J les recompose).
pub fn save_glb(path: &Path, mesh: &PolyMesh) -> Result<()> {
    let mut bin: Vec<u8> = Vec::new();
    let mut views: Vec<serde_json::Value> = Vec::new();
    let mut accessors: Vec<serde_json::Value> = Vec::new();
    // Ajoute un bloc de données au tampon binaire et renvoie l'indice de sa vue.
    let mut push_view = |bin: &mut Vec<u8>, data: &[u8], target: Option<u32>| -> usize {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let mut v = serde_json::json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": data.len()});
        if let Some(t) = target {
            v["target"] = t.into();
        }
        bin.extend_from_slice(data);
        views.push(v);
        views.len() - 1
    };
    let f32s = |v: &mut Vec<u8>, xs: &[f32]| xs.iter().for_each(|x| v.extend_from_slice(&x.to_le_bytes()));

    let mut primitives = Vec::new();
    let mut materials = Vec::new();
    let mut textures = Vec::new();
    let mut images = Vec::new();
    match super::textured(mesh) {
        None => {
            let tri = mesh.triangulate();
            let mut pos = Vec::new();
            for p in &tri.positions {
                f32s(&mut pos, &[p.x as f32, p.y as f32, p.z as f32]);
            }
            let idx: Vec<u8> = tri.tris.iter().flatten().flat_map(|i| i.to_le_bytes()).collect();
            let (lo, hi) = bbox(&tri.positions);
            let pv = push_view(&mut bin, &pos, Some(34962));
            let iv = push_view(&mut bin, &idx, Some(34963));
            accessors.push(serde_json::json!({"bufferView": pv, "componentType": 5126, "count": tri.positions.len(), "type": "VEC3",
                "min": [lo.x as f32, lo.y as f32, lo.z as f32], "max": [hi.x as f32, hi.y as f32, hi.z as f32]}));
            accessors.push(serde_json::json!({"bufferView": iv, "componentType": 5125, "count": tri.tris.len() * 3, "type": "SCALAR"}));
            primitives.push(serde_json::json!({"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}));
        }
        Some(t) => {
            let normals = mesh.vertex_normals();
            // Un sommet glTF = (position, UV) : on duplique les sommets sur les coutures UV.
            for (mi, m) in t.materials.iter().enumerate() {
                let mut ids: crate::math::HashMap<(u32, [u32; 2]), u32> = Default::default();
                let (mut pos, mut nor, mut uv, mut idx) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                let mut count = 0u32;
                let mut n_idx = 0usize;
                for (fi, f) in mesh.faces.iter().enumerate() {
                    if t.face_material[fi] as usize != mi {
                        continue;
                    }
                    let corner: Vec<u32> = f
                        .iter()
                        .zip(&t.uv[fi])
                        .map(|(&v, q)| {
                            *ids.entry((v, [q[0].to_bits(), q[1].to_bits()])).or_insert_with(|| {
                                let p = mesh.positions[v as usize];
                                let p = [p.x as f32, p.y as f32, p.z as f32];
                                for d in 0..3 {
                                    lo[d] = lo[d].min(p[d]);
                                    hi[d] = hi[d].max(p[d]);
                                }
                                let n = normals[v as usize];
                                f32s(&mut pos, &p);
                                f32s(&mut nor, &[n.x as f32, n.y as f32, n.z as f32]);
                                // glTF : v = 0 en haut de l'image.
                                f32s(&mut uv, &[q[0], 1.0 - q[1]]);
                                count += 1;
                                count - 1
                            })
                        })
                        .collect();
                    for k in 1..corner.len().saturating_sub(1) {
                        for i in [corner[0], corner[k], corner[k + 1]] {
                            idx.extend_from_slice(&i.to_le_bytes());
                        }
                        n_idx += 3;
                    }
                }
                if n_idx == 0 {
                    continue;
                }
                let a = accessors.len();
                let pv = push_view(&mut bin, &pos, Some(34962));
                accessors.push(serde_json::json!({"bufferView": pv, "componentType": 5126, "count": count, "type": "VEC3", "min": lo, "max": hi}));
                let nv = push_view(&mut bin, &nor, Some(34962));
                accessors
                    .push(serde_json::json!({"bufferView": nv, "componentType": 5126, "count": count, "type": "VEC3"}));
                let uvv = push_view(&mut bin, &uv, Some(34962));
                accessors.push(
                    serde_json::json!({"bufferView": uvv, "componentType": 5126, "count": count, "type": "VEC2"}),
                );
                let iv = push_view(&mut bin, &idx, Some(34963));
                accessors.push(
                    serde_json::json!({"bufferView": iv, "componentType": 5125, "count": n_idx, "type": "SCALAR"}),
                );

                let mut pbr =
                    serde_json::json!({"baseColorFactor": m.color, "metallicFactor": 0.0, "roughnessFactor": 1.0});
                let mut mat = serde_json::json!({"name": m.name, "doubleSided": false});
                let mut add_image = |img: &crate::mesh::Image, bin: &mut Vec<u8>| -> Result<usize> {
                    let png = crate::texture::encode_png(img)?;
                    let v = push_view(bin, &png, None);
                    images.push(serde_json::json!({"bufferView": v, "mimeType": "image/png"}));
                    textures.push(serde_json::json!({"sampler": 0, "source": images.len() - 1}));
                    Ok(textures.len() - 1)
                };
                if let Some(img) = &m.texture {
                    pbr["baseColorTexture"] = serde_json::json!({"index": add_image(img, &mut bin)?});
                }
                if let Some(img) = &m.normal_map {
                    mat["normalTexture"] = serde_json::json!({"index": add_image(img, &mut bin)?});
                }
                mat["pbrMetallicRoughness"] = pbr;
                materials.push(mat);
                primitives.push(serde_json::json!({
                    "attributes": {"POSITION": a, "NORMAL": a + 1, "TEXCOORD_0": a + 2},
                    "indices": a + 3, "mode": 4, "material": materials.len() - 1
                }));
            }
        }
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let mut json = serde_json::json!({
        "asset": {"version": "2.0", "generator": "remesh"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "remesh"}],
        "meshes": [{"name": "remesh", "primitives": primitives}],
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": bin.len()}]
    });
    if !materials.is_empty() {
        json["materials"] = materials.into();
    }
    if !images.is_empty() {
        json["images"] = images.into();
        json["textures"] = textures.into();
        // Filtrage linéaire + mipmaps, répétition.
        json["samplers"] = serde_json::json!([{"magFilter": 9729, "minFilter": 9987}]);
    }
    let mut js = serde_json::to_vec(&json)?;
    while !js.len().is_multiple_of(4) {
        js.push(b' ');
    }
    let total = 12 + 8 + js.len() + 8 + bin.len();
    let mut f = std::io::BufWriter::new(
        std::fs::File::create(path).with_context(|| format!("impossible de créer {}", file_name(path)))?,
    );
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
