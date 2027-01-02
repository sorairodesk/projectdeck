//! 答えのない許可を保留にして作業を先へ進め、あとで許可されたらその操作だけを1回通す（#841）。

use std::path::PathBuf;

use crate::common::*;
use crate::limit_move::{
    TEAM_FIRST, deck, in_state, last_session, look, started, stop_by_limit, track_id,
};
use deck_agent::PermissionDecision;

const INSTALL: &str = "npm install leftpad";
const HELD: &str = "保留にしました";
const STILL: &str = "まだ利用者の許可を待っています";
const ALLOWED: &str = "利用者が許可しました";

/// 作業フォルダのある、`work-autonomy` の作業セッション。
struct Work {
    h: Harness,
    id: SessionId,
    dir: PathBuf,
    turns: std::cell::Cell<u32>,
}

impl Work {
    async fn new() -> Self {
        Self::on(harness()).await
    }

    async fn on(h: Harness) -> Self {
        let dir = tempfile::tempdir().unwrap().keep();
        std::fs::create_dir(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/work\n").unwrap();
        std::fs::write(dir.join("deploy.sh"), "echo 1\n").unwrap();
        h.runtime.0.lock().unwrap().holdable = true;
        h.service.poll_works().unwrap();
        let id = h.start(SessionRole::Work, "start").await.session.id;
        let work = Self {
            h,
            id,
            dir,
            turns: std::cell::Cell::new(0),
        };
        work.is(SessionState::Working);
        work
    }

    fn is(&self, state: SessionState) {
        let mut now = session(&self.id.0, state);
        now.role = Some(SessionRole::Work);
        now.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        now.cwd = Some(self.dir.display().to_string());
        now.observed = Some(SessionObservation {
            at: self.h.clock.now(),
            source: ObservationSource::AgentsCli,
        });
        self.h.emit(vec![DeckEvent::SessionUpdated(now)]);
    }

    /// 起動し直したあとの偽物に、会話のプロセスを持たせる（持たないと、答えを受け取れない）。
    fn owns_the_process(&self) {
        let mut runtime = self.h.runtime.0.lock().unwrap();
        runtime.fake.owned.push(self.id.clone());
    }

    /// CLI が権限の確認を出す。
    fn asks(&self, request: &str, command: &str) {
        self.asks_with(request, serde_json::json!({ "command": command }));
    }

    fn asks_with(&self, request: &str, input: serde_json::Value) {
        let mut item = permission(request, &self.id.0);
        item.created_at = self.h.clock.now();
        item.ask = "Bash を使ってよいですか（パッケージの導入）".into();
        item.risk = Some(RiskTier::Irreversible);
        item.permission.as_mut().unwrap().input_preview = input.to_string();
        self.h.emit(vec![DeckEvent::AttentionOpened(item)]);
    }

    /// `command` の確認が10分答えのないまま閉じる。
    fn times_out(&self, request: &str, command: &str) {
        self.asks(request, command);
        self.h.advance(PERMISSION_WAIT_SECS);
    }

    fn turn_ends(&self, is_error: bool, stop_reason: Option<&str>) {
        self.turns.set(self.turns.get() + 1);
        self.h.emit(vec![DeckEvent::TurnFinished(TurnFinished {
            session: self.id.clone(),
            turn_id: None,
            is_error,
            stop_reason: stop_reason.map(Into::into),
            duration_ms: 1,
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
                cost_usd: 0.0,
            },
            models: Vec::new(),
        })]);
        self.is(SessionState::Idle);
        self.h.service.pump_runtime();
    }

    async fn open(&self) -> Vec<AttentionItem> {
        self.h.state().await.attention
    }

    /// 開いている、ただ1つの保留。
    async fn held(&self) -> AttentionItem {
        let mut open = self.open().await;
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(is_held_permission(&open[0].id), "{open:?}");
        open.remove(0)
    }

    /// 保留を許可し、知らせを会話に渡す。
    async fn allows_held(&self, k: &str) -> AttentionItem {
        let held = self.held().await;
        let closed: AttentionItem = read(answer(&self.h, &held.id, allow(), k).await).await;
        self.turn_ends(false, None);
        self.is(SessionState::Working);
        closed
    }

    /// `request` への答え。
    fn answer_to(&self, request: &str) -> Option<PermissionDecision> {
        self.h
            .runtime
            .calls()
            .into_iter()
            .rev()
            .find_map(|call| match call {
                RuntimeCall::AnswerPermission {
                    request_id,
                    decision,
                    ..
                } if request_id == request => Some(decision),
                _ => None,
            })
    }

    fn passed(&self, request: &str) -> bool {
        matches!(
            self.answer_to(request),
            Some(PermissionDecision::Allow {
                remember: false,
                updated_input: None
            })
        )
    }

    fn refusal(&self, request: &str) -> String {
        match self.answer_to(request) {
            Some(PermissionDecision::Deny { message } | PermissionDecision::Expire { message }) => {
                message
            }
            other => panic!("{request}: {other:?}"),
        }
    }

    fn told(&self, text: &str) -> usize {
        let sent = self.h.sent();
        sent.iter().filter(|(_, sent)| sent.contains(text)).count()
    }

    async fn lines(&self, text: &str) -> usize {
        let page: TimelinePage = read(self.h.get("/v2/timeline?limit=100").await).await;
        let entries = page.entries.iter();
        entries.filter(|e| e.summary.contains(text)).count()
    }

    async fn closed(&self, request: &str) -> AttentionItem {
        let list: ResolvedAttentionList = read(self.h.get("/v2/attention/resolved").await).await;
        let id = format!("a-{request}");
        list.items.into_iter().find(|i| i.id.0 == id).unwrap()
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 受け入れ条件の1つ目：会話は断りの文を受けて先へ進め、保留が1件、期限なしで残る。
#[tokio::test]
async fn an_unanswered_permission_is_held_while_the_work_goes_on() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    assert!(work.refusal("r1").contains(HELD));
    let held = work.held().await;
    assert_eq!(held.deadline, None);
    assert_eq!(held.replaces, Some(AttentionId("a-r1".into())));
    assert_eq!(held.risk, Some(RiskTier::Irreversible));
    let display = held.display.clone().unwrap();
    assert!(display.title.contains("あとから1回だけ"), "{display:?}");
    assert!(held.ask.contains("（パッケージの導入）"), "{}", held.ask);
    assert!(!display.can_remember && !display.can_edit);
    // ほかの手順の確認は、今までどおり動く。
    work.asks("r2", "npm install other");
    let other = AttentionId("a-r2".into());
    read::<AttentionItem>(answer(&work.h, &other, allow(), "k").await).await;
    assert!(work.passed("r2"));
    // いつまでも待つ。
    work.h.advance(24 * 3600);
    assert_eq!(work.held().await.id, held.id);
}

/// 受け入れ条件の2つ目と3つ目：許可は会話に届き、見せた入力だけが1回だけ通る。
#[tokio::test]
async fn an_allowed_step_passes_once_with_the_input_that_was_shown() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    let closed = work.allows_held("k1").await;
    assert_eq!(closed.status, AttentionStatus::Answered);
    assert_eq!(work.told(ALLOWED), 1);
    assert_eq!(work.told(INSTALL), 1);

    // 違う入力は、ふつうに聞く。
    for (request, input) in [
        ("x1", serde_json::json!({ "command": "npm install other" })),
        (
            "x2",
            serde_json::json!({ "command": INSTALL, "timeout": 5 }),
        ),
    ] {
        work.asks_with(request, input);
        assert_eq!(work.answer_to(request), None, "{request}");
    }
    // 説明の文だけが違うのは、同じ操作。
    let again = serde_json::json!({ "command": INSTALL, "description": "入れる" });
    work.asks_with("r2", again.clone());
    assert!(work.passed("r2"));
    let seen = work.closed("r2").await;
    assert_eq!(seen.replaces, Some(closed.id.clone()));
    assert_eq!(
        seen.display.unwrap().answer_summary.as_deref(),
        Some("許可（保留のときの答え）")
    );
    assert_eq!(work.lines("保留のときの答えで許可した").await, 1);
    // 2回目は聞く。
    work.asks_with("r3", again);
    assert_eq!(work.answer_to("r3"), None);
    // 同じ答えの送り直しは、効かない。
    read::<AttentionItem>(answer(&work.h, &closed.id, allow(), "k1").await).await;
    error(
        answer(&work.h, &closed.id, allow(), "k2").await,
        ApiErrorKind::Conflict,
    )
    .await;
    work.asks("r4", INSTALL);
    assert_eq!(work.answer_to("r4"), None);
}

#[tokio::test]
async fn another_conversation_cannot_use_the_answer() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    let other = work.h.start(SessionRole::Work, "other").await.session.id;
    let mut item = permission("o1", &other.0);
    item.permission.as_mut().unwrap().input_preview =
        serde_json::json!({ "command": INSTALL }).to_string();
    work.h.emit(vec![DeckEvent::AttentionOpened(item)]);
    assert_eq!(work.answer_to("o1"), None);
}

#[tokio::test]
async fn a_refusal_reaches_the_conversation() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    let held = work.held().await;
    let deny = AttentionAnswer::Deny(DenyAnswer {
        message: "yarn を使う".into(),
    });
    read::<AttentionItem>(answer(&work.h, &held.id, deny, "k").await).await;
    work.turn_ends(false, None);
    assert_eq!(work.told("利用者が断りました"), 1);
    assert_eq!(work.told("理由: yarn を使う"), 1);
    work.is(SessionState::Working);
    work.asks("r2", INSTALL);
    assert_eq!(work.answer_to("r2"), None, "拒否は、次の確認を閉じない");
}

/// 許可が効くのは、知らせを渡したターンが終わるまで。途中で止まったターンは、続きで行える。
#[tokio::test]
async fn an_answer_lasts_until_the_turn_that_heard_it_ends() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    for (is_error, why) in [
        (false, Some("process_exited")),
        (false, Some("interrupted")),
        (false, Some("overtaken")),
        (true, None),
    ] {
        work.turn_ends(is_error, why);
    }
    assert_eq!(work.lines("行われなかった").await, 0);
    work.turn_ends(false, None);
    assert_eq!(work.lines("許可したが、行われなかった").await, 1);
    work.is(SessionState::Working);
    work.asks("r2", INSTALL);
    assert_eq!(work.answer_to("r2"), None);
}

/// 知らせを渡す前に、会話が自分で同じ操作を聞いたら、その許可で通し、知らせは送らない。
#[tokio::test]
async fn an_answer_used_before_its_notice_drops_the_notice() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    let held = work.held().await;
    read::<AttentionItem>(answer(&work.h, &held.id, allow(), "k").await).await;
    work.asks("r2", INSTALL);
    assert!(work.passed("r2"));
    work.turn_ends(false, None);
    assert_eq!(work.told(ALLOWED), 0);
    assert_eq!(work.lines("行われなかった").await, 0);
}

#[tokio::test]
async fn a_cancelled_notice_or_an_interrupt_ends_the_answer() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    let held = work.held().await;
    read::<AttentionItem>(answer(&work.h, &held.id, allow(), "k").await).await;
    let path = format!("/v2/sessions/{}/queue", work.id);
    let queue: QueuedMessageList = read(work.h.get(&path).await).await;
    let row = &queue.messages[0].id;
    let request = Request::delete(format!("/v2/queued-messages/{}", row.0));
    let request = request
        .header(header::HOST, "127.0.0.1:5000")
        .body(Body::empty())
        .unwrap();
    assert!(work.h.raw(request).await.status().is_success());
    work.h.service.tick_coordinators();
    assert_eq!(work.lines("許可したが、行われなかった").await, 1);
    work.asks("r2", INSTALL);
    assert_eq!(work.answer_to("r2"), None);

    work.h.advance(PERMISSION_WAIT_SECS);
    work.allows_held("k2").await;
    let path = format!("/v2/sessions/{}/interrupt", work.id);
    let _: SessionResponse = read(work.h.post(&path, &serde_json::json!({})).await).await;
    assert_eq!(work.lines("許可したが、行われなかった").await, 2);
}

/// 台本の中身かブランチが変わったら、見せたものと違うので、許可を受けずに出し直す。
#[tokio::test]
async fn a_changed_file_asks_again() {
    let work = Work::new().await;
    work.times_out("r1", "bash deploy.sh");
    let old = work.held().await;
    std::fs::write(work.dir.join("deploy.sh"), "echo 2\n").unwrap();
    error(
        answer(&work.h, &old.id, allow(), "k1").await,
        ApiErrorKind::Conflict,
    )
    .await;
    let new = work.held().await;
    assert_ne!(new.id, old.id);
    assert!(new.ask.contains("変わりました"), "{}", new.ask);
    assert_eq!(work.told(ALLOWED), 0);
    // 許可のあとに変わったら、通さずに聞く。
    work.allows_held("k2").await;
    std::fs::write(work.dir.join("deploy.sh"), "echo 3\n").unwrap();
    work.asks("r2", "bash deploy.sh");
    assert_eq!(work.answer_to("r2"), None);
    std::fs::write(work.dir.join("deploy.sh"), "echo 2\n").unwrap();
    work.asks("r3", "bash deploy.sh");
    assert!(work.passed("r3"));
}

/// 前の許可で通せずに開いたふつうの確認を断ったら、前の許可も終わる。最後の答えに反して通さない。
#[tokio::test]
async fn a_later_refusal_takes_back_the_answer() {
    let work = Work::new().await;
    work.times_out("r1", "bash deploy.sh");
    work.allows_held("k").await;
    std::fs::write(work.dir.join("deploy.sh"), "echo 2\n").unwrap();
    work.asks("r2", "bash deploy.sh");
    let deny = AttentionAnswer::Deny(DenyAnswer {
        message: "やめる".into(),
    });
    let plain = AttentionId("a-r2".into());
    read::<AttentionItem>(answer(&work.h, &plain, deny, "k2").await).await;
    assert_eq!(work.lines("あとで、同じ操作を断った").await, 1);
    std::fs::write(work.dir.join("deploy.sh"), "echo 1\n").unwrap();
    work.asks("r3", "bash deploy.sh");
    assert_eq!(work.answer_to("r3"), None);
}

/// 前の許可で通せずに、また10分たったら、新しい保留だけが残る。前の許可と合わせて2回は通らない。
#[tokio::test]
async fn holding_again_replaces_the_answer() {
    let work = Work::new().await;
    work.times_out("r1", "bash deploy.sh");
    work.allows_held("k").await;
    std::fs::write(work.dir.join("deploy.sh"), "echo 2\n").unwrap();
    work.times_out("r2", "bash deploy.sh");
    let held = work.held().await;
    assert_eq!(work.lines("もう一度保留にした").await, 1);
    std::fs::write(work.dir.join("deploy.sh"), "echo 1\n").unwrap();
    work.asks("r3", "bash deploy.sh");
    assert!(!work.passed("r3"), "前の許可は終わっている");
    std::fs::write(work.dir.join("deploy.sh"), "echo 2\n").unwrap();
    read::<AttentionItem>(answer(&work.h, &held.id, allow(), "k2").await).await;
    work.asks("r4", "bash deploy.sh");
    work.asks("r5", "bash deploy.sh");
    assert!(work.passed("r4"));
    assert_eq!(work.answer_to("r5"), None);
}

/// 中身の決まらない操作と、`work-autonomy` でない会話の操作は、今までどおり断るだけ。
#[tokio::test]
async fn what_cannot_be_checked_later_is_only_refused() {
    let work = Work::new().await;
    for (n, command) in ["git push origin work", "npm publish", "npm run deploy"]
        .into_iter()
        .enumerate()
    {
        let request = format!("r{n}");
        work.times_out(&request, command);
        assert!(!work.refusal(&request).contains(HELD), "{command}");
        assert!(work.open().await.is_empty(), "{command}");
    }
    work.h.runtime.0.lock().unwrap().holdable = false;
    work.times_out("q", INSTALL);
    assert!(!work.refusal("q").contains(HELD));
    assert!(work.open().await.is_empty());
}

/// 許可のあとで `work-autonomy` を切って起こし直した会話では、コマンドの動くフォルダが分からないので通さない。
#[tokio::test]
async fn an_answer_is_not_used_when_the_folder_is_unknown() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    work.h.runtime.0.lock().unwrap().holdable = false;
    work.asks("r2", INSTALL);
    assert_eq!(work.answer_to("r2"), None);
}

/// 会話が保留の操作を繰り返しても、3回までは待たせずに断る。保留は増えない。
#[tokio::test]
async fn repeating_a_held_step_is_refused_at_once_a_few_times() {
    let work = Work::new().await;
    work.times_out("r0", INSTALL);
    let held = work.held().await;
    for request in ["r1", "r2", "r3"] {
        work.asks(request, INSTALL);
        assert!(work.refusal(request).contains(STILL), "{request}");
    }
    assert_eq!(
        work.closed("r1").await.display.unwrap().answer_summary,
        Some("拒否（保留中）".into())
    );
    work.asks("r4", INSTALL);
    assert_eq!(work.answer_to("r4"), None);
    work.h.advance(PERMISSION_WAIT_SECS);
    assert!(work.refusal("r4").contains(HELD));
    assert_eq!(work.held().await.id, held.id);
}

#[tokio::test]
async fn a_conversation_keeps_at_most_five_held_steps() {
    let work = Work::new().await;
    for n in 0..6 {
        work.asks(&format!("r{n}"), &format!("npm install p{n}"));
    }
    work.h.advance(PERMISSION_WAIT_SECS);
    assert_eq!(work.open().await.len(), 5);
    let held = (0..6).filter(|n| work.refusal(&format!("r{n}")).contains(HELD));
    assert_eq!(held.count(), 5);
}

/// 保留とふつうの確認が重なっても、許可で動くのは1回だけ。
#[tokio::test]
async fn an_ordinary_answer_and_a_held_answer_do_not_run_it_twice() {
    // 同じ操作が2件並び、片方だけ先に期限が来た。
    let two = async || {
        let work = Work::new().await;
        work.asks("r1", INSTALL);
        work.h.clock.0.fetch_add(60, Ordering::SeqCst);
        work.asks("r2", INSTALL);
        work.h.advance(PERMISSION_WAIT_SECS - 60);
        assert_eq!(work.open().await.len(), 2);
        work
    };
    let held_of = async |work: &Work| {
        let mut open = work.open().await.into_iter();
        open.find(|item| is_held_permission(&item.id)).unwrap().id
    };
    // ふつうの確認が先。
    let work = two().await;
    let held = held_of(&work).await;
    let plain = AttentionId("a-r2".into());
    read::<AttentionItem>(answer(&work.h, &plain, allow(), "k").await).await;
    assert!(work.passed("r2"));
    assert!(work.open().await.is_empty(), "保留は閉じる");
    error(
        answer(&work.h, &held, allow(), "k2").await,
        ApiErrorKind::Conflict,
    )
    .await;
    // 保留が先。開いていた確認は、期限を待たずに通る。
    let work = two().await;
    let held = held_of(&work).await;
    read::<AttentionItem>(answer(&work.h, &held, allow(), "k").await).await;
    assert!(work.passed("r2"));
    assert!(work.open().await.is_empty());
    work.turn_ends(false, None);
    work.is(SessionState::Working);
    work.asks("r3", INSTALL);
    assert_eq!(work.answer_to("r3"), None);
    assert_eq!(work.told(ALLOWED), 0);
}

#[tokio::test]
async fn a_held_step_can_only_be_allowed_as_shown() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    let held = work.held().await;
    let with = |remember, edited: Option<&str>| {
        AttentionAnswer::Allow(AllowAnswer {
            remember,
            edited_input: edited.map(Into::into),
            edited_risk: None,
        })
    };
    let edited = r#"{"command":"npm install other"}"#;
    for (n, wrong) in [with(true, None), with(false, Some(edited))]
        .into_iter()
        .enumerate()
    {
        let response = answer(&work.h, &held.id, wrong, &format!("k{n}")).await;
        error(response, ApiErrorKind::Invalid).await;
    }
    assert_eq!(work.held().await.id, held.id);
}

/// CLI に渡せなかったら、許可を残したまま、確認を利用者に見せる。
#[tokio::test]
async fn an_answer_that_could_not_be_passed_is_kept() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    let gone = AgentError::UnknownRequest("r2".into());
    work.h.runtime.0.lock().unwrap().fail_permission = Some(gone);
    work.asks("r2", INSTALL);
    assert_eq!(work.open().await.len(), 1, "ふつうに聞く");
    work.asks("r3", INSTALL);
    assert!(work.passed("r3"));
}

/// bot を止めている間は、許可していても通さない。
#[tokio::test]
async fn nothing_passes_while_the_bot_is_stopped() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    pause_bot(&work.h);
    work.asks("r2", INSTALL);
    assert_eq!(work.answer_to("r2"), None);
}

/// 版の切り替えの準備（ドレイン）中は通さない。
#[tokio::test]
async fn nothing_passes_while_draining() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    let on = serde_json::json!({ "secs": 60 });
    assert!(
        work.h
            .post(deck_service::DRAIN_PATH, &on)
            .await
            .status()
            .is_success()
    );
    work.asks("r2", INSTALL);
    assert_eq!(work.answer_to("r2"), None);
}

/// 許可したかは DB が決める。覚えだけがあっても（答えを書く前に落ちたときなど）通さず、整理で消す。
#[tokio::test]
async fn a_remembered_answer_without_a_record_is_not_used() {
    let data = tempfile::tempdir().unwrap();
    let work = Work::on(harness_in_data_dir(data.path())).await;
    work.times_out("r1", INSTALL);
    let held = work.held().await.id;
    let path = data.path().join("coordinators/held_permissions.json");
    let file = serde_json::json!({ "version": 1, "grants": [
        { "held": held, "session": work.id, "queued": "q" },
    ]});
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, file.to_string()).unwrap();
    let (id, dir) = (work.id.clone(), work.dir.clone());
    work.h.service.shutdown();
    std::mem::forget(work);

    let h = harness_in_data_dir(data.path());
    h.runtime.0.lock().unwrap().holdable = true;
    let work = Work {
        h,
        id,
        dir,
        turns: std::cell::Cell::new(0),
    };
    work.owns_the_process();
    work.is(SessionState::Working);
    work.asks("r2", INSTALL);
    assert!(work.refusal("r2").contains(STILL), "保留のまま");
    work.h.service.tick_coordinators();
    let left = std::fs::read_to_string(&path).unwrap();
    assert!(!left.contains("held-permission"), "{left}");
    assert_eq!(work.held().await.id, held);
}

/// 版を切り替えても保留は残り、許可すると同じ会話が起きて、1回だけ通る。使ったことも残る。
#[tokio::test]
async fn a_held_step_survives_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let work = Work::on(harness_in_data_dir(data.path())).await;
    work.times_out("r1", INSTALL);
    let held = work.held().await.id;
    let (id, dir) = (work.id.clone(), work.dir.clone());
    let again = || {
        let h = harness_in_data_dir(data.path());
        h.runtime.0.lock().unwrap().holdable = true;
        let work = Work {
            h,
            id: id.clone(),
            dir: dir.clone(),
            turns: std::cell::Cell::new(0),
        };
        // 偽物は、閉じるときに作業フォルダを書き換える。
        work.is(SessionState::Unknown);
        work
    };
    work.h.service.shutdown();
    std::mem::forget(work);

    let work = again();
    assert_eq!(work.held().await.id, held);
    read::<AttentionItem>(answer(&work.h, &held, allow(), "k").await).await;
    work.h.service.pump_runtime();
    work.h.service.tick_coordinators();
    assert_eq!(work.told(ALLOWED), 1, "{:?}", work.h.sent());
    work.is(SessionState::Working);
    work.h.service.shutdown();
    std::mem::forget(work);

    // 知らせを渡したターンの途中で、もう一度切り替わった。
    let work = again();
    work.is(SessionState::Working);
    work.asks("r2", INSTALL);
    assert!(work.passed("r2"));
    work.h.service.shutdown();
    std::mem::forget(work);

    let work = again();
    work.owns_the_process();
    work.is(SessionState::Working);
    work.asks("r3", INSTALL);
    assert_eq!(work.answer_to("r3"), None);
}

/// 保留だけの会話は、一覧で「対応が必要」にならない。会話を止める確認があれば、今までどおり出る。
#[tokio::test]
async fn a_held_step_does_not_put_the_conversation_on_the_waiting_list() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    let section = async || {
        let list: AgentList = read(work.h.get("/v2/agents").await).await;
        let mut sections = list.sections.into_iter();
        let mine = |s: &AgentSection| s.rows.iter().any(|row| row.session == work.id);
        sections.find(mine).unwrap().kind
    };
    work.is(SessionState::Working);
    assert_eq!(section().await, AgentSectionKind::Active);
    work.asks("r2", "git push origin work");
    assert_eq!(section().await, AgentSectionKind::NeedsAction);
}

/// 会話が終われば、答えても何も起きないので閉じる。
#[tokio::test]
async fn held_steps_close_with_the_conversation() {
    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.is(SessionState::Done);
    work.h.service.tick_coordinators();
    assert!(work.open().await.is_empty());

    let work = Work::new().await;
    work.times_out("r1", INSTALL);
    work.allows_held("k").await;
    work.is(SessionState::Done);
    work.h.service.tick_coordinators();
    assert_eq!(work.lines("許可したが、行われなかった").await, 1);
}

/// 夜は、朝のまとめの「待っているもの」に出る。「断ったもの」には出ない。
#[tokio::test]
async fn the_morning_shows_held_steps_as_waiting() {
    let work = Work::new().await;
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(work.h.post("/v2/overnight", &on).await).await;
    // 同じ操作が2件並んで切れても、保留は1件で、どちらも「断ったもの」ではない。
    work.asks("r0", INSTALL);
    work.asks("r1", INSTALL);
    work.asks("r2", "git push origin work");
    work.h.advance(PERMISSION_WAIT_SECS);
    let held = work.held().await;
    work.h.advance(8 * 3600);
    assert_eq!(work.held().await.id, held.id, "Deck は答えない");
    let summary: OvernightSummary = read(work.h.get("/v2/overnight/summary").await).await;
    let ids = |items: &[AttentionItem]| -> Vec<String> {
        items.iter().map(|item| item.id.0.clone()).collect()
    };
    assert_eq!(ids(&summary.waiting), [held.id.0]);
    assert_eq!(ids(&summary.declined), ["a-r2"]);
}

/// 利用枠が切れて次のアカウントの会話に移っても、保留は付いていき、許可すれば通る。
#[tokio::test]
async fn held_steps_follow_the_work_to_the_next_account() {
    let (h, app) = deck(TEAM_FIRST).await;
    h.runtime.0.lock().unwrap().holdable = true;
    let first = started(&h, &app, 1, "opus").await;
    let ask = |request: &str, id: &SessionId, command: &str| {
        let mut item = permission(request, &id.0);
        item.created_at = h.clock.now();
        item.permission.as_mut().unwrap().input_preview =
            serde_json::json!({ "command": command }).to_string();
        h.emit(vec![DeckEvent::AttentionOpened(item)]);
    };
    ask("r1", &first, INSTALL);
    ask("r2", &first, "npm install other");
    h.advance(PERMISSION_WAIT_SECS);
    let held = |state: &StateSnapshot| -> Vec<AttentionItem> {
        let items = state.attention.iter().cloned();
        items.filter(|item| is_held_permission(&item.id)).collect()
    };
    let open = held(&h.state().await);
    assert_eq!(open.len(), 2);
    let other = |item: &&AttentionItem| {
        let input = &item.permission.as_ref().unwrap().input_preview;
        input.contains("other")
    };
    let answered = open.iter().find(other).unwrap().id.clone();
    // 許可したが、まだ渡していない。
    read::<AttentionItem>(answer(&h, &answered, allow(), "k1").await).await;

    stop_by_limit(&h, &first, "t1");
    look(&h);
    let second = last_session(&h);
    assert_ne!(second, first);
    let moved = held(&h.state().await);
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(moved[0].session.as_ref(), Some(&second));
    h.service.tick_coordinators();
    h.emit(vec![in_state(&second, SessionState::Working)]);
    let passed = |request: &str| {
        h.runtime.calls().into_iter().any(|call| {
            matches!(call, RuntimeCall::AnswerPermission { request_id, decision: PermissionDecision::Allow { .. }, .. }
                if request_id == request)
        })
    };
    ask("s2", &second, "npm install other");
    assert!(passed("s2"), "移る前の許可も使える");
    read::<AttentionItem>(answer(&h, &moved[0].id, allow(), "k2").await).await;
    ask("s1", &second, INSTALL);
    assert!(passed("s1"));
}

/// 続きが区画の待ちに移ったときは、答えても渡す会話がないので、保留を閉じ、使っていない許可も終わらせる。
#[tokio::test]
async fn held_steps_close_when_the_work_goes_back_to_wait_for_its_lane() {
    let (h, app) = deck(TEAM_FIRST).await;
    h.runtime.0.lock().unwrap().holdable = true;
    let lanes = |track: String| {
        let arguments = serde_json::json!({ "track": track, "prompt": "x", "lanes": ["tracks"] });
        tool(&app, "project-p", "start_track_session", arguments)
    };
    let (is_error, text) = lanes(track_id(&h, 2).await).await;
    assert!(!is_error, "{text}");
    h.emit(vec![in_state(&last_session(&h), SessionState::Working)]);
    let first = started(&h, &app, 1, "opus").await;
    let mut item = permission("r1", &first.0);
    item.created_at = h.clock.now();
    item.permission.as_mut().unwrap().input_preview =
        serde_json::json!({ "command": INSTALL }).to_string();
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    h.advance(PERMISSION_WAIT_SECS);
    let held = |state: &StateSnapshot| {
        let mut items = state.attention.iter();
        items.any(|item| is_held_permission(&item.id))
    };
    assert!(held(&h.state().await));
    stop_by_limit(&h, &first, "t1");
    let (is_error, text) = lanes(track_id(&h, 1).await).await;
    assert!(!is_error, "{text}");
    look(&h);
    assert!(!held(&h.state().await), "{text}");
}
