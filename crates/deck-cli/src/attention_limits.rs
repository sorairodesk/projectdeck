//! 判断待ちの上限と1日の目安（`attention limits`・`attention limits set`、#272 をターミナルから）。
//! 見るのは `GET /v2/attention-limits`、決める・消すのは `POST /v2/attention-limits`。上限に届いた企画は、
//! 新しい作業の始まり（Todo の Track の知らせと、前の Track を待つ Track の自動の開始）を止める。

use deck_api::{
    AttentionLimits, IdempotencyKey, ProjectId, SetAttentionLimitRequest, SettingsRoute,
};

use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::weekly::{section, short};
use crate::{AttentionCommand, CliError, Endpoint, args};

/// `attention limits` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionLimitsCommand {
    pub server: Endpoint,
    pub json: bool,
}

/// `attention limits set` の内容。`hold_limit` と `daily_target` を両方省いたもの（`--clear`）は、
/// 設定を消して既定に戻す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAttentionLimitCommand {
    pub server: Endpoint,
    pub project: String,
    pub hold_limit: Option<u32>,
    pub daily_target: Option<u32>,
    pub key: String,
    pub json: bool,
}

/// `attention limits` から後ろ（`rest` は `limits` のあとの引数、`--json` は抜いたもの）を読む。
pub(crate) fn parse_limits(
    rest: &[String],
    json: bool,
    server: Option<String>,
    now_key: impl FnOnce() -> String,
    usage: &impl Fn(&str) -> CliError,
) -> Result<AttentionCommand, CliError> {
    let mut server = server;
    let Some(set_args) = rest
        .split_first()
        .filter(|(first, _)| *first == "set")
        .map(|(_, set_args)| set_args)
    else {
        args::split(rest, false, usage, |name, value| {
            if name != "--server" {
                return false;
            }
            server = Some(value);
            true
        })?;
        return Ok(AttentionCommand::Limits(AttentionLimitsCommand {
            server: endpoint(server),
            json,
        }));
    };
    let (set_args, clear) = args::take_flag(set_args, "--clear");
    let (mut project, mut hold_limit, mut daily_target, mut key, mut bad) =
        (None, None, None, None, None);
    args::split(&set_args, false, usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--limit" => match count(&value) {
                Some(n) => hold_limit = Some(n),
                None => bad = Some(format!("--limit は 1 以上の数: {value}")),
            },
            "--daily" => match count(&value) {
                Some(n) => daily_target = Some(n),
                None => bad = Some(format!("--daily は 1 以上の数: {value}")),
            },
            "--key" => key = Some(value),
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    let project = project
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| usage("--project がない"))?;
    let sets = hold_limit.is_some() || daily_target.is_some();
    if clear && sets {
        return Err(usage("--clear は --limit・--daily と一緒に使わない"));
    }
    if !clear && !sets {
        return Err(usage(
            "--limit か --daily を付ける（設定を消して既定に戻すなら --clear）",
        ));
    }
    Ok(AttentionCommand::SetLimit(SetAttentionLimitCommand {
        server: endpoint(server),
        project,
        hold_limit,
        daily_target,
        key: key.unwrap_or_else(now_key),
        json,
    }))
}

fn count(text: &str) -> Option<u32> {
    text.parse::<u32>().ok().filter(|&n| n > 0)
}

pub fn fetch_attention_limits(server: &Endpoint) -> Result<AttentionLimits, CliError> {
    get_json(server, SettingsRoute::GetAttentionLimits.path())
}

/// 送る要求。省いた欄は省いたまま送る（上限を省けば既定、目安を省けば目安なし）。
pub fn set_attention_limit_request(cmd: &SetAttentionLimitCommand) -> SetAttentionLimitRequest {
    SetAttentionLimitRequest {
        project: ProjectId(cmd.project.clone()),
        hold_limit: cmd.hold_limit,
        daily_target: cmd.daily_target,
        idempotency_key: IdempotencyKey(cmd.key.clone()),
    }
}

pub fn set_attention_limit(cmd: &SetAttentionLimitCommand) -> Result<AttentionLimits, CliError> {
    post_json(
        &cmd.server,
        SettingsRoute::SetAttentionLimit.path(),
        &set_attention_limit_request(cmd),
    )
}

/// 決めたあとの1行。
pub fn set_limit_summary(cmd: &SetAttentionLimitCommand, limits: &AttentionLimits) -> String {
    if cmd.hold_limit.is_none() && cmd.daily_target.is_none() {
        return format!(
            "企画 {} の設定を消した（上限は既定の {}、目安なし）",
            cmd.project, limits.default_hold_limit
        );
    }
    let mut parts = vec![format!(
        "上限 {}",
        cmd.hold_limit.unwrap_or(limits.default_hold_limit)
    )];
    parts.push(match cmd.daily_target {
        Some(n) => format!("1日の目安 {n}"),
        None => "目安なし".into(),
    });
    format!("企画 {} を {} にした", cmd.project, parts.join("・"))
}

/// 上限の行。見出し、企画ごとの設定、いま止めている企画。時刻はこの機械の時間帯。
pub fn attention_limits_lines(limits: &AttentionLimits, offset_secs: i32) -> Vec<String> {
    let mut lines = vec![
        format!(
            "判断待ちの上限（開いている判断待ちが上限に届いた企画は、新しい作業の始まりを止める。設定のない企画は {}）",
            limits.default_hold_limit
        ),
        "1日の目安は今は表示と記録だけで、何も止めない。".into(),
    ];
    section(
        &mut lines,
        "企画ごとの設定",
        limits
            .limits
            .iter()
            .map(|limit| {
                let daily = limit
                    .daily_target
                    .map_or("目安なし".to_string(), |n| format!("1日の目安 {n}"));
                format!(
                    "{}：上限 {}・{daily}（{} に変更）",
                    limit.project.0,
                    limit.hold_limit,
                    short(limit.updated_at, offset_secs)
                )
            })
            .collect(),
    );
    section(
        &mut lines,
        "いま止めている企画",
        limits
            .held
            .iter()
            .map(|held| {
                let since = held
                    .since
                    .map(|at| format!("（{} から）", short(at, offset_secs)))
                    .unwrap_or_default();
                format!(
                    "{}：開いている判断待ち {} ／ 上限 {}{since}",
                    held.project.0, held.open, held.limit
                )
            })
            .collect(),
    );
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_attention;
    use deck_api::{HeldProject, ProjectAttentionLimit, Timestamp};

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn parse(args: &[&str]) -> Result<AttentionCommand, CliError> {
        parse_attention(&strings(args), None, || "k-new".into())
    }

    #[test]
    fn limits_reads_only_json_and_server() {
        let Ok(AttentionCommand::Limits(cmd)) = parse(&["attention", "limits", "--json"]) else {
            panic!("limits ではない");
        };
        assert!(cmd.json);
        assert!(matches!(
            parse(&["attention", "limits"]),
            Ok(AttentionCommand::Limits(AttentionLimitsCommand {
                json: false,
                ..
            }))
        ));
        assert!(parse(&["attention", "limits", "--project", "deck"]).is_err());
    }

    #[test]
    fn set_needs_a_project_and_something_to_set() {
        let Ok(AttentionCommand::SetLimit(cmd)) = parse(&[
            "attention",
            "limits",
            "set",
            "--project",
            "deck",
            "--limit",
            "5",
            "--daily",
            "8",
            "--json",
        ]) else {
            panic!("set ではない");
        };
        assert_eq!(
            (
                cmd.project.as_str(),
                cmd.hold_limit,
                cmd.daily_target,
                cmd.key.as_str(),
                cmd.json
            ),
            ("deck", Some(5), Some(8), "k-new", true)
        );
        let Ok(AttentionCommand::SetLimit(cmd)) = parse(&[
            "attention",
            "limits",
            "set",
            "--project",
            "deck",
            "--clear",
            "--key",
            "mine",
        ]) else {
            panic!("set ではない");
        };
        assert_eq!(
            (cmd.hold_limit, cmd.daily_target, cmd.key.as_str()),
            (None, None, "mine")
        );
        for bad in [
            &["attention", "limits", "set", "--limit", "5"][..],
            &["attention", "limits", "set", "--project", "deck"],
            &[
                "attention",
                "limits",
                "set",
                "--project",
                "deck",
                "--limit",
                "0",
            ],
            &[
                "attention",
                "limits",
                "set",
                "--project",
                "deck",
                "--daily",
                "x",
            ],
            &[
                "attention",
                "limits",
                "set",
                "--project",
                "deck",
                "--clear",
                "--limit",
                "3",
            ],
        ] {
            assert!(matches!(parse(bad), Err(CliError::Usage(_))), "{bad:?}");
        }
    }

    #[test]
    fn request_keeps_omitted_fields_omitted() {
        let cmd = SetAttentionLimitCommand {
            server: endpoint(None),
            project: "deck".into(),
            hold_limit: None,
            daily_target: Some(4),
            key: "k".into(),
            json: false,
        };
        let request = set_attention_limit_request(&cmd);
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({ "project": "deck", "daily_target": 4, "idempotency_key": "k" })
        );
        assert!(!request.clears());
        let limits = AttentionLimits {
            default_hold_limit: 10,
            limits: Vec::new(),
            held: Vec::new(),
        };
        assert_eq!(
            set_limit_summary(&cmd, &limits),
            "企画 deck を 上限 10・1日の目安 4 にした"
        );
        let clear = SetAttentionLimitCommand {
            daily_target: None,
            ..cmd
        };
        assert!(set_attention_limit_request(&clear).clears());
        assert_eq!(
            set_limit_summary(&clear, &limits),
            "企画 deck の設定を消した（上限は既定の 10、目安なし）"
        );
    }

    #[test]
    fn lines_show_settings_and_held_projects() {
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        let limits = AttentionLimits {
            default_hold_limit: 10,
            limits: vec![
                ProjectAttentionLimit {
                    project: ProjectId("deck".into()),
                    hold_limit: 5,
                    daily_target: Some(8),
                    updated_at: at(3_600),
                },
                ProjectAttentionLimit {
                    project: ProjectId("lab".into()),
                    hold_limit: 3,
                    daily_target: None,
                    updated_at: at(7_200),
                },
            ],
            held: vec![HeldProject {
                project: ProjectId("deck".into()),
                open: 6,
                limit: 5,
                since: Some(at(5_400)),
            }],
        };
        assert_eq!(
            attention_limits_lines(&limits, 9 * 3_600),
            [
                "判断待ちの上限（開いている判断待ちが上限に届いた企画は、新しい作業の始まりを止める。設定のない企画は 10）",
                "1日の目安は今は表示と記録だけで、何も止めない。",
                "",
                "■ 企画ごとの設定（2）",
                "  deck：上限 5・1日の目安 8（01/01 10:00 に変更）",
                "  lab：上限 3・目安なし（01/01 11:00 に変更）",
                "",
                "■ いま止めている企画（1）",
                "  deck：開いている判断待ち 6 ／ 上限 5（01/01 10:30 から）",
            ]
        );
        let empty = AttentionLimits {
            limits: Vec::new(),
            held: Vec::new(),
            ..limits
        };
        let lines = attention_limits_lines(&empty, 0);
        assert_eq!(
            lines[3..],
            [
                "■ 企画ごとの設定（0）",
                "  なし",
                "",
                "■ いま止めている企画（0）",
                "  なし"
            ]
        );
    }
}
