//! 計測の契約（#205 の最初の段）。
//!
//! 「速くする」「当たりを増やす」のような最適化の作業で、候補を試す**前に**、何を測り、どこから
//! どこまで良くなれば採るか、を決めて固定しておくための型。後から基準をずらして「良くなった」と
//! 言えないようにする（SkillOpt 系の報告にある、取り置きのデータでの確かめ・複数の seed・ノイズの幅、
//! PERFOPT-Bench にある、計測の仕掛けを書き換えて速く見せる近道を禁じること）。
//!
//! Deck は計測そのものはしない（計測の仕組みは企画ごとに違う）。契約を持ち、候補ごとの結果を
//! 判定の式に当てて、採る・捨てる・人が決める、に振り分ける。
//!
//! 契約は Idea か Track に付ける（[`AttachedMeasurement`]、#205②）。Idea と Track の型には欄を足さず、
//! 付けた先の ID で引く別の記録にする（Idea・Track を組み立てるところを変えずに済み、契約を付けない
//! 作業には何も増えない）。候補ごとの結果を残し、判定で自動で捨てるのは次の段で行う。
//!
//! 付けた契約の読み書きは今は Web 版と CLI だけが使うので、[`MeasurementTarget`] から下の型は Swift に
//! 書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。パスは [`measurement_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdeaId, Timestamp, TrackId};

/// パス。
pub mod measurement_paths {
    /// 付けた契約の一覧（`GET`、応答は [`super::MeasurementContractList`]）と、付ける・付け直す（`PUT`、
    /// 本文は [`super::SetMeasurementContractRequest`]、応答は [`super::AttachedMeasurement`]）。
    pub const MEASUREMENT_CONTRACTS: &str = "/v2/measurement-contracts";
    /// 外す（`POST`、本文は [`super::RemoveMeasurementContractRequest`]、応答の本文はない）。
    pub const MEASUREMENT_CONTRACTS_REMOVE: &str = "/v2/measurement-contracts/remove";
}

/// 付けられる契約の数の上限。
pub const MEASUREMENT_CONTRACTS_MAX: usize = 1000;

/// 測るものの名前（単位を含む）の長さの上限（文字数）。
pub const MEASUREMENT_TEXT_MAX_CHARS: usize = 200;
/// 禁止事項の数の上限。
pub const MEASUREMENT_FORBIDDEN_MAX: usize = 10;
/// seed の数の上限。
pub const MEASUREMENT_SEEDS_MAX: u32 = 100;

/// 良くなる向き。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricDirection {
    /// 大きいほど良い（当たりの割合、処理の速さ）。
    HigherIsBetter,
    /// 小さいほど良い（応答の時間、大きさ、失敗の数）。
    LowerIsBetter,
}

/// 採る条件。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AcceptRule {
    /// 基準よりノイズの幅を超えて良い。
    BeatsBaseline,
    /// 目標に届いている。
    ReachesTarget,
    /// 基準よりノイズの幅を超えて良く、目標にも届いている。
    Both,
}

/// 計測の契約。候補を試す前に決め、試している間は変えない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MeasurementContract {
    /// 測るもの（単位を含む。例「p95 の応答時間（ms）」）。
    pub metric: String,
    pub direction: MetricDirection,
    /// 今の値（候補を試す前に、同じやり方で測ったもの）。
    pub baseline: f64,
    /// 目標の値。
    pub target: f64,
    /// これ以下の差は誤差とみなす幅（0 以上、`metric` と同じ単位）。
    pub noise_floor: f64,
    /// 1つの候補を何回（seed を変えて）測るか。判定には平均を使う。
    pub seeds: u32,
    /// 取り置きのデータ（候補を作るときに見せない、確かめだけに使うもの）の説明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_out: Option<String>,
    /// してはいけないこと（計測の仕掛けやベンチマークを書き換える、など）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden: Vec<String>,
    pub rule: AcceptRule,
}

// 値はすべて有限の数（[`MeasurementContract::gaps`] で確かめる）なので、等しさは反射的に扱える。
impl Eq for MeasurementContract {}

/// 契約で欠けている・おかしいもの。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementGap {
    /// 測るものの名前がない、または長すぎる。
    Metric,
    /// 基準・目標・ノイズの幅のどれかが有限の数でない。
    NotFinite,
    /// ノイズの幅が負。
    NegativeNoise,
    /// 目標が基準より良い向きにない（目標まで動いても良くならない）。
    TargetNotBetter,
    /// 目標と基準の差がノイズの幅以下で、誤差と見分けられない。
    TargetWithinNoise,
    /// seed の数が 0 か、上限を超える。
    Seeds,
    /// 取り置きのデータの説明がない。
    HeldOut,
    /// 禁止事項が多すぎるか、空の・長すぎる項目がある。
    Forbidden,
}

impl MeasurementGap {
    /// 画面とエラーに出す名前。
    pub fn label(self) -> &'static str {
        match self {
            MeasurementGap::Metric => "測るものの名前がない・長すぎる",
            MeasurementGap::NotFinite => "数でない値がある",
            MeasurementGap::NegativeNoise => "ノイズの幅が負",
            MeasurementGap::TargetNotBetter => "目標が基準より良い向きにない",
            MeasurementGap::TargetWithinNoise => "目標と基準の差がノイズの幅以下",
            MeasurementGap::Seeds => "seed の数が 0 か多すぎる",
            MeasurementGap::HeldOut => "取り置きのデータがない",
            MeasurementGap::Forbidden => "禁止事項が多すぎる・空や長すぎる項目がある",
        }
    }
}

/// 判定の結果。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementVerdict {
    /// 判定の式を満たした。
    Accept,
    /// 判定の式を満たさない。人に聞かずに捨ててよい。
    Reject,
    /// 式では決められない（測った回数が契約と違う、値が有限でない、契約が欠けている）。人が決める。
    Exception,
}

impl MeasurementContract {
    /// 欠けている・おかしいもの。揃っていれば空。
    pub fn gaps(&self) -> Vec<MeasurementGap> {
        let mut gaps = Vec::new();
        let metric = self.metric.trim();
        if metric.is_empty() || metric.chars().count() > MEASUREMENT_TEXT_MAX_CHARS {
            gaps.push(MeasurementGap::Metric);
        }
        let finite = [self.baseline, self.target, self.noise_floor]
            .iter()
            .all(|v| v.is_finite());
        if !finite {
            gaps.push(MeasurementGap::NotFinite);
        } else {
            if self.noise_floor < 0.0 {
                gaps.push(MeasurementGap::NegativeNoise);
            }
            let gain = self.gain(self.target);
            if gain <= 0.0 {
                gaps.push(MeasurementGap::TargetNotBetter);
            } else if gain <= self.noise_floor {
                gaps.push(MeasurementGap::TargetWithinNoise);
            }
        }
        if self.seeds == 0 || self.seeds > MEASUREMENT_SEEDS_MAX {
            gaps.push(MeasurementGap::Seeds);
        }
        if self.held_out.as_deref().is_none_or(|h| h.trim().is_empty()) {
            gaps.push(MeasurementGap::HeldOut);
        }
        let bad_item = |f: &String| {
            let f = f.trim();
            f.is_empty() || f.chars().count() > MEASUREMENT_TEXT_MAX_CHARS
        };
        if self.forbidden.len() > MEASUREMENT_FORBIDDEN_MAX || self.forbidden.iter().any(bad_item) {
            gaps.push(MeasurementGap::Forbidden);
        }
        gaps
    }

    /// 基準から `value` までの、良くなる向きに測った差（良くなれば正）。
    pub fn gain(&self, value: f64) -> f64 {
        match self.direction {
            MetricDirection::HigherIsBetter => value - self.baseline,
            MetricDirection::LowerIsBetter => self.baseline - value,
        }
    }

    /// 候補を seed ごとに測った値を、判定の式に当てる。値の数が `seeds` と違う、有限でない値がある、
    /// 契約が欠けているときは人が決める（[`MeasurementVerdict::Exception`]）。
    pub fn judge(&self, samples: &[f64]) -> MeasurementVerdict {
        if !self.gaps().is_empty()
            || samples.len() != self.seeds as usize
            || samples.iter().any(|v| !v.is_finite())
        {
            return MeasurementVerdict::Exception;
        }
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        let beats = self.gain(mean) > self.noise_floor;
        let reaches = self.gain(mean) >= self.gain(self.target);
        let pass = match self.rule {
            AcceptRule::BeatsBaseline => beats,
            AcceptRule::ReachesTarget => reaches,
            AcceptRule::Both => beats && reaches,
        };
        if pass {
            MeasurementVerdict::Accept
        } else {
            MeasurementVerdict::Reject
        }
    }
}

/// 契約を付ける先。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum MeasurementTarget {
    Idea(IdeaId),
    Track(TrackId),
}
crate::adjacent::adjacent_deserialize!(MeasurementTarget, content = "id", {
    "idea" => Idea(IdeaId),
    "track" => Track(TrackId),
});

/// Idea か Track に付けた契約。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachedMeasurement {
    pub target: MeasurementTarget,
    pub contract: MeasurementContract,
    /// 契約を（最後に）決めた時刻。候補の結果はこれより後に測ったものだけを数える。
    pub fixed_at: Timestamp,
}

/// `GET /v2/measurement-contracts` の応答。決めた時刻の古い順。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeasurementContractList {
    pub items: Vec<AttachedMeasurement>,
}

/// `PUT /v2/measurement-contracts` の本文。欠けのある契約（[`MeasurementContract::gaps`]）は断る。
/// 同じ先に付いていれば付け直し、決めた時刻を新しくする。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetMeasurementContractRequest {
    pub target: MeasurementTarget,
    pub contract: MeasurementContract,
}

/// `POST /v2/measurement-contracts/remove` の本文。付いていなければ何もしない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveMeasurementContractRequest {
    pub target: MeasurementTarget,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latency() -> MeasurementContract {
        MeasurementContract {
            metric: "p95 の応答時間（ms）".into(),
            direction: MetricDirection::LowerIsBetter,
            baseline: 120.0,
            target: 100.0,
            noise_floor: 5.0,
            seeds: 3,
            held_out: Some("本番の1日分の要求を取り置き".into()),
            forbidden: vec!["計測のスクリプトを書き換えない".into()],
            rule: AcceptRule::Both,
        }
    }

    #[test]
    fn targets_are_tagged_by_kind() {
        let target = MeasurementTarget::Track(TrackId("t-1".into()));
        assert_eq!(
            serde_json::to_value(&target).unwrap(),
            serde_json::json!({ "kind": "track", "id": "t-1" })
        );
    }

    #[test]
    fn a_full_contract_has_no_gaps() {
        assert!(latency().gaps().is_empty());
    }

    #[test]
    fn finds_gaps() {
        let mut c = latency();
        c.metric = " ".into();
        c.target = 130.0;
        c.seeds = 0;
        c.held_out = None;
        c.forbidden = vec![String::new()];
        assert_eq!(
            c.gaps(),
            vec![
                MeasurementGap::Metric,
                MeasurementGap::TargetNotBetter,
                MeasurementGap::Seeds,
                MeasurementGap::HeldOut,
                MeasurementGap::Forbidden,
            ]
        );
        let mut c = latency();
        c.target = 117.0;
        assert_eq!(c.gaps(), vec![MeasurementGap::TargetWithinNoise]);
        c.noise_floor = f64::NAN;
        assert_eq!(c.gaps(), vec![MeasurementGap::NotFinite]);
    }

    #[test]
    fn judges_by_the_mean_over_seeds() {
        let c = latency();
        assert_eq!(c.judge(&[98.0, 101.0, 99.0]), MeasurementVerdict::Accept);
        // 基準より良いが目標に届かない。
        assert_eq!(c.judge(&[108.0, 110.0, 109.0]), MeasurementVerdict::Reject);
        // 測った回数が契約と違う、値がおかしいときは人が決める。
        assert_eq!(c.judge(&[98.0, 99.0]), MeasurementVerdict::Exception);
        assert_eq!(
            c.judge(&[98.0, f64::INFINITY, 99.0]),
            MeasurementVerdict::Exception
        );
    }

    #[test]
    fn beats_baseline_only_needs_more_than_the_noise() {
        let mut c = latency();
        c.rule = AcceptRule::BeatsBaseline;
        c.direction = MetricDirection::HigherIsBetter;
        c.baseline = 0.50;
        c.target = 0.60;
        c.noise_floor = 0.06;
        assert_eq!(c.judge(&[0.54, 0.55, 0.56]), MeasurementVerdict::Reject);
        assert_eq!(c.judge(&[0.59, 0.60, 0.58]), MeasurementVerdict::Accept);
    }
}
