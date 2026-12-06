//! Turns raw image bytes from the phone into cached GPUI images (app-wide).

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::{App, Global, Image, ImageFormat};

#[derive(Default)]
pub struct ImageCache {
    by_ptr: HashMap<usize, (Arc<Vec<u8>>, Arc<Image>)>,
}

impl Global for ImageCache {}

fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xFF, 0xD8, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', ..] => Some(ImageFormat::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
        [b'B', b'M', ..] => Some(ImageFormat::Bmp),
        _ => None,
    }
}

impl ImageCache {
    pub fn get(&mut self, bytes: &Arc<Vec<u8>>) -> Option<Arc<Image>> {
        let key = Arc::as_ptr(bytes) as usize;
        if let Some((_, img)) = self.by_ptr.get(&key) {
            return Some(img.clone());
        }
        let fmt = format_of(bytes)?;
        let img = Arc::new(Image::from_bytes(fmt, bytes.as_ref().clone()));
        // Keep the source Arc alive so the pointer key stays unique.
        self.by_ptr.insert(key, (bytes.clone(), img.clone()));
        Some(img)
    }
}

pub fn image(bytes: &Arc<Vec<u8>>, cx: &mut App) -> Option<Arc<Image>> {
    cx.default_global::<ImageCache>().get(bytes)
}
