//! 費用の台帳（`cost`、#229 の続き）。`GET /v2/cost-ledger` を、企画・Track・実行役ごとに
//! ターミナルへ出す。金額は API の単価に直した目安で、請求額とは違う（台帳と同じ断り）。
//!
//! 台帳の API には企画で絞る口がないので、`--project` は受け取った台帳を手元で絞る。実行役の行は
//! 企画に分かれていないため、絞ったときも全部の企画の分を出し、見出しにそう書く。

use deck_api::{
    CostLedger, CostLedgerRow, CostLedgerRowKind, CostTally, DeviceRoute, Timestamp, percent_encode,
};

use crate::http::get_json;
use crate::weekly::{section, short, usd};
use crate::{CliError, Endpoint, args};

pub const COST_USAGE: &str =
    "deck-cli cost [--days <日数>] [--project <企画のID>] [--json] [--server <URL>]
    費用の台帳を企画・Track・実行役（役割とモデル）ごとに出す。日数は既定 7、上限 90。金額は API の
    単価に直した目安で、請求額とは違う。--project は企画と Track を絞る（実行役は全部の企画の分）。
    --json は API の型をそのまま出す（--project で絞らない）。";

/// 日数の上限。
pub const COST_MAX_DAYS: u32 = 90;

/// `cost` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub days: Option<u32>,
    pub json: bool,
}

pub fn parse_cost(args: &[String], server: Option<String>) -> Result<CostCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{COST_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "cost" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (mut server, mut project, mut days, mut bad) = (server, None, None, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--days" => match value.parse::<u32>() {
                Ok(n) if (1..=COST_MAX_DAYS).contains(&n) => days = Some(n),
                _ => bad = Some(format!("日数は 1 から {COST_MAX_DAYS}: {value}")),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(CostCommand {
        server: crate::board::endpoint(server),
        project,
        days,
        json,
    })
}

/// 台帳の道のり。日数を指定したら、`now` から日数を引いた時刻を `since` に渡す（終わりは省いて今）。
pub fn cost_path(days: Option<u32>, now: Timestamp) -> String {
    let base = DeviceRoute::GetCostLedger.path();
    match days.and_then(|d| Timestamp::from_unix_secs(now.unix_secs() - i64::from(d) * 86_400)) {
        Some(since) => format!("{base}?since={}", percent_encode(&since.to_string())),
        None => base.to_string(),
    }
}

pub fn fetch_cost(cmd: &CostCommand, now: Timestamp) -> Result<CostLedger, CliError> {
    get_json(&cmd.server, &cost_path(cmd.days, now))
}

/// トークン数を「1.2M」「340k」「812」にする。
fn tokens(n: i64) -> String {
    let n = n.max(0);
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        n.to_string()
    }
}

fn tally_text(t: &CostTally) -> String {
    format!(
        "ターン {}・セッション {}・入力 {}・出力 {}・キャッシュ読み {}",
        t.turns,
        t.sessions,
        tokens(t.input_tokens),
        tokens(t.output_tokens),
        tokens(t.cache_read_tokens)
    )
}

fn row_text(row: &CostLedgerRow, tag_project: bool) -> String {
    let tag = match (&row.project, row.kind, tag_project) {
        (Some(project), CostLedgerRowKind::Track, true) => format!("［{}］", project.0),
        _ => String::new(),
    };
    format!(
        "{:>8}  {tag}{}（{}）",
        usd(row.tally.cost_micro_usd),
        row.label,
        tally_text(&row.tally)
    )
}

/// 台帳を節ごとの行にする。`project` を渡したら、企画と Track をその企画に絞る。
pub fn cost_lines(ledger: &CostLedger, project: Option<&str>, offset_secs: i32) -> Vec<String> {
    let in_project = |row: &&CostLedgerRow| match project {
        Some(p) => row.project.as_ref().is_some_and(|id| id.0 == p),
        None => true,
    };
    let projects: Vec<&CostLedgerRow> = ledger
        .by_project
        .iter()
        .filter(|row| project.is_none() || row.kind == CostLedgerRowKind::Project)
        .filter(in_project)
        .collect();
    let tracks: Vec<&CostLedgerRow> = ledger.by_track.iter().filter(in_project).collect();
    let total = match project {
        None => ledger.total,
        Some(_) => projects.first().map(|row| row.tally).unwrap_or_default(),
    };
    let mut lines = vec![
        format!(
            "費用の台帳 {} 〜 {}{}",
            short(ledger.since, offset_secs),
            short(ledger.until, offset_secs),
            project.map(|p| format!("（企画 {p}）")).unwrap_or_default()
        ),
        "金額は API の単価に直した目安で、請求額とは違う。Deck が動かしたセッションだけを数える。"
            .into(),
        format!(
            "合計 {}（{}）",
            usd(total.cost_micro_usd),
            tally_text(&total)
        ),
    ];
    if project.is_none() {
        section(
            &mut lines,
            "企画ごと",
            projects.iter().map(|r| row_text(r, false)).collect(),
        );
    }
    section(
        &mut lines,
        "Track ごと",
        tracks
            .iter()
            .map(|r| row_text(r, project.is_none()))
            .collect(),
    );
    let executor_title = match project {
        None => "実行役ごと",
        Some(_) => "実行役ごと（全部の企画の分）",
    };
    section(
        &mut lines,
        executor_title,
        ledger
            .by_executor
            .iter()
            .map(|r| row_text(r, false))
            .collect(),
    );
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{ProjectId, TrackId};

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn tally(micro: i64) -> CostTally {
        CostTally {
            cost_micro_usd: micro,
            input_tokens: 1_234_567,
            output_tokens: 340_400,
            cache_read_tokens: 812,
            turns: 3,
            sessions: 1,
        }
    }

    fn row(
        kind: CostLedgerRowKind,
        label: &str,
        project: Option<&str>,
        micro: i64,
    ) -> CostLedgerRow {
        CostLedgerRow {
            kind,
            label: label.into(),
            project: project.map(|p| ProjectId(p.into())),
            track: (kind == CostLedgerRowKind::Track).then(|| TrackId(label.into())),
            role: None,
            model: None,
            tally: tally(micro),
        }
    }

    fn ledger() -> CostLedger {
        CostLedger {
            generated_at: at(1_796_000_000),
            since: at(1_796_000_000 - 7 * 86_400),
            until: at(1_796_000_000),
            total: tally(3_000_000),
            by_project: vec![
                row(
                    CostLedgerRowKind::Project,
                    "ProjectDeck",
                    Some("deck"),
                    2_000_000,
                ),
                row(CostLedgerRowKind::Project, "研究", Some("lab"), 500_000),
                row(CostLedgerRowKind::Unbound, "紐づけなし", None, 500_000),
            ],
            by_track: vec![
                row(CostLedgerRowKind::Track, "台帳", Some("deck"), 1_500_000),
                row(CostLedgerRowKind::Track, "実験", Some("lab"), 400_000),
            ],
            by_executor: vec![row(
                CostLedgerRowKind::Executor,
                "作業 / claude-opus",
                None,
                3_000_000,
            )],
        }
    }

    #[test]
    fn options_are_read() {
        let cmd = parse_cost(
            &strings(&["cost", "--days", "30", "--project", "deck", "--json"]),
            None,
        )
        .unwrap();
        assert_eq!(cmd.days, Some(30));
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert!(cmd.json);
        assert!(parse_cost(&strings(&["cost", "--days", "0"]), None).is_err());
        assert!(parse_cost(&strings(&["cost", "--days", "91"]), None).is_err());
        assert!(parse_cost(&strings(&["cost", "--what", "x"]), None).is_err());
    }

    #[test]
    fn days_become_since() {
        assert_eq!(cost_path(None, at(0)), "/v2/cost-ledger");
        let now = at(1_796_000_000);
        let path = cost_path(Some(1), now);
        let since = at(1_796_000_000 - 86_400).to_string();
        assert_eq!(
            path,
            format!("/v2/cost-ledger?since={}", percent_encode(&since))
        );
    }

    #[test]
    fn every_section_is_shown() {
        let lines = cost_lines(&ledger(), None, 0);
        let text = lines.join("\n");
        assert!(
            text.contains(
                "合計 $3.00（ターン 3・セッション 1・入力 1.2M・出力 340k・キャッシュ読み 812）"
            ),
            "{text}"
        );
        assert!(text.contains("■ 企画ごと（3）"), "{text}");
        assert!(text.contains("紐づけなし"), "{text}");
        assert!(text.contains("［deck］台帳"), "{text}");
        assert!(text.contains("■ 実行役ごと（1）"), "{text}");
        assert!(text.contains("請求額とは違う"), "{text}");
    }

    #[test]
    fn a_project_narrows_projects_and_tracks_but_not_executors() {
        let text = cost_lines(&ledger(), Some("deck"), 0).join("\n");
        assert!(text.contains("（企画 deck）"), "{text}");
        assert!(text.contains("合計 $2.00"), "{text}");
        assert!(!text.contains("■ 企画ごと"), "{text}");
        assert!(text.contains("■ Track ごと（1）"), "{text}");
        assert!(!text.contains("実験"), "{text}");
        assert!(
            !text.contains("［deck］"),
            "企画で絞ったら印はいらない: {text}"
        );
        assert!(
            text.contains("■ 実行役ごと（全部の企画の分）（1）"),
            "{text}"
        );
        let none = cost_lines(&ledger(), Some("nothing"), 0).join("\n");
        assert!(none.contains("合計 $0"), "{none}");
        assert!(none.contains("  なし"), "{none}");
    }

    #[test]
    fn tokens_are_short() {
        assert_eq!(tokens(812), "812");
        assert_eq!(tokens(340_400), "340k");
        assert_eq!(tokens(1_234_567), "1.2M");
        assert_eq!(tokens(-5), "0");
    }
}
