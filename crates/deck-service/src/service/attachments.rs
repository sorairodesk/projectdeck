//! 会話に添える画像。型と流れは `deck_api` の `attachment`。
//!
//! 送る文の終わりに、画像のファイルの絶対パスを添える（Claude が Read で読める）。送った発言を
//! 読み返すときは、その添えた部分を本文から外して [`AttachmentRef`] に直す。発言と画像の対応を
//! 別の表に持たないので、会話の記録（JSONL）から読む発言にも同じ形で出せる。

use std::collections::HashSet;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::process::Command;
use std::time::Duration;

use deck_api::*;
use deck_store::{AttachmentImage, DeckStore, StoreError, is_heic};

use super::Service;
use crate::media::MAX_PIXELS;
use crate::service::{internal, invalid, lock, not_found};

/// 添える部分の見出し。この行の次から、画像のパスを1行に1つずつ並べる。
const MARK: &str = "［添付した画像（Read で読める）］";
/// 上げただけで送らなかった画像を残す期間。
const KEEP_UNSENT: Duration = Duration::from_secs(7 * 24 * 3600);
/// HEIC の変換を待つ上限。
const CONVERT_TIMEOUT: Duration = Duration::from_secs(30);

/// 検査を済ませた添付。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Prepared {
    ids: Vec<AttachmentId>,
    /// 文の終わりに添える部分。添付がなければ空。
    suffix: String,
}

impl Prepared {
    /// 本文に画像のパスを添えた、セッションへ送る文。
    pub(crate) fn text(&self, text: &str) -> String {
        if self.suffix.is_empty() {
            return text.to_owned();
        }
        match text.trim().is_empty() {
            true => self.suffix.trim_start().to_owned(),
            false => format!("{text}{}", self.suffix),
        }
    }
}

impl Service {
    /// 添付の ID。鍵と時刻から作り、ファイル名に使える文字だけにする。
    fn new_attachment_id(&self, key: &IdempotencyKey) -> String {
        let random = RandomState::new().hash_one(&key.0 as &str);
        format!("at{:x}-{random:016x}", self.clock.now().unix_secs())
    }

    /// `POST /v2/attachments`。
    pub fn upload_attachment(
        &self,
        query: AttachmentUploadQuery,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<AttachmentRef, ApiError> {
        // 画像の展開や変換は時間がかかるので、ロックを取る前に済ませる。
        let image = if is_heic(bytes) && content_type == "image/heic" {
            if bytes.len() > MAX_IMAGE_BYTES as usize {
                return Err(invalid(format!(
                    "画像は {} MB 以下にする",
                    MAX_IMAGE_BYTES / (1024 * 1024)
                )));
            }
            let jpeg = heic_to_jpeg(bytes)?;
            AttachmentImage::check("image/jpeg", jpeg)
        } else {
            AttachmentImage::check(content_type, bytes.to_vec())
        }
        .map_err(|error| invalid(error.to_string()))?;
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let content = (content_type, bytes.len(), hasher.finish());
        let print = Self::fingerprint(SessionRoute::UploadAttachment, "", &content);
        let _writes = lock(&self.runtime);
        let (uploaded, _) = self.once(&query.idempotency_key, print, || {
            self.attachments.sweep(KEEP_UNSENT);
            let id = AttachmentId(self.new_attachment_id(&query.idempotency_key));
            self.attachments.put(&id.0, &image).map_err(internal)?;
            Ok((attachment_ref(id, &image)?, Vec::new()))
        })?;
        Ok(uploaded)
    }

    /// `GET /v2/attachments/{attachment}`。
    pub fn attachment(&self, id: &AttachmentId) -> Result<AttachmentImage, ApiError> {
        self.attachments
            .get(&id.0)
            .map_err(internal)?
            .ok_or_else(|| not_found(format_args!("添付 {}", id.0)))
    }

    /// 送る文の本文と添付を確かめる。本文も添付も空なら `invalid`。
    pub(crate) fn prepare_attachments(&self, request: &SendRequest) -> Result<Prepared, ApiError> {
        let ids = &request.attachments;
        if request.text.trim().is_empty() && ids.is_empty() {
            return Err(invalid("本文が空"));
        }
        if ids.len() > MAX_ATTACHMENTS_PER_SEND {
            return Err(invalid(format!(
                "添える画像は {MAX_ATTACHMENTS_PER_SEND} 枚まで"
            )));
        }
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        for id in ids {
            if !seen.insert(&id.0) {
                return Err(invalid(format!("同じ画像を重ねて添えている（{}）", id.0)));
            }
            let (path, _) = self
                .attachments
                .locate(&id.0)
                .ok_or_else(|| invalid(format!("添える画像が見つからない（{}）", id.0)))?;
            if self.attachments.is_sent(&id.0) {
                return Err(invalid(format!(
                    "この画像はすでに別の発言に添えている（{}）",
                    id.0
                )));
            }
            let path = std::fs::canonicalize(path).map_err(internal)?;
            paths.push(path.display().to_string());
        }
        let suffix = match paths.is_empty() {
            true => String::new(),
            false => format!("\n\n{MARK}\n{}", paths.join("\n")),
        };
        Ok(Prepared {
            ids: ids.clone(),
            suffix,
        })
    }

    /// 順番待ちに足した発言の画像に、添えた印を置く。
    pub(crate) fn mark_attachments_sent(&self, prepared: &Prepared) {
        self.mark_attachment_ids(&prepared.ids);
    }

    pub(crate) fn mark_attachment_ids(&self, ids: &[AttachmentId]) {
        for id in ids {
            told(&id.0, self.attachments.mark_sent(&id.0));
        }
    }

    /// 相手に直接渡した発言の画像に、渡した印を置く。届いたか分からないときも置く（会話に出ていれば、掃除で消えると
    /// 戻せない。#1723）。渡していなければ、置かない。
    pub(crate) fn mark_handed_attachments<T>(
        &self,
        prepared: &Prepared,
        handed: &Result<T, ApiError>,
    ) {
        let unknown = |error: &ApiError| {
            error.approval_kind.as_deref() == Some(approval_kinds::DELIVERY_UNKNOWN)
        };
        if handed.as_ref().err().is_none_or(unknown) {
            for id in &prepared.ids {
                told(&id.0, self.attachments.mark_delivered(&id.0));
            }
        }
    }

    /// 渡した（届いたか分からないものを含む）順番待ちの発言を消す前に、その文に添えた画像に、渡した印を置く。ためたとき
    /// に置く前に落ちていれば、ここで付く（#1566）。画像のない ID は、文に書かれているだけなので飛ばす。
    pub(crate) fn mark_delivered_attachments(&self, text: &str) {
        for id in attached_ids(text) {
            if self.attachments.locate(id).is_some() {
                told(id, self.attachments.mark_delivered(id));
            }
        }
    }

    /// 渡さずに消した順番待ちの発言に添えていた画像の「添えた」印を外す（掃除の対象に戻す）。渡した発言か、列に残る
    /// ほかの発言（`store`）が使う画像の印は、外さない（#1723）。
    pub(crate) fn release_attachments(&self, store: &dyn DeckStore, text: &str) {
        let ids = attached_ids(text);
        if ids.is_empty() {
            return;
        }
        let waiting = || -> Result<Vec<String>, StoreError> {
            let mut texts = Vec::new();
            for target in store.queue_targets()? {
                texts.extend(store.queued_messages(&target)?.into_iter().map(|r| r.text));
            }
            Ok(texts)
        };
        let waiting = match waiting() {
            Ok(waiting) => waiting,
            Err(error) => {
                eprintln!("deck-service: 順番待ちを読めないので、画像の印を残す: {error}");
                return;
            }
        };
        let used: HashSet<&str> = waiting.iter().flat_map(|text| attached_ids(text)).collect();
        for id in ids.into_iter().filter(|id| !used.contains(id)) {
            self.attachments.unmark_sent(id);
        }
    }

    /// 読み返す発言から、添えた画像のパスの部分を外して `attachments` に入れる。
    pub(crate) fn restore_attachments(&self, message: &mut ConversationMessage) {
        if message.role != MessageRole::User || !message.attachments.is_empty() {
            return;
        }
        for block in &mut message.blocks {
            let ContentBlock::Text(text) = block else {
                continue;
            };
            let Some((head, paths, rest)) = split_suffix(&text.text) else {
                continue;
            };
            let refs: Option<Vec<AttachmentRef>> = ids_in(paths).and_then(|ids| {
                ids.into_iter()
                    .map(|id| {
                        let image = self.attachments.get(id).ok()??;
                        attachment_ref(AttachmentId(id.to_owned()), &image).ok()
                    })
                    .collect()
            });
            if let Some(refs) = refs.filter(|refs| !refs.is_empty()) {
                message.attachments.extend(refs);
                text.text = match (head.is_empty(), rest.is_empty()) {
                    (_, true) => head.to_owned(),
                    (true, false) => rest.to_owned(),
                    (false, false) => format!("{head}\n\n{rest}"),
                };
            }
        }
        // 本文が画像だけだった発言は、空の区切りを残さない。
        message.blocks.retain(
            |block| !matches!(block, ContentBlock::Text(text) if text.text.trim().is_empty()),
        );
    }
}

/// 本文、添えた画像のパスの行、そのあとに足された文（dot の「送らなかった知らせ」など）に分ける。
/// パスの行は、見出しの次の行から最初の空行まで。
fn split_suffix(text: &str) -> Option<(&str, &str, &str)> {
    let at = text.rfind(MARK)?;
    let head = &text[..at];
    if !(head.is_empty() || head.ends_with('\n')) {
        return None;
    }
    let after = text[at + MARK.len()..].strip_prefix('\n')?;
    let (paths, rest) = match after.find("\n\n") {
        Some(end) => (&after[..end], after[end..].trim_start()),
        None => (after.trim_end(), ""),
    };
    Some((head.trim_end(), paths, rest))
}

/// 添えた画像のパスの行から、添付の ID を取る。
fn ids_in(paths: &str) -> Option<Vec<&str>> {
    paths
        .lines()
        .map(|line| line.rsplit('/').next()?.split('.').next())
        .collect()
}

/// 発言の文に添えた画像の ID。
fn attached_ids(text: &str) -> Vec<&str> {
    let paths = split_suffix(text).map(|(_, paths, _)| paths);
    paths.and_then(ids_in).unwrap_or_default()
}

/// 印を置けなければ、記録に残す。
fn told(id: &str, marked: std::io::Result<()>) {
    if let Err(error) = marked {
        eprintln!("添付 {id} の印を置けない: {error}");
    }
}

fn attachment_ref(id: AttachmentId, image: &AttachmentImage) -> Result<AttachmentRef, ApiError> {
    Ok(AttachmentRef {
        id,
        content_type: image.content_type().to_owned(),
        size_bytes: u32::try_from(image.bytes().len()).map_err(internal)?,
        width: image.width(),
        height: image.height(),
    })
}

/// HEIC を JPEG にする。この環境の `ffmpeg` を使い、なければ `invalid`。
fn heic_to_jpeg(bytes: &[u8]) -> Result<Vec<u8>, ApiError> {
    let unavailable = || invalid("HEIC を JPEG に変換できない。JPEG か PNG で添える");
    let dir = tempfile::tempdir().map_err(internal)?;
    let input = dir.path().join("in.heic");
    let output = dir.path().join("out.jpg");
    std::fs::write(&input, bytes).map_err(internal)?;
    // 受け取るのは信頼できないファイルなので、報告の動画と同じく（`media.rs`）demuxer を指定して
    // 中身から推測させず、ほかのファイルや通信を読めないようにする。HEIC は ffmpeg の mov の demuxer が
    // 読む。大きすぎる画像は `-max_pixels` で展開する前に断る。使うのは最初の映像のストリームだけ
    // （`-map 0:v:0`）。書き出した JPEG の大きさは image2 では `-fs` で抑えられないので、変換のあとで
    // 添付の上限を超えていないかを確かめ、超えていれば読み込まずに断る。
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-threads", "1"])
        .args(["-protocol_whitelist", "file"])
        .args(["-max_pixels", MAX_PIXELS])
        .args(["-f", "mov", "-i"])
        .arg(&input)
        .args(["-map", "0:v:0", "-frames:v", "1", "-q:v", "2"])
        .args(["-f", "image2", "-update", "1"])
        .arg(&output)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| unavailable())?;
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait().map_err(internal)? {
            Some(status) => break status,
            None if started.elapsed() > CONVERT_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(unavailable());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    if !status.success() {
        return Err(unavailable());
    }
    let written = std::fs::metadata(&output).map_err(|_| unavailable())?.len();
    if written > u64::from(MAX_IMAGE_BYTES) {
        return Err(invalid(format!(
            "HEIC を JPEG にすると {} MB を超える。小さくして添える",
            MAX_IMAGE_BYTES / (1024 * 1024)
        )));
    }
    std::fs::read(output).map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_suffix_only_at_a_line_start() {
        let text = format!("見て\n\n{MARK}\n/d/at1-a.png\n/d/at1-b.jpg");
        assert_eq!(
            split_suffix(&text),
            Some(("見て", "/d/at1-a.png\n/d/at1-b.jpg", ""))
        );
        let with_notice = format!("{text}\n\n［知らせ 2件］");
        assert_eq!(
            split_suffix(&with_notice),
            Some(("見て", "/d/at1-a.png\n/d/at1-b.jpg", "［知らせ 2件］"))
        );
        assert_eq!(
            split_suffix(&format!("{MARK}\n/d/at1-a.png")).unwrap().0,
            ""
        );
        assert_eq!(split_suffix(&format!("引用 {MARK}\n/d/at1-a.png")), None);
        assert_eq!(split_suffix("ふつうの文"), None);
    }
}
