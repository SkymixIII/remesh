//! Transfert de l'apparence du scan d'origine vers le maillage remaillé (« bake ») :
//! pour chaque pixel de la nouvelle texture, on retrouve le point 3D correspondant sur
//! le nouveau maillage, on cherche le point le plus proche sur le scan d'origine et on
//! y lit la couleur (texture x couleur du matériau x couleur de sommet). En option, on
//! calcule aussi une carte de normales qui rend les petits détails perdus au remaillage.

use crate::math::{HashMap, Vec3};
use crate::mesh::{Image, Image16, PolyMesh, TriMesh};
use crate::project::TriGrid;
use crate::texture::{sample_linear, to_srgb};
use bevy_mikktspace::{Geometry, TangentSpace, generate_tangents};
use rayon::prelude::*;

pub struct BakeOptions {
    pub size: u32,
    pub normal_map: bool,
}

pub struct Baked {
    pub color: Image,
    pub normal: Option<Image16>,
}

/// Le scan d'origine, découpé en triangles, avec ce qu'il faut pour lire sa couleur.
struct Source {
    tri: TriMesh,
    /// UV de chaque coin de chaque triangle (si la face d'origine en avait).
    uv: Vec<Option<[[f32; 2]; 3]>>,
    mat: Vec<u32>,
    /// Normales lissées par sommet (sommets soudés par position pour éviter les coutures).
    normals: Vec<Vec3>,
}

impl Source {
    fn new(m: &PolyMesh) -> Self {
        let mut tris = Vec::new();
        let mut uv = Vec::new();
        let mut mat = Vec::new();
        for (fi, f) in m.faces.iter().enumerate() {
            let fuv = m.look.face_uv.get(fi).filter(|u| u.len() == f.len());
            let fm = m.look.face_material.get(fi).copied().unwrap_or(0);
            for k in 1..f.len().saturating_sub(1) {
                tris.push([f[0], f[k], f[k + 1]]);
                uv.push(fuv.map(|u| [u[0], u[k], u[k + 1]]));
                mat.push(fm);
            }
        }
        let tri = TriMesh { positions: m.positions.clone(), tris };
        // Normales : on soude les sommets confondus (les scans sont souvent coupés aux coutures UV).
        let (lo, hi) = crate::mesh::bbox(&tri.positions);
        let q = ((hi - lo).norm() * 1e-6).max(1e-12);
        let mut ids: HashMap<[i64; 3], u32> = HashMap::default();
        let weld: Vec<u32> = tri
            .positions
            .iter()
            .map(|p| {
                let k = [(p.x / q).round() as i64, (p.y / q).round() as i64, (p.z / q).round() as i64];
                let n = ids.len() as u32;
                *ids.entry(k).or_insert(n)
            })
            .collect();
        let mut acc = vec![Vec3::ZERO; ids.len()];
        for t in &tri.tris {
            let [a, b, c] = t.map(|i| tri.positions[i as usize]);
            let n = (b - a).cross(c - a);
            for &i in t {
                acc[weld[i as usize] as usize] += n;
            }
        }
        let normals = weld.iter().map(|&w| acc[w as usize].normalized()).collect();
        Source { tri, uv, mat, normals }
    }
}

/// Coordonnées barycentriques de `p` dans le triangle (a, b, c).
fn barycentric(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> [f64; 3] {
    let (v0, v1, v2) = (b - a, c - a, p - a);
    let (d00, d01, d11) = (v0.dot(v0), v0.dot(v1), v1.dot(v1));
    let (d20, d21) = (v2.dot(v0), v2.dot(v1));
    let den = d00 * d11 - d01 * d01;
    if den.abs() < 1e-30 {
        return [1.0, 0.0, 0.0];
    }
    let v = (d11 * d20 - d01 * d21) / den;
    let w = (d00 * d21 - d01 * d20) / den;
    [1.0 - v - w, v, w]
}

/// Tangentes MikkTSpace par coin de face, calculées comme le feront Blender et les moteurs.
struct Tangents<'a> {
    mesh: &'a PolyMesh,
    uv: &'a [Vec<[f32; 2]>],
    normals: &'a [Vec<Vec3>],
    out: Vec<Vec<[f32; 4]>>,
}

impl Geometry for Tangents<'_> {
    fn num_faces(&self) -> usize {
        self.mesh.faces.len()
    }
    fn num_vertices_of_face(&self, face: usize) -> usize {
        self.mesh.faces[face].len()
    }
    fn position(&self, face: usize, vert: usize) -> [f32; 3] {
        let p = self.mesh.positions[self.mesh.faces[face][vert] as usize];
        [p.x as f32, p.y as f32, p.z as f32]
    }
    fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
        let n = self.normals[face][vert];
        [n.x as f32, n.y as f32, n.z as f32]
    }
    fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
        self.uv[face][vert]
    }
    fn set_tangent(&mut self, t: Option<TangentSpace>, face: usize, vert: usize) {
        self.out[face][vert] = t.map(|t| t.tangent_encoded()).unwrap_or([1.0, 0.0, 0.0, 1.0]);
    }
}

pub fn corner_tangents(mesh: &PolyMesh, uv: &[Vec<[f32; 2]>], normals: &[Vec<Vec3>]) -> Vec<Vec<[f32; 4]>> {
    let out = mesh.faces.iter().map(|f| vec![[1.0, 0.0, 0.0, 1.0]; f.len()]).collect();
    let mut g = Tangents { mesh, uv, normals, out };
    let _ = generate_tangents(&mut g);
    g.out
}

/// Un pixel calculé : indice, couleur linéaire, normale en espace tangent.
type Texel = (u32, [f32; 3], [f32; 3]);

/// Calcule la texture de couleur (et la carte de normales) de `target`, dont les UV
/// sont `uv`, à partir de l'apparence de `source`.
pub fn bake(source: &PolyMesh, target: &PolyMesh, uv: &[Vec<[f32; 2]>], opts: &BakeOptions) -> Baked {
    let src = Source::new(source);
    let grid = TriGrid::new(&src.tri);
    let normals = target.corner_normals();
    let tangents = if opts.normal_map { corner_tangents(target, uv, &normals) } else { Vec::new() };
    let size = opts.size as usize;
    let look = &source.look;
    let has_vc = look.vertex_colors.len() == source.positions.len();

    // Couleur (linéaire) et normale lissée du scan au point le plus proche de `p`.
    let probe = |p: Vec3, n: Vec3| -> Option<([f32; 3], Vec3)> {
        let (ti, q) = grid.closest_tri(p, Some(n)).or_else(|| grid.closest_tri(p, None))?;
        let t = src.tri.tris[ti as usize];
        let [a, b, c] = t.map(|i| src.tri.positions[i as usize]);
        let w = barycentric(q, a, b, c).map(|x| x.clamp(0.0, 1.0));
        let mut col = [1.0f32; 3];
        let m = look.materials.get(src.mat[ti as usize] as usize);
        if let Some(m) = m {
            col.copy_from_slice(&m.color[..3]);
            if let (Some(tex), Some(tuv)) = (&m.texture, src.uv[ti as usize]) {
                let u = (tuv[0][0] as f64 * w[0] + tuv[1][0] as f64 * w[1] + tuv[2][0] as f64 * w[2]) as f32;
                let v = (tuv[0][1] as f64 * w[0] + tuv[1][1] as f64 * w[1] + tuv[2][1] as f64 * w[2]) as f32;
                let s = sample_linear(tex, u, v);
                for (c, s) in col.iter_mut().zip(s) {
                    *c *= s;
                }
            }
        }
        if has_vc {
            for (k, c) in col.iter_mut().enumerate() {
                let vc: f64 = (0..3).map(|j| look.vertex_colors[t[j] as usize][k] as f64 * w[j]).sum();
                *c *= vc as f32;
            }
        }
        let sn =
            (src.normals[t[0] as usize] * w[0] + src.normals[t[1] as usize] * w[1] + src.normals[t[2] as usize] * w[2])
                .normalized();
        Some((col, sn))
    };

    let texels: Vec<Texel> = target
        .faces
        .par_iter()
        .enumerate()
        .flat_map_iter(|(fi, f)| {
            let mut out = Vec::new();
            for k in 1..f.len().saturating_sub(1) {
                let corners = [0, k, k + 1];
                let tuv =
                    corners.map(|c| [uv[fi][c][0] as f64 * size as f64, (1.0 - uv[fi][c][1] as f64) * size as f64]);
                let area = (tuv[1][0] - tuv[0][0]) * (tuv[2][1] - tuv[0][1])
                    - (tuv[2][0] - tuv[0][0]) * (tuv[1][1] - tuv[0][1]);
                if area.abs() < 1e-12 {
                    continue;
                }
                let x0 = tuv.iter().map(|q| q[0]).fold(f64::INFINITY, f64::min).floor().max(0.0) as usize;
                let x1 = (tuv.iter().map(|q| q[0]).fold(f64::NEG_INFINITY, f64::max).ceil() as usize).min(size);
                let y0 = tuv.iter().map(|q| q[1]).fold(f64::INFINITY, f64::min).floor().max(0.0) as usize;
                let y1 = (tuv.iter().map(|q| q[1]).fold(f64::NEG_INFINITY, f64::max).ceil() as usize).min(size);
                // Tolérance d'un demi-pixel environ : les bords des îlots sont bien couverts.
                let eps = 0.5 / (area.abs().sqrt()).max(1.0);
                for y in y0..y1 {
                    for x in x0..x1 {
                        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                        let edge = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0]);
                        let w = [edge(tuv[1], tuv[2]) / area, edge(tuv[2], tuv[0]) / area, edge(tuv[0], tuv[1]) / area];
                        if w.iter().any(|&x| x < -eps) {
                            continue;
                        }
                        let vid = corners.map(|c| f[c] as usize);
                        let p = (0..3).fold(Vec3::ZERO, |s, j| s + target.positions[vid[j]] * w[j]);
                        let n = (0..3).fold(Vec3::ZERO, |s, j| s + normals[fi][corners[j]] * w[j]).normalized();
                        let Some((col, sn)) = probe(p, n) else { continue };
                        let mut tn = [0.5, 0.5, 1.0];
                        if opts.normal_map {
                            let t4 = corners.map(|c| tangents[fi][c]);
                            let mut t = Vec3::ZERO;
                            for j in 0..3 {
                                t += Vec3::new(t4[j][0] as f64, t4[j][1] as f64, t4[j][2] as f64) * w[j];
                            }
                            let t = (t - n * t.dot(n)).normalized();
                            let b = n.cross(t) * t4[0][3] as f64;
                            let v = Vec3::new(sn.dot(t), sn.dot(b), sn.dot(n).max(0.05)).normalized();
                            tn = [(v.x * 0.5 + 0.5) as f32, (v.y * 0.5 + 0.5) as f32, (v.z * 0.5 + 0.5) as f32];
                        }
                        out.push(((y * size + x) as u32, col, tn));
                    }
                }
            }
            out
        })
        .collect();

    // Remplissage : couleur des pixels couverts, puis on étend les bords des îlots
    // (sinon on voit des liserés aux coutures avec le mipmapping).
    let mut col = vec![[0.0f32; 3]; size * size];
    let mut nor = vec![[0.5f32, 0.5, 1.0]; size * size];
    let mut filled = vec![false; size * size];
    for &(i, c, n) in &texels {
        col[i as usize] = c;
        nor[i as usize] = n;
        filled[i as usize] = true;
    }
    drop(texels);
    let mut frontier: Vec<usize> = Vec::new();
    for _ in 0..16 {
        frontier.clear();
        for y in 0..size {
            for x in 0..size {
                let i = y * size + x;
                if filled[i] {
                    continue;
                }
                let nb = [
                    (x > 0, i.wrapping_sub(1)),
                    (x + 1 < size, i + 1),
                    (y > 0, i.wrapping_sub(size)),
                    (y + 1 < size, i + size),
                ];
                if nb.iter().any(|&(ok, j)| ok && filled[j]) {
                    frontier.push(i);
                }
            }
        }
        if frontier.is_empty() {
            break;
        }
        let updates: Vec<(usize, [f32; 3], [f32; 3])> = frontier
            .iter()
            .map(|&i| {
                let (x, y) = (i % size, i / size);
                let nb = [
                    (x > 0, i.wrapping_sub(1)),
                    (x + 1 < size, i + 1),
                    (y > 0, i.wrapping_sub(size)),
                    (y + 1 < size, i + size),
                ];
                let (mut c, mut n, mut k) = ([0.0f32; 3], [0.0f32; 3], 0.0f32);
                for &(ok, j) in &nb {
                    if ok && filled[j] {
                        for d in 0..3 {
                            c[d] += col[j][d];
                            n[d] += nor[j][d];
                        }
                        k += 1.0;
                    }
                }
                (i, c.map(|v| v / k), n.map(|v| v / k))
            })
            .collect();
        for (i, c, n) in updates {
            col[i] = c;
            nor[i] = n;
            filled[i] = true;
        }
    }
    // Le reste (hors îlots) prend la couleur moyenne : la texture se compresse mieux.
    let (mut mean, mut k) = ([0.0f64; 3], 0.0);
    for (c, &f) in col.iter().zip(&filled) {
        if f {
            for d in 0..3 {
                mean[d] += c[d] as f64;
            }
            k += 1.0;
        }
    }
    let mean = if k > 0.0 { mean.map(|m| (m / k) as f32) } else { [1.0; 3] };
    // Couleur en 8 bits sRGB avec tramage (dithering) : un dégradé lent tombe sinon sur
    // quelques valeurs entières et forme des bandes. Un bruit d'environ 1/255, invisible,
    // suffit à les casser. Le fond (hors îlots) reste uni pour bien se compresser.
    let mut color = Image::new(opts.size, opts.size);
    for (i, px) in color.pixels_mut().enumerate() {
        let c = if filled[i] { col[i] } else { mean };
        px.0 = [0, 1, 2, 3].map(|k| {
            if k == 3 {
                return 255;
            }
            let d = if filled[i] { dither(i as u32, k as u32) } else { 0.0 };
            (to_srgb(c[k]) * 255.0 + 0.5 + d).clamp(0.0, 255.0) as u8
        });
    }
    // Carte de normales en 16 bits : en 8 bits, les petites variations de normale (une
    // surface lisse, justement) se figent en plages de même valeur, très visibles à l'ombrage.
    let normal = opts.normal_map.then(|| {
        let mut img = Image16::new(opts.size, opts.size);
        for (i, px) in img.pixels_mut().enumerate() {
            let n = if filled[i] { nor[i] } else { [0.5, 0.5, 1.0] };
            px.0 = n.map(|v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16);
        }
        img
    });
    Baked { color, normal }
}

/// Bruit de tramage triangulaire dans [-1, 1] (en unités de 1/255), déterministe :
/// le même pixel donne toujours le même bruit, donc le résultat est reproductible.
fn dither(i: u32, channel: u32) -> f32 {
    let h = |mut x: u32| {
        x ^= x >> 16;
        x = x.wrapping_mul(0x7feb_352d);
        x ^= x >> 15;
        x = x.wrapping_mul(0x846c_a68b);
        x ^ (x >> 16)
    };
    let a = h(i.wrapping_mul(3).wrapping_add(channel));
    let b = h(a ^ 0x9e37_79b9);
    (a >> 8) as f32 / (1 << 24) as f32 + (b >> 8) as f32 / (1 << 24) as f32 - 1.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn dither_is_small_and_centered() {
        let n = 100_000;
        let v: Vec<f32> = (0..n).map(|i| super::dither(i, i % 3)).collect();
        assert!(v.iter().all(|x| x.abs() <= 1.0));
        let mean = v.iter().sum::<f32>() / n as f32;
        assert!(mean.abs() < 0.01, "bruit décentré : {mean}");
    }
}
