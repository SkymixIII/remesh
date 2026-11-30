//! remesh : remaillage en quads de scans 3D (OBJ, GLB/glTF, FBX).

use anyhow::Result;
use clap::Parser;
use remesh::mesh::Shading;
use remesh::{Options, io, remesh};
use std::path::PathBuf;
use std::time::Instant;

/// Remaillage en quads (quad remesh) de scans 3D, pour Blender.
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Fichier d'entrée (.obj, .glb, .gltf, .fbx)
    input: PathBuf,

    /// Fichier de sortie (.obj, .fbx ou .glb). Par défaut : <entrée>_remesh.obj,
    /// ou <entrée>_remesh.fbx si le scan a des couleurs (textures)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Nombre de faces visé (approximatif)
    #[arg(short, long, default_value_t = 5000)]
    faces: usize,

    /// Garde quelques triangles/pentagones au lieu de produire 100 % de quads
    /// (topologie un peu plus fidèle, faces plus grandes)
    #[arg(long)]
    quad_dominant: bool,

    /// Nombre d'itérations de lissage des champs à chaque niveau
    #[arg(long, default_value_t = 8)]
    iterations: usize,

    /// Itérations de lissage + recollage sur la surface après extraction
    #[arg(long, default_value_t = 5)]
    relax: usize,

    /// Lissage des normales (utile pour les scans bruités ; 0 pour désactiver)
    #[arg(long, default_value_t = 3)]
    normal_smoothing: usize,

    /// Désactive le nettoyage du maillage d'entrée
    #[arg(long)]
    no_clean: bool,

    /// Distance de fusion des sommets (fraction de la taille de l'objet)
    #[arg(long, default_value_t = 1e-6)]
    weld: f64,

    /// Supprime les morceaux isolés plus petits que cette fraction du maillage
    #[arg(long, default_value_t = 0.01)]
    min_component: f64,

    /// Graine aléatoire (même graine = même résultat)
    #[arg(long, default_value_t = 1)]
    seed: u64,

    /// Densité adaptative, de 0 (quads de taille uniforme) à 1 : petits quads dans les zones
    /// anguleuses ou très courbées, grands quads sur les zones plates. Essaie 0.5
    #[arg(short, long, default_value_t = 0.0)]
    adaptive: f64,

    /// Ombrage des quads : auto (lisse, arêtes vives gardées), smooth (tout lisse), flat (facettes)
    #[arg(long, value_enum, default_value_t = ShadingArg::Auto)]
    shading: ShadingArg,

    /// Angle (en degrés) au-delà duquel une arête reste vive, avec --shading auto
    #[arg(long, default_value_t = 30.0)]
    auto_angle: f32,

    /// Ne transfère pas la couleur (texture) du scan sur le résultat
    #[arg(long)]
    no_textures: bool,

    /// Taille de la texture générée, en pixels (côté du carré)
    #[arg(long, default_value_t = 2048)]
    texture_size: u32,

    /// Ne génère pas de carte de normales (détails fins du scan)
    #[arg(long)]
    no_normal_map: bool,

    /// Nombre de threads (0 = tous les cœurs)
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum ShadingArg {
    Auto,
    Smooth,
    Flat,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("Erreur : {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();
    if args.threads > 0 {
        rayon::ThreadPoolBuilder::new().num_threads(args.threads).build_global().ok();
    }
    let t_all = Instant::now();

    let t = Instant::now();
    let input = io::load(&args.input)?;
    println!(
        "Lecture      : {} sommets, {} faces ({:.2} s)",
        input.positions.len(),
        input.faces.len(),
        t.elapsed().as_secs_f64()
    );

    let opts = Options {
        faces: args.faces,
        quad_dominant: args.quad_dominant,
        iterations: args.iterations,
        relax: args.relax,
        normal_smoothing: args.normal_smoothing,
        clean: !args.no_clean,
        weld: args.weld,
        min_component: args.min_component,
        seed: args.seed,
        adaptive: args.adaptive,
        shading: match args.shading {
            ShadingArg::Auto => Shading::Auto(args.auto_angle),
            ShadingArg::Smooth => Shading::Smooth,
            ShadingArg::Flat => Shading::Flat,
        },
        textures: !args.no_textures,
        texture_size: args.texture_size,
        normal_map: !args.no_normal_map,
    };
    let out = remesh(&input, &opts, &|msg| println!("{msg}"))?;

    // Par défaut : OBJ, ou FBX quand il y a des textures (quads + couleur + normales dans Blender).
    let textured = out.look.materials.iter().any(|m| m.texture.is_some());
    let output = args.output.clone().unwrap_or_else(|| {
        let stem = args.input.file_stem().and_then(|s| s.to_str()).unwrap_or("mesh");
        args.input.with_file_name(format!("{stem}_remesh.{}", if textured { "fbx" } else { "obj" }))
    });

    io::save(&output, &out)?;
    let (t3, q4, o) = out.face_stats();
    println!(
        "Résultat     : {} sommets, {} faces ({} quads, {} triangles, {} autres) -> {}",
        out.positions.len(),
        out.faces.len(),
        q4,
        t3,
        o,
        output.display()
    );
    if textured && !output.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb")) {
        let stem = output.file_stem().and_then(|s| s.to_str()).unwrap_or("remesh");
        let normal = if opts.normal_map { format!(", {stem}_normal.png") } else { String::new() };
        println!("Textures     : {stem}_color.png{normal} (à garder à côté du fichier)");
    }
    println!("Temps total  : {:.2} s", t_all.elapsed().as_secs_f64());
    Ok(())
}
