//! 企画のアイコンの画像。認証のないサービスが受け取る入力なので、種類と大きさを確かめてから置く。
//!
//! 画像は SQLite に入れず、1つのフォルダに版（内容の SHA-256 の先頭32桁）の名前で置く。表は
//! 企画ごとの版だけを持つ。ファイル名は版だけから作り、企画の ID など外の値をパスに入れない。
//! SQLite のバックアップには画像が含まれない。画像がなくなっても、利用者が登録し直せる。

use std::fmt;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::PathBuf;

use deck_api::{PROJECT_ICON_MAX_BYTES, PROJECT_ICON_MAX_SIDE, PROJECT_ICON_MIN_SIDE};
use image::{ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};

const VERSION_CHARS: usize = 32;
/// 画像を展開するときに確保してよいメモリ。小さいファイルが大きな画像に展開されるのを止める。
const MAX_DECODE_BYTES: u64 = 16 * 1024 * 1024;

/// 受け付ける画像の種類。SVG はスクリプトを含められるので受け付けない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconFormat {
    Png,
    Jpeg,
}

impl IconFormat {
    pub fn content_type(self) -> &'static str {
        match self {
            IconFormat::Png => "image/png",
            IconFormat::Jpeg => "image/jpeg",
        }
    }

    /// 先頭のバイトから種類を決める。拡張子や `Content-Type` は信じない。
    pub(crate) fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(IconFormat::Png)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(IconFormat::Jpeg)
        } else {
            None
        }
    }

    pub(crate) fn decoder_format(self) -> ImageFormat {
        match self {
            IconFormat::Png => ImageFormat::Png,
            IconFormat::Jpeg => ImageFormat::Jpeg,
        }
    }
}

/// アイコンを受け付けない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconError {
    TooLarge,
    UnsupportedType,
    /// `Content-Type` と中身の種類が違う。
    TypeMismatch,
    /// 画像として読めない。
    Broken,
    BadDimensions {
        width: u32,
        height: u32,
    },
}

impl fmt::Display for IconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IconError::TooLarge => write!(
                f,
                "アイコンは {} KB 以下にする",
                PROJECT_ICON_MAX_BYTES / 1024
            ),
            IconError::UnsupportedType => f.write_str("アイコンは PNG か JPEG にする"),
            IconError::TypeMismatch => f.write_str("Content-Type と画像の中身の種類が違う"),
            IconError::Broken => f.write_str("画像として読めない"),
            IconError::BadDimensions { width, height } => write!(
                f,
                "アイコンは1辺 {PROJECT_ICON_MIN_SIDE} 以上 {PROJECT_ICON_MAX_SIDE} 以下で、\
                 正方形に近い画像にする（{width}×{height}）"
            ),
        }
    }
}

impl std::error::Error for IconError {}

/// 確かめ終えた画像。[`IconImage::check`] でだけ作れる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    format: IconFormat,
    bytes: Vec<u8>,
    version: String,
}

impl IconImage {
    /// 大きさ、種類、画素の大きさを確かめ、最後まで展開できることを確かめる。
    pub fn check(content_type: &str, bytes: &[u8]) -> Result<Self, IconError> {
        if bytes.len() > PROJECT_ICON_MAX_BYTES {
            return Err(IconError::TooLarge);
        }
        let declared = match content_type {
            "image/png" => IconFormat::Png,
            "image/jpeg" => IconFormat::Jpeg,
            _ => return Err(IconError::UnsupportedType),
        };
        let format = IconFormat::sniff(bytes).ok_or(IconError::UnsupportedType)?;
        if format != declared {
            return Err(IconError::TypeMismatch);
        }
        // 大きさを読むだけでも、PNG は画素の前の圧縮されたチャンク（iCCP など）を展開する。
        // 既定の上限は 512 MiB なので、どの読み取りにも小さい上限を付ける。
        let reader = || {
            let mut reader = ImageReader::with_format(Cursor::new(bytes), format.decoder_format());
            let mut limits = Limits::default();
            limits.max_alloc = Some(MAX_DECODE_BYTES);
            reader.limits(limits);
            reader
        };
        // 先に見出しの大きさだけを読み、大きすぎる画像は展開しない。
        let (width, height) = reader().into_dimensions().map_err(|_| IconError::Broken)?;
        let (short, long) = (width.min(height), width.max(height));
        if short < PROJECT_ICON_MIN_SIDE
            || long > PROJECT_ICON_MAX_SIDE
            || u64::from(long) * 10 > u64::from(short) * 11
        {
            return Err(IconError::BadDimensions { width, height });
        }
        reader().decode().map_err(|_| IconError::Broken)?;
        let version = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()[..VERSION_CHARS]
            .to_owned();
        Ok(Self {
            format,
            bytes: bytes.to_vec(),
            version,
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn format(&self) -> IconFormat {
        self.format
    }
}

/// アイコンのフォルダ。
#[derive(Debug, Clone)]
pub struct IconStore {
    dir: PathBuf,
}

impl IconStore {
    /// フォルダは、最初に画像を置くときに作る。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// 版の形でない文字列はパスにしない。
    fn path(&self, version: &str) -> Option<PathBuf> {
        let valid = version.len() == VERSION_CHARS
            && version
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        valid.then(|| self.dir.join(version))
    }

    /// 画像を置く。書きかけのファイルが読まれないように、別名で書いてから名前を変える。
    pub fn put(&self, image: &IconImage) -> io::Result<()> {
        let path = self
            .path(&image.version)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        fs::create_dir_all(&self.dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(&image.bytes)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// 版の画像のファイルがあるか。
    pub fn contains(&self, version: &str) -> bool {
        self.path(version).is_some_and(|path| path.is_file())
    }

    /// 版の画像。なければ `None`。
    pub fn get(&self, version: &str) -> io::Result<Option<(IconFormat, Vec<u8>)>> {
        let Some(path) = self.path(version) else {
            return Ok(None);
        };
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(PROJECT_ICON_MAX_BYTES as u64)
            .read_to_end(&mut bytes)?;
        Ok(IconFormat::sniff(&bytes).map(|format| (format, bytes)))
    }

    /// 版の画像を消す。なければ何もしない。呼ぶ側は、どの企画もその版を使っていないことを確かめる。
    pub fn remove(&self, version: &str) -> io::Result<()> {
        let Some(path) = self.path(version) else {
            return Ok(());
        };
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, RgbImage};

    use super::*;

    fn encode(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(RgbImage::new(width, height))
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        encode(width, height, ImageFormat::Png)
    }

    #[test]
    fn accepts_square_png_and_jpeg() {
        let image = IconImage::check("image/png", &png(64, 64)).unwrap();
        assert_eq!(image.format(), IconFormat::Png);
        assert_eq!(image.version().len(), 32);
        let jpeg = encode(110, 100, ImageFormat::Jpeg);
        assert_eq!(
            IconImage::check("image/jpeg", &jpeg).unwrap().format(),
            IconFormat::Jpeg
        );
    }

    #[test]
    fn rejects_wrong_types_and_broken_images() {
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
        assert_eq!(
            IconImage::check("image/svg+xml", svg),
            Err(IconError::UnsupportedType)
        );
        assert_eq!(
            IconImage::check("image/png", svg),
            Err(IconError::UnsupportedType)
        );
        assert_eq!(
            IconImage::check("image/jpeg", &png(64, 64)),
            Err(IconError::TypeMismatch)
        );
        assert_eq!(
            IconImage::check("image/png", b""),
            Err(IconError::UnsupportedType)
        );
        let mut truncated = png(64, 64);
        truncated.truncate(40);
        assert_eq!(
            IconImage::check("image/png", &truncated),
            Err(IconError::Broken)
        );
    }

    #[test]
    fn rejects_large_files_and_bad_dimensions() {
        let large = vec![0; PROJECT_ICON_MAX_BYTES + 1];
        assert_eq!(
            IconImage::check("image/png", &large),
            Err(IconError::TooLarge)
        );
        for (width, height) in [(8, 8), (112, 100), (64, 128), (1025, 1025)] {
            assert_eq!(
                IconImage::check("image/png", &png(width, height)),
                Err(IconError::BadDimensions { width, height }),
            );
        }
    }

    #[test]
    fn stores_reads_and_removes_by_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = IconStore::new(dir.path().join("icons"));
        let bytes = png(32, 32);
        let image = IconImage::check("image/png", &bytes).unwrap();
        assert_eq!(store.get(image.version()).unwrap(), None);
        store.put(&image).unwrap();
        store.put(&image).unwrap();
        assert_eq!(
            store.get(image.version()).unwrap(),
            Some((IconFormat::Png, bytes))
        );
        store.remove(image.version()).unwrap();
        store.remove(image.version()).unwrap();
        assert_eq!(store.get(image.version()).unwrap(), None);
    }

    #[test]
    fn versions_that_are_not_hex_never_become_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret"), png(32, 32)).unwrap();
        let store = IconStore::new(dir.path().join("icons"));
        assert_eq!(store.get("../secret").unwrap(), None);
        store.remove("../secret").unwrap();
        assert!(dir.path().join("secret").exists());
    }
}
