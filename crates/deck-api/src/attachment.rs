//! 会話に添える画像。
//!
//! # 流れ
//!
//! 1. 画像を [`crate::SessionRoute::UploadAttachment`]（`POST /v2/attachments`）で上げ、[`AttachmentRef`] を受け取る。
//!    本文は画像そのもの（`Content-Type` は [`ATTACHMENT_CONTENT_TYPES`] のどれか、大きさは
//!    [`crate::MAX_IMAGE_BYTES`] まで。multipart は使わない）。再送の鍵は問い合わせ文字列
//!    （[`AttachmentUploadQuery`]）に入れ、同じ鍵の再送は最初の [`AttachmentRef`] を返す。
//!    中身が宣言した形式と合わない、大きすぎる、画像でないものは `invalid`。幅と高さはサービスが画像から読む。
//! 2. 送る文の [`crate::SendRequest::attachments`] に ID を並べて、セッション・dot・スレッドのどれかへ送る。
//!    サービスは画像のファイルのパスを文に添え、Claude が読めるようにする（文の作り方は実装で決める）。
//! 3. 画像の本体は [`crate::SessionRoute::GetAttachment`]（`GET /v2/attachments/{attachment}`）で取る。
//!
//! HEIC（iPhone の写真）は Claude も PC のブラウザも読めないので、サービスが上げたときに JPEG へ変換する。
//! [`AttachmentRef::content_type`] と寸法は変換したあとのもので、`GetAttachment` も変換後の画像を返す。
//! 変換できない画像は `invalid`。
//!
//! 送信元の検査は UI pick の画像（`ui_pick.rs` の「送信元の検査」）と同じ考え方で、企画がないので別のオリジンを通す例外はない。`Content-Type` が
//! [`ATTACHMENT_CONTENT_TYPES`] 以外なら 415、要求に `Origin` があって同じオリジンでなければ `forbidden`。
//!
//! 送った発言には [`crate::ConversationMessage::attachments`]（スレッドでは [`crate::ChatLine::attachments`]）で
//! 添えた画像の参照を返し、画面は読み込み直しても画像を出せる。
//!
//! 上げただけで送らなかった画像の扱い（いつ消すか）は実装で決める。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttachmentId, IdempotencyKey};

/// 1回の送信に添えられる画像の数の上限。
pub const MAX_ATTACHMENTS_PER_SEND: usize = 4;
/// 添えられる画像の `Content-Type`。大きさの上限は [`crate::MAX_IMAGE_BYTES`]。
pub const ATTACHMENT_CONTENT_TYPES: [&str; 4] =
    ["image/png", "image/jpeg", "image/heic", "image/webp"];

/// 上げた画像への参照。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentRef {
    pub id: AttachmentId,
    /// [`ATTACHMENT_CONTENT_TYPES`] のうち heic 以外（heic は上げたときに jpeg へ変換する）。
    pub content_type: String,
    pub size_bytes: u32,
    pub width: u32,
    pub height: u32,
}

/// 画像の投稿（`POST /v2/attachments`）の問い合わせ文字列。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentUploadQuery {
    pub idempotency_key: IdempotencyKey,
}
