//! 窓口から読んでよい企画（`gateway-reads`、#646）。研究室など既定でない Claude のアカウントの企画を、
//! 窓口（Duet・Muse など）から読んでよいにするか。既定は読ませない。変えられるのは利用者だけで、サービスの
//! API のトークンで呼ぶ（窓口と bot の道具からは変えられない）。

use deck_api::percent_encode;
use serde_json::{Value, json};

use crate::http::{get_json, put_json};
use crate::{CliError, DEFAULT_SERVER, Endpoint, args};

pub const GATEWAY_READS_USAGE: &str = "deck-cli gateway-reads [list] [--json] [--server <URL>]
deck-cli gateway-reads allow <企画のID> [--json] [--server <URL>]
deck-cli gateway-reads deny <企画のID> [--json] [--server <URL>]
    既定でない Claude のアカウントの企画を、窓口（Duet・Muse など）から読んでよいにする（allow）・
    読ませない（deny、既定）。だれがいつ変えたかは Deck に残る。";

/// 設定の API の道のり（`deck_api::Route` の外。deck-service の `cloud.rs`）。
const READS_PATH: &str = "/v2/cloud/project-reads";

/// することの種類。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayReadsAction {
    List,
    Set { project: String, readable: bool },
}

/// `gateway-reads` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayReadsCommand {
    pub server: Endpoint,
    pub action: GatewayReadsAction,
    pub json: bool,
}

pub fn parse_gateway_reads(
    args: &[String],
    server: Option<String>,
) -> Result<GatewayReadsCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{GATEWAY_READS_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "gateway-reads" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (action, rest) = match rest.split_first() {
        Some((verb, rest)) if verb == "list" => (GatewayReadsAction::List, rest),
        Some((verb, rest)) if verb == "allow" || verb == "deny" => {
            let Some((project, rest)) = rest.split_first().filter(|(p, _)| !p.starts_with("--"))
            else {
                return Err(usage(&format!("{verb} の企画の ID がない")));
            };
            (
                GatewayReadsAction::Set {
                    project: project.clone(),
                    readable: verb == "allow",
                },
                rest,
            )
        }
        Some((verb, _)) if !verb.starts_with("--") => {
            return Err(usage(&format!("知らない動作 {verb}")));
        }
        _ => (GatewayReadsAction::List, rest.as_slice()),
    };
    let mut server = server;
    args::split(rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    Ok(GatewayReadsCommand {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        action,
        json,
    })
}

/// 送るだけ（読んだ応答の JSON を返す）。
pub fn run_gateway_reads_request(cmd: &GatewayReadsCommand) -> Result<Value, CliError> {
    match &cmd.action {
        GatewayReadsAction::List => get_json(&cmd.server, READS_PATH),
        GatewayReadsAction::Set { project, readable } => put_json(
            &cmd.server,
            &format!("{READS_PATH}/{}", percent_encode(project)),
            &json!({ "readable": readable, "by": "cli" }),
        ),
    }
}

/// 画面に出す行。
pub fn gateway_reads_lines(view: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(changed) = view["changed"].as_bool() {
        lines.push(if changed {
            "変えた".to_owned()
        } else {
            "もうその設定になっている（変えていない）".to_owned()
        });
    }
    let rows = view["projects"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        lines.push(
            "既定でない Claude のアカウントの企画も、窓口から読んでよいにした企画もない".into(),
        );
    }
    for row in &rows {
        let project = row["project"].as_str().unwrap_or("?");
        let account = row["account"].as_str().unwrap_or("既定のログイン");
        let state = if row["readable"].as_bool() == Some(true) {
            format!(
                "窓口から読んでよい（{}、{}）",
                row["changed_at"].as_str().unwrap_or("?"),
                row["changed_by"].as_str().unwrap_or("?")
            )
        } else {
            "窓口に中身を出さない".to_owned()
        };
        lines.push(format!("{project}　アカウント {account}　{state}"));
    }
    let history = view["history"].as_array().cloned().unwrap_or_default();
    if !history.is_empty() {
        lines.push("最近の変更（新しい順）".into());
        for change in &history {
            lines.push(format!(
                "  {}　{}　{}（{}）",
                change["at"].as_str().unwrap_or("?"),
                change["project"].as_str().unwrap_or("?"),
                if change["readable"].as_bool() == Some(true) {
                    "読んでよいにした"
                } else {
                    "読ませないにした"
                },
                change["by"].as_str().unwrap_or("?")
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn reads_list_allow_and_deny() {
        let list = parse_gateway_reads(&strings(&["gateway-reads"]), None).unwrap();
        assert_eq!(list.action, GatewayReadsAction::List);
        assert!(!list.json);
        let allow = parse_gateway_reads(
            &strings(&[
                "gateway-reads",
                "allow",
                "p",
                "--json",
                "--server",
                "http://x",
            ]),
            None,
        )
        .unwrap();
        assert_eq!(
            allow.action,
            GatewayReadsAction::Set {
                project: "p".into(),
                readable: true
            }
        );
        assert!(allow.json);
        assert_eq!(allow.server.base_url, "http://x");
        let deny = parse_gateway_reads(&strings(&["gateway-reads", "deny", "q"]), None).unwrap();
        assert_eq!(
            deny.action,
            GatewayReadsAction::Set {
                project: "q".into(),
                readable: false
            }
        );
        assert!(parse_gateway_reads(&strings(&["gateway-reads", "allow"]), None).is_err());
        assert!(parse_gateway_reads(&strings(&["gateway-reads", "open", "p"]), None).is_err());
        assert!(
            parse_gateway_reads(&strings(&["gateway-reads", "list", "--days", "3"]), None).is_err()
        );
    }

    #[test]
    fn lines_show_each_project_and_who_changed_it() {
        let view = json!({
            "changed": true,
            "projects": [
                { "project": "p", "account": "lab", "readable": true,
                  "changed_at": "2026-12-14T09:00:00Z", "changed_by": "cli" },
                { "project": "q", "account": "lab", "readable": false },
            ],
            "history": [
                { "at": "2026-12-14T09:00:00Z", "project": "p", "readable": true, "by": "cli" },
            ],
        });
        let lines = gateway_reads_lines(&view);
        assert_eq!(lines[0], "変えた");
        assert!(
            lines[1].contains("p") && lines[1].contains("読んでよい") && lines[1].contains("cli")
        );
        assert!(lines[2].contains("q") && lines[2].contains("出さない"));
        assert!(lines[4].contains("読んでよいにした"));
    }
}
