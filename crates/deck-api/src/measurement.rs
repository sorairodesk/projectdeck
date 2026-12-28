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
//! 作業には何も増えない）。
//!
//! 候補を測るたびに結果を1件残す（[`MeasurementResult`]）。残すときに契約の判定の式に当て、採る・
//! 捨てる・人が決める、を理由と一緒に付ける。「人が決める」は利用者の判断待ちに出し、答えを結果に
//! 添えて読めるようにする（[`MeasurementAsk`]）。判定も答えも記録だけで、コードや Track には何もしない。
//!
//! 付けた契約の読み書きは今は Web 版と CLI だけが使うので、[`MeasurementTarget`] から下の型は Swift に
//! 書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。パスは [`measurement_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionId, AttentionStatus, IdeaId, IdempotencyKey, Timestamp, TrackId};

/// パス。
pub mod measurement_paths {
    /// 付けた契約の一覧（`GET`、応答は [`super::MeasurementContractList`]）と、付ける・付け直す（`PUT`、
    /// 本文は [`super::SetMeasurementContractRequest`]、応答は [`super::AttachedMeasurement`]）。
    pub const MEASUREMENT_CONTRACTS: &str = "/v2/measurement-contracts";
    /// 外す（`POST`、本文は [`super::RemoveMeasurementContractRequest`]、応答の本文はない）。
    pub const MEASUREMENT_CONTRACTS_REMOVE: &str = "/v2/measurement-contracts/remove";
    /// 候補ごとの結果の一覧（`GET`、問い合わせは [`super::MeasurementResultsQuery`]、応答は
    /// [`super::MeasurementResultList`]）と、結果を残す（`POST`、本文は
    /// [`super::RecordMeasurementResultRequest`]、応答は [`super::MeasurementResult`]）。
    pub const MEASUREMENT_RESULTS: &str = "/v2/measurement-results";
}

/// 付けられる契約の数の上限。
pub const MEASUREMENT_CONTRACTS_MAX: usize = 1000;
/// 候補の名前の長さの上限（文字数）。
pub const MEASUREMENT_CANDIDATE_MAX_CHARS: usize = 200;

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
        self.assess(samples).0
    }

    /// [`Self::judge`] と同じ判定に、採らない理由を添える。採るときの理由は空。
    pub fn assess(&self, samples: &[f64]) -> (MeasurementVerdict, Vec<MeasurementReason>) {
        let mut unclear = Vec::new();
        if !self.gaps().is_empty() {
            unclear.push(MeasurementReason::ContractGap);
        }
        if samples.len() != self.seeds as usize {
            unclear.push(MeasurementReason::SeedCount);
        }
        let mean = measurement_mean(samples);
        if !samples.is_empty() && !mean.is_finite() {
            unclear.push(MeasurementReason::NotFinite);
        }
        if !unclear.is_empty() {
            return (MeasurementVerdict::Exception, unclear);
        }
        // 0.1 を3回足して3で割ると 0.1 をわずかに超える、のような計算の端数で判定が変わらないように、
        // 値の大きさに比べてごく小さい差は同じとみなす。
        let slack = 1e-9 * self.baseline.abs().max(self.target.abs()).max(mean.abs());
        let mut short = Vec::new();
        let needs_beat = matches!(self.rule, AcceptRule::BeatsBaseline | AcceptRule::Both);
        let needs_reach = matches!(self.rule, AcceptRule::ReachesTarget | AcceptRule::Both);
        if needs_beat && self.gain(mean) <= self.noise_floor + slack {
            short.push(MeasurementReason::WithinNoise);
        }
        if needs_reach && self.gain(mean) < self.gain(self.target) - slack {
            short.push(MeasurementReason::TargetNotReached);
        }
        if short.is_empty() {
            (MeasurementVerdict::Accept, short)
        } else {
            (MeasurementVerdict::Reject, short)
        }
    }
}

/// seed ごとの値の平均。値がないか、有限でない値があれば有限の数にならない。
pub fn measurement_mean(samples: &[f64]) -> f64 {
    samples.iter().sum::<f64>() / samples.len() as f64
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

/// だれが計ったか。送り手の申告で、Deck は確かめない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeasuredBy {
    Bot,
    /// 人。
    User,
}

/// 採らなかった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementReason {
    /// 付けた先に契約がない（人が決める）。
    NoContract,
    /// 契約を決める前に計っている（人が決める）。あとから決めた基準には当てない。
    BeforeContract,
    /// 契約が欠けている（人が決める）。
    ContractGap,
    /// 値の数が契約の seed の数と違う（人が決める）。
    SeedCount,
    /// 値か平均が有限の数でない（人が決める）。
    NotFinite,
    /// 基準との差がノイズの幅を超えない、または基準より悪い（捨てる）。
    WithinNoise,
    /// 目標に届いていない（捨てる）。
    TargetNotReached,
}

impl MeasurementReason {
    /// 画面と CLI に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            MeasurementReason::NoContract => "契約が付いていない",
            MeasurementReason::BeforeContract => "契約を決める前に計っている",
            MeasurementReason::ContractGap => "契約が欠けている",
            MeasurementReason::SeedCount => "値の数が契約の seed の数と違う",
            MeasurementReason::NotFinite => "数でない値がある",
            MeasurementReason::WithinNoise => "基準より誤差の幅を超えて良くなっていない",
            MeasurementReason::TargetNotReached => "目標に届いていない",
        }
    }
}

/// 候補を1回（契約の seed の数だけ）計った結果。残したら変えない。契約を変えても外しても、残した
/// ときの契約の写しと判定のままにする。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MeasurementResult {
    pub target: MeasurementTarget,
    /// 候補の名前。同じ名前で計り直したら、別の結果として並べて残す。
    pub candidate: String,
    /// seed ごとの値（送られた順）。
    pub samples: Vec<f64>,
    /// 計測の値（`samples` の平均。判定に使った値）。
    pub value: f64,
    pub measured_at: Timestamp,
    pub measured_by: MeasuredBy,
    pub recorded_at: Timestamp,
    /// 残したときに付いていた契約の写し。付いていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<AttachedMeasurement>,
    pub verdict: MeasurementVerdict,
    /// 採らなかった理由。採ったときは空（省く）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<MeasurementReason>,
    /// 「人が決める」の結果を利用者に聞いた判断待ちと、その答え。一覧と書き出しを読むときに添える値で、
    /// 結果の記録には残さない。聞いていないもの（採る・捨てると決まったもの、前の版が残したもの）は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<MeasurementAsk>,
}

/// 計測の結果を聞いた判断待ち（[`MeasurementResult::ask`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeasurementAsk {
    pub attention: AttentionId,
    pub status: AttentionStatus,
    /// 利用者の答え（`accept` か `reject`）。まだのときと、取り下げ・計り直しで閉じたときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided: Option<MeasurementVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
}

// 残した値は有限の数だけ（受け取るときに確かめ、JSON にも書けない）なので、等しさは反射的に扱える。
impl Eq for MeasurementResult {}

/// `GET /v2/measurement-results` の問い合わせ。どちらも省けば全部。両方は書けない。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeasurementResultsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idea: Option<IdeaId>,
}

/// `GET /v2/measurement-results` の応答。残した順。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeasurementResultList {
    pub items: Vec<MeasurementResult>,
    /// 読めずに飛ばした行の数（書きかけの行、新しい版が書いた行）。絞っても全体の数。0 なら省く。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unreadable: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// `POST /v2/measurement-results` の本文。判定は送らない（Deck が契約に当てて決める）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordMeasurementResultRequest {
    pub idempotency_key: IdempotencyKey,
    pub target: MeasurementTarget,
    pub candidate: String,
    /// seed ごとの値。1〜[`MEASUREMENT_SEEDS_MAX`] 個。
    pub samples: Vec<f64>,
    /// 計った時刻。省けば受け取った時刻。先の時刻は断る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_at: Option<Timestamp>,
    pub measured_by: MeasuredBy,
}

// 値は JSON で送るので有限の数だけになり、等しさは反射的に扱える。
impl Eq for RecordMeasurementResultRequest {}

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
    fn assess_gives_the_reasons() {
        use MeasurementReason::*;
        let c = latency();
        let reasons = |c: &MeasurementContract, samples: &[f64]| c.assess(samples).1;
        assert_eq!(reasons(&c, &[98.0, 101.0, 99.0]), vec![]);
        assert_eq!(reasons(&c, &[110.0; 3]), vec![TargetNotReached]);
        assert_eq!(
            reasons(&c, &[118.0; 3]),
            vec![WithinNoise, TargetNotReached]
        );
        assert_eq!(reasons(&c, &[98.0]), vec![SeedCount]);
        assert_eq!(reasons(&c, &[]), vec![SeedCount]);
        // 1つずつは有限でも、平均が有限にならなければ人が決める。
        assert_eq!(
            c.assess(&[f64::MAX; 3]),
            (MeasurementVerdict::Exception, vec![NotFinite])
        );
        // 式が見ないほうの条件は、理由にも出さない。
        let mut beats = latency();
        beats.rule = AcceptRule::BeatsBaseline;
        assert_eq!(reasons(&beats, &[118.0; 3]), vec![WithinNoise]);
        let mut reaches = latency();
        reaches.rule = AcceptRule::ReachesTarget;
        assert_eq!(reasons(&reaches, &[118.0; 3]), vec![TargetNotReached]);
        // ノイズの幅ちょうどの差は、超えていない。
        assert_eq!(reasons(&beats, &[115.0; 3]), vec![WithinNoise]);
        let mut gapped = latency();
        gapped.held_out = None;
        assert_eq!(gapped.judge(&[98.0; 3]), MeasurementVerdict::Exception);
        assert_eq!(reasons(&gapped, &[98.0; 3]), vec![ContractGap]);
    }

    /// 目標ちょうど・ノイズの幅ちょうどの値が、小数の計算の端数で逆の判定にならない。
    #[test]
    fn rounding_does_not_flip_the_verdict_at_the_edge() {
        let edge = |direction, baseline, target, noise_floor, rule| MeasurementContract {
            direction,
            baseline,
            target,
            noise_floor,
            rule,
            ..latency()
        };
        use MetricDirection::*;
        let lower = edge(LowerIsBetter, 0.2, 0.1, 0.01, AcceptRule::Both);
        assert_eq!(lower.judge(&[0.1; 3]), MeasurementVerdict::Accept);
        let higher = edge(HigherIsBetter, 0.30, 0.35, 0.01, AcceptRule::Both);
        assert_eq!(higher.judge(&[0.35; 3]), MeasurementVerdict::Accept);
        assert_eq!(higher.judge(&[0.3499; 3]), MeasurementVerdict::Reject);
        let beats = edge(HigherIsBetter, 0.7, 0.9, 0.1, AcceptRule::BeatsBaseline);
        assert_eq!(beats.judge(&[0.8; 3]), MeasurementVerdict::Reject);
        assert_eq!(beats.judge(&[0.8001; 3]), MeasurementVerdict::Accept);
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
