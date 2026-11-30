//! FBX : lecture via la bibliothèque C `ufbx` (robuste, très utilisée),
//! écriture d'un FBX binaire 7.4 minimal (un seul maillage, sans matériaux),
//! suffisant pour l'import dans Blender.

use super::file_name;
use crate::math::Vec3;
use crate::mesh::PolyMesh;
use anyhow::{Context, Result, anyhow};
use std::io::Write;
use std::path::Path;

pub fn load(path: &Path) -> Result<PolyMesh> {
    let opts = ufbx::LoadOpts {
        // On ramène tout en mètres, axe Y vers le haut (même convention que glTF/OBJ).
        target_axes: ufbx::CoordinateAxes::right_handed_y_up(),
        target_unit_meters: 1.0,
        ..Default::default()
    };
    let path_str = path.to_str().ok_or_else(|| anyhow!("chemin invalide"))?;
    let scene = ufbx::load_file(path_str, opts)
        .map_err(|e| anyhow!("impossible de lire le FBX {} : {}", file_name(path), e.description))?;
    let mut out = PolyMesh::default();
    for node in scene.nodes.iter() {
        let Some(mesh) = node.mesh.as_ref() else { continue };
        let m = &node.geometry_to_world;
        let base = out.positions.len() as u32;
        for v in mesh.vertices.iter() {
            let p = ufbx::transform_position(m, *v);
            out.positions.push(Vec3::new(p.x, p.y, p.z));
        }
        let mirrored = {
            // Une transformation avec déterminant négatif inverse le sens des faces.
            let c0 = Vec3::new(m.m00, m.m10, m.m20);
            let c1 = Vec3::new(m.m01, m.m11, m.m21);
            let c2 = Vec3::new(m.m02, m.m12, m.m22);
            c0.cross(c1).dot(c2) < 0.0
        };
        for face in mesh.faces.iter() {
            if face.num_indices < 3 {
                continue;
            }
            let mut f: Vec<u32> =
                (0..face.num_indices).map(|k| mesh.vertex_indices[(face.index_begin + k) as usize] + base).collect();
            if mirrored {
                f.reverse();
            }
            out.faces.push(f);
        }
    }
    if out.faces.is_empty() {
        return Err(anyhow!("aucun maillage trouvé dans {}", file_name(path)));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Écriture FBX binaire

enum Prop {
    I32(i32),
    I64(i64),
    F64(f64),
    Str(Vec<u8>),
    ArrF64(Vec<f64>),
    ArrI32(Vec<i32>),
}

struct Node {
    name: &'static str,
    props: Vec<Prop>,
    children: Vec<Node>,
}

fn node(name: &'static str, props: Vec<Prop>, children: Vec<Node>) -> Node {
    Node { name, props, children }
}
fn s(x: &str) -> Prop {
    Prop::Str(x.as_bytes().to_vec())
}
/// Nom d'objet FBX : "Nom\0\x01Classe".
fn obj_name(name: &str, class: &str) -> Prop {
    let mut v = name.as_bytes().to_vec();
    v.extend_from_slice(&[0, 1]);
    v.extend_from_slice(class.as_bytes());
    Prop::Str(v)
}
fn p_int(name: &str, v: i32) -> Node {
    node("P", vec![s(name), s("int"), s("Integer"), s(""), Prop::I32(v)], vec![])
}
fn p_double(name: &str, v: f64) -> Node {
    node("P", vec![s(name), s("double"), s("Number"), s(""), Prop::F64(v)], vec![])
}

fn write_props(buf: &mut Vec<u8>, props: &[Prop]) {
    for p in props {
        match p {
            Prop::I32(v) => {
                buf.push(b'I');
                buf.extend_from_slice(&v.to_le_bytes());
            }
            Prop::I64(v) => {
                buf.push(b'L');
                buf.extend_from_slice(&v.to_le_bytes());
            }
            Prop::F64(v) => {
                buf.push(b'D');
                buf.extend_from_slice(&v.to_le_bytes());
            }
            Prop::Str(v) => {
                buf.push(b'S');
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(v);
            }
            Prop::ArrF64(a) => {
                buf.push(b'd');
                buf.extend_from_slice(&(a.len() as u32).to_le_bytes());
                buf.extend_from_slice(&0u32.to_le_bytes()); // pas de compression
                buf.extend_from_slice(&((a.len() * 8) as u32).to_le_bytes());
                for x in a {
                    buf.extend_from_slice(&x.to_le_bytes());
                }
            }
            Prop::ArrI32(a) => {
                buf.push(b'i');
                buf.extend_from_slice(&(a.len() as u32).to_le_bytes());
                buf.extend_from_slice(&0u32.to_le_bytes());
                buf.extend_from_slice(&((a.len() * 4) as u32).to_le_bytes());
                for x in a {
                    buf.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
    }
}

const NULL_RECORD: [u8; 13] = [0; 13];

fn write_node(buf: &mut Vec<u8>, n: &Node) {
    let start = buf.len();
    buf.extend_from_slice(&[0u8; 12]); // EndOffset, NumProperties, PropertyListLen (remplis après)
    buf.push(n.name.len() as u8);
    buf.extend_from_slice(n.name.as_bytes());
    let pstart = buf.len();
    write_props(buf, &n.props);
    let plen = buf.len() - pstart;
    if !n.children.is_empty() || n.props.is_empty() {
        for c in &n.children {
            write_node(buf, c);
        }
        buf.extend_from_slice(&NULL_RECORD);
    }
    let end = buf.len() as u32;
    buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
    buf[start + 4..start + 8].copy_from_slice(&(n.props.len() as u32).to_le_bytes());
    buf[start + 8..start + 12].copy_from_slice(&(plen as u32).to_le_bytes());
}

pub fn save(path: &Path, mesh: &PolyMesh) -> Result<()> {
    let verts: Vec<f64> = mesh.positions.iter().flat_map(|p| [p.x, p.y, p.z]).collect();
    let mut poly: Vec<i32> = Vec::new();
    for f in &mesh.faces {
        for (k, &i) in f.iter().enumerate() {
            // Le dernier indice de chaque polygone est codé en négatif (-(i+1)).
            poly.push(if k + 1 == f.len() { -(i as i32) - 1 } else { i as i32 });
        }
    }
    let geom_id: i64 = 1_000_001;
    let model_id: i64 = 1_000_002;

    let header = node(
        "FBXHeaderExtension",
        vec![],
        vec![
            node("FBXHeaderVersion", vec![Prop::I32(1003)], vec![]),
            node("FBXVersion", vec![Prop::I32(7400)], vec![]),
            node("Creator", vec![s("remesh")], vec![]),
        ],
    );
    let global = node(
        "GlobalSettings",
        vec![],
        vec![
            node("Version", vec![Prop::I32(1000)], vec![]),
            node(
                "Properties70",
                vec![],
                vec![
                    p_int("UpAxis", 1),
                    p_int("UpAxisSign", 1),
                    p_int("FrontAxis", 2),
                    p_int("FrontAxisSign", 1),
                    p_int("CoordAxis", 0),
                    p_int("CoordAxisSign", 1),
                    p_int("OriginalUpAxis", 1),
                    p_int("OriginalUpAxisSign", 1),
                    // Les données sont en mètres ; l'unité FBX de base est le centimètre.
                    p_double("UnitScaleFactor", 100.0),
                    p_double("OriginalUnitScaleFactor", 100.0),
                ],
            ),
        ],
    );
    let defs = node(
        "Definitions",
        vec![],
        vec![
            node("Version", vec![Prop::I32(100)], vec![]),
            node("Count", vec![Prop::I32(2)], vec![]),
            node("ObjectType", vec![s("Model")], vec![node("Count", vec![Prop::I32(1)], vec![])]),
            node("ObjectType", vec![s("Geometry")], vec![node("Count", vec![Prop::I32(1)], vec![])]),
        ],
    );
    let objects = node(
        "Objects",
        vec![],
        vec![
            node(
                "Geometry",
                vec![Prop::I64(geom_id), obj_name("remesh", "Geometry"), s("Mesh")],
                vec![
                    node("Vertices", vec![Prop::ArrF64(verts)], vec![]),
                    node("PolygonVertexIndex", vec![Prop::ArrI32(poly)], vec![]),
                    node("GeometryVersion", vec![Prop::I32(124)], vec![]),
                ],
            ),
            node(
                "Model",
                vec![Prop::I64(model_id), obj_name("remesh", "Model"), s("Mesh")],
                vec![
                    node("Version", vec![Prop::I32(232)], vec![]),
                    node("Properties70", vec![], vec![]),
                    node("Shading", vec![s("Y")], vec![]),
                    node("Culling", vec![s("CullingOff")], vec![]),
                ],
            ),
        ],
    );
    let conns = node(
        "Connections",
        vec![],
        vec![
            node("C", vec![s("OO"), Prop::I64(model_id), Prop::I64(0)], vec![]),
            node("C", vec![s("OO"), Prop::I64(geom_id), Prop::I64(model_id)], vec![]),
        ],
    );

    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(b"Kaydara FBX Binary  \0");
    buf.extend_from_slice(&[0x1A, 0x00]);
    buf.extend_from_slice(&7400u32.to_le_bytes());
    for n in [header, global, defs, objects, conns] {
        write_node(&mut buf, &n);
    }
    buf.extend_from_slice(&NULL_RECORD);
    // Pied de fichier standard (certains lecteurs le vérifient).
    buf.extend_from_slice(&[
        0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e,
    ]);
    buf.extend_from_slice(&[0u8; 4]);
    let pad = (16 - (buf.len() % 16)) % 16;
    buf.extend(std::iter::repeat_n(0u8, if pad == 0 { 16 } else { pad }));
    buf.extend_from_slice(&7400u32.to_le_bytes());
    buf.extend_from_slice(&[0u8; 120]);
    buf.extend_from_slice(&[
        0xf8, 0x5a, 0x8c, 0x6a, 0xde, 0xf5, 0xd9, 0x7e, 0xec, 0xe9, 0x0c, 0xe3, 0x75, 0x8f, 0x29, 0x0b,
    ]);
    let mut f = std::fs::File::create(path).with_context(|| format!("impossible de créer {}", file_name(path)))?;
    f.write_all(&buf)?;
    Ok(())
}
