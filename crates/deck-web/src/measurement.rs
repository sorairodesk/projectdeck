//! 計測の契約（#205 の③）を、作業の詳細と Idea の詳細で見る・付ける・付け直す・外すための文と
//! 入力欄の読み方。画面は `view/measurement.rs`。
//!
//! 契約の形と欠けの確かめは [`deck_api::MeasurementContract`]。入力欄は文字のまま持ち、付けるときに
//! 数に直してから同じ確かめ（[`MeasurementContract::gaps`]）に当てる。サービスも同じ確かめで断るが、
//! 送る前に画面で欠けを出す。
//!
//! 候補ごとの結果（[`MeasurementResult`]）を、新しい順に並べて読む文もここに置く。判定はサービスが
//! 残すときに付けたものをそのまま出し、画面では付け直さない。

use crate::sort::SmallSort;
use deck_api::{
    AcceptRule, AttachedMeasurement, AttentionStatus, MEASUREMENT_FORBIDDEN_MAX, MeasuredBy,
    MeasurementContract, MeasurementResult, MeasurementResultList, MeasurementTarget,
    MeasurementVerdict, MetricDirection, measurement_paths, percent_encode,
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

/// 良くなる向きの、画面に出す名前。
fn direction_label(direction: MetricDirection) -> &'static str {
    match direction {
        MetricDirection::HigherIsBetter => "大きいほど良い",
        MetricDirection::LowerIsBetter => "小さいほど良い",
    }
}

/// 付いている契約を読む行。
pub fn summary_lines(contract: &MeasurementContract) -> Vec<String> {
    let direction = direction_label(contract.direction);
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

/// 初めに出す結果の数（新しいものから）。残りはボタンで出す。
pub const RESULTS_SHOWN: usize = 20;

/// 付けた先の結果を読むパス。
pub fn results_path(target: &MeasurementTarget) -> String {
    let (name, id) = match target {
        MeasurementTarget::Track(id) => ("track", &id.0),
        MeasurementTarget::Idea(id) => ("idea", &id.0),
    };
    let path = measurement_paths::MEASUREMENT_RESULTS;
    format!("{path}?{name}={}", percent_encode(id))
}

/// 判定の印と名前。色が見えなくても分かるように、印の形も判定ごとに変える。
pub fn verdict_label(verdict: MeasurementVerdict) -> (&'static str, &'static str) {
    match verdict {
        MeasurementVerdict::Accept => ("✓", "採る"),
        MeasurementVerdict::Reject => ("×", "捨てる"),
        MeasurementVerdict::Exception => ("！", "人が決める"),
    }
}

/// まだ決めていない「人が決める」か。判断待ちを出す前の版が残した結果は、答えが分からないので、決めていない
/// ものとして扱う。
fn is_undecided(result: &MeasurementResult) -> bool {
    let waiting = |status| status == AttentionStatus::Open;
    result.verdict == MeasurementVerdict::Exception
        && result.ask.as_ref().is_none_or(|ask| waiting(ask.status))
}

/// 結果の1件の行のクラス。まだ決めていない「人が決める」だけ、太い線と太字にする
/// （`style/080-works-tracks.css`）。
pub fn result_class(result: &MeasurementResult) -> &'static str {
    match is_undecided(result) {
        true => "measurement-result undecided",
        false => "measurement-result",
    }
}

/// 「人が決める」への利用者の答えの行。`resolved_at` は画面の時間帯で書いた、答えた時刻。答えを待って
/// いる間と、判断待ちに出していない結果にはない。
pub fn answer_line(result: &MeasurementResult, resolved_at: &str) -> Option<String> {
    let ask = result.ask.as_ref()?;
    match (ask.status, ask.decided) {
        (AttentionStatus::Open, _) => None,
        (_, Some(verdict)) => Some(format!(
            "あなたの答え：{}（{resolved_at}）",
            verdict_label(verdict).1
        )),
        (_, None) => Some("判断待ちは、答えないまま閉じた".to_owned()),
    }
}

/// 結果を読めなかったときの文。
pub fn results_failed(reason: &str) -> String {
    format!("計測の結果を取得できません：{reason}（この欄を開き直すと、もう一度読みます）")
}

/// 一覧の見出し。件数と、判定ごとの数。
pub fn results_heading(list: &MeasurementResultList) -> String {
    if list.items.is_empty() {
        return "計測の結果はまだない".to_owned();
    }
    let count = |verdict| list.items.iter().filter(|r| r.verdict == verdict).count();
    let undecided = match list.items.iter().filter(|r| is_undecided(r)).count() {
        0 => String::new(),
        n => format!("、うちまだ決めていない {n}"),
    };
    format!(
        "計測の結果 {} 件（採る {}・捨てる {}・人が決める {}{undecided}）",
        list.items.len(),
        count(MeasurementVerdict::Accept),
        count(MeasurementVerdict::Reject),
        count(MeasurementVerdict::Exception)
    )
}

/// 読めずに飛ばした行があるときの注意。数は付けた先で絞る前のもの。
pub fn unreadable_note(list: &MeasurementResultList) -> Option<String> {
    (list.unreadable > 0).then(|| {
        format!(
            "結果の記録に、読めない行が {} 行ある（どの作業や Idea の結果かは分からない）",
            list.unreadable
        )
    })
}

/// 計った時刻の新しい順。同じ時刻なら、後から残したものを先に。
pub fn newest_first(mut items: Vec<MeasurementResult>) -> Vec<MeasurementResult> {
    items.reverse();
    items.small_sort_by_key(|item| std::cmp::Reverse(item.measured_at));
    items
}

/// 計測の値の行。`measured_at` は画面の時間帯で書いた、計った時刻。
pub fn result_line(result: &MeasurementResult, measured_at: &str) -> String {
    // 99.33333333333331 のような端数を出さないように、有効数字9桁に丸める。
    let mean = format!("{:.8e}", result.value)
        .parse()
        .unwrap_or(result.value);
    let by = match result.measured_by {
        MeasuredBy::Bot => "bot",
        MeasuredBy::User => "人",
    };
    format!("平均 {mean}・計った時刻 {measured_at}・計ったのは {by}")
}

/// 採らなかった理由の行。採ったときはない。
pub fn reasons_line(result: &MeasurementResult) -> Option<String> {
    let labels: Vec<_> = result.reasons.iter().map(|r| r.label()).collect();
    (!labels.is_empty()).then(|| format!("理由：{}", labels.join("、")))
}

/// 判定に使った契約の写しが、今の契約（`current`）と違うときの注意。同じなら `None`。
pub fn contract_note(
    result: &MeasurementResult,
    current: Option<&AttachedMeasurement>,
) -> Option<String> {
    let note = match (&result.contract, current) {
        (None, None) => return None,
        (None, Some(_)) => "今の契約は、この結果を残したあとに付いた".to_owned(),
        (Some(_), None) => "判定に使った契約は、今は外れている".to_owned(),
        (Some(then), Some(now)) => {
            let changed = changed_terms(&then.contract, &now.contract);
            if !changed.is_empty() {
                format!(
                    "判定に使った契約は、今の契約と違う（判定のとき：{}）",
                    changed.join("、")
                )
            } else if then.fixed_at != now.fixed_at {
                "今の契約は、中身は同じだが、この判定のあとに決め直してある".to_owned()
            } else {
                return None;
            }
        }
    };
    Some(note)
}

/// 今の契約と違う項目の、判定のときの中身。
fn changed_terms(then: &MeasurementContract, now: &MeasurementContract) -> Vec<String> {
    // 桁の多い値は、JSON を読み直すと最後の1桁がずれることがある。そのぶんは同じとみなす。
    let moved = |a: f64, b: f64| (a - b).abs() > 1e-12 * a.abs().max(b.abs());
    let mut terms = Vec::new();
    if then.metric != now.metric {
        terms.push(format!("測るもの {}", then.metric));
    }
    if then.direction != now.direction {
        terms.push(direction_label(then.direction).to_owned());
    }
    for (name, a, b) in [
        ("基準", then.baseline, now.baseline),
        ("目標", then.target, now.target),
        ("誤差とみなす幅", then.noise_floor, now.noise_floor),
    ] {
        if moved(a, b) {
            terms.push(format!("{name} {a}"));
        }
    }
    if then.seeds != now.seeds {
        terms.push(format!("測る回数 {}", then.seeds));
    }
    if then.held_out != now.held_out {
        let held_out = then.held_out.as_deref().unwrap_or("なし");
        terms.push(format!("取り置きのデータ {held_out}"));
    }
    if then.forbidden != now.forbidden {
        let forbidden = match then.forbidden.is_empty() {
            true => "なし".to_owned(),
            false => then.forbidden.join("・"),
        };
        terms.push(format!("してはいけないこと {forbidden}"));
    }
    if then.rule != now.rule {
        terms.push(format!("採る条件 {}", rule_label(then.rule)));
    }
    terms
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionId, IdeaId, MeasurementAsk, MeasurementGap, MeasurementReason, Timestamp, TrackId,
    };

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

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn attached(contract: MeasurementContract, fixed_at: i64) -> AttachedMeasurement {
        AttachedMeasurement {
            target: MeasurementTarget::Track(TrackId("t1".into())),
            contract,
            fixed_at: at(fixed_at),
        }
    }

    /// `filled()` の契約（時刻 10 に決めた）で採った結果。
    fn accepted(candidate: &str, measured_at: i64) -> MeasurementResult {
        MeasurementResult {
            target: MeasurementTarget::Track(TrackId("t1".into())),
            candidate: candidate.into(),
            samples: vec![88.0, 89.0, 90.0],
            value: 89.0,
            measured_at: at(measured_at),
            measured_by: MeasuredBy::Bot,
            recorded_at: at(measured_at),
            contract: Some(attached(filled().contract().unwrap(), 10)),
            verdict: MeasurementVerdict::Accept,
            reasons: vec![],
            ask: None,
        }
    }

    #[test]
    fn results_are_read_by_their_target() {
        let track = MeasurementTarget::Track(TrackId("t1".into()));
        assert_eq!(results_path(&track), "/v2/measurement-results?track=t1");
        let idea = MeasurementTarget::Idea(IdeaId("a&b".into()));
        assert_eq!(results_path(&idea), "/v2/measurement-results?idea=a%26b");
    }

    #[test]
    fn every_verdict_has_its_own_mark_and_name() {
        assert_eq!(verdict_label(MeasurementVerdict::Accept), ("✓", "採る"));
        assert_eq!(verdict_label(MeasurementVerdict::Reject), ("×", "捨てる"));
        assert_eq!(
            verdict_label(MeasurementVerdict::Exception),
            ("！", "人が決める")
        );
        // 太い線と太字は「人が決める」だけ。
        let undecided = |verdict| {
            let result = MeasurementResult {
                verdict,
                ..accepted("a", 20)
            };
            result_class(&result).contains("undecided")
        };
        assert!(undecided(MeasurementVerdict::Exception));
        assert!(!undecided(MeasurementVerdict::Accept));
        assert!(!undecided(MeasurementVerdict::Reject));
    }

    #[test]
    fn an_answered_exception_shows_the_answer_and_loses_the_mark() {
        let asked = |status, decided| MeasurementResult {
            verdict: MeasurementVerdict::Exception,
            ask: Some(MeasurementAsk {
                attention: AttentionId("measurement:1".into()),
                status,
                decided,
                resolved_at: None,
            }),
            ..accepted("a", 20)
        };
        let open = asked(AttentionStatus::Open, None);
        assert_eq!(answer_line(&open, ""), None);
        assert!(result_class(&open).contains("undecided"));
        let answered = asked(AttentionStatus::Answered, Some(MeasurementVerdict::Reject));
        assert_eq!(
            answer_line(&answered, "12/22 20:00").unwrap(),
            "あなたの答え：捨てる（12/22 20:00）"
        );
        assert!(!result_class(&answered).contains("undecided"));
        let closed = asked(AttentionStatus::Dismissed, None);
        assert_eq!(
            answer_line(&closed, "").unwrap(),
            "判断待ちは、答えないまま閉じた"
        );
        assert!(!result_class(&closed).contains("undecided"));
        assert_eq!(answer_line(&accepted("a", 20), ""), None);
    }

    #[test]
    fn a_failed_read_says_why_and_how_to_retry() {
        assert_eq!(
            results_failed("サービスに届かない"),
            "計測の結果を取得できません：サービスに届かない（この欄を開き直すと、もう一度読みます）"
        );
    }

    #[test]
    fn the_heading_counts_the_verdicts_and_the_unreadable_lines() {
        let mut list = MeasurementResultList::default();
        assert_eq!(results_heading(&list), "計測の結果はまだない");
        assert_eq!(unreadable_note(&list), None);
        let unclear = MeasurementResult {
            verdict: MeasurementVerdict::Exception,
            ..accepted("b", 21)
        };
        list.items = vec![accepted("a", 20), unclear.clone(), unclear];
        list.unreadable = 2;
        assert_eq!(
            results_heading(&list),
            "計測の結果 3 件（採る 1・捨てる 0・人が決める 2、うちまだ決めていない 2）"
        );
        for item in &mut list.items[1..] {
            item.ask = Some(MeasurementAsk {
                attention: AttentionId("measurement:1".into()),
                status: AttentionStatus::Answered,
                decided: Some(MeasurementVerdict::Accept),
                resolved_at: None,
            });
        }
        assert_eq!(
            results_heading(&list),
            "計測の結果 3 件（採る 1・捨てる 0・人が決める 2）"
        );
        assert_eq!(
            unreadable_note(&list).unwrap(),
            "結果の記録に、読めない行が 2 行ある（どの作業や Idea の結果かは分からない）"
        );
    }

    #[test]
    fn the_newest_measurement_comes_first() {
        // 残した順。c は後から残したが、計ったのは前。
        let items = vec![
            accepted("a", 20),
            accepted("b", 30),
            accepted("c", 15),
            accepted("d", 30),
        ];
        let names: Vec<_> = newest_first(items)
            .into_iter()
            .map(|r| r.candidate)
            .collect();
        assert_eq!(names, ["d", "b", "a", "c"]);
    }

    #[test]
    fn a_result_shows_the_mean_who_measured_and_why() {
        let mut result = accepted("a", 20);
        assert_eq!(
            result_line(&result, "12/22 19:00"),
            "平均 89・計った時刻 12/22 19:00・計ったのは bot"
        );
        assert_eq!(reasons_line(&result), None);
        result.value = 298.0 / 3.0;
        result.measured_by = MeasuredBy::User;
        result.verdict = MeasurementVerdict::Reject;
        result.reasons = vec![
            MeasurementReason::WithinNoise,
            MeasurementReason::TargetNotReached,
        ];
        assert_eq!(
            result_line(&result, "12/22 19:00"),
            "平均 99.3333333・計った時刻 12/22 19:00・計ったのは 人"
        );
        assert_eq!(
            reasons_line(&result).unwrap(),
            "理由：基準より誤差の幅を超えて良くなっていない、目標に届いていない"
        );
    }

    #[test]
    fn a_result_without_a_contract_says_so() {
        let mut result = accepted("a", 20);
        result.contract = None;
        result.verdict = MeasurementVerdict::Exception;
        result.reasons = vec![MeasurementReason::NoContract];
        assert_eq!(reasons_line(&result).unwrap(), "理由：契約が付いていない");
        assert_eq!(contract_note(&result, None), None);
        let now = attached(filled().contract().unwrap(), 30);
        assert_eq!(
            contract_note(&result, Some(&now)).unwrap(),
            "今の契約は、この結果を残したあとに付いた"
        );
    }

    #[test]
    fn a_result_judged_by_another_contract_says_what_changed() {
        let result = accepted("a", 20);
        let same = attached(filled().contract().unwrap(), 10);
        assert_eq!(contract_note(&result, Some(&same)), None);
        assert_eq!(
            contract_note(&result, None).unwrap(),
            "判定に使った契約は、今は外れている"
        );
        // 読み直しで最後の1桁がずれても、同じ契約とみなす。
        let mut reread = same.clone();
        reread.contract.baseline = 120f64.next_up();
        assert_eq!(contract_note(&result, Some(&reread)), None);

        let refixed = attached(filled().contract().unwrap(), 30);
        assert_eq!(
            contract_note(&result, Some(&refixed)).unwrap(),
            "今の契約は、中身は同じだが、この判定のあとに決め直してある"
        );

        let mut changed = refixed;
        changed.contract.target = 100.0;
        changed.contract.rule = AcceptRule::ReachesTarget;
        assert_eq!(
            contract_note(&result, Some(&changed)).unwrap(),
            "判定に使った契約は、今の契約と違う（判定のとき：目標 90、採る条件 基準を超え、目標にも届く）"
        );
        changed.contract = MeasurementContract {
            metric: "p99（ms）".into(),
            direction: MetricDirection::HigherIsBetter,
            baseline: 1.0,
            target: 2.0,
            noise_floor: 0.5,
            seeds: 5,
            held_out: Some("別の記録".into()),
            forbidden: vec![],
            rule: AcceptRule::BeatsBaseline,
        };
        assert_eq!(
            contract_note(&result, Some(&changed)).unwrap(),
            "判定に使った契約は、今の契約と違う（判定のとき：測るもの p95 の応答時間（ms）、\
             小さいほど良い、基準 120、目標 90、誤差とみなす幅 5、測る回数 3、\
             取り置きのデータ 先週の操作の記録、\
             してはいけないこと 計測の仕掛けを書き換えない・キャッシュを温めて測らない、\
             採る条件 基準を超え、目標にも届く）"
        );
    }
}
