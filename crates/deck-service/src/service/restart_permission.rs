//! 再起動で答えられなくなった権限の確認を、出し直す（#331）。
//!
//! 作業や会話のセッションの権限の確認（CLI の `can_use_tool`）は、確認を出した CLI のプロセスに答えを
//! 返す。サービスを再起動するとプロセスがなくなるので、開いていた確認には答えられない。前は黙って
//! 取り下げていたので、判断待ちが理由もなく消えたように見えた。
//!
//! サービスを止めるとき（`Service::shutdown`、プロセスを閉じる前）に、開いていた確認を失効
//! （`superseded`）で閉じ、代わりに「作業を再開するか」の判断待ちを出す（`replaces` が前の確認を指す）。
//! 落ちたとき（SIGKILL など）は止めるときの処理が走らないので、次の起動のとき
//! （`Service::forget_owned_processes`）に同じことをする。再開を選ぶと、同じ
//! 会話を `--resume` で起こし直し、止まったことを知らせる。続きに同じ操作が要れば、CLI がもう一度
//! 確認を出す。セッションがほかの道（利用者が送った、dot が続きを頼んだ）で起き直したら、この判断待ちは
//! 失効で閉じる。
//!
//! 統括 dot が見ている作業でも出し直す。dot には止まったことだけを知らせ（`record_interrupted_workers`
//! が手すきの作業と同じに数える）、続きは頼まない。前は dot に任せて出し直さなかったが、dot が起きて
//! いないと判断待ちが出ないまま止まっていた。dot がその作業に送って起き直したら、上のとおり判断待ちは
//! 失効で閉じる。
//!
//! 作業が終わったとき、別のセッションが続けたとき、7日答えがないときは、定期整理が閉じる
//! （`attention_stale.rs`）。
//!
//! 判断待ちの ID は `restart-perm:<前の確認の ID>` にする。

use super::attention_stale::unneeded;
use super::bot_send::BotSent;
use super::*;

const PREFIX: &str = "restart-perm:";

/// 入力の見本を問いに載せる長さの上限。
const PREVIEW_MAX_CHARS: usize = 200;

/// 判断待ちの選択肢。先頭が再開。
pub(super) const OPTIONS: [&str; 2] = [
    "作業を再開する（必要ならもう一度確認が出ます）",
    "このままにする",
];

/// 確認を出したプロセスが止まると答えられなくなる、開いている権限の確認か。dot の書き込みの承認待ちは
/// CLI のプロセスを待たないので、再起動しても残す。保留の確認（#841）も同じ。
pub(super) fn lost_on_restart(item: &AttentionItem) -> bool {
    item.kind == AttentionKind::Permission
        && item.status == AttentionStatus::Open
        && !is_dot_write(&item.id)
        && !is_held_permission(&item.id)
}

pub(crate) fn is_restart_ask(id: &AttentionId) -> bool {
    id.0.starts_with(PREFIX)
}

/// 再開を選んだ答え。
fn resume_chosen(answer: Option<&AttentionAnswer>) -> bool {
    matches!(answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

/// 確認の対象（ツールの名前と、短くした入力）。
pub(super) fn what(old: &AttentionItem) -> String {
    let Some(permission) = &old.permission else {
        return "ツールの使用".into();
    };
    let preview: String = permission
        .input_preview
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(PREVIEW_MAX_CHARS)
        .collect();
    let preview = preview.trim();
    if preview.is_empty() {
        permission.tool_name.clone()
    } else {
        format!("{}：{preview}", permission.tool_name)
    }
}

/// 再起動で答えられなくなった `old` の代わりに出す判断待ち。
pub(super) fn reissued(old: &AttentionItem, now: Timestamp) -> AttentionItem {
    AttentionItem {
        id: AttentionId(format!("{PREFIX}{}", old.id.0)),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "Deck の再起動で、作業の権限の確認に答えられなくなりました（確認を出したプロセスが止まったため）。\n\
             止まった確認: {}\n\
             作業を再開すると同じ会話の続きから動き、同じ操作が要ればもう一度確認が出ます。",
            what(old)
        ),
        options: OPTIONS.iter().map(|o| (*o).to_owned()).collect(),
        multi_select: false,
        recommended: Some(0),
        work: old.work.clone(),
        session: old.session.clone(),
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        // 作業を進めるかは利用者が決めるので、期限で進めない。
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: None,
        replaces: Some(old.id.clone()),
        resolution: None,
        risk: None,
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: None,
    }
}

/// 再開を選んだときに、起こし直したセッションへ送る文。
fn resume_text(item: &AttentionItem, by_overnight: bool, via: &str) -> String {
    let stopped = item
        .ask
        .lines()
        .find_map(|line| line.strip_prefix("止まった確認: "))
        .unwrap_or("ツールの使用");
    let who = match by_overnight {
        true => "利用者が寝ている間のおやすみモードで、Deck が再開を選んだので",
        false => "利用者が再開を選んだので",
    };
    format!(
        "［Deck からの自動の知らせ］Deck のサービスの再起動で、権限の確認（{stopped}）に答えられないまま\
         前のターンが止まりました。{who}{via}、同じ会話を再開しています。途中までの作業を\
         確かめてから続けてください。同じ操作が要るなら、もう一度行えば確認が出ます。"
    )
}

/// 答えて閉じた `item` を、もう一度開くときの形。
fn again_open(item: &AttentionItem, now: Timestamp) -> AttentionItem {
    AttentionItem {
        id: AttentionId(format!("{}~{:x}", item.id.0, now.unix_secs())),
        status: AttentionStatus::Open,
        answer: None,
        resolved_at: None,
        resolution: None,
        display: None,
        created_at: now,
        ..item.clone()
    }
}

impl Service {
    /// 答えられなくなった権限の確認 `item` を失効で閉じ、`reissue` なら代わりに再開の判断待ちを出す。
    /// 閉じるのと出し直すのは1つにまとめて記録する（間で落ちて判断待ちが消えないように）。
    pub(super) fn supersede_lost_permission(
        &self,
        inner: &mut Inner,
        now: Timestamp,
        item: &AttentionItem,
        reissue: bool,
    ) -> Result<(), StoreError> {
        // Codex には再開の問いを出さないので、わけを残さないと、前提が変わったように読める。
        let codex = item
            .permission
            .as_ref()
            .is_some_and(|p| p.approval.is_some());
        let closed = if codex {
            unneeded(&item.id, "Deck の再起動で答えられなくなった", now)
        } else {
            DeckEvent::AttentionResolved(AttentionResolved {
                id: item.id.clone(),
                status: AttentionStatus::Dismissed,
                answer: None,
                resolved_at: now,
                resolution: Some(AttentionResolution::Superseded),
            })
        };
        let mut events = vec![closed];
        if reissue {
            events.push(DeckEvent::AttentionOpened(reissued(item, now)));
        }
        self.record_all(inner, now, events)
    }

    /// サービスを止める前に、持っているセッションの開いている権限の確認を閉じ、再開の判断待ちを出す。
    /// プロセスを閉じると確認は理由なしで取り下がり、次の起動で出し直せなくなるので、閉じる前に呼ぶ。
    pub(super) fn supersede_permissions_on_stop(&self, held: &[SessionId]) {
        let now = self.clock.now();
        // bot 一時停止（#773 §5）：フェンスが閉じていれば、古い確認は閉じるが、再開の判断待ちは出さない。
        let may_ask = self.bot_running();
        let mut inner = lock(&self.inner);
        let Ok(state) = inner.store.state() else {
            return;
        };
        let bot_origins = bot_origin_ids(
            inner
                .store
                .bot_docs(deck_store::BotTable::SessionOrigins)
                .unwrap_or_default(),
        );
        for item in state.open_attention {
            let mine = item.session.as_ref().is_some_and(|id| held.contains(id));
            if !mine || !lost_on_restart(&item) {
                continue;
            }
            // 抑えるのは bot 所有のセッションだけ（手動セッションは停止中でも再開の判断待ちを出す）。
            let live = state.sessions.iter().any(|s| {
                item.session.as_ref() == Some(&s.id)
                    && !is_ended(s.state)
                    && s.provider != Provider::Codex
                    && (may_ask || !is_bot_owned(s, &bot_origins))
            });
            if let Err(error) = self.supersede_lost_permission(&mut inner, now, &item, live) {
                eprintln!(
                    "deck-service: {} を再起動で答えられなくなった確認として閉じられない: {error}",
                    item.id
                );
            }
        }
    }

    /// 再開の判断待ちの答えを返す。再開を選んでいれば、セッションを起こし直して知らせる。
    /// `runtime` のロックを持ったまま呼ぶ。
    pub(super) fn deliver_restart_answer(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) -> Result<(), ApiError> {
        if !resume_chosen(item.answer.as_ref()) {
            return Ok(());
        }
        let Some(session) = &item.session else {
            return Ok(());
        };
        let resumed = self.resume_after_restart(runtime, session, item);
        self.pump_locked(runtime);
        // 答えはもう閉じたので、選び直せるように同じ判断待ちを出し直す。
        let (again, result) = match resumed {
            Ok(BotSent::Sent(_) | BotSent::Queued(_)) => return Ok(()),
            // 答えを閉じたあとで bot が止まったか、保護された。失敗ではないので、理由も「出し直した」印も付けず、
            // 解けたあとにおやすみモードがもう一度選べるようにする（#773）。
            Ok(BotSent::Held) => {
                self.forget_overnight_decision(&item.id);
                (self.reopen_held_ask(item), Err(self.bot_refusal()))
            }
            // 届いていれば、選び直すと同じ文が2回になる。出し直さず、会話を見るよう知らせる。
            Ok(BotSent::Unconfirmed) => {
                self.tell_unconfirmed_resume(session);
                return Err(agent_error(AgentError::DeliveryUnknown));
            }
            Err(error) => (self.reopen_restart_ask(item, &error.message), Err(error)),
        };
        if let Err(store) = again {
            eprintln!("deck-service: {session} の再開の判断待ちを出し直せない: {store}");
        }
        result
    }

    /// 再起動で止まったセッションに再開の文を書いたが、届いたか分からないことを、全体の流れに1行出す。
    pub(super) fn tell_unconfirmed_resume(&self, session: &SessionId) {
        self.tell_resume(
            session,
            "再起動で止まった作業に続きを頼んだが、届いたか分からない。二重に届くのを避けるため、送り直して\
             いない。会話を見て確かめ、続いていなければ、もう1度送る",
        );
    }

    /// 止まった作業に続きを頼めなかったことを、全体の流れに1行出す。
    pub(super) fn tell_resume(&self, session: &SessionId, summary: &str) {
        let now = self.clock.now();
        let entry = DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at: now,
            kind: TimelineKind::MessageSummary,
            summary: summary.into(),
            work: None,
            session: Some(session.clone()),
        });
        let mut inner = lock(&self.inner);
        if let Err(error) = self.record(&mut inner, now, entry) {
            eprintln!("deck-service: {session} に続きを頼めなかったことを記録できない: {error}");
        }
    }

    /// 再起動で止まったセッションを起こし直し、止まったことを知らせる。Deck が選んだ再開は bot の仕事なので、
    /// ほかの bot の文と同じ入口で送る（#773）。
    fn resume_after_restart(
        &self,
        runtime: &mut dyn AgentRuntime,
        session: &SessionId,
        item: &AttentionItem,
    ) -> Result<BotSent, ApiError> {
        if self.draining() {
            return Err(conflict(
                "サービスの入れ替え中なので、いまは再開しない。入れ替えのあとでもう一度選ぶ",
            ));
        }
        let by_deck = self.decided_overnight(&item.id);
        let text = resume_text(item, by_deck, &self.via_note(&item.id));
        if by_deck {
            return self.bot_send_to_session(runtime, session, &text, &[]);
        }
        // 利用者が再開を選んだときだけ、手動の作業のままにする。
        self.revive_if_unknown(runtime, session, StartedBy::Manual, false)?;
        self.ensure_not_restoring(session)?;
        match self.send_noting(runtime, session, &text, &[]) {
            Ok(outcome) => Ok(BotSent::Sent(outcome)),
            Err(AgentError::DeliveryUnknown) => Ok(BotSent::Unconfirmed),
            Err(error) => Err(agent_error(error)),
        }
    }

    /// 停止か保護で行えなかった再開の判断待ちを、同じ問いのまま開き直す。閉じた ID には答え直せないので、ID だけを
    /// 変える。
    fn reopen_held_ask(&self, item: &AttentionItem) -> Result<(), StoreError> {
        let again = again_open(item, self.clock.now());
        let mut inner = lock(&self.inner);
        self.record(
            &mut inner,
            again.created_at,
            DeckEvent::AttentionOpened(again),
        )
    }

    /// 再開できなかった判断待ちを、理由を添えて出し直す。
    fn reopen_restart_ask(&self, item: &AttentionItem, reason: &str) -> Result<(), StoreError> {
        let now = self.clock.now();
        let mut again = again_open(item, now);
        again.replaces = Some(item.id.clone());
        let base = item
            .ask
            .split_once("\n\n再開できませんでした")
            .map_or(item.ask.as_str(), |(base, _)| base);
        again.ask = format!("{base}\n\n再開できませんでした: {reason}");
        let mut inner = lock(&self.inner);
        self.record(&mut inner, now, DeckEvent::AttentionOpened(again))
    }

    /// `session` の開いている再開の判断待ちを、失効で閉じる。セッションが起き直したときと、終わったときに
    /// 呼ぶ。
    pub(super) fn close_restart_asks(&self, session: &SessionId) -> Result<(), StoreError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        self.close_restart_asks_locked(&mut inner, now, session)
    }

    /// 再起動で止まった `session` を、利用者が自分で進めたか閉じた。古い「続き」を頼まないように、中断の一覧から
    /// 外し、再開の判断待ちを閉じる（保護が解けるのを待つ間は、どちらも何日も残り得る）。
    pub(super) fn user_moved(&self, session: &SessionId) -> Result<(), StoreError> {
        if lock(&self.dot_workers).drop_interrupted(session) {
            self.record_restart_handling(
                session,
                deck_api::RestartAction::Left,
                super::restart_record::reason::USER_MOVED,
            );
        }
        self.drop_waiting_resume(session)?;
        self.close_restart_asks(session)
    }

    /// [`Self::close_restart_asks`] の、`inner` を持っているときの形。
    pub(super) fn close_restart_asks_locked(
        &self,
        inner: &mut Inner,
        now: Timestamp,
        session: &SessionId,
    ) -> Result<(), StoreError> {
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|a| is_restart_ask(&a.id) && a.session.as_ref() == Some(session))
            .map(|a| a.id)
            .collect();
        for id in open {
            let resolved = AttentionResolved {
                id,
                status: AttentionStatus::Dismissed,
                answer: None,
                resolved_at: now,
                resolution: Some(AttentionResolution::Superseded),
            };
            self.record(inner, now, DeckEvent::AttentionResolved(resolved))?;
        }
        Ok(())
    }
}

/// セッションの起動元（#773）。bot が起こした作業（統括の指示・Deck の自動起動で dot が受け持つもの）か、
/// 利用者の手動かを、起動のときに保存する。プロバイダーが同じでも、起動元で分ける。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SessionOrigin {
    pub session: String,
    /// 起こした bot（dot の ID）。手動なら `None`。
    pub bot: Option<String>,
    /// 起動したときのプロバイダー（診断用。判別には使わない）。
    pub provider: serde_json::Value,
    /// bot が仕事を頼んだ（`user_run.rs`、#1455）。手動で始めた会話と、担当の bot なしで Deck が始めた会話に付く。
    /// 前の版は読み飛ばす。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bot_work: bool,
}

impl SessionOrigin {
    pub(super) fn new(session: &SessionId, bot: Option<String>) -> Result<Self, ApiError> {
        Ok(Self {
            session: session.0.clone(),
            bot,
            provider: serde_json::to_value(deck_api::Provider::ClaudeCode)
                .map_err(super::internal)?,
            bot_work: false,
        })
    }

    /// bot が始めたか、bot が仕事を頼んだ会話か。
    pub(super) fn is_bots(&self) -> bool {
        self.bot.is_some() || self.bot_work
    }
}

/// 保存した起動元のうち、bot が起こしたセッションの ID。読めなければ空（抑制の対象を増やさない）。
pub(super) fn bot_origin_ids(docs: Vec<(String, String)>) -> std::collections::HashSet<String> {
    docs.into_iter()
        .filter_map(|(_, body)| serde_json::from_str::<SessionOrigin>(&body).ok())
        .filter(|origin| origin.bot.is_some())
        .map(|origin| origin.session)
        .collect()
}

/// bot 所有のセッションか。統括 bot の役割か、保存した起動元が bot のもの。利用者の手動セッションは、同じ
/// プロバイダーでも含めない。一時停止中の再提示抑制の対象はこれだけにする。
pub(super) fn is_bot_owned(
    session: &deck_api::AgentSession,
    bot_origins: &std::collections::HashSet<String>,
) -> bool {
    session.role == Some(deck_api::SessionRole::Coordinator) || bot_origins.contains(&session.id.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 仕事を頼んだ印の付いた行も、前の版（この欄を知らない）が読める。利用者の会話には、欄を足さない。
    #[test]
    fn a_row_marked_with_bot_work_is_still_read_by_the_previous_version() {
        #[derive(serde::Deserialize)]
        struct Before {
            session: String,
            bot: Option<String>,
            #[allow(dead_code)]
            provider: serde_json::Value,
        }
        let mut origin = SessionOrigin::new(&SessionId("a".into()), None).unwrap();
        let plain = serde_json::to_string(&origin).unwrap();
        assert!(!plain.contains("bot_work"), "{plain}");
        assert!(!origin.is_bots());
        origin.bot_work = true;
        assert!(origin.is_bots());
        let body = serde_json::to_string(&origin).unwrap();
        let before: Before = serde_json::from_str(&body).unwrap();
        assert_eq!((before.session.as_str(), before.bot), ("a", None));
        assert!(bot_origin_ids(vec![("a".into(), body)]).is_empty());
    }

    #[test]
    fn only_origins_launched_by_a_bot_count_as_bot_owned() {
        let doc = |id: &str, bot: Option<&str>| {
            (
                id.to_string(),
                serde_json::to_string(&SessionOrigin {
                    session: id.into(),
                    bot: bot.map(Into::into),
                    provider: serde_json::json!("claude_code"),
                    bot_work: false,
                })
                .unwrap(),
            )
        };
        let ids = bot_origin_ids(vec![
            doc("bot-1", Some("dot-a")),
            doc("manual-1", None),
            ("broken".into(), "{".into()),
        ]);
        assert_eq!(ids, ["bot-1".to_string()].into_iter().collect());
    }

    fn reissued_ask() -> AttentionItem {
        reissued(
            &AttentionItem {
                id: AttentionId("p1".into()),
                kind: AttentionKind::Permission,
                status: AttentionStatus::Open,
                ask: String::new(),
                options: vec![],
                multi_select: false,
                recommended: None,
                work: None,
                session: Some(SessionId("s".into())),
                permission: None,
                answer: None,
                created_at: Timestamp::from_unix_secs(0).unwrap(),
                resolved_at: None,
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces: None,
                resolution: None,
                risk: None,
                high_impact: None,
                touches_main: None,
                by_policy: None,
                reversal: None,
                display: None,
                suggestion: None,
            },
            Timestamp::from_unix_secs(10).unwrap(),
        )
    }

    #[test]
    fn the_reissued_ask_points_at_the_old_one_and_waits() {
        let item = reissued_ask();
        assert!(is_restart_ask(&item.id));
        assert_eq!(item.id.0, "restart-perm:p1");
        assert_eq!(item.replaces, Some(AttentionId("p1".into())));
        assert_eq!(item.session, Some(SessionId("s".into())));
        assert_eq!(item.kind, AttentionKind::Decision);
        assert_eq!(item.on_timeout, TimeoutDefault::Hold);
        assert!(item.deadline.is_none());
        assert!(resume_text(&item, false, "").contains("権限の確認（ツールの使用）"));
    }

    #[test]
    fn only_the_first_option_resumes() {
        let choice = |indexes: Vec<u32>| {
            Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes,
                edits: None,
                reason: None,
            }))
        };
        assert!(resume_chosen(choice(vec![0]).as_ref()));
        assert!(!resume_chosen(choice(vec![1]).as_ref()));
        assert!(!resume_chosen(None));
    }
}
