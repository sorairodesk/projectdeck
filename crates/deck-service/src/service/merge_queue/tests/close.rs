//! 結果の分からない書き込みを所有者が確かめて閉じる口と、終わった記録を消す条件（#1186）の試験。

use deck_api::{BotControlCommand, BotControlResponse, BotPhase};
use deck_sources::PrCommit;
use serde_json::json;

use super::ledger::*;
use super::*;
use crate::service::bot_control::ledger::{
    AttemptState, IssuanceKind, IssuanceRow, IssuanceState, RequestEnd,
};
use crate::service::bot_control::{
    BotActor, IssueResult, IssueTarget, Tracked, WriteOp, WriteTarget,
};

const DAY: i64 = 24 * 60 * 60;

/// `resolve_handoff` を送る。`extra` の欄を足すか、置き換える。
fn handoff(
    h: &Harness,
    operation: &str,
    extra: serde_json::Value,
) -> Result<BotControlResponse, ApiError> {
    let revision = h.service.bot_status().unwrap().revision;
    let mut body = json!({
        "op": "resolve_handoff",
        "request_id": h.key().0,
        "expected_revision": revision,
        "operation_id": operation,
    });
    let fields = extra.as_object().unwrap().clone();
    body.as_object_mut().unwrap().extend(fields);
    let command: BotControlCommand = serde_json::from_value(body).unwrap();
    let owner = BotActor::Owner("test".into());
    h.service.bot_command(&owner, "test", command)
}

/// 見る。妨げている項目の説明を返す。
fn look(h: &Harness, operation: &str) -> String {
    let status = handoff(h, operation, json!({})).unwrap().status;
    let shown: Vec<String> = status.unresolved.iter().map(item_text).collect();
    shown.join("\n")
}

/// 項目の説明と、確かめて閉じるために見せるもの。
fn item_text(item: &BotUnresolvedView) -> String {
    let closing = item.closing.as_ref();
    let seen = closing.and_then(|c| c.seen.as_ref());
    format!(
        "{}。{}。{}",
        item.detail,
        seen.map_or_else(String::new, |s| match s.failed {
            true => format!("読めなかった：{}", s.text),
            false => format!("見た今の状態：{}", s.text),
        }),
        closing.map_or("", |c| c.risk.as_str())
    )
}

fn close(h: &Harness, operation: &str) -> Result<BotControlResponse, ApiError> {
    let extra = json!({ "confirm": true, "evidence_ref": "GitHub の画面で見た" });
    handoff(h, operation, extra)
}

/// 閉じるのを断られた理由。
fn refused(h: &Harness, operation: &str) -> String {
    let error = close(h, operation).unwrap_err();
    assert_ne!(error.kind, ApiErrorKind::Internal, "{error:?}");
    error.message
}

fn by_id(h: &Harness, operation: &str) -> IssuanceRow {
    let mut rows = h.service.bot_test_rows();
    rows.retain(|row| row.operation_id == operation);
    rows.pop().unwrap()
}

fn put(h: &Harness, row: &IssuanceRow) {
    let body = serde_json::to_string(row).unwrap();
    h.service.bot_test_put_row(&row.operation_id, body);
}

/// 衝突のラベルを付ける操作を時間切れにし、その行の操作 ID を返す。
fn lost_label(h: &Harness, number: u32) -> String {
    let repo = repo();
    let target = target(h, &repo, number);
    let op = WriteOp::ConflictLabel { add: true };
    let sent = h
        .service
        .bot_tracked_write(op, &target, || Err::<(), _>(timeout()));
    assert!(matches!(sent, Tracked::Indeterminate(_)));
    let rows = rows(h, "conflict-label:+");
    let row = rows.iter().find(|row| row.pr == Some(number));
    row.unwrap().operation_id.clone()
}

/// 同じラベルを送り直し、また時間切れにする。
fn resend(service: &Service) {
    let repo = repo();
    let target = WriteTarget {
        repo: &repo,
        pr: 1,
        head: "h1",
        base: "develop",
        permit: service.bot_generation(),
        follow_up: false,
    };
    let op = WriteOp::ConflictLabel { add: true };
    let sent = service.bot_tracked_write(op, &target, || Err::<(), _>(timeout()));
    assert!(matches!(sent, Tracked::Indeterminate(_)));
}

/// 見てから閉じるまでに送り直したら、見直すまで閉じない。見ている間・閉じる前に読んでいる間でも同じ。
#[test]
fn a_write_sent_again_must_be_looked_at_again() {
    for during in ["", "observed:look", "observed:close"] {
        let h = harness();
        h.open_pr(1);
        let id = lost_label(&h, 1);
        h.wait(300);
        if during == "observed:look" {
            h.service.bot_test_run_at(during, resend);
        }
        look(&h, &id);
        match during {
            "" => resend(&h.service),
            "observed:look" => assert_eq!(by_id(&h, &id).seen, None),
            _ => {
                h.service.bot_test_run_at(during, resend);
                assert!(refused(&h, &id).contains("変わった"));
            }
        }
        assert_eq!(by_id(&h, &id).attempts.len(), 2, "{during}");
        h.wait(300);
        assert!(
            refused(&h, &id).contains("もう一度、今の状態を見てから"),
            "{during}"
        );
        look(&h, &id);
        close(&h, &id).unwrap();
    }
}

/// 結果の分からないラベルが残っても、所有者が今の状態を見て閉じれば、停止済みになる。
#[test]
fn the_owner_closes_a_label_whose_result_is_unknown() {
    let h = harness();
    h.open_pr(1);
    h.label(1, &["b", "a"]);
    let id = lost_label(&h, 1);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    let blocked = h.service.bot_status().unwrap().unresolved;
    assert_eq!(blocked[0].target, id);
    assert!(blocked[0].detail.contains("所有者が"), "{blocked:?}");

    // 見ていないか、送ってから5分たっていなければ閉じない。
    assert!(refused(&h, &id).contains("5分たっていない"));
    h.wait(300);
    assert!(refused(&h, &id).contains("もう一度、今の状態を見てから"));
    let shown = look(&h, &id);
    for part in [
        "開いている",
        "h1",
        "ラベル：a、b",
        "遅れて届くと、ラベルが変わる",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // 停止の進行が説明を書き直しても、見せた状態は残る。
    assert_eq!(drive_later(&h), BotPhase::Pausing);
    let shown = h.service.bot_status().unwrap().unresolved;
    assert!(item_text(&shown[0]).contains("ラベル：a、b"), "{shown:?}");
    // 画面が、閉じられる間を出せる。
    let closing = shown[0].closing.as_ref().unwrap();
    assert_eq!(closing.operation_id, id);
    let seen = closing.seen.as_ref().unwrap();
    assert_eq!(seen.at.secs_until(seen.until), 600);
    assert_eq!(
        by_id(&h, &id).last_sent().secs_until(closing.not_before),
        300
    );

    // 何を確かめたかがないと断る。状態が変わっていたら、見直しから。
    let nothing = handoff(&h, &id, json!({ "confirm": true, "evidence_ref": " " }));
    assert_eq!(nothing.unwrap_err().kind, ApiErrorKind::Invalid);
    h.label(1, &["a"]);
    assert!(refused(&h, &id).contains("見せたときと違う"));
    look(&h, &id);
    // 見てから10分を過ぎたら、見直しから。
    h.wait(601);
    assert!(refused(&h, &id).contains("もう一度、今の状態を見てから"));
    look(&h, &id);
    let closed = close(&h, &id).unwrap();
    assert!(closed.status.unresolved.is_empty(), "{closed:?}");
    let row = by_id(&h, &id);
    assert_eq!(row.state, IssuanceState::Settled);
    assert_eq!(states(&row), [AttemptState::Closed]);
    let evidence = row.evidence.unwrap();
    assert!(evidence.contains("GitHub の画面で見た"), "{evidence}");
    assert!(evidence.contains("ラベル：a"), "{evidence}");
    assert_eq!(drive(&h), BotPhase::Paused);
    assert!(refused(&h, &id).contains("もう終わっている"));
}

/// 停止を取り消したあとに残る保護も、所有者が閉じれば外れる。
#[test]
fn closing_releases_the_repository_held_after_a_cancelled_pause() {
    let h = harness();
    h.open_pr(1);
    let id = lost_label(&h, 1);
    pause(&h);
    drive(&h);
    cancel(&h);
    assert!(!h.service.bot_repo_writable(&repo()));
    h.wait(300);
    look(&h, &id);
    assert!(
        !h.service.bot_repo_writable(&repo()),
        "見ただけでは外さない"
    );
    close(&h, &id).unwrap();
    assert!(h.service.bot_repo_writable(&repo()));
}

/// 今の状態を読めなければ閉じない。
#[test]
fn a_state_that_cannot_be_read_closes_nothing() {
    let h = harness();
    let id = lost_label(&h, 1);
    h.wait(300);
    // PR #1 は GitHub にない。
    let shown = look(&h, &id);
    assert!(shown.contains("読めなかった"), "{shown}");
    assert!(refused(&h, &id).contains("もう一度、今の状態を見てから"));
    h.open_pr(1);
    look(&h, &id);
    h.github.repo.lock().unwrap().prs.clear();
    assert!(refused(&h, &id).contains("読めないので閉じられない"));
    assert!(by_id(&h, &id).state.open());
}

/// 停止済みになってから、終わった行をもう1度見ても、再開できる。
#[test]
fn looking_at_a_finished_row_while_paused_does_not_block_the_resume() {
    let h = harness();
    h.open_pr(1);
    let id = lost_label(&h, 1);
    h.wait(300);
    look(&h, &id);
    close(&h, &id).unwrap();
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Paused);
    assert_eq!(look(&h, &id), "");
    resume(&h);
    assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Running);
}

/// 最初の送信が試行として並んでいない行（`queue` ラベルを付ける操作と Ready 化）も閉じられる。
#[test]
fn a_label_or_a_ready_sent_once_can_be_closed() {
    for kind in [IssuanceKind::LabelAdd, IssuanceKind::MarkReady] {
        let h = harness();
        h.open_pr(1);
        let target = IssueTarget {
            kind,
            repo: Some("example/project-deck"),
            pr: 1,
            head_sha: "h1",
            label: (kind == IssuanceKind::LabelAdd).then_some("queue"),
            entry_id: None,
        };
        let ticket = h.service.bot_issue_begin(&target).unwrap();
        let id = ticket.operation_id.clone();
        h.wait(300);
        assert!(refused(&h, &id).contains("送信中"));
        let lost = IssueResult::Indeterminate("timeout".into());
        h.service.bot_issue_finish(&ticket, lost);
        pause(&h);
        assert_eq!(drive(&h), BotPhase::Pausing);
        let shown = look(&h, &id);
        let risk = match kind {
            IssuanceKind::LabelAdd => "merge され得る",
            _ => "Ready になる",
        };
        assert!(shown.contains(risk), "{shown}");
        close(&h, &id).unwrap();
        let row = by_id(&h, &id);
        assert_eq!(row.state, IssuanceState::Settled, "{kind:?}");
        assert_eq!(drive(&h), BotPhase::Paused, "{kind:?}");
    }
}

/// 「Update branch」を閉じて同じ head に送り直しても、次の結果は自分のコミットで閉じられる。
#[test]
fn an_update_sent_again_after_a_close_is_still_recognized() {
    let h = catching_up(&[1]);
    h.github.repo.lock().unwrap().fail_update = Some(timeout());
    h.tick();
    h.github.repo.lock().unwrap().fail_update = None;
    let id = row(&h, "update-branch").operation_id;
    h.wait(300);
    look(&h, &id);
    close(&h, &id).unwrap();
    restart(&h);
    h.tick();
    assert_eq!(updates(&h).len(), 2, "同じ head に送り直せる");
    {
        let mut repo = h.github.repo.lock().unwrap();
        repo.descendants.insert(("d9".into(), "develop".into()));
        repo.viewer = "deck-user".into();
        let commit = PrCommit {
            sha: "c1".into(),
            parents: vec!["h1".into(), "d9".into()],
            author: Some("deck-user".into()),
            committer: Some("web-flow".into()),
            committed_at: h.service.clock.now(),
        };
        repo.commits.insert(1, vec![commit]);
    }
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Paused);
}

/// テストの案の Issue を「できていない」と閉じると、1時間後の質問を待たずに作り直す。前の分が遅れて現れても、
/// 作り直した分の結果とは取り違えない。
#[test]
fn a_closed_issue_creation_is_made_again_with_a_new_mark() {
    let h = adopting();
    fault(&h, Some(timeout()), true, true);
    h.tick();
    let request = "test-ideas:example:project-deck:1";
    let before = request_row(&h, request);
    let id = before.operation_id.clone();
    h.wait(1800);
    look(&h, &id);
    assert!(refused(&h, &id).contains("60分たっていない"));
    h.wait(1800);
    // 1時間たつと「もう1度作る／やめる」も聞いている。
    h.tick();
    let open = |h: &Harness| questions(h).len();
    assert_eq!(open(&h), 1);
    let shown = look(&h, &id);
    assert!(shown.contains("見つからない"), "{shown}");
    assert!(shown.contains("すぐ作り直す"), "{shown}");
    close(&h, &id).unwrap();
    let row = request_row(&h, request);
    assert_eq!(row.state, IssuanceState::NotSent);
    assert_ne!(row.marker, before.marker);
    assert!(row.evidence.unwrap().contains(&before.marker.unwrap()));

    // 次の回に作り直す。その結果も分からず、前の分だけが遅れて現れる。
    fault(&h, Some(timeout()), false, true);
    h.tick();
    assert_eq!((sends(&h), open(&h)), (2, 0));
    fault(&h, None, false, false);
    pause(&h);
    assert_eq!(drive_later(&h), BotPhase::Pausing, "前の分では閉じない");
    assert_eq!(request_row(&h, request).issue, None);
}

/// 「もう1度作る／やめる」が開くまで進め、停止して、質問に答えてから（`answer`）閉じ、再開する。
fn closed_while_asking(answer: Option<u32>) -> Harness {
    let h = adopting();
    fault(&h, Some(timeout()), true, true);
    h.tick();
    h.wait(3600);
    h.tick();
    let asked = questions(&h);
    assert_eq!(asked.len(), 1);
    pause(&h);
    drive(&h);
    if let Some(option) = answer {
        choose(&h, &asked[0].id, option);
    }
    let id = request_row(&h, "test-ideas:example:project-deck:1").operation_id;
    look(&h, &id);
    close(&h, &id).unwrap();
    assert_eq!(drive_later(&h), BotPhase::Paused);
    resume(&h);
    h
}

fn questions(h: &Harness) -> Vec<AttentionItem> {
    let mut open = lock(&h.service.inner).store.state().unwrap().open_attention;
    open.retain(|item| item.id.0.starts_with("test-ideas-again:"));
    open
}

/// 「やめる」と答えてから閉じたら、作らずに終える。
#[test]
fn a_declined_issue_is_not_made_after_the_close() {
    let h = closed_while_asking(Some(1));
    for _ in 0..5 {
        h.tick();
    }
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 0));
    let row = request_row(&h, "test-ideas:example:project-deck:1");
    assert_eq!(row.end, Some(RequestEnd::Unneeded));
}

/// 作り直した結果もまた分からなければ、前の質問や答えを当てはめず、1時間後に改めて聞く。
#[test]
fn a_second_unknown_creation_is_asked_about_anew() {
    for answer in [None, Some(0)] {
        let h = closed_while_asking(answer);
        for _ in 0..5 {
            h.tick();
        }
        assert_eq!(sends(&h), 2, "{answer:?}");
        assert!(questions(&h).is_empty(), "{answer:?}");
        h.wait(3600);
        h.tick();
        let asked = questions(&h);
        assert_eq!((sends(&h), asked.len()), (2, 1), "{answer:?}");
        h.tick();
        assert_eq!(questions(&h).len(), 1, "開いたまま残る");
        let marks = |h: &Harness| request_row(h, "test-ideas:example:project-deck:1").evidence;
        let first = marks(&h).unwrap();
        // もう1度閉じても、前の目印は証拠に残る。
        pause(&h);
        drive(&h);
        choose(&h, &asked[0].id, 1);
        let id = request_row(&h, "test-ideas:example:project-deck:1").operation_id;
        look(&h, &id);
        close(&h, &id).unwrap();
        let both = marks(&h).unwrap();
        let kept = both.starts_with(&first) && both.len() > first.len();
        assert!(kept, "{both}");
        // 2回目の質問への「やめる」も、閉じたあとに効く。
        assert_eq!(drive_later(&h), BotPhase::Paused);
        resume(&h);
        for _ in 0..5 {
            h.tick();
        }
        assert_eq!((sends(&h), idea_tracks(&h)), (2, 0), "{answer:?}");
    }
}

/// 閉じたあと、作り直す前に前の Issue が現れたら、それを使う。
#[test]
fn an_issue_that_arrives_right_after_the_close_is_used() {
    let h = adopting();
    fault(&h, Some(timeout()), true, true);
    h.tick();
    let id = request_row(&h, "test-ideas:example:project-deck:1").operation_id;
    h.wait(3600);
    look(&h, &id);
    close(&h, &id).unwrap();
    fault(&h, None, false, false);
    h.tick();
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 1));
}

/// 待つ案のない Issue の要求は、閉じたら「要らなくなった」で終わる（前の版に戻せなくなる理由を残さない）。
#[test]
fn a_closed_request_nobody_waits_for_ends() {
    let h = harness();
    fault(&h, Some(timeout()), false, false);
    assert!(create_now(&h, "a").is_err());
    let id = request_row(&h, "a").operation_id;
    h.wait(3600);
    look(&h, &id);
    close(&h, &id).unwrap();
    let row = request_row(&h, "a");
    assert_eq!(row.end, Some(RequestEnd::Unneeded));
    assert_eq!(row.state, IssuanceState::Settled);
}

/// 照合で終わりが確かめられたら、所有者が閉じたことにはせず、ふつうに終える。
#[test]
fn a_close_that_finds_the_result_records_the_result() {
    let h = harness();
    fault(&h, Some(timeout()), true, true);
    assert!(create_now(&h, "a").is_err());
    let id = request_row(&h, "a").operation_id;
    h.wait(3600);
    look(&h, &id);
    fault(&h, None, false, false);
    close(&h, &id).unwrap();
    let row = request_row(&h, "a");
    assert_eq!(row.issue, Some(FIRST_ISSUE as u32));
    assert_eq!(states(&row), [AttemptState::Closed]);
    assert!(!row.evidence.unwrap().contains("所有者"));
}

/// 回収で送った子の行は、元の行と一緒に閉じる。元の行だけが終わっていても、元の ID で閉じられる。
#[test]
fn the_child_of_a_recovery_is_closed_with_its_parent() {
    // 元の行は、開いている・終わった・「ラベルは残るが無害」と回収した。
    let parents = [
        IssuanceState::Unresolved,
        IssuanceState::Settled,
        IssuanceState::RetainedInert,
    ];
    for parent_state in parents {
        let h = harness();
        h.open_pr(1);
        let id = lost_label(&h, 1);
        let parent = by_id(&h, &id);
        let child = |id: &str, kind: IssuanceKind| IssuanceRow {
            operation_id: id.into(),
            parent_operation_id: Some(parent.operation_id.clone()),
            kind,
            operation: None,
            attempts: vec![],
            ..parent.clone()
        };
        put(&h, &child("child", IssuanceKind::LabelRemove));
        if parent_state != IssuanceState::Unresolved {
            let mut done = parent.clone();
            done.close_attempts("x");
            done.refresh(h.service.clock.now());
            done.state = parent_state;
            put(&h, &done);
        }
        h.wait(300);
        pause(&h);
        assert_eq!(drive(&h), BotPhase::Pausing);
        let error = handoff(&h, "child", json!({})).unwrap_err();
        assert!(error.message.contains(&id), "{error:?}");
        let shown = look(&h, &id);
        assert!(shown.contains("見た今の状態"), "{shown}");
        put(&h, &child("run", IssuanceKind::RunCancel));
        assert!(refused(&h, &id).contains("run の取り消し"));
        let mut ended = child("run", IssuanceKind::RunCancel);
        ended.state = IssuanceState::RecoveredLabelAbsent;
        put(&h, &ended);
        close(&h, &id).unwrap();
        assert_eq!(by_id(&h, "child").state, IssuanceState::Settled);
        assert_eq!(drive(&h), BotPhase::Paused, "{parent_state:?}");
    }
}

/// 知らない種類の行と、停止を妨げない外す操作は、閉じない。回収の承認と一緒にも送れない。
#[test]
fn unknown_kinds_withdrawals_and_mixed_requests_are_refused() {
    let h = harness();
    h.open_pr(1);
    let id = lost_label(&h, 1);
    let row = by_id(&h, &id);
    let mut later = serde_json::to_value(&row).unwrap();
    later["operation_id"] = "later".into();
    later["kind"] = "later".into();
    h.service.bot_test_put_row("later", later.to_string());
    let mut off = row.clone();
    off.operation_id = "off".into();
    off.operation = Some("auto-merge:off".into());
    put(&h, &off);
    h.wait(300);
    for (id, why) in [("later", "知らない種類"), ("off", "閉じなくてよい")] {
        look(&h, id);
        assert!(refused(&h, id).contains(why), "{id}");
    }
    let mixed = json!({ "confirm": true, "evidence_ref": "x", "approval_id": "a" });
    let mixed = handoff(&h, &id, mixed).unwrap_err();
    assert_eq!(mixed.kind, ApiErrorKind::Invalid);
}

// ---- 記録を消す条件 ----

fn ids(h: &Harness) -> Vec<String> {
    let mut ids: Vec<_> = h.service.bot_test_rows().into_iter().collect();
    ids.sort_by(|a, b| a.operation_id.cmp(&b.operation_id));
    ids.into_iter().map(|row| row.operation_id).collect()
}

/// 終わった行 `id`（PR `pr`）。
fn finished(h: &Harness, id: &str, pr: u32, extra: serde_json::Value) {
    let now = h.service.clock.now();
    let mut row = json!({
        "operation_id": id, "kind": "maintenance", "operation": "auto-merge:on", "generation": 1,
        "repo": "example/project-deck", "pr": pr, "fingerprint": id, "state": "settled",
        "attempts": [{ "generation": 1, "state": "applied", "at": now }],
        "created_at": now, "updated_at": now,
    });
    let extra = extra.as_object().unwrap().clone();
    row.as_object_mut().unwrap().extend(extra);
    let row: IssuanceRow = serde_json::from_value(row).unwrap();
    put(h, &row);
}

/// 終わった行は30日残し、要らないと分かるものだけを消す。
#[test]
fn a_finished_row_is_forgotten_after_thirty_days_unless_something_needs_it() {
    let h = harness();
    h.open_pr(1);
    let waiting = h.enqueue(1).id.0;
    // 送った結果の分からない行のある PR（#2）では、ほかの行も残す。
    let open = lost_label(&h, 2);
    finished(&h, "a-plain", 3, json!({}));
    finished(&h, "b-same-pr", 2, json!({}));
    let off = |entry: &str| json!({ "operation": "queue-label:-", "entry_id": entry });
    finished(&h, "c-waiting-entry", 4, off(&waiting));
    finished(&h, "d-old-entry", 4, off("gone"));
    finished(&h, "e-follow-up", 5, json!({ "follow_up": true }));
    finished(&h, "f-parent", 6, json!({}));
    let child = json!({ "parent_operation_id": "f-parent", "state": "unresolved", "pr": null });
    finished(&h, "g-open-child", 6, child);
    finished(&h, "h-inert", 7, json!({ "state": "retained_inert" }));
    let later = h.service.clock.now();
    let later = at(later.unix_secs() + 2 * DAY);
    finished(&h, "i-newer", 8, json!({ "updated_at": later }));
    let request =
        json!({ "kind": "issue_create", "pr": null, "request": "bot-idea:x", "issue": 9 });
    finished(&h, "j-issue", 0, request);
    let still = json!([{ "generation": 1, "state": "indeterminate", "at": later }]);
    finished(&h, "k-open-attempt", 9, json!({ "attempts": still }));
    let unknown = json!({
        "operation_id": "l-later", "kind": "later", "generation": 1, "fingerprint": "l",
        "state": "settled", "created_at": at(0), "updated_at": at(0),
    });
    h.service.bot_test_put_row("l-later", unknown.to_string());

    h.wait(30 * DAY - 1);
    h.service.bot_hourly().unwrap();
    assert_eq!(ids(&h).len(), 13, "30日たつまでは消さない");
    h.wait(1);
    pause(&h);
    h.service.bot_hourly().unwrap();
    assert_eq!(ids(&h).len(), 13, "停止の途中は消さない");
    cancel(&h);
    h.service.bot_hourly().unwrap();
    let mut left = vec![
        "b-same-pr".to_string(),
        "c-waiting-entry".into(),
        "e-follow-up".into(),
        "f-parent".into(),
        "g-open-child".into(),
        "h-inert".into(),
        "i-newer".into(),
        "k-open-attempt".into(),
        "l-later".into(),
        open,
    ];
    left.sort();
    assert_eq!(ids(&h), left);
    h.wait(2 * DAY);
    h.service.bot_hourly().unwrap();
    assert!(!ids(&h).contains(&"i-newer".to_string()));
}

/// 解けていない項目（と、それによる保護）が指している行は、終わっていても残す。
#[test]
fn a_row_an_active_hold_points_to_is_kept() {
    let h = harness();
    h.open_pr(1);
    let id = lost_label(&h, 1);
    pause(&h);
    drive(&h);
    cancel(&h);
    let mut row = by_id(&h, &id);
    row.close_attempts("x");
    row.state = IssuanceState::RecoveredLabelAbsent;
    put(&h, &row);
    h.wait(30 * DAY);
    h.service.bot_hourly().unwrap();
    assert!(!h.service.bot_repo_writable(&repo()));
    assert_eq!(ids(&h), [id]);
}

/// 採用が続いている案の Issue の要求は、30日を過ぎても消さない（消すと作り直す）。
#[test]
fn a_request_an_adoption_still_uses_is_kept() {
    let h = adopting();
    fault(&h, Some(no_gh()), false, false);
    h.tick();
    let request = "test-ideas:example:project-deck:1";
    assert_eq!(request_row(&h, request).state, IssuanceState::NotSent);
    h.wait(40 * DAY);
    h.service.bot_hourly().unwrap();
    request_row(&h, request);
}

/// 見せた状態を行に残しても、行を変えた時刻は動かさない。
#[test]
fn looking_does_not_make_the_row_newer() {
    let h = harness();
    h.open_pr(1);
    let id = lost_label(&h, 1);
    look(&h, &id);
    let changed = by_id(&h, &id).updated_at;
    h.wait(60);
    look(&h, &id);
    let row = by_id(&h, &id);
    assert_eq!(row.updated_at, changed);
    assert_eq!(row.seen.unwrap().at, h.service.clock.now());
}
