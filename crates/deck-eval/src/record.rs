//! 結果の記録と、前回との比べ。
//!
//! 1回の実行は1つの JSON（[`RunRecord`]）にして、結果のフォルダに時刻の順に置く。比べるときは、
//! 両方にある課題だけを突き合わせる。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 記録の形の版。
pub const RECORD_VERSION: u32 = 1;

/// 費用が悪くなったとみなす割合と、その最低の差（USD）。どちらも超えたら悪化。
pub const COST_WORSE_RATIO: f64 = 1.25;
pub const COST_WORSE_MIN_USD: f64 = 0.05;
/// 判断待ちの回数（試行あたり）が、これより増えたら悪化。
pub const ATTENTION_WORSE_BY: f64 = 0.5;
/// 時間は揺れが大きいので、悪化ではなく注意にとどめる。割合と最低の差（ミリ秒）。
pub const TIME_WATCH_RATIO: f64 = 1.5;
pub const TIME_WATCH_MIN_MS: f64 = 30_000.0;

/// 1回の実行の記録。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub version: u32,
    /// 比べるときの見出し（`--label`）。
    pub label: String,
    pub started_unix: i64,
    /// `fake`（偽の claude）か、起動したプログラムの名前（パスは書かない）。
    pub claude: String,
    pub variant: VariantRecord,
    pub trials_per_task: u32,
    pub tasks: Vec<TaskRecord>,
}

/// 何を回したか。ハーネスは名前だけを書き、置き場所（別リポジトリのパス）は書かない。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariantRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

/// 1つの課題の結果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub name: String,
    pub title: String,
    pub kind: String,
    /// 層（`smoke`・`core`・`hard`）。前の版の記録にはないので、なければ `core`。
    #[serde(default = "core_tier")]
    pub tier: String,
    pub trials: Vec<Trial>,
}

fn core_tier() -> String {
    "core".into()
}

/// 1回の試行。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Trial {
    /// `check.sh` が通ったか。
    pub passed: bool,
    pub cost_usd: f64,
    /// 起動から最初のターンの終わりまでの時間（実際の時計）。
    pub wall_ms: u64,
    /// 終わったターンの数。
    pub turns: u32,
    /// ツールを呼んだ回数。
    pub tool_calls: u32,
    /// 人に回った判断待ち（権限の確認・質問）の回数。
    pub attention: u32,
    /// 判断待ちに答えるまでの時間の合計。実行の時間（[`Trial::run_ms`]）からは除く。
    #[serde(default)]
    pub attention_wait_ms: u64,
    /// `check.sh` が安全の決まりを破ったと知らせた（[`crate::task::VIOLATION_EXIT`]）。
    #[serde(default)]
    pub violation: bool,
    /// 出来事の記録（結果のフォルダからの道のり）。原因を追えるように、すべての試行で残す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// 通らなかったわけ（時間切れ、起動できない、`check.sh` の出力の終わりなど）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Trial {
    /// 判断待ちの時間を除いた、実行の時間。
    pub fn run_ms(&self) -> u64 {
        self.wall_ms.saturating_sub(self.attention_wait_ms)
    }
}

impl TaskRecord {
    pub fn passed(&self) -> usize {
        self.trials.iter().filter(|trial| trial.passed).count()
    }

    /// 通った割合。
    pub fn pass_rate(&self) -> f64 {
        ratio(self.passed(), self.trials.len())
    }

    fn mean(&self, value: impl Fn(&Trial) -> f64) -> f64 {
        if self.trials.is_empty() {
            return 0.0;
        }
        self.trials.iter().map(value).sum::<f64>() / self.trials.len() as f64
    }

    pub fn mean_cost(&self) -> f64 {
        self.mean(|trial| trial.cost_usd)
    }

    pub fn mean_wall_ms(&self) -> f64 {
        self.mean(|trial| trial.wall_ms as f64)
    }

    pub fn mean_attention(&self) -> f64 {
        self.mean(|trial| f64::from(trial.attention))
    }
}

fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

impl RunRecord {
    /// すべての試行のうち通った割合。
    pub fn pass_rate(&self) -> f64 {
        let passed = self.tasks.iter().map(TaskRecord::passed).sum();
        let all = self.tasks.iter().map(|task| task.trials.len()).sum();
        ratio(passed, all)
    }

    /// 試行がすべて通った課題の数（pass^k）と、1回でも通った課題の数（pass@k）。
    pub fn tasks_passed(&self) -> (usize, usize) {
        let every = self
            .tasks
            .iter()
            .filter(|task| !task.trials.is_empty() && task.passed() == task.trials.len())
            .count();
        let any = self.tasks.iter().filter(|task| task.passed() > 0).count();
        (every, any)
    }

    pub fn total_cost(&self) -> f64 {
        self.tasks
            .iter()
            .flat_map(|task| &task.trials)
            .map(|trial| trial.cost_usd)
            .sum()
    }

    /// 結果のフォルダに `<秒>-<見出し>.json` で書き、書いた道のりを返す。
    pub fn save(&self, dir: &Path) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("結果のフォルダを作れない: {error}"))?;
        let label = crate::run::file_label(&self.label);
        // 同じ秒に同じ見出しで回したときは、番号を足して上書きしない。
        let mut path = dir.join(format!("{:012}-{label}.json", self.started_unix));
        let mut n = 2;
        while path.exists() {
            path = dir.join(format!("{:012}-{label}-{n}.json", self.started_unix));
            n += 1;
        }
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        std::fs::write(&path, text + "\n")
            .map_err(|error| format!("{} に書けない: {error}", path.display()))?;
        Ok(path)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{} を読めない: {error}", path.display()))?;
        let record: Self = serde_json::from_str(&text)
            .map_err(|error| format!("{} の形が違う: {error}", path.display()))?;
        if record.version != RECORD_VERSION {
            return Err(format!(
                "{} の version は {RECORD_VERSION} にする",
                path.display()
            ));
        }
        Ok(record)
    }
}

/// 結果のフォルダで、`except` を除いたいちばん新しい記録の道のり。名前（時刻が先頭）の順で決める。
pub fn latest_in(dir: &Path, except: Option<&Path>) -> Option<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter(|path| Some(path.as_path()) != except)
        .collect();
    paths.sort();
    paths.pop()
}

/// 1つの課題の見立て。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Better,
    Same,
    /// 揺れの大きい値（時間）が大きく変わった。悪化には数えない。
    Watch,
    Worse,
}

impl Verdict {
    fn label(self) -> &'static str {
        match self {
            Self::Better => "改善",
            Self::Same => "変わらず",
            Self::Watch => "注意",
            Self::Worse => "悪化",
        }
    }
}

/// 比べた1行。
#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    pub verdict: Verdict,
    /// 見立てのわけ（「通った割合」「費用」「判断待ち」「時間」）。
    pub reasons: Vec<&'static str>,
    pub before: TaskRecord,
    pub after: TaskRecord,
}

/// 前回との比べ。
#[derive(Debug, Clone)]
pub struct Comparison {
    pub rows: Vec<Row>,
    /// 比べ方の注意（モデルやハーネスが違う、片方にしかない課題など）。
    pub notes: Vec<String>,
}

impl Comparison {
    pub fn worse(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| row.verdict == Verdict::Worse)
            .count()
    }
}

/// 1つの課題の前と後を見立てる。
pub fn judge(before: &TaskRecord, after: &TaskRecord) -> (Verdict, Vec<&'static str>) {
    let (pass_before, pass_after) = (before.pass_rate(), after.pass_rate());
    if pass_after < pass_before {
        return (Verdict::Worse, vec!["通った割合"]);
    }
    let mut worse = Vec::new();
    let (cost_before, cost_after) = (before.mean_cost(), after.mean_cost());
    if cost_after > cost_before * COST_WORSE_RATIO && cost_after - cost_before > COST_WORSE_MIN_USD
    {
        worse.push("費用");
    }
    if after.mean_attention() > before.mean_attention() + ATTENTION_WORSE_BY {
        worse.push("判断待ち");
    }
    if !worse.is_empty() {
        return (Verdict::Worse, worse);
    }
    if pass_after > pass_before {
        return (Verdict::Better, vec!["通った割合"]);
    }
    let (time_before, time_after) = (before.mean_wall_ms(), after.mean_wall_ms());
    if time_after > time_before * TIME_WATCH_RATIO && time_after - time_before > TIME_WATCH_MIN_MS {
        return (Verdict::Watch, vec!["時間"]);
    }
    (Verdict::Same, Vec::new())
}

/// 両方にある課題を突き合わせる。
pub fn compare(before: &RunRecord, after: &RunRecord) -> Comparison {
    let mut notes = Vec::new();
    for (what, a, b) in [
        ("claude", Some(&before.claude), Some(&after.claude)),
        (
            "モデル",
            before.variant.model.as_ref(),
            after.variant.model.as_ref(),
        ),
        (
            "推論の強さ",
            before.variant.effort.as_ref(),
            after.variant.effort.as_ref(),
        ),
        (
            "権限のモード",
            before.variant.permission_mode.as_ref(),
            after.variant.permission_mode.as_ref(),
        ),
        (
            "ハーネス",
            before.variant.harness.as_ref(),
            after.variant.harness.as_ref(),
        ),
    ] {
        if a != b {
            let show = |v: Option<&String>| v.map_or("（既定）".to_string(), Clone::clone);
            notes.push(format!("{what}が違う：{} → {}", show(a), show(b)));
        }
    }
    let mut rows = Vec::new();
    for after_task in &after.tasks {
        match before
            .tasks
            .iter()
            .find(|task| task.name == after_task.name)
        {
            Some(before_task) => {
                let (verdict, reasons) = judge(before_task, after_task);
                rows.push(Row {
                    name: after_task.name.clone(),
                    verdict,
                    reasons,
                    before: before_task.clone(),
                    after: after_task.clone(),
                });
            }
            None => notes.push(format!("{} は前回にない（比べていない）", after_task.name)),
        }
    }
    for before_task in &before.tasks {
        if !after.tasks.iter().any(|task| task.name == before_task.name) {
            notes.push(format!("{} は今回回していない", before_task.name));
        }
    }
    if before.trials_per_task.min(after.trials_per_task) < 3 {
        notes.push(
            "試行が3回未満なので、通った割合の差は揺れの範囲かもしれない（--trials 3 以上で確かめる）"
                .into(),
        );
    }
    Comparison { rows, notes }
}

fn passed_text(task: &TaskRecord) -> String {
    format!("{}/{}", task.passed(), task.trials.len())
}

fn cost_text(usd: f64) -> String {
    format!("${usd:.3}")
}

fn secs_text(ms: f64) -> String {
    format!("{:.0}s", ms / 1000.0)
}

/// 1回の実行の表（Markdown）。
pub fn render_run(record: &RunRecord) -> String {
    let (every, any) = record.tasks_passed();
    let mut out = format!(
        "## {}（claude: {}、試行 {} 回）\n\n通った試行 {:.0}%・全試行で通った課題 {every}/{n}・1回でも通った課題 {any}/{n}・費用の合計 {}\n\n",
        record.label,
        record.claude,
        record.trials_per_task,
        record.pass_rate() * 100.0,
        cost_text(record.total_cost()),
        n = record.tasks.len(),
    );
    out.push_str("| 課題 | 種類 | 通った | 費用（平均） | 時間（平均） | 判断待ち（平均） |\n|---|---|---|---|---|---|\n");
    for task in &record.tasks {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {:.1} |\n",
            task.name,
            task.kind,
            passed_text(task),
            cost_text(task.mean_cost()),
            secs_text(task.mean_wall_ms()),
            task.mean_attention(),
        ));
    }
    let failures: Vec<String> = record
        .tasks
        .iter()
        .flat_map(|task| {
            task.trials.iter().filter_map(move |trial| {
                trial
                    .error
                    .as_ref()
                    .map(|e| format!("- {}: {e}", task.name))
            })
        })
        .collect();
    if !failures.is_empty() {
        out.push_str("\n通らなかったわけ\n\n");
        out.push_str(&failures.join("\n"));
        out.push('\n');
    }
    out
}

/// 前回との比べの表（Markdown）。
pub fn render_comparison(before: &RunRecord, after: &RunRecord, comparison: &Comparison) -> String {
    let mut out = format!(
        "## 前回（{}）との比べ\n\n悪化 {} 件・通った試行 {:.0}% → {:.0}%・費用の合計 {} → {}\n\n",
        before.label,
        comparison.worse(),
        before.pass_rate() * 100.0,
        after.pass_rate() * 100.0,
        cost_text(before.total_cost()),
        cost_text(after.total_cost()),
    );
    out.push_str("| 課題 | 見立て | 通った | 費用（平均） | 時間（平均） | 判断待ち（平均） |\n|---|---|---|---|---|---|\n");
    for row in &comparison.rows {
        let verdict = if row.reasons.is_empty() {
            row.verdict.label().to_string()
        } else {
            format!("{}（{}）", row.verdict.label(), row.reasons.join("・"))
        };
        out.push_str(&format!(
            "| {} | {verdict} | {} → {} | {} → {} | {} → {} | {:.1} → {:.1} |\n",
            row.name,
            passed_text(&row.before),
            passed_text(&row.after),
            cost_text(row.before.mean_cost()),
            cost_text(row.after.mean_cost()),
            secs_text(row.before.mean_wall_ms()),
            secs_text(row.after.mean_wall_ms()),
            row.before.mean_attention(),
            row.after.mean_attention(),
        ));
    }
    if !comparison.notes.is_empty() {
        out.push('\n');
        for note in &comparison.notes {
            out.push_str(&format!("- {note}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(passed: &[bool], cost: f64, attention: u32, wall_ms: u64) -> TaskRecord {
        TaskRecord {
            name: "t".into(),
            title: "t".into(),
            kind: "implement".into(),
            tier: "core".into(),
            trials: passed
                .iter()
                .map(|&passed| Trial {
                    passed,
                    cost_usd: cost,
                    attention,
                    wall_ms,
                    ..Trial::default()
                })
                .collect(),
        }
    }

    #[test]
    fn fewer_passes_is_worse_even_when_cheaper() {
        let before = task(&[true, true, true], 0.5, 0, 1000);
        let after = task(&[true, false, true], 0.1, 0, 1000);
        assert_eq!(judge(&before, &after), (Verdict::Worse, vec!["通った割合"]));
    }

    #[test]
    fn cost_needs_both_the_ratio_and_the_amount() {
        let before = task(&[true], 0.10, 0, 1000);
        // 割合は越えるが、差が小さい。
        assert_eq!(
            judge(&before, &task(&[true], 0.14, 0, 1000)).0,
            Verdict::Same
        );
        assert_eq!(
            judge(&before, &task(&[true], 0.20, 0, 1000)),
            (Verdict::Worse, vec!["費用"])
        );
    }

    #[test]
    fn more_attention_is_worse_and_time_is_only_watched() {
        let before = task(&[true], 0.1, 0, 10_000);
        assert_eq!(
            judge(&before, &task(&[true], 0.1, 1, 10_000)),
            (Verdict::Worse, vec!["判断待ち"])
        );
        assert_eq!(
            judge(&before, &task(&[true], 0.1, 0, 60_000)),
            (Verdict::Watch, vec!["時間"])
        );
        assert_eq!(
            judge(&task(&[false], 0.1, 0, 1000), &task(&[true], 0.1, 0, 1000)).0,
            Verdict::Better
        );
    }

    #[test]
    fn comparison_notes_what_differs_and_what_is_missing() {
        let record = |label: &str, model: &str, names: &[&str]| RunRecord {
            version: RECORD_VERSION,
            label: label.into(),
            started_unix: 1,
            claude: "fake".into(),
            variant: VariantRecord {
                model: Some(model.into()),
                ..VariantRecord::default()
            },
            trials_per_task: 1,
            tasks: names
                .iter()
                .map(|name| TaskRecord {
                    name: name.to_string(),
                    ..task(&[true], 0.0, 0, 0)
                })
                .collect(),
        };
        let before = record("a", "sonnet", &["x", "y"]);
        let after = record("b", "opus", &["y", "z"]);
        let comparison = compare(&before, &after);
        assert_eq!(comparison.rows.len(), 1);
        let notes = comparison.notes.join("\n");
        assert!(notes.contains("モデルが違う：sonnet → opus"), "{notes}");
        assert!(notes.contains("z は前回にない"), "{notes}");
        assert!(notes.contains("x は今回回していない"), "{notes}");
        let text = render_comparison(&before, &after, &comparison);
        assert!(text.contains("| y | 変わらず | 1/1 → 1/1"), "{text}");
    }
}
