//! FBX : lecture via la bibliothèque C `ufbx` (robuste, très utilisée),
//! écriture d'un FBX binaire 7.4 minimal (un seul maillage, sans matériaux),
//! suffisant pour l'import dans Blender.

use super::file_name;
use crate::math::Vec3;
use crate::mesh::{Material, PolyMesh};
use crate::texture;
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
    let base_dir = path.parent().unwrap_or(Path::new("."));
    // Matériaux : un par matériau FBX rencontré (identifié par son id d'élément).
    let mut mat_ids: crate::math::HashMap<u32, u32> = Default::default();
    let mut face_uv: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut any_uv = false;
    let mut colors: Vec<[f32; 3]> = Vec::new();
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
        // Couleurs de sommets (par coin dans le FBX : on garde la dernière vue par sommet).
        if mesh.vertex_color.exists {
            colors.resize(out.positions.len(), [1.0; 3]);
            for k in 0..mesh.num_indices {
                let c = mesh.vertex_color.values[mesh.vertex_color.indices[k] as usize];
                let v = base as usize + mesh.vertex_indices[k] as usize;
                colors[v] =
                    [texture::to_linear(c.x as f32), texture::to_linear(c.y as f32), texture::to_linear(c.z as f32)];
            }
        } else if !colors.is_empty() {
            colors.resize(out.positions.len(), [1.0; 3]);
        }
        let has_uv = mesh.vertex_uv.exists;
        any_uv |= has_uv;
        let local_mats: Vec<u32> = mesh
            .materials
            .iter()
            .map(|mat| {
                *mat_ids.entry(mat.element.element_id).or_insert_with(|| {
                    out.look.materials.push(read_material(mat, base_dir));
                    (out.look.materials.len() - 1) as u32
                })
            })
            .collect();
        for (fi, face) in mesh.faces.iter().enumerate() {
            if face.num_indices < 3 {
                continue;
            }
            let ks: Vec<usize> = (0..face.num_indices).map(|k| (face.index_begin + k) as usize).collect();
            let mut f: Vec<u32> = ks.iter().map(|&k| mesh.vertex_indices[k] + base).collect();
            let mut uv: Vec<[f32; 2]> = ks
                .iter()
                .map(|&k| {
                    if has_uv {
                        let t = mesh.vertex_uv.values[mesh.vertex_uv.indices[k] as usize];
                        [t.x as f32, t.y as f32]
                    } else {
                        [0.0, 0.0]
                    }
                })
                .collect();
            if mirrored {
                f.reverse();
                uv.reverse();
            }
            out.faces.push(f);
            face_uv.push(uv);
            let mi = mesh.face_material.get(fi).and_then(|&i| local_mats.get(i as usize)).copied();
            out.look.face_material.push(mi.unwrap_or(u32::MAX));
        }
    }
    // Faces sans matériau : matériau par défaut ajouté à la fin.
    if out.look.face_material.contains(&u32::MAX) || out.look.materials.is_empty() {
        out.look.materials.push(Material::default());
        let d = (out.look.materials.len() - 1) as u32;
        for m in &mut out.look.face_material {
            if *m == u32::MAX {
                *m = d;
            }
        }
    }
    if any_uv {
        out.look.face_uv = face_uv;
    }
    if !colors.is_empty() {
        colors.resize(out.positions.len(), [1.0; 3]);
        out.look.vertex_colors = colors;
    }
    if out.faces.is_empty() {
        return Err(anyhow!("aucun maillage trouvé dans {}", file_name(path)));
    }
    Ok(out)
}

/// Couleur de base et texture d'un matériau FBX (texture intégrée ou fichier à côté).
fn read_material(mat: &ufbx::Material, base_dir: &Path) -> Material {
    let (pbr, fbx) = (&mat.pbr.base_color, &mat.fbx.diffuse_color);
    let tex: Option<&ufbx::Texture> = pbr.texture.as_deref().or(fbx.texture.as_deref());
    let texture = tex.and_then(|t| {
        if !t.content.is_empty()
            && let Some(img) = texture::decode(&t.content)
        {
            return Some(img);
        }
        [&*t.absolute_filename, &*t.relative_filename, &*t.filename]
            .iter()
            .filter(|n| !n.is_empty())
            .find_map(|n| texture::load_file(base_dir, n))
    });
    let c = if pbr.has_value {
        pbr.value_vec4
    } else if fbx.has_value {
        fbx.value_vec4
    } else {
        ufbx::Vec4 { x: 1.0, y: 1.0, z: 1.0, w: 1.0 }
    };
    // Avec une texture, la couleur FBX est souvent un gris par défaut : on l'ignore.
    let color = if texture.is_some() { [1.0; 4] } else { [c.x as f32, c.y as f32, c.z as f32, 1.0] };
    Material { name: mat.element.name.to_string(), color, texture, normal_map: None }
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

fn p_color(name: &str, c: [f64; 3]) -> Node {
    node("P", vec![s(name), s("Color"), s(""), s("A"), Prop::F64(c[0]), Prop::F64(c[1]), Prop::F64(c[2])], vec![])
}
fn p_string(name: &str, v: &str) -> Node {
    node("P", vec![s(name), s("KString"), s("XRefUrl"), s(""), s(v)], vec![])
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

    // Apparence : normales, UV, matériaux et textures (fichiers PNG à côté du .fbx).
    let mut layers: Vec<Node> = Vec::new();
    let mut extra_objects: Vec<Node> = Vec::new();
    let mut extra_conns: Vec<Node> = Vec::new();
    let (mut n_mat, mut n_tex) = (0, 0);
    let elem = |kind: &'static str, name: &str, mapping: &str, reference: &str, data: Vec<Node>| {
        let mut ch = vec![
            node("Version", vec![Prop::I32(101)], vec![]),
            node("Name", vec![s(name)], vec![]),
            node("MappingInformationType", vec![s(mapping)], vec![]),
            node("ReferenceInformationType", vec![s(reference)], vec![]),
        ];
        ch.extend(data);
        node(kind, vec![Prop::I32(0)], ch)
    };
    let le = |kind: &str| {
        node(
            "LayerElement",
            vec![],
            vec![node("Type", vec![s(kind)], vec![]), node("TypedIndex", vec![Prop::I32(0)], vec![])],
        )
    };
    // Normales par coin (ombrage lisse, net ou automatique) et lissage par face.
    let normals: Vec<f64> = mesh.corner_normals().iter().flatten().flat_map(|n| [n.x, n.y, n.z]).collect();
    layers.push(elem(
        "LayerElementNormal",
        "",
        "ByPolygonVertex",
        "Direct",
        vec![node("Normals", vec![Prop::ArrF64(normals)], vec![])],
    ));
    let smooth = (mesh.look.shading != crate::mesh::Shading::Flat) as i32;
    layers.push(elem(
        "LayerElementSmoothing",
        "",
        "ByPolygon",
        "Direct",
        vec![node("Smoothing", vec![Prop::ArrI32(vec![smooth; mesh.faces.len()])], vec![])],
    ));
    let mut layer_children =
        vec![node("Version", vec![Prop::I32(100)], vec![]), le("LayerElementNormal"), le("LayerElementSmoothing")];
    let tex = super::textured(mesh);
    if let Some(t) = &tex {
        let uv: Vec<f64> = t.uv.iter().flatten().flat_map(|q| [q[0] as f64, q[1] as f64]).collect();
        let uv_index: Vec<i32> = (0..uv.len() as i32 / 2).collect();
        let mats: Vec<i32> = t.face_material.iter().map(|&m| m as i32).collect();
        layers.push(elem(
            "LayerElementUV",
            "UVMap",
            "ByPolygonVertex",
            "IndexToDirect",
            vec![node("UV", vec![Prop::ArrF64(uv)], vec![]), node("UVIndex", vec![Prop::ArrI32(uv_index)], vec![])],
        ));
        layers.push(elem(
            "LayerElementMaterial",
            "",
            "ByPolygon",
            "IndexToDirect",
            vec![node("Materials", vec![Prop::ArrI32(mats)], vec![])],
        ));
        layer_children.extend([le("LayerElementUV"), le("LayerElementMaterial")]);
    }
    layers.push(node("Layer", vec![Prop::I32(0)], layer_children));
    if let Some(t) = tex {
        let files = super::write_texture_files(path, t.materials)?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let dir = std::fs::canonicalize(dir).unwrap_or(dir.to_path_buf());
        let mut next_id: i64 = 2_000_000;
        for (mi, (m, tf)) in t.materials.iter().zip(&files).enumerate() {
            let mat_id = next_id;
            next_id += 1;
            let c = m.color;
            let name = if m.name.is_empty() { format!("material_{mi}") } else { m.name.clone() };
            extra_objects.push(node(
                "Material",
                vec![Prop::I64(mat_id), obj_name(&name, "Material"), s("")],
                vec![
                    node("Version", vec![Prop::I32(102)], vec![]),
                    node("ShadingModel", vec![s("phong")], vec![]),
                    node("MultiLayer", vec![Prop::I32(0)], vec![]),
                    node(
                        "Properties70",
                        vec![],
                        vec![
                            p_color("DiffuseColor", [c[0] as f64, c[1] as f64, c[2] as f64]),
                            p_double("DiffuseFactor", 1.0),
                            p_color("SpecularColor", [0.0; 3]),
                            p_double("SpecularFactor", 0.0),
                            p_double("Shininess", 2.0),
                        ],
                    ),
                ],
            ));
            n_mat += 1;
            extra_conns.push(node("C", vec![s("OO"), Prop::I64(mat_id), Prop::I64(model_id)], vec![]));
            for (file, slot) in [(&tf.color, "DiffuseColor"), (&tf.normal, "NormalMap")] {
                let Some(file) = file else { continue };
                let (tex_id, vid_id) = (next_id, next_id + 1);
                next_id += 2;
                let abs = dir.join(file).to_string_lossy().into_owned();
                extra_objects.push(node(
                    "Video",
                    vec![Prop::I64(vid_id), obj_name(file, "Video"), s("Clip")],
                    vec![
                        node("Type", vec![s("Clip")], vec![]),
                        node("Properties70", vec![], vec![p_string("Path", &abs)]),
                        node("UseMipMap", vec![Prop::I32(0)], vec![]),
                        node("Filename", vec![s(&abs)], vec![]),
                        node("RelativeFilename", vec![s(file)], vec![]),
                    ],
                ));
                extra_objects.push(node(
                    "Texture",
                    vec![Prop::I64(tex_id), obj_name(file, "Texture"), s("")],
                    vec![
                        node("Type", vec![s("TextureVideoClip")], vec![]),
                        node("Version", vec![Prop::I32(202)], vec![]),
                        node("TextureName", vec![obj_name(file, "Texture")], vec![]),
                        node("Media", vec![obj_name(file, "Video")], vec![]),
                        node("FileName", vec![s(&abs)], vec![]),
                        node("RelativeFilename", vec![s(file)], vec![]),
                    ],
                ));
                n_tex += 1;
                extra_conns.push(node("C", vec![s("OO"), Prop::I64(vid_id), Prop::I64(tex_id)], vec![]));
                extra_conns.push(node("C", vec![s("OP"), Prop::I64(tex_id), Prop::I64(mat_id), s(slot)], vec![]));
            }
        }
    }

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
            node("Count", vec![Prop::I32(2 + n_mat + 2 * n_tex)], vec![]),
            node("ObjectType", vec![s("Model")], vec![node("Count", vec![Prop::I32(1)], vec![])]),
            node("ObjectType", vec![s("Geometry")], vec![node("Count", vec![Prop::I32(1)], vec![])]),
            node("ObjectType", vec![s("Material")], vec![node("Count", vec![Prop::I32(n_mat)], vec![])]),
            node("ObjectType", vec![s("Texture")], vec![node("Count", vec![Prop::I32(n_tex)], vec![])]),
            node("ObjectType", vec![s("Video")], vec![node("Count", vec![Prop::I32(n_tex)], vec![])]),
        ],
    );
    let mut geom_children = vec![
        node("Vertices", vec![Prop::ArrF64(verts)], vec![]),
        node("PolygonVertexIndex", vec![Prop::ArrI32(poly)], vec![]),
        node("GeometryVersion", vec![Prop::I32(124)], vec![]),
    ];
    geom_children.extend(layers);
    let mut objects = node(
        "Objects",
        vec![],
        vec![
            node("Geometry", vec![Prop::I64(geom_id), obj_name("remesh", "Geometry"), s("Mesh")], geom_children),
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
    objects.children.extend(extra_objects);
    let mut conns = node(
        "Connections",
        vec![],
        vec![
            node("C", vec![s("OO"), Prop::I64(model_id), Prop::I64(0)], vec![]),
            node("C", vec![s("OO"), Prop::I64(geom_id), Prop::I64(model_id)], vec![]),
        ],
    );
    conns.children.extend(extra_conns);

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
