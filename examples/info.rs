//! Affiche le contenu d'un fichier 3D tel que remesh le lit :
//! cargo run --release --example info -- scan.glb
fn main() {
    for arg in std::env::args().skip(1) {
        match remesh::io::load(std::path::Path::new(&arg)) {
            Ok(m) => {
                let (lo, hi) = remesh::mesh::bbox(&m.positions);
                println!(
                    "{arg} : {} sommets, {} faces, boîte [{:.3} {:.3} {:.3}] -> [{:.3} {:.3} {:.3}]",
                    m.positions.len(),
                    m.faces.len(),
                    lo.x,
                    lo.y,
                    lo.z,
                    hi.x,
                    hi.y,
                    hi.z
                );
            }
            Err(e) => println!("{arg} : erreur : {e:#}"),
        }
    }
}
