//! Représentations de maillages utilisées par l'outil.

use crate::math::Vec3;
use std::sync::Arc;

/// Image RGBA 8 bits (couleurs sRGB).
pub type Image = image::RgbaImage;

/// Image RGB 16 bits par canal (cartes de normales : 8 bits font des paliers visibles).
pub type Image16 = image::ImageBuffer<image::Rgb<u16>, Vec<u16>>;

/// Un matériau : couleur de base (linéaire) et texture de couleur éventuelle.
#[derive(Clone, Debug)]
pub struct Material {
    pub name: String,
    /// Couleur multiplicative, en linéaire (comme glTF).
    pub color: [f32; 4],
    /// Texture de couleur (sRGB).
    pub texture: Option<Arc<Image>>,
    /// Carte de normales (espace tangent, convention OpenGL / MikkTSpace).
    /// En 16 bits : avec 8 bits, les faibles variations de normale donnent des bandes à l'ombrage.
    pub normal_map: Option<Arc<Image16>>,
}

impl Default for Material {
    fn default() -> Self {
        Material { name: "remesh".into(), color: [1.0; 4], texture: None, normal_map: None }
    }
}

/// Ombrage des faces, comme « Shade Smooth / Flat / Auto Smooth » dans Blender.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Shading {
    /// Lisse : normales moyennées aux sommets.
    #[default]
    Smooth,
    /// Net : chaque face a sa propre normale (facettes visibles).
    Flat,
    /// Lisse, sauf aux arêtes dont l'angle dépasse cette valeur (en degrés), qui restent vives.
    Auto(f32),
}

/// Apparence d'un maillage : UV, matériaux, couleurs de sommets. Tout est optionnel.
#[derive(Clone, Debug, Default)]
pub struct Appearance {
    /// UV de chaque coin de chaque face (vide, ou une liste par face).
    /// Convention OBJ / Blender : v = 0 en bas de l'image.
    pub face_uv: Vec<Vec<[f32; 2]>>,
    /// Matériau de chaque face (vide = matériau 0 partout).
    pub face_material: Vec<u32>,
    pub materials: Vec<Material>,
    /// Couleur de chaque sommet en linéaire (vide si aucune).
    pub vertex_colors: Vec<[f32; 3]>,
    pub shading: Shading,
}

impl Appearance {
    /// Vrai si le maillage porte une information de couleur à transférer.
    pub fn has_color(&self) -> bool {
        if !self.vertex_colors.is_empty() {
            return true;
        }
        // Matériaux réellement utilisés par les faces.
        let mut used = vec![self.face_material.is_empty(); self.materials.len().max(1)];
        for &m in &self.face_material {
            if let Some(u) = used.get_mut(m as usize) {
                *u = true;
            }
        }
        let used: Vec<&Material> = self.materials.iter().zip(&used).filter(|x| *x.1).map(|x| x.0).collect();
        (!self.face_uv.is_empty() && used.iter().any(|m| m.texture.is_some()))
            // Plusieurs couleurs unies différentes. Une seule couleur unie ne mérite pas
            // une texture : c'est souvent le gris par défaut des exports.
            || used.windows(2).any(|w| w[0].color.iter().zip(&w[1].color).any(|(a, b)| (a - b).abs() > 1e-3))
    }
}

/// Maillage polygonal générique (faces de 3, 4, ... sommets).
#[derive(Clone, Debug, Default)]
pub struct PolyMesh {
    pub positions: Vec<Vec3>,
    pub faces: Vec<Vec<u32>>,
    pub look: Appearance,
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

    /// Normales lissées par sommet (pondérées par l'aire des faces).
    pub fn vertex_normals(&self) -> Vec<Vec3> {
        let mut n = vec![Vec3::ZERO; self.positions.len()];
        for f in &self.faces {
            let k = f.len();
            let mut fnrm = Vec3::ZERO;
            for e in 0..k {
                fnrm += self.positions[f[e] as usize].cross(self.positions[f[(e + 1) % k] as usize]);
            }
            for &v in f {
                n[v as usize] += fnrm;
            }
        }
        n.into_iter()
            .map(|v| {
                let u = v.normalized();
                if u == Vec3::ZERO { Vec3::new(0.0, 1.0, 0.0) } else { u }
            })
            .collect()
    }

    /// Normale de chaque face, non normalisée (sa longueur vaut deux fois l'aire).
    fn face_normals_weighted(&self) -> Vec<Vec3> {
        self.faces
            .iter()
            .map(|f| {
                let k = f.len();
                let mut n = Vec3::ZERO;
                for e in 0..k {
                    n += self.positions[f[e] as usize].cross(self.positions[f[(e + 1) % k] as usize]);
                }
                n
            })
            .collect()
    }

    /// Normale de chaque coin de chaque face, selon l'ombrage choisi (`look.shading`).
    pub fn corner_normals(&self) -> Vec<Vec<Vec3>> {
        let unit = |v: Vec3| {
            let u = v.normalized();
            if u == Vec3::ZERO { Vec3::new(0.0, 1.0, 0.0) } else { u }
        };
        let fnw = self.face_normals_weighted();
        match self.look.shading {
            Shading::Flat => self.faces.iter().zip(&fnw).map(|(f, &n)| vec![unit(n); f.len()]).collect(),
            Shading::Smooth => {
                let vn = self.vertex_normals();
                self.faces.iter().map(|f| f.iter().map(|&v| vn[v as usize]).collect()).collect()
            }
            Shading::Auto(deg) => {
                let cos = (deg.clamp(0.0, 180.0) as f64).to_radians().cos();
                let fnu: Vec<Vec3> = fnw.iter().map(|&n| unit(n)).collect();
                let mut vf: Vec<Vec<u32>> = vec![Vec::new(); self.positions.len()];
                for (fi, f) in self.faces.iter().enumerate() {
                    for &v in f {
                        vf[v as usize].push(fi as u32);
                    }
                }
                self.faces
                    .iter()
                    .enumerate()
                    .map(|(fi, f)| {
                        f.iter()
                            .map(|&v| {
                                let mut n = Vec3::ZERO;
                                for &g in &vf[v as usize] {
                                    if fnu[g as usize].dot(fnu[fi]) >= cos - 1e-9 {
                                        n += fnw[g as usize];
                                    }
                                }
                                unit(n)
                            })
                            .collect()
                    })
                    .collect()
            }
        }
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
