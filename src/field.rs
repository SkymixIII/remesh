//! Cœur de l'algorithme (méthode « Instant Meshes », Jakob et al. 2015).
//!
//! Idée en deux étapes :
//! 1. **Champ d'orientation** : en chaque sommet on choisit une direction tangente `q`.
//!    Une croix (q, n×q) définit les deux directions des futurs quads. On lisse ce champ
//!    pour que les croix voisines soient alignées (à 90° près).
//! 2. **Champ de position** : en chaque sommet on choisit un point `o` d'une grille
//!    locale de pas `scale` orientée par la croix. On lisse pour que les grilles
//!    voisines coïncident. Les nœuds de cette grille deviennent les sommets des quads.
//!
//! Pour aller vite, on travaille sur une hiérarchie (multirésolution) : on résout
//! d'abord sur un maillage très grossier, puis on raffine niveau par niveau.

use crate::math::{Rng, Vec3, edge_key};
use crate::mesh::TriMesh;
use rayon::prelude::*;

pub struct Level {
    pub p: Vec<Vec3>,
    pub n: Vec<Vec3>,
    pub area: Vec<f64>,
    /// Voisins au format CSR : voisins de i = adj[start[i]..start[i+1]].
    pub start: Vec<u32>,
    pub adj: Vec<(u32, f32)>,
    /// Pour chaque sommet de ce niveau : ses (1 ou 2) enfants du niveau plus fin.
    pub children: Vec<[u32; 2]>,
    /// Groupes de sommets non voisins (pour paralléliser Gauss-Seidel).
    pub colors: Vec<Vec<u32>>,
    pub q: Vec<Vec3>,
    pub o: Vec<Vec3>,
    /// Taille de quad voulue en chaque sommet.
    pub s: Vec<f64>,
}

impl Level {
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.p.len()
    }
    #[inline]
    pub fn neighbors(&self, i: usize) -> &[(u32, f32)] {
        &self.adj[self.start[i] as usize..self.start[i + 1] as usize]
    }
}

fn csr_from_lists(lists: Vec<Vec<(u32, f32)>>) -> (Vec<u32>, Vec<(u32, f32)>) {
    let mut start = Vec::with_capacity(lists.len() + 1);
    let mut adj = Vec::with_capacity(lists.iter().map(|l| l.len()).sum());
    start.push(0);
    for l in lists {
        adj.extend(l);
        start.push(adj.len() as u32);
    }
    (start, adj)
}

/// Coloration gloutonne du graphe : deux sommets voisins n'ont jamais la même couleur.
fn greedy_coloring(start: &[u32], adj: &[(u32, f32)]) -> Vec<Vec<u32>> {
    let n = start.len() - 1;
    let mut color = vec![u32::MAX; n];
    let mut groups: Vec<Vec<u32>> = Vec::new();
    let mut used: Vec<bool> = Vec::new();
    for i in 0..n {
        used.iter_mut().for_each(|u| *u = false);
        for &(j, _) in &adj[start[i] as usize..start[i + 1] as usize] {
            let c = color[j as usize];
            if c != u32::MAX {
                used[c as usize] = true;
            }
        }
        let c = used.iter().position(|u| !u).unwrap_or_else(|| {
            used.push(false);
            groups.push(Vec::new());
            used.len() - 1
        });
        color[i] = c as u32;
        groups[c].push(i as u32);
    }
    groups
}

/// Construit le niveau le plus fin à partir du maillage triangulaire.
pub fn finest_level(mesh: &TriMesh, normal_smoothing: usize) -> Level {
    let nv = mesh.positions.len();
    let mut lists: Vec<Vec<(u32, f32)>> = vec![Vec::new(); nv];
    let mut seen = crate::math::HashSet::with_capacity_and_hasher(mesh.tris.len() * 2, Default::default());
    for t in &mesh.tris {
        for e in 0..3 {
            let (a, b) = (t[e], t[(e + 1) % 3]);
            if seen.insert(edge_key(a, b)) {
                lists[a as usize].push((b, 1.0));
                lists[b as usize].push((a, 1.0));
            }
        }
    }
    let (start, adj) = csr_from_lists(lists);
    let mut n = mesh.vertex_normals();
    // Les scans sont bruités : on lisse un peu les normales utilisées par les champs.
    for _ in 0..normal_smoothing {
        n = (0..nv)
            .into_par_iter()
            .map(|i| {
                let mut s = n[i];
                for &(j, _) in &adj[start[i] as usize..start[i + 1] as usize] {
                    s += n[j as usize];
                }
                let s = s.normalized();
                if s == Vec3::ZERO { n[i] } else { s }
            })
            .collect();
    }
    let area = mesh.vertex_areas();
    let colors = greedy_coloring(&start, &adj);
    Level {
        p: mesh.positions.clone(),
        n,
        area,
        start,
        adj,
        children: Vec::new(),
        colors,
        q: Vec::new(),
        o: Vec::new(),
        s: Vec::new(),
    }
}

/// Construit un niveau plus grossier en fusionnant des paires de sommets voisins.
#[allow(clippy::needless_range_loop)]
fn coarsen(fine: &Level) -> (Level, Vec<u32>) {
    let n = fine.len();
    // Paires candidates : on préfère fusionner des sommets aux normales proches.
    let mut cand: Vec<(f32, u32, u32)> = Vec::with_capacity(fine.adj.len() / 2);
    for i in 0..n {
        for &(j, _) in fine.neighbors(i) {
            if (i as u32) < j {
                let j = j as usize;
                let ratio = if fine.area[j] > 0.0 { fine.area[i] / fine.area[j] } else { 1.0 };
                let ratio = if ratio > 0.0 { ratio.max(1.0 / ratio) } else { 1.0 };
                let score = fine.n[i].dot(fine.n[j]) * ratio;
                cand.push((score as f32, i as u32, j as u32));
            }
        }
    }
    cand.par_sort_unstable_by(|a, b| b.0.total_cmp(&a.0));

    let mut parent = vec![u32::MAX; n];
    let mut children: Vec<[u32; 2]> = Vec::with_capacity(n / 2 + 1);
    for &(_, i, j) in &cand {
        if parent[i as usize] == u32::MAX && parent[j as usize] == u32::MAX {
            let c = children.len() as u32;
            parent[i as usize] = c;
            parent[j as usize] = c;
            children.push([i, j]);
        }
    }
    for i in 0..n {
        if parent[i] == u32::MAX {
            parent[i] = children.len() as u32;
            children.push([i as u32, u32::MAX]);
        }
    }
    let nc = children.len();
    let mut p = vec![Vec3::ZERO; nc];
    let mut nn = vec![Vec3::ZERO; nc];
    let mut area = vec![0.0; nc];
    for (c, ch) in children.iter().enumerate() {
        let mut wsum = 0.0;
        for &k in ch.iter().filter(|&&k| k != u32::MAX) {
            let k = k as usize;
            let w = fine.area[k].max(1e-30);
            p[c] += fine.p[k] * w;
            nn[c] += fine.n[k] * w;
            wsum += w;
            area[c] += fine.area[k];
        }
        p[c] = p[c] / wsum;
        let nrm = nn[c].normalized();
        nn[c] = if nrm == Vec3::ZERO { fine.n[ch[0] as usize] } else { nrm };
    }
    let lists: Vec<Vec<(u32, f32)>> = children
        .par_iter()
        .enumerate()
        .map(|(c, ch)| {
            let mut l: Vec<(u32, f32)> = Vec::new();
            for &k in ch.iter().filter(|&&k| k != u32::MAX) {
                for &(j, w) in fine.neighbors(k as usize) {
                    let pj = parent[j as usize];
                    if pj as usize != c {
                        l.push((pj, w));
                    }
                }
            }
            l.sort_unstable_by_key(|x| x.0);
            let mut out: Vec<(u32, f32)> = Vec::with_capacity(l.len());
            for (j, w) in l {
                match out.last_mut() {
                    Some(last) if last.0 == j => last.1 += w,
                    _ => out.push((j, w)),
                }
            }
            out
        })
        .collect();
    let (start, adj) = csr_from_lists(lists);
    let colors = greedy_coloring(&start, &adj);
    (Level { p, n: nn, area, start, adj, children, colors, q: Vec::new(), o: Vec::new(), s: Vec::new() }, parent)
}

pub fn build_hierarchy(finest: Level) -> Vec<Level> {
    let mut levels = vec![finest];
    loop {
        let last = levels.last().unwrap();
        if last.len() <= 64 || levels.len() >= 40 {
            break;
        }
        let (coarse, _) = coarsen(last);
        if coarse.len() as f64 > 0.9 * last.len() as f64 {
            break;
        }
        levels.push(coarse);
    }
    levels
}

// --- Fonctions de compatibilité (alignement des croix et des grilles) -------

/// Parmi les 4 rotations (de 90°) de la croix de j, renvoie la paire (a, b) de
/// directions la mieux alignée entre la croix de i et celle de j.
#[inline]
pub fn compat_orientation(q0: Vec3, n0: Vec3, q1: Vec3, n1: Vec3) -> (Vec3, Vec3) {
    let a = [q0, n0.cross(q0)];
    let b = [q1, n1.cross(q1)];
    let mut best = (-1.0, 0, 0);
    for (i, ai) in a.iter().enumerate() {
        for (j, bj) in b.iter().enumerate() {
            let s = ai.dot(*bj).abs();
            if s > best.0 {
                best = (s, i, j);
            }
        }
    }
    let dp = a[best.1].dot(b[best.2]);
    (a[best.1], b[best.2] * if dp < 0.0 { -1.0 } else { 1.0 })
}

/// Point « milieu » entre deux plans tangents (approximation de la surface entre deux sommets).
#[inline]
fn middle_point(p0: Vec3, n0: Vec3, p1: Vec3, n1: Vec3) -> Vec3 {
    let n0p0 = n0.dot(p0);
    let n0p1 = n0.dot(p1);
    let n1p0 = n1.dot(p0);
    let n1p1 = n1.dot(p1);
    let n0n1 = n0.dot(n1);
    let denom = 1.0 / (1.0 - n0n1 * n0n1 + 1e-4);
    let l0 = 2.0 * (n0p1 - n0p0 - n0n1 * (n1p0 - n1p1)) * denom;
    let l1 = 2.0 * (n1p0 - n1p1 - n0n1 * (n0p1 - n0p0)) * denom;
    (p0 + p1) * 0.5 - (n0 * l0 + n1 * l1) * 0.25
}

#[inline]
fn position_floor(o: Vec3, q: Vec3, t: Vec3, p: Vec3, scale: f64) -> Vec3 {
    let d = p - o;
    o + q * ((q.dot(d) / scale).floor() * scale) + t * ((t.dot(d) / scale).floor() * scale)
}

/// Ramène `o` sur le nœud de sa grille le plus proche de `p`.
#[inline]
pub fn position_round(o: Vec3, q: Vec3, t: Vec3, p: Vec3, scale: f64) -> Vec3 {
    let d = p - o;
    o + q * ((q.dot(d) / scale).round() * scale) + t * ((t.dot(d) / scale).round() * scale)
}

/// Trouve les nœuds des grilles de i et de j les plus proches l'un de l'autre.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn compat_position(
    p0: Vec3,
    n0: Vec3,
    q0: Vec3,
    o0: Vec3,
    p1: Vec3,
    n1: Vec3,
    q1: Vec3,
    o1: Vec3,
    s0: f64,
    s1: f64,
) -> (Vec3, Vec3) {
    let t0 = n0.cross(q0);
    let t1 = n1.cross(q1);
    let mid = middle_point(p0, n0, p1, n1);
    let o0p = position_floor(o0, q0, t0, mid, s0);
    let o1p = position_floor(o1, q1, t1, mid, s1);
    let mut best = (f64::INFINITY, o0p, o1p);
    for i in 0..4 {
        let a = o0p + (q0 * ((i & 1) as f64) + t0 * (((i & 2) >> 1) as f64)) * s0;
        for j in 0..4 {
            let b = o1p + (q1 * ((j & 1) as f64) + t1 * (((j & 2) >> 1) as f64)) * s1;
            let c = (a - b).norm2();
            if c < best.0 {
                best = (c, a, b);
            }
        }
    }
    (best.1, best.2)
}

// --- Résolution -------------------------------------------------------------

fn smooth_orientation_at(l: &Level, i: usize) -> Vec3 {
    let ni = l.n[i];
    let mut sum = l.q[i];
    let mut wsum = 0.0f64;
    for &(j, w) in l.neighbors(i) {
        let w = w as f64;
        let (a, b) = compat_orientation(sum, ni, l.q[j as usize], l.n[j as usize]);
        sum = a * wsum + b * w;
        sum = sum.project_plane(ni);
        wsum += w;
        let s = sum.normalized();
        if s != Vec3::ZERO {
            sum = s;
        }
    }
    let s = sum.normalized();
    if s == Vec3::ZERO { l.q[i] } else { s }
}

fn smooth_position_at(l: &Level, i: usize) -> Vec3 {
    let (pi, ni, qi) = (l.p[i], l.n[i], l.q[i]);
    let scale = l.s[i];
    let mut sum = l.o[i];
    let mut wsum = 0.0f64;
    for &(j, w) in l.neighbors(i) {
        let j = j as usize;
        let w = w as f64;
        let (a, b) = compat_position(pi, ni, qi, sum, l.p[j], l.n[j], l.q[j], l.o[j], scale, l.s[j]);
        sum = (a * wsum + b * w) / (wsum + w);
        wsum += w;
        sum -= ni * ni.dot(sum - pi);
    }
    position_round(sum, qi, ni.cross(qi), pi, scale)
}

/// Gauss-Seidel parallèle : les sommets d'une même couleur ne sont pas voisins,
/// donc on peut les mettre à jour en même temps.
fn sweep<F: Fn(&Level, usize) -> Vec3 + Sync>(l: &mut Level, field_is_q: bool, f: F) {
    for ci in 0..l.colors.len() {
        let updates: Vec<Vec3> = l.colors[ci].par_iter().map(|&i| f(l, i as usize)).collect();
        let target = if field_is_q { &mut l.q } else { &mut l.o };
        for (k, &i) in l.colors[ci].iter().enumerate() {
            target[i as usize] = updates[k];
        }
    }
}

pub fn solve_orientation(levels: &mut [Level], iterations: usize, rng: &mut Rng) {
    let top = levels.len() - 1;
    {
        let l = &mut levels[top];
        l.q =
            l.n.iter()
                .map(|&n| {
                    let t = n.any_orthogonal();
                    let b = n.cross(t);
                    let a = rng.next_f64() * std::f64::consts::TAU;
                    t * a.cos() + b * a.sin()
                })
                .collect();
    }
    for li in (0..=top).rev() {
        if li < top {
            // On transmet le champ du niveau grossier au niveau plus fin.
            let (fine, coarse) = levels.split_at_mut(li + 1);
            let (fine, coarse) = (&mut fine[li], &coarse[0]);
            fine.q = vec![Vec3::ZERO; fine.len()];
            for (c, ch) in coarse.children.iter().enumerate() {
                for &k in ch.iter().filter(|&&k| k != u32::MAX) {
                    let k = k as usize;
                    let v = coarse.q[c].project_plane(fine.n[k]).normalized();
                    fine.q[k] = if v == Vec3::ZERO { fine.n[k].any_orthogonal() } else { v };
                }
            }
        }
        let l = &mut levels[li];
        for _ in 0..iterations {
            sweep(l, true, smooth_orientation_at);
        }
    }
}

/// Les tailles de quad (`Level::s`) doivent être remplies avant (voir `set_scales`).
pub fn solve_position(levels: &mut [Level], iterations: usize, rng: &mut Rng) {
    let top = levels.len() - 1;
    {
        let l = &mut levels[top];
        l.o = (0..l.len())
            .map(|i| {
                let (p, n, q, scale) = (l.p[i], l.n[i], l.q[i], l.s[i]);
                let t = n.cross(q);
                let o = p + q * ((rng.next_f64() - 0.5) * scale) + t * ((rng.next_f64() - 0.5) * scale);
                position_round(o, q, t, p, scale)
            })
            .collect();
    }
    for li in (0..=top).rev() {
        if li < top {
            let (fine, coarse) = levels.split_at_mut(li + 1);
            let (fine, coarse) = (&mut fine[li], &coarse[0]);
            fine.o = vec![Vec3::ZERO; fine.len()];
            for (c, ch) in coarse.children.iter().enumerate() {
                for &k in ch.iter().filter(|&&k| k != u32::MAX) {
                    let k = k as usize;
                    let (p, n, q) = (fine.p[k], fine.n[k], fine.q[k]);
                    let o = coarse.o[c];
                    let o = o - n * n.dot(o - p);
                    fine.o[k] = position_round(o, q, n.cross(q), p, fine.s[k]);
                }
            }
        }
        let l = &mut levels[li];
        for _ in 0..iterations {
            sweep(l, false, smooth_position_at);
        }
    }
}

// --- Taille des quads -------------------------------------------------------

/// Remplit la taille de quad voulue à chaque niveau.
///
/// Sans adaptation (`adaptive` = 0), c'est `scale` partout. Sinon, les quads sont plus petits
/// là où la surface tourne vite (arêtes vives, zones très courbées) et plus grands sur les
/// parties plates, en gardant à peu près le même nombre total de faces.
/// Renvoie le rapport (plus petite taille / `scale`).
pub fn set_scales(levels: &mut [Level], scale: f64, adaptive: f64) -> f64 {
    let fine_len = levels[0].len();
    let mut f = vec![1.0f64; fine_len];
    if adaptive > 0.0 {
        f = adaptive_factors(levels, scale, adaptive);
    }
    let fmin = f.iter().copied().fold(1.0, f64::min);
    levels[0].s = f.iter().map(|&x| x * scale).collect();
    // Niveaux grossiers : moyenne des enfants.
    for li in 1..levels.len() {
        let (fine, coarse) = levels.split_at_mut(li);
        let (fine, coarse) = (&fine[li - 1], &mut coarse[0]);
        coarse.s = coarse
            .children
            .iter()
            .map(|ch| {
                let (mut sum, mut k) = (0.0, 0.0);
                for &c in ch.iter().filter(|&&c| c != u32::MAX) {
                    sum += fine.s[c as usize];
                    k += 1.0;
                }
                if k > 0.0 { sum / k } else { scale }
            })
            .collect();
    }
    fmin
}

/// Facteur de taille (autour de 1) pour chaque sommet du niveau le plus fin.
fn adaptive_factors(levels: &[Level], scale: f64, adaptive: f64) -> Vec<f64> {
    // 1. Courbure mesurée au niveau dont l'espacement des sommets est proche de la taille des
    //    quads : les normales y sont moyennées à la bonne échelle (le bruit du scan disparaît).
    let spacing = |l: &Level| {
        let (mut sum, mut k) = (0.0, 0.0);
        for i in (0..l.len()).step_by((l.len() / 2000).max(1)) {
            for &(j, _) in l.neighbors(i) {
                sum += (l.p[i] - l.p[j as usize]).norm();
                k += 1.0;
            }
        }
        if k > 0.0 { sum / k } else { f64::INFINITY }
    };
    let mut li = 0;
    while li + 1 < levels.len() && spacing(&levels[li + 1]) < scale * 0.5 {
        li += 1;
    }
    let l = &levels[li];
    let mut curv: Vec<f64> = (0..l.len())
        .map(|i| {
            let mut c = 0.0f64;
            for &(j, _) in l.neighbors(i) {
                let j = j as usize;
                let d = (l.p[i] - l.p[j]).norm();
                if d > 0.0 {
                    // Angle entre les normales par unité de longueur, ramené à la taille d'un quad.
                    let ang = l.n[i].dot(l.n[j]).clamp(-1.0, 1.0).acos();
                    c = c.max(ang / d * scale);
                }
            }
            c
        })
        .collect();
    // 2. Lissage : la taille doit varier doucement pour que les quads se raccordent.
    for _ in 0..4 {
        curv = (0..l.len())
            .map(|i| {
                let (mut sum, mut w) = (curv[i], 1.0);
                for &(j, _) in l.neighbors(i) {
                    sum += curv[j as usize];
                    w += 1.0;
                }
                sum / w
            })
            .collect();
    }
    // 3. Retour au niveau le plus fin.
    for k in (0..li).rev() {
        let coarse = &levels[k + 1];
        let mut fine = vec![0.0; levels[k].len()];
        for (c, ch) in coarse.children.iter().enumerate() {
            for &x in ch.iter().filter(|&&x| x != u32::MAX) {
                fine[x as usize] = curv[c];
            }
        }
        curv = fine;
    }
    let fl = &levels[0];
    for _ in 0..3 {
        curv = (0..fl.len())
            .map(|i| {
                let (mut sum, mut w) = (curv[i], 1.0);
                for &(j, _) in fl.neighbors(i) {
                    sum += curv[j as usize];
                    w += 1.0;
                }
                sum / w
            })
            .collect();
    }
    // 4. Taille relative ~ (courbure / courbure moyenne)^(-force) : avec la force maximale,
    //    la taille est inversement proportionnelle à la courbure.
    let total: f64 = fl.area.iter().sum::<f64>().max(1e-30);
    let mean = curv.iter().zip(&fl.area).map(|(c, a)| c * a).sum::<f64>() / total;
    let mut f: Vec<f64> = curv.iter().map(|&c| (c / mean.max(1e-12)).clamp(0.05, 20.0).powf(-adaptive)).collect();
    // 5. Même nombre de faces qu'en mode uniforme (faces ~ somme(aire / taille²)), avec des
    //    tailles bornées entre 1/4 et 4 fois la taille moyenne.
    for it in 0..4 {
        let faces: f64 = f.iter().zip(&fl.area).map(|(s, a)| a / (s * s)).sum();
        let c = (faces / total).sqrt();
        for s in &mut f {
            *s = (*s * c).clamp(0.25, 4.0);
        }
        if it < 3 {
            limit_gradient(fl, &mut f, 0.25 / scale);
        }
    }
    f
}

/// Empêche la taille de varier trop vite : entre deux points distants de d, la taille
/// (relative) ne change pas de plus de `g * d`. Sinon l'extraction des quads échoue aux
/// transitions (trous, sommets de valence élevée). Parcours de Dijkstra depuis les petites tailles.
fn limit_gradient(l: &Level, f: &mut [f64], g: f64) {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let key = |x: f64| Reverse(x.to_bits());
    let mut heap: BinaryHeap<(Reverse<u64>, u32)> = (0..l.len()).map(|i| (key(f[i]), i as u32)).collect();
    while let Some((Reverse(b), i)) = heap.pop() {
        let i = i as usize;
        if f64::from_bits(b) > f[i] {
            continue;
        }
        for &(j, _) in l.neighbors(i) {
            let j = j as usize;
            let cand = f[i] + g * (l.p[i] - l.p[j]).norm();
            if cand < f[j] {
                f[j] = cand;
                heap.push((key(cand), j as u32));
            }
        }
    }
}
