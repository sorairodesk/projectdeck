//! 画面の表示時間の記録（#243 の最初の段）。
//!
//! Web の画面が、主な操作（起動、画面を開く、探す）で、操作してから中身が描かれるまでにかかった時間を
//! 測ってサービスに送り、サービスはそれをファイルに残す。読み出しは操作ごとの回数と p50・p95・最大。
//!
//! p95 の目標（[`PerfOp::budget_ms`]）と表示名（[`PerfOp::label`]）、判定に要る回数（[`PERF_MIN_COUNT`]）
//! もここに置き、Web の表示の速さの画面（deck-web の `perf_budget.rs`）とサービスの週に1回の見張り
//! （deck-service の `service/perf_watch.rs`）が同じ表を読む（#689）。CLI の `deck-cli/src/perf.rs` は
//! まだ写しを持っている（ここに寄せるのは #689 の残り）。
//!
//! 目標は、Google の RAIL の考え方と Core Web Vitals の INP の基準から決めた。
//!
//! - 起動（[`PerfOp::Startup`]）：2 秒。RAIL の Load の「2 回目以降の読み込みは 2 秒未満」。Deck は
//!   同じ端末で何度も開くので、初回（遅い回線で 5 秒）ではなくこちらに合わせる。
//! - 探す（[`PerfOp::SearchResults`]）：200 ミリ秒。結果は端末の中で探すので、打ってから描かれるまでを
//!   INP の「良い」（200 ミリ秒以下）に合わせる。
//! - 画面を開く（そのほか全部）：1 秒。RAIL の「1 秒を超えると、していたことから気がそれる」。サービスに
//!   取りに行く時間と、画面ごとの WASM（#520）を読む時間を含む。
//!
//! INP と RAIL の基準は 75 パーセンタイル・体感の目安なので、p95 に当てるのは厳しめになる。超えた
//! 操作を見つけて直す順を決めるための印で、超えたら失敗という線ではない。
//!
//! 出典：<https://web.dev/articles/rail>、<https://web.dev/articles/inp>。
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

/// 起動の p95 の目標（ミリ秒）。
pub const PERF_STARTUP_BUDGET_MS: u32 = 2_000;
/// 探す（打ってから結果が描かれるまで）の p95 の目標（ミリ秒）。
pub const PERF_SEARCH_BUDGET_MS: u32 = 200;
/// 画面を開くときの p95 の目標（ミリ秒）。
pub const PERF_PAGE_BUDGET_MS: u32 = 1_000;
/// これより少ない回数しか記録がない操作は、p95 が当てにならないので目標と比べない。
/// 20 回あれば、p95 は上から 1 回目を除いた値になる（近いほうの順位）。
pub const PERF_MIN_COUNT: u32 = 20;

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

    /// p95 の目標（ミリ秒）。決め方はこのモジュールの説明。
    pub const fn budget_ms(self) -> u32 {
        match self {
            PerfOp::Startup => PERF_STARTUP_BUDGET_MS,
            PerfOp::SearchResults => PERF_SEARCH_BUDGET_MS,
            _ => PERF_PAGE_BUDGET_MS,
        }
    }

    /// 画面と知らせに出す表示名。
    pub const fn label(self) -> &'static str {
        match self {
            PerfOp::Startup => "起動",
            PerfOp::SearchResults => "探す（結果が出るまで）",
            PerfOp::Home => "企画の一覧",
            PerfOp::Attention => "判断待ち",
            PerfOp::AttentionItem => "判断待ち1件",
            PerfOp::Works => "作業の看板",
            PerfOp::Reading => "Issue と PR の一覧",
            PerfOp::Work => "Issue と PR",
            PerfOp::Threads => "スレッドの一覧",
            PerfOp::Thread => "スレッド",
            PerfOp::Agents => "Agent",
            PerfOp::Session => "セッションの会話",
            PerfOp::Ideas => "Idea",
            PerfOp::Timeline => "全体の流れ",
            PerfOp::ProjectSettings => "企画の設定",
            PerfOp::Dot => "dot との会話",
            PerfOp::Activity => "動き",
            PerfOp::History => "進捗",
            PerfOp::Load => "稼働状況",
            PerfOp::Models => "モデルと推論",
            PerfOp::Notifications => "通知",
            PerfOp::Docs => "書類",
            PerfOp::Search => "探す（画面を開く）",
            PerfOp::QuickReplies => "定型文",
        }
    }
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
    fn budgets_and_labels_stay_as_they_were() {
        assert_eq!(PerfOp::Startup.budget_ms(), 2_000);
        assert_eq!(PerfOp::SearchResults.budget_ms(), 200);
        for op in PerfOp::ALL {
            if !matches!(op, PerfOp::Startup | PerfOp::SearchResults) {
                assert_eq!(op.budget_ms(), 1_000, "{op:?}");
            }
        }
        assert_eq!(PERF_MIN_COUNT, 20);
        assert_eq!(PerfOp::Startup.label(), "起動");
        assert_eq!(PerfOp::QuickReplies.label(), "定型文");
        let mut labels: Vec<&str> = PerfOp::ALL.into_iter().map(PerfOp::label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), PerfOp::ALL.len());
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
