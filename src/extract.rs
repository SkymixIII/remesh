//! Extraction du maillage final à partir du champ de position.
//!
//! Chaque sommet fin pointe vers un nœud de grille `o`. Deux sommets voisins qui
//! pointent vers le **même** nœud sont fusionnés ; deux sommets qui pointent vers des
//! nœuds **adjacents** (décalage d'un pas dans une direction) créent une arête.
//! On obtient un graphe dont les cycles sont (presque toujours) des quads.

use crate::field::Level;
use crate::math::HashMap;
use crate::math::{Vec3, edge_key};
use crate::mesh::PolyMesh;

struct UnionFind(Vec<u32>);
impl UnionFind {
    fn find(&mut self, mut x: u32) -> u32 {
        while self.0[x as usize] != x {
            let p = self.0[x as usize];
            self.0[x as usize] = self.0[p as usize];
            x = p;
        }
        x
    }
    fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b) as usize] = a.min(b);
        }
    }
}

/// `boundary[i]` : le sommet fin i est sur un bord (trou) du maillage d'origine.
/// Les tailles de quad sont lues dans `l.s`.
pub fn extract(l: &Level, boundary: &[bool], quad_dominant: bool) -> PolyMesh {
    const MAX_LOOP: usize = 32;
    let n = l.len();
    let lattice_offset = |i: usize, j: usize| -> (i64, i64) {
        let (ni, qi) = (l.n[i], l.q[i]);
        let ti = ni.cross(qi);
        // Décalage entre les nœuds de i et de j, mesuré en pas de grille dans le repère de i.
        let d = l.o[j] - l.o[i];
        let scale = 0.5 * (l.s[i] + l.s[j]);
        ((qi.dot(d) / scale).round() as i64, (ti.dot(d) / scale).round() as i64)
    };

    // 1. Fusion des sommets qui pointent vers le même nœud.
    let mut uf = UnionFind((0..n as u32).collect());
    let mut unit_edges: Vec<(u32, u32)> = Vec::new();
    for i in 0..n {
        for &(j, _) in l.neighbors(i) {
            let j = j as usize;
            if j <= i {
                continue;
            }
            match lattice_offset(i, j) {
                (0, 0) => uf.union(i as u32, j as u32),
                (a, b) if a.abs() + b.abs() == 1 => unit_edges.push((i as u32, j as u32)),
                _ => {}
            }
        }
    }

    // 2. Un sommet de sortie par groupe : position moyenne des nœuds de grille.
    let mut cid = vec![u32::MAX; n];
    let mut pos: Vec<Vec3> = Vec::new();
    let mut nrm: Vec<Vec3> = Vec::new();
    let mut wsum: Vec<f64> = Vec::new();
    let mut size: Vec<f64> = Vec::new();
    for i in 0..n {
        let r = uf.find(i as u32) as usize;
        if cid[r] == u32::MAX {
            cid[r] = pos.len() as u32;
            pos.push(Vec3::ZERO);
            nrm.push(Vec3::ZERO);
            wsum.push(0.0);
            size.push(0.0);
        }
        let c = cid[r] as usize;
        cid[i] = cid[r];
        let w = l.area[i].max(1e-30);
        pos[c] += l.o[i] * w;
        nrm[c] += l.n[i] * w;
        size[c] = f64::max(size[c], l.s[i]);
        wsum[c] += w;
    }
    let mut on_border = vec![false; pos.len()];
    for i in 0..n {
        if boundary.get(i).copied().unwrap_or(false) {
            on_border[cid[i] as usize] = true;
        }
    }
    for c in 0..pos.len() {
        pos[c] = pos[c] / wsum[c];
        nrm[c] = nrm[c].normalized();
    }

    // 3. Arêtes entre groupes.
    let nc = pos.len();
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); nc];
    let mut seen = crate::math::HashSet::default();
    for &(i, j) in &unit_edges {
        let (a, b) = (cid[i as usize], cid[j as usize]);
        let scale = size[a as usize].max(size[b as usize]);
        if a == b || (pos[a as usize] - pos[b as usize]).norm() > 2.0 * scale {
            continue;
        }
        if seen.insert(edge_key(a, b)) {
            adj[a as usize].push(b);
            adj[b as usize].push(a);
        }
    }

    // 4. On retire les arêtes « pendantes » (sommets de degré 1), qui ne bordent aucune face.
    let mut stack: Vec<u32> = (0..nc as u32).filter(|&v| adj[v as usize].len() == 1).collect();
    while let Some(v) = stack.pop() {
        if adj[v as usize].len() != 1 {
            continue;
        }
        let u = adj[v as usize][0];
        adj[v as usize].clear();
        adj[u as usize].retain(|&x| x != v);
        if adj[u as usize].len() == 1 {
            stack.push(u);
        }
    }

    // 5. Tri des voisins de chaque sommet par angle autour de la normale.
    for v in 0..nc {
        let nv = nrm[v];
        let e1 = nv.any_orthogonal();
        let e2 = nv.cross(e1);
        let pv = pos[v];
        let mut a: Vec<(f64, u32)> = adj[v]
            .iter()
            .map(|&u| {
                let d = pos[u as usize] - pv;
                (d.dot(e2).atan2(d.dot(e1)), u)
            })
            .collect();
        a.sort_by(|x, y| x.0.total_cmp(&y.0));
        adj[v] = a.into_iter().map(|x| x.1).collect();
    }

    // 6. Parcours des faces : en arrivant en v par u, on repart vers le voisin qui
    //    précède u dans l'ordre trigonométrique. Chaque arête orientée sert une fois.
    let mut visited: HashMap<(u32, u32), ()> = HashMap::default();
    let mut faces: Vec<Vec<u32>> = Vec::new();
    for v0 in 0..nc as u32 {
        for &v1 in &adj[v0 as usize] {
            if visited.contains_key(&(v0, v1)) {
                continue;
            }
            let mut face = Vec::new();
            let (mut u, mut v) = (v0, v1);
            let mut ok = false;
            for _ in 0..=MAX_LOOP {
                if visited.insert((u, v), ()).is_some() {
                    break;
                }
                face.push(u);
                let nb = &adj[v as usize];
                let k = nb.iter().position(|&x| x == u).unwrap();
                let w = nb[(k + nb.len() - 1) % nb.len()];
                u = v;
                v = w;
                if (u, v) == (v0, v1) {
                    ok = true;
                    break;
                }
            }
            if !ok || face.len() < 3 || face.len() > MAX_LOOP {
                continue;
            }
            // Une grande boucle qui longe un bord du scan est un vrai trou : on ne le bouche pas.
            // Sinon, c'est un « trou » dû au champ (zone mal résolue) : on le garde et on le découpera.
            if face.len() > 6 {
                let nb = face.iter().filter(|&&v| on_border[v as usize]).count();
                if 2 * nb >= face.len() {
                    continue;
                }
            }
            // Une boucle qui repasse par le même sommet est découpée en boucles simples.
            for cycle in simple_cycles(&face) {
                if cycle.len() >= 3 && agrees_with_normals(&pos, &nrm, &cycle) {
                    faces.push(cycle);
                }
            }
        }
    }

    let faces = merge_doublets(faces);
    let faces = remove_non_manifold(faces);
    let faces = fill_small_holes(faces, &on_border, 8);
    let faces = merge_doublets(faces);
    let mut edges: crate::math::HashSet<u64> = crate::math::HashSet::default();
    for f in &faces {
        for e in 0..f.len() {
            edges.insert(edge_key(f[e], f[(e + 1) % f.len()]));
        }
    }
    let mut out = Vec::with_capacity(faces.len());
    for f in faces {
        split_polygon(&pos, f, if quad_dominant { 4 } else { 5 }, &mut edges, &mut out);
    }
    compact_poly(PolyMesh { positions: pos, faces: out, ..Default::default() })
}

/// Garde au plus deux faces par arête (et une seule par arête orientée).
fn remove_non_manifold(faces: Vec<Vec<u32>>) -> Vec<Vec<u32>> {
    let mut count: HashMap<u64, u8> = HashMap::default();
    let mut directed: crate::math::HashSet<(u32, u32)> = crate::math::HashSet::default();
    let mut out = Vec::with_capacity(faces.len());
    for f in faces {
        let k = f.len();
        let ok = (0..k).all(|e| {
            let (a, b) = (f[e], f[(e + 1) % k]);
            count.get(&edge_key(a, b)).copied().unwrap_or(0) < 2 && !directed.contains(&(a, b))
        });
        if ok {
            for e in 0..k {
                let (a, b) = (f[e], f[(e + 1) % k]);
                *count.entry(edge_key(a, b)).or_insert(0) += 1;
                directed.insert((a, b));
            }
            out.push(f);
        }
    }
    out
}

/// Bouche les petits trous laissés par l'extraction (pas les vrais trous du scan).
fn fill_small_holes(mut faces: Vec<Vec<u32>>, on_border: &[bool], max_len: usize) -> Vec<Vec<u32>> {
    let mut directed: crate::math::HashSet<(u32, u32)> = crate::math::HashSet::default();
    for f in &faces {
        let k = f.len();
        for e in 0..k {
            directed.insert((f[e], f[(e + 1) % k]));
        }
    }
    // Demi-arêtes de bord : (b, a) existe sans (a, b). Le trou se parcourt a -> b.
    let mut next: HashMap<u32, Vec<u32>> = HashMap::default();
    for &(b, a) in &directed {
        if !directed.contains(&(a, b)) {
            next.entry(a).or_default().push(b);
        }
    }
    let mut used: crate::math::HashSet<(u32, u32)> = crate::math::HashSet::default();
    let starts: Vec<(u32, u32)> = next.iter().filter(|(_, v)| v.len() == 1).map(|(&a, v)| (a, v[0])).collect();
    for (a0, b0) in starts {
        if used.contains(&(a0, b0)) {
            continue;
        }
        let mut lp = vec![a0];
        let mut cur = b0;
        let mut closed = false;
        while lp.len() <= max_len {
            if cur == a0 {
                closed = true;
                break;
            }
            match next.get(&cur) {
                Some(v) if v.len() == 1 => {
                    lp.push(cur);
                    cur = v[0];
                }
                _ => break,
            }
        }
        if !closed || lp.len() < 3 {
            continue;
        }
        let nb = lp.iter().filter(|&&v| on_border[v as usize]).count();
        if 2 * nb >= lp.len() {
            continue;
        }
        let k = lp.len();
        for e in 0..k {
            used.insert((lp[e], lp[(e + 1) % k]));
        }
        faces.push(lp);
    }
    faces
}

/// Découpe une boucle fermée (qui peut repasser par un même sommet) en boucles simples.
fn simple_cycles(face: &[u32]) -> Vec<Vec<u32>> {
    let mut out = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    for &v in face {
        if let Some(k) = stack.iter().position(|&x| x == v) {
            let cyc: Vec<u32> = stack.drain(k..).collect();
            if cyc.len() >= 3 {
                out.push(cyc);
            }
        }
        stack.push(v);
    }
    if stack.len() >= 3 {
        out.push(stack);
    }
    out
}

/// Vérifie que la face tourne dans le même sens que la surface (normale de Newell).
fn agrees_with_normals(pos: &[Vec3], nrm: &[Vec3], f: &[u32]) -> bool {
    let k = f.len();
    let mut n = Vec3::ZERO;
    let mut avg = Vec3::ZERO;
    for e in 0..k {
        n += pos[f[e] as usize].cross(pos[f[(e + 1) % k] as usize]);
        avg += nrm[f[e] as usize];
    }
    n.dot(avg) > 0.0
}

/// Un sommet intérieur relié à seulement 2 arêtes (« doublet ») est entouré de deux faces
/// qui partagent deux arêtes : on fusionne ces deux faces et on supprime le sommet.
fn merge_doublets(mut faces: Vec<Vec<u32>>) -> Vec<Vec<u32>> {
    loop {
        let mut vfaces: HashMap<u32, Vec<usize>> = HashMap::default();
        let mut degree: HashMap<u32, crate::math::HashSet<u32>> = HashMap::default();
        for (fi, f) in faces.iter().enumerate() {
            let k = f.len();
            for e in 0..k {
                vfaces.entry(f[e]).or_default().push(fi);
                let d = degree.entry(f[e]).or_default();
                d.insert(f[(e + 1) % k]);
                d.insert(f[(e + k - 1) % k]);
            }
        }
        let mut dead = vec![false; faces.len()];
        let mut changed = false;
        let mut new_faces = Vec::new();
        for (&v, fs) in &vfaces {
            if fs.len() != 2 || degree[&v].len() != 2 || dead[fs[0]] || dead[fs[1]] || fs[0] == fs[1] {
                continue;
            }
            let (f1, f2) = (&faces[fs[0]], &faces[fs[1]]);
            // f1 = [a, v, b, X...] ; f2 = [b, v, a, Y...]  ->  [a, Y..., b, X...]
            let rot = |f: &Vec<u32>| -> Vec<u32> {
                let k = f.iter().position(|&x| x == v).unwrap();
                (0..f.len()).map(|i| f[(k + i + f.len() - 1) % f.len()]).collect()
            };
            let (r1, r2) = (rot(f1), rot(f2));
            if r1[0] != r2[2] || r1[2] != r2[0] {
                continue;
            }
            let mut m: Vec<u32> = vec![r1[0]];
            m.extend_from_slice(&r2[3..]);
            m.push(r1[2]);
            m.extend_from_slice(&r1[3..]);
            let mut s = m.clone();
            s.sort_unstable();
            if m.len() < 3 || s.windows(2).any(|w| w[0] == w[1]) {
                continue;
            }
            dead[fs[0]] = true;
            dead[fs[1]] = true;
            new_faces.push(m);
            changed = true;
        }
        if !changed {
            return faces;
        }
        faces = faces.into_iter().zip(dead).filter(|(_, d)| !d).map(|(f, _)| f).chain(new_faces).collect();
    }
}

/// Coupe récursivement un grand polygone le long de diagonales courtes, en
/// privilégiant des morceaux à nombre pair de côtés (qui donnent de beaux quads).
fn split_polygon(
    pos: &[Vec3],
    f: Vec<u32>,
    max_len: usize,
    edges: &mut crate::math::HashSet<u64>,
    out: &mut Vec<Vec<u32>>,
) {
    let n = f.len();
    if n <= max_len.max(4) || n <= 4 {
        out.push(f);
        return;
    }
    let perim: f64 = (0..n).map(|i| (pos[f[i] as usize] - pos[f[(i + 1) % n] as usize]).norm()).sum();
    let avg = perim / n as f64;
    let mut best = (f64::INFINITY, 0, 0);
    for i in 0..n {
        for k in 2..=n - 2 {
            let j = (i + k) % n;
            let (s1, s2) = (k + 1, n - k + 1);
            if ((s1 < 4 || s2 < 4) && n > 5) || edges.contains(&edge_key(f[i], f[j])) {
                continue;
            }
            let odd = (s1 % 2) + (s2 % 2);
            let balance = (s1 as f64 - s2 as f64).abs() / n as f64;
            let score = (pos[f[i] as usize] - pos[f[j] as usize]).norm() / avg + 2.0 * odd as f64 + balance;
            if score < best.0 {
                best = (score, i, j);
            }
        }
    }
    let (score, i, j) = best;
    if !score.is_finite() {
        out.push(f); // aucune diagonale possible : on garde le polygone tel quel
        return;
    }
    edges.insert(edge_key(f[i], f[j]));
    let a: Vec<u32> = (0..n).map(|t| f[(i + t) % n]).take((j + n - i) % n + 1).collect();
    let b: Vec<u32> = (0..n).map(|t| f[(j + t) % n]).take((i + n - j) % n + 1).collect();
    split_polygon(pos, a, max_len, edges, out);
    split_polygon(pos, b, max_len, edges, out);
}

pub fn compact_poly(m: PolyMesh) -> PolyMesh {
    let mut remap = vec![u32::MAX; m.positions.len()];
    let mut pos = Vec::new();
    let mut faces = m.faces;
    for f in &mut faces {
        for v in f.iter_mut() {
            if remap[*v as usize] == u32::MAX {
                remap[*v as usize] = pos.len() as u32;
                pos.push(m.positions[*v as usize]);
            }
            *v = remap[*v as usize];
        }
    }
    PolyMesh { positions: pos, faces, ..Default::default() }
}

/// Découpe chaque polygone à n côtés en n quads (centre + milieux des arêtes).
/// Résultat : 100 % de quads.
pub fn subdivide_to_quads(m: &PolyMesh) -> PolyMesh {
    let mut pos = m.positions.clone();
    let mut mid: HashMap<u64, u32> = HashMap::default();
    let mut faces = Vec::with_capacity(m.faces.len() * 4);
    for f in &m.faces {
        let k = f.len();
        let c = f.iter().fold(Vec3::ZERO, |s, &v| s + m.positions[v as usize]) / k as f64;
        let ci = pos.len() as u32;
        pos.push(c);
        let mids: Vec<u32> = (0..k)
            .map(|e| {
                let (a, b) = (f[e], f[(e + 1) % k]);
                *mid.entry(edge_key(a, b)).or_insert_with(|| {
                    pos.push((m.positions[a as usize] + m.positions[b as usize]) * 0.5);
                    (pos.len() - 1) as u32
                })
            })
            .collect();
        for e in 0..k {
            faces.push(vec![f[e], mids[e], ci, mids[(e + k - 1) % k]]);
        }
    }
    PolyMesh { positions: pos, faces, ..Default::default() }
}
