//! Finition : lissage tangentiel des quads puis re-projection sur la surface
//! d'origine, pour que le résultat colle au scan tout en ayant des quads réguliers.

use crate::math::HashMap;
use crate::math::{Vec3, edge_key};
use crate::mesh::{PolyMesh, TriMesh};
use rayon::prelude::*;

/// Grille régulière qui accélère la recherche du point le plus proche sur la surface.
pub struct TriGrid<'a> {
    mesh: &'a TriMesh,
    lo: Vec3,
    cell: f64,
    dims: [i64; 3],
    start: Vec<u32>,
    items: Vec<u32>,
}

impl<'a> TriGrid<'a> {
    pub fn new(mesh: &'a TriMesh) -> Self {
        let (lo, hi) = mesh.bbox();
        let ext = hi - lo;
        let area = mesh.surface_area().max(1e-30);
        let mut cell = (area / mesh.tris.len().max(1) as f64).sqrt() * 2.0;
        cell = cell.max(ext.norm() * 1e-4).max(1e-12);
        let dims_for =
            |c: f64| -> [i64; 3] { [(ext.x / c) as i64 + 1, (ext.y / c) as i64 + 1, (ext.z / c) as i64 + 1] };
        while dims_for(cell).iter().product::<i64>() > 16_000_000 {
            cell *= 1.5;
        }
        let dims = dims_for(cell);
        let ncell = dims.iter().product::<i64>() as usize;
        let cidx = |p: Vec3| -> [i64; 3] {
            let r = (p - lo) / cell;
            [(r.x as i64).clamp(0, dims[0] - 1), (r.y as i64).clamp(0, dims[1] - 1), (r.z as i64).clamp(0, dims[2] - 1)]
        };
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for (ti, t) in mesh.tris.iter().enumerate() {
            let (a, b, c) =
                (mesh.positions[t[0] as usize], mesh.positions[t[1] as usize], mesh.positions[t[2] as usize]);
            let (l, h) = (cidx(a.min(b).min(c)), cidx(a.max(b).max(c)));
            for x in l[0]..=h[0] {
                for y in l[1]..=h[1] {
                    for z in l[2]..=h[2] {
                        pairs.push((((x * dims[1] + y) * dims[2] + z) as u32, ti as u32));
                    }
                }
            }
        }
        pairs.par_sort_unstable();
        let mut start = vec![0u32; ncell + 1];
        for &(c, _) in &pairs {
            start[c as usize + 1] += 1;
        }
        for i in 0..ncell {
            start[i + 1] += start[i];
        }
        let items = pairs.into_iter().map(|x| x.1).collect();
        TriGrid { mesh, lo, cell, dims, start, items }
    }

    /// Point de la surface le plus proche de `p`.
    pub fn closest(&self, p: Vec3) -> Vec3 {
        self.closest_tri(p, None).map(|x| x.1).unwrap_or(p)
    }

    /// Triangle et point de la surface les plus proches de `p`. Avec `facing`, on ignore
    /// les triangles tournés dans l'autre sens (utile pour ne pas « traverser » une
    /// paroi fine, comme une oreille).
    pub fn closest_tri(&self, p: Vec3, facing: Option<Vec3>) -> Option<(u32, Vec3)> {
        let r = (p - self.lo) / self.cell;
        let c = [
            (r.x.floor() as i64).clamp(0, self.dims[0] - 1),
            (r.y.floor() as i64).clamp(0, self.dims[1] - 1),
            (r.z.floor() as i64).clamp(0, self.dims[2] - 1),
        ];
        let mut best: (f64, Option<(u32, Vec3)>) = (f64::INFINITY, None);
        let maxr = *self.dims.iter().max().unwrap();
        for ring in 0..=maxr {
            for x in (c[0] - ring).max(0)..=(c[0] + ring).min(self.dims[0] - 1) {
                for y in (c[1] - ring).max(0)..=(c[1] + ring).min(self.dims[1] - 1) {
                    for z in (c[2] - ring).max(0)..=(c[2] + ring).min(self.dims[2] - 1) {
                        let on_shell = (x - c[0]).abs() == ring || (y - c[1]).abs() == ring || (z - c[2]).abs() == ring;
                        if !on_shell {
                            continue;
                        }
                        let ci = ((x * self.dims[1] + y) * self.dims[2] + z) as usize;
                        for &ti in &self.items[self.start[ci] as usize..self.start[ci + 1] as usize] {
                            let t = self.mesh.tris[ti as usize];
                            let (a, b, cc) = (
                                self.mesh.positions[t[0] as usize],
                                self.mesh.positions[t[1] as usize],
                                self.mesh.positions[t[2] as usize],
                            );
                            if let Some(n) = facing
                                && (b - a).cross(cc - a).dot(n) < 0.0
                            {
                                continue;
                            }
                            let q = closest_on_triangle(p, a, b, cc);
                            let d = (q - p).norm2();
                            if d < best.0 {
                                best = (d, Some((ti, q)));
                            }
                        }
                    }
                }
            }
            // Les cellules pas encore visitées sont hors du cube exploré : elles sont au moins
            // à la distance entre p et la face la plus proche de ce cube.
            let mut lim = f64::INFINITY;
            for (d, rd) in [r.x, r.y, r.z].into_iter().enumerate() {
                let (a, b) = ((c[d] - ring) as f64, (c[d] + ring + 1) as f64);
                if c[d] - ring > 0 {
                    lim = lim.min(rd - a);
                }
                if c[d] + ring + 1 < self.dims[d] {
                    lim = lim.min(b - rd);
                }
            }
            let lim = lim.max(0.0) * self.cell;
            if best.0 <= lim * lim {
                break;
            }
        }
        best.1
    }
}

/// Point le plus proche sur un triangle (Ericson, « Real-Time Collision Detection »).
pub fn closest_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return a + ab * (d1 / (d1 - d3));
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return a + ac * (d2 / (d2 - d6));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
    }
    let denom = 1.0 / (va + vb + vc);
    a + ab * (vb * denom) + ac * (vc * denom)
}

fn poly_normals(m: &PolyMesh) -> Vec<Vec3> {
    let mut n = vec![Vec3::ZERO; m.positions.len()];
    for f in &m.faces {
        let k = f.len();
        let mut fn_ = Vec3::ZERO;
        for e in 0..k {
            fn_ += m.positions[f[e] as usize].cross(m.positions[f[(e + 1) % k] as usize]);
        }
        for &v in f {
            n[v as usize] += fn_;
        }
    }
    n.into_iter().map(|v| v.normalized()).collect()
}

/// Lisse les sommets dans le plan tangent puis les recolle sur la surface d'origine.
pub fn relax_and_project(m: &mut PolyMesh, grid: &TriGrid, iterations: usize) {
    let nv = m.positions.len();
    let mut nb: Vec<Vec<u32>> = vec![Vec::new(); nv];
    let mut ecount: HashMap<u64, u32> = HashMap::default();
    for f in &m.faces {
        let k = f.len();
        for e in 0..k {
            let (a, b) = (f[e], f[(e + 1) % k]);
            let c = ecount.entry(edge_key(a, b)).or_insert(0);
            *c += 1;
            if *c == 1 {
                nb[a as usize].push(b);
                nb[b as usize].push(a);
            }
        }
    }
    let mut boundary = vec![false; nv];
    for (&k, &c) in &ecount {
        if c == 1 {
            boundary[(k >> 32) as usize] = true;
            boundary[(k & 0xffff_ffff) as usize] = true;
        }
    }
    for _ in 0..iterations {
        let n = poly_normals(m);
        let pos = &m.positions;
        let newp: Vec<Vec3> = (0..nv)
            .into_par_iter()
            .map(|i| {
                let p = pos[i];
                let target = if boundary[i] || nb[i].is_empty() {
                    p
                } else {
                    let avg = nb[i].iter().fold(Vec3::ZERO, |s, &j| s + pos[j as usize]) / nb[i].len() as f64;
                    p + (avg - p).project_plane(n[i]) * 0.5
                };
                grid.closest(target)
            })
            .collect();
        m.positions = newp;
    }
    if iterations == 0 {
        m.positions = m.positions.par_iter().map(|&p| grid.closest(p)).collect();
    }
}
