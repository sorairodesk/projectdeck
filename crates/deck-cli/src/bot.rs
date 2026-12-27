//! bot の一時停止と再開（`bot`、#773）。`GET /v2/bot-control` で今の状態、`POST /v2/bot-control` で止める・再開・
//! 停止の取り消し・残った保護の解除。
//!
//! 使えるのは API のトークンを持つ所有者だけ（bot の道具には出さない）。確かめの文と、版が食い違ったときの
//! 決まりは、画面と同じ `deck_api::BotControlStatus` のものを使う。

use deck_api::{
    ApiErrorKind, BOT_PAUSE_FENCED, BotAfterConflict, BotConfirm, BotControlCommand,
    BotControlResponse, BotControlRoute, BotControlStatus, BotOperation, BotPhase,
    BotUnresolvedView,
};

use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const BOT_USAGE: &str = "deck-cli bot [status] [--json] [--server <URL>]
    bot が動いているか、止まっているか。止めた人、停止中になるのを妨げているもの、残っている保護も出す。

deck-cli bot pause [--note <文>] [--yes] [--json] [--server <URL>]
    bot を止める。動いている bot の作業が終わるのを待って「停止中」になる。

deck-cli bot resume [--yes] [--json] [--server <URL>]
    停止中の bot を再開する。Deck の外で進めている作業が残っていないことを確かめてから使う。

deck-cli bot cancel [--yes] [--json] [--server <URL>]
    止めている途中の停止を取り消す。終わりを確かめていない範囲では、bot は止まったままになる。

deck-cli bot release <保護の ID> --evidence <確かめたこと> [--json] [--server <URL>]
    取り消したあとに残った保護を1つ解く。会話が終わってから使う（ID は bot status に出る）。

    pause・resume・cancel は、確かめの文を出して y を待つ。--yes で省く。";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotAction {
    Status,
    /// 止める・再開する・取り消す。`note` は止めるときだけ。
    Change {
        op: BotOperation,
        note: Option<String>,
        yes: bool,
    },
    Release {
        item: String,
        evidence: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotCommand {
    pub server: Endpoint,
    pub action: BotAction,
    pub json: bool,
}

pub fn parse_bot(args: &[String], server: Option<String>) -> Result<BotCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{BOT_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "bot" {
        return Err(usage("知らないコマンド"));
    }
    let (action, rest) = match rest.first().map(String::as_str) {
        Some(name) if !name.starts_with("--") => (name, &rest[1..]),
        _ => ("status", rest),
    };
    let op = match action {
        "status" | "release" => None,
        "pause" => Some(BotOperation::Pause),
        "resume" => Some(BotOperation::Resume),
        "cancel" => Some(BotOperation::CancelPause),
        _ => return Err(usage("知らない操作")),
    };
    let (rest, yes, json) = match op {
        Some(_) => {
            let (rest, [yes, json]) = args::take_flags(rest, ["--yes", "--json"]);
            (rest, yes, json)
        }
        None => {
            let (rest, json) = args::take_flag(rest, "--json");
            (rest, false, json)
        }
    };
    let releasing = action == "release";
    let (item, rest) = match rest.split_first() {
        Some((id, rest)) if releasing && !id.starts_with("--") => (Some(id.clone()), rest),
        _ => (None, rest.as_slice()),
    };
    let mut server = server;
    let mut note = None;
    let mut evidence = None;
    args::split(rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--note" if op == Some(BotOperation::Pause) => note = Some(value),
            "--evidence" if releasing => evidence = Some(value),
            _ => return false,
        }
        true
    })?;
    let filled = |text: Option<String>| text.filter(|t| !t.trim().is_empty());
    let action = match op {
        Some(op) => BotAction::Change {
            op,
            note: filled(note),
            yes,
        },
        None if releasing => BotAction::Release {
            item: item.ok_or_else(|| usage("保護の ID がない（deck-cli bot status に出る）"))?,
            evidence: filled(evidence)
                .ok_or_else(|| usage("何を確かめたかを --evidence に書く"))?,
        },
        None => BotAction::Status,
    };
    Ok(BotCommand {
        server: endpoint(server),
        action,
        json,
    })
}

pub fn fetch_bot(server: &Endpoint) -> Result<BotControlStatus, CliError> {
    get_json(server, BotControlRoute::GetBotControl.path())
}

pub fn send_bot(
    server: &Endpoint,
    command: &BotControlCommand,
) -> Result<BotControlResponse, CliError> {
    post_json(server, BotControlRoute::PostBotControl.path(), command).map_err(
        |error| match error {
            CliError::Unreachable(why) => CliError::Unreachable(format!(
                "{why}\n届いたかどうかは分かりません。deck-cli bot で今の状態を確かめてください"
            )),
            other => other,
        },
    )
}

/// 今の状態で `op` を始められなければ、そのわけ。
fn not_now(op: BotOperation, status: &BotControlStatus) -> Option<String> {
    if status.operation() == Some(op) {
        return None;
    }
    let handoffs = status.open_handoffs();
    if op == BotOperation::Resume && status.phase == BotPhase::Paused && !handoffs.is_empty() {
        let names: Vec<String> = handoffs.iter().map(|s| s.label()).collect();
        return Some(format!(
            "外に引き渡した範囲（{}）がまだ解放されていないので、再開できない。解放は API から送る",
            names.join("、")
        ));
    }
    Some(format!("{}。この操作は今は使えない", status.headline()))
}

/// 確かめの文。画面の欄と同じ中身。
pub fn bot_confirm_text(confirm: &BotConfirm) -> String {
    let mut text = String::new();
    for part in &confirm.parts {
        if let Some(title) = part.title {
            text.push_str(&format!("{title}：\n"));
        }
        for line in &part.lines {
            text.push_str(&format!("  - {line}\n"));
        }
    }
    text.push_str(&format!("{} [y/N] ", confirm.title));
    text
}

/// 止める・再開する・取り消す。`ask` は確かめの文を出して、答えが「はい」かを返す。
///
/// 版の違いで断られたら読み直し、見せたものが変わっていなければ、新しい版で1度だけ送り直す。
pub fn change_bot(
    op: BotOperation,
    note: Option<String>,
    mut fetch: impl FnMut() -> Result<BotControlStatus, CliError>,
    mut send: impl FnMut(&BotControlCommand) -> Result<BotControlResponse, CliError>,
    mut ask: impl FnMut(&str) -> bool,
    mut new_id: impl FnMut() -> String,
) -> Result<BotControlStatus, CliError> {
    let rejected = |why: String| CliError::Rejected(why);
    let mut seen = fetch()?;
    if let Some(why) = not_now(op, &seen) {
        return Err(rejected(why));
    }
    if let Some(confirm) = seen.confirm(op)
        && !ask(&bot_confirm_text(&confirm))
    {
        return Err(rejected("送らなかった".into()));
    }
    let mut resent = false;
    loop {
        match send(&seen.command(op, new_id(), note.clone())) {
            Ok(response) => return Ok(response.status),
            Err(CliError::Api(error))
                if error.kind == ApiErrorKind::Conflict
                    && error.message.starts_with(BOT_PAUSE_FENCED) =>
            {
                let now = fetch()?;
                match seen.after_conflict(op, &now) {
                    BotAfterConflict::Resend if !resent => {
                        resent = true;
                        seen = now;
                    }
                    BotAfterConflict::Resend => {
                        return Err(rejected(
                            "状態が続けて変わっている。もう一度やり直す".into(),
                        ));
                    }
                    BotAfterConflict::Widened => {
                        return Err(rejected(
                            "確かめている間に、残る保護の範囲が広がった。もう一度やり直して確かめる"
                                .into(),
                        ));
                    }
                    BotAfterConflict::Moved => {
                        return Err(rejected(format!(
                            "ほかの操作が先に入った。{}",
                            now.headline()
                        )));
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// 残った保護を1つ解く要求。
pub fn bot_release_command(
    status: &BotControlStatus,
    item: &str,
    evidence: String,
    request_id: String,
) -> Result<BotControlCommand, CliError> {
    status
        .release_command(item, request_id, evidence)
        .ok_or_else(|| CliError::Rejected(format!("保護 {item} はない。もう解けたか、ID が違う")))
}

fn item_lines(item: &BotUnresolvedView, with_remedy: bool, lines: &mut Vec<String>) {
    lines.push(format!("  - {}（{}）", item.title(), item.scope.label()));
    lines.push(format!("    {}", item.explain()));
    // 別の端末の分は、説明に出ている。
    if let Some(session) = item.sessions.first().filter(|_| item.outside.is_empty()) {
        lines.push(format!("    会話：{}", session.0));
    }
    // 画面から閉じる書き込みは、待っていても解けないことがある。止めている途中でも、解き方を出す。
    if (with_remedy || item.closing.is_some())
        && let Some(remedy) = item.remedy()
    {
        lines.push(format!("    解き方：{remedy}"));
        if item.closing.is_some() {
            lines.push("    閉じるのは、画面の「bot の一時停止」から".into());
        } else if item.is_hold()
            && let Some(id) = &item.item_id
        {
            lines.push(format!(
                "    解くとき：deck-cli bot release {id} --evidence <確かめたこと>"
            ));
        }
    }
}

/// 今の状態の行。
pub fn bot_lines(status: &BotControlStatus, offset_secs: i32) -> Vec<String> {
    let mut lines = vec![status.headline()];
    if status.phase != BotPhase::Running {
        let since = status.since.map(|at| short(at, offset_secs));
        let who = status.stopped_by();
        let told = match (since, who) {
            (Some(since), Some(who)) => format!("止めたのは {since}、{who} から"),
            (Some(since), None) => format!("止めたのは {since}"),
            (None, Some(who)) => format!("止めたのは {who} から"),
            (None, None) => String::new(),
        };
        lines.extend(Some(told).filter(|t| !t.is_empty()));
        lines.extend(status.still_yours().map(Into::into));
        if let Some(note) = &status.note {
            lines.push(format!("メモ：{note}"));
        }
        if status.overlong {
            lines.push("24時間を超えて止まっています".into());
        }
    }
    let mut section = |title: String, items: Vec<&BotUnresolvedView>, with_remedy: bool| {
        if !items.is_empty() {
            lines.push(format!("{title}（{} 件）", items.len()));
            for item in items {
                item_lines(item, with_remedy, &mut lines);
            }
        }
    };
    section(
        "停止中になるのを妨げているもの".into(),
        status.blocking().collect(),
        false,
    );
    section("残っている保護".into(), status.remaining().collect(), true);
    let handoffs = status.open_handoffs();
    if !handoffs.is_empty() {
        let names: Vec<String> = handoffs.iter().map(|s| s.label()).collect();
        lines.push(format!("外に引き渡している範囲：{}", names.join("、")));
    }
    let (unchecked, left): (Vec<_>, Vec<_>) = status
        .not_withdrawn
        .iter()
        .partition(|left| left.not_checked_yet());
    let title = format!(
        "merge を止められていないかもしれない PR（{} 件）",
        left.len()
    );
    for (title, items) in [
        (title, left),
        ("これから PR を確かめるキュー".into(), unchecked),
    ] {
        if !items.is_empty() {
            lines.push(title);
        }
        for left in items {
            let pr = left.pr.map(|pr| format!("#{pr}")).unwrap_or_default();
            let since = left
                .since
                .map(|at| format!("（{} から）", short(at, offset_secs)))
                .unwrap_or_default();
            lines.push(format!("  - {}{pr} {}{since}", left.repo, left.detail));
            lines.push(format!("    {}", left.note));
        }
    }
    if !status.withdrawn.is_empty() {
        lines.push(format!(
            "停止中に外したもの（{} 件）",
            status.withdrawn.len()
        ));
        for w in &status.withdrawn {
            lines.push(format!("  - {}#{} {}", w.repo, w.pr, w.detail));
        }
    }
    if !status.late_auto_merge.is_empty() {
        lines.push("遅れて自動マージが入り得る PR".into());
        for late in &status.late_auto_merge {
            lines.push(format!("  - {}#{} {}", late.repo, late.pr, late.detail));
        }
    }
    lines.extend(status.condition_texts());
    lines.extend(status.unknown_boots_text());
    lines
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use deck_api::{
        ApiError, BotClosingView, BotHandoffMode, BotHandoffView, BotNotWithdrawnView, BotScope,
        BotScopeKind, Timestamp,
    };

    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    fn status(phase: BotPhase, revision: i64) -> BotControlStatus {
        BotControlStatus {
            phase,
            revision,
            generation: 2,
            reason: None,
            note: Some("PR を手で直す".into()),
            origin: Some("web".into()),
            actor: Some("owner:deck".into()),
            since: Timestamp::from_unix_secs(1_797_087_600),
            handoff_mode: None,
            handoffs: vec![],
            unresolved: vec![],
            exclusions: vec![],
            conditions: vec![],
            prior_boots: None,
            withdrawn: vec![],
            late_auto_merge: vec![],
            not_withdrawn: vec![],
            external_work_ready: false,
            cancelled_unconfirmed: false,
            overlong: false,
            checked_at: Timestamp::from_unix_secs(1_797_087_600).unwrap(),
            read_only: None,
        }
    }

    fn whole_deck() -> BotScope {
        BotScope {
            kind: BotScopeKind::InstanceAll,
            repo: None,
            partition: None,
        }
    }

    fn item(code: &str) -> BotUnresolvedView {
        BotUnresolvedView {
            code: code.into(),
            target: "run-1".into(),
            scope: whole_deck(),
            detail: "まだ動いている".into(),
            item_id: Some("item-1".into()),
            origin_generation: Some(1),
            blocks_pause: None,
            sessions: vec![],
            outside: vec![],
            closing: None,
        }
    }

    fn fenced() -> CliError {
        CliError::Api(ApiError::new(
            ApiErrorKind::Conflict,
            "bot_pause_fenced: expected_revision が古い",
        ))
    }

    /// 順に読まれる状態と、送った要求への答えで `change_bot` を動かす。送った要求も返す。
    fn drive(
        op: BotOperation,
        reads: Vec<BotControlStatus>,
        answers: Vec<Result<BotControlStatus, CliError>>,
    ) -> (Result<BotControlStatus, CliError>, Vec<BotControlCommand>) {
        let reads = RefCell::new(reads.into_iter());
        let answers = RefCell::new(answers.into_iter());
        let sent = RefCell::new(Vec::new());
        let mut n = 0;
        let result = change_bot(
            op,
            None,
            || Ok(reads.borrow_mut().next().expect("読みすぎ")),
            |command| {
                sent.borrow_mut().push(command.clone());
                let answer = answers.borrow_mut().next().expect("送りすぎ");
                answer.map(|status| BotControlResponse {
                    status,
                    issued_id: None,
                    issued_token: None,
                })
            },
            |_| true,
            || {
                n += 1;
                format!("cli-{n}")
            },
        );
        (result, sent.into_inner())
    }

    fn why(result: Result<BotControlStatus, CliError>) -> String {
        match result {
            Err(CliError::Rejected(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_reads_each_action() {
        let parse = |line: &str| parse_bot(&words(line), None);
        assert_eq!(parse("bot").unwrap().action, BotAction::Status);
        assert!(parse("bot status --json").unwrap().json);
        assert_eq!(
            parse("bot pause --json --yes --note 手で直す").unwrap(),
            BotCommand {
                action: BotAction::Change {
                    op: BotOperation::Pause,
                    note: Some("手で直す".into()),
                    yes: true,
                },
                json: true,
                server: endpoint(None),
            }
        );
        assert_eq!(
            parse("bot release item-1 --evidence 終わったのを見た --json")
                .unwrap()
                .action,
            BotAction::Release {
                item: "item-1".into(),
                evidence: "終わったのを見た".into(),
            }
        );
        let err = |line: &str| match parse(line) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("bot resume --note x").contains("知らない指定 --note"));
        assert!(err("bot status --yes").contains("--yes"));
        assert!(err("bot release --evidence x").contains("保護の ID がない"));
        assert!(err("bot release item-1").contains("--evidence"));
        assert!(err("bot kill").contains("知らない操作"));
    }

    #[test]
    fn a_pause_is_sent_once_with_the_revision_that_was_read() {
        let (result, sent) = drive(
            BotOperation::Pause,
            vec![status(BotPhase::Running, 5)],
            vec![Ok(status(BotPhase::Pausing, 6))],
        );
        assert_eq!(result.unwrap().phase, BotPhase::Pausing);
        let [sent] = <[_; 1]>::try_from(sent).unwrap();
        assert_eq!(sent.expected_revision, 5);
        assert_eq!(sent.handoff_mode, Some(BotHandoffMode::Without));
    }

    #[test]
    fn a_stale_revision_is_resent_once_with_a_new_id() {
        let (result, sent) = drive(
            BotOperation::CancelPause,
            vec![status(BotPhase::Pausing, 5), status(BotPhase::Pausing, 6)],
            vec![Err(fenced()), Ok(status(BotPhase::Running, 7))],
        );
        assert!(result.is_ok());
        assert_eq!(sent[1].expected_revision, 6);
        assert_ne!(sent[0].request_id, sent[1].request_id);

        let (result, sent) = drive(
            BotOperation::CancelPause,
            vec![
                status(BotPhase::Pausing, 5),
                status(BotPhase::Pausing, 6),
                status(BotPhase::Pausing, 7),
            ],
            vec![Err(fenced()), Err(fenced())],
        );
        assert!(why(result).contains("続けて変わっている"));
        assert_eq!(sent.len(), 2);
    }

    #[test]
    fn a_cancel_that_would_hold_more_than_shown_is_not_resent() {
        let mut wider = status(BotPhase::Pausing, 6);
        wider.unresolved = vec![item("bot_pause_stop_evidence_timeout")];
        let (result, sent) = drive(
            BotOperation::CancelPause,
            vec![status(BotPhase::Pausing, 5), wider],
            vec![Err(fenced())],
        );
        assert!(why(result).contains("範囲が広がった"));
        assert_eq!(sent.len(), 1);
    }

    #[test]
    fn someone_elses_change_stops_the_resend_and_is_told() {
        let (result, sent) = drive(
            BotOperation::Pause,
            vec![status(BotPhase::Running, 5), status(BotPhase::Pausing, 6)],
            vec![Err(fenced())],
        );
        let why = why(result);
        assert!(why.contains("ほかの操作が先"), "{why}");
        assert!(why.contains("止めています"), "{why}");
        assert_eq!(sent.len(), 1);
    }

    #[test]
    fn an_operation_that_does_not_fit_the_phase_is_not_sent() {
        let refuse = |op, status| why(drive(op, vec![status], vec![]).0);
        assert!(
            refuse(BotOperation::Resume, status(BotPhase::Running, 1)).contains("動いています")
        );
        let mut handed = status(BotPhase::Paused, 1);
        handed.handoffs = vec![BotHandoffView {
            handoff_id: "handoff-1".into(),
            scope: whole_deck(),
            state: "active".into(),
        }];
        assert!(refuse(BotOperation::Resume, handed).contains("解放されていない"));
    }

    #[test]
    fn declining_the_question_sends_nothing() {
        let result = change_bot(
            BotOperation::Pause,
            None,
            || Ok(status(BotPhase::Running, 1)),
            |_| panic!("送ってはいけない"),
            |text| {
                assert!(text.contains("止まるもの：\n"), "{text}");
                assert!(text.ends_with("bot を止めますか [y/N] "), "{text}");
                false
            },
            String::new,
        );
        assert!(why(result).contains("送らなかった"));
    }

    #[test]
    fn a_release_takes_the_generation_of_the_item() {
        let mut held = status(BotPhase::Running, 9);
        held.unresolved = vec![item("bot_pause_manual_hold_required")];
        let command = bot_release_command(&held, "item-1", "見た".into(), "r".into()).unwrap();
        assert_eq!(command.stop_generation, Some(1));
        assert_eq!(command.expected_revision, 9);
        assert!(bot_release_command(&held, "item-9", "見た".into(), "r".into()).is_err());
    }

    #[test]
    fn the_lines_tell_who_and_what_is_left() {
        const JST: i32 = 9 * 3600;
        let mut pausing = status(BotPhase::Pausing, 3);
        pausing.unresolved = vec![item("bot_pause_stop_evidence_timeout")];
        assert_eq!(
            bot_lines(&pausing, JST),
            [
                "bot を止めています",
                "止めたのは 12/13 00:00、画面 から",
                "止まるのは bot だけです。あなたは、画面から作業を始めたり、自分の会話を続けたりできます。",
                "メモ：PR を手で直す",
                "停止中になるのを妨げているもの（1 件）",
                "  - まだ動いている作業がある（Deck 全体）",
                "    終わったと確かめられれば、自動で停止中になります。",
            ]
        );
        assert_eq!(
            bot_lines(&status(BotPhase::Running, 1), JST),
            ["bot は動いています"]
        );
        // 結果の分からない書き込みは、止めている途中でも、どこで閉じるかを出す。
        pausing.unresolved = vec![BotUnresolvedView {
            closing: Some(BotClosingView {
                operation_id: "op-1".into(),
                risk: "遅れて届くことがある".into(),
                not_before: Timestamp::from_unix_secs(1_797_087_600).unwrap(),
                seen: None,
            }),
            ..item("bot_pause_handoff_unresolved")
        }];
        let lines = bot_lines(&pausing, JST).join("\n");
        assert!(
            lines.contains("解き方：") && lines.contains("確かめてから閉じます"),
            "{lines}"
        );
        assert!(
            lines.contains("閉じるのは、画面の「bot の一時停止」から"),
            "{lines}"
        );
        let mut held = status(BotPhase::Running, 1);
        held.unresolved = vec![item("bot_pause_manual_hold_required")];
        let lines = bot_lines(&held, JST).join("\n");
        assert!(lines.contains("残っている保護（1 件）"), "{lines}");
        assert!(lines.contains("deck-cli bot release item-1"), "{lines}");
    }
    #[test]
    fn the_lines_tell_which_prs_may_still_be_merged_apart_from_the_ones_not_checked_yet() {
        let mut paused = status(BotPhase::Paused, 3);
        paused.note = None;
        let left = |pr, since| BotNotWithdrawnView {
            repo: "example/a".into(),
            pr,
            detail: "外せていない".into(),
            note: "Draft に戻す".into(),
            since,
        };
        let since = Timestamp::from_unix_secs(1_797_087_600);
        paused.not_withdrawn = vec![left(None, None), left(None, since), left(Some(7), since)];
        assert_eq!(
            bot_lines(&paused, 9 * 3600)[3..],
            [
                "merge を止められていないかもしれない PR（2 件）",
                "  - example/a 外せていない（12/13 00:00 から）",
                "    Draft に戻す",
                "  - example/a#7 外せていない（12/13 00:00 から）",
                "    Draft に戻す",
                "これから PR を確かめるキュー",
                "  - example/a 外せていない",
                "    Draft に戻す",
            ]
        );
    }
}
