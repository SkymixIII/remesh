//! Dépliage UV automatique du maillage remaillé (dans l'esprit du « Smart UV Project »
//! de Blender) : on découpe la surface en îlots presque plats, on projette chaque îlot
//! sur un plan, puis on range les îlots dans le carré [0, 1] x [0, 1].

use crate::math::{HashMap, Vec3, edge_key};
use crate::mesh::PolyMesh;
use std::collections::VecDeque;

/// Angle maximal entre la normale d'une face et la direction de projection de son îlot.
const ANGLE_LIMIT_DEG: f64 = 50.0;

struct Chart {
    faces: Vec<usize>,
    /// UV (en unités du monde, avant rangement) de chaque coin de chaque face de l'îlot.
    uv: Vec<Vec<[f64; 2]>>,
    min: [f64; 2],
    size: [f64; 2],
}

/// Calcule des UV pour chaque coin de chaque face. `padding_px` est la marge entre îlots
/// en pixels pour une texture de côté `texture_size`.
pub fn unwrap(mesh: &PolyMesh, texture_size: u32, padding_px: f64) -> Vec<Vec<[f32; 2]>> {
    let nf = mesh.faces.len();
    let p = |v: u32| mesh.positions[v as usize];
    let normals: Vec<Vec3> = mesh
        .faces
        .iter()
        .map(|f| {
            let k = f.len();
            let mut n = Vec3::ZERO;
            for e in 0..k {
                n += p(f[e]).cross(p(f[(e + 1) % k]));
            }
            n.normalized()
        })
        .collect();
    let mut edge_faces: HashMap<u64, Vec<u32>> = HashMap::default();
    for (fi, f) in mesh.faces.iter().enumerate() {
        for e in 0..f.len() {
            edge_faces.entry(edge_key(f[e], f[(e + 1) % f.len()])).or_default().push(fi as u32);
        }
    }

    // 1. Îlots : croissance de région autour d'une face « graine ».
    let cos_limit = ANGLE_LIMIT_DEG.to_radians().cos();
    let mut chart_of = vec![usize::MAX; nf];
    let mut charts: Vec<Chart> = Vec::new();
    for seed in 0..nf {
        if chart_of[seed] != usize::MAX {
            continue;
        }
        let dir = if normals[seed] == Vec3::ZERO { Vec3::new(0.0, 1.0, 0.0) } else { normals[seed] };
        let ci = charts.len();
        let mut faces = vec![seed];
        chart_of[seed] = ci;
        let mut queue = VecDeque::from([seed]);
        while let Some(fi) = queue.pop_front() {
            let f = &mesh.faces[fi];
            for e in 0..f.len() {
                for &nj in &edge_faces[&edge_key(f[e], f[(e + 1) % f.len()])] {
                    let nj = nj as usize;
                    if chart_of[nj] == usize::MAX && normals[nj].dot(dir) > cos_limit {
                        chart_of[nj] = ci;
                        faces.push(nj);
                        queue.push_back(nj);
                    }
                }
            }
        }
        // 2. Projection sur le plan perpendiculaire à la direction de la graine,
        //    puis rotation qui minimise la boîte englobante.
        let e1 = dir.any_orthogonal();
        let e2 = dir.cross(e1);
        let flat: Vec<Vec<[f64; 2]>> =
            faces.iter().map(|&fi| mesh.faces[fi].iter().map(|&v| [p(v).dot(e1), p(v).dot(e2)]).collect()).collect();
        let mut best = (f64::INFINITY, 0.0);
        for k in 0..24 {
            let a = k as f64 * std::f64::consts::FRAC_PI_2 / 24.0;
            let (c, s) = (a.cos(), a.sin());
            let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
            for q in flat.iter().flatten() {
                let r = [c * q[0] - s * q[1], s * q[0] + c * q[1]];
                for d in 0..2 {
                    lo[d] = lo[d].min(r[d]);
                    hi[d] = hi[d].max(r[d]);
                }
            }
            let area = (hi[0] - lo[0]) * (hi[1] - lo[1]);
            if area < best.0 {
                best = (area, a);
            }
        }
        let (c, s) = (best.1.cos(), best.1.sin());
        let uv: Vec<Vec<[f64; 2]>> =
            flat.iter().map(|f| f.iter().map(|q| [c * q[0] - s * q[1], s * q[0] + c * q[1]]).collect()).collect();
        let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for q in uv.iter().flatten() {
            for d in 0..2 {
                lo[d] = lo[d].min(q[d]);
                hi[d] = hi[d].max(q[d]);
            }
        }
        // Les îlots plus hauts que larges sont couchés : le rangement en étagères est meilleur.
        let (uv, lo, size) = if hi[1] - lo[1] > hi[0] - lo[0] {
            let uv = uv.into_iter().map(|f| f.into_iter().map(|q| [q[1], -q[0]]).collect()).collect();
            (uv, [lo[1], -hi[0]], [hi[1] - lo[1], hi[0] - lo[0]])
        } else {
            (uv, lo, [hi[0] - lo[0], hi[1] - lo[1]])
        };
        charts.push(Chart { faces, uv, min: lo, size });
    }

    // 3. Rangement en étagères. La marge dépend de l'échelle finale : on itère.
    let total: f64 = charts.iter().map(|c| c.size[0].max(1e-12) * c.size[1].max(1e-12)).sum();
    let mut side = total.sqrt() * 1.3;
    let mut order: Vec<usize> = (0..charts.len()).collect();
    order.sort_by(|&a, &b| charts[b].size[1].total_cmp(&charts[a].size[1]));
    let mut placement = vec![[0.0f64; 2]; charts.len()];
    for _ in 0..3 {
        let pad = padding_px / texture_size as f64 * side;
        let padded_area: f64 = charts.iter().map(|c| (c.size[0] + pad) * (c.size[1] + pad)).sum();
        let mut best: Option<(f64, Vec<[f64; 2]>)> = None;
        for f in [0.9, 1.0, 1.1, 1.2, 1.35] {
            let width = padded_area.sqrt() * f;
            let width = width.max(charts.iter().map(|c| c.size[0] + pad).fold(0.0, f64::max));
            let mut pos = vec![[0.0; 2]; charts.len()];
            let (mut x, mut y, mut shelf_h) = (0.0, 0.0, 0.0);
            for &ci in &order {
                let (w, h) = (charts[ci].size[0] + pad, charts[ci].size[1] + pad);
                if x + w > width && x > 0.0 {
                    x = 0.0;
                    y += shelf_h;
                    shelf_h = 0.0;
                }
                pos[ci] = [x + pad * 0.5, y + pad * 0.5];
                x += w;
                shelf_h = f64::max(shelf_h, h);
            }
            let s = width.max(y + shelf_h);
            if best.as_ref().is_none_or(|b| s < b.0) {
                best = Some((s, pos));
            }
        }
        let (s, pos) = best.unwrap();
        side = s;
        placement = pos;
    }

    // 4. UV finales dans [0, 1].
    let mut out = vec![Vec::new(); nf];
    for (ci, c) in charts.iter().enumerate() {
        for (k, &fi) in c.faces.iter().enumerate() {
            out[fi] = c.uv[k]
                .iter()
                .map(|q| {
                    [
                        ((q[0] - c.min[0] + placement[ci][0]) / side) as f32,
                        ((q[1] - c.min[1] + placement[ci][1]) / side) as f32,
                    ]
                })
                .collect();
        }
    }
    out
}
