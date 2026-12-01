//! Petits outils pour les textures : chargement, échantillonnage, espaces de couleur.

use crate::mesh::Image;
use std::path::Path;
use std::sync::Arc;

/// sRGB (0..1) -> linéaire.
#[inline]
pub fn to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Linéaire -> sRGB (0..1).
#[inline]
pub fn to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// Décode une image (PNG, JPEG, WebP) depuis des octets.
pub fn decode(bytes: &[u8]) -> Option<Arc<Image>> {
    image::load_from_memory(bytes).ok().map(|i| Arc::new(i.to_rgba8()))
}

/// Charge une image depuis un fichier. `name` peut contenir des options (ex. « -s 1 1 1 a.png »)
/// ou un chemin d'une autre machine : on essaie plusieurs variantes autour de `base`.
pub fn load_file(base: &Path, name: &str) -> Option<Arc<Image>> {
    let name = name.trim().replace('\\', "/");
    let mut candidates = vec![base.join(&name), Path::new(&name).to_path_buf()];
    if let Some(last) = name.split_whitespace().last() {
        candidates.push(base.join(last));
    }
    if let Some(file) = Path::new(&name).file_name() {
        candidates.push(base.join(file));
        candidates.push(base.join("textures").join(file));
    }
    candidates.iter().find_map(|p| std::fs::read(p).ok()).and_then(|b| decode(&b))
}

/// Lecture bilinéaire (texture répétée), UV en convention OBJ (v = 0 en bas).
/// Renvoie une couleur RGBA en sRGB 0..1.
pub fn sample(img: &Image, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let x = u.rem_euclid(1.0) * w - 0.5;
    let y = (1.0 - v.rem_euclid(1.0)) * h - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let px = |xi: f32, yi: f32| {
        let xi = (xi as i64).rem_euclid(img.width() as i64) as u32;
        let yi = (yi as i64).rem_euclid(img.height() as i64) as u32;
        img.get_pixel(xi, yi).0
    };
    let (a, b, c, d) = (px(x0, y0), px(x0 + 1.0, y0), px(x0, y0 + 1.0), px(x0 + 1.0, y0 + 1.0));
    std::array::from_fn(|k| {
        let top = a[k] as f32 * (1.0 - fx) + b[k] as f32 * fx;
        let bot = c[k] as f32 * (1.0 - fx) + d[k] as f32 * fx;
        (top * (1.0 - fy) + bot * fy) / 255.0
    })
}

/// Lecture bilinéaire comme `sample`, mais le mélange se fait en linéaire (le bon espace
/// pour moyenner des couleurs) avec une précision flottante. Renvoie du RGB linéaire.
pub fn sample_linear(img: &Image, u: f32, v: f32) -> [f32; 3] {
    static LUT: std::sync::LazyLock<[f32; 256]> =
        std::sync::LazyLock::new(|| std::array::from_fn(|i| to_linear(i as f32 / 255.0)));
    let (w, h) = (img.width() as f32, img.height() as f32);
    let x = u.rem_euclid(1.0) * w - 0.5;
    let y = (1.0 - v.rem_euclid(1.0)) * h - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let px = |xi: f32, yi: f32| {
        let xi = (xi as i64).rem_euclid(img.width() as i64) as u32;
        let yi = (yi as i64).rem_euclid(img.height() as i64) as u32;
        img.get_pixel(xi, yi).0
    };
    let (a, b, c, d) = (px(x0, y0), px(x0 + 1.0, y0), px(x0, y0 + 1.0), px(x0 + 1.0, y0 + 1.0));
    std::array::from_fn(|k| {
        let l = |p: [u8; 4]| LUT[p[k] as usize];
        let top = l(a) * (1.0 - fx) + l(b) * fx;
        let bot = l(c) * (1.0 - fx) + l(d) * fx;
        top * (1.0 - fy) + bot * fy
    })
}

/// Encode une image (8 ou 16 bits) en PNG.
pub fn encode_png<P>(img: &image::ImageBuffer<P, Vec<P::Subpixel>>) -> anyhow::Result<Vec<u8>>
where
    P: image::Pixel + image::PixelWithColorType,
    [P::Subpixel]: image::EncodableLayout,
{
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}
