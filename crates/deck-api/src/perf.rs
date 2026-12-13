//! 画面の表示時間の記録（#243 の最初の段）。
//!
//! Web の画面が、主な操作（起動、画面を開く、探す）で、操作してから中身が描かれるまでにかかった時間を
//! 測ってサービスに送り、サービスはそれをファイルに残す。読み出しは操作ごとの回数と p50・p95・最大。
//! 予算（p95 の目標）と知らせ、ダッシュボードは次の段で足す。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない（[`crate::trace_paths`] と同じ扱い）。パスは [`PERF_PATH`]。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// 記録を送る（`POST`、本文は [`PerfBatch`]）・読む（`GET`、問い合わせは [`PerfQuery`]、応答は
/// [`PerfReport`]）入口。
pub const PERF_PATH: &str = "/v2/perf";

/// 1回に送れる記録の数の上限。
pub const PERF_BATCH_MAX: usize = 200;

/// 記録できる長さの上限（ミリ秒）。これより長いものは測り損ないとして捨てる。
pub const PERF_MS_MAX: u32 = 120_000;

/// 測る操作。画面を開くものは、開いた画面の種類で分ける。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PerfOp {
    /// ページを読み込んでから、最初の画面が描かれるまで（WASM の読み込みを含む）。
    Startup,
    /// 探す画面で、語を打ってから結果が描かれるまで。
    SearchResults,
    /// ここから下は、画面を移ってから、その画面の中身が描かれるまで（読み込み中の表示が消えるまで）。
    Home,
    Attention,
    AttentionItem,
    Works,
    Reading,
    Work,
    Threads,
    Thread,
    Agents,
    Session,
    Ideas,
    Timeline,
    ProjectSettings,
    Dot,
    Activity,
    History,
    Load,
    Models,
    Notifications,
    Docs,
    Search,
    QuickReplies,
}

impl PerfOp {
    /// すべての操作（読み出しの並びの順）。
    pub const ALL: [PerfOp; 24] = [
        PerfOp::Startup,
        PerfOp::SearchResults,
        PerfOp::Home,
        PerfOp::Attention,
        PerfOp::AttentionItem,
        PerfOp::Works,
        PerfOp::Reading,
        PerfOp::Work,
        PerfOp::Threads,
        PerfOp::Thread,
        PerfOp::Agents,
        PerfOp::Session,
        PerfOp::Ideas,
        PerfOp::Timeline,
        PerfOp::ProjectSettings,
        PerfOp::Dot,
        PerfOp::Activity,
        PerfOp::History,
        PerfOp::Load,
        PerfOp::Models,
        PerfOp::Notifications,
        PerfOp::Docs,
        PerfOp::Search,
        PerfOp::QuickReplies,
    ];
}

/// 測った1回。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PerfSample {
    pub op: PerfOp,
    /// かかった時間（ミリ秒）。
    pub ms: u32,
    /// 狭い画面（スマホの並び）で測ったか。
    #[serde(default)]
    pub narrow: bool,
}

/// `POST` [`PERF_PATH`] の本文。時刻はサービスが受け取った時刻にする。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PerfBatch {
    /// [`PERF_BATCH_MAX`] 件まで。
    pub samples: Vec<PerfSample>,
}

/// `GET` [`PERF_PATH`] の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PerfQuery {
    /// 数える日数（既定 7、上限 30）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// 操作1つの集計。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PerfOpStats {
    pub op: PerfOp,
    pub count: u32,
    pub p50_ms: u32,
    pub p95_ms: u32,
    pub max_ms: u32,
    /// そのうち狭い画面で測った回数。
    pub narrow: u32,
}

/// `GET` [`PERF_PATH`] の応答。記録のある操作だけを [`PerfOp::ALL`] の順に並べる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PerfReport {
    pub generated_at: Timestamp,
    pub days: u32,
    pub ops: Vec<PerfOpStats>,
}

/// 並べた長さから、近いほうの順位で百分位を取る（`percent` は 0〜100）。空なら 0。
pub fn percentile(sorted_ms: &[u32], percent: u32) -> u32 {
    if sorted_ms.is_empty() {
        return 0;
    }
    let rank = (u64::from(percent.min(100)) * sorted_ms.len() as u64).div_ceil(100);
    let at = usize::try_from(rank.max(1)).unwrap_or(usize::MAX) - 1;
    sorted_ms[at.min(sorted_ms.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_uses_the_nearest_rank() {
        let ms: Vec<u32> = (1..=100).collect();
        assert_eq!(percentile(&ms, 50), 50);
        assert_eq!(percentile(&ms, 95), 95);
        assert_eq!(percentile(&ms, 100), 100);
        assert_eq!(percentile(&[7], 95), 7);
        assert_eq!(percentile(&[], 95), 0);
        assert_eq!(percentile(&[1, 2, 3], 0), 1);
    }

    #[test]
    fn all_ops_are_listed_once() {
        let mut ops = PerfOp::ALL.to_vec();
        ops.sort();
        ops.dedup();
        assert_eq!(ops.len(), PerfOp::ALL.len());
    }

    #[test]
    fn samples_read_without_narrow() {
        let sample: PerfSample = serde_json::from_str(r#"{"op":"thread","ms":120}"#).unwrap();
        assert_eq!(
            sample,
            PerfSample {
                op: PerfOp::Thread,
                ms: 120,
                narrow: false
            }
        );
    }
}
