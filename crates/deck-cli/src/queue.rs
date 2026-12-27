//! マージキュー（`queue`、#267 の続き）。キューの並びと各 PR の状態を全体の状態（`GET /v2/state` の
//! `merge_queue`）から出し、`POST /v2/merge-queue/{entry}/move`・`/remove` で順を変える・外す。
//!
//! 外すのは取り消せない（入れ直すと承認からやり直し）ので、`remove` は送る前に確かめの1行を出して
//! `y` を待つ。`--yes` で確かめを省く（スクリプト向け）。確かめと読み込みは `main.rs` が行い、ここは
//! 引数を読むことと、送るもの・出す行を作ることだけを行う。

use deck_api::{
    IdempotencyKey, MergeQueueEntry, MergeQueueEntryId, MergeQueueEntryRequest, MergeQueueRoute,
    MergeQueueState, MoveMergeQueueEntryRequest, StateSnapshot, percent_encode,
};

use crate::board::endpoint;
use crate::http::post_json;
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const QUEUE_USAGE: &str =
    "deck-cli queue list [--project <企画>] [--all] [--json] [--server <URL>]
    マージキューの並びと各 PR の状態を、リポジトリごとに出す。待っている件は順番どおりに番号を振る。
    --all は終わった件（入った・止まった・外した）の新しいものも出す。

deck-cli queue move (--id <キューの件の ID> | --pr <PR の番号>) --to <番号> [--key <再送の鍵>]
        [--json] [--server <URL>]
    待っている PR の順番を変える。並びは Actions のキューがラベルを付けた順に決めるので、今はいつも断られる。

deck-cli queue remove (--id <キューの件の ID> | --pr <PR の番号>) [--yes] [--key <再送の鍵>]
        [--json] [--server <URL>]
    待っている PR をキューから外す。送る前に確かめの1行を出して y を待つ（--yes で省く）。
    入れ直すと承認からやり直しになる。merge したあとの PR は外せない。";

/// 件の選び方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuePick {
    Id(MergeQueueEntryId),
    Pr(u32),
}

/// `queue list` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueListCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub all: bool,
    pub json: bool,
}

/// `queue move` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueMoveCommand {
    pub server: Endpoint,
    pub pick: QueuePick,
    /// list の番号（1 が先頭）。
    pub to: u32,
    pub key: String,
    pub json: bool,
}

/// `queue remove` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRemoveCommand {
    pub server: Endpoint,
    pub pick: QueuePick,
    /// 確かめを省くか。
    pub yes: bool,
    pub key: String,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueCommand {
    List(QueueListCommand),
    Move(QueueMoveCommand),
    Remove(QueueRemoveCommand),
}

pub fn parse_queue(
    args: &[String],
    server: Option<String>,
    new_key: impl FnOnce() -> String,
) -> Result<QueueCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{QUEUE_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "queue" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, [json, all, yes]) = args::take_flags(rest, ["--json", "--all", "--yes"]);
    let list = action == "list";
    let mut server = server;
    let (mut project, mut picks, mut to, mut key) = (None, Vec::new(), None, None);
    let mut bad = None;
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--project" if list => project = Some(value),
            "--id" if !list => picks.push(QueuePick::Id(MergeQueueEntryId(value))),
            "--pr" if !list => match value.trim_start_matches('#').parse::<u32>() {
                Ok(number) if number > 0 => picks.push(QueuePick::Pr(number)),
                _ => bad = Some(format!("--pr は PR の番号にする: {value}")),
            },
            "--to" if action == "move" => match value.parse::<u32>() {
                Ok(number) if number > 0 => to = Some(number),
                _ => bad = Some(format!("--to は 1 からの番号にする: {value}")),
            },
            "--key" if !list => key = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    if all && !list {
        return Err(usage("--all は list だけに使う"));
    }
    if yes && action != "remove" {
        return Err(usage("--yes は remove だけに使う"));
    }
    let pick = || match picks.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(usage("--id か --pr で件を1つ選ぶ")),
        _ => Err(usage("選ぶ件は1つにする")),
    };
    let server = endpoint(server);
    match action.as_str() {
        "list" => Ok(QueueCommand::List(QueueListCommand {
            server,
            project,
            all,
            json,
        })),
        "move" => {
            let pick = pick()?;
            let to = to.ok_or_else(|| usage("--to で番号を書く"))?;
            Ok(QueueCommand::Move(QueueMoveCommand {
                server,
                pick,
                to,
                key: key.unwrap_or_else(new_key),
                json,
            }))
        }
        "remove" => Ok(QueueCommand::Remove(QueueRemoveCommand {
            server,
            pick: pick()?,
            yes,
            key: key.unwrap_or_else(new_key),
            json,
        })),
        _ => Err(usage("知らない操作")),
    }
}

/// 出す件。待っている件はリポジトリごとに順番どおり、続いている件（merge 済み・投入中）はそのあと、
/// `all` なら終わった件を新しい順に足す。
pub fn listed_queue<'a>(
    state: &'a StateSnapshot,
    project: Option<&str>,
    all: bool,
) -> Vec<&'a MergeQueueEntry> {
    let mut entries: Vec<&MergeQueueEntry> = state
        .merge_queue
        .iter()
        .filter(|e| project.is_none_or(|p| e.project.0 == p))
        .filter(|e| all || e.state.is_active())
        .collect();
    entries.sort_by(|a, b| {
        let repo = |e: &MergeQueueEntry| {
            let r = e.pr.repo();
            (r.owner.clone(), r.name.clone(), e.base.clone())
        };
        let rank = |e: &MergeQueueEntry| match e.state {
            MergeQueueState::Waiting => 0,
            MergeQueueState::Merged | MergeQueueState::Deploying => 1,
            _ => 2,
        };
        repo(a)
            .cmp(&repo(b))
            .then(rank(a).cmp(&rank(b)))
            .then_with(|| match a.state {
                MergeQueueState::Waiting => a.position.cmp(&b.position),
                _ => b.updated_at.cmp(&a.updated_at),
            })
    });
    entries
}

/// 選んだ件を、待っている件から探す（外す・動かすのは待っている件だけ）。
pub fn picked_entry<'a>(
    state: &'a StateSnapshot,
    pick: &QueuePick,
) -> Result<&'a MergeQueueEntry, CliError> {
    let waiting = state
        .merge_queue
        .iter()
        .filter(|e| e.state == MergeQueueState::Waiting);
    let found: Vec<&MergeQueueEntry> = match pick {
        QueuePick::Id(id) => waiting.filter(|e| &e.id == id).collect(),
        QueuePick::Pr(number) => waiting.filter(|e| e.pr.number().0 == *number).collect(),
    };
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(CliError::Rejected(match pick {
            QueuePick::Id(id) => format!(
                "キューで待っている件に {} がない（もう入ったか、外したか、ID が違う）",
                id.0
            ),
            QueuePick::Pr(number) => format!(
                "キューで待っている件に PR #{number} がない（もう入ったか、外したか、番号が違う）"
            ),
        })),
        _ => Err(CliError::Rejected(format!(
            "PR の番号で選べない（別のリポジトリにも同じ番号がある）。--id で選ぶ: {}",
            found
                .iter()
                .map(|e| e.id.0.as_str())
                .collect::<Vec<_>>()
                .join("、")
        ))),
    }
}

fn entry_path(route: MergeQueueRoute, id: &MergeQueueEntryId) -> String {
    route.path().replace("{entry}", &percent_encode(&id.0))
}

pub fn move_queue_entry(
    command: &QueueMoveCommand,
    id: &MergeQueueEntryId,
) -> Result<MergeQueueEntry, CliError> {
    post_json(
        &command.server,
        &entry_path(MergeQueueRoute::MoveMergeQueueEntry, id),
        &MoveMergeQueueEntryRequest {
            index: command.to - 1,
            idempotency_key: IdempotencyKey(command.key.clone()),
        },
    )
}

pub fn remove_queue_entry(
    command: &QueueRemoveCommand,
    id: &MergeQueueEntryId,
) -> Result<MergeQueueEntry, CliError> {
    post_json(
        &command.server,
        &entry_path(MergeQueueRoute::RemoveMergeQueueEntry, id),
        &MergeQueueEntryRequest {
            idempotency_key: IdempotencyKey(command.key.clone()),
        },
    )
}

/// 件の見出し（`owner/name #12 題`）。
pub fn queue_entry_title(entry: &MergeQueueEntry) -> String {
    let repo = entry.pr.repo();
    format!(
        "{}/{} #{} {}",
        repo.owner,
        repo.name,
        entry.pr.number().0,
        entry.title
    )
}

/// 外す前の確かめの1行。
pub fn remove_prompt(entry: &MergeQueueEntry) -> String {
    format!(
        "{} をキューから外す。入れ直すと承認からやり直しになる。外す？ [y/N] ",
        queue_entry_title(entry)
    )
}

/// 答えが「はい」か。
pub fn confirmed(answer: &str) -> bool {
    matches!(answer.trim(), "y" | "Y" | "yes" | "はい")
}

/// 一覧の行。リポジトリと merge 先ごとに見出しを置き、待っている件に順番の番号を振る。
pub fn queue_lines(entries: &[&MergeQueueEntry], offset_secs: i32) -> Vec<String> {
    if entries.is_empty() {
        return vec!["キューに続いている件はない".into()];
    }
    let mut lines = Vec::new();
    let mut heading = None;
    let mut number = 0;
    for entry in entries {
        let repo = entry.pr.repo();
        let this = format!("{}/{}（{} へ）", repo.owner, repo.name, entry.base);
        if heading.as_ref() != Some(&this) {
            lines.push(this.clone());
            heading = Some(this);
            number = 0;
        }
        let mark = if entry.state == MergeQueueState::Waiting {
            number += 1;
            format!("{number}.")
        } else {
            "-".into()
        };
        lines.push(format!(
            "  {mark} #{} {}  {}  {}  [{}]",
            entry.pr.number().0,
            entry.title,
            entry.state_label(),
            short(entry.updated_at, offset_secs),
            entry.id.0
        ));
        if let Some(message) = &entry.message {
            lines.push(format!("     {message}"));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::{GitHubItem, IssueNumber, ProjectId, RepoRef, Rev, Timestamp};

    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_797_087_600 + secs).unwrap()
    }

    fn entry(
        id: &str,
        repo: &str,
        number: u32,
        state: MergeQueueState,
        position: u32,
    ) -> MergeQueueEntry {
        MergeQueueEntry {
            id: MergeQueueEntryId(id.into()),
            project: ProjectId("p".into()),
            pr: GitHubItem::new(
                RepoRef {
                    owner: "o".into(),
                    name: repo.into(),
                },
                IssueNumber(number),
            ),
            title: format!("題 {number}"),
            url: String::new(),
            base: "develop".into(),
            head_sha: "abc".into(),
            state,
            position,
            enqueued_at: at(0),
            updated_at: at(i64::from(number)),
            requested_by: None,
            updating_from: None,
            merge_sha: None,
            message: None,
        }
    }

    fn state(entries: Vec<MergeQueueEntry>) -> StateSnapshot {
        let mut state: StateSnapshot = serde_json::from_value(serde_json::json!({
            "rev": Rev(1), "generated_at": at(0), "projects": [], "works": [], "sessions": [],
            "bindings": [], "attention": [], "sources": []
        }))
        .unwrap();
        state.merge_queue = entries;
        state
    }

    #[test]
    fn parse_reads_each_action() {
        let key = || "k".to_string();
        assert_eq!(
            parse_queue(&words("queue list --all --project p --json"), None, key).unwrap(),
            QueueCommand::List(QueueListCommand {
                server: endpoint(None),
                project: Some("p".into()),
                all: true,
                json: true,
            })
        );
        // 値を取らない指定が並んでも、あとの指定を値と見ない。
        assert!(matches!(
            parse_queue(&words("queue list --all --json"), None, key).unwrap(),
            QueueCommand::List(QueueListCommand {
                all: true,
                json: true,
                ..
            })
        ));
        assert_eq!(
            parse_queue(&words("queue move --pr #12 --to 1"), None, key).unwrap(),
            QueueCommand::Move(QueueMoveCommand {
                server: endpoint(None),
                pick: QueuePick::Pr(12),
                to: 1,
                key: "k".into(),
                json: false,
            })
        );
        assert_eq!(
            parse_queue(&words("queue remove --id q-1 --yes"), None, key).unwrap(),
            QueueCommand::Remove(QueueRemoveCommand {
                server: endpoint(None),
                pick: QueuePick::Id(MergeQueueEntryId("q-1".into())),
                yes: true,
                key: "k".into(),
                json: false,
            })
        );
        let err = |line: &str| match parse_queue(&words(line), None, key) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("queue move --pr 3").contains("--to で番号"));
        assert!(err("queue move --pr 3 --to 0").contains("--to は 1 から"));
        assert!(err("queue remove").contains("--id か --pr"));
        assert!(err("queue remove --pr 1 --id a").contains("選ぶ件は1つ"));
        assert!(err("queue move --pr 1 --to 2 --yes").contains("--yes は remove"));
        assert!(err("queue list --id a").contains("知らない指定 --id"));
    }

    #[test]
    fn list_orders_waiting_first_and_numbers_them() {
        let state = state(vec![
            entry("a", "r", 3, MergeQueueState::Waiting, 2),
            entry("b", "r", 1, MergeQueueState::Waiting, 1),
            entry("c", "r", 2, MergeQueueState::Merged, 0),
            entry("d", "r", 4, MergeQueueState::Deployed, 0),
            entry("e", "s", 9, MergeQueueState::Waiting, 1),
        ]);
        let ids = |entries: Vec<&MergeQueueEntry>| -> Vec<String> {
            entries.iter().map(|e| e.id.0.clone()).collect()
        };
        assert_eq!(ids(listed_queue(&state, None, false)), ["b", "a", "c", "e"]);
        assert_eq!(
            ids(listed_queue(&state, None, true)),
            ["b", "a", "c", "d", "e"]
        );
        assert!(listed_queue(&state, Some("other"), true).is_empty());
        let lines = queue_lines(&listed_queue(&state, None, false), 0);
        assert_eq!(lines[0], "o/r（develop へ）");
        assert!(
            lines[1].starts_with("  1. #1 題 1  キューで待ち"),
            "{}",
            lines[1]
        );
        assert!(lines[2].starts_with("  2. #3 題 3"), "{}", lines[2]);
        assert!(
            lines[3].starts_with("  - #2 題 2  merge 済み"),
            "{}",
            lines[3]
        );
        assert_eq!(lines[4], "o/s（develop へ）");
        assert!(lines[5].starts_with("  1. #9"), "{}", lines[5]);
        assert_eq!(queue_lines(&[], 0), ["キューに続いている件はない"]);
    }

    #[test]
    fn picking_finds_only_waiting_entries_and_refuses_ambiguity() {
        let state = state(vec![
            entry("a", "r", 3, MergeQueueState::Waiting, 1),
            entry("b", "r", 2, MergeQueueState::Merged, 0),
            entry("c", "s", 3, MergeQueueState::Waiting, 1),
        ]);
        let id = QueuePick::Id(MergeQueueEntryId("a".into()));
        assert_eq!(picked_entry(&state, &id).unwrap().id.0, "a");
        assert!(matches!(
            picked_entry(&state, &QueuePick::Pr(2)),
            Err(CliError::Rejected(m)) if m.contains("PR #2 がない")
        ));
        assert!(matches!(
            picked_entry(&state, &QueuePick::Pr(3)),
            Err(CliError::Rejected(m)) if m.contains("--id で選ぶ: a、c")
        ));
        let entry = picked_entry(&state, &id).unwrap();
        assert_eq!(
            remove_prompt(entry),
            "o/r #3 題 3 をキューから外す。入れ直すと承認からやり直しになる。外す？ [y/N] "
        );
        assert!(confirmed("y\n") && confirmed("はい") && !confirmed("") && !confirmed("n"));
        assert_eq!(
            entry_path(MergeQueueRoute::MoveMergeQueueEntry, &entry.id),
            "/v2/merge-queue/a/move"
        );
    }
}
