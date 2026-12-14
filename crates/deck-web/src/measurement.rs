//! 計測の契約（#205 の③）を、作業の詳細と Idea の詳細で見る・付ける・付け直す・外すための文と
//! 入力欄の読み方。画面は `view/measurement.rs`。
//!
//! 契約の形と欠けの確かめは [`deck_api::MeasurementContract`]。入力欄は文字のまま持ち、付けるときに
//! 数に直してから同じ確かめ（[`MeasurementContract::gaps`]）に当てる。サービスも同じ確かめで断るが、
//! 送る前に画面で欠けを出す。

use deck_api::{
    AcceptRule, AttachedMeasurement, MEASUREMENT_FORBIDDEN_MAX, MeasurementContract,
    MeasurementTarget, MetricDirection,
};

/// 採る条件の選び肢（値・画面の名前）。
pub const RULES: [(AcceptRule, &str, &str); 3] = [
    (AcceptRule::Both, "both", "基準を超え、目標にも届く"),
    (
        AcceptRule::BeatsBaseline,
        "beats_baseline",
        "基準よりノイズの幅を超えて良い",
    ),
    (AcceptRule::ReachesTarget, "reaches_target", "目標に届く"),
];

/// 採る条件の、画面に出す名前。
pub fn rule_label(rule: AcceptRule) -> &'static str {
    RULES
        .iter()
        .find(|(r, _, _)| *r == rule)
        .map_or("", |(_, _, label)| label)
}

/// 採る条件の、選び肢の値。
pub fn rule_value(rule: AcceptRule) -> &'static str {
    RULES
        .iter()
        .find(|(r, _, _)| *r == rule)
        .map_or("both", |(_, value, _)| value)
}

/// 選び肢の値から採る条件。知らない値は「両方」。
pub fn rule_of(value: &str) -> AcceptRule {
    RULES
        .iter()
        .find(|(_, v, _)| *v == value)
        .map_or(AcceptRule::Both, |(rule, _, _)| *rule)
}

/// 入力欄の中身。数も文字のまま持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractForm {
    pub metric: String,
    /// 大きいほど良いか。
    pub higher: bool,
    pub baseline: String,
    pub target: String,
    pub noise: String,
    pub seeds: String,
    pub held_out: String,
    /// 禁止事項。1行に1つ。
    pub forbidden: String,
    pub rule: AcceptRule,
}

impl ContractForm {
    /// 新しく付けるときの空の欄。seed は 3 回、採る条件は「両方」から始める。
    pub fn blank() -> Self {
        ContractForm {
            metric: String::new(),
            higher: true,
            baseline: String::new(),
            target: String::new(),
            noise: "0".to_owned(),
            seeds: "3".to_owned(),
            held_out: String::new(),
            forbidden: "計測の仕掛けやベンチマークを書き換えない".to_owned(),
            rule: AcceptRule::Both,
        }
    }

    /// 付いている契約を、付け直すための欄にする。
    pub fn from_contract(contract: &MeasurementContract) -> Self {
        ContractForm {
            metric: contract.metric.clone(),
            higher: contract.direction == MetricDirection::HigherIsBetter,
            baseline: contract.baseline.to_string(),
            target: contract.target.to_string(),
            noise: contract.noise_floor.to_string(),
            seeds: contract.seeds.to_string(),
            held_out: contract.held_out.clone().unwrap_or_default(),
            forbidden: contract.forbidden.join("\n"),
            rule: contract.rule,
        }
    }

    /// 欄を契約にする。数に直せない欄と、契約の欠けを、画面に出す文で返す。
    pub fn contract(&self) -> Result<MeasurementContract, Vec<String>> {
        let mut problems = Vec::new();
        let mut number = |text: &str, name: &str| match text.trim().parse::<f64>() {
            Ok(value) if value.is_finite() => value,
            _ => {
                problems.push(format!("{name}が数でない"));
                0.0
            }
        };
        let baseline = number(&self.baseline, "基準");
        let target = number(&self.target, "目標");
        let noise_floor = number(&self.noise, "ノイズの幅");
        let seeds = match self.seeds.trim().parse::<u32>() {
            Ok(n) => n,
            Err(_) => {
                problems.push("seed の数が整数でない".to_owned());
                0
            }
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        let held_out = self.held_out.trim();
        let contract = MeasurementContract {
            metric: self.metric.trim().to_owned(),
            direction: if self.higher {
                MetricDirection::HigherIsBetter
            } else {
                MetricDirection::LowerIsBetter
            },
            baseline,
            target,
            noise_floor,
            seeds,
            held_out: (!held_out.is_empty()).then(|| held_out.to_owned()),
            forbidden: self
                .forbidden
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            rule: self.rule,
        };
        let gaps = contract.gaps();
        if gaps.is_empty() {
            Ok(contract)
        } else {
            Err(gaps.iter().map(|gap| gap.label().to_owned()).collect())
        }
    }
}

/// 付いている契約を読む行。
pub fn summary_lines(contract: &MeasurementContract) -> Vec<String> {
    let direction = match contract.direction {
        MetricDirection::HigherIsBetter => "大きいほど良い",
        MetricDirection::LowerIsBetter => "小さいほど良い",
    };
    let mut lines = vec![
        format!(
            "{}：基準 {} → 目標 {}（{direction}、誤差とみなす幅 {}）",
            contract.metric, contract.baseline, contract.target, contract.noise_floor
        ),
        format!(
            "seed を変えて {} 回測った平均で判定。採る条件：{}",
            contract.seeds,
            rule_label(contract.rule)
        ),
    ];
    if let Some(held_out) = &contract.held_out {
        lines.push(format!("取り置きのデータ：{held_out}"));
    }
    if !contract.forbidden.is_empty() {
        lines.push(format!(
            "してはいけないこと：{}",
            contract.forbidden.join("、")
        ));
    }
    lines
}

/// 一覧から、その先に付いている契約。
pub fn attached_to<'a>(
    items: &'a [AttachedMeasurement],
    target: &MeasurementTarget,
) -> Option<&'a AttachedMeasurement> {
    items.iter().find(|item| &item.target == target)
}

/// 禁止事項の欄の下に出す注意。
pub fn forbidden_hint() -> String {
    format!("1行に1つ、{MEASUREMENT_FORBIDDEN_MAX} 個まで")
}

#[cfg(test)]
mod tests {
    use deck_api::{IdeaId, MeasurementGap, Timestamp, TrackId};

    use super::*;

    fn filled() -> ContractForm {
        ContractForm {
            metric: "p95 の応答時間（ms）".into(),
            higher: false,
            baseline: "120".into(),
            target: "90".into(),
            noise: "5".into(),
            seeds: "3".into(),
            held_out: "先週の操作の記録".into(),
            forbidden: "計測の仕掛けを書き換えない\n\n  キャッシュを温めて測らない ".into(),
            rule: AcceptRule::Both,
        }
    }

    #[test]
    fn a_filled_form_becomes_a_contract_and_comes_back_the_same() {
        let contract = filled().contract().unwrap();
        assert_eq!(contract.direction, MetricDirection::LowerIsBetter);
        assert_eq!(
            contract.forbidden,
            ["計測の仕掛けを書き換えない", "キャッシュを温めて測らない"]
        );
        let again = ContractForm::from_contract(&contract);
        assert_eq!(again.contract().unwrap(), contract);
        assert_eq!(again.baseline, "120");
    }

    #[test]
    fn numbers_that_do_not_parse_are_named_before_the_gaps() {
        let mut form = filled();
        form.baseline = "速い".into();
        form.seeds = "1.5".into();
        assert_eq!(
            form.contract().unwrap_err(),
            ["基準が数でない", "seed の数が整数でない"]
        );
        let mut form = filled();
        form.target = "130".into();
        form.held_out = " ".into();
        assert_eq!(
            form.contract().unwrap_err(),
            [
                MeasurementGap::TargetNotBetter.label(),
                MeasurementGap::HeldOut.label()
            ]
        );
    }

    #[test]
    fn the_blank_form_starts_with_the_safe_defaults() {
        let blank = ContractForm::blank();
        assert_eq!(blank.rule, AcceptRule::Both);
        assert_eq!(blank.seeds, "3");
        assert!(blank.contract().is_err());
    }

    #[test]
    fn rules_round_trip_through_the_select_values() {
        for (rule, value, _) in RULES {
            assert_eq!(rule_of(rule_value(rule)), rule);
            assert_eq!(rule_value(rule_of(value)), value);
        }
        assert_eq!(rule_of("知らない"), AcceptRule::Both);
    }

    #[test]
    fn the_summary_reads_the_whole_contract() {
        let lines = summary_lines(&filled().contract().unwrap());
        assert_eq!(
            lines[0],
            "p95 の応答時間（ms）：基準 120 → 目標 90（小さいほど良い、誤差とみなす幅 5）"
        );
        assert_eq!(
            lines[1],
            "seed を変えて 3 回測った平均で判定。採る条件：基準を超え、目標にも届く"
        );
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn the_contract_is_found_by_its_target() {
        let at = Timestamp::from_unix_secs(0).unwrap();
        let items = vec![AttachedMeasurement {
            target: MeasurementTarget::Track(TrackId("t1".into())),
            contract: filled().contract().unwrap(),
            fixed_at: at,
        }];
        assert!(attached_to(&items, &MeasurementTarget::Track(TrackId("t1".into()))).is_some());
        assert!(attached_to(&items, &MeasurementTarget::Idea(IdeaId("t1".into()))).is_none());
    }
}
