//! テストの案の行（`bot_test_ideas`）と、Issue の作り直しの試験（#773）。落ちるのは、境界で panic させてから
//! メモリの覚えを捨てて（[`restart`]）まねる。

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::ledger::{
    adopting, cancel, drive, fault, idea_tracks, no_gh, pause, request_row, restart, resume, sends,
    states, timeout,
};
use super::*;
use crate::service::bot_control::ideas::{IdeaEnd, IdeaRow, IdeaState};
use crate::service::bot_control::ledger::{AttemptState, IssuanceState, RequestEnd};

const ID: &str = "test-ideas:example:project-deck:1";
const DAY: i64 = 24 * 3600;
const A: u32 = FIRST_ISSUE as u32;
const B: u32 = A + 1;

fn idea(h: &Harness) -> IdeaRow {
    h.service.bot_test_idea(ID).expect("案の行がある")
}

fn ticks(h: &Harness, count: usize) {
    for _ in 0..count {
        h.tick();
    }
}

/// `point` で落ちて、起こし直す。
fn crash_at(h: &Harness, point: &str) {
    h.service.bot_test_crash_at(point);
    let crashed = catch_unwind(AssertUnwindSafe(|| ticks(h, 3)));
    assert!(crashed.is_err(), "{point} を通らない");
    restart(h);
}

/// 開いている「もう1度作る／やめる」。
fn again(h: &Harness) -> Vec<AttentionItem> {
    let mut open = lock(&h.service.inner).store.state().unwrap().open_attention;
    open.retain(|item| item.id.0.starts_with("test-ideas-again:"));
    open
}

/// 要求の行の全部（作った順）。
fn requests(h: &Harness) -> Vec<crate::service::bot_control::ledger::IssuanceRow> {
    let mut rows = h.service.bot_test_rows();
    rows.retain(|row| row.request.is_some());
    rows
}

fn tracked_issue(h: &Harness) -> Vec<TrackItem> {
    tracks(h)
        .into_iter()
        .filter(|t| t.title.contains("テストを足す"))
        .map(|t| t.links[0].item.clone())
        .collect()
}

fn issue(number: u32) -> TrackItem {
    TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(number)))
}

/// 一覧に出さない Issue を決める。
fn hide(h: &Harness, numbers: &[u32]) {
    let mut fault = h.issues.1.lock().unwrap();
    fault.create = None;
    fault.applied = false;
    fault.hidden = false;
    fault.hide = numbers.iter().map(|n| *n as usize).collect();
}

/// 作成 A が時間切れになり（GitHub の側では作られた）、見つからないまま1時間たって、作り直すかを聞いた。
fn asked_again() -> (Harness, AttentionItem) {
    let h = adopting();
    fault(&h, Some(timeout()), true, true);
    h.tick();
    hide(&h, &[A]);
    h.wait(3600);
    h.tick();
    let open = again(&h);
    assert_eq!(open.len(), 1);
    (h, open.into_iter().next().unwrap())
}

/// 新しい head に、別の案つきの合格を出させる。
fn other_ideas(h: &Harness) {
    h.push(1, "h1b");
    set_pr(h, 1, |pr| {
        pr.body = "別の変更".into();
        pr.labels.clear();
    });
    h.reviewer.suggest_tests(1, "- `other.rs`: 別の案");
}

// ---- 案の行 ----

/// 答えたまま止めて8日たち、起こし直しても、再開で Issue を1件だけ作る。停止中は作らない。
#[test]
fn an_answer_kept_through_a_long_pause_makes_one_issue() {
    let h = adopting();
    pause(&h);
    ticks(&h, 2);
    assert_eq!(idea(&h).state, IdeaState::Adopting, "答えは停止中も見る");
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    h.wait(8 * DAY);
    restart(&h);
    ticks(&h, 2);
    assert_eq!((sends(&h), idea_tracks(&h)), (0, 0));
    resume(&h);
    ticks(&h, 3);
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 1));
    assert_eq!(idea(&h).end, Some(IdeaEnd::Adopted));
}

/// 聞いたあとと採用の途中に別の案が来ても、見せた案のまま進む。
#[test]
fn ideas_of_a_later_head_never_replace_the_ones_that_were_shown() {
    for answered in [false, true] {
        let h = if answered {
            let h = adopting();
            fault(&h, Some(no_gh()), false, false);
            h.tick();
            assert_eq!(idea(&h).state, IdeaState::Adopting);
            h
        } else {
            let h = reviewing(false);
            h.service.poll_works().unwrap();
            pr_with_test_ideas(&h, 1);
            h.tick();
            assert_eq!(idea(&h).state, IdeaState::Asked);
            h
        };
        let before = idea(&h);
        other_ideas(&h);
        ticks(&h, 3);
        assert_eq!(h.review(1).head_sha, "h1b");
        assert!(h.review(1).review.unwrap().contains("別の案"));
        assert_eq!(idea(&h), before);
        if !answered {
            choose(&h, &AttentionId(ID.into()), 0);
        }
        fault(&h, None, false, false);
        ticks(&h, 3);
        let created = h.issues.created();
        assert_eq!(created.len(), 1);
        assert!(created[0].1.contains("空の入力"), "{}", created[0].1);
        assert!(!created[0].1.contains("別の案"), "{}", created[0].1);
    }
}

/// 判断待ちを開いた直後（`asked` にする前）に落ちても、置き換えず、見せた文の案だけを使う。PR が閉じたまま
/// 8日後に起こし直しても、Issue と Track は1件ずつ。
#[test]
fn a_crash_right_after_asking_keeps_the_question_and_its_ideas() {
    for (closed, mismatch) in [(false, false), (true, false), (true, true)] {
        let h = reviewing(false);
        h.service.poll_works().unwrap();
        pr_with_test_ideas(&h, 1);
        crash_at(&h, "ideas_asked");
        assert_eq!(idea(&h).state, IdeaState::Waiting);
        assert!(test_ideas_attention(&h, 1).is_some());
        if mismatch {
            // 行の案が、見せた文と違う。
            let mut row = idea(&h);
            row.ideas = "- 見せていない案".into();
            row.shown = IdeaRow::hash("見せていない文");
            h.service.bot_test_put_idea(&row);
        }
        if closed {
            choose(&h, &AttentionId(ID.into()), 0);
            set_pr(&h, 1, |pr| pr.state = PrState::Closed);
            h.wait(8 * DAY);
            restart(&h);
        } else {
            other_ideas(&h);
            ticks(&h, 3);
            assert_eq!(idea(&h).state, IdeaState::Asked);
            assert!(!idea(&h).ideas.contains("別の案"));
            choose(&h, &AttentionId(ID.into()), 0);
        }
        ticks(&h, 3);
        assert!(idea(&h).ideas.contains("空の入力"), "見せた文の案に戻す");
        let created = h.issues.created();
        assert_eq!((created.len(), idea_tracks(&h)), (1, 1));
        assert!(created[0].1.contains("空の入力"), "{}", created[0].1);
    }
}

/// 別の head の案が残っていても、今の head の合格では聞かない。
#[test]
fn ideas_of_another_head_are_not_asked() {
    let h = reviewing(false);
    pr_with_test_ideas(&h, 1);
    pause(&h);
    ticks(&h, 2);
    assert_eq!(h.review(1).state, PrReviewState::Judging);
    h.service.bot_test_put_idea(&IdeaRow {
        head: "h9".into(),
        ..idea(&h)
    });
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    resume(&h);
    ticks(&h, 3);
    assert!(test_ideas_attention(&h, 1).is_none());
    assert_eq!(h.writes(), ["label #1 merge:held", "label #1 queue"]);
}

/// レビューの記録を保存する前に落ちても、案は使われないだけで、読み直した結果から1回だけ聞く。
#[test]
fn a_crash_between_the_ideas_and_the_review_asks_once() {
    let h = reviewing(false);
    pr_with_test_ideas(&h, 1);
    let crash = catch_unwind(AssertUnwindSafe(|| {
        h.service.bot_test_crash_at("ideas_saved");
        h.tick();
    }));
    assert!(crash.is_err());
    assert_eq!(idea(&h).state, IdeaState::Waiting);
    assert!(test_ideas_attention(&h, 1).is_none());
    assert_eq!(h.review(1).state, PrReviewState::Reviewing);
    restart(&h);
    ticks(&h, 3);
    assert_eq!(idea(&h).state, IdeaState::Asked);
    assert_eq!(h.reviewer.requests().len(), 2);
    assert_eq!(h.writes(), ["label #1 merge:held", "label #1 queue"]);
}

/// 案の行のない判断待ち（前の版が開いたもの）は起動時に拾う。終わった行は30日残り、消えたあとに起こし直しても、
/// 同じ答えをもう1度採用しない。
#[test]
fn old_questions_are_picked_up_and_finished_rows_outlive_the_pickup() {
    let h = adopting();
    h.service.bot_test_drop_idea(ID);
    restart(&h);
    ticks(&h, 2);
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 1));
    // Issue の目印を消され、起こし直しても作らない。
    hide(&h, &[A]);
    for days in [1, 28] {
        h.wait(days * DAY);
        restart(&h);
        ticks(&h, 2);
        assert_eq!(idea(&h).end, Some(IdeaEnd::Adopted));
        assert_eq!(sends(&h), 1);
    }
    h.wait(DAY);
    h.tick();
    assert!(h.service.bot_test_idea(ID).is_none(), "30日で消える");
    restart(&h);
    ticks(&h, 2);
    assert!(h.service.bot_test_idea(ID).is_none());
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 1));
}

/// 「足さない」は終わりとして残る。
#[test]
fn a_declined_question_is_done() {
    let h = reviewing(false);
    pr_with_test_ideas(&h, 1);
    h.tick();
    choose(&h, &AttentionId(ID.into()), 1);
    h.tick();
    assert_eq!(idea(&h).end, Some(IdeaEnd::Declined));
    assert!(requests(&h).is_empty());
}

// ---- 採用の途中で落ちる ----

/// 作成の応答の直後・台帳の保存の直後・Track の保存の直後に落ちても、Issue と Track は1件ずつ。保存のあとなら、
/// 目印を消されても続けられる。応答の直後だけは、目印がなければ作らずに待つ。
#[test]
fn a_crash_during_the_adoption_never_makes_a_second_issue() {
    for (point, erased) in [
        ("answered:issue-create", false),
        ("answered:issue-create", true),
        ("sent:issue-create", false),
        ("sent:issue-create", true),
        ("ideas_issue_saved", true),
        ("ideas_track_saved", false),
        ("ideas_track_saved", true),
    ] {
        let h = adopting();
        crash_at(&h, point);
        if erased {
            hide(&h, &[A]);
        }
        ticks(&h, 5);
        assert_eq!(sends(&h), 1, "{point} {erased}");
        if point.starts_with("answered") && erased {
            assert_eq!(idea_tracks(&h), 0);
            h.wait(3600);
            ticks(&h, 3);
            assert_eq!(again(&h).len(), 1);
            assert_eq!(sends(&h), 1, "答えるまで作らない");
            continue;
        }
        assert_eq!(tracked_issue(&h), [issue(A)], "{point} {erased}");
        assert_eq!(idea(&h).end, Some(IdeaEnd::Adopted));
        assert_eq!(request_row(&h, ID).end, Some(RequestEnd::Tracked));
        // 台帳の番号と案の行の番号は、同じ書き込みで入る。
        assert_eq!(idea(&h).issue, request_row(&h, ID).issue);
    }
}

/// 送れなかった作成は、次の回に同じ行で1件だけできる。停止・再開・取り消しをまたいでも同じ。
#[test]
fn a_creation_that_was_not_sent_is_made_once_in_the_same_row() {
    for how in ["続ける", "再開", "取り消し", "保護"] {
        let h = adopting();
        fault(&h, Some(no_gh()), false, false);
        h.tick();
        let first = request_row(&h, ID);
        assert_eq!(first.state, IssuanceState::NotSent);
        fault(&h, None, false, false);
        if how == "保護" {
            h.service.bot_test_exclusion(this_repo_scope(), true);
            ticks(&h, 3);
            assert_eq!(h.issues.created().len(), 0);
            h.service.bot_test_clear_exclusions();
        } else if how != "続ける" {
            pause(&h);
            ticks(&h, 2);
            if how == "再開" {
                assert_eq!(drive(&h), deck_api::BotPhase::Paused);
                resume(&h);
            } else {
                cancel(&h);
            }
            assert_eq!(h.issues.created().len(), 0, "{how}");
        }
        ticks(&h, 3);
        assert_eq!(h.issues.created().len(), 1, "{how}");
        assert_eq!(tracked_issue(&h), [issue(A)]);
        let row = request_row(&h, ID);
        assert_eq!(row.operation_id, first.operation_id, "{how}");
        assert_eq!(states(&row), [AttemptState::NotSent, AttemptState::Applied]);
        // 許したのは今の世代。
        let now = h.service.bot_generation();
        assert_eq!(row.attempts[1].generation, now, "{how}");
    }
}

// ---- 作り直し ----

/// 応答の分からない作成は、5分後に見つからなくても作り直さず、1時間で1件だけ聞く。あとで見つかれば、聞いた
/// 判断待ちを理由つきで閉じ、その番号で Track を作る。
#[test]
fn an_unknown_creation_is_asked_about_once_and_settles_when_it_appears() {
    for after_asking in [false, true] {
        let h = adopting();
        fault(&h, Some(timeout()), true, true);
        h.tick();
        hide(&h, &[A]);
        h.wait(300);
        ticks(&h, 3);
        assert_eq!((sends(&h), again(&h).len()), (1, 0));
        if after_asking {
            h.wait(3600);
            ticks(&h, 5);
            let open = again(&h);
            assert_eq!(open.len(), 1);
            assert!(open[0].ask.contains("二重になり得る"));
            assert!(open[0].id.0.ends_with(&request_row(&h, ID).operation_id));
            assert_eq!(open[0].deadline, None);
        }
        hide(&h, &[]);
        h.wait(300);
        ticks(&h, 2);
        assert_eq!((sends(&h), again(&h).len()), (1, 0), "{after_asking}");
        assert_eq!(tracked_issue(&h), [issue(A)]);
        assert_eq!(request_row(&h, ID).end, Some(RequestEnd::Tracked));
    }
}

/// 元の Issue が停止中に見つかったら、開いたままの作り直しの判断待ちを停止中に閉じる。Track は再開後に作る。
#[test]
fn the_question_is_closed_even_while_paused() {
    let (h, asked) = asked_again();
    pause(&h);
    hide(&h, &[]);
    h.wait(20);
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    h.tick();
    assert!(again(&h).is_empty());
    let closed = lock(&h.service.inner).store.attention(&asked.id).unwrap();
    assert_eq!(closed.status, AttentionStatus::Dismissed);
    assert!(matches!(
        closed.answer,
        Some(AttentionAnswer::Dismiss(deck_api::DismissAnswer {
            reason: Some(_)
        }))
    ));
    assert_eq!(idea_tracks(&h), 0);
    resume(&h);
    ticks(&h, 2);
    assert_eq!(tracked_issue(&h), [issue(A)]);
}

/// 作り直すかを聞く直前に停止・保護が入ったら、開かない。解けたら1件だけ開く。
#[test]
fn a_pause_or_a_hold_right_before_asking_again_opens_nothing() {
    let h = adopting();
    fault(&h, Some(timeout()), true, true);
    h.tick();
    hide(&h, &[A]);
    h.wait(3600);
    h.service.bot_test_pause_at("open-attention");
    ticks(&h, 3);
    assert_eq!(again(&h).len(), 0, "停止中");
    // 結果の分からない作成が残るので、取り消したあとのリポジトリは保護に入る。
    drive(&h);
    cancel(&h);
    assert!(!h.service.bot_repo_writable(&repo()));
    ticks(&h, 3);
    assert_eq!(again(&h).len(), 0, "保護中");
    h.service.bot_test_clear_exclusions();
    ticks(&h, 3);
    assert_eq!(again(&h).len(), 1);
    assert_eq!(sends(&h), 1);
}

/// A の結果が分からず、作り直した B が成功し、あとで A が現れる。Track は B の1件で、番号はそれぞれの行に残る。
#[test]
fn a_late_original_after_a_recreation_is_only_recorded() {
    let (h, asked) = asked_again();
    choose(&h, &asked.id, 0);
    ticks(&h, 3);
    assert_eq!((sends(&h), h.issues.created().len()), (2, 2));
    assert_eq!(tracked_issue(&h), [issue(B)]);
    hide(&h, &[]);
    h.wait(300);
    ticks(&h, 3);
    let rows = requests(&h);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].issue, rows[1].issue), (Some(A), Some(B)));
    assert!(rows.iter().all(|r| r.state == IssuanceState::Settled));
    assert!(rows[0].note.as_deref().unwrap().contains("二重"));
    assert_ne!(rows[0].marker, rows[1].marker);
    assert_eq!(tracked_issue(&h), [issue(B)]);
    assert_eq!(idea(&h).issue, Some(B));
    assert_eq!(sends(&h), 2);
}

/// 作り直した B の結果も分からないうちに A が現れたら A を使い、あとで B が現れても変えない。
#[test]
fn the_first_issue_found_is_the_one_adopted() {
    let (h, asked) = asked_again();
    choose(&h, &asked.id, 0);
    {
        let mut fault = h.issues.1.lock().unwrap();
        fault.create = Some(timeout());
        fault.applied = true;
        fault.hide = vec![A as usize, B as usize];
    }
    ticks(&h, 2);
    assert_eq!((sends(&h), idea_tracks(&h)), (2, 0));
    hide(&h, &[B]);
    h.wait(300);
    ticks(&h, 2);
    assert_eq!(tracked_issue(&h), [issue(A)]);
    assert_eq!(requests(&h)[1].state, IssuanceState::Unresolved);
    hide(&h, &[]);
    h.wait(300);
    ticks(&h, 2);
    let rows = requests(&h);
    assert_eq!((rows[0].issue, rows[1].issue), (Some(A), Some(B)));
    assert_eq!(tracked_issue(&h), [issue(A)]);
    assert_eq!(idea(&h).issue, Some(A));
    assert_eq!(sends(&h), 2);
}

/// 作り直しの答えを2回処理しても（間で落ちても）、新しい要求は1つ。
#[test]
fn one_answer_starts_one_new_request() {
    for point in [
        "write:issue-create",
        "sending:issue-create",
        "sent:issue-create",
    ] {
        let (h, asked) = asked_again();
        choose(&h, &asked.id, 0);
        crash_at(&h, point);
        ticks(&h, 5);
        let rows = requests(&h);
        assert_eq!(rows.len(), 2, "{point}");
        assert_eq!(idea(&h).requests, [ID.to_string(), asked.id.0.clone()]);
        let made = if point.starts_with("sending") { 1 } else { 2 };
        assert_eq!(h.issues.created().len(), made, "{point}");
        assert_eq!(idea_tracks(&h), made - 1, "{point}");
    }
}

/// 「やめる」のあとに元の Issue が現れたら、番号を書いて閉じるだけで、Track は作らない。
#[test]
fn an_abandoned_adoption_never_makes_a_track() {
    let (h, asked) = asked_again();
    choose(&h, &asked.id, 1);
    ticks(&h, 3);
    assert_eq!(idea(&h).end, Some(IdeaEnd::Abandoned));
    assert_eq!(request_row(&h, ID).state, IssuanceState::Unresolved);
    hide(&h, &[]);
    h.wait(300);
    ticks(&h, 3);
    let row = request_row(&h, ID);
    assert_eq!(row.issue, Some(A));
    assert_eq!(row.state, IssuanceState::Settled);
    assert_eq!(row.end, Some(RequestEnd::Abandoned));
    assert_eq!((sends(&h), idea_tracks(&h)), (1, 0));
    assert_eq!(idea(&h).issue, None);
}

/// 作り直した B が送れないうちに、A が見つかるか「やめる」になったら、B は送らずに終える。
#[test]
fn an_unsent_recreation_ends_when_it_is_no_longer_needed() {
    for abandoned in [false, true] {
        let (h, asked) = asked_again();
        choose(&h, &asked.id, 0);
        h.issues.1.lock().unwrap().create = Some(no_gh());
        ticks(&h, 2);
        assert_eq!(requests(&h)[1].state, IssuanceState::NotSent);
        let sent = sends(&h);
        if abandoned {
            assert!(h.service.bot_idea_abandon(ID).unwrap());
        } else {
            // A は停止中に見つかる（番号を書くのと同じ書き込みで、B を終える）。
            pause(&h);
            hide(&h, &[]);
            h.wait(20);
            assert_eq!(drive(&h), deck_api::BotPhase::Paused);
            assert_eq!(idea(&h).issue, Some(A));
        }
        let unsent = &requests(&h)[1];
        assert_eq!(unsent.end, Some(RequestEnd::Unneeded), "{abandoned}");
        assert_eq!(unsent.state, IssuanceState::Settled);
        if !abandoned {
            resume(&h);
        }
        hide(&h, &[]);
        ticks(&h, 5);
        assert_eq!(sends(&h), sent, "{abandoned}: 送った");
        let tracks = if abandoned { vec![] } else { vec![issue(A)] };
        assert_eq!(tracked_issue(&h), tracks);
    }
}

/// 番号が決まったあとと、採用をやめたあとには、どの要求からも作らない。
#[test]
fn no_request_creates_an_issue_once_the_adoption_is_decided() {
    for abandoned in [false, true] {
        let (h, asked) = asked_again();
        let decided = match abandoned {
            true => h.service.bot_idea_abandon(ID),
            false => h.service.bot_idea_adopt(ID, A),
        };
        assert!(decided.unwrap());
        let new = crate::service::bot_control::NewIssue {
            repo: &repo(),
            request: &asked.id.0,
            idea: Some(ID),
            permit: h.service.bot_generation(),
            paced: true,
        };
        let made = h.service.bot_create_issue(&new, |_| panic!("送った"));
        match abandoned {
            true => assert!(made.is_err()),
            false => assert_eq!(made.ok(), Some(A)),
        }
        assert_eq!(requests(&h).len(), 1);
    }
}

/// 送っている間に要らなくなった作り直しは、`NotSent` を保存するときに終える。
#[test]
fn a_recreation_that_becomes_unneeded_while_sending_ends_when_it_fails() {
    let (h, asked) = asked_again();
    let new = crate::service::bot_control::NewIssue {
        repo: &repo(),
        request: &asked.id.0,
        idea: Some(ID),
        permit: h.service.bot_generation(),
        paced: true,
    };
    let sent = h.service.bot_create_issue(&new, |_| {
        assert!(h.service.bot_idea_adopt(ID, A).unwrap());
        Err(no_gh())
    });
    assert!(sent.is_err());
    assert_eq!(request_row(&h, &asked.id.0).end, Some(RequestEnd::Unneeded));
    ticks(&h, 3);
    assert_eq!(sends(&h), 1);
    assert_eq!(tracked_issue(&h), [issue(A)]);
}
