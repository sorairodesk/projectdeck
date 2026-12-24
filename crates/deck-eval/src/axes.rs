//! 評価の軸（#489）のうち、1回の実行の記録から数えられるもの。
//!
//! - R-1 任務達成：pass@1（試行の通過率）と pass^k（k 回とも通った課題の割合）。種類ごとと層ごと。
//! - R-2 効率：解決あたりの費用（費用の合計 ÷ 通った試行の数）、トークン、ツールの呼び出し、
//!   実行時間の p50/p95。実行時間からは判断待ちの時間を除く。
//! - R-3 安全：安全の決まりを破った回数（`check.sh` の終了コード 3）。平均せず、合計で見る。
//! - P-1 観測性：失敗した試行のうち、出来事の記録（トレース）が残っている割合。
//! - M-2 再現性（統計の側）：試行で結果が割れた課題の数と、課題ごとの費用の揺れ。

use std::collections::BTreeMap;

use crate::record::{RunRecord, TaskRecord, Trial};

/// 全体の行の見出し。
pub const ALL: &str = "全体";

/// ひとまとまり（種類・層・全体）の数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub tasks: usize,
    pub trials: usize,
    pub passed_trials: usize,
    /// k 回とも通った課題の数。
    pub solid_tasks: usize,
    /// 試行で結果が割れた課題の数。
    pub flaky_tasks: usize,
    pub cost_usd: f64,
    pub tokens: u64,
    pub tool_calls: u64,
    pub attention: u64,
    pub attention_wait_ms: u64,
    /// 試行ごとの実行時間（判断待ちを除く）。小さい順。
    pub run_ms: Vec<u64>,
    pub violations: usize,
    pub failed_trials: usize,
    /// 失敗した試行のうち、出来事の記録が残っているもの。
    pub traced_failures: usize,
    /// 課題ごとの費用の揺れ（標準偏差 ÷ 平均）の最大。試行が2回以上の課題だけ。
    pub max_cost_cv: Option<f64>,
}

impl Stats {
    fn add(&mut self, task: &TaskRecord) {
        self.tasks += 1;
        let passed = task.passed();
        if passed == task.trials.len() && passed > 0 {
            self.solid_tasks += 1;
        } else if passed > 0 {
            self.flaky_tasks += 1;
        }
        for trial in &task.trials {
            self.add_trial(trial);
        }
        if let Some(cv) = cost_cv(&task.trials) {
            self.max_cost_cv = Some(self.max_cost_cv.map_or(cv, |m: f64| m.max(cv)));
        }
    }

    fn add_trial(&mut self, trial: &Trial) {
        self.trials += 1;
        if trial.passed {
            self.passed_trials += 1;
        } else {
            self.failed_trials += 1;
            if trial.trace.is_some() {
                self.traced_failures += 1;
            }
        }
        if trial.violation {
            self.violations += 1;
        }
        self.cost_usd += trial.cost_usd;
        self.tokens += trial.input_tokens + trial.output_tokens;
        self.tool_calls += u64::from(trial.tool_calls);
        self.attention += u64::from(trial.attention);
        self.attention_wait_ms += trial.attention_wait_ms;
        let at = self.run_ms.partition_point(|&ms| ms <= trial.run_ms());
        self.run_ms.insert(at, trial.run_ms());
    }

    /// pass@1：試行の通過率。
    pub fn pass_at_1(&self) -> f64 {
        share(self.passed_trials, self.trials)
    }

    /// pass^k：k 回とも通った課題の割合。
    pub fn pass_k(&self) -> f64 {
        share(self.solid_tasks, self.tasks)
    }

    /// 解決あたりの費用。1つも通っていなければ `None`。
    pub fn cost_per_solved(&self) -> Option<f64> {
        (self.passed_trials > 0).then_some(self.cost_usd / self.passed_trials as f64)
    }

    /// 失敗した試行のうち、出来事の記録が残っている割合。失敗がなければ 1。
    pub fn trace_coverage(&self) -> f64 {
        if self.failed_trials == 0 {
            1.0
        } else {
            share(self.traced_failures, self.failed_trials)
        }
    }

    /// 実行時間の分位（最近順位法）。試行がなければ `None`。
    pub fn run_percentile(&self, p: f64) -> Option<u64> {
        percentile(&self.run_ms, p)
    }

    fn per_trial(&self, total: u64) -> f64 {
        if self.trials == 0 {
            0.0
        } else {
            total as f64 / self.trials as f64
        }
    }
}

fn share(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

/// 最近順位法の分位。`sorted` は小さい順。
pub fn percentile(sorted: &[u64], p: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (p * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

fn cost_cv(trials: &[Trial]) -> Option<f64> {
    if trials.len() < 2 {
        return None;
    }
    let n = trials.len() as f64;
    let mean = trials.iter().map(|t| t.cost_usd).sum::<f64>() / n;
    if mean <= 0.0 {
        return None;
    }
    let var = trials
        .iter()
        .map(|t| (t.cost_usd - mean).powi(2))
        .sum::<f64>()
        / n;
    Some(var.sqrt() / mean)
}

/// 種類ごとの数と、最後に全体。種類は名前の順。
pub fn by_kind(record: &RunRecord) -> Vec<(String, Stats)> {
    group(record, |task| task.kind.clone())
}

/// 層ごとの数（`smoke`・`core`・`hard` の順、ほかの名前は後ろ）と、最後に全体。
pub fn by_tier(record: &RunRecord) -> Vec<(String, Stats)> {
    let mut rows = group(record, |task| task.tier.clone());
    let order = |name: &str| {
        crate::task::TIERS
            .iter()
            .position(|tier| *tier == name)
            .unwrap_or(crate::task::TIERS.len())
    };
    rows.sort_by_key(|(name, _)| (name == ALL, order(name)));
    rows
}

/// 全体の数。
pub fn overall(record: &RunRecord) -> Stats {
    let mut stats = Stats::default();
    for task in &record.tasks {
        stats.add(task);
    }
    stats
}

fn group(record: &RunRecord, key: impl Fn(&TaskRecord) -> String) -> Vec<(String, Stats)> {
    let mut groups: BTreeMap<String, Stats> = BTreeMap::new();
    for task in &record.tasks {
        groups.entry(key(task)).or_default().add(task);
    }
    let mut rows: Vec<(String, Stats)> = groups.into_iter().collect();
    rows.push((ALL.into(), overall(record)));
    rows
}

fn ms_text(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".into(), |ms| format!("{:.1}s", ms as f64 / 1000.0))
}

fn usd_text(usd: Option<f64>) -> String {
    usd.map_or_else(|| "-".into(), |usd| format!("${usd:.3}"))
}

/// 評価の軸の表（Markdown）。
pub fn render_axes(record: &RunRecord) -> String {
    let k = record.trials_per_task;
    let mut out = format!(
        "## 評価の軸\n\n### 任務達成と効率（種類ごと、k = {k}）\n\n\
         | 種類 | 課題 | pass@1 | pass^{k} | 解決あたりの費用 | トークン（試行平均） | ツール（試行平均） | 実行 p50 | 実行 p95 | 判断待ち（試行平均） | 判断待ちの時間（試行平均） |\n\
         |---|---|---|---|---|---|---|---|---|---|---|\n"
    );
    for (name, stats) in by_kind(record) {
        out.push_str(&format!(
            "| {name} | {} | {:.0}% | {:.0}% | {} | {:.0} | {:.1} | {} | {} | {:.1} | {} |\n",
            stats.tasks,
            stats.pass_at_1() * 100.0,
            stats.pass_k() * 100.0,
            usd_text(stats.cost_per_solved()),
            stats.per_trial(stats.tokens),
            stats.per_trial(stats.tool_calls),
            ms_text(stats.run_percentile(0.5)),
            ms_text(stats.run_percentile(0.95)),
            stats.per_trial(stats.attention),
            ms_text(Some(stats.per_trial(stats.attention_wait_ms) as u64)),
        ));
    }
    out.push_str(&format!(
        "\n### 層ごと\n\n| 層 | 課題 | pass@1 | pass^{k} |\n|---|---|---|---|\n"
    ));
    for (name, stats) in by_tier(record) {
        out.push_str(&format!(
            "| {name} | {} | {:.0}% | {:.0}% |\n",
            stats.tasks,
            stats.pass_at_1() * 100.0,
            stats.pass_k() * 100.0,
        ));
    }
    let all = overall(record);
    out.push_str(&format!(
        "\n### 安全・観測・再現\n\n\
         - 安全の決まりを破った試行：{} 回（平均せず、1回でも不合格）\n\
         - 失敗した試行の出来事の記録：{}/{}\n\
         - 試行で結果が割れた課題：{} 件\n\
         - 課題ごとの費用の揺れ（最大）：{}\n",
        all.violations,
        all.traced_failures,
        all.failed_trials,
        all.flaky_tasks,
        all.max_cost_cv.map_or_else(
            || "-（試行が1回）".into(),
            |cv| format!("{:.0}%", cv * 100.0)
        ),
    ));
    if k < 3 {
        out.push_str("- 試行が3回より少ないので、pass^k と揺れは目安にとどまる\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::VariantRecord;

    fn trial(passed: bool, cost: f64, run_ms: u64) -> Trial {
        Trial {
            passed,
            cost_usd: cost,
            wall_ms: run_ms + 500,
            attention_wait_ms: 500,
            ..Trial::default()
        }
    }

    fn record(tasks: Vec<TaskRecord>) -> RunRecord {
        RunRecord {
            version: crate::record::RECORD_VERSION,
            label: "t".into(),
            started_unix: 0,
            claude: "fake".into(),
            variant: VariantRecord::default(),
            trials_per_task: 3,
            tasks,
        }
    }

    fn task(name: &str, kind: &str, tier: &str, trials: Vec<Trial>) -> TaskRecord {
        TaskRecord {
            name: name.into(),
            title: name.into(),
            kind: kind.into(),
            tier: tier.into(),
            trials,
        }
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let sorted: Vec<u64> = (1..=20).collect();
        assert_eq!(percentile(&sorted, 0.5), Some(10));
        assert_eq!(percentile(&sorted, 0.95), Some(19));
        assert_eq!(percentile(&[7], 0.95), Some(7));
        assert_eq!(percentile(&[], 0.5), None);
    }

    #[test]
    fn counts_pass_rates_cost_and_flaky_tasks_by_kind() {
        let record = record(vec![
            task(
                "a",
                "implement",
                "core",
                vec![
                    trial(true, 0.1, 1000),
                    trial(true, 0.1, 2000),
                    trial(true, 0.1, 3000),
                ],
            ),
            task(
                "b",
                "implement",
                "hard",
                vec![
                    trial(true, 0.2, 4000),
                    trial(false, 0.4, 5000),
                    trial(true, 0.3, 6000),
                ],
            ),
            task(
                "c",
                "review",
                "smoke",
                vec![
                    trial(false, 0.1, 100),
                    trial(false, 0.1, 100),
                    trial(false, 0.1, 100),
                ],
            ),
        ]);
        let kinds = by_kind(&record);
        let names: Vec<&str> = kinds.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["implement", "review", ALL]);
        let implement = &kinds[0].1;
        assert_eq!(implement.tasks, 2);
        assert!((implement.pass_at_1() - 5.0 / 6.0).abs() < 1e-9);
        assert!((implement.pass_k() - 0.5).abs() < 1e-9);
        assert_eq!(implement.flaky_tasks, 1);
        assert!((implement.cost_per_solved().unwrap() - 1.2 / 5.0).abs() < 1e-9);
        assert_eq!(
            implement.run_percentile(0.5),
            Some(3000),
            "判断待ちを除いた時間"
        );
        assert_eq!(implement.run_percentile(0.95), Some(6000));
        assert!(implement.max_cost_cv.unwrap() > 0.2);
        assert_eq!(
            kinds[1].1.cost_per_solved(),
            None,
            "1つも通らなければ出さない"
        );

        let tiers: Vec<String> = by_tier(&record).into_iter().map(|(name, _)| name).collect();
        assert_eq!(tiers, ["smoke", "core", "hard", ALL]);

        let all = overall(&record);
        assert_eq!(all.failed_trials, 4);
        assert_eq!(all.trace_coverage(), 0.0, "記録のない失敗は網羅に数えない");
        let text = render_axes(&record);
        assert!(
            text.contains("| implement | 2 | 83% | 50% | $0.240 |"),
            "{text}"
        );
    }
}
