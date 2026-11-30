//! Représentations de maillages utilisées par l'outil.

use crate::math::Vec3;

/// Maillage polygonal générique (faces de 3, 4, ... sommets).
#[derive(Clone, Debug, Default)]
pub struct PolyMesh {
    pub positions: Vec<Vec3>,
    pub faces: Vec<Vec<u32>>,
}

/// Maillage triangulaire.
#[derive(Clone, Debug, Default)]
pub struct TriMesh {
    pub positions: Vec<Vec3>,
    pub tris: Vec<[u32; 3]>,
}

impl PolyMesh {
    /// Découpe chaque polygone en triangles (en éventail).
    pub fn triangulate(&self) -> TriMesh {
        let mut tris = Vec::with_capacity(self.faces.len() * 2);
        for f in &self.faces {
            for k in 1..f.len().saturating_sub(1) {
                tris.push([f[0], f[k], f[k + 1]]);
            }
        }
        TriMesh { positions: self.positions.clone(), tris }
    }

    /// Nombre de faces par nombre de côtés : (triangles, quads, autres).
    pub fn face_stats(&self) -> (usize, usize, usize) {
        let (mut t, mut q, mut o) = (0, 0, 0);
        for f in &self.faces {
            match f.len() {
                3 => t += 1,
                4 => q += 1,
                _ => o += 1,
            }
        }
        (t, q, o)
    }
}

impl TriMesh {
    pub fn tri_area(&self, t: &[u32; 3]) -> f64 {
        let (a, b, c) = (self.positions[t[0] as usize], self.positions[t[1] as usize], self.positions[t[2] as usize]);
        0.5 * (b - a).cross(c - a).norm()
    }

    pub fn surface_area(&self) -> f64 {
        self.tris.iter().map(|t| self.tri_area(t)).sum()
    }

    pub fn bbox(&self) -> (Vec3, Vec3) {
        bbox(&self.positions)
    }

    /// Normales par sommet, pondérées par l'aire des triangles.
    pub fn vertex_normals(&self) -> Vec<Vec3> {
        let mut n = vec![Vec3::ZERO; self.positions.len()];
        for t in &self.tris {
            let (a, b, c) =
                (self.positions[t[0] as usize], self.positions[t[1] as usize], self.positions[t[2] as usize]);
            let fnrm = (b - a).cross(c - a); // longueur = 2 x aire
            for &v in t {
                n[v as usize] += fnrm;
            }
        }
        n.into_iter().map(|v| v.normalized()).collect()
    }

    /// Aire "duale" de chaque sommet (1/3 de l'aire des triangles voisins).
    pub fn vertex_areas(&self) -> Vec<f64> {
        let mut a = vec![0.0; self.positions.len()];
        for t in &self.tris {
            let ar = self.tri_area(t) / 3.0;
            for &v in t {
                a[v as usize] += ar;
            }
        }
        a
    }
}

pub fn bbox(p: &[Vec3]) -> (Vec3, Vec3) {
    let mut lo = Vec3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
    let mut hi = -lo;
    for &v in p {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    (lo, hi)
}
