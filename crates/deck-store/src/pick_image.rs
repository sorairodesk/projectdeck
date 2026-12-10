//! UI pick の指示メモに添える画像。認証のないサービスが受け取る入力なので、種類、大きさ、画素の数を
//! 確かめてから置く。
//!
//! 画像は SQLite に入れず、1つのフォルダに `{画像の ID}.{png|jpg}` の名前で置く。ファイル名は ID の
//! 形の文字列だけから作る。どの指示メモにも使われなかった画像も消さない。SQLite のバックアップには
//! 画像が含まれない。

use std::fmt;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::PathBuf;

use deck_api::MAX_IMAGE_BYTES;
use image::{ImageReader, Limits};

use crate::IconFormat;

/// 画素の数の上限。8K（7680×4320）が入る大きさ。
const MAX_PIXELS: u64 = 40_000_000;
/// 画像を展開するときに確保してよいメモリ。小さいファイルが大きな画像に展開されるのを止める。
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
const EXTENSIONS: [(&str, IconFormat); 2] = [("png", IconFormat::Png), ("jpg", IconFormat::Jpeg)];

/// 画像を受け付けない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickImageError {
    TooLarge,
    UnsupportedType,
    /// `Content-Type` と中身の種類が違う。
    TypeMismatch,
    /// 画像として読めない。
    Broken,
    TooManyPixels {
        width: u32,
        height: u32,
    },
}

impl fmt::Display for PickImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PickImageError::TooLarge => write!(
                f,
                "画像は {} MB 以下にする",
                MAX_IMAGE_BYTES / (1024 * 1024)
            ),
            PickImageError::UnsupportedType => f.write_str("画像は PNG か JPEG にする"),
            PickImageError::TypeMismatch => f.write_str("Content-Type と画像の中身の種類が違う"),
            PickImageError::Broken => f.write_str("画像として読めない"),
            PickImageError::TooManyPixels { width, height } => {
                write!(f, "画像の画素が多すぎる（{width}×{height}）")
            }
        }
    }
}

impl std::error::Error for PickImageError {}

/// PNG か JPEG の画像と、その大きさ。
#[derive(Clone, PartialEq, Eq)]
pub struct PickImage {
    format: IconFormat,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

impl fmt::Debug for PickImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PickImage({} {}×{}, {} bytes)",
            self.content_type(),
            self.width,
            self.height,
            self.bytes.len()
        )
    }
}

fn reader(format: IconFormat, bytes: &[u8]) -> ImageReader<Cursor<&[u8]>> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.decoder_format());
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    reader
}

impl PickImage {
    /// 受け取った画像を確かめる。壊れた画像がエージェントの会話に残ると、その後の発言も失敗しうる
    /// ので、最後まで展開できることまで確かめる。
    pub fn check(content_type: &str, bytes: Vec<u8>) -> Result<Self, PickImageError> {
        Self::check_with(content_type, bytes, MAX_PIXELS)
    }

    fn check_with(
        content_type: &str,
        bytes: Vec<u8>,
        max_pixels: u64,
    ) -> Result<Self, PickImageError> {
        if bytes.len() > MAX_IMAGE_BYTES as usize {
            return Err(PickImageError::TooLarge);
        }
        let format = IconFormat::sniff(&bytes).ok_or(PickImageError::UnsupportedType)?;
        match content_type {
            "image/png" | "image/jpeg" if content_type == format.content_type() => {}
            "image/png" | "image/jpeg" => return Err(PickImageError::TypeMismatch),
            _ => return Err(PickImageError::UnsupportedType),
        }
        let (width, height) = reader(format, &bytes)
            .into_dimensions()
            .map_err(|_| PickImageError::Broken)?;
        if u64::from(width) * u64::from(height) > max_pixels {
            return Err(PickImageError::TooManyPixels { width, height });
        }
        reader(format, &bytes)
            .decode()
            .map_err(|_| PickImageError::Broken)?;
        Ok(Self {
            format,
            bytes,
            width,
            height,
        })
    }

    pub fn content_type(&self) -> &'static str {
        self.format.content_type()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }
}

/// 画像のフォルダ。
#[derive(Debug, Clone)]
pub struct PickImageStore {
    dir: PathBuf,
}

impl PickImageStore {
    /// フォルダは、最初に画像を置くときに作る。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// 画像の ID の形でない文字列はパスにしない。
    fn path(&self, id: &str, extension: &str) -> Option<PathBuf> {
        let valid = id.starts_with("pi")
            && id.len() <= 64
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        valid.then(|| self.dir.join(format!("{id}.{extension}")))
    }

    /// 画像を置く。書きかけのファイルが読まれないように、別名で書いてから名前を変える。
    pub fn put(&self, id: &str, image: &PickImage) -> io::Result<()> {
        let extension = EXTENSIONS
            .iter()
            .find(|(_, format)| *format == image.format)
            .map(|(extension, _)| *extension);
        let path = extension
            .and_then(|extension| self.path(id, extension))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        fs::create_dir_all(&self.dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(&image.bytes)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// ID の画像。なければ `None`。
    pub fn get(&self, id: &str) -> io::Result<Option<PickImage>> {
        for (extension, format) in EXTENSIONS {
            let Some(path) = self.path(id, extension) else {
                return Ok(None);
            };
            let file = match fs::File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let mut bytes = Vec::new();
            file.take(u64::from(MAX_IMAGE_BYTES))
                .read_to_end(&mut bytes)?;
            let (width, height) = reader(format, &bytes)
                .into_dimensions()
                .map_err(io::Error::other)?;
            return Ok(Some(PickImage {
                format,
                bytes,
                width,
                height,
            }));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, ImageFormat, RgbImage};

    use super::*;

    fn encode(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(RgbImage::new(width, height))
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn stores_and_reads_png_and_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let store = PickImageStore::new(dir.path().join("ui-picks"));
        assert_eq!(store.get("pi1-a").unwrap(), None);
        for (id, content_type, format, file) in [
            ("pi1-a", "image/png", ImageFormat::Png, "pi1-a.png"),
            ("pi1-b", "image/jpeg", ImageFormat::Jpeg, "pi1-b.jpg"),
        ] {
            let image = PickImage::check(content_type, encode(40, 30, format)).unwrap();
            assert_eq!((image.width(), image.height()), (40, 30));
            store.put(id, &image).unwrap();
            assert!(dir.path().join("ui-picks").join(file).is_file());
            assert_eq!(store.get(id).unwrap(), Some(image));
        }
    }

    #[test]
    fn rejects_other_types_broken_and_huge_images() {
        let png = encode(40, 30, ImageFormat::Png);
        assert_eq!(
            PickImage::check("image/png", b"<svg/>".to_vec()),
            Err(PickImageError::UnsupportedType)
        );
        assert_eq!(
            PickImage::check("image/gif", png.clone()),
            Err(PickImageError::UnsupportedType)
        );
        assert_eq!(
            PickImage::check("image/jpeg", png.clone()),
            Err(PickImageError::TypeMismatch)
        );
        assert_eq!(
            PickImage::check("image/png", png[..40].to_vec()),
            Err(PickImageError::Broken)
        );
        assert_eq!(
            PickImage::check("image/png", vec![0; MAX_IMAGE_BYTES as usize + 1]),
            Err(PickImageError::TooLarge)
        );
        assert_eq!(
            PickImage::check_with("image/png", png, 1199),
            Err(PickImageError::TooManyPixels {
                width: 40,
                height: 30
            })
        );
    }

    #[test]
    fn ids_that_are_not_ids_never_become_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret.png"), b"x").unwrap();
        let store = PickImageStore::new(dir.path().join("ui-picks"));
        assert_eq!(store.get("pi/../../secret").unwrap(), None);
        assert_eq!(store.get("../secret").unwrap(), None);
        let image = PickImage::check("image/png", encode(8, 8, ImageFormat::Png)).unwrap();
        assert!(store.put("../secret", &image).is_err());
    }
}
