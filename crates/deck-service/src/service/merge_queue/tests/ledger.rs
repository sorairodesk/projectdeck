//! 定期の処理の書き込みと外部発行台帳（#773）の試験。停止は本物の `pause` を境界に差し込み、GitHub の失敗は
//! 偽の口で決める（反映されたか・されなかったかも決められる）。

use deck_api::{BotOperation, BotPhase, RepoRef};
use deck_sources::fake::FakeWriteFailure;
use deck_sources::{PrCommit, SourceError};

use super::*;
use crate::service::bot_control::ledger::{
    AttemptState, IssuanceKind, IssuanceRow, IssuanceState, RequestEnd,
};
use crate::service::bot_control::{
    NewIssue, NotCreated, ToolSet, ToolTarget, Tracked, Withdraw, WriteOp, WriteTarget,
};

// ---- 道具 ----

/// 送ったが結果が分からない失敗。
pub(super) fn timeout() -> SourceError {
    SourceError::Failed("timeout".into())
}

/// `gh` を起こせなかった失敗（反映されない）。
pub(super) fn no_gh() -> SourceError {
    SourceError::Unavailable("gh を起こせない".into())
}

/// `write` で始まる書き込みを失敗させる。
pub(super) fn fail(h: &Harness, write: &str, error: SourceError, applied: bool) {
    let mut repo = h.github.repo.lock().unwrap();
    repo.fail_writes.push(FakeWriteFailure {
        write: write.into(),
        error,
        applied,
    });
}

pub(super) fn heal(h: &Harness) {
    h.github.repo.lock().unwrap().fail_writes.clear();
}

pub(super) fn drive(h: &Harness) -> BotPhase {
    h.service.bot_drive().unwrap()
}

/// 照合の間隔をあけてから、停止を進める。
pub(super) fn drive_later(h: &Harness) -> BotPhase {
    h.wait(20);
    drive(h)
}

pub(super) fn pause(h: &Harness) {
    h.service.bot_test_command(BotOperation::Pause);
}

pub(super) fn resume(h: &Harness) {
    h.service.bot_test_command(BotOperation::Resume);
}

pub(super) fn cancel(h: &Harness) {
    h.service.bot_test_command(BotOperation::CancelPause);
}

/// サービスを起こし直したことにする（台帳は残り、マージキューの覚えはなくなる）。
pub(super) fn restart(h: &Harness) {
    let queue = h.service.merge_queue.get().unwrap();
    *lock(&queue.catch_up) = Default::default();
    *lock(&queue.conflicts) = Default::default();
    *lock(&queue.take_offs) = Default::default();
    lock(&queue.taken_over).clear();
    lock(&queue.released).clear();
    lock(&queue.stuck).clear();
    *lock(&queue.jobs) = Default::default();
    *lock(&queue.test_ideas) = Default::default();
    h.service.bot_test_restart();
}

pub(super) fn rows(h: &Harness, operation: &str) -> Vec<IssuanceRow> {
    let mut rows = h.service.bot_test_rows();
    rows.retain(|row| row.is_op(operation));
    rows
}

/// 操作 `operation` のただ1つの行。
pub(super) fn row(h: &Harness, operation: &str) -> IssuanceRow {
    let mut found = rows(h, operation);
    assert_eq!(found.len(), 1, "{operation}: {found:?}");
    found.pop().unwrap()
}

pub(super) fn states(row: &IssuanceRow) -> Vec<AttemptState> {
    row.attempts.iter().map(|a| a.state).collect()
}

pub(super) fn target<'a>(h: &Harness, repo: &'a RepoRef, number: u32) -> WriteTarget<'a> {
    WriteTarget {
        repo,
        pr: number,
        head: "h1",
        base: "develop",
        permit: h.service.bot_generation(),
        follow_up: false,
    }
}

const LABEL: &str = "conflict-label:+";

/// 衝突のラベルを付ける操作を、結果を決めて送る。
fn send_label(h: &Harness, result: Result<(), SourceError>) -> Tracked {
    let repo = repo();
    let target = target(h, &repo, 1);
    let op = WriteOp::ConflictLabel { add: true };
    h.service.bot_tracked_write(op, &target, || result)
}

fn excluded(h: &Harness) -> bool {
    !h.service.bot_repo_writable(&repo())
}

fn dependabot(h: &Harness, labels: &[&str]) {
    h.open_pr(1);
    set_pr(h, 1, |pr| {
        pr.author = "dependabot[bot]".into();
        pr.head_branch = "dependabot/github_actions/x".into();
        pr.title = "Bump x from 1.0.0 to 1.1.0".into();
        pr.labels = labels.iter().map(|l| l.to_string()).collect();
    });
}

/// Deck が衝突で自動マージを外したあと、衝突が解けた PR。
fn resolved_conflict() -> Harness {
    let h = catching_up(&[1]);
    h.label(1, &["merge:conflict"]);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = false;
        pr.branch_state = BranchState::Blocked;
    });
    h
}

pub(super) fn conflicted() -> Harness {
    let h = catching_up(&[1]);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    h
}

// ---- 停止の直前と、組の途中 ----

/// 各書き込みの直前に停止を差し込むと、その書き込みは1件も着手されない。再開したら、足りない操作だけを1回行う。
#[test]
fn a_pause_right_before_each_write_starts_none_and_resuming_does_the_rest_once() {
    type Case = (
        &'static str,
        fn() -> Harness,
        &'static [&'static str],
        &'static [&'static str],
    );
    let cases: [Case; 7] = [
        (
            "update-branch",
            || catching_up(&[1]),
            &[],
            &["update #1 h1"],
        ),
        (
            LABEL,
            conflicted,
            &[],
            &["label #1 merge:conflict", "auto-merge #1 off"],
        ),
        (
            "dep-label:+deps:minor",
            || {
                let h = harness_with(|c| c.dependency_labels = true);
                dependabot(&h, &[]);
                h
            },
            &[],
            &["label #1 deps:minor"],
        ),
        (
            "dep-label:-deps:patch",
            || {
                let h = harness_with(|c| c.dependency_labels = true);
                dependabot(&h, &["deps:patch"]);
                h
            },
            &["label #1 deps:minor"],
            &["unlabel #1 deps:patch"],
        ),
        (
            "auto-merge:on",
            resolved_conflict,
            &[],
            &["auto-merge #1 on", "unlabel #1 merge:conflict"],
        ),
        (
            "conflict-label:-",
            resolved_conflict,
            &["auto-merge #1 on"],
            &["unlabel #1 merge:conflict"],
        ),
        (
            "queue-label:+",
            || {
                let h = harness();
                h.open_pr(1);
                old_entry(&h, 1, MergeQueueState::Waiting);
                h
            },
            &[],
            &["label #1 queue"],
        ),
    ];
    for (operation, setup, before, after) in cases {
        let h = setup();
        h.service.bot_test_pause_at(&format!("write:{operation}"));
        for _ in 0..5 {
            h.tick();
        }
        assert_eq!(h.writes(), before, "{operation}: 停止後に着手した");
        assert_eq!(h.service.bot_test_rows().len(), before.len(), "{operation}");
        assert_eq!(drive(&h), BotPhase::Paused, "{operation}");
        h.wait(3600);
        h.tick();
        assert_eq!(h.writes(), before, "{operation}: 停止中に書いた");
        resume(&h);
        for _ in 0..3 {
            h.tick();
        }
        assert_eq!(h.writes(), [before, after].concat(), "{operation}: 再開後");
        if operation == "queue-label:+" {
            assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
        }
    }
}

/// 送ってから止めたときは、その送信だけで終わり、続きは再開後に行う。
#[test]
fn a_pause_between_the_label_and_the_withdrawal_continues_after_resuming() {
    for fails in [false, true] {
        let h = conflicted();
        if fails {
            fail(&h, "auto-merge #1 off", no_gh(), false);
        } else {
            h.service.bot_test_pause_at("sent:conflict-label:+");
        }
        h.tick();
        let sent = h.writes().len();
        assert!(h.service.merge_conflict_notices().is_empty());
        if fails {
            heal(&h);
        } else {
            assert_eq!(h.writes(), ["label #1 merge:conflict"]);
            assert_eq!(drive(&h), BotPhase::Paused);
            h.tick();
            assert_eq!(h.writes().len(), 1);
            resume(&h);
        }
        // 候補が変わらない PR は、読み直しの間隔をあけてから見直す。
        h.wait(catch_up::RESCAN_SECS);
        h.tick();
        assert_eq!(h.writes()[sent..], ["auto-merge #1 off"], "続きだけ");
        assert_eq!(h.service.merge_conflict_notices().len(), 1);
        for _ in 0..5 {
            h.tick();
        }
        assert_eq!(h.writes().len(), sent + 1);
        // 解けたら、自動マージが戻ってラベルが消える。
        h.push(1, "h1b");
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
        h.tick();
        assert_eq!(
            h.writes()[sent + 1..],
            ["auto-merge #1 on", "unlabel #1 merge:conflict"]
        );
        assert!(h.service.merge_conflict_notices().is_empty());
    }
}

/// 外す操作が時間切れで、実は外れていた PR も、衝突として記録し、解けたら戻す。
#[test]
fn a_withdrawal_that_timed_out_but_landed_is_still_reported_and_restored() {
    let h = conflicted();
    fail(&h, "auto-merge #1 off", timeout(), true);
    h.tick();
    assert_eq!(h.writes(), ["label #1 merge:conflict", "auto-merge #1 off"]);
    assert!(h.service.merge_conflict_notices().is_empty());
    heal(&h);
    for _ in 0..12 {
        h.tick();
    }
    assert_eq!(h.writes().len(), 2, "もう外れているので送り直さない");
    let notices = h.service.merge_conflict_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Settled);

    h.push(1, "h1b");
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.tick();
    assert_eq!(
        h.writes()[2..],
        ["auto-merge #1 on", "unlabel #1 merge:conflict"]
    );
    assert!(h.service.merge_conflict_notices().is_empty());
    // 有効化には、その回に読んだ head が付く。
    assert_eq!(h.github.repo.lock().unwrap().expected_heads, ["h1b"]);
}

// ---- 追いつかせ（受け付けだけの応答と、結果不明） ----

/// 結果の分からない追いつかせは、merge されたときだけ閉じる。
#[test]
fn an_unknown_update_branch_closes_only_when_the_pr_is_merged() {
    let h = catching_up(&[1]);
    h.github.repo.lock().unwrap().fail_update = Some(timeout());
    h.tick();
    assert_eq!(row(&h, "update-branch").state, IssuanceState::Unresolved);
    // 再起動して覚えがなくなっても、同じ head には送らない。
    restart(&h);
    h.wait(600);
    h.tick();
    assert_eq!(updates(&h), ["update #1 h1"]);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    h.push(1, "h1b");
    assert_eq!(drive_later(&h), BotPhase::Pausing, "head が変わった");
    h.push(1, "h1");
    assert_eq!(drive_later(&h), BotPhase::Pausing, "head が戻った");
    set_pr(&h, 1, |pr| pr.state = PrState::Closed);
    assert_eq!(drive_later(&h), BotPhase::Pausing, "閉じた");
    assert_eq!(row(&h, "update-branch").state, IssuanceState::Unresolved);
    set_pr(&h, 1, |pr| pr.state = PrState::Merged);
    assert_eq!(drive_later(&h), BotPhase::Paused, "merge された");
    assert_eq!(row(&h, "update-branch").state, IssuanceState::Settled);
}

/// 202 のあとは、その要求の結果のコミットが現れるまで停止済みにしない。似たコミットでは閉じない。
#[test]
fn an_accepted_update_closes_only_with_its_own_merge_commit() {
    let h = catching_up(&[1]);
    h.tick();
    assert_eq!(states(&row(&h, "update-branch")), [AttemptState::Accepted]);
    let sent = h.service.clock.now().unix_secs();
    let good = PrCommit {
        sha: "c1".into(),
        parents: vec!["h1".into(), "d9".into()],
        author: Some("Deck-User".into()),
        committer: Some("web-flow".into()),
        committed_at: at(sent + 1),
    };
    {
        let mut repo = h.github.repo.lock().unwrap();
        repo.descendants.insert(("d9".into(), "develop".into()));
        repo.viewer = "deck-user".into();
    }
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing, "まだ現れない");
    let edit = |change: fn(&mut PrCommit)| {
        let mut commit = good.clone();
        change(&mut commit);
        vec![commit]
    };
    let wrong = [
        (
            "人のコミット",
            edit(|c| c.committer = Some("someone".into())),
        ),
        ("別の著者", edit(|c| c.author = Some("someone".into()))),
        ("著者が分からない", edit(|c| c.author = None)),
        ("画面での編集", edit(|c| c.parents.truncate(1))),
        ("親が3つ", edit(|c| c.parents.push("x".into()))),
        ("別の head から", edit(|c| c.parents[0] = "h0".into())),
        ("別のブランチ", edit(|c| c.parents[1] = "other".into())),
        (
            "送る前",
            edit(|c| {
                c.committed_at = Timestamp::from_unix_secs(c.committed_at.unix_secs() - 60).unwrap()
            }),
        ),
        ("2つある", {
            let mut two = edit(|_| ());
            two.extend(edit(|c| c.sha = "c2".into()));
            two
        }),
    ];
    for (why, commits) in wrong {
        h.github.repo.lock().unwrap().commits.insert(1, commits);
        assert_eq!(drive_later(&h), BotPhase::Pausing, "{why}");
    }
    h.github
        .repo
        .lock()
        .unwrap()
        .commits
        .insert(1, vec![good.clone()]);
    h.github.repo.lock().unwrap().viewer.clear();
    assert_eq!(drive_later(&h), BotPhase::Pausing, "持ち主を読めない");
    h.github.repo.lock().unwrap().viewer = "deck-user".into();
    assert_eq!(drive_later(&h), BotPhase::Paused);
    let closed = row(&h, "update-branch");
    assert_eq!(closed.state, IssuanceState::Settled);
    assert!(closed.evidence.unwrap().contains("c1"));
}

/// 普段は、結果のコミットが現れれば `Running` の間に行が閉じ、次の停止を妨げない。
#[test]
fn an_accepted_update_is_settled_while_running() {
    let h = catching_up(&[1]);
    h.tick();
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
    h.tick();
    assert_eq!(row(&h, "update-branch").state, IssuanceState::Settled);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Paused);
}

/// 同じ PR と head への送信が2つあれば、どちらの結果か決められないので開いたままにする。
#[test]
fn two_updates_of_the_same_head_are_never_told_apart() {
    let h = catching_up(&[1]);
    h.tick();
    let mut other = row(&h, "update-branch");
    let sent = other.attempts[0].clone();
    other.attempts.push(sent);
    let body = serde_json::to_string(&other).unwrap();
    h.service.bot_test_put_row(&other.operation_id, body);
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
    assert_eq!(drive(&h), BotPhase::Pausing);
    assert_eq!(row(&h, "update-branch").state, IssuanceState::Unresolved);
}

/// 反映されないと分かった追いつかせは、間をあけてやり直す（結果不明ならやり直さない）。
#[test]
fn an_update_that_was_not_sent_is_tried_again() {
    let h = catching_up(&[1]);
    h.github.repo.lock().unwrap().fail_update = Some(no_gh());
    h.tick();
    h.tick();
    assert_eq!(updates(&h).len(), 1, "続けては押さない");
    assert_eq!(row(&h, "update-branch").state, IssuanceState::NotSent);
    h.github.repo.lock().unwrap().fail_update = None;
    h.wait(120);
    h.tick();
    assert_eq!(updates(&h).len(), 2);
    assert_eq!(
        states(&row(&h, "update-branch")),
        [AttemptState::Accepted],
        "同じ行を使う"
    );
}

// ---- ラベル（終端がない）と送り直し ----

/// 送り直しは5分あけて同じ行で行い、成功しても、前の結果不明は消えない。
#[test]
fn a_resend_waits_five_minutes_stays_in_the_row_and_closes_nothing() {
    let h = harness();
    assert!(matches!(
        send_label(&h, Err(timeout())),
        Tracked::Indeterminate(_)
    ));
    h.wait(299);
    assert_eq!(send_label(&h, Ok(())), Tracked::Held);
    h.wait(1);
    assert_eq!(send_label(&h, Ok(())), Tracked::Applied);
    let row = row(&h, LABEL);
    assert_eq!(
        states(&row),
        [AttemptState::Indeterminate, AttemptState::Applied]
    );
    assert_eq!(row.state, IssuanceState::Unresolved);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
}

/// 送り直しの直前に停止・保護・世代の変化があれば、送らない。
#[test]
fn a_resend_is_refused_after_a_pause_a_hold_or_a_new_generation() {
    let ready = || {
        let h = harness();
        send_label(&h, Err(timeout()));
        h.wait(300);
        h
    };
    let h = ready();
    h.service.bot_test_pause_at("write:conflict-label:+");
    assert_eq!(send_label(&h, Ok(())), Tracked::Held, "停止");

    let h = ready();
    h.service.bot_test_exclusion(this_repo_scope(), true);
    assert_eq!(send_label(&h, Ok(())), Tracked::Held, "保護");

    let h = ready();
    let repo = repo();
    let old = target(&h, &repo, 1);
    pause(&h);
    cancel(&h);
    h.service.bot_test_clear_exclusions();
    let op = WriteOp::ConflictLabel { add: true };
    let result = h.service.bot_tracked_write(op, &old, || Ok(()));
    assert_eq!(result, Tracked::Held, "停止の前に取った許可");
    assert_eq!(row(&h, LABEL).attempts.len(), 1);
    assert_eq!(send_label(&h, Ok(())), Tracked::Applied, "今の許可");
}

/// ラベルの結果不明は、望んだ状態を見ても、PR が閉じても merge されても、開いたまま残る。
#[test]
fn an_unknown_label_write_never_becomes_final() {
    let h = conflicted();
    fail(&h, "label #1 merge:conflict", timeout(), true);
    h.tick();
    heal(&h);
    for _ in 0..12 {
        h.tick();
    }
    assert!(h.writes().contains(&"auto-merge #1 off".to_string()));
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing, "付いているのを見た");
    h.label(1, &[]);
    assert_eq!(drive_later(&h), BotPhase::Pausing, "利用者が外した");
    for state in [PrState::Closed, PrState::Merged] {
        set_pr(&h, 1, |pr| pr.state = state);
        assert_eq!(drive_later(&h), BotPhase::Pausing, "{state:?}");
    }
    assert_eq!(row(&h, LABEL).state, IssuanceState::Unresolved);
    // 出口は停止の取り消しだけで、そのリポジトリは保護される。
    cancel(&h);
    assert!(excluded(&h));
    h.tick();
    assert!(excluded(&h));
}

/// 応答を保存する前に落ちれば結果不明、保存したあとなら済み。
#[test]
fn a_crash_before_the_answer_is_saved_leaves_it_unknown() {
    let h = harness();
    send_label(&h, Ok(()));
    let saved = row(&h, LABEL);
    assert_eq!(saved.state, IssuanceState::Settled);
    restart(&h);
    assert_eq!(row(&h, LABEL), saved, "保存のあと");

    // 保存の前：台帳には「送信中」だけがある。
    let mut lost = saved;
    lost.attempts[0].state = AttemptState::Sending;
    lost.state = IssuanceState::Sending;
    let body = serde_json::to_string(&lost).unwrap();
    h.service.bot_test_put_row(&lost.operation_id, body);
    restart(&h);
    let lost = row(&h, LABEL);
    assert_eq!(states(&lost), [AttemptState::Indeterminate]);
    assert_eq!(lost.state, IssuanceState::Unresolved);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
}

/// 前の世代の行に足した今の世代の試行も、停止の確認対象から漏れない。
#[test]
fn a_new_attempt_in_an_old_row_still_holds_the_pause() {
    let h = harness();
    send_label(&h, Err(timeout()));
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    cancel(&h);
    let first = row(&h, LABEL).stop_generation;
    assert!(first.is_some());
    // 送り直しを通すために保護を外し、送信中に戻す（前の保護に覆われると、確認から漏れる形にする）。
    h.service.bot_test_clear_exclusions();
    h.wait(300);
    let repo = repo();
    let target = target(&h, &repo, 1);
    let op = WriteOp::ConflictLabel { add: true };
    let result = h.service.bot_tracked_write(op, &target, || {
        h.service.bot_test_set_exclusions(true);
        pause(&h);
        assert_eq!(drive(&h), BotPhase::Pausing, "送信中");
        Ok(())
    });
    assert_eq!(result, Tracked::Applied);
    assert_eq!(drive_later(&h), BotPhase::Pausing, "前の試行が不明のまま");
}

/// 停止してすぐ取り消しても、送信中の書き込みがあるリポジトリは保護され、結果が入ったら解ける。
#[test]
fn cancelling_right_after_pausing_protects_the_write_in_flight() {
    let h = harness();
    let repo = repo();
    let target = target(&h, &repo, 1);
    let op = WriteOp::ConflictLabel { add: true };
    h.service.bot_tracked_write(op, &target, || {
        pause(&h);
        cancel(&h);
        assert!(excluded(&h), "取り消したのに保護されていない");
        Ok(())
    });
    assert_eq!(row(&h, LABEL).state, IssuanceState::Settled);
    h.tick();
    assert!(!excluded(&h), "終わったのに保護が残った");
}

// ---- 遅れて入り得る自動マージ ----

/// 結果の分からない有効化は、あとの無効化が成功しても消えない。merge を見たときだけ閉じる。
#[test]
fn an_unknown_auto_merge_stays_dangerous_until_the_merge() {
    let h = resolved_conflict();
    fail(&h, "auto-merge #1 on", timeout(), false);
    h.tick();
    heal(&h);
    let late = |h: &Harness| h.service.bot_status().unwrap().late_auto_merge;
    assert_eq!(late(&h).len(), 1);
    assert!(late(&h)[0].detail.contains("Draft"));
    // また衝突し、外す操作が成功する。
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Conflicted;
        pr.head_sha = "h1b".into();
    });
    h.tick();
    assert_eq!(h.writes().last().unwrap(), "auto-merge #1 off");
    assert_eq!(late(&h).len(), 1, "外しても消えない");
    let notices = h.service.merge_conflict_notices();
    assert_eq!(notices.len(), 1);
    assert!(
        notices[0].text.contains("遅れて自動マージが入り得ます"),
        "{}",
        notices[0].text
    );
    assert!(!notices[0].text.contains("自動マージを外し、"));
    // 有効化が遅れて届く。
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    set_pr(&h, 1, |pr| pr.state = PrState::Closed);
    assert_eq!(drive_later(&h), BotPhase::Pausing);
    assert_eq!(late(&h).len(), 1);
    set_pr(&h, 1, |pr| pr.state = PrState::Merged);
    assert_eq!(drive_later(&h), BotPhase::Paused);
    assert!(late(&h).is_empty());
    assert_eq!(row(&h, "auto-merge:on").state, IssuanceState::Settled);
}

// ---- 知らない種類の行 ----

/// あとの版が足した種類の行も読め、開いていれば停止済みにならず、書き換えもしない。
#[test]
fn a_row_of_an_unknown_kind_holds_the_pause_and_is_never_rewritten() {
    let h = harness();
    send_label(&h, Err(timeout()));
    let known = row(&h, LABEL);
    let mut body = serde_json::to_value(&known).unwrap();
    body["kind"] = "from_the_future".into();
    body["extra"] = 7.into();
    let body = body.to_string();
    h.service
        .bot_test_put_row(&known.operation_id, body.clone());
    let stored = || {
        let docs = lock(&h.service.inner)
            .store
            .bot_docs(deck_store::BotTable::Issuance)
            .unwrap();
        docs.into_iter().next().unwrap().1
    };
    assert_eq!(h.service.bot_test_rows()[0].kind, IssuanceKind::Unknown);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    assert_eq!(drive_later(&h), BotPhase::Pausing);
    cancel(&h);
    assert!(excluded(&h));
    restart(&h);
    h.tick();
    assert_eq!(stored(), body);
}

// ---- 外す操作（決定5） ----

/// キューで待つ PR #1 の merge 先を `main` に変える。
fn retarget(h: &Harness) {
    set_pr(h, 1, |pr| pr.base = "main".into());
}

fn queued() -> Harness {
    let h = harness();
    h.open_pr(1);
    h.enqueue(1);
    h.tick();
    assert_eq!(h.writes(), ["label #1 queue"]);
    h
}

const UNLABEL: &str = "unlabel #1 queue";

fn unlabels(h: &Harness) -> usize {
    h.writes().iter().filter(|w| *w == UNLABEL).count()
}

/// 停止中・停止の途中・保護中に merge 先が変わったら、キューのラベルを外す書き込みだけを1回行う。
#[test]
fn a_retargeted_pr_loses_the_queue_label_while_paused_pausing_or_held() {
    for case in ["停止中", "停止の途中", "保護中"] {
        let h = queued();
        match case {
            "保護中" => h.service.bot_test_exclusion(this_repo_scope(), true),
            _ => pause(&h),
        }
        if case == "停止中" {
            assert_eq!(drive(&h), BotPhase::Paused);
        }
        h.tick();
        assert_eq!(h.writes().len(), 1, "{case}: merge 先が同じ間は触らない");
        retarget(&h);
        for _ in 0..12 {
            h.tick();
        }
        assert_eq!(h.writes(), ["label #1 queue", UNLABEL], "{case}");
        assert_eq!(
            h.entry(1).state,
            MergeQueueState::Waiting,
            "{case}: 件は変えない"
        );
        if case == "保護中" {
            h.service.bot_test_clear_exclusions();
        } else {
            let shown = h.service.bot_status().unwrap().withdrawn;
            assert_eq!((shown.len(), shown[0].pr), (1, 1), "{case}");
            assert_eq!(drive(&h), BotPhase::Paused, "{case}");
            resume(&h);
        }
        h.tick();
        assert_eq!(h.entry(1).state, MergeQueueState::Failed, "{case}: 再開後");
        assert_eq!(h.writes().len(), 2, "{case}");
    }
}

/// 外す操作の結果が分からなくても停止済みになり、保護も作らない。まだ付いていれば5分後に送り直す。
#[test]
fn an_unknown_withdrawal_does_not_hold_the_pause_and_is_resent() {
    let h = queued();
    fail(&h, UNLABEL, timeout(), false);
    pause(&h);
    retarget(&h);
    h.tick();
    assert_eq!(unlabels(&h), 1);
    let withdrawal = row(&h, "queue-label:-");
    assert_eq!(withdrawal.state, IssuanceState::Unresolved);
    assert_eq!(drive(&h), BotPhase::Paused);
    for _ in 0..9 {
        h.tick();
    }
    assert_eq!(unlabels(&h), 1, "5分より前には送り直さない");
    heal(&h);
    h.tick();
    assert_eq!(unlabels(&h), 2);
    assert_eq!(row(&h, "queue-label:-").attempts.len(), 2, "同じ行");
    for _ in 0..12 {
        h.tick();
    }
    assert_eq!(unlabels(&h), 2);

    // 停止の途中で取り消しても、外す操作は保護を作らない。
    let h = queued();
    fail(&h, UNLABEL, timeout(), false);
    retarget(&h);
    h.tick();
    pause(&h);
    cancel(&h);
    assert!(!excluded(&h));
}

/// 停止の状態を復元する前と、引き渡したあとは、外す操作も送らない。
#[test]
fn a_withdrawal_is_refused_before_the_restore_and_after_a_handoff() {
    let direct = |h: &Harness| {
        let repo = repo();
        let target = target(h, &repo, 1);
        h.service
            .bot_withdraw_begin(Withdraw::AutoMergeOff, &target, || Ok(()))
    };
    let h = queued();
    retarget(&h);
    h.service.bot_test_forget_state();
    h.tick();
    assert_eq!(unlabels(&h), 0, "復元の前");
    assert_eq!(direct(&h), Tracked::Held);
    h.service.bot_test_restart();
    h.tick();
    assert_eq!(unlabels(&h), 1);

    let h = queued();
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Paused);
    h.service.bot_test_handoff(this_repo_scope());
    retarget(&h);
    h.tick();
    assert_eq!(unlabels(&h), 0, "引き渡しのあと");
    assert_eq!(direct(&h), Tracked::Held);
    // 別のリポジトリの引き渡しなら送る。
    h.service.bot_test_clear_exclusions();
    h.service.bot_test_handoff(other_repo_scope());
    h.tick();
    assert_eq!(unlabels(&h), 1);
}

/// 停止中に外したあと、利用者が付け直したラベルには触らない（再起動しても、再開したあとも）。
#[test]
fn a_label_put_back_by_the_user_is_not_removed_again() {
    for restarted in [false, true] {
        let h = queued();
        pause(&h);
        retarget(&h);
        h.tick();
        assert_eq!(unlabels(&h), 1);
        h.label(1, &["queue"]);
        if restarted {
            restart(&h);
        }
        h.wait(600);
        h.tick();
        assert_eq!(unlabels(&h), 1, "停止中 restarted={restarted}");
        assert_eq!(drive(&h), BotPhase::Paused);
        resume(&h);
        h.tick();
        assert_eq!(unlabels(&h), 1, "再開後 restarted={restarted}");
        assert_eq!(h.entry(1).state, MergeQueueState::Failed);
    }
    // 外す前からラベルがなかった件に、あとで付いたラベルにも触らない。
    let h = queued();
    h.label(1, &[]);
    pause(&h);
    retarget(&h);
    h.tick();
    h.label(1, &["queue"]);
    h.wait(600);
    h.tick();
    assert_eq!(unlabels(&h), 0);
}

/// 停止中に消えた件は、merge 済みなら1回だけ、閉じたものは5分に1回だけ読む。
#[test]
fn a_gone_pr_is_read_sparingly_while_paused() {
    for (state, after) in [(PrState::Merged, 1), (PrState::Closed, 2)] {
        let h = queued();
        pause(&h);
        assert_eq!(drive(&h), BotPhase::Paused);
        set_pr(&h, 1, |pr| pr.state = state);
        let start = h.github.repo.lock().unwrap().pr_reads;
        let reads = || h.github.repo.lock().unwrap().pr_reads - start;
        for _ in 0..10 {
            h.tick();
        }
        assert_eq!(reads(), 1, "{state:?}");
        h.tick();
        assert_eq!(reads(), after, "{state:?}: 5分後");
        assert_eq!(h.writes().len(), 1);
    }
}

/// 認証切れで送れなかった外す操作は、戻ったら1回で済む。
#[test]
fn a_withdrawal_that_was_not_sent_is_made_once_the_login_is_back() {
    let h = queued();
    fail(&h, UNLABEL, no_gh(), false);
    pause(&h);
    retarget(&h);
    h.tick();
    assert_eq!(row(&h, "queue-label:-").state, IssuanceState::NotSent);
    let failed = unlabels(&h);
    heal(&h);
    for _ in 0..30 {
        h.tick();
    }
    assert_eq!(unlabels(&h), failed + 1);
    assert_eq!(states(&row(&h, "queue-label:-")), [AttemptState::Applied]);
}

/// 停止の前に送って結果の分からない「自動マージを外す」は、停止中もまだ有効なら送り直す。
#[test]
fn an_unknown_auto_merge_off_is_resent_while_paused() {
    let h = conflicted();
    fail(&h, "auto-merge #1 off", timeout(), false);
    h.tick();
    heal(&h);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Paused, "外す操作は停止を妨げない");
    let offs = |h: &Harness| {
        let writes = h.writes();
        writes.iter().filter(|w| *w == "auto-merge #1 off").count()
    };
    h.tick();
    assert_eq!(offs(&h), 1);
    for _ in 0..30 {
        h.tick();
    }
    assert_eq!(offs(&h), 2);
    assert_eq!(h.writes().len(), 3, "ほかには書かない");
}

// ---- Issue の作成 ----

fn create(h: &Harness, request: &str, permit: u64) -> Result<u32, Tracked> {
    let repo = repo();
    let new = NewIssue {
        repo: &repo,
        request,
        idea: None,
        permit,
        paced: true,
    };
    h.service.bot_create_issue(&new, |mark| {
        h.service
            .issues
            .create_issue(&repo, "題", &format!("本文 {request}\n{mark}"))
    })
}

pub(super) fn create_now(h: &Harness, request: &str) -> Result<u32, Tracked> {
    create(h, request, h.service.bot_generation())
}

pub(super) fn request_row(h: &Harness, request: &str) -> IssuanceRow {
    h.service
        .bot_issue_request(&repo(), request)
        .unwrap()
        .unwrap()
}

pub(super) fn sends(h: &Harness) -> usize {
    h.issues.1.lock().unwrap().sends
}

pub(super) fn fault(h: &Harness, error: Option<SourceError>, applied: bool, hidden: bool) {
    let mut fault = h.issues.1.lock().unwrap();
    fault.create = error;
    fault.applied = applied;
    fault.hidden = hidden;
}

/// 「Track にする」と答えたところまで進めた harness。
pub(super) fn adopting() -> Harness {
    let h = reviewing(false);
    h.service.poll_works().unwrap();
    pr_with_test_ideas(&h, 1);
    h.tick();
    let asked = test_ideas_attention(&h, 1).unwrap();
    choose(&h, &asked.id, 0);
    h
}

pub(super) fn idea_tracks(h: &Harness) -> usize {
    let all = tracks(h);
    all.iter()
        .filter(|t| t.title.contains("テストを足す"))
        .count()
}

/// Issue を探し終えて作る直前に停止したら、1件も作らない。再開後に1回だけ作る。
#[test]
fn a_pause_right_before_creating_the_issue_creates_none_until_resuming() {
    let h = adopting();
    h.service.bot_test_pause_at("write:issue-create");
    for _ in 0..5 {
        h.tick();
    }
    assert_eq!((sends(&h), idea_tracks(&h)), (0, 0));
    assert_eq!(drive(&h), BotPhase::Paused);
    resume(&h);
    for _ in 0..5 {
        h.tick();
    }
    assert_eq!((sends(&h), h.issues.created().len()), (1, 1));
    assert_eq!(idea_tracks(&h), 1);
}

/// 作成の応答が分からなければ、作り直さずに目印で探し、見つかった番号で Track を作る。
#[test]
fn an_unknown_issue_creation_is_searched_for_and_never_repeated() {
    let h = adopting();
    fault(&h, Some(timeout()), true, true);
    h.tick();
    assert_eq!(sends(&h), 1);
    fault(&h, None, false, true);
    for _ in 0..30 {
        h.tick();
    }
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 0), "作り直さない");
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    // 元の要求の Issue が見えるようになる。
    fault(&h, None, false, false);
    assert_eq!(drive_later(&h), BotPhase::Paused);
    resume(&h);
    h.tick();
    assert_eq!((sends(&h), h.issues.created().len()), (1, 1));
    assert_eq!(idea_tracks(&h), 1);
    let request = "test-ideas:example:project-deck:1";
    let row = request_row(&h, request);
    assert_eq!(row.issue, Some(FIRST_ISSUE as u32));
    assert_eq!(row.end, Some(RequestEnd::Tracked));
}

/// 応答の直後に落ちたら、目印で見つけた番号から続ける。保存のあとなら、目印を消されても続けられる。
#[test]
fn a_crash_after_the_creation_continues_with_the_same_issue() {
    for saved in [false, true] {
        let h = harness();
        assert_eq!(create_now(&h, "a"), Ok(FIRST_ISSUE as u32));
        if !saved {
            let mut row = request_row(&h, "a");
            row.issue = None;
            row.attempts[0].state = AttemptState::Sending;
            row.state = IssuanceState::Sending;
            let body = serde_json::to_string(&row).unwrap();
            h.service.bot_test_put_row(&row.operation_id, body);
        }
        fault(&h, None, false, saved);
        restart(&h);
        h.tick();
        assert_eq!(create_now(&h, "a"), Ok(FIRST_ISSUE as u32), "{saved}");
        assert_eq!(sends(&h), 1, "{saved}");
    }
}

/// 送れなかった作成は、停止・再開・取り消しをまたいで同じ行でやり直し、1件だけできる。
#[test]
fn a_creation_that_was_not_sent_is_retried_in_the_same_row() {
    for cancelled in [false, true] {
        let h = harness();
        fault(&h, Some(no_gh()), false, false);
        let permit = h.service.bot_generation();
        assert!(matches!(create(&h, "a", permit), Err(Tracked::NotSent(_))));
        let first = request_row(&h, "a");
        assert_eq!(first.state, IssuanceState::NotSent);
        fault(&h, None, false, false);
        pause(&h);
        assert_eq!(create_now(&h, "a"), Err(Tracked::Held), "停止中");
        if cancelled {
            cancel(&h);
        } else {
            assert_eq!(drive(&h), BotPhase::Paused, "停止を妨げない");
            resume(&h);
        }
        assert_eq!(create(&h, "a", permit), Err(Tracked::Held), "古い許可");
        h.service.bot_test_exclusion(this_repo_scope(), true);
        assert_eq!(create_now(&h, "a"), Err(Tracked::Held), "保護中");
        h.service.bot_test_clear_exclusions();
        assert_eq!(sends(&h), 1);
        assert_eq!(create_now(&h, "a"), Ok(FIRST_ISSUE as u32));
        assert_eq!(request_row(&h, "a").operation_id, first.operation_id);
        // 同じ答えをもう1度処理しても、作らない。
        assert_eq!(create_now(&h, "a"), Ok(FIRST_ISSUE as u32));
        assert_eq!((sends(&h), h.issues.created().len()), (2, 1));
        // Track 待ちは、停止を妨げない。
        pause(&h);
        assert_eq!(drive(&h), BotPhase::Paused);
    }
}

/// 元の要求の結果が分からなくても、別の答えの要求は送れる。それぞれの番号がそれぞれの行に残る。
#[test]
fn a_new_request_is_sent_while_the_old_one_is_unknown() {
    let h = harness();
    fault(&h, Some(timeout()), true, true);
    assert!(create_now(&h, "a").is_err());
    fault(&h, None, false, true);
    assert_eq!(create_now(&h, "a"), Err(Tracked::Held), "作り直さない");
    let second = create_now(&h, "b").unwrap();
    assert_eq!(second, FIRST_ISSUE as u32 + 1);
    assert_eq!(create_now(&h, "b"), Ok(second), "同じ答えは1つの要求");
    assert_eq!(request_row(&h, "a").state, IssuanceState::Unresolved);
    assert_ne!(request_row(&h, "a").marker, request_row(&h, "b").marker);
    fault(&h, None, false, false);
    h.tick();
    let old = request_row(&h, "a");
    assert_eq!(old.issue, Some(FIRST_ISSUE as u32));
    assert_eq!(old.state, IssuanceState::Settled);
    assert_eq!(request_row(&h, "b").issue, Some(second));
    assert_eq!(sends(&h), 2);
}

/// 要らなくなった要求は、送られていなければ終え、結果が分からなければ元の Issue が見つかるまで残す。
#[test]
fn an_abandoned_request_ends_or_waits_for_its_issue() {
    let h = harness();
    let end = |request: &str, end| {
        h.service
            .bot_issue_request_end(&repo(), request, end)
            .unwrap();
    };
    fault(&h, Some(no_gh()), false, false);
    assert!(create_now(&h, "a").is_err());
    end("a", RequestEnd::Unneeded);
    fault(&h, None, false, false);
    assert_eq!(create_now(&h, "a"), Err(Tracked::Held), "もう送らない");
    assert_eq!(request_row(&h, "a").state, IssuanceState::Settled);

    fault(&h, Some(timeout()), true, true);
    assert!(create_now(&h, "b").is_err());
    end("b", RequestEnd::Unneeded);
    assert_eq!(request_row(&h, "b").end, None, "送ったものは不要にしない");
    end("b", RequestEnd::Abandoned);
    assert_eq!(request_row(&h, "b").state, IssuanceState::Unresolved);
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Pausing);
    fault(&h, None, false, false);
    assert_eq!(drive_later(&h), BotPhase::Paused);
    let found = request_row(&h, "b");
    assert_eq!(found.issue, Some(FIRST_ISSUE as u32));
    assert_eq!(found.end, Some(RequestEnd::Abandoned));
}

/// GitHub に断られ続ける作成は、間隔を1時間まで延ばす。`gh` を起こせないだけなら延ばさない。
#[test]
fn a_refused_creation_backs_off() {
    let h = harness();
    fault(&h, Some(SourceError::Refused("422".into())), false, false);
    let mut at = Vec::new();
    for step in 0..1_200 {
        let before = sends(&h);
        let _ = create_now(&h, "a");
        if sends(&h) > before {
            at.push(step * 10);
        }
        h.wait(10);
    }
    let gaps: Vec<i32> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(gaps, [30, 60, 120, 240, 480, 960, 1920, 3600, 3600]);

    let h = harness();
    fault(&h, Some(no_gh()), false, false);
    for _ in 0..3 {
        let _ = create_now(&h, "a");
        h.wait(1);
    }
    assert_eq!(sends(&h), 3);
}

// ---- 統括 bot の道具の書き込み（#1186） ----

/// 停止と再開をまたいだ許可では、道具も書かない。
#[test]
fn a_tool_that_began_before_a_pause_writes_nothing_after_the_resume() {
    let h = harness();
    let repo = repo();
    let permit = h.service.bot_generation();
    pause(&h);
    assert_eq!(drive(&h), BotPhase::Paused);
    resume(&h);
    let idea = deck_api::IdeaId("i1".into());
    let made = h
        .service
        .bot_tool_create_issue(&idea, &repo, permit, |_| panic!("送った"));
    assert!(matches!(made, Err(NotCreated::Held(_))));
    let to = ToolTarget {
        repo: &repo,
        issue: IssueNumber(1),
        permit,
    };
    let set = h
        .service
        .bot_tool_set(&to, ToolSet::IdeaColumn, || panic!("送った"));
    assert!(set.is_err());
    assert!(h.service.bot_test_rows().is_empty());
}

/// 送っている途中で落ちた道具の書き込みは、起こし直したあと「分からない」になり、停止済みを妨げる。Issue は、
/// できたか分からないと答える（ほかの Idea には関わらない）。
#[test]
fn a_tool_write_lost_in_a_crash_holds_the_pause_after_the_restart() {
    let h = harness();
    let repo = repo();
    let permit = h.service.bot_generation();
    let idea = deck_api::IdeaId("i1".into());
    h.service.bot_test_crash_at("answered:issue-create");
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        h.service
            .bot_tool_create_issue(&idea, &repo, permit, |_| Err(timeout()))
            .is_ok()
    }));
    assert!(crashed.is_err());
    restart(&h);
    pause(&h);
    assert_eq!(drive_later(&h), BotPhase::Pausing);
    let rows = h.service.bot_test_rows();
    assert_eq!(states(&rows[0]), [AttemptState::Indeterminate]);
    cancel(&h);
    let again = h.service.bot_tool_issue_sent(&idea).unwrap_err();
    assert!(again.message.contains("できたか分からない"), "{again:?}");
    assert!(
        h.service
            .bot_tool_issue_sent(&deck_api::IdeaId("i2".into()))
            .unwrap()
            .is_none()
    );
}
