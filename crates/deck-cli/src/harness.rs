//! 企画ごとのハーネス（`harness`、#296 をターミナルから読む）。`GET /v2/harnesses` の、今選べる
//! ハーネスと企画ごとの選択を出す。選ぶ（`POST /v2/project-harness`）のは画面からで、ここでは読むだけ。
//! 企画ごとの選択は `GET /v2/harnesses` の応答に入っているので、ほかの口は読まない。

use deck_api::{HarnessRef, HarnessesResponse, SettingsRoute};

use crate::board::endpoint;
use crate::http::get_json;
use crate::weekly::{section, short};
use crate::{CliError, Endpoint, args};

pub const HARNESS_USAGE: &str = "deck-cli harness [--project <企画のID>] [--json] [--server <URL>]
    今選べるハーネス（AI の構成の別リポジトリの harnesses/ にあるもの）と、企画ごとの選択を出す。
    選んでいない企画は組み込みのハーネスで動く。--project はその企画の選択だけを出す。選ぶのは画面から。
    --json は API の型を出す（--project を付けたときは、その企画の選択だけに絞る）。";

/// `harness` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub json: bool,
}

pub fn parse_harness(args: &[String], server: Option<String>) -> Result<HarnessCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{HARNESS_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "harness" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (mut server, mut project) = (server, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    Ok(HarnessCommand {
        server: endpoint(server),
        project: project.filter(|p| !p.trim().is_empty()),
        json,
    })
}

/// 選べるハーネスと企画ごとの選択。`project` があれば、選択をその企画だけに絞る。
pub fn fetch_harnesses(cmd: &HarnessCommand) -> Result<HarnessesResponse, CliError> {
    let mut response: HarnessesResponse =
        get_json(&cmd.server, SettingsRoute::GetHarnesses.path())?;
    if let Some(project) = &cmd.project {
        response
            .selected
            .retain(|selected| &selected.project.0 == project);
    }
    Ok(response)
}

fn harness_name(harness: &HarnessRef) -> String {
    format!("{}/{}", harness.repo, harness.name)
}

/// ハーネスの行。選べるもの（API の順）と、企画ごとの選択。今選べないハーネスを選んでいる企画は、
/// 作業を始めずに判断待ちにするので、そう書く。時刻はこの機械の時間帯。
pub fn harness_lines(
    response: &HarnessesResponse,
    project: Option<&str>,
    offset_secs: i32,
) -> Vec<String> {
    let mut lines = vec![
        "ハーネス（選んでいない企画は組み込みのハーネス。選んだものは次に起動するセッションから効く）"
            .to_string(),
    ];
    section(
        &mut lines,
        "選べるもの",
        response
            .choices
            .iter()
            .map(|choice| {
                let commit: String = choice.commit.chars().take(7).collect();
                let description = choice
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(|d| format!("：{d}"))
                    .unwrap_or_default();
                format!("{}（{commit}）{description}", harness_name(&choice.harness))
            })
            .collect(),
    );
    let mut rows: Vec<String> = response
        .selected
        .iter()
        .map(|selected| {
            let missing = if response
                .choices
                .iter()
                .any(|choice| choice.harness == selected.harness)
            {
                ""
            } else {
                "・今は読めないので、作業を始めずに判断待ちにする"
            };
            format!(
                "{}：{}（{} に選択{missing}）",
                selected.project.0,
                harness_name(&selected.harness),
                short(selected.updated_at, offset_secs)
            )
        })
        .collect();
    if rows.is_empty()
        && let Some(project) = project
    {
        rows.push(format!("{project}：組み込みのハーネス（選んでいない）"));
    }
    section(&mut lines, "企画ごとの選択", rows);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{HarnessChoice, ProjectHarness, ProjectId, Timestamp};

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn harness(name: &str) -> HarnessRef {
        HarnessRef {
            repo: "agents".into(),
            name: name.into(),
        }
    }

    fn response() -> HarnessesResponse {
        let at = Timestamp::from_unix_secs(3_600).unwrap();
        HarnessesResponse {
            choices: vec![
                HarnessChoice {
                    harness: harness("default"),
                    commit: "0123456789abcdef".into(),
                    description: Some("ふだんの作業".into()),
                },
                HarnessChoice {
                    harness: harness("loop"),
                    commit: "fedcba9876543210".into(),
                    description: None,
                },
            ],
            selected: vec![
                ProjectHarness {
                    project: ProjectId("deck".into()),
                    harness: harness("loop"),
                    updated_at: at,
                },
                ProjectHarness {
                    project: ProjectId("lab".into()),
                    harness: harness("gone"),
                    updated_at: at,
                },
            ],
        }
    }

    #[test]
    fn parse_reads_project_and_json() {
        let cmd =
            parse_harness(&strings(&["harness", "--project", "deck", "--json"]), None).unwrap();
        assert_eq!((cmd.project.as_deref(), cmd.json), (Some("deck"), true));
        let cmd = parse_harness(&strings(&["harness"]), None).unwrap();
        assert_eq!((cmd.project, cmd.json), (None, false));
        assert!(parse_harness(&strings(&["harness", "--kind", "x"]), None).is_err());
        assert!(parse_harness(&strings(&["harness", "set"]), None).is_err());
    }

    #[test]
    fn lines_show_choices_and_each_projects_pick() {
        assert_eq!(
            harness_lines(&response(), None, 9 * 3_600),
            [
                "ハーネス（選んでいない企画は組み込みのハーネス。選んだものは次に起動するセッションから効く）",
                "",
                "■ 選べるもの（2）",
                "  agents/default（0123456）：ふだんの作業",
                "  agents/loop（fedcba9）",
                "",
                "■ 企画ごとの選択（2）",
                "  deck：agents/loop（01/01 10:00 に選択）",
                "  lab：agents/gone（01/01 10:00 に選択・今は読めないので、作業を始めずに判断待ちにする）",
            ]
        );
    }

    #[test]
    fn a_project_without_a_pick_runs_the_built_in_harness() {
        let mut response = response();
        response.selected.retain(|s| s.project.0 == "other");
        let lines = harness_lines(&response, Some("other"), 0);
        assert_eq!(
            lines[lines.len() - 2..],
            [
                "■ 企画ごとの選択（1）",
                "  other：組み込みのハーネス（選んでいない）"
            ]
        );
        let lines = harness_lines(&response, None, 0);
        assert_eq!(lines.last().unwrap(), "  なし");
    }
}
