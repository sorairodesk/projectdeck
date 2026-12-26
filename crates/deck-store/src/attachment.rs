//! 会話に添える画像。認証のないサービスが受け取る入力なので、種類、大きさ、画素の数を確かめて
//! から置く。
//!
//! 画像は SQLite に入れず、1つのフォルダに `{添付の ID}.{png|jpg|webp}` の名前で置く（Claude が
//! ファイルとして読めるように、拡張子を付ける）。ファイル名は ID の形の文字列だけから作る。
//! 発言に添えた画像には `{添付の ID}.sent` の印を置き、同じ画像を別の発言に添えるのを断る。発言を相手に渡した
//! あと（届いたか分からないときも）は印に [`DELIVERED`] と書き、もう外さない（#1723）。前の版は、印があるかだけを見る。
//! 上げただけで送らなかった画像は、[`AttachmentStore::sweep`] で古いものから消す。SQLite のバック
//! アップには含まれない。

use std::fmt;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use deck_api::MAX_IMAGE_BYTES;
use image::{ImageFormat, ImageReader, Limits};

/// 画素の数の上限。8K（7680×4320）が入る大きさ。
const MAX_PIXELS: u64 = 40_000_000;
/// 画像を展開するときに確保してよいメモリ。小さいファイルが大きな画像に展開されるのを止める。
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
/// 相手に渡した発言に添えた画像の、印の中身。順番を待っているだけの発言の印は、空にする。
const DELIVERED: &[u8] = b"delivered";
const FORMATS: [AttachmentFormat; 3] = [
    AttachmentFormat::Png,
    AttachmentFormat::Jpeg,
    AttachmentFormat::Webp,
];

/// 置ける画像の形式（HEIC は上げたときに変換するので含めない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentFormat {
    Png,
    Jpeg,
    Webp,
}

impl AttachmentFormat {
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    fn decoder(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Webp => ImageFormat::WebP,
        }
    }

    /// 先頭のバイトから種類を決める。拡張子や `Content-Type` は信じない。
    fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else {
            None
        }
    }
}

/// 中身が HEIC（HEIF）か。先頭の `ftyp` の箱の種類で見る。
pub fn is_heic(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && [
            &b"heic"[..],
            b"heix",
            b"hevc",
            b"hevx",
            b"heim",
            b"heis",
            b"mif1",
            b"msf1",
        ]
        .contains(&&bytes[8..12])
}

/// 画像を受け付けない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentError {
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

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(
                f,
                "画像は {} MB 以下にする",
                MAX_IMAGE_BYTES / (1024 * 1024)
            ),
            Self::UnsupportedType => f.write_str("画像は PNG・JPEG・HEIC・WebP にする"),
            Self::TypeMismatch => f.write_str("Content-Type と画像の中身の種類が違う"),
            Self::Broken => f.write_str("画像として読めない"),
            Self::TooManyPixels { width, height } => {
                write!(f, "画像の画素が多すぎる（{width}×{height}）")
            }
        }
    }
}

impl std::error::Error for AttachmentError {}

/// 確かめた画像と、その大きさ。
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentImage {
    format: AttachmentFormat,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

impl fmt::Debug for AttachmentImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AttachmentImage({} {}×{}, {} bytes)",
            self.content_type(),
            self.width,
            self.height,
            self.bytes.len()
        )
    }
}

fn reader(format: AttachmentFormat, bytes: &[u8]) -> ImageReader<Cursor<&[u8]>> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.decoder());
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    reader
}

impl AttachmentImage {
    /// 受け取った画像を確かめる。壊れた画像がエージェントの会話に残ると、その後の発言も失敗しうる
    /// ので、最後まで展開できることまで確かめる。`content_type` は HEIC を変換したあとの形式にする。
    pub fn check(content_type: &str, bytes: Vec<u8>) -> Result<Self, AttachmentError> {
        Self::check_with(content_type, bytes, MAX_PIXELS)
    }

    fn check_with(
        content_type: &str,
        bytes: Vec<u8>,
        max_pixels: u64,
    ) -> Result<Self, AttachmentError> {
        if bytes.len() > MAX_IMAGE_BYTES as usize {
            return Err(AttachmentError::TooLarge);
        }
        let format = AttachmentFormat::sniff(&bytes).ok_or(AttachmentError::UnsupportedType)?;
        if !FORMATS.iter().any(|f| f.content_type() == content_type) {
            return Err(AttachmentError::UnsupportedType);
        }
        if content_type != format.content_type() {
            return Err(AttachmentError::TypeMismatch);
        }
        let (width, height) = reader(format, &bytes)
            .into_dimensions()
            .map_err(|_| AttachmentError::Broken)?;
        if u64::from(width) * u64::from(height) > max_pixels {
            return Err(AttachmentError::TooManyPixels { width, height });
        }
        reader(format, &bytes)
            .decode()
            .map_err(|_| AttachmentError::Broken)?;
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
pub struct AttachmentStore {
    dir: PathBuf,
}

impl AttachmentStore {
    /// フォルダは、最初に画像を置くときに作る。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 添付の ID の形でない文字列はパスにしない。
    fn valid(id: &str) -> bool {
        id.starts_with("at")
            && id.len() <= 64
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }

    fn path(&self, id: &str, extension: &str) -> Option<PathBuf> {
        Self::valid(id).then(|| self.dir.join(format!("{id}.{extension}")))
    }

    /// 画像を置く。書きかけのファイルが読まれないように、別名で書いてから名前を変える。
    pub fn put(&self, id: &str, image: &AttachmentImage) -> io::Result<()> {
        let path = self
            .path(id, image.format.extension())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        fs::create_dir_all(&self.dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(&image.bytes)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// ID の画像のファイルのパスと形式。なければ `None`。
    pub fn locate(&self, id: &str) -> Option<(PathBuf, AttachmentFormat)> {
        FORMATS.into_iter().find_map(|format| {
            let path = self.path(id, format.extension())?;
            path.is_file().then_some((path, format))
        })
    }

    /// ID の画像。なければ `None`。
    pub fn get(&self, id: &str) -> io::Result<Option<AttachmentImage>> {
        let Some((path, format)) = self.locate(id) else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(u64::from(MAX_IMAGE_BYTES))
            .read_to_end(&mut bytes)?;
        let (width, height) = reader(format, &bytes)
            .into_dimensions()
            .map_err(io::Error::other)?;
        Ok(Some(AttachmentImage {
            format,
            bytes,
            width,
            height,
        }))
    }

    fn sent_mark(&self, id: &str) -> Option<PathBuf> {
        self.path(id, "sent")
    }

    /// すでに発言に添えたか。
    pub fn is_sent(&self, id: &str) -> bool {
        self.sent_mark(id).is_some_and(|path| path.exists())
    }

    /// 印を置くパス。フォルダがなければ作る。
    fn mark_path(&self, id: &str) -> io::Result<PathBuf> {
        let path = self
            .sent_mark(id)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        fs::create_dir_all(&self.dir)?;
        Ok(path)
    }

    /// 発言に添えた印を置く。もうあれば、その中身を変えない。
    pub fn mark_sent(&self, id: &str) -> io::Result<()> {
        let path = self.mark_path(id)?;
        let mut open = fs::OpenOptions::new();
        open.append(true).create(true).open(path).map(|_| ())
    }

    /// 添えた発言を相手に渡した印にする。この印は、[`Self::unmark_sent`] でも外れない。
    pub fn mark_delivered(&self, id: &str) -> io::Result<()> {
        fs::write(self.mark_path(id)?, DELIVERED)
    }

    /// 「添えた」印を外す。渡さずに消した発言の画像を、掃除の対象に戻すときに使う。渡した印と、読めない印は残す。
    pub fn unmark_sent(&self, id: &str) {
        if let Some(path) = self.sent_mark(id)
            && fs::read(&path).is_ok_and(|mark| mark != DELIVERED)
        {
            let _ = fs::remove_file(path);
        }
    }

    /// 上げてから `age` を過ぎても発言に添えていない画像を消す。消せなくても続ける。
    pub fn sweep(&self, age: Duration) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let sent = self.is_sent(stem);
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| now.duration_since(at).is_ok_and(|d| d > age));
            let stray = path.extension().is_none();
            if old && (stray || (!sent && path.extension().is_some_and(|e| e != "sent"))) {
                let _ = fs::remove_file(path);
            }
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

    #[test]
    fn stores_and_reads_png_jpeg_and_webp() {
        let dir = tempfile::tempdir().unwrap();
        let store = AttachmentStore::new(dir.path().join("attachments"));
        assert_eq!(store.get("at1-a").unwrap(), None);
        for (id, content_type, format, file) in [
            ("at1-a", "image/png", ImageFormat::Png, "at1-a.png"),
            ("at1-b", "image/jpeg", ImageFormat::Jpeg, "at1-b.jpg"),
            ("at1-c", "image/webp", ImageFormat::WebP, "at1-c.webp"),
        ] {
            let image = AttachmentImage::check(content_type, encode(40, 30, format)).unwrap();
            assert_eq!((image.width(), image.height()), (40, 30));
            store.put(id, &image).unwrap();
            assert!(dir.path().join("attachments").join(file).is_file());
            assert_eq!(store.get(id).unwrap(), Some(image));
            assert_eq!(store.locate(id).unwrap().0.file_name().unwrap(), file);
        }
    }

    #[test]
    fn rejects_other_types_broken_and_huge_images() {
        let png = encode(40, 30, ImageFormat::Png);
        assert_eq!(
            AttachmentImage::check("image/png", b"<svg/>".to_vec()),
            Err(AttachmentError::UnsupportedType)
        );
        assert_eq!(
            AttachmentImage::check("image/gif", png.clone()),
            Err(AttachmentError::UnsupportedType)
        );
        assert_eq!(
            AttachmentImage::check("image/jpeg", png.clone()),
            Err(AttachmentError::TypeMismatch)
        );
        assert_eq!(
            AttachmentImage::check("image/png", png[..40].to_vec()),
            Err(AttachmentError::Broken)
        );
        assert_eq!(
            AttachmentImage::check("image/png", vec![0; MAX_IMAGE_BYTES as usize + 1]),
            Err(AttachmentError::TooLarge)
        );
        assert_eq!(
            AttachmentImage::check_with("image/png", png, 1199),
            Err(AttachmentError::TooManyPixels {
                width: 40,
                height: 30
            })
        );
    }

    #[test]
    fn detects_heic_by_its_box() {
        assert!(is_heic(b"\0\0\0\x18ftypheic\0\0\0\0"));
        assert!(!is_heic(b"\0\0\0\x18ftypmp42\0\0\0\0"));
        assert!(!is_heic(b"\x89PNG\r\n\x1a\n\0\0\0\0\0\0"));
    }

    #[test]
    fn ids_that_are_not_ids_never_become_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret.png"), b"x").unwrap();
        let store = AttachmentStore::new(dir.path().join("attachments"));
        assert_eq!(store.get("at/../../secret").unwrap(), None);
        assert_eq!(store.get("../secret").unwrap(), None);
        let image = AttachmentImage::check("image/png", encode(8, 8, ImageFormat::Png)).unwrap();
        assert!(store.put("../secret", &image).is_err());
        assert!(store.mark_sent("../secret").is_err());
    }

    #[test]
    fn sent_marks_keep_images_from_the_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let store = AttachmentStore::new(dir.path().join("attachments"));
        let image = AttachmentImage::check("image/png", encode(8, 8, ImageFormat::Png)).unwrap();
        store.put("at1-a", &image).unwrap();
        store.put("at1-b", &image).unwrap();
        store.mark_sent("at1-b").unwrap();
        assert!(!store.is_sent("at1-a"));
        assert!(store.is_sent("at1-b"));
        store.sweep(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(5));
        store.sweep(Duration::from_millis(1));
        assert!(store.get("at1-a").unwrap().is_none());
        assert!(store.get("at1-b").unwrap().is_some());
    }

    #[test]
    fn a_delivered_mark_is_never_taken_off() {
        let dir = tempfile::tempdir().unwrap();
        let store = AttachmentStore::new(dir.path().join("attachments"));
        store.mark_sent("at1-a").unwrap();
        assert!(store.is_sent("at1-a"));
        store.unmark_sent("at1-a");
        assert!(!store.is_sent("at1-a"));

        store.mark_sent("at1-a").unwrap();
        store.mark_delivered("at1-a").unwrap();
        // あとから順番待ちの印を重ねても、渡したことは消えない。
        store.mark_sent("at1-a").unwrap();
        store.unmark_sent("at1-a");
        assert!(store.is_sent("at1-a"));
        assert!(store.mark_delivered("../secret").is_err());
    }
}
