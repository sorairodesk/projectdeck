//! Idea の登録と確認（`idea add`・`idea list`・`idea show`、#267）。思いついたことをターミナルから
//! そのまま Idea にする。Issue にするかどうかは、今までどおり画面（企画の設定が「自動」なら
//! サービス）が決める。CLI からは Issue を作らない。

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use deck_api::{
    CreateIdeaRequest, IDEA_TEXT_MAX_CHARS, Idea, IdeaDraft, IdeaId, IdeaList, IdeaRoute,
    IdeaState, IdempotencyKey, ProjectId, RepoRef, percent_encode,
};

use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::{CliError, Endpoint, args};

pub const IDEA_USAGE: &str = "deck-cli idea add [--text <本文> | --file <ファイル>] [--project <企画のID>] [--repo <owner/name>]
    [--key <再送の鍵>] [--json] [--server <URL>]
    --text も --file もなければ、標準入力の全部を本文にする（echo … | deck-cli idea add）。
    --project を付けると、その企画の Issue の候補にする（--repo は企画のリポジトリが複数のときだけ）。

deck-cli idea list [--state saved|creating|column_pending|promoted] [--project <企画のID>] [--json] [--server <URL>]

deck-cli idea show --id <Idea の ID> [--json] [--server <URL>]";

/// 本文の取り方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdeaText {
    Text(String),
    File(PathBuf),
    Stdin,
}

/// `idea add` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaAddCommand {
    pub server: Endpoint,
    pub text: IdeaText,
    pub project: Option<ProjectId>,
    pub repo: Option<RepoRef>,
    pub key: String,
    pub json: bool,
}

/// `idea list` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaListCommand {
    pub server: Endpoint,
    pub state: Option<IdeaState>,
    pub project: Option<String>,
    pub json: bool,
}

/// `idea show` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaShowCommand {
    pub server: Endpoint,
    pub id: IdeaId,
    pub json: bool,
}

pub enum IdeaCommand {
    Add(IdeaAddCommand),
    List(IdeaListCommand),
    Show(IdeaShowCommand),
}

pub fn parse_idea(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<IdeaCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{IDEA_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "idea" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let mut server = server;
    match action.as_str() {
        "add" => {
            let (mut text, mut file, mut project, mut repo, mut key) =
                (None, None, None, None, None);
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--text" => text = Some(value),
                    "--file" => file = Some(PathBuf::from(value)),
                    "--project" => project = Some(ProjectId(value)),
                    "--repo" => repo = Some(value),
                    "--key" => key = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            let text = match (text, file) {
                (Some(_), Some(_)) => return Err(usage("--text と --file はどちらか1つにする")),
                (Some(text), None) => IdeaText::Text(text),
                (None, Some(file)) => IdeaText::File(file),
                (None, None) => IdeaText::Stdin,
            };
            let repo =
                match repo {
                    Some(_) if project.is_none() => {
                        return Err(usage("--repo は --project と一緒に使う"));
                    }
                    Some(value) => Some(repo_from(&value).ok_or_else(|| {
                        usage(&format!("--repo は owner/name の形にする: {value}"))
                    })?),
                    None => None,
                };
            Ok(IdeaCommand::Add(IdeaAddCommand {
                server: endpoint(server),
                text,
                project,
                repo,
                key: key.unwrap_or_else(now_key),
                json,
            }))
        }
        "list" => {
            let (mut state, mut project, mut bad_state) = (None, None, None);
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--state" => match state_from(&value) {
                        Some(s) => state = Some(s),
                        None => bad_state = Some(value),
                    },
                    "--project" => project = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            if let Some(value) = bad_state {
                return Err(usage(&format!("知らない状態 {value}")));
            }
            Ok(IdeaCommand::List(IdeaListCommand {
                server: endpoint(server),
                state,
                project,
                json,
            }))
        }
        "show" => {
            let mut id = None;
            args::split(&rest, false, &usage, |name, value| {
                match name {
                    "--id" => id = Some(value),
                    "--server" => server = Some(value),
                    _ => return false,
                }
                true
            })?;
            let id = id.ok_or_else(|| usage("--id がない"))?;
            Ok(IdeaCommand::Show(IdeaShowCommand {
                server: endpoint(server),
                id: IdeaId(id),
                json,
            }))
        }
        _ => Err(usage("知らないコマンド")),
    }
}

fn repo_from(text: &str) -> Option<RepoRef> {
    let (owner, name) = text.split_once('/')?;
    let ok = |part: &str| !part.is_empty() && !part.contains('/');
    (ok(owner) && ok(name)).then(|| RepoRef {
        owner: owner.to_owned(),
        name: name.to_owned(),
    })
}

fn state_from(text: &str) -> Option<IdeaState> {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

pub(crate) fn state_name(state: IdeaState) -> String {
    match serde_json::to_value(state) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{state:?}"),
    }
}

/// 本文を読み、前後の空白を除く。空のときと、長すぎるときは送る前に断る（サービスも確かめる）。
pub fn read_idea_text(text: &IdeaText) -> Result<String, CliError> {
    let raw = match text {
        IdeaText::Text(text) => text.clone(),
        IdeaText::File(file) => std::fs::read_to_string(file)
            .map_err(|error| CliError::Usage(format!("{}: {error}", file.display())))?,
        IdeaText::Stdin => {
            let mut stdin = std::io::stdin();
            if stdin.is_terminal() {
                return Err(CliError::Usage(format!(
                    "本文がない。--text か --file を付けるか、標準入力に流す\n{IDEA_USAGE}"
                )));
            }
            let mut raw = String::new();
            stdin
                .read_to_string(&mut raw)
                .map_err(|error| CliError::Usage(format!("標準入力: {error}")))?;
            raw
        }
    };
    check_idea_text(&raw)
}

fn check_idea_text(raw: &str) -> Result<String, CliError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(CliError::Usage("本文が空".into()));
    }
    let count = text.chars().count();
    if count > IDEA_TEXT_MAX_CHARS {
        return Err(CliError::Usage(format!(
            "本文は {IDEA_TEXT_MAX_CHARS} 文字まで（今は {count} 文字）"
        )));
    }
    Ok(text.to_owned())
}

/// Idea を保存する。同じ鍵で送り直すと、保存済みの Idea が返る。
pub fn run_idea_add(command: &IdeaAddCommand) -> Result<Idea, CliError> {
    let request = CreateIdeaRequest {
        text: read_idea_text(&command.text)?,
        idempotency_key: IdempotencyKey(command.key.clone()),
        project: command.project.clone(),
        repo: command.repo.clone(),
    };
    post_json(&command.server, IdeaRoute::CreateIdea.path(), &request)
}

pub fn fetch_ideas(server: &Endpoint) -> Result<IdeaList, CliError> {
    get_json(server, IdeaRoute::ListIdeas.path())
}

pub fn fetch_idea(server: &Endpoint, id: &IdeaId) -> Result<Idea, CliError> {
    let path = IdeaRoute::GetIdea
        .path()
        .replace("{idea}", &percent_encode(&id.0));
    get_json(server, &path)
}

/// 一覧に出す Idea（新しい順のまま）。企画を指定したら、その企画を Issue の先にした Idea だけ。
pub fn listed_ideas<'a>(
    list: &'a IdeaList,
    state: Option<IdeaState>,
    project: Option<&str>,
) -> Vec<&'a Idea> {
    list.ideas
        .iter()
        .filter(|idea| state.is_none_or(|s| idea.state == s))
        .filter(|idea| {
            project.is_none_or(|p| idea.target.as_ref().is_some_and(|t| t.project.0 == p))
        })
        .collect()
}

/// 本文の1行目を、`max` 文字までにする。
pub(crate) fn first_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() > max {
        let cut: String = line.chars().take(max).collect();
        format!("{cut}…")
    } else {
        line.to_owned()
    }
}

/// Idea 1つを1行にする。
pub(crate) fn idea_line(idea: &Idea) -> String {
    let mut line = format!(
        "{} [{}] {}",
        idea.id.0,
        state_name(idea.state),
        first_line(&idea.text, 60)
    );
    if let Some(target) = &idea.target {
        line.push_str(&format!("（{}）", target.project.0));
    }
    if let Some(issue) = &idea.issue {
        line.push_str(&format!(" → #{}", issue.number.0));
    }
    line
}

pub fn idea_lines(ideas: &[&Idea]) -> Vec<String> {
    if ideas.is_empty() {
        return vec!["Idea はない".into()];
    }
    ideas.iter().map(|idea| idea_line(idea)).collect()
}

/// Idea 1つを詳しく出す行。本文は全部出す。
pub fn idea_detail(idea: &Idea) -> Vec<String> {
    let mut head = vec![
        format!("ID {}", idea.id.0),
        format!("状態 {}", state_name(idea.state)),
        format!("保存 {}", idea.created_at),
    ];
    if let Some(target) = &idea.target {
        head.push(format!(
            "Issue の先 {}（{}/{}）",
            target.project.0, target.repo.owner, target.repo.name
        ));
    }
    let mut lines = vec![head.join("  ")];
    if let Some(issue) = &idea.issue {
        lines.push(format!("Issue #{}: {}", issue.number.0, issue.url));
    }
    match &idea.draft {
        Some(IdeaDraft::Ready(draft)) => lines.push(format!("下書きの題: {}", draft.title)),
        Some(IdeaDraft::Pending) => lines.push("下書き: 作成中".into()),
        Some(IdeaDraft::Failed(reason)) => lines.push(format!("下書き: 作れなかった（{reason}）")),
        None => {}
    }
    if let Some(error) = &idea.error {
        lines.push(format!("Issue にできなかった理由: {error}"));
    }
    lines.push(String::new());
    lines.extend(idea.text.lines().map(str::to_owned));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| (*s).to_owned()).collect()
    }

    fn idea(id: &str, text: &str, state: IdeaState) -> Idea {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "text": text,
            "created_at": "2026-12-01T09:00:00Z",
            "state": state,
        }))
        .expect("Idea を作れる")
    }

    #[test]
    fn add_arguments_are_read() {
        let Ok(IdeaCommand::Add(cmd)) = parse_idea(
            &args(&[
                "idea",
                "add",
                "--text",
                "夜も動く",
                "--project",
                "deck",
                "--repo",
                "o/r",
                "--json",
            ]),
            None,
            || "k".into(),
        ) else {
            panic!("add のはず");
        };
        assert_eq!(cmd.text, IdeaText::Text("夜も動く".into()));
        assert_eq!(cmd.project, Some(ProjectId("deck".into())));
        assert_eq!(
            cmd.repo,
            Some(RepoRef {
                owner: "o".into(),
                name: "r".into()
            })
        );
        assert!(cmd.json);
        assert_eq!(cmd.key, "k");
        let Ok(IdeaCommand::Add(cmd)) = parse_idea(&args(&["idea", "add"]), None, || "k".into())
        else {
            panic!("add のはず");
        };
        assert_eq!(cmd.text, IdeaText::Stdin);
        for bad in [
            &["idea", "add", "--text", "a", "--file", "b"][..],
            &["idea", "add", "--text", "a", "--repo", "o/r"],
            &[
                "idea",
                "add",
                "--text",
                "a",
                "--project",
                "p",
                "--repo",
                "or",
            ],
            &["idea", "list", "--state", "done"],
            &["idea", "show"],
        ] {
            assert!(
                matches!(
                    parse_idea(&args(bad), None, || "k".into()),
                    Err(CliError::Usage(_))
                ),
                "断るはず: {bad:?}"
            );
        }
    }

    #[test]
    fn text_is_trimmed_and_checked() {
        assert_eq!(check_idea_text("  案\n").unwrap(), "案");
        assert!(check_idea_text(" \n ").is_err());
        assert!(check_idea_text(&"あ".repeat(IDEA_TEXT_MAX_CHARS + 1)).is_err());
        assert!(check_idea_text(&"あ".repeat(IDEA_TEXT_MAX_CHARS)).is_ok());
    }

    #[test]
    fn list_shows_state_and_issue() {
        let mut promoted = idea("i2", "\n看板の同期を双方向に\n詳しく", IdeaState::Promoted);
        promoted.issue = Some(deck_api::IdeaIssue {
            number: deck_api::IssueNumber(299),
            url: "https://example.com/299".into(),
        });
        promoted.target = Some(deck_api::IdeaTarget {
            project: ProjectId("deck".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
        });
        let list = IdeaList {
            ideas: vec![idea("i1", "おやすみモード", IdeaState::Saved), promoted],
        };
        assert_eq!(
            idea_lines(&listed_ideas(&list, None, None)),
            vec![
                "i1 [saved] おやすみモード",
                "i2 [promoted] 看板の同期を双方向に（deck） → #299"
            ]
        );
        assert_eq!(listed_ideas(&list, Some(IdeaState::Saved), None).len(), 1);
        assert_eq!(listed_ideas(&list, None, Some("deck")).len(), 1);
        assert_eq!(idea_lines(&[]), vec!["Idea はない"]);
        assert_eq!(first_line(&"あ".repeat(5), 3), "あああ…");
        let detail = idea_detail(&list.ideas[1]);
        assert!(
            detail
                .iter()
                .any(|l| l == "Issue #299: https://example.com/299")
        );
        assert_eq!(detail.last().map(String::as_str), Some("詳しく"));
    }
}
