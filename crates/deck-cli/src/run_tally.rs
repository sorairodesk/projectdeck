//! 実績表（`run-tally`、#247 の③をターミナルから読む）。`GET /v2/run-tally` を、仕事の種類ごとの節に
//! 分け、実行役（名前・モデル・推論の強さ）ごとの行で出す。
//!
//! 割合は API と同じく出さず、件数だけを出す。件数が [`RUN_TALLY_THIN_RUNS`] より少ない行は省かずに
//! 「件数が少ない」の印を付ける（振り分けの根拠にしない行）。

use deck_api::{
    Effort, MODEL_SUGGESTION_PATH, ModelSuggestion, RUN_TALLY_PATH, RUN_TALLY_THIN_RUNS,
    RunTallyRow, RunTallyTable, SuggestedExecutor, Timestamp, percent_encode,
};

use crate::http::get_json;
use crate::weekly::{section, span, usd};
use crate::{CliError, Endpoint, args};

pub const RUN_TALLY_USAGE: &str =
    "deck-cli run-tally [--days <日数>] [--project <企画のID>] [--json] [--server <URL>]
    作業セッションの実績表を、仕事の種類ごとに実行役（名前・モデル・推論の強さ）の行で出す。
    件数と、採用・差し戻し・取りやめ・失敗の内訳、費用と所要時間の中央値。件数が 5 より少ない行には
    印を付ける（振り分けの根拠にしない）。--days は最後の決着が直近の日数のものだけ（上限 365、
    省けば全部）。--json は API の型をそのまま出す。";

/// `--days` の上限。
pub const RUN_TALLY_MAX_DAYS: u32 = 365;

/// `run-tally` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTallyCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub days: Option<u32>,
    pub json: bool,
}

pub fn parse_run_tally(
    args: &[String],
    server: Option<String>,
) -> Result<RunTallyCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{RUN_TALLY_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "run-tally" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (mut server, mut project, mut days, mut bad) = (server, None, None, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--days" => match value.parse::<u32>() {
                Ok(n) if (1..=RUN_TALLY_MAX_DAYS).contains(&n) => days = Some(n),
                _ => bad = Some(format!("日数は 1 から {RUN_TALLY_MAX_DAYS}: {value}")),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(RunTallyCommand {
        server: crate::board::endpoint(server),
        project,
        days,
        json,
    })
}

/// 実績表の道のり。企画と、日数から出した `since` を問い合わせに付ける。
pub fn run_tally_path(project: Option<&str>, days: Option<u32>, now: Timestamp) -> String {
    let mut query = Vec::new();
    if let Some(project) = project {
        query.push(format!("project={}", percent_encode(project)));
    }
    if let Some(since) =
        days.and_then(|d| Timestamp::from_unix_secs(now.unix_secs() - i64::from(d) * 86_400))
    {
        query.push(format!("since={}", percent_encode(&since.to_string())));
    }
    if query.is_empty() {
        RUN_TALLY_PATH.to_string()
    } else {
        format!("{RUN_TALLY_PATH}?{}", query.join("&"))
    }
}

pub fn fetch_run_tally(cmd: &RunTallyCommand, now: Timestamp) -> Result<RunTallyTable, CliError> {
    get_json(
        &cmd.server,
        &run_tally_path(cmd.project.as_deref(), cmd.days, now),
    )
}

/// 振り分けの提案の道のり（`track model-suggestion`、#247 の④）。
pub fn model_suggestion_path(kind: &str, project: Option<&str>) -> String {
    let mut path = format!("{MODEL_SUGGESTION_PATH}?kind={}", percent_encode(kind));
    if let Some(project) = project {
        path.push_str(&format!("&project={}", percent_encode(project)));
    }
    path
}

pub fn fetch_model_suggestion(
    cmd: &crate::ModelSuggestionCommand,
) -> Result<ModelSuggestion, CliError> {
    get_json(
        &cmd.server,
        &model_suggestion_path(&cmd.kind, cmd.project.as_deref()),
    )
}

/// 提案の実行役1つの行。名前は実績表と同じ並び（実行役・モデル・推論の強さ）で、根拠は件数と費用の
/// 中央値。割合は実績表と同じく出さない。
fn suggested_line(label: &str, executor: &SuggestedExecutor) -> String {
    let name: Vec<&str> = [
        executor.executor.as_deref(),
        Some(executor.model.as_str()),
        executor.effort.map(Effort::as_str),
    ]
    .into_iter()
    .flatten()
    .collect();
    format!(
        "{label}：{}（{} 件中 {} 件採用・費用の中央値 {}）",
        name.join("・"),
        executor.runs,
        executor.adopted,
        usd(executor.median_cost_micro_usd)
    )
}

/// 振り分けの提案の行。見出し、おすすめ、試す候補、サービスの根拠の文。
pub fn model_suggestion_lines(suggestion: &ModelSuggestion) -> Vec<String> {
    let scope = suggestion
        .project
        .as_ref()
        .map_or("全部の企画の".to_string(), |p| {
            format!("企画 {} の", p.0)
        });
    let mut lines = vec![format!(
        "振り分けの提案（種類 {}・{scope}実績から）",
        suggestion.kind
    )];
    match &suggestion.pick {
        Some(pick) => lines.push(suggested_line("おすすめ", pick)),
        None => lines.push("おすすめ：なし（理由は根拠の行）".into()),
    }
    if let Some(explore) = &suggestion.explore {
        lines.push(suggested_line("試す候補", explore));
    }
    if !suggestion.note.trim().is_empty() {
        lines.push(format!("根拠：{}", suggestion.note.trim()));
    }
    if !suggestion.recording {
        lines.push(
            "読めない台帳のファイルがあり、記録を止めている。新しい実績は数に入っていない。".into(),
        );
    }
    lines.push("目安で、Deck はこれでモデルを変えない（Track・企画の設定のモデルが先）。".into());
    lines
}

/// 実行役の名前（「implementer・sonnet・high」）。分からなければ「起動の記録なし」。
fn executor_label(row: &RunTallyRow) -> String {
    let parts: Vec<&str> = [
        row.executor.as_deref(),
        row.model.as_deref(),
        row.effort.map(Effort::as_str),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "起動の記録なし".into()
    } else {
        parts.join("・")
    }
}

fn row_text(row: &RunTallyRow) -> String {
    let outcomes: Vec<String> = [
        ("採用", row.adopted),
        ("差し戻し", row.reverted),
        ("取りやめ", row.abandoned),
        ("失敗", row.failed),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(label, n)| format!("{label} {n}"))
    .collect();
    let mut text = format!("{} 件 {}", row.runs, executor_label(row));
    if !outcomes.is_empty() {
        text.push_str(&format!("：{}", outcomes.join("・")));
    }
    text.push_str(&match row.measured() {
        true => format!(
            "（費用の中央値 {}・所要の中央値 {}）",
            usd(row.median_cost_micro_usd),
            span(row.median_active_ms / 1000)
        ),
        false => "（費用と所要は不明）".to_owned(),
    });
    if row.thin {
        text.push_str(" ※件数が少ない");
    }
    text
}

/// 実績表を、仕事の種類ごとの節の行にする。種類は件数の多い順、節の中は API の順。
pub fn run_tally_lines(
    table: &RunTallyTable,
    project: Option<&str>,
    days: Option<u32>,
) -> Vec<String> {
    let range = days.map_or("全期間".to_string(), |d| format!("直近 {d} 日"));
    let mut lines = vec![
        format!(
            "実績表（{range}{}）",
            project.map(|p| format!("・企画 {p}")).unwrap_or_default()
        ),
        format!(
            "件数は Track とセッションの組の数。{RUN_TALLY_THIN_RUNS} 件より少ない行は「件数が少ない」で、振り分けの根拠にしない。"
        ),
    ];
    if !table.recording {
        lines.push(
            "読めない台帳のファイルがあり、記録を止めている。行がなくても、実績がないとは限らない。"
                .into(),
        );
    }
    let mut kinds: Vec<(&str, u32)> = Vec::new();
    for row in &table.rows {
        match kinds.iter_mut().find(|(kind, _)| *kind == row.kind) {
            Some((_, runs)) => *runs += row.runs,
            None => kinds.push((&row.kind, row.runs)),
        }
    }
    kinds.sort_by_key(|(_, runs)| std::cmp::Reverse(*runs));
    if kinds.is_empty() {
        lines.push(String::new());
        lines.push("まだ実績がない".into());
        return lines;
    }
    for (kind, runs) in kinds {
        section(
            &mut lines,
            &format!("{kind}・計 {runs} 件"),
            table
                .rows
                .iter()
                .filter(|row| row.kind == kind)
                .map(row_text)
                .collect(),
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn row(kind: &str, executor: Option<&str>, runs: u32) -> RunTallyRow {
        RunTallyRow {
            kind: kind.into(),
            executor: executor.map(String::from),
            model: executor.map(|_| "sonnet".into()),
            effort: executor.map(|_| Effort::High),
            runs,
            adopted: runs.saturating_sub(1),
            reverted: u32::from(runs > 0),
            abandoned: 0,
            failed: 0,
            median_cost_micro_usd: 1_230_000,
            median_active_ms: 754_000,
            thin: runs < RUN_TALLY_THIN_RUNS,
        }
    }

    #[test]
    fn parse_reads_days_and_project() {
        let cmd = parse_run_tally(
            &strings(&["run-tally", "--days", "30", "--project", "deck", "--json"]),
            None,
        )
        .unwrap();
        assert_eq!(cmd.days, Some(30));
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert!(cmd.json);
        let defaults = parse_run_tally(&strings(&["run-tally"]), None).unwrap();
        assert_eq!((defaults.days, defaults.json), (None, false));
        assert!(parse_run_tally(&strings(&["run-tally", "--days", "0"]), None).is_err());
        assert!(parse_run_tally(&strings(&["run-tally", "--days", "366"]), None).is_err());
        assert!(parse_run_tally(&strings(&["run-tally", "--model", "x"]), None).is_err());
    }

    #[test]
    fn path_carries_project_and_since() {
        let now = Timestamp::from_unix_secs(10 * 86_400).unwrap();
        assert_eq!(run_tally_path(None, None, now), "/v2/run-tally");
        assert_eq!(
            run_tally_path(Some("a b"), Some(2), now),
            "/v2/run-tally?project=a%20b&since=1970-01-09T00%3A00%3A00Z"
        );
    }

    #[test]
    fn lines_group_by_kind_and_mark_thin_rows() {
        let table = RunTallyTable {
            recording: true,
            rows: vec![
                row("review", Some("reviewer"), 2),
                row("implement", Some("implementer"), 12),
                row("implement", None, 1),
                row("implement", Some("codex_app_server"), 1),
            ],
        };
        assert_eq!(
            run_tally_lines(&table, Some("deck"), Some(30)),
            [
                "実績表（直近 30 日・企画 deck）",
                "件数は Track とセッションの組の数。5 件より少ない行は「件数が少ない」で、振り分けの根拠にしない。",
                "",
                "■ implement・計 14 件（3）",
                "  12 件 implementer・sonnet・high：採用 11・差し戻し 1（費用の中央値 $1.23・所要の中央値 12分）",
                "  1 件 起動の記録なし：差し戻し 1（費用の中央値 $1.23・所要の中央値 12分） ※件数が少ない",
                "  1 件 codex_app_server・sonnet・high：差し戻し 1（費用と所要は不明） ※件数が少ない",
                "",
                "■ review・計 2 件（1）",
                "  2 件 reviewer・sonnet・high：採用 1・差し戻し 1（費用の中央値 $1.23・所要の中央値 12分） ※件数が少ない",
            ]
        );
    }

    #[test]
    fn empty_and_stopped_tables_say_so() {
        let stopped = RunTallyTable {
            recording: false,
            rows: Vec::new(),
        };
        let lines = run_tally_lines(&stopped, None, None);
        assert_eq!(lines[0], "実績表（全期間）");
        assert!(lines[2].contains("記録を止めている"));
        assert_eq!(lines.last().unwrap(), "まだ実績がない");
    }

    fn suggested(model: &str, runs: u32, adopted: u32) -> SuggestedExecutor {
        SuggestedExecutor {
            executor: Some("implementer".into()),
            model: model.into(),
            effort: Some(Effort::High),
            runs,
            adopted,
            adoption_permille: 700,
            low_permille: 500,
            high_permille: 850,
            median_cost_micro_usd: 420_000,
            evidence: String::new(),
        }
    }

    #[test]
    fn model_suggestion_path_carries_kind_and_project() {
        assert_eq!(
            model_suggestion_path("implement", None),
            "/v2/model-suggestion?kind=implement"
        );
        assert_eq!(
            model_suggestion_path("docs", Some("a b")),
            "/v2/model-suggestion?kind=docs&project=a%20b"
        );
    }

    #[test]
    fn model_suggestion_lines_give_pick_explore_and_basis() {
        let suggestion = ModelSuggestion {
            kind: "implement".into(),
            project: Some(deck_api::ProjectId("deck".into())),
            recording: true,
            pick: Some(suggested("sonnet", 12, 9)),
            explore: Some(SuggestedExecutor {
                executor: None,
                effort: None,
                ..suggested("opus", 6, 5)
            }),
            note: "sonnet が 12 件中 9 件採用".into(),
        };
        assert_eq!(
            model_suggestion_lines(&suggestion),
            [
                "振り分けの提案（種類 implement・企画 deck の実績から）",
                "おすすめ：implementer・sonnet・high（12 件中 9 件採用・費用の中央値 $0.42）",
                "試す候補：opus（6 件中 5 件採用・費用の中央値 $0.42）",
                "根拠：sonnet が 12 件中 9 件採用",
                "目安で、Deck はこれでモデルを変えない（Track・企画の設定のモデルが先）。",
            ]
        );
        let none = ModelSuggestion {
            project: None,
            recording: false,
            pick: None,
            explore: None,
            note: "5 件以上の実行役がない".into(),
            ..suggestion
        };
        assert_eq!(
            model_suggestion_lines(&none)[..4],
            [
                "振り分けの提案（種類 implement・全部の企画の実績から）",
                "おすすめ：なし（理由は根拠の行）",
                "根拠：5 件以上の実行役がない",
                "読めない台帳のファイルがあり、記録を止めている。新しい実績は数に入っていない。",
            ]
        );
    }
}
