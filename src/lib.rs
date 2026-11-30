//! remesh : remaillage en quads de scans 3D (OBJ, GLB/glTF, FBX).
//!
//! Étapes : nettoyage -> raffinement -> champ d'orientation -> champ de position
//! -> extraction des quads -> lissage et recollage sur la surface d'origine.

pub mod clean;
pub mod extract;
pub mod field;
pub mod io;
pub mod math;
pub mod mesh;
pub mod project;

use mesh::PolyMesh;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct Options {
    pub faces: usize,
    pub quad_dominant: bool,
    pub iterations: usize,
    pub relax: usize,
    pub normal_smoothing: usize,
    pub clean: bool,
    pub weld: f64,
    pub min_component: f64,
    pub seed: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            faces: 5000,
            quad_dominant: false,
            iterations: 8,
            relax: 5,
            normal_smoothing: 3,
            clean: true,
            weld: 1e-6,
            min_component: 0.01,
            seed: 1,
        }
    }
}

/// Remaille `input`. `log` reçoit les messages de progression.
pub fn remesh(input: &PolyMesh, opts: &Options, log: &dyn Fn(String)) -> anyhow::Result<PolyMesh> {
    let t = Instant::now();
    let mut tri = if opts.clean {
        let co = clean::CleanOptions { weld_tolerance: opts.weld, min_component: opts.min_component };
        let (m, r) = clean::clean(input, &co);
        log(format!(
            "Nettoyage    : {} sommets fusionnés, {} triangles dégénérés, {} doublons, {} non-manifold, \
             {} retournés, {} petits morceaux supprimés ({:.2} s)",
            r.welded,
            r.degenerate,
            r.duplicates,
            r.non_manifold,
            r.flipped,
            r.small_components,
            t.elapsed().as_secs_f64()
        ));
        m
    } else {
        clean::compact(input.triangulate())
    };
    anyhow::ensure!(!tri.tris.is_empty(), "le maillage est vide après nettoyage");

    // Taille des quads : aire totale / nombre de faces voulu.
    let area = tri.surface_area();
    let target_scale = (area / opts.faces.max(1) as f64).sqrt();
    // En mode 100 % quads, chaque face extraite est ensuite coupée en ~4 : on vise 2x plus grand.
    let scale = if opts.quad_dominant { target_scale } else { 2.0 * target_scale };

    let t = Instant::now();
    let splits = clean::subdivide_long_edges(&mut tri, scale * 0.5);
    if splits > 0 {
        log(format!("Raffinement  : {splits} arêtes trop longues coupées ({:.2} s)", t.elapsed().as_secs_f64()));
    }

    let t = Instant::now();
    let finest = field::finest_level(&tri, opts.normal_smoothing);
    let mut levels = field::build_hierarchy(finest);
    log(format!(
        "Hiérarchie   : {} niveaux, {} sommets ({:.2} s)",
        levels.len(),
        levels[0].len(),
        t.elapsed().as_secs_f64()
    ));

    let mut rng = math::Rng::new(opts.seed);
    let t = Instant::now();
    field::solve_orientation(&mut levels, opts.iterations, &mut rng);
    log(format!("Orientation  : {:.2} s", t.elapsed().as_secs_f64()));
    let t = Instant::now();
    field::solve_position(&mut levels, scale, opts.iterations, &mut rng);
    log(format!("Position     : {:.2} s", t.elapsed().as_secs_f64()));

    let t = Instant::now();
    let boundary = clean::boundary_vertices(&tri);
    let mut out = extract::extract(&levels[0], scale, &boundary, opts.quad_dominant);
    if !opts.quad_dominant {
        out = extract::subdivide_to_quads(&out);
    }
    let grid = project::TriGrid::new(&tri);
    project::relax_and_project(&mut out, &grid, opts.relax);
    log(format!("Extraction   : {:.2} s", t.elapsed().as_secs_f64()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{Vec3, edge_key};
    use std::collections::HashMap;

    /// Sphère UV triangulée (avec pôles), rayon 1.
    pub fn sphere(rings: usize, segs: usize) -> PolyMesh {
        let mut m = PolyMesh::default();
        m.positions.push(Vec3::new(0.0, 1.0, 0.0));
        for r in 1..rings {
            let th = std::f64::consts::PI * r as f64 / rings as f64;
            for s in 0..segs {
                let ph = std::f64::consts::TAU * s as f64 / segs as f64;
                m.positions.push(Vec3::new(th.sin() * ph.cos(), th.cos(), -th.sin() * ph.sin()));
            }
        }
        m.positions.push(Vec3::new(0.0, -1.0, 0.0));
        let last = (m.positions.len() - 1) as u32;
        let id = |r: usize, s: usize| (1 + (r - 1) * segs + s % segs) as u32;
        for s in 0..segs {
            m.faces.push(vec![0, id(1, s), id(1, s + 1)]);
            m.faces.push(vec![last, id(rings - 1, s + 1), id(rings - 1, s)]);
        }
        for r in 1..rings - 1 {
            for s in 0..segs {
                m.faces.push(vec![id(r, s), id(r + 1, s), id(r + 1, s + 1), id(r, s + 1)]);
            }
        }
        m
    }

    fn edge_counts(m: &PolyMesh) -> HashMap<u64, usize> {
        let mut c = HashMap::new();
        for f in &m.faces {
            for e in 0..f.len() {
                *c.entry(edge_key(f[e], f[(e + 1) % f.len()])).or_insert(0) += 1;
            }
        }
        c
    }

    #[test]
    fn sphere_gives_closed_pure_quads() {
        let input = sphere(60, 120);
        let opts = Options { faces: 1500, ..Default::default() };
        let out = remesh(&input, &opts, &|_| {}).unwrap();
        let (t, q, o) = out.face_stats();
        assert_eq!((t, o), (0, 0), "que des quads");
        assert!(q > 800 && q < 2500, "nombre de faces proche de la cible : {q}");
        // Fermé et manifold : chaque arête est partagée par exactement 2 faces.
        assert!(edge_counts(&out).values().all(|&c| c == 2));
        // Les sommets sont bien sur la sphère.
        for p in &out.positions {
            assert!((p.norm() - 1.0).abs() < 0.01, "sommet hors surface : {}", p.norm());
        }
    }

    #[test]
    fn quad_dominant_mode_works() {
        let input = sphere(40, 80);
        let opts = Options { faces: 800, quad_dominant: true, ..Default::default() };
        let out = remesh(&input, &opts, &|_| {}).unwrap();
        let (t, q, o) = out.face_stats();
        assert_eq!(o, 0);
        assert!(q > 5 * t, "surtout des quads : {q} quads, {t} triangles");
        assert!(edge_counts(&out).values().all(|&c| c <= 2));
    }

    #[test]
    fn cleaning_handles_triangle_soup_and_floaters() {
        // Soupe de triangles (sommets non partagés) + un triangle isolé + un doublon.
        let base = sphere(20, 40).triangulate();
        let mut soup = PolyMesh::default();
        for t in &base.tris {
            let k = soup.positions.len() as u32;
            for &v in t {
                soup.positions.push(base.positions[v as usize]);
            }
            soup.faces.push(vec![k, k + 1, k + 2]);
        }
        soup.faces.push(soup.faces[0].clone());
        let k = soup.positions.len() as u32;
        soup.positions.extend([Vec3::new(5.0, 0.0, 0.0), Vec3::new(5.1, 0.0, 0.0), Vec3::new(5.0, 0.1, 0.0)]);
        soup.faces.push(vec![k, k + 1, k + 2]);
        let (m, rep) = clean::clean(&soup, &clean::CleanOptions { weld_tolerance: 1e-6, min_component: 0.01 });
        assert_eq!(rep.duplicates, 1);
        assert_eq!(rep.small_components, 1);
        assert_eq!(m.positions.len(), base.positions.len());
        assert_eq!(m.tris.len(), base.tris.len());
    }

    #[test]
    fn file_roundtrips() {
        let mesh = sphere(8, 16);
        let dir = std::env::temp_dir().join(format!("remesh-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["obj", "fbx", "glb"] {
            let p = dir.join(format!("s.{ext}"));
            io::save(&p, &mesh).unwrap();
            let back = io::load(&p).unwrap();
            assert_eq!(back.positions.len(), mesh.positions.len(), "{ext}");
            let n_faces = if ext == "glb" { mesh.triangulate().tris.len() } else { mesh.faces.len() };
            assert_eq!(back.faces.len(), n_faces, "{ext}");
            // L'ordre des sommets peut changer (lecteur OBJ) : on cherche chaque sommet.
            for a in &back.positions {
                assert!(mesh.positions.iter().any(|b| (*a - *b).norm() < 1e-5), "{ext} : sommet {a:?} inattendu");
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
