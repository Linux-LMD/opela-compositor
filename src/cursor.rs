//! Curseur : thème xcursor (nom demandé par le client, « default » sinon), avec une flèche
//! dessinée en code si aucun thème n'est installé.

use std::{collections::HashMap, io::Read, time::Duration};

use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::{Logical, Point, Transform},
};
use xcursor::{
    parser::{parse_xcursor, Image},
    CursorTheme,
};

pub struct Cursor {
    theme: CursorTheme,
    size: u32,
    icons: HashMap<String, Vec<Image>>,
    buffers: HashMap<(String, u32, usize), MemoryRenderBuffer>,
}

impl Cursor {
    pub fn load() -> Self {
        let name = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into());
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(24);
        Self {
            theme: CursorTheme::load(&name),
            size,
            icons: HashMap::new(),
            buffers: HashMap::new(),
        }
    }

    fn icon(&mut self, name: &str) -> &Vec<Image> {
        if !self.icons.contains_key(name) {
            let images = load_icon(&self.theme, name)
                .or_else(|| load_icon(&self.theme, "default"))
                .unwrap_or_else(|| {
                    tracing::warn!("aucun thème de curseur : flèche de secours");
                    vec![fallback_arrow()]
                });
            self.icons.insert(name.to_owned(), images);
        }
        &self.icons[name]
    }

    /// Tampon à dessiner et point chaud (en pixels logiques du tampon).
    pub fn image(
        &mut self,
        name: &str,
        scale: u32,
        time: Duration,
    ) -> (MemoryRenderBuffer, Point<i32, Logical>) {
        let size = self.size * scale;
        let icons = self.icon(name);
        let image = frame(time.as_millis() as u32, size, icons).clone();
        let key = (name.to_owned(), scale, image_index(icons, &image));
        let hotspot = Point::from((image.xhot as i32, image.yhot as i32));
        let buffer = self
            .buffers
            .entry(key)
            .or_insert_with(|| {
                MemoryRenderBuffer::from_slice(
                    &image.pixels_rgba,
                    Fourcc::Argb8888,
                    (image.width as i32, image.height as i32),
                    scale as i32,
                    Transform::Normal,
                    None,
                )
            })
            .clone();
        (buffer, hotspot)
    }
}

fn image_index(images: &[Image], wanted: &Image) -> usize {
    images.iter().position(|i| i == wanted).unwrap_or(0)
}

fn nearest(size: u32, images: &[Image]) -> impl Iterator<Item = &Image> {
    let best = images
        .iter()
        .min_by_key(|i| (size as i32 - i.size as i32).abs())
        .expect("liste d'images non vide");
    images
        .iter()
        .filter(move |i| i.width == best.width && i.height == best.height)
}

/// Image à afficher à l'instant `millis` pour un curseur animé.
fn frame(mut millis: u32, size: u32, images: &[Image]) -> &Image {
    let total: u32 = nearest(size, images).map(|i| i.delay).sum();
    if total == 0 {
        return nearest(size, images).next().expect("non vide");
    }
    millis %= total;
    for image in nearest(size, images) {
        if millis < image.delay {
            return image;
        }
        millis -= image.delay;
    }
    nearest(size, images).next().expect("non vide")
}

fn load_icon(theme: &CursorTheme, name: &str) -> Option<Vec<Image>> {
    let path = theme.load_icon(name)?;
    let mut data = Vec::new();
    std::fs::File::open(path).ok()?.read_to_end(&mut data).ok()?;
    parse_xcursor(&data).filter(|v| !v.is_empty())
}

/// Flèche 12×19 : blanc cerné de noir.
fn fallback_arrow() -> Image {
    const W: usize = 12;
    const H: usize = 19;
    let mut px = vec![0u8; W * H * 4];
    let mut set = |x: usize, y: usize, rgba: [u8; 4]| px[(y * W + x) * 4..][..4].copy_from_slice(&rgba);
    for y in 0..H {
        // Triangle de largeur croissante : le bord est noir, l'intérieur blanc.
        let width = (y / 2 + 1).min(W);
        for x in 0..width {
            let edge = x == 0 || x + 1 == width || y + 1 == H;
            set(
                x,
                y,
                if edge {
                    [0, 0, 0, 255]
                } else {
                    [255, 255, 255, 255]
                },
            );
        }
    }
    Image {
        size: 24,
        width: W as u32,
        height: H as u32,
        xhot: 0,
        yhot: 0,
        delay: 0,
        pixels_rgba: px,
        pixels_argb: vec![],
    }
}

/// Image brute du curseur « default » (pour XWayland, qui veut des pixels RGBA).
pub fn raw_default(cursor: &mut Cursor) -> Image {
    let size = cursor.size;
    frame(0, size, cursor.icon("default")).clone()
}
