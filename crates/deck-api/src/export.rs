//! 判断の記録の書き出し（#207 の最初の段）。
//!
//! Deck が止まっても判断の記録が残るように、Idea・閉じた判断待ち（答えと理由）・Track（Issue と PR の
//! 番号）・レビューの採点を、1つの JSON で書き出す（`GET /v2/export`）。外の正本（GitHub の Issue・PR）
//! との対応は、Idea の `issue`、判断待ちの `work`、Track の `links` と `pr` で辿れる。
//!
//! 形には版（[`EXPORT_FORMAT`]）を付ける。読む側は版を見て読み方を決める。欄を足すだけなら版は
//! 上げず、欄の意味を変える・消すときに上げる。
//!
//! 会話の本文（セッションのやり取り）は入れない。鍵らしい文字列を伏字にする仕組み（#546）が入ってから
//! 次の段で足す。権限の確認（`permission`）の判断待ちも、数が多く判断の記録ではないので入れない。
//!
//! 今は CLI と手で読むためのもので、型は Swift に書き出さず（typeshare なし）、ルートも
//! [`crate::Route`] に入れない。パスは [`export_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AttentionItem, Idea, PrRef, ProjectId, ReviewScores, Timestamp, Track};

/// パス。
pub mod export_paths {
    /// 書き出す（`GET`、問い合わせは [`super::ExportQuery`]、応答は [`super::DeckExport`]）。
    pub const EXPORT: &str = "/v2/export";
}

/// 書き出しの形の版。
pub const EXPORT_FORMAT: u32 = 1;
/// 書き出す閉じた判断待ちの数の上限（閉じたのが新しいものから）。超えた分は
/// [`DeckExport::decisions_truncated`] で知らせる。
pub const EXPORT_DECISIONS_MAX: u32 = 5000;

/// `GET /v2/export` の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportQuery {
    /// この企画の分だけにする。省くとすべての企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

/// 書き出した判断の記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckExport {
    /// 形の版（[`EXPORT_FORMAT`]）。
    pub format: u32,
    pub exported_at: Timestamp,
    /// 企画を絞ったときの企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// Idea のすべて（採用・見送りと、Issue にしたものはその番号）。
    pub ideas: Vec<Idea>,
    /// 閉じた判断待ち（答え・答えではない理由で閉じたときの理由を含む）。権限の確認は除く。閉じたのが
    /// 新しい順。画面の文言（`display`）は入れない。
    pub decisions: Vec<AttentionItem>,
    /// 閉じた判断待ちが [`EXPORT_DECISIONS_MAX`] 件を超えて、古いものを書き出さなかったら `true`。
    #[serde(default)]
    pub decisions_truncated: bool,
    /// しまっていない Track（最初に作った順）。
    pub tracks: Vec<ExportTrack>,
    /// レビュー担当ごとの採点表（さかのぼれるだけ、[`crate::REVIEW_SCORES_MAX_DAYS`] 日）。
    pub review_scores: ReviewScores,
    /// Idea と Track に付けた計測の契約（#205）。企画を絞ったときは、書き出す Idea と Track の分だけ。
    #[serde(default)]
    pub measurements: Vec<crate::AttachedMeasurement>,
}

/// 書き出す Track。保存した Track と、つないだ PR。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportTrack {
    pub track: Track,
    /// つないだ PR のうち、開いているものか、いちばん新しいもの。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrRef>,
}
