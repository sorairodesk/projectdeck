//! 企画のアイコン。届いた PNG か JPEG を egui の画像にして、版ごとに持つ。

use std::collections::HashMap;
use std::fmt;
use std::io::Cursor;

use egui::{
    Align2, ColorImage, Context, FontId, Rect, Sense, TextureHandle, TextureOptions, Ui, Vec2,
};
use image::{ImageReader, Limits};

use super::theme::palette;

/// 画面に出す大きさより十分に大きく、画素の細かい画面でも荒れない1辺の上限。
const TEXTURE_SIDE: u32 = 128;
const MAX_DECODE_BYTES: u64 = 16 * 1024 * 1024;

/// 版ごとの画像。読めなかった版は `None` を覚えて、毎回読み直さない。
#[derive(Default)]
pub struct Textures(HashMap<String, Option<TextureHandle>>);

impl fmt::Debug for Textures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl Textures {
    pub fn get(&mut self, context: &Context, version: &str, bytes: &[u8]) -> Option<TextureHandle> {
        if let Some(texture) = self.0.get(version) {
            return texture.clone();
        }
        let texture = decode(bytes).map(|image| {
            context.load_texture(format!("icon-{version}"), image, TextureOptions::LINEAR)
        });
        self.0.insert(version.to_owned(), texture.clone());
        texture
    }

    /// 版の画像を画面に出せる形にできたか。
    #[cfg(test)]
    pub(super) fn is_loaded(&self, version: &str) -> bool {
        matches!(self.0.get(version), Some(Some(_)))
    }
}

fn decode(bytes: &[u8]) -> Option<ColorImage> {
    // サービスは中身を作り直さずに返す。圧縮されたチャンクが大きく展開される画像に備えて、
    // 画面でも上限を付ける（既定は 512 MiB）。
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let image = if image.width().max(image.height()) > TEXTURE_SIDE {
        image.thumbnail(TEXTURE_SIDE, TEXTURE_SIDE)
    } else {
        image
    };
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

/// `size` 四方にアイコンを描く。画像がなければ、名前の頭文字を出す。
pub fn draw(ui: &mut Ui, texture: Option<&TextureHandle>, name: &str, size: f32) {
    let p = palette(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let radius = size / 5.0;
    match texture {
        Some(texture) => {
            // 正方形でない画像は、縦横の比を保って中央に置く。
            let source = texture.size_vec2();
            let shown = source * (size / source.x.max(source.y));
            egui::Image::new(texture)
                .corner_radius(radius)
                .paint_at(ui, Rect::from_center_size(rect.center(), shown));
        }
        None => {
            let painter = ui.painter();
            painter.rect_filled(rect, radius, p.sunken);
            let initial: String = name.chars().take(1).collect();
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                initial,
                FontId::proportional(size * 0.5),
                p.ink2,
            );
        }
    }
}
