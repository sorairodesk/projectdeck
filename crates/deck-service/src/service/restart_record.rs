//! 再起動のあと、Deck がセッションをどう扱ったかを記録する（#491）。
//!
//! 起動のあと（`report_interrupted_workers`）に、前のサービスが止まったときに残したセッションを、
//! 続きを頼む・dot に知らせる・PR の知らせを待つ・利用者の判断待ちにする・何もしない、のどれかで扱う。
//! 落ちたとき（止めるときの記録がない）は、次の起動（`forget_owned_processes`）で扱いを決める。
//! 作業セッションのどの扱いも、理由と時刻をつけてセッションの版に載せる（`AgentSession::restart_handling`）。保存先が
//! 次の扱いまで持つので、画面のセッション・Track と統括 dot の `deck_state` から読める。

use deck_api::{RestartAction, RestartHandling};

use super::*;

/// 扱いの理由。画面と dot にそのまま出す。
pub(super) mod reason {
    pub(crate) const RESUMED: &str = "ターンの途中で止まったので、同じ会話の続きを頼んだ";
    pub(crate) const RESUMED_PAUSED: &str =
        "版の切り替えの準備で止めたので、同じ会話の続きを頼んだ";
    pub(crate) const RESUME_STUCK: &str = "版の切り替えの準備で止めたが、前の書き込みが届いたか分からないプロセスなので、続きを頼めなかった。閉じてから送る";
    pub(crate) const RESUMED_AUTO: &str =
        "ターンの途中で止まった、Deck が自動で始めた作業なので、同じ会話の続きを頼んだ";
    pub(crate) const RESUME_FAILED_DOT: &str =
        "ターンの途中で止まり、続きを頼めなかったので、dot に知らせた";
    pub(crate) const RESUME_FAILED_ALONE: &str = "ターンの途中で止まり、続きを頼めなかった。知らせる dot がいないので、止まったままなら取り残しの見張りが知らせる";
    pub(crate) const RESUME_UNCONFIRMED_DOT: &str = "ターンの途中で止まり、続きを頼んだが、届いたか分からない。送り直さずに、会話を見て確かめるよう dot に知らせた";
    pub(crate) const RESUME_UNCONFIRMED_ALONE: &str = "ターンの途中で止まり、続きを頼んだが、届いたか分からない。送り直していないので、会話を見て確かめる";
    pub(crate) const BUSY_ALONE: &str = "ターンの途中で止まったが、知らせる dot がいない。止まったままなら取り残しの見張りが知らせる";
    pub(crate) const IDLE_DOT: &str = "手すきで止まったので、dot に知らせた";
    pub(crate) const IDLE_ALONE: &str =
        "手すきで止まった。知らせる dot がいないので、そのままにした";
    pub(crate) const AWAITING_PR: &str =
        "手すきで止まった。開いた PR の結果を待っているので、PR の知らせで起き直す";
    pub(crate) const PR_FINISHED: &str = "PR が merge か close で済んでいるので、そのままにした";
    pub(crate) const LIMIT_MOVED: &str =
        "利用枠が切れて止まり、次のアカウントの新しい会話で続けるので、そのままにした";
    pub(crate) const LIMIT_WAITS: &str =
        "利用枠が切れて止まり、枠が戻ったら同じ会話で続けるので、そのままにした";
    pub(crate) const MESSAGE_HANDED: &str =
        "手すきで止まったが、起動のあとに発言が渡って続いているので、知らせていない";
    pub(crate) const USER_CLOSED: &str =
        "手すきで止まり、bot に知らせる前に閉じたので、知らせていない";
    pub(crate) const WORK_FINISHED: &str = "Track が Done かしまわれているので、そのままにした";
    pub(crate) const WITHDRAWN: &str =
        "続きを頼む前に、Track が採用（Todo・作業中・Preview）から外れたので、頼んでいない";
    pub(crate) const PROJECT_REMOVED: &str =
        "ターンの途中で止まったが、続きを頼む前に企画を外したので、頼んでいない";
    pub(crate) const USER_MOVED: &str = "ターンの途中で止まったが、続きを頼む前に利用者が発言したか、閉じたか、同じ作業を新しく始めたので、頼んでいない";
    pub(crate) const ASKED: &str =
        "権限の確認を待っていたので、作業を再開するかを利用者の判断待ちにした";
    pub(crate) const ASKED_DOT: &str = "権限の確認を待っていたので、作業を再開するかを利用者の判断待ちにした。dot には止まったことだけ知らせた";
    pub(crate) const CRASHED_ASKED: &str = "前のサービスが落ちた。権限の確認を待っていたので、作業を再開するかを利用者の判断待ちにした";
    pub(crate) const EXECUTOR_GUARDED: &str = "Deck の再起動で止まった。前の Codex がまだ終わったと確かめられないので、作業フォルダは使わせない。確かめられたら終わりにする（PC を再起動すると確かめられる）";
    /// 終わる途中だったもの。確かめられたら [`EXECUTOR_ENDING`] にする。
    pub(crate) const EXECUTOR_ENDING_GUARDED: &str = "終わらせている途中に Deck が止まった。前の Codex がまだ終わったと確かめられないので、作業フォルダは使わせない。確かめられたら終わりにする（PC を再起動すると確かめられる）";
    // 次の3つは、保存した文で見分ける（[`super::ended_by_restart`]）。変えるなら、前の文も残す。
    pub(crate) const EXECUTOR_ENDING: &str =
        "終わらせている途中に Deck が止まった。Codex の会話は起こし直せない";
    pub(crate) const EXECUTOR_GONE: &str = "Deck の再起動で終わった。Codex の会話は起こし直せない";
    pub(crate) const EXECUTOR_ELSEWHERE: &str =
        "別の PC で動いていたので、終わりにした。Codex の会話は起こし直せない";
    pub(crate) const CRASHED: &str = "前のサービスが落ちたので、止まる前の様子が分からない。止まったままなら取り残しの見張りが知らせる";
}

/// `session` に再起動のあとの扱いを載せる。
pub(super) fn handled(
    session: &mut AgentSession,
    now: Timestamp,
    action: RestartAction,
    reason: &str,
) {
    session.restart_handling = Some(RestartHandling {
        at: now,
        action,
        reason: reason.into(),
    });
}

/// Deck の再起動で終わった、起こし直せない会話か（Codex）。作業そのものの失敗と分けるため。
pub(super) fn ended_by_restart(session: &AgentSession) -> bool {
    let handling = session.restart_handling.as_ref();
    is_ended(session.state)
        && handling.is_some_and(|handling| {
            [
                reason::EXECUTOR_ENDING,
                reason::EXECUTOR_GONE,
                reason::EXECUTOR_ELSEWHERE,
            ]
            .contains(&handling.reason.as_str())
        })
}

/// `session` に、開いている「作業を再開するか」の判断待ちがあるか。
pub(super) fn asked_to_restart(state: &StoredState, session: &SessionId) -> bool {
    state.open_attention.iter().any(|a| {
        a.session.as_ref() == Some(session) && super::restart_permission::is_restart_ask(&a.id)
    })
}

impl Service {
    /// 再起動のあとの扱いを、`session` の今の版に載せて記録する。作業セッションだけに残す（止めたときに
    /// ターンの途中だった会話や dot のセッションも、同じ一覧で扱われるため）。セッションが見つからない・
    /// 記録できないときはログに残すだけにする（扱い自体はもう済んでいる）。1件を読む道がないので状態を
    /// 読むが、起動のあとに止まったセッションの数だけなので重くない。
    pub(super) fn record_restart_handling(
        &self,
        session: &SessionId,
        action: RestartAction,
        reason: &str,
    ) {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let current = inner
            .store
            .state()
            .ok()
            .and_then(|state| state.sessions.into_iter().find(|s| &s.id == session));
        let Some(mut current) = current.filter(|s| s.role == Some(SessionRole::Work)) else {
            return;
        };
        handled(&mut current, now, action, reason);
        if let Err(error) = self.record(&mut inner, now, DeckEvent::SessionUpdated(current)) {
            eprintln!(
                "deck-service: {} の再起動のあとの扱いを記録できない: {error}",
                session.0
            );
        }
    }
}
