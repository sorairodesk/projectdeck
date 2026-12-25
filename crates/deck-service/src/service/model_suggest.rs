//! 振り分けの提案（#247 の④）。実績表（[`super::run_outcomes::tally`] の行）から、仕事の種類ごとに
//! どの実行役（実行役の名前・モデル・推論の強さ）が向いていそうかを、根拠つきで返す。
//!
//! 提案は目安で、Deck はこれでモデルを変えない（Track・企画の設定と起動の要求が優先。自動の振り分けは
//! #247 の⑤で、利用者が決める）。
//!
//! - [`RUN_TALLY_THIN_RUNS`] 件より少ない行と、モデルの分からない行（起動の記録がない古いセッション）は
//!   候補にしない。候補がなければ「提案なし（件数が足りない）」。
//! - 順位は採用の Beta 分布 Beta(採用 + 1, 件数 − 採用 + 1) の平均（一様な事前分布の事後平均）。同じ平均
//!   なら費用の中央値の安い方、それも同じならモデル・実行役・推論の名前の順。上の2つの平均の差が
//!   [`CLOSE`] 以内のときだけ、費用の中央値の安い方を上にする。
//! - 2番手の 90% 信用区間（5% と 95% の分位点）の上端が1番手の平均を超えるときだけ、2番手を「試す
//!   候補」として添える。分位点は二分法で求めるので、乱数は使わず、同じ入力からはいつも同じ答えになる。
//!
//! 根拠の考え方（Beta-Bernoulli の事後分布で、件数の少ない候補の不確かさを区間で見る）は Thompson
//! sampling と同じ枠組み。乱数で引く代わりに区間の上端で「まだ分からない」を判定する。

use super::run_outcomes::known_kind;
use super::*;

/// 上の2つを「近い」とみなす平均の差。
const CLOSE: f64 = 0.05;
/// 信用区間の片側の確率（90% の区間なら 5%）。
const TAIL: f64 = 0.05;
/// 提案に添える注意。
const PRIORITY_NOTE: &str = "提案は根拠つきの目安で、Track・企画の設定のモデルが優先";

/// 実績表の行と仕事の種類から提案を作る。`rows` は [`super::run_outcomes::tally`] の結果（企画で絞った
/// ものでよい）。
pub(crate) fn suggest(
    rows: &[RunTallyRow],
    kind: &str,
    project: Option<ProjectId>,
    recording: bool,
) -> ModelSuggestion {
    let mut candidates: Vec<Candidate<'_>> = rows
        .iter()
        .filter(|row| row.kind == kind && row.runs >= RUN_TALLY_THIN_RUNS)
        // 費用を測れない実行役を、安いとして勧めない（bot が選べる実行役でもない。#90）。
        .filter(|row| row.measured())
        .filter_map(|row| {
            let model = row.model.as_deref()?;
            Some(Candidate {
                row,
                model,
                mean: beta_mean(row),
            })
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.mean
            .total_cmp(&a.mean)
            .then(
                a.row
                    .median_cost_micro_usd
                    .cmp(&b.row.median_cost_micro_usd),
            )
            .then(a.model.cmp(b.model))
            .then(a.row.executor.cmp(&b.row.executor))
            .then(effort_rank(a.row).cmp(&effort_rank(b.row)))
    });
    let mut cheaper_first = false;
    if let [first, second, ..] = candidates.as_mut_slice()
        && close(first.row, second.row)
        && second.row.median_cost_micro_usd < first.row.median_cost_micro_usd
    {
        std::mem::swap(first, second);
        cheaper_first = true;
    }

    let mut answer = ModelSuggestion {
        kind: kind.into(),
        project,
        recording,
        pick: None,
        explore: None,
        note: String::new(),
    };
    let Some(first) = candidates.first() else {
        answer.note = if recording {
            format!(
                "提案なし（件数が足りない。この種類で {RUN_TALLY_THIN_RUNS} 件以上の実績があり、\
                 モデルの分かる実行役がない）"
            )
        } else {
            "提案なし（実績を記録していない）".into()
        };
        return answer;
    };
    let pick = executor(first);
    answer.note = format!("{}。{PRIORITY_NOTE}", pick.evidence);
    answer.explore = candidates
        .get(1)
        .filter(|second| quantile(second.row, 1.0 - TAIL) > first.mean)
        .map(|second| {
            let explore = executor(second);
            let why = if cheaper_first {
                "は採用の見込みが少し高いが費用も高いので"
            } else {
                "は採用が上回るかもしれないので"
            };
            answer.note = format!(
                "{}。{}{why}、試す候補。{PRIORITY_NOTE}",
                pick.evidence, explore.model
            );
            explore
        });
    answer.pick = Some(pick);
    answer
}

/// 並びを決めるための推論の強さの順（省いたものが先）。
fn effort_rank(row: &RunTallyRow) -> Option<usize> {
    row.effort
        .and_then(|effort| Effort::ALL.iter().position(|e| *e == effort))
}

/// 候補1つ。
struct Candidate<'a> {
    row: &'a RunTallyRow,
    model: &'a str,
    mean: f64,
}

/// 提案の中の実行役にする。
fn executor(candidate: &Candidate<'_>) -> SuggestedExecutor {
    let row = candidate.row;
    let permille = |p: f64| (p * 1000.0).round().clamp(0.0, 1000.0) as u32;
    SuggestedExecutor {
        executor: row.executor.clone(),
        model: candidate.model.into(),
        effort: row.effort,
        runs: row.runs,
        adopted: row.adopted,
        adoption_permille: permille(candidate.mean),
        low_permille: permille(quantile(row, TAIL)),
        high_permille: permille(quantile(row, 1.0 - TAIL)),
        median_cost_micro_usd: row.median_cost_micro_usd,
        evidence: evidence(row, candidate.model),
    }
}

/// 根拠の文：「この種類では <モデル>（<実行役>・<推論>）が <件数> 件中 <採用> 件採用」。
fn evidence(row: &RunTallyRow, model: &str) -> String {
    let executor = row.executor.as_deref().unwrap_or("実行役は不明");
    let effort = row
        .effort
        .and_then(|effort| serde_json::to_value(effort).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "推論は既定".into());
    format!(
        "この種類では {model}（{executor}・{effort}）が {} 件中 {} 件採用",
        row.runs, row.adopted
    )
}

/// Beta 分布の母数（採用 + 1、それ以外 + 1）。
fn beta_params(row: &RunTallyRow) -> (f64, f64) {
    let adopted = f64::from(row.adopted.min(row.runs));
    let others = f64::from(row.runs) - adopted;
    (adopted + 1.0, others + 1.0)
}

/// 2つの平均の差が [`CLOSE`] 以内か。浮動小数の誤差を避けて整数で比べる：
/// (a1 / n1) − (a2 / n2) ≤ 1/20 を、n1·n2·20 を掛けて比べる（a は採用 + 1、n は件数 + 2）。
fn close(first: &RunTallyRow, second: &RunTallyRow) -> bool {
    let params = |row: &RunTallyRow| {
        let adopted = i64::from(row.adopted.min(row.runs)) + 1;
        (adopted, i64::from(row.runs) + 2)
    };
    let ((a1, n1), (a2, n2)) = (params(first), params(second));
    let steps = (1.0 / CLOSE).round() as i64;
    steps * (a1 * n2 - a2 * n1) <= n1 * n2
}

/// Beta 分布の平均。
fn beta_mean(row: &RunTallyRow) -> f64 {
    let (a, b) = beta_params(row);
    a / (a + b)
}

/// Beta 分布の `p` 分位点。正則化不完全ベータ関数を二分法で逆に解く（60 回で 1e-18 より細かい）。
fn quantile(row: &RunTallyRow, p: f64) -> f64 {
    let (a, b) = beta_params(row);
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for _ in 0..60 {
        let mid = (low + high) / 2.0;
        if incomplete_beta(a, b, mid) < p {
            low = mid;
        } else {
            high = mid;
        }
    }
    (low + high) / 2.0
}

/// 正則化不完全ベータ関数 I_x(a, b)。連分数（Lentz の方法）で求める。
fn incomplete_beta(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let front =
        (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    // 連分数の収束の速い側で求める。
    if x < (a + 1.0) / (a + b + 2.0) {
        front * continued_fraction(a, b, x) / a
    } else {
        1.0 - front * continued_fraction(b, a, 1.0 - x) / b
    }
}

/// 不完全ベータ関数の連分数。
fn continued_fraction(a: f64, b: f64, x: f64) -> f64 {
    const TINY: f64 = 1e-300;
    const EPS: f64 = 1e-15;
    let (qab, qap, qam) = (a + b, a + 1.0, a - 1.0);
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < TINY {
        d = TINY;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..=300 {
        let m = f64::from(m);
        let m2 = 2.0 * m;
        let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < TINY {
            d = TINY;
        }
        c = 1.0 + aa / c;
        if c.abs() < TINY {
            c = TINY;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < TINY {
            d = TINY;
        }
        c = 1.0 + aa / c;
        if c.abs() < TINY {
            c = TINY;
        }
        d = 1.0 / d;
        let step = d * c;
        h *= step;
        if (step - 1.0).abs() < EPS {
            break;
        }
    }
    h
}

/// ln Γ(x)（Lanczos の近似、x > 0）。
fn ln_gamma(x: f64) -> f64 {
    const G: f64 = 7.0;
    const COEF: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        // 反射公式。
        let pi = std::f64::consts::PI;
        return (pi / (pi * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let mut sum = COEF[0];
    for (i, coef) in COEF.iter().enumerate().skip(1) {
        sum += coef / (x + i as f64);
    }
    let t = x + G + 0.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + sum.ln()
}

impl Service {
    /// 振り分けの提案（#247 の④）。種類は決まった5つのどれか。読むだけで、ファイルを同期で読むので
    /// 非同期の口からは `spawn_blocking` で呼ぶ。
    pub fn model_suggestion(
        &self,
        query: &ModelSuggestionQuery,
    ) -> Result<ModelSuggestion, ApiError> {
        // 空の企画は省いたのと同じ。
        let project = query.project.clone().filter(|p| !p.0.trim().is_empty());
        let kind = known_kind(&query.kind).ok_or_else(|| ApiError {
            hint: None,
            kind: ApiErrorKind::Invalid,
            message: format!(
                "kind は {} のどれか",
                super::run_outcomes::TASK_KINDS.join("・")
            ),
            approval_kind: None,
        })?;
        let table = self
            .run_outcome_tally(&RunTallyQuery {
                project: project.clone(),
                since: None,
                until: None,
            })
            .map_err(internal)?;
        Ok(suggest(&table.rows, kind, project, table.recording))
    }

    /// 決まった5つの種類すべての提案。台帳は1回だけ読む。
    pub fn model_suggestions(
        &self,
        project: Option<ProjectId>,
    ) -> Result<Vec<ModelSuggestion>, ApiError> {
        let table = self
            .run_outcome_tally(&RunTallyQuery {
                project: project.clone(),
                since: None,
                until: None,
            })
            .map_err(internal)?;
        Ok(super::run_outcomes::TASK_KINDS
            .iter()
            .map(|kind| suggest(&table.rows, kind, project.clone(), table.recording))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(model: &str, runs: u32, adopted: u32, cost: i64) -> RunTallyRow {
        RunTallyRow {
            kind: "implement".into(),
            executor: Some("claude_code".into()),
            model: Some(model.into()),
            effort: Some(Effort::High),
            runs,
            adopted,
            reverted: 0,
            abandoned: runs - adopted,
            failed: 0,
            median_cost_micro_usd: cost,
            median_active_ms: 60_000,
            thin: runs < RUN_TALLY_THIN_RUNS,
        }
    }

    fn pick(rows: &[RunTallyRow]) -> ModelSuggestion {
        suggest(rows, "implement", None, true)
    }

    #[test]
    fn the_beta_functions_match_known_values() {
        // Beta(1, 1) は一様分布。
        assert!((incomplete_beta(1.0, 1.0, 0.3) - 0.3).abs() < 1e-12);
        // Beta(2, 3) の I_0.5 = 11/16。
        assert!((incomplete_beta(2.0, 3.0, 0.5) - 11.0 / 16.0).abs() < 1e-12);
        // ln Γ(5) = ln 24。
        assert!((ln_gamma(5.0) - 24f64.ln()).abs() < 1e-12);
        // Beta(10, 4)（12 件中 9 件採用）の 5% と 95% の分位点（数値積分で確かめた値）。
        let r = row("sonnet", 12, 9, 1);
        assert!(
            (quantile(&r, 0.05) - 0.505_350).abs() < 1e-4,
            "{}",
            quantile(&r, 0.05)
        );
        assert!(
            (quantile(&r, 0.95) - 0.887_334).abs() < 1e-4,
            "{}",
            quantile(&r, 0.95)
        );
    }

    #[test]
    fn thin_rows_and_rows_without_a_model_are_not_candidates() {
        let mut unknown = row("x", 20, 20, 1);
        unknown.model = None;
        let answer = pick(&[row("opus", 4, 4, 1), unknown]);
        assert_eq!(answer.pick, None);
        assert!(answer.note.contains("件数が足りない"), "{}", answer.note);
        let quiet = suggest(&[], "implement", None, false);
        assert!(quiet.note.contains("記録していない"), "{}", quiet.note);
    }

    /// 費用を測れない Codex を、ただで済むものとして勧めない。
    #[test]
    fn an_unmeasured_executor_is_not_suggested() {
        let mut codex = row("codex-model", 20, 20, 0);
        codex.executor = Some("codex_app_server".into());
        assert_eq!(pick(&[codex.clone()]).pick, None);
        let answer = pick(&[codex, row("opus", 12, 9, 2)]);
        assert_eq!(answer.pick.unwrap().model, "opus");
        assert_eq!(answer.explore, None);
    }

    #[test]
    fn other_kinds_are_not_counted() {
        let mut research = row("opus", 10, 10, 1);
        research.kind = "research".into();
        assert_eq!(pick(&[research]).pick, None);
    }

    #[test]
    fn candidates_are_ranked_by_the_beta_mean() {
        // 9/12（平均 0.714）と 18/30（0.594）。件数の多い方ではなく平均の高い方。
        let answer = pick(&[row("opus", 30, 18, 1), row("sonnet", 12, 9, 2)]);
        let first = answer.pick.unwrap();
        assert_eq!(first.model, "sonnet");
        assert_eq!(first.adoption_permille, 714);
        assert_eq!(
            first.evidence,
            "この種類では sonnet（claude_code・high）が 12 件中 9 件採用"
        );
        assert!(answer.note.contains("Track・企画の設定のモデルが優先"));
    }

    #[test]
    fn a_cheaper_runner_up_moves_up_only_when_close() {
        // 0.75（opus, 高い）と 0.727（sonnet, 安い）：差は 0.05 以内なので安い方。
        let near = pick(&[
            row("opus", 30, 23, 3_000_000),
            row("sonnet", 20, 15, 1_000_000),
        ]);
        assert_eq!(near.pick.as_ref().unwrap().model, "sonnet");
        // 下げた方は、見込みが少し高いので試す候補に残り、理由は費用。
        assert_eq!(near.explore.as_ref().unwrap().model, "opus");
        assert!(near.note.contains("費用も高い"), "{}", near.note);
        // ちょうど 0.05 の差（4/5 = 0.8 と 6/8 = 0.75）も近いとみなす。
        assert!(close(&row("a", 3, 3, 1), &row("b", 6, 5, 1)));
        assert!(!close(&row("a", 3, 3, 1), &row("b", 7, 5, 1)));
        // 0.75 と 0.6：離れているので平均の高い方のまま。
        let far = pick(&[
            row("opus", 30, 23, 3_000_000),
            row("sonnet", 18, 11, 1_000_000),
        ]);
        assert_eq!(far.pick.unwrap().model, "opus");
    }

    #[test]
    fn a_runner_up_is_offered_to_try_only_while_it_might_be_better() {
        // 5 件中 3 件の opus は区間が広く、40 件中 28 件の sonnet（平均 0.69）を上回るかもしれない。
        let unsure = pick(&[row("sonnet", 40, 28, 1), row("opus", 5, 3, 2)]);
        assert_eq!(unsure.pick.as_ref().unwrap().model, "sonnet");
        let explore = unsure.explore.unwrap();
        assert_eq!(explore.model, "opus");
        assert!(explore.high_permille > unsure.pick.unwrap().adoption_permille);
        assert!(unsure.note.contains("試す候補"), "{}", unsure.note);
        // 100 件中 30 件の opus は区間が狭く、上回りそうにない。
        let sure = pick(&[row("sonnet", 40, 28, 1), row("opus", 100, 30, 2)]);
        assert_eq!(sure.explore, None);
        assert!(!sure.note.contains("試す候補"));
    }

    #[test]
    fn equal_means_put_the_cheaper_first_and_counts_are_clamped() {
        let answer = pick(&[row("opus", 10, 5, 3), row("sonnet", 10, 5, 1)]);
        assert_eq!(answer.pick.unwrap().model, "sonnet");
        // 採用が件数を超える壊れた行は、件数までに抑える。
        let mut broken = row("opus", 5, 5, 1);
        broken.adopted = 9;
        assert_eq!(beta_params(&broken), (6.0, 1.0));
    }

    #[test]
    fn the_same_rows_give_the_same_answer_in_any_order() {
        let rows = vec![
            row("opus", 5, 3, 2),
            row("sonnet", 40, 28, 1),
            row("haiku", 7, 2, 1),
        ];
        let mut reversed = rows.clone();
        reversed.reverse();
        let answer = pick(&rows);
        for _ in 0..3 {
            assert_eq!(pick(&rows), answer);
        }
        assert_eq!(pick(&reversed), answer);
    }
}
