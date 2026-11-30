//! Nettoyage des scans avant le remaillage.
//!
//! Les scans 3D (photogrammétrie, scanner) ont souvent : des sommets en double,
//! des triangles dégénérés (aire nulle), des arêtes partagées par plus de deux
//! triangles (non-manifold), des faces mal orientées et des petits morceaux
//! flottants. Tout ça perturbe le calcul des champs, donc on le corrige ici.

use crate::math::HashMap;
use crate::math::{Vec3, edge_key};
use crate::mesh::{PolyMesh, TriMesh};
use rayon::prelude::*;
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub struct CleanOptions {
    /// Distance de fusion des sommets, en fraction de la diagonale de la boîte englobante.
    pub weld_tolerance: f64,
    /// Les morceaux qui ont moins que cette fraction des triangles sont supprimés.
    pub min_component: f64,
}

#[derive(Debug, Default)]
pub struct CleanReport {
    pub welded: usize,
    pub degenerate: usize,
    pub duplicates: usize,
    pub non_manifold: usize,
    pub flipped: usize,
    pub small_components: usize,
    pub removed_triangles_in_components: usize,
}

pub fn clean(input: &PolyMesh, opts: &CleanOptions) -> (TriMesh, CleanReport) {
    let mut rep = CleanReport::default();
    let mut mesh = input.triangulate();
    let (lo, hi) = mesh.bbox();
    let diag = (hi - lo).norm().max(1e-12);

    // 1. Fusion des sommets proches (grille de hachage).
    let tol = opts.weld_tolerance * diag;
    if tol > 0.0 {
        let mut map: HashMap<(i64, i64, i64), u32> =
            HashMap::with_capacity_and_hasher(mesh.positions.len(), Default::default());
        let mut remap = vec![0u32; mesh.positions.len()];
        let mut newpos: Vec<Vec3> = Vec::with_capacity(mesh.positions.len());
        for (i, p) in mesh.positions.iter().enumerate() {
            let key = ((p.x / tol).round() as i64, (p.y / tol).round() as i64, (p.z / tol).round() as i64);
            let id = *map.entry(key).or_insert_with(|| {
                newpos.push(*p);
                (newpos.len() - 1) as u32
            });
            remap[i] = id;
        }
        rep.welded = mesh.positions.len() - newpos.len();
        for t in &mut mesh.tris {
            for v in t.iter_mut() {
                *v = remap[*v as usize];
            }
        }
        mesh.positions = newpos;
    }

    // 2. Triangles dégénérés et en double.
    let area_eps = (diag * 1e-9) * (diag * 1e-9);
    let mut seen: HashMap<[u32; 3], ()> = HashMap::with_capacity_and_hasher(mesh.tris.len(), Default::default());
    let mut tris = Vec::with_capacity(mesh.tris.len());
    for t in &mesh.tris {
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] || mesh.tri_area(t) <= area_eps {
            rep.degenerate += 1;
            continue;
        }
        let mut k = *t;
        k.sort_unstable();
        if seen.insert(k, ()).is_some() {
            rep.duplicates += 1;
            continue;
        }
        tris.push(*t);
    }
    mesh.tris = tris;

    // 3. Arêtes non-manifold : on garde au plus 2 triangles par arête
    //    (les plus grands d'abord, ce sont en général les « vrais »).
    let mut order: Vec<usize> = (0..mesh.tris.len()).collect();
    let areas: Vec<f64> = mesh.tris.iter().map(|t| mesh.tri_area(t)).collect();
    order.sort_by(|&a, &b| areas[b].total_cmp(&areas[a]));
    let mut ecount: HashMap<u64, u8> = HashMap::with_capacity_and_hasher(mesh.tris.len() * 2, Default::default());
    let mut keep = vec![false; mesh.tris.len()];
    for &ti in &order {
        let t = mesh.tris[ti];
        let ks = [edge_key(t[0], t[1]), edge_key(t[1], t[2]), edge_key(t[2], t[0])];
        if ks.iter().all(|k| ecount.get(k).copied().unwrap_or(0) < 2) {
            for k in ks {
                *ecount.entry(k).or_insert(0) += 1;
            }
            keep[ti] = true;
        } else {
            rep.non_manifold += 1;
        }
    }
    mesh.tris = mesh.tris.iter().zip(&keep).filter(|(_, k)| **k).map(|(t, _)| *t).collect();

    // 4. Orientation cohérente + composantes connexes.
    let tri_adj = triangle_neighbors(&mesh.tris);
    let n = mesh.tris.len();
    let mut comp = vec![u32::MAX; n];
    let mut comps: Vec<Vec<usize>> = Vec::new();
    for seed in 0..n {
        if comp[seed] != u32::MAX {
            continue;
        }
        let cid = comps.len() as u32;
        let mut members = vec![seed];
        comp[seed] = cid;
        let mut queue = VecDeque::from([seed]);
        while let Some(ti) = queue.pop_front() {
            let t = mesh.tris[ti];
            for e in 0..3 {
                let (a, b) = (t[e], t[(e + 1) % 3]);
                let nj = tri_adj[ti][e];
                {
                    let nj = nj as usize;
                    if nj == usize::MAX as u32 as usize || nj == ti || comp[nj] != u32::MAX {
                        continue;
                    }
                    // Le voisin est bien orienté s'il parcourt l'arête dans l'autre sens (b -> a).
                    let u = mesh.tris[nj];
                    let same_dir = (0..3).any(|k| u[k] == a && u[(k + 1) % 3] == b);
                    if same_dir {
                        mesh.tris[nj].swap(1, 2);
                        rep.flipped += 1;
                    }
                    comp[nj] = cid;
                    members.push(nj);
                    queue.push_back(nj);
                }
            }
        }
        comps.push(members);
    }

    // Normales vers l'extérieur : volume signé positif (utile surtout pour les maillages fermés).
    for members in &comps {
        let vol: f64 = members
            .iter()
            .map(|&ti| {
                let t = mesh.tris[ti];
                let (a, b, c) =
                    (mesh.positions[t[0] as usize], mesh.positions[t[1] as usize], mesh.positions[t[2] as usize]);
                a.dot(b.cross(c))
            })
            .sum();
        if vol < 0.0 {
            for &ti in members {
                mesh.tris[ti].swap(1, 2);
            }
        }
    }

    // 5. Suppression des petits morceaux.
    let threshold = (opts.min_component * n as f64).ceil() as usize;
    let mut keep = vec![true; n];
    let largest = comps.iter().map(|c| c.len()).max().unwrap_or(0);
    for members in &comps {
        if members.len() < threshold && members.len() < largest {
            rep.small_components += 1;
            rep.removed_triangles_in_components += members.len();
            for &ti in members {
                keep[ti] = false;
            }
        }
    }
    mesh.tris = mesh.tris.iter().zip(&keep).filter(|(_, k)| **k).map(|(t, _)| *t).collect();

    (compact(mesh), rep)
}

/// Pour chaque arête, la liste des triangles qui la contiennent (tableau trié, plus
/// rapide et plus économe qu'une table de hachage sur des millions de triangles).
pub struct EdgeTris {
    keys: Vec<u64>,
    tris: Vec<u32>,
}

impl EdgeTris {
    pub fn get(&self, key: u64) -> &[u32] {
        let lo = self.keys.partition_point(|&k| k < key);
        let hi = lo + self.keys[lo..].partition_point(|&k| k == key);
        &self.tris[lo..hi]
    }
    /// Parcourt chaque arête une fois : (clé, triangles).
    pub fn iter(&self) -> impl Iterator<Item = (u64, &[u32])> {
        let mut i = 0;
        std::iter::from_fn(move || {
            if i >= self.keys.len() {
                return None;
            }
            let k = self.keys[i];
            let j = i + self.keys[i..].partition_point(|&x| x == k);
            let r = (k, &self.tris[i..j]);
            i = j;
            Some(r)
        })
    }
}

/// Voisin de chaque triangle à travers chacune de ses 3 arêtes (u32::MAX si aucun).
pub fn triangle_neighbors(tris: &[[u32; 3]]) -> Vec<[u32; 3]> {
    let mut v: Vec<(u64, u32)> = Vec::with_capacity(tris.len() * 3);
    for (i, t) in tris.iter().enumerate() {
        for e in 0..3 {
            v.push((edge_key(t[e], t[(e + 1) % 3]), (i * 3 + e) as u32));
        }
    }
    v.par_sort_unstable();
    let mut adj = vec![[u32::MAX; 3]; tris.len()];
    for w in v.windows(2) {
        if w[0].0 == w[1].0 {
            let (a, b) = (w[0].1 as usize, w[1].1 as usize);
            adj[a / 3][a % 3] = (b / 3) as u32;
            adj[b / 3][b % 3] = (a / 3) as u32;
        }
    }
    adj
}

pub fn build_edge_tris(tris: &[[u32; 3]]) -> EdgeTris {
    let mut v: Vec<(u64, u32)> = Vec::with_capacity(tris.len() * 3);
    for (i, t) in tris.iter().enumerate() {
        for e in 0..3 {
            v.push((edge_key(t[e], t[(e + 1) % 3]), i as u32));
        }
    }
    v.par_sort_unstable();
    EdgeTris { keys: v.iter().map(|x| x.0).collect(), tris: v.iter().map(|x| x.1).collect() }
}

/// Supprime les sommets qui ne sont plus utilisés.
pub fn compact(mesh: TriMesh) -> TriMesh {
    let mut remap = vec![u32::MAX; mesh.positions.len()];
    let mut pos = Vec::new();
    let mut tris = mesh.tris;
    for t in &mut tris {
        for v in t.iter_mut() {
            if remap[*v as usize] == u32::MAX {
                remap[*v as usize] = pos.len() as u32;
                pos.push(mesh.positions[*v as usize]);
            }
            *v = remap[*v as usize];
        }
    }
    TriMesh { positions: pos, tris }
}

/// Découpe les arêtes trop longues (bissection de la plus longue arête) pour que le
/// maillage soit assez fin par rapport à la taille des quads voulue.
pub fn subdivide_long_edges(mesh: &mut TriMesh, max_len: f64) -> usize {
    let max2 = max_len * max_len;
    let mut total = 0;
    loop {
        let edge_tris = build_edge_tris(&mesh.tris);
        let mut long: Vec<(f64, u32, u32)> = edge_tris
            .iter()
            .filter_map(|(k, _)| {
                let (a, b) = ((k >> 32) as u32, k as u32);
                let l = (mesh.positions[a as usize] - mesh.positions[b as usize]).norm2();
                (l > max2).then_some((l, a, b))
            })
            .collect();
        if long.is_empty() {
            break;
        }
        long.sort_by(|x, y| y.0.total_cmp(&x.0));
        let mut touched = vec![false; mesh.tris.len()];
        let mut splits = 0;
        for &(_, a, b) in &long {
            let ts = edge_tris.get(edge_key(a, b));
            if ts.iter().any(|&t| touched[t as usize]) {
                continue;
            }
            let m = mesh.positions.len() as u32;
            mesh.positions.push((mesh.positions[a as usize] + mesh.positions[b as usize]) * 0.5);
            for &ti in ts {
                touched[ti as usize] = true;
                let t = mesh.tris[ti as usize];
                // On retrouve l'arête (a,b) dans le triangle en respectant l'orientation.
                let k = (0..3).find(|&k| edge_key(t[k], t[(k + 1) % 3]) == edge_key(a, b)).unwrap();
                let (p, q, r) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
                mesh.tris[ti as usize] = [p, m, r];
                mesh.tris.push([m, q, r]);
                touched.push(true);
            }
            splits += 1;
        }
        total += splits;
        if splits == 0 {
            break;
        }
    }
    total
}

/// Sommets situés sur un bord ouvert (arête utilisée par un seul triangle).
pub fn boundary_vertices(mesh: &TriMesh) -> Vec<bool> {
    let mut b = vec![false; mesh.positions.len()];
    for (k, ts) in build_edge_tris(&mesh.tris).iter() {
        if ts.len() == 1 {
            b[(k >> 32) as usize] = true;
            b[(k & 0xffff_ffff) as usize] = true;
        }
    }
    b
}
