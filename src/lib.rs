//! remesh : remaillage en quads de scans 3D (OBJ, GLB/glTF, FBX).
//!
//! Étapes : nettoyage -> raffinement -> champ d'orientation -> champ de position
//! -> extraction des quads -> lissage et recollage sur la surface d'origine.

pub mod bake;
pub mod clean;
pub mod extract;
pub mod field;
pub mod io;
pub mod math;
pub mod mesh;
pub mod project;
pub mod texture;
pub mod uv;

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
    /// Transférer la couleur du scan (texture, matériaux, couleurs de sommets) sur le résultat.
    pub textures: bool,
    /// Côté de la texture générée, en pixels.
    pub texture_size: u32,
    /// Générer aussi une carte de normales avec les détails du scan.
    pub normal_map: bool,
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
            textures: true,
            texture_size: 2048,
            normal_map: true,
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

    if opts.textures && input.look.has_color() {
        let t = Instant::now();
        let size = opts.texture_size.clamp(64, 8192);
        let face_uv = uv::unwrap(&out, size, 4.0);
        let baked = bake::bake(input, &out, &face_uv, &bake::BakeOptions { size, normal_map: opts.normal_map });
        out.look = mesh::Appearance {
            face_uv,
            face_material: Vec::new(),
            materials: vec![mesh::Material {
                name: "remesh".into(),
                color: [1.0; 4],
                texture: Some(std::sync::Arc::new(baked.color)),
                normal_map: baked.normal.map(std::sync::Arc::new),
            }],
            vertex_colors: Vec::new(),
        };
        log(format!("Textures     : {size} x {size} px ({:.2} s)", t.elapsed().as_secs_f64()));
    }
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

    /// Couleur « vraie » d'un point de la sphère (pour vérifier le transfert).
    fn sphere_color(p: Vec3) -> [f32; 3] {
        [(0.5 + 0.45 * p.x) as f32, (0.5 + 0.45 * p.y) as f32, (0.5 - 0.45 * p.z) as f32]
    }

    fn colored_sphere() -> PolyMesh {
        let mut m = sphere(40, 80);
        m.look.vertex_colors = m.positions.iter().map(|&p| sphere_color(p)).collect();
        m
    }

    #[test]
    fn textures_are_baked_onto_the_result() {
        let input = colored_sphere();
        let opts = Options { faces: 800, texture_size: 512, ..Default::default() };
        let out = remesh(&input, &opts, &|_| {}).unwrap();
        let look = &out.look;
        assert_eq!(look.face_uv.len(), out.faces.len());
        let tex = look.materials[0].texture.as_ref().expect("texture de couleur");
        assert!(look.materials[0].normal_map.is_some());
        // Au centre de chaque face, la texture redonne la couleur du scan d'origine.
        let mut worst = 0.0f32;
        for (f, uv) in out.faces.iter().zip(&look.face_uv) {
            assert!(uv.iter().flatten().all(|&c| (0.0..=1.0).contains(&c)), "UV hors du carré");
            let k = f.len() as f32;
            let (u, v) = (uv.iter().map(|q| q[0]).sum::<f32>() / k, uv.iter().map(|q| q[1]).sum::<f32>() / k);
            let p = f.iter().fold(Vec3::ZERO, |s, &i| s + out.positions[i as usize]) / f.len() as f64;
            let want = sphere_color(p.normalized());
            let got = texture::sample(tex, u, v);
            for d in 0..3 {
                worst = worst.max((texture::to_linear(got[d]) - want[d]).abs());
            }
        }
        assert!(worst < 0.05, "écart de couleur trop grand : {worst}");
    }

    #[test]
    fn textured_files_roundtrip() {
        let input = colored_sphere();
        let opts = Options { faces: 300, texture_size: 256, normal_map: false, ..Default::default() };
        let out = remesh(&input, &opts, &|_| {}).unwrap();
        let dir = std::env::temp_dir().join(format!("remesh-tex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["obj", "fbx", "glb"] {
            let p = dir.join(format!("t.{ext}"));
            io::save(&p, &out).unwrap();
            let back = io::load(&p).unwrap();
            assert!(back.look.has_color(), "{ext} : couleur perdue");
            assert_eq!(back.look.face_uv.len(), back.faces.len(), "{ext} : UV manquantes");
            let tex = back.look.materials.iter().find_map(|m| m.texture.clone()).expect("texture relue");
            assert_eq!(tex.width(), 256, "{ext}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
