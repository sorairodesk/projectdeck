//! 節目の報告の動画と画像。受け取ったファイルを調べ、縮小版を作り、保存先の下に置く。
//!
//! 置き場所は `<data_dir>/reports/<報告の ID>/`（`media.<拡張子>` と `thumbnail.jpg`）。受け取り中の
//! ファイルは専用の一時の置き場所 `<data_dir>/reports/incoming/` に置き、調べて通ったものだけを報告の
//! 下へ移す。起動時には、ここにある1日より古いファイルだけを消す（報告のファイルには触らない）。
//! 報告のファイルとスレッドの投稿のファイル（`<data_dir>/thread-posts/`）の合計が上限に達したら、
//! 新しい投稿を断る。受け取り中の大きさはメモリの予約（[`Usage`]）で数え、上限を確かめて予約するのは
//! 1つのロックの中で行う。同時に受け取る投稿が、それぞれ残りの全部を使えると思って上限の倍近くまで
//! 書くことはない。
//! パスに入るのはサービスが作った名前だけで、要求の値は入れない。
//!
//! 調べるのと縮小版を作るのは `ffprobe` と `ffmpeg`。受け取るのは信頼できないファイルなので、
//! 先頭のバイトで種類を確かめてから demuxer を指定し、ほかのファイルや通信を読めないようにする。
//! 大きすぎる画像は `-max_pixels` で展開する前に断り、時間がかかる処理は打ち切る。

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deck_api::{MAX_IMAGE_BYTES, MAX_VIDEO_BYTES, ReportId, ReportMediaKind, ThreadPostId};
use deck_sources::{CommandOutput, CommandRunner, SourceError};
use serde::Deserialize;
use tokio::sync::Semaphore;

/// 1枚（1コマ）の画素数の上限。8K（7680×4320）が入る大きさ。添付の HEIC の変換でも使う。
pub(crate) const MAX_PIXELS: &str = "40000000";
/// 同時に受け取る投稿の数。
const CONCURRENT_UPLOADS: usize = 2;
/// 受け取り途中で止まって残った一時ファイルを、起動時に消す古さ。
const STALE_INCOMING: Duration = Duration::from_secs(24 * 60 * 60);
/// 縮小版の長辺の画素数。
const THUMBNAIL_SIDE: u32 = 640;

/// 受け付ける形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Mp4,
    Png,
    Jpeg,
}

impl Format {
    pub(crate) fn from_content_type(content_type: &str) -> Option<Self> {
        match content_type {
            "video/mp4" => Some(Self::Mp4),
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }

    pub(crate) fn content_type(self) -> &'static str {
        match self {
            Self::Mp4 => "video/mp4",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    pub(crate) fn kind(self) -> ReportMediaKind {
        match self {
            Self::Mp4 => ReportMediaKind::Video,
            Self::Png | Self::Jpeg => ReportMediaKind::Image,
        }
    }

    pub(crate) fn max_bytes(self) -> u64 {
        match self.kind() {
            ReportMediaKind::Video => MAX_VIDEO_BYTES.into(),
            ReportMediaKind::Image => MAX_IMAGE_BYTES.into(),
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    /// `ffmpeg` の demuxer。中身から推測させない。
    fn demuxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mov",
            Self::Png => "png_pipe",
            Self::Jpeg => "jpeg_pipe",
        }
    }

    /// 先頭のバイトがこの形式か。
    fn matches(self, head: &[u8]) -> bool {
        match self {
            // `ftyp` の箱で始まる。QuickTime（.mov）は受けない。
            Self::Mp4 => head.get(4..8) == Some(b"ftyp") && head.get(8..12) != Some(b"qt  "),
            Self::Png => head.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => head.starts_with(&[0xff, 0xd8, 0xff]),
        }
    }
}

#[derive(Debug)]
pub(crate) enum MediaError {
    /// 受け付けないファイル。投稿した側に返す。
    Rejected(String),
    /// 報告のファイルの合計が上限に達している。
    Full(String),
    /// このサービスの側の失敗。
    Failed(String),
}

impl From<io::Error> for MediaError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

/// 調べて縮小版を作ったファイル。
#[derive(Debug)]
pub(crate) struct Prepared {
    pub format: Format,
    pub size_bytes: u32,
    pub width: u32,
    pub height: u32,
    /// 本文のハッシュ値。同じ再送の鍵で別のファイルを送ったときに断る。
    pub digest: u64,
    upload: TempFile,
    thumbnail: TempFile,
    /// 本体と縮小版の予約。置き場所へ移すまで持つ。
    reservation: Reservation,
}

/// 作りかけのファイル。移さずに捨てたら消す。
#[derive(Debug)]
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("deck-service: {} を消せない: {error}", self.0.display());
        }
    }
}

/// 上限に数える大きさ。`stored` は置き場所にあるファイルの合計（受け取りを始めるたびに数え直す）、
/// `reserved` はこのプロセスが受け取り中・処理中のファイルの合計。
#[derive(Debug, Default)]
struct Usage {
    stored: u64,
    reserved: u64,
}

/// 受け取り中・処理中のファイルの予約。捨てたら予約を返す。置き場所へ移したら [`Reservation::commit`] で
/// `stored` に移す。
#[derive(Debug)]
struct Reservation {
    usage: Arc<Mutex<Usage>>,
    limit: u64,
    /// 予約している大きさ。`commit` のあとは 0。
    bytes: AtomicU64,
}

fn lock_usage(usage: &Mutex<Usage>) -> std::sync::MutexGuard<'_, Usage> {
    usage
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Reservation {
    /// `more` バイトを足しても上限を超えないことを確かめて予約する。確かめるのと予約するのは
    /// 同じロックの中なので、同時に受け取る投稿が同じ残りを二重に使うことはない。
    fn grow(&self, more: u64) -> Result<(), MediaError> {
        let mut usage = lock_usage(&self.usage);
        let total = usage
            .stored
            .saturating_add(usage.reserved)
            .saturating_add(more);
        if total > self.limit {
            return Err(MediaError::Full(storage_full(self.limit)));
        }
        usage.reserved += more;
        self.bytes.fetch_add(more, Ordering::Relaxed);
        Ok(())
    }

    /// ファイルを置き場所へ移す `place` を、予約のロックを持ったまま動かし、通れば予約を `stored` に移す。
    /// 移すあいだに数え直しが入って、同じファイルを二重に数えたり、数え漏らしたりしないようにする。
    fn commit(&self, place: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let mut usage = lock_usage(&self.usage);
        place()?;
        let bytes = self.bytes.swap(0, Ordering::Relaxed);
        usage.reserved = usage.reserved.saturating_sub(bytes);
        usage.stored = usage.stored.saturating_add(bytes);
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let bytes = *self.bytes.get_mut();
        if bytes > 0 {
            let mut usage = lock_usage(&self.usage);
            usage.reserved = usage.reserved.saturating_sub(bytes);
        }
    }
}

/// 受け取り中の本文。大きさを確かめながら書く。
#[derive(Debug)]
pub(crate) struct Upload {
    format: Format,
    file: File,
    path: TempFile,
    size: u64,
    /// 書いた分の予約。上限は予約で確かめる。
    reservation: Reservation,
    /// FNV-1a。版が変わっても同じ値になるので、再送の照合に使える。
    digest: u64,
}

impl Upload {
    pub(crate) fn write(&mut self, chunk: &[u8]) -> Result<(), MediaError> {
        self.size += chunk.len() as u64;
        if self.size > self.format.max_bytes() {
            return Err(MediaError::Rejected(too_large(self.format)));
        }
        self.reservation.grow(chunk.len() as u64)?;
        for byte in chunk {
            self.digest = (self.digest ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        Ok(self.file.write_all(chunk)?)
    }
}

pub(crate) fn too_large(format: Format) -> String {
    format!(
        "{} は {} MiB までにする",
        format.content_type(),
        format.max_bytes() / (1024 * 1024)
    )
}

pub(crate) fn storage_full(limit: u64) -> String {
    format!(
        "報告のファイルの合計が上限（{} MiB）に達している",
        limit / (1024 * 1024)
    )
}

/// 報告のファイルの置き場所と、調べる道具。
pub(crate) struct ReportFiles {
    dir: PathBuf,
    /// このインスタンスの受け取り中のファイルの名前の頭（プロセス番号と起動の時刻）。前の実行が同じ
    /// プロセス番号で残したファイルを、自分のものと取り違えないため。
    prefix: String,
    /// 上限に一緒に数えるほかの置き場所（スレッドの投稿の `thread-posts/`）。
    counted: Vec<PathBuf>,
    /// 報告のファイルとスレッドの投稿のファイルの合計の上限（バイト）。
    limit: u64,
    /// 置き場所の合計と、受け取り中の予約。
    usage: Arc<Mutex<Usage>>,
    runner: Arc<dyn CommandRunner>,
    next: AtomicU64,
    uploads: Arc<Semaphore>,
    /// `ffmpeg` はメモリを使うので、1つずつ動かす。
    processing: Mutex<()>,
}

impl ReportFiles {
    /// 前の実行が受け取り途中で止まって残した一時ファイルのうち、1日より古いものを消す。
    /// 消すのは `incoming/` の直下のファイルだけで、報告のファイルには触らない。
    pub(crate) fn new(dir: PathBuf, limit: u64, runner: Arc<dyn CommandRunner>) -> Self {
        let started = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let files = Self {
            dir,
            prefix: format!("{}-{started}-", std::process::id()),
            counted: Vec::new(),
            limit,
            usage: Arc::default(),
            runner,
            next: AtomicU64::new(0),
            uploads: Arc::new(Semaphore::new(CONCURRENT_UPLOADS)),
            processing: Mutex::new(()),
        };
        files.remove_stale_incoming(SystemTime::now());
        files
    }

    /// 上限に一緒に数える置き場所を足す。直下のファイルと、1段下のフォルダの中のファイルを数える。
    pub(crate) fn counting(mut self, dir: PathBuf) -> Self {
        self.counted.push(dir);
        self
    }

    fn remove_stale_incoming(&self, now: SystemTime) {
        let entries = match fs::read_dir(self.incoming()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => {
                eprintln!("deck-service: 受け取り途中のファイルを読めない: {error}");
                return;
            }
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let old = meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > STALE_INCOMING);
            if meta.is_file()
                && old
                && let Err(error) = fs::remove_file(entry.path())
                && error.kind() != io::ErrorKind::NotFound
            {
                eprintln!(
                    "deck-service: {} を消せない: {error}",
                    entry.path().display()
                );
            }
        }
    }

    /// 置き場所にあるファイルの合計の大きさ。報告のファイル、上限に一緒に数える置き場所のファイル、
    /// ほかのプロセスや前の実行が残した受け取り中のファイルを数える。このインスタンスの受け取り中の
    /// ファイル（名前が `prefix` で始まる）は予約で数えるので、ここでは数えない。
    fn stored_bytes(&self) -> io::Result<u64> {
        let incoming = self.incoming();
        let mut total = dir_bytes(&self.dir, &|path| path == incoming)?;
        if let Ok(entries) = fs::read_dir(&incoming) {
            for entry in entries {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&self.prefix)
                {
                    continue;
                }
                total += file_bytes(entry.metadata())?;
            }
        }
        for dir in &self.counted {
            total += dir_bytes(dir, &|_| false)?;
        }
        Ok(total)
    }

    /// 受け取りから記録まで持つ枠。空くまで待つので、投稿が使うスレッドと一時ファイルは増え続けない。
    pub(crate) fn uploads(&self) -> Arc<Semaphore> {
        self.uploads.clone()
    }

    fn incoming(&self) -> PathBuf {
        self.dir.join("incoming")
    }

    fn temp(&self, extension: &str) -> TempFile {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        TempFile(
            self.incoming()
                .join(format!("{}{number}.{extension}", self.prefix)),
        )
    }

    pub(crate) fn begin(&self, format: Format) -> Result<Upload, MediaError> {
        fs::create_dir_all(self.incoming())?;
        {
            // 数え直しと確かめは予約と同じロックの中で行う。
            let mut usage = lock_usage(&self.usage);
            usage.stored = self.stored_bytes()?;
            if usage.stored.saturating_add(usage.reserved) >= self.limit {
                return Err(MediaError::Full(storage_full(self.limit)));
            }
        }
        let path = self.temp(format.extension());
        Ok(Upload {
            format,
            file: File::create_new(&path.0)?,
            path,
            size: 0,
            reservation: Reservation {
                usage: self.usage.clone(),
                limit: self.limit,
                bytes: AtomicU64::new(0),
            },
            digest: 0xcbf2_9ce4_8422_2325,
        })
    }

    /// 受け取り終えたファイルを調べ、縮小版を作る。
    pub(crate) fn prepare(&self, upload: Upload) -> Result<Prepared, MediaError> {
        let Upload {
            format,
            file,
            path,
            size,
            digest,
            reservation,
        } = upload;
        file.sync_all()?;
        drop(file);
        let mut head = [0; 12];
        let read = File::open(&path.0)?.read(&mut head)?;
        if !format.matches(&head[..read]) {
            return Err(MediaError::Rejected(format!(
                "中身が {} でない",
                format.content_type()
            )));
        }
        let _one_at_a_time = self
            .processing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (width, height) = self.probe(format, &path.0)?;
        let thumbnail = self.temp("jpg");
        self.thumbnail(format, &path.0, &thumbnail.0)?;
        reservation.grow(fs::metadata(&thumbnail.0)?.len())?;
        Ok(Prepared {
            format,
            size_bytes: u32::try_from(size).map_err(|_| MediaError::Rejected(too_large(format)))?,
            width,
            height,
            digest,
            upload: path,
            thumbnail,
            reservation,
        })
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, MediaError> {
        self.runner.run(program, args).map_err(|error| match error {
            // 起動できないのはサービスの側の失敗。ほか（時間切れなど）は送られたファイルが原因。
            SourceError::Unavailable(_) => MediaError::Failed(error.to_string()),
            _ => MediaError::Rejected(format!("ファイルを処理できない: {program}")),
        })
    }

    /// 中身を読めることと形式を確かめ、画面に出る向きの幅と高さを返す。
    fn probe(&self, format: Format, path: &Path) -> Result<(u32, u32), MediaError> {
        let unreadable = || MediaError::Rejected("ファイルを読めない".into());
        let output = self.run(
            "ffprobe",
            &[
                "-v",
                "error",
                // スレッドを増やすと、大きい映像で使うメモリが増える。
                "-threads",
                "1",
                "-protocol_whitelist",
                "file",
                "-max_pixels",
                MAX_PIXELS,
                "-f",
                format.demuxer(),
                "-show_entries",
                "stream=codec_type,codec_name,width,height:stream_side_data=rotation",
                "-of",
                "json",
                utf8(path)?,
            ],
        )?;
        if output.code != Some(0) {
            return Err(unreadable());
        }
        let probed: Probed = serde_json::from_str(&output.stdout)
            .map_err(|error| MediaError::Failed(format!("ffprobe の出力: {error}")))?;
        let expected = match format {
            Format::Mp4 => "h264",
            Format::Png => "png",
            Format::Jpeg => "mjpeg",
        };
        let mut size = None;
        for stream in &probed.streams {
            let name = stream.codec_name.as_deref().unwrap_or("不明");
            match stream.codec_type.as_deref() {
                Some("video") if name != expected => {
                    return Err(MediaError::Rejected(format!(
                        "映像が {name} になっている。{expected} にする"
                    )));
                }
                Some("video") if size.is_none() => {
                    let turned = stream
                        .side_data_list
                        .iter()
                        .any(|data| data.rotation.is_some_and(|r| r.rem_euclid(180) == 90));
                    let (width, height) = (stream.width.unwrap_or(0), stream.height.unwrap_or(0));
                    size = Some(if turned {
                        (height, width)
                    } else {
                        (width, height)
                    });
                }
                Some("audio") if !matches!(name, "aac" | "mp3") => {
                    return Err(MediaError::Rejected(format!(
                        "音声が {name} になっている。aac か mp3 にする"
                    )));
                }
                _ => {}
            }
        }
        match size {
            Some((width, height)) if width > 0 && height > 0 => Ok((width, height)),
            Some(_) => Err(unreadable()),
            None => Err(MediaError::Rejected("映像がない".into())),
        }
    }

    /// 長辺 [`THUMBNAIL_SIDE`] 画素までの JPEG を作る。動画は1秒の位置、短ければ最初のコマ。
    fn thumbnail(&self, format: Format, source: &Path, target: &Path) -> Result<(), MediaError> {
        let side = THUMBNAIL_SIDE;
        let scale =
            format!("scale='min({side},iw)':'min({side},ih)':force_original_aspect_ratio=decrease");
        let seeks: &[Option<&str>] = match format {
            Format::Mp4 => &[Some("1"), None],
            Format::Png | Format::Jpeg => &[None],
        };
        for seek in seeks {
            let mut args = vec![
                "-v",
                "error",
                "-nostdin",
                "-threads",
                "1",
                "-protocol_whitelist",
                "file",
                "-max_pixels",
                MAX_PIXELS,
                "-f",
                format.demuxer(),
            ];
            if let Some(seek) = seek {
                args.extend(["-ss", seek]);
            }
            args.extend([
                "-i",
                utf8(source)?,
                "-map",
                "0:v:0",
                "-frames:v",
                "1",
                "-vf",
                &scale,
                "-q:v",
                "4",
                "-f",
                "image2",
                "-update",
                "1",
                "-y",
                utf8(target)?,
            ]);
            let output = self.run("ffmpeg", &args)?;
            let written = fs::metadata(target).is_ok_and(|file| file.len() > 0);
            if output.code == Some(0) && written {
                File::open(target)?.sync_all()?;
                return Ok(());
            }
        }
        Err(MediaError::Rejected(
            "縮小版を作れない。ファイルが壊れているか大きすぎる".into(),
        ))
    }

    fn report_dir(&self, id: &ReportId) -> PathBuf {
        self.dir.join(&id.0)
    }

    /// 保存してある本体。`id` は保存から読んだ報告のものだけを渡す。
    pub(crate) fn media_path(&self, id: &ReportId, format: Format) -> PathBuf {
        self.report_dir(id)
            .join(format!("media.{}", format.extension()))
    }

    pub(crate) fn thumbnail_path(&self, id: &ReportId) -> PathBuf {
        self.report_dir(id).join("thumbnail.jpg")
    }
}

/// スレッドの投稿のメディアファイルの置き場所。新しい投稿は `thread-posts/{id}/` に置く。
/// 移行した投稿（旧報告）はファイルが `reports/{id}/` にあるので、両方から探す。
pub(crate) struct ThreadPostFiles {
    /// `<data_dir>/thread-posts/`
    new_dir: PathBuf,
    /// `<data_dir>/reports/` —— 移行した投稿のファイルへの後退路。
    legacy_dir: PathBuf,
}

impl ThreadPostFiles {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            new_dir: data_dir.join("thread-posts"),
            legacy_dir: data_dir.join("reports"),
        }
    }

    fn post_dir(&self, id: &ThreadPostId) -> PathBuf {
        self.new_dir.join(&id.0)
    }

    fn legacy_dir(&self, id: &ThreadPostId) -> PathBuf {
        self.legacy_dir.join(&id.0)
    }

    fn locate(&self, id: &ThreadPostId) -> PathBuf {
        let new = self.post_dir(id);
        if new.exists() {
            new
        } else {
            self.legacy_dir(id)
        }
    }

    pub(crate) fn media_path(&self, id: &ThreadPostId, format: Format) -> PathBuf {
        self.locate(id)
            .join(format!("media.{}", format.extension()))
    }

    pub(crate) fn thumbnail_path(&self, id: &ThreadPostId) -> PathBuf {
        self.locate(id).join("thumbnail.jpg")
    }

    /// 本体と縮小版を `thread-posts/{id}/` 下へ移す。移したら、予約を置き場所の合計に移す。
    pub(crate) fn store(&self, id: &ThreadPostId, prepared: &Prepared) -> io::Result<()> {
        let dir = self.post_dir(id);
        fs::create_dir_all(&self.new_dir)?;
        prepared.reservation.commit(|| {
            fs::create_dir(&dir)?;
            fs::rename(
                &prepared.upload.0,
                dir.join(format!("media.{}", prepared.format.extension())),
            )?;
            fs::rename(&prepared.thumbnail.0, dir.join("thumbnail.jpg"))
        })?;
        File::open(&dir)?.sync_all()?;
        File::open(&self.new_dir)?.sync_all()
    }

    /// 記録できなかった投稿のファイルを消す。
    pub(crate) fn discard(&self, id: &ThreadPostId) {
        if let Err(error) = fs::remove_dir_all(self.post_dir(id))
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("deck-service: 投稿 {id} のファイルを消せない: {error}");
        }
    }
}

/// `dir` の直下のファイルと、1段下のフォルダの中のファイルの合計の大きさ。`skip` に当たる直下の
/// フォルダは数えない。`dir` がなければ 0。
fn dir_bytes(dir: &Path, skip: &dyn Fn(&Path) -> bool) -> io::Result<u64> {
    let mut total = 0;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            // 数えている間に消えたもの（記録できなかった投稿の片付けなど）は 0 とする。
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if meta.is_file() {
            total += meta.len();
        } else if meta.is_dir() && !skip(&entry.path()) {
            let inner = match fs::read_dir(entry.path()) {
                Ok(inner) => inner,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            for inner in inner {
                total += file_bytes(inner?.metadata())?;
            }
        }
    }
    Ok(total)
}

/// ファイルの大きさ。ファイルでなければ 0。数えている間に消えていたら（受け取りを終えて移した、
/// 片付けたなど）0 とする。
fn file_bytes(meta: io::Result<fs::Metadata>) -> io::Result<u64> {
    match meta {
        Ok(meta) if meta.is_file() => Ok(meta.len()),
        Ok(_) => Ok(0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

fn utf8(path: &Path) -> Result<&str, MediaError> {
    path.to_str()
        .ok_or_else(|| MediaError::Failed("保存先のパスが UTF-8 でない".into()))
}

#[derive(Deserialize)]
struct Probed {
    #[serde(default)]
    streams: Vec<ProbedStream>,
}

#[derive(Deserialize)]
struct ProbedStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize)]
struct SideData {
    rotation: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoCommands;

    impl CommandRunner for NoCommands {
        fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
            Err(SourceError::Unavailable("使わない".into()))
        }
    }

    fn files(dir: &Path, limit: u64) -> ReportFiles {
        ReportFiles::new(dir.to_path_buf(), limit, Arc::new(NoCommands))
    }

    #[test]
    fn uploads_over_the_total_limit_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let reports = files(dir.path(), 100);
        // 保存済みの報告が 60 バイト。
        let stored = dir.path().join("r1-a");
        fs::create_dir_all(&stored).unwrap();
        fs::write(stored.join("media.png"), [0; 60]).unwrap();

        let mut upload = reports.begin(Format::Png).unwrap();
        upload.write(&[0; 40]).unwrap();
        assert!(matches!(upload.write(&[0]), Err(MediaError::Full(_))));
        drop(upload);

        fs::write(stored.join("thumbnail.jpg"), [0; 40]).unwrap();
        assert!(matches!(
            reports.begin(Format::Png),
            Err(MediaError::Full(_))
        ));
    }

    #[test]
    fn thread_post_files_count_toward_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let reports_dir = dir.path().join("reports");
        let posts_dir = dir.path().join("thread-posts");
        let reports = files(&reports_dir, 100).counting(posts_dir.clone());
        // スレッドの投稿のファイルが 60 バイト。
        let post = posts_dir.join("tp1-a");
        fs::create_dir_all(&post).unwrap();
        fs::write(post.join("media.png"), [0; 60]).unwrap();

        let mut upload = reports.begin(Format::Png).unwrap();
        upload.write(&[0; 40]).unwrap();
        assert!(matches!(upload.write(&[0]), Err(MediaError::Full(_))));
        drop(upload);

        fs::write(post.join("thumbnail.jpg"), [0; 40]).unwrap();
        assert!(matches!(
            reports.begin(Format::Png),
            Err(MediaError::Full(_))
        ));
    }

    #[test]
    fn leftovers_of_a_previous_run_with_the_same_pid_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let incoming = dir.path().join("incoming");
        fs::create_dir_all(&incoming).unwrap();
        // 前の実行が同じプロセス番号で残した、受け取り途中のファイル。
        fs::write(
            incoming.join(format!("{}-0.mp4", std::process::id())),
            [0; 60],
        )
        .unwrap();
        let reports = files(dir.path(), 100);
        let mut upload = reports.begin(Format::Png).unwrap();
        upload.write(&[0; 40]).unwrap();
        assert!(matches!(upload.write(&[0]), Err(MediaError::Full(_))));
    }

    #[test]
    fn files_that_vanish_while_counting_are_zero() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            file_bytes(fs::metadata(dir.path().join("gone"))).unwrap(),
            0
        );
        assert_eq!(dir_bytes(&dir.path().join("gone"), &|_| false).unwrap(), 0);
    }

    #[test]
    fn concurrent_uploads_share_the_remaining_room() {
        let dir = tempfile::tempdir().unwrap();
        let reports = files(dir.path(), 100);
        // 2つが同時に受け取りを始めても、残りの 100 バイトを二重には使えない。
        let mut first = reports.begin(Format::Png).unwrap();
        let mut second = reports.begin(Format::Png).unwrap();
        first.write(&[0; 60]).unwrap();
        assert!(matches!(second.write(&[0; 41]), Err(MediaError::Full(_))));
        second.write(&[0; 40]).unwrap();
        assert!(matches!(
            reports.begin(Format::Png),
            Err(MediaError::Full(_))
        ));
        // 受け取りをやめた分は空く。
        drop(first);
        second.write(&[0; 60]).unwrap();
    }

    #[test]
    fn a_committed_reservation_moves_to_the_stored_total() {
        let dir = tempfile::tempdir().unwrap();
        let reports = files(dir.path(), 100);
        let mut upload = reports.begin(Format::Png).unwrap();
        upload.write(&[0; 30]).unwrap();
        let Upload { reservation, .. } = upload;
        // 置き場所へ移すのに失敗したら、予約のまま。
        assert!(
            reservation
                .commit(|| Err(io::Error::other("移せない")))
                .is_err()
        );
        assert_eq!(lock_usage(&reports.usage).reserved, 30);
        reservation.commit(|| Ok(())).unwrap();
        drop(reservation);
        let usage = lock_usage(&reports.usage);
        assert_eq!((usage.stored, usage.reserved), (30, 0));
    }

    #[test]
    fn only_old_files_in_incoming_are_removed_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let incoming = dir.path().join("incoming");
        fs::create_dir_all(&incoming).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let old = File::create(incoming.join("old.mp4")).unwrap();
        old.set_modified(SystemTime::now() - 2 * day).unwrap();
        fs::write(incoming.join("new.mp4"), b"x").unwrap();
        // 古くても、incoming の外の報告のファイルは消さない。
        let stored = dir.path().join("r1-a");
        fs::create_dir_all(&stored).unwrap();
        let media = File::create(stored.join("media.mp4")).unwrap();
        media.set_modified(SystemTime::now() - 2 * day).unwrap();

        files(dir.path(), 1 << 20);
        assert!(!incoming.join("old.mp4").exists());
        assert!(incoming.join("new.mp4").exists());
        assert!(stored.join("media.mp4").exists());
    }
}
