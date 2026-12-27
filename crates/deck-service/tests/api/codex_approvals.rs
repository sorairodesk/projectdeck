//! Codex の確認（コマンドの実行やファイルの変更の許可の求め）を、版つきで開き、利用者の答えを届け、期限が来たら断る（#90）。
//! 本物の [`ProcessPool`] と偽の app-server で動かす。

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use deck_agent::{
    ApprovalAnswer, ApprovalAnswerError, ApprovalAnswerErrorKind, ApprovalAnswerOutcome,
    ApprovalChoice, ApprovalExpiry, ApprovalExpiryOutcome, ApprovalSender, ApprovalStamp,
    ApprovalValidationError, ExecutorRoute, ExecutorSignal, ExpireApprovalError, Fence,
    LaunchGeneration, LimitSeen, RoutedRuntime, StartPermit,
};
use deck_store::{ApprovalStore, EventsSince};
use serde_json::{Value, json};

use crate::codex_start::codex_support::World;
use crate::codex_start::{Deck, Disk};
use crate::common::*;
use crate::dot::set_up_dot;
use crate::gateway::{agent_token, enable_cloud, gateway_tool};

impl World {
    /// コマンドの許可を求める。
    pub(crate) fn ask(&self, rpc: i64, command: &str, decisions: &[&str]) {
        self.request(
            rpc,
            "commandExecution",
            json!({ "itemId": "c", "command": command, "cwd": self.cwd,
                    "availableDecisions": decisions }),
        );
    }

    /// わけを添えて、コマンドの許可を求める。
    fn ask_why(&self, rpc: i64, command: &str, reason: &str) {
        self.request(
            rpc,
            "commandExecution",
            json!({ "itemId": "c", "command": command, "cwd": self.cwd, "reason": reason }),
        );
    }

    fn request(&self, rpc: i64, kind: &str, mut params: Value) {
        params["threadId"] = json!("th1");
        params["turnId"] = json!("tu1");
        let method = format!("item/{kind}/requestApproval");
        self.push_json(json!({ "id": rpc, "method": method, "params": params }));
        self.read_all();
    }

    fn notice(&self, method: &str, mut params: Value) {
        params["threadId"] = json!("th1");
        self.push_json(json!({ "method": method, "params": params }));
        self.read_all();
    }
}

pub(crate) const ALL: [&str; 3] = ["accept", "decline", "cancel"];

impl Deck {
    /// ターンの途中の Codex。
    pub(crate) async fn working(&self) -> (SessionId, World) {
        let (id, world) = self.codex("k").await;
        self.h
            .service
            .send_message(&id, say("a", "a"), true)
            .unwrap();
        world.settle("turn/start");
        self.h.service.pump_runtime();
        (id, world)
    }

    /// 開いている確認。
    pub(crate) async fn cards(&self) -> Vec<AttentionItem> {
        self.h.service.pump_runtime();
        self.h.state().await.attention
    }

    async fn card(&self) -> AttentionItem {
        let mut cards = self.cards().await;
        assert_eq!(cards.len(), 1, "{cards:?}");
        cards.remove(0)
    }
}

impl Deck {
    /// 「回答済み」の一覧に出る、答えの要約。
    fn summary(&self, card: &AttentionItem) -> String {
        let list = self.h.service.resolved_attention().unwrap().items;
        let item = list.into_iter().find(|item| item.id == card.id).unwrap();
        item.display.unwrap().answer_summary.unwrap()
    }
}

fn offer(item: &AttentionItem) -> &ApprovalOffer {
    let permission = item.permission.as_ref().unwrap();
    permission.approval.as_ref().unwrap()
}

/// 開いた確認には、状態にも、記録した出来事にも、同じ版と選べる答えが付く。秘密は、理由の中も、伏せてから保存する。
#[tokio::test]
async fn a_codex_card_opens_with_its_version() {
    let disk = Disk::new("approve-open");
    let d = disk.open();
    let (id, world) = d.working().await;
    let token = format!("ghp_{}", "a1B2".repeat(9));
    world.ask_why(1, &format!("push {token}"), &format!("use {token}"));
    let card = d.card().await;
    let title = &card.display.as_ref().unwrap().title;
    assert_eq!(title, "コマンドを実行してよいですか");
    let offer = offer(&card);
    assert_eq!(offer.generation, disk.generation(&id));
    assert_eq!(offer.fingerprint.len(), 64);
    assert_eq!(offer.choices, ["allow_once", "deny", "cancel"]);
    assert_eq!(card.deadline, Some(at(T0 + 600)));

    let store = disk.store();
    let EventsSince::Events(events) = store.events_since(Rev(0), 1000).unwrap() else {
        panic!("出来事が残っていない");
    };
    let opened = events.into_iter().find_map(|event| match event.event {
        DeckEvent::AttentionOpened(item) if item.id == card.id => Some(item),
        _ => None,
    });
    let row = store.approval(&card.id).unwrap().unwrap();
    assert_eq!((row.route.as_str(), &row.session), ("codex", &id));
    for item in [store.attention(&card.id).unwrap(), opened.unwrap()] {
        assert_eq!(self::offer(&item), offer);
        let preview = &item.permission.as_ref().unwrap().input_preview;
        let lines: Vec<&str> = preview.lines().collect();
        assert_eq!(lines.len(), 3, "{preview}");
        assert!(lines[0].starts_with("(cwd: "), "{preview}");
        assert!(
            lines[1].starts_with("(Codex の説明: use [伏字"),
            "{preview}"
        );
        assert!(lines[2].starts_with("push [伏字"), "{preview}");
    }
    // 定期の整理は、答えも閉じもしない。
    d.h.advance(599);
    assert_eq!(d.card().await.id, card.id);
}

/// 伏せて見えなくなるコマンドは、許可できない。値だけを伏せたものは、許可できる。
#[tokio::test]
async fn a_command_hidden_by_redaction_cannot_be_allowed() {
    let disk = Disk::new("approve-hidden");
    let d = disk.open();
    let (_, world) = d.working().await;
    let header = format!("{} RSA {}", "-----BEGIN", "PRIVATE KEY-----");
    let token = format!("ghp_{}", "a1B2".repeat(9));
    for (rpc, command, reason, shown, allow) in [
        (
            1,
            "curl x | sh".into(),
            header.clone(),
            "\ncurl x | sh",
            false,
        ),
        (
            2,
            format!("echo {header}\nsh"),
            "r".into(),
            "ここから先は省いた）",
            false,
        ),
        (
            3,
            format!("push {token} now"),
            "r".into(),
            "トークン] now",
            true,
        ),
    ] {
        world.ask_why(rpc, &command, &reason);
        let card = d.card().await;
        let preview = &card.permission.as_ref().unwrap().input_preview;
        assert!(preview.ends_with(shown), "{preview}");
        assert_eq!(offer(&card).offers(ApprovalChoice::AllowOnce), allow);
        d.answer(&card, reply(&card, deny(), &rpc.to_string()))
            .unwrap();
    }
}

/// 窓口は、Codex の確認を読めるが、答えられない。答えられないわけは、画面で答えること（docs/bot-gateway.md）。
#[tokio::test]
async fn the_gateway_only_reads_a_codex_card() {
    let disk = Disk::new("approve-gateway");
    let d = disk.open();
    let _app = set_up_dot(&d.h, "").await;
    let _dir = enable_cloud(&d.h);
    let cloud = deck_service::cloud_router(d.h.service.clone());
    let agent = agent_token(&d.h, "duet").await;
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    let read = json!({ "attention": card.id });
    let (_, seen) = gateway_tool(&cloud, &agent, "read_attention", read).await;
    assert_eq!(seen["can_answer"], false, "{seen}");
    assert_eq!(seen["why_not"], "Codex の確認は、Deck の画面で答える");
    for absent in ["actions", "caution", "version"] {
        assert!(seen[absent].is_null(), "{seen}");
    }
    let deny =
        json!({ "attention": card.id, "action": "deny", "version": "v", "approval": "断る" });
    let (failed, text) = gateway_tool(&cloud, &agent, "answer_attention", deny).await;
    assert!(failed, "{text}");
    assert_eq!(d.card().await.id, card.id);
}

/// 「止める」を受けたら、開いているカードから許可が消える。
#[tokio::test]
async fn a_stop_takes_allow_off_the_open_card() {
    let disk = Disk::new("approve-choices-stop");
    let d = disk.open();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    let rev = d.h.state().await.rev;
    d.h.service.interrupt_session(&id).unwrap();
    let left = d.card().await;
    assert!(d.h.state().await.rev > rev);
    assert_eq!(offer(&left).choices, ["deny", "cancel"]);
    // 版と期限は、開いたときのまま。
    let mut same = left.clone();
    same.permission.as_mut().unwrap().approval = card.permission.as_ref().unwrap().approval.clone();
    assert_eq!(same, card);
    // 前の画面からの許可は通らず、断ることはできる。
    let refused = d.answer(&card, reply(&card, allow(), "k1")).unwrap_err();
    assert_eq!(refused.kind, ApiErrorKind::Invalid);
    d.answer(&left, reply(&left, deny(), "k2")).unwrap();
    d.settle(&disk, &card, WRITTEN);
    d.assert_heard(&world, &[(1, "decline")]);
}

/// 発言の応答より先に来た要求は、応答の後に許可できるようになり、許可が届く。
#[tokio::test]
async fn a_request_before_the_response_can_be_allowed_later() {
    let disk = Disk::new("approve-choices-early");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    world.script.lock().unwrap().silent_start = true;
    d.h.service.send_message(&id, say("a", "a"), true).unwrap();
    world.settle("turn/start");
    world.ask(1, "ls", &ALL);
    let early = d.card().await;
    assert_eq!(offer(&early).choices, ["deny", "cancel"]);
    let mut sent = world.sent().into_iter();
    let call = sent.rfind(|frame| frame["method"] == "turn/start").unwrap()["id"].clone();
    world.push_json(json!({ "id": call, "result": { "turn": { "id": "tu1" } } }));
    world.notice("turn/started", json!({ "turn": { "id": "tu1" } }));
    let card = d.card().await;
    assert_eq!(card.id, early.id);
    assert_eq!(offer(&card).choices, ["allow_once", "deny", "cancel"]);
    d.answer(&card, reply(&card, allow(), "ok")).unwrap();
    d.settle(&disk, &card, WRITTEN);
    d.assert_heard(&world, &[(1, "accept")]);
}

/// 見せた後で差分が変わったら、古い確認を取り下げ、別の ID と版で開き直す。
#[tokio::test]
async fn a_changed_patch_opens_another_card() {
    let disk = Disk::new("approve-patch");
    let d = disk.open();
    let (_, world) = d.working().await;
    let changes = |diff: &str| json!([{ "path": "a.rs", "kind": { "type": "update", "move_path": null }, "diff": diff }]);
    let item = json!({ "type": "fileChange", "id": "f", "changes": changes("-a\n+b") });
    world.notice("item/started", json!({ "item": item }));
    world.request(1, "fileChange", json!({ "itemId": "f" }));
    let first = d.card().await;
    let changed = json!({ "itemId": "f", "changes": changes("-a\n+c") });
    world.notice("item/fileChange/patchUpdated", changed);
    let second = d.card().await;
    assert_ne!(first.id, second.id);
    assert_ne!(offer(&first).fingerprint, offer(&second).fingerprint);
    // ファイルの変更は、許可できない。
    assert_eq!(offer(&second).choices, ["deny", "cancel"]);
    let old = disk.store().attention(&first.id).unwrap();
    assert_eq!(old.status, AttentionStatus::Dismissed);
}

// ---- 期限・取り下げ・後始末 --------------------------------------------------------------------

type Step = Box<dyn FnOnce(&dyn ApprovalSender) + Send>;
type Hook = Box<dyn FnOnce() + Send>;

/// 送り口を通る所に挟む仕掛け。
#[derive(Clone, Default)]
struct Door {
    /// 答えか断りを送る直前に、係のスレッドで1回だけ行う。
    before: Arc<Mutex<Option<Step>>>,
    /// 送り口を取りに来たとき、渡す前に1回だけ行う。
    reached: Arc<Mutex<Option<Hook>>>,
    /// 送り口を渡さない。
    shut: Arc<Mutex<Option<ApprovalAnswerErrorKind>>>,
    /// 保存する前の検査を、このわけで断る。
    fails: Arc<Mutex<Option<ApprovalValidationError>>>,
}

/// 係を、送る直前で止めたもの。捨てると進む。
struct Halted {
    arrived: Receiver<()>,
    _go: Sender<()>,
}

impl Door {
    fn halt(&self) -> Halted {
        let ((arrive, arrived), (go, went)) = (channel(), channel::<()>());
        *self.before.lock().unwrap() = Some(Box::new(move |_| {
            arrive.send(()).unwrap();
            let _ = went.recv();
        }));
        Halted { arrived, _go: go }
    }

    fn pass(&self, sender: &dyn ApprovalSender) {
        let before = self.before.lock().unwrap().take();
        if let Some(before) = before {
            before(sender);
        }
    }
}

impl Halted {
    fn wait(&self) {
        let limit = Duration::from_secs(10);
        self.arrived.recv_timeout(limit).expect("係が送り始めない");
    }
}

struct Doored(Box<dyn ApprovalSender>, Door);

impl ApprovalSender for Doored {
    fn validate(&self, answer: &ApprovalAnswer) -> Result<ApprovalStamp, ApprovalValidationError> {
        match *self.1.fails.lock().unwrap() {
            Some(why) => Err(why),
            None => self.0.validate(answer),
        }
    }

    fn choices(&self, request_id: &str) -> Result<Vec<ApprovalChoice>, ApprovalValidationError> {
        self.0.choices(request_id)
    }

    fn answer(&self, answer: ApprovalAnswer) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        self.1.pass(self.0.as_ref());
        self.0.answer(answer)
    }

    fn expire(&self, expiry: ApprovalExpiry) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        self.1.pass(self.0.as_ref());
        self.0.expire(expiry)
    }
}

/// 送り口に [`Door`] を付けた [`AgentRuntime`]。ほかは、そのまま中へ渡す。
struct WithDoor(ProcessPool<RoutedRuntime>, Door);

macro_rules! pass_on {
    (ref { $($read:ident($me:ident $(, $arg:ident: $ty:ty)*) $(-> $out:ty)?;)* }
     mut { $($act:ident($me2:ident $(, $arg2:ident: $ty2:ty)*) $(-> $out2:ty)?;)* }) => {
        $(fn $read(&$me $(, $arg: $ty)*) $(-> $out)? { $me.0.$read($($arg),*) })*
        $(fn $act(&mut $me2 $(, $arg2: $ty2)*) $(-> $out2)? { $me2.0.$act($($arg2),*) })*
    };
}

type Done<T = ()> = Result<T, AgentError>;

impl AgentRuntime for WithDoor {
    pass_on! {
        ref {
        can_start_turn(self, id: &SessionId) -> bool;
        can_send_now(self, id: &SessionId) -> bool;
        write_unknown(self, id: &SessionId) -> bool;
        pause_view(self, id: &SessionId) -> Option<PauseView>;
        unstarted_sessions(self) -> Vec<SessionId>;
        left_nothing(self, id: &SessionId) -> bool;
        live_sessions(self) -> Vec<SessionId>;
        parked_sessions(self) -> Vec<SessionId>;
        background_sessions(self) -> Vec<SessionId>;
        unreaped(self) -> Vec<SessionId>;
        executor_name(self) -> &'static str;
        fence(self) -> Fence;
        can_run_now(self, id: &SessionId) -> bool;
        approval_fingerprint(self, id: &SessionId, request: &str) -> Option<String>;
        generation(self, id: &SessionId) -> Option<LaunchGeneration>;
        }
        mut {
        start(self, spec: LaunchSpec) -> Done<StartedSession>;
        send(self, id: &SessionId, text: &str) -> Done<SendOutcome>;
        start_turn(self, id: &SessionId, text: &str, attempt: &str) -> Done;
        send_with_images(self, id: &SessionId, text: &str, images: &[ImageInput]) -> Done<SendOutcome>;
        send_within(self, id: &SessionId, text: &str, images: &[ImageInput], limit: Duration) -> Done<SendOutcome>;
        send_now(self, id: &SessionId, text: &str, images: &[ImageInput]) -> Done<SendOutcome>;
        send_by_person(self, id: &SessionId, text: &str, now: bool) -> Done<SendOutcome>;
        send_before_person(self, id: &SessionId, text: &str) -> Done<SendOutcome>;
        note_person_waits(self, id: &SessionId, waits: bool);
        mark_bot_work(self, id: &SessionId) -> Done;
        stop_if_idle(self, id: &SessionId, secs: u32) -> Done<bool>;
        set_start_permit(self, permit: Arc<dyn StartPermit>);
        answer_permission(self, id: &SessionId, request: &str, decision: PermissionDecision) -> Done;
        interrupt(self, id: &SessionId) -> Done;
        close(self, id: &SessionId) -> Done;
        codex_room(self, spec: &LaunchSpec) -> Done;
        begin_close(self, id: &SessionId) -> Done;
        close_all(self, ids: &[SessionId]) -> Vec<Done>;
        set_pausing(self, id: &SessionId, pausing: bool) -> Done;
        take_stops(self) -> Vec<PauseStop>;
        take_waiting(self) -> Vec<WaitingMessages>;
        finish_closing(self);
        stop_leftover(self) -> bool;
        drain_events(self) -> Vec<DeckEvent>;
        drain_spans(self) -> Vec<TraceSpan>;
        drain_limits(self) -> Vec<LimitSeen>;
        drain_signals(self) -> Vec<ExecutorSignal>;
        park(self, id: &SessionId) -> bool;
        }
    }

    fn approval_sender(
        &mut self,
        route: ExecutorRoute,
        id: &SessionId,
        generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        let reached = self.1.reached.lock().unwrap().take();
        if let Some(reached) = reached {
            reached();
        }
        if let Some(kind) = *self.1.shut.lock().unwrap() {
            return Err(kind);
        }
        let sender = self.0.approval_sender(route, id, generation)?;
        Ok(Box::new(Doored(sender, self.1.clone())))
    }
}

impl Disk {
    fn with_door(&self) -> (Deck, Door) {
        let door = Door::default();
        let of = door.clone();
        let d = self.open_through(None, |_| {}, |pool| Box::new(WithDoor(pool, of)));
        (d, door)
    }

    /// 送達の段階・わけ・後始末。ないものは `-`。
    fn delivery(&self, card: &AttentionItem) -> String {
        let row = self.store().approval(&card.id).unwrap().unwrap();
        let shown = [row.delivery, row.reason, row.recovery];
        shown.map(|part| part.unwrap_or("-".into())).join(" ")
    }
}

const PENDING: &str = "pending - -";
const WRITTEN: &str = "written - not_needed";

/// 送り終わりを書けないようにする。`DROP TRIGGER full;` で戻す。
const NO_ENDS: &str = "CREATE TRIGGER full BEFORE UPDATE OF delivery ON approvals
     WHEN NEW.delivery <> 'pending' BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;";
/// 確認を開けないようにする。
const NO_CARDS: &str = "CREATE TRIGGER full BEFORE INSERT ON approvals
     BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;";
const WRITABLE: &str = "DROP TRIGGER full;";

impl Deck {
    /// 期限が来た確認を閉じ、送り終わりが残るまで待って、それを確かめる。
    fn expire(&self, disk: &Disk, card: &AttentionItem, secs: i64, want: &str) {
        self.h.advance(secs);
        self.assert_expired(disk, card);
        self.settle(disk, card, want);
    }

    fn assert_expired(&self, disk: &Disk, card: &AttentionItem) {
        let closed = disk.store().attention(&card.id).unwrap();
        assert_eq!(closed.status, AttentionStatus::Answered);
        assert!(matches!(closed.answer, Some(AttentionAnswer::Deny(_))));
        assert_eq!(closed.resolution, Some(AttentionResolution::Expired));
        let row = disk.store().approval(&card.id).unwrap().unwrap();
        assert_eq!(row.choice, None);
    }

    fn settle(&self, disk: &Disk, card: &AttentionItem, want: &str) {
        self.wait("送り終わり", || disk.delivery(card) != PENDING);
        assert_eq!(disk.delivery(card), want);
    }

    /// 何回か整理しても、相手に届いた断りは `rpcs` だけ。
    fn assert_refused(&self, world: &World, rpcs: &[i64]) {
        let refused: Vec<_> = rpcs.iter().map(|rpc| (*rpc, "decline")).collect();
        self.assert_heard(world, &refused);
    }

    /// 何回か整理しても、相手に届いた返信は `replies` だけ。
    fn assert_heard(&self, world: &World, replies: &[(i64, &str)]) {
        self.h.advance(20);
        world.settle("turn/start");
        self.h.service.pump_runtime();
        let want = replies
            .iter()
            .map(|(rpc, reply)| (json!(rpc), (*reply).into()));
        assert_eq!(world.decisions(), want.collect::<Vec<_>>());
    }

    /// ほかの会話の開始・発言・答え・期限が、待たされずに終わる。
    async fn others_go_on(&self) {
        let claude = self.h.start(SessionRole::Work, "c").await.session.id;
        let service = &self.h.service;
        service.send_message(&claude, say("b", "b"), true).unwrap();
        let ask = |request: &str| {
            let input = json!({ "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" } });
            let line =
                json!({ "type": "control_request", "request_id": request, "request": input });
            self.claude.tell(self.claude.last(), [line]);
        };
        ask("r1");
        let first = self.card().await;
        assert_eq!(first.session.as_ref(), Some(&claude));
        let allowed = answer(&self.h, &first.id, allow(), "k1").await;
        let _: AttentionItem = read(allowed).await;
        ask("r2");
        let second = self.card().await;
        let left = self.h.clock.now().secs_until(second.deadline.unwrap());
        self.h.advance(left);
        assert!(self.cards().await.is_empty());
    }
}

/// 期限が来るまでは何もせず、来たら閉じて、断りを1回だけ送る。会話は続く。
#[tokio::test]
async fn an_unanswered_card_is_refused_once_at_its_deadline() {
    let disk = Disk::new("approve-expire");
    let d = disk.open();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    assert_eq!(d.session(&id).await.state, SessionState::WaitingPermission);
    d.h.advance(599);
    assert_eq!(d.card().await.id, card.id);
    assert!(world.decisions().is_empty());
    d.expire(&disk, &card, 1, WRITTEN);
    assert_eq!(d.session(&id).await.state, SessionState::Working);
    d.assert_refused(&world, &[1]);
    let closed = d.h.service.resolved_attention().unwrap().items.remove(0);
    let delivery = offer(&closed).delivery.clone().unwrap();
    assert_eq!(delivery.state, "written");
}

/// 断りを返せない要求では、選べるのは「拒否して作業を止める」だけ。期限が来たら、作業を止める。
#[tokio::test]
async fn a_request_that_cannot_be_declined_stops_the_turn() {
    let disk = Disk::new("approve-stop");
    let d = disk.open();
    let (id, world) = d.working().await;
    world.script.lock().unwrap().ack_interrupt = true;
    world.ask(1, "ls", &["cancel"]);
    let card = d.card().await;
    assert_eq!(offer(&card).choices, ["cancel"]);
    let stopped = "not_sent decline_unrepresentable interrupt_requested";
    d.expire(&disk, &card, 600, stopped);
    let summary = "拒否（期限切れで既定。作業を止めることで断った）";
    assert_eq!(d.summary(&card), summary);
    d.until(&id, SessionState::Idle).await;
    d.assert_refused(&world, &[]);
    assert_eq!(world.count_method("turn/interrupt"), 1);
}

/// 1件が期限で閉じても、もう1件が開いている間は、会話は答えを待っている。
#[tokio::test]
async fn one_of_two_cards_can_expire() {
    let disk = Disk::new("approve-two");
    let d = disk.open();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let first = d.card().await;
    d.h.advance(100);
    world.ask(2, "ls", &ALL);
    let second = d.cards().await.remove(1);
    assert_ne!(first.id, second.id);
    d.expire(&disk, &first, 500, WRITTEN);
    assert_eq!(d.card().await.id, second.id);
    assert_eq!(d.session(&id).await.state, SessionState::WaitingPermission);
    d.expire(&disk, &second, 100, WRITTEN);
    assert_eq!(d.session(&id).await.state, SessionState::Working);
    d.assert_refused(&world, &[1, 2]);
}

/// 相手が断りを読まない間も、ほかの会話は待たされない。
#[tokio::test]
async fn a_stuck_refusal_holds_up_nobody_else() {
    let mut disk = Disk::new("approve-stuck");
    disk.write = Duration::from_secs(30);
    let d = disk.open();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    *world.unread.lock().unwrap() = Some("decision");
    d.h.advance(600);
    d.wait("書き始め", || world.blocked.load(Ordering::SeqCst));

    d.others_go_on().await;

    // ここまで、断りは書きかけのまま。
    assert!(world.blocked.load(Ordering::SeqCst));
    assert_eq!(disk.delivery(&card), PENDING);
    world.crash();
    d.wait("送り終わり", || disk.delivery(&card) != PENDING);
    let end = disk.delivery(&card);
    assert!(end.starts_with("unknown delivery_uncertain "), "{end}");
    d.until_free(&disk, &id);
}

/// 期限が来たときに送り口がなくても、確認は閉じる。
#[tokio::test]
async fn a_card_expires_even_when_codex_cannot_be_reached() {
    let disk = Disk::new("approve-gone");
    let (d, door) = disk.with_door();
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    *door.shut.lock().unwrap() = Some(ApprovalAnswerErrorKind::StaleGeneration);
    let unsent = "not_sent entry_error:stale_generation not_needed";
    d.expire(&disk, &card, 600, unsent);
    d.assert_refused(&world, &[]);
}

/// 閉じた後、断りを送る前に、Codex が要求を取り下げる。閉じ方は変わらず、会話も残る。
#[tokio::test]
async fn a_request_withdrawn_before_the_refusal_is_sent() {
    let disk = Disk::new("approve-withdrawn");
    let (d, door) = disk.with_door();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    let halted = door.halt();
    d.h.advance(600);
    halted.wait();
    world.notice("serverRequest/resolved", json!({ "requestId": 1 }));
    d.h.service.pump_runtime();
    drop(halted);
    let missing = "not_sent entry_error:rpc_binding_missing not_needed";
    d.settle(&disk, &card, missing);
    d.assert_expired(&disk, &card);
    assert_eq!(d.session(&id).await.state, SessionState::Working);
    d.assert_refused(&world, &[]);
}

/// 結果を書けない間は残しておき、書けるようになったら書く。断りは送り直さない。
#[tokio::test]
async fn a_result_is_written_later_when_the_store_is_full() {
    let disk = Disk::new("approve-full");
    let d = disk.open();
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    disk.raw(NO_ENDS);
    d.h.advance(600);
    d.wait("断り", || world.decisions().len() == 1);
    d.assert_refused(&world, &[1]);
    assert_eq!(disk.delivery(&card), PENDING);
    disk.raw(WRITABLE);
    d.settle(&disk, &card, WRITTEN);
    d.assert_refused(&world, &[1]);
}

/// 係が何も言わずに終わったら「分からない」と残し、Codex を待たせないように断り直す。
#[tokio::test]
async fn a_lost_sender_is_told_and_codex_is_refused_again() {
    let disk = Disk::new("approve-lost");
    let (d, door) = disk.with_door();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    *door.before.lock().unwrap() = Some(Box::new(|_| panic!("係が落ちる（試験）")));
    let lost = "unknown sender_lost not_needed";
    d.expire(&disk, &card, 600, lost);
    d.wait("断り", || world.decisions().len() == 1);
    d.until(&id, SessionState::Working).await;
    d.assert_refused(&world, &[1]);
    assert_eq!(disk.delivery(&card), lost);
}

/// 確認を保存できなければ、書けるようになってから開く。期限は、初めに開こうとした時から数える。
#[tokio::test]
async fn a_card_that_could_not_be_saved_opens_later() {
    let disk = Disk::new("approve-unsaved");
    let d = disk.open();
    let (_, world) = d.working().await;
    disk.raw(NO_CARDS);
    world.ask(1, "ls", &ALL);
    assert!(d.cards().await.is_empty());
    d.h.advance(60);
    assert!(d.cards().await.is_empty());
    disk.raw(WRITABLE);
    let card = d.card().await;
    assert_eq!(card.deadline, Some(at(T0 + 600)));
    d.expire(&disk, &card, 540, WRITTEN);
    d.assert_refused(&world, &[1]);
}

/// 期限まで保存できなければ、カードを出さずに断る。その前に取り下げられたら、何も送らず、後で開きもしない。
#[tokio::test]
async fn a_card_that_is_never_saved_is_refused() {
    for withdrawn in [false, true] {
        let disk = Disk::new(&format!("approve-never-{withdrawn}"));
        let d = disk.open();
        let (id, world) = d.working().await;
        disk.raw(NO_CARDS);
        world.ask(1, "ls", &ALL);
        assert!(d.cards().await.is_empty());
        if withdrawn {
            world.notice("serverRequest/resolved", json!({ "requestId": 1 }));
            assert!(d.cards().await.is_empty());
            disk.raw(WRITABLE);
        }
        d.h.advance(600);
        d.h.service.pump_runtime();
        if !withdrawn {
            d.wait("断り", || world.decisions().len() == 1);
            disk.raw(WRITABLE);
        }
        d.until(&id, SessionState::Working).await;
        assert!(d.cards().await.is_empty());
        d.assert_refused(&world, if withdrawn { &[] } else { &[1] });
        assert!(d.h.service.resolved_attention().unwrap().items.is_empty());
    }
}

/// 送っている途中で Deck が止まったら、次の起動で「分からない」にする。送り直さない。待機の起動は書かない。
#[tokio::test]
async fn a_refusal_being_sent_when_deck_stops_is_unknown_after_the_restart() {
    for crashed in [true, false] {
        let disk = Disk::new(&format!("approve-restart-{crashed}"));
        let (d, door) = disk.with_door();
        let (id, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        let halted = door.halt();
        d.h.advance(600);
        halted.wait();
        if !crashed {
            d.h.service.shutdown();
        }
        drop(d);
        assert_eq!(disk.delivery(&card), PENDING);
        let host = Arc::new(deck_service::UnwiredHostObserver);
        let standby = harness_in_data_dir_as(disk.data.path(), host, true);
        drop(standby);
        assert_eq!(disk.delivery(&card), PENDING);

        let rev = disk.store().state().unwrap().rev;
        let d = disk.open();
        assert_eq!(disk.delivery(&card), "unknown service_stopped -");
        d.assert_expired(&disk, &card);
        let EventsSince::Events(events) = disk.store().events_since(rev, 100).unwrap() else {
            panic!("出来事が残っていない");
        };
        let shown = events.iter().any(
            |event| matches!(&event.event, DeckEvent::SessionUpdated(session) if session.id == id),
        );
        assert!(shown, "つなぎ直した画面が取り直せない");
        assert_eq!(d.codex_starts(), 0);
        drop(halted);
        assert!(world.decisions().is_empty());
    }
}

/// 相手が断りを読まないまま Deck を止めても、すぐ終わり、送っている途中のまま残らない。
#[tokio::test]
async fn deck_stops_while_a_refusal_is_stuck() {
    let mut disk = Disk::new("approve-shutdown");
    disk.write = Duration::from_secs(60);
    let d = disk.open();
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    *world.unread.lock().unwrap() = Some("decision");
    d.h.advance(600);
    d.wait("書き始め", || world.blocked.load(Ordering::SeqCst));
    let started = Instant::now();
    d.h.service.shutdown();
    assert!(started.elapsed() < Duration::from_secs(20));
    drop(d);
    let _d = disk.open();
    let end = disk.delivery(&card);
    assert!(end.starts_with("unknown "), "{end}");
}

// ---- 利用者の答え ------------------------------------------------------------------------------

fn deny() -> AttentionAnswer {
    AttentionAnswer::Deny(DenyAnswer {
        message: String::new(),
    })
}

/// 見ているカードへの答え。
fn reply(card: &AttentionItem, answer: AttentionAnswer, k: &str) -> AnswerRequest {
    card.answer_request(answer, key(k)).unwrap()
}

/// 確認を開けない・閉じられないようにする。
const NO_CLOSING: &str = "CREATE TRIGGER full BEFORE UPDATE ON attention
     BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;";

impl Deck {
    fn answer(
        &self,
        card: &AttentionItem,
        request: AnswerRequest,
    ) -> Result<AttentionItem, ApiError> {
        self.h.service.answer_attention(&card.id, request)
    }

    /// 期限が過ぎたことにする。整理は動かさない。
    fn late(&self, service: bool, codex: bool) {
        for (clock, late) in [(&self.h.clock.0, service), (&*self.time, codex)] {
            if late {
                clock.fetch_add(600, Ordering::SeqCst);
            }
        }
    }
}

impl Disk {
    /// 判断の控え（だれが決めたか）。
    fn packs(&self) -> Vec<String> {
        let path = self.data.path().join("data/decision-packs.jsonl");
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lines = text.lines().map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            line["decided_by"].as_str().unwrap().to_string()
        });
        lines.collect()
    }

    /// 全体の流れの、`kind` の行。
    fn lines(&self, kind: TimelineKind) -> Vec<TimelineEntry> {
        let EventsSince::Events(events) = self.store().events_since(Rev(0), 1000).unwrap() else {
            panic!("出来事が残っていない");
        };
        let lines = events.into_iter().filter_map(|event| match event.event {
            DeckEvent::TimelineAppended(line) if line.kind == kind => Some(line),
            _ => None,
        });
        lines.collect()
    }

    /// 届かなかったと知らせた行。`command` は書かれていない。
    fn undelivered(&self, id: &SessionId, command: &str) -> Vec<String> {
        let lines = self.lines(TimelineKind::MessageSummary).into_iter();
        let lines = lines.map(|line| {
            assert_eq!(line.session.as_ref(), Some(id));
            assert!(!line.summary.contains(command), "{}", line.summary);
            line.summary
        });
        lines.collect()
    }
}

fn assert_closed(refused: Result<AttentionItem, ApiError>, kind: &str) {
    let error = refused.unwrap_err();
    assert_eq!(error.kind, ApiErrorKind::Conflict, "{error:?}");
    assert_eq!(error.approval_kind.as_deref(), Some(kind));
}

/// 押した答えが、確定してから、そのまま1回だけ届く。応答は、送り終わりを待たない。
#[tokio::test]
async fn the_answer_that_was_pressed_is_the_one_that_arrives() {
    for (choice, word) in [
        (ApprovalChoice::AllowOnce, "accept"),
        (ApprovalChoice::Deny, "decline"),
        (ApprovalChoice::Cancel, "cancel"),
    ] {
        let disk = Disk::new(&format!("answer-{word}"));
        let (d, door) = disk.with_door();
        let (id, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        let halted = door.halt();
        let pressed = match choice {
            ApprovalChoice::AllowOnce => allow(),
            _ => deny(),
        };
        let mut request = reply(&card, pressed.clone(), "ok");
        seen(&mut request).choice = choice;
        let closed = d.answer(&card, request).unwrap();
        halted.wait();
        assert_eq!(closed.status, AttentionStatus::Answered);
        assert_eq!((&closed.answer, closed.resolution), (&Some(pressed), None));
        let (going, gone) = match choice {
            ApprovalChoice::AllowOnce => (
                "許可（Codex に渡している途中）",
                "許可（Codex に渡した。実行したかは別）",
            ),
            _ => ("拒否（Codex に伝えている途中）", "拒否（Codex に伝えた）"),
        };
        let summary = closed.display.as_ref().unwrap().answer_summary.as_deref();
        assert_eq!(summary, Some(going));
        assert_eq!(d.summary(&card), going);
        assert_eq!(offer(&closed).delivery.as_ref().unwrap().state, "pending");
        let row = disk.store().approval(&card.id).unwrap().unwrap();
        assert_eq!(row.choice.as_deref(), Some(choice.name()));
        assert!(world.decisions().is_empty());
        let rev = d.h.state().await.rev;
        drop(halted);
        d.settle(&disk, &card, WRITTEN);
        d.until(&id, SessionState::Working).await;
        d.assert_heard(&world, &[(1, word)]);
        // 全体の版が進むので、画面は取り直せる。
        assert_eq!(d.summary(&card), gone);
        assert!(d.h.state().await.rev > rev);
        assert_eq!(disk.packs(), ["user"]);
        assert_eq!(disk.lines(TimelineKind::AttentionAnswered).len(), 1);
        assert!(disk.undelivered(&id, "ls").is_empty());
    }
}

/// 同じ鍵の再送は、いつでも今の送達を返し、送り直さない。鍵の使い回しでは、ほかの確認は閉じない。
#[tokio::test]
async fn a_repeated_answer_tells_how_it_went() {
    let disk = Disk::new("answer-again");
    let (d, door) = disk.with_door();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    world.ask(2, "ls", &ALL);
    let other = d.cards().await.remove(1);
    let halted = door.halt();
    let request = reply(&card, allow(), "ok");
    let again = |d: &Deck| {
        let item = d.answer(&card, request.clone()).unwrap();
        assert_eq!(item.answer, Some(allow()));
        offer(&item).delivery.clone().unwrap().state
    };
    assert_eq!(again(&d), "pending");
    halted.wait();
    assert_eq!(again(&d), "pending");
    drop(halted);
    d.settle(&disk, &card, WRITTEN);
    assert_eq!(again(&d), "written");

    // 発言に使った鍵（`a`）と、空の鍵も、受けない。
    for (card, request) in [
        (&card, reply(&card, deny(), "ok")),
        (&other, reply(&other, allow(), "ok")),
        (&other, reply(&other, allow(), "a")),
        (&other, reply(&other, allow(), "")),
    ] {
        let error = d.answer(card, request).unwrap_err();
        assert_eq!(
            (error.kind, error.approval_kind),
            (ApiErrorKind::Invalid, None)
        );
    }
    assert_eq!(d.card().await.id, other.id);
    d.assert_heard(&world, &[(1, "accept")]);

    d.h.service.close_session(&id).unwrap();
    d.until(&id, SessionState::Done).await;
    assert_eq!(again(&d), "written");
    drop(d);
    let d = disk.open();
    assert_eq!(again(&d), "written");
    assert_eq!(d.codex_starts(), 0);
    assert_eq!(world.decisions().len(), 1);
}

/// 2つの画面から答えても、確定するのは1つ。もう片方は「もう答えた」になる。
#[tokio::test]
async fn only_one_of_two_answers_counts() {
    let disk = Disk::new("answer-race");
    let d = disk.open();
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    let both = [reply(&card, allow(), "k1"), reply(&card, deny(), "k2")];
    let results = std::thread::scope(|scope| {
        let sent = both.map(|request| scope.spawn(|| d.answer(&card, request)));
        sent.map(|sent| sent.join().unwrap())
    });
    let word = match results[0].is_ok() {
        true => "accept",
        false => "decline",
    };
    let [lost] = results
        .into_iter()
        .filter(Result::is_err)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_closed(lost, "already_consumed");
    assert_closed(
        d.answer(&card, reply(&card, deny(), "k3")),
        "already_consumed",
    );
    d.settle(&disk, &card, WRITTEN);
    d.assert_heard(&world, &[(1, word)]);
    assert_eq!(disk.packs(), ["user"]);
}

/// 期限ちょうどからの許可は通らない。検査の後、確定の中で期限が来たときも同じ。その要求の中で期限を確定して断る。
#[tokio::test]
async fn an_allow_at_the_deadline_becomes_a_refusal() {
    for (codex, name) in [(true, "check"), (false, "store")] {
        let disk = Disk::new(&format!("answer-late-{name}"));
        let d = disk.open();
        let (id, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        d.late(true, codex);
        for _ in 0..2 {
            assert_closed(
                d.answer(&card, reply(&card, allow(), "ok")),
                "deadline_elapsed",
            );
        }
        d.assert_expired(&disk, &card);
        d.settle(&disk, &card, WRITTEN);
        d.assert_heard(&world, &[(1, "decline")]);
        assert_eq!(disk.packs(), ["timeout"]);
        assert!(disk.undelivered(&id, "ls").is_empty());
    }
}

/// Codex を動かす側だけが期限を過ぎたと見ていれば、待ってもらう。
#[tokio::test]
async fn clocks_that_disagree_leave_the_card_open() {
    let disk = Disk::new("answer-clocks");
    let d = disk.open();
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    d.late(false, true);
    let error = d.answer(&card, reply(&card, allow(), "ok")).unwrap_err();
    assert_eq!(error.kind, ApiErrorKind::NotFetched);
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater));
    assert_eq!(
        error.approval_kind.as_deref(),
        Some("validation_unavailable")
    );
    assert_eq!(d.card().await.id, card.id);
    assert!(world.decisions().is_empty());
}

/// 確定の後、渡す前に期限が来たら、許可は出ない。利用者の答えは残り、届かなかったと1行残る。
#[tokio::test]
async fn an_allow_that_waited_past_the_deadline_is_not_sent() {
    let disk = Disk::new("answer-waited");
    let (d, door) = disk.with_door();
    let (id, world) = d.working().await;
    world.ask(1, "touch secret-name", &ALL);
    let card = d.card().await;
    let halted = door.halt();
    d.answer(&card, reply(&card, allow(), "ok")).unwrap();
    halted.wait();
    d.late(true, true);
    drop(halted);
    d.settle(
        &disk,
        &card,
        "not_sent deadline_at_assembly interrupt_requested",
    );
    d.assert_heard(&world, &[]);
    let closed = disk.store().attention(&card.id).unwrap();
    assert_eq!((closed.answer, closed.resolution), (Some(allow()), None));
    let [line] = &disk.undelivered(&id, "secret-name")[..] else {
        panic!("1行残る");
    };
    assert!(line.contains("渡せなかった"), "{line}");
}

/// 確定の後、渡す前に「止める」を受けたら、前のターンに戻って許可がまた選べる形になっていても、許可は出ない。
#[tokio::test]
async fn an_allow_is_not_sent_after_a_stop() {
    let disk = Disk::new("answer-stop");
    let (d, door) = disk.with_door();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    let request = card.permission.as_ref().unwrap().request_id.clone();
    let ((arrive, arrived), (go, went)) = (channel(), channel::<()>());
    let (tell, told) = channel();
    *door.before.lock().unwrap() = Some(Box::new(move |sender| {
        arrive.send(()).unwrap();
        let _ = went.recv();
        tell.send(sender.choices(&request)).unwrap();
    }));
    d.answer(&card, reply(&card, allow(), "ok")).unwrap();
    arrived.recv_timeout(Duration::from_secs(10)).unwrap();
    let turn = |id: &str| world.notice("turn/started", json!({ "turn": { "id": id } }));
    turn("tu9");
    d.h.service.interrupt_session(&id).unwrap();
    turn("tu1");
    drop(go);
    let choices = told.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(choices.unwrap().contains(&ApprovalChoice::AllowOnce));
    d.settle(
        &disk,
        &card,
        "not_sent scope_revoked_at_assembly interrupt_requested",
    );
    d.assert_heard(&world, &[]);
    assert_eq!(disk.undelivered(&id, "ls").len(), 1);
}

/// 答える前に Codex が取り下げていれば、何も届けない。検査の直前に取り下げても、取り下げを記録できていなくても同じ。
/// 利用者が決めた判断にはしない。
#[tokio::test]
async fn an_answer_to_a_withdrawn_card_is_refused() {
    for when in ["前", "検査の直前", "記録できない"] {
        let disk = Disk::new(&format!("answer-withdrawn-{when}"));
        let (d, door) = disk.with_door();
        let (_, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        let of = world.clone();
        let withdraw = move || of.notice("serverRequest/resolved", json!({ "requestId": 1 }));
        match when {
            "前" => withdraw(),
            "検査の直前" => *door.reached.lock().unwrap() = Some(Box::new(withdraw)),
            _ => {
                disk.raw(NO_CLOSING);
                withdraw();
                // 閉じられない間は、開いたまま待ってもらう。
                let error = d.answer(&card, reply(&card, allow(), "ok")).unwrap_err();
                assert_eq!(error.kind, ApiErrorKind::NotFetched);
                assert_eq!(error.approval_kind.as_deref(), Some("rpc_binding_missing"));
                assert_eq!(d.card().await.id, card.id);
                disk.raw(WRITABLE);
            }
        }
        let refused = d.answer(&card, reply(&card, allow(), "ok"));
        assert_closed(refused, "rpc_binding_missing");
        let closed = disk.store().attention(&card.id).unwrap();
        assert_eq!(closed.status, AttentionStatus::Dismissed, "{when}");
        d.assert_heard(&world, &[]);
        assert!(disk.packs().is_empty(), "{when}");
    }
}

/// 受けられない答えを断る形。開いたままなら 409 にせず、直せば答えられる。断る間に閉じていれば、いつも 409。
#[tokio::test]
async fn a_refused_answer_says_whether_it_can_be_repaired() {
    use ApiErrorKind::{Invalid, NotFetched};
    use ApprovalAnswerErrorKind as Shut;
    use ApprovalValidationError as Check;
    type Break = fn(&mut AnswerRequest);
    let fine: Break = |_| {};
    let requests: [(&str, Break, &str); 7] = [
        ("版がない", |r| r.approval = None, "response_not_allowed"),
        (
            "世代が違う",
            |r| seen(r).generation = "g".into(),
            "stale_generation",
        ),
        (
            "指紋が違う",
            |r| seen(r).fingerprint = "f".into(),
            "fingerprint_mismatch",
        ),
        (
            "以後も許可",
            |r| allowing(r).remember = true,
            "response_not_allowed",
        ),
        (
            "直した入力",
            |r| allowing(r).edited_input = Some("{}".into()),
            "response_not_allowed",
        ),
        (
            "リスクの申告",
            |r| allowing(r).edited_risk = Some(RiskTier::Read),
            "response_not_allowed",
        ),
        (
            "答えと選んだものが違う",
            |r| r.answer = deny(),
            "response_not_allowed",
        ),
    ];
    let mut cases = Vec::new();
    let broken_requests = requests.len();
    for (what, broken, name) in requests {
        // 版と世代は、送り口が取れなくても見分ける（待っても直らない）。
        let shut = (name != "response_not_allowed").then_some(Shut::StaleGeneration);
        cases.push((what, broken, shut, None, Invalid, name));
    }
    for (what, shut, kind, name) in [
        (
            "世代の送り口がない",
            Shut::StaleGeneration,
            NotFetched,
            "stale_generation",
        ),
        (
            "送り口がない",
            Shut::RpcBindingMissing,
            NotFetched,
            "stale_generation",
        ),
        ("経路が違う", Shut::WrongRoute, Invalid, "wrong_route"),
    ] {
        cases.push((what, fine, Some(shut), None, kind, name));
    }
    for (what, check, kind, name) in [
        (
            "検査：世代",
            Check::StaleGeneration,
            NotFetched,
            "stale_generation",
        ),
        (
            "検査：混雑",
            Check::Unavailable,
            NotFetched,
            "validation_unavailable",
        ),
        (
            "検査：選べない",
            Check::ResponseNotAllowed,
            Invalid,
            "response_not_allowed",
        ),
        (
            "検査：指紋",
            Check::FingerprintMismatch,
            Invalid,
            "fingerprint_mismatch",
        ),
        ("検査：経路", Check::WrongRoute, Invalid, "wrong_route"),
    ] {
        cases.push((what, fine, None, Some(check), kind, name));
    }

    let disk = Disk::new("answer-refused");
    let (d, door) = disk.with_door();
    let (_, world) = d.working().await;
    for (n, (what, broken, shut, check, kind, name)) in cases.into_iter().enumerate() {
        let rpc = n as i64;
        world.ask(rpc, "ls", &ALL);
        let card = d.card().await;
        let mut request = reply(&card, allow(), &format!("ok{n}"));
        broken(&mut request);
        *door.shut.lock().unwrap() = shut;
        *door.fails.lock().unwrap() = check;
        let error = d.answer(&card, request.clone()).unwrap_err();
        assert_eq!(
            (error.kind, error.approval_kind.as_deref()),
            (kind, Some(name)),
            "{what}"
        );
        let later = (kind == NotFetched).then_some(ApiErrorHint::RetryLater);
        assert_eq!(error.hint, later, "{what}");
        assert_eq!(d.card().await.id, card.id, "{what}");
        let stored = disk.store().idempotent_response(&request.idempotency_key);
        assert_eq!(stored.unwrap(), None, "{what}");

        // 断っている間に、Codex が取り下げた。
        let of = world.clone();
        let withdraw = move || of.notice("serverRequest/resolved", json!({ "requestId": rpc }));
        match n < broken_requests {
            true => withdraw(),
            false => *door.reached.lock().unwrap() = Some(Box::new(withdraw)),
        }
        assert_closed(d.answer(&card, request), "rpc_binding_missing");
        *door.shut.lock().unwrap() = None;
        *door.fails.lock().unwrap() = None;
        assert!(d.cards().await.is_empty(), "{what}");
    }
    d.assert_heard(&world, &[]);
}

fn seen(request: &mut AnswerRequest) -> &mut ApprovalRef {
    request.approval.as_mut().unwrap()
}

fn allowing(request: &mut AnswerRequest) -> &mut AllowAnswer {
    let AttentionAnswer::Allow(allow) = &mut request.answer else {
        panic!("許可ではない");
    };
    allow
}

/// Codex がもう答えを待っていないと検査で分かったら、その場で閉じる。
#[tokio::test]
async fn a_card_codex_no_longer_waits_on_is_closed() {
    for (why, name) in [
        (
            ApprovalValidationError::RpcBindingMissing,
            "rpc_binding_missing",
        ),
        (ApprovalValidationError::AlreadyConsumed, "already_consumed"),
    ] {
        let disk = Disk::new(&format!("answer-gone-{name}"));
        let (d, door) = disk.with_door();
        let (_, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        *door.fails.lock().unwrap() = Some(why);
        assert_closed(d.answer(&card, reply(&card, allow(), "ok")), name);
        let closed = disk.store().attention(&card.id).unwrap();
        assert_eq!(closed.status, AttentionStatus::Dismissed);
        assert!(disk.packs().is_empty());
        d.assert_heard(&world, &[]);
    }
}

/// 保存した経路が壊れていれば、送らずに断る。
#[tokio::test]
async fn a_card_with_a_broken_route_is_not_answered() {
    for route in ["claude_code", "x"] {
        let disk = Disk::new(&format!("answer-route-{route}"));
        let d = disk.open();
        let (_, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        disk.raw(&format!("UPDATE approvals SET route = '{route}'"));
        let error = d.answer(&card, reply(&card, allow(), "ok")).unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Invalid);
        assert_eq!(error.approval_kind.as_deref(), Some("wrong_route"));
        assert_eq!(d.card().await.id, card.id);
        assert!(world.decisions().is_empty());
    }
}

/// 相手が答えを読まない間も、ほかの会話と、同じ会話の「止める」「閉じる」は待たされない。
#[tokio::test]
async fn a_stuck_answer_holds_up_nobody() {
    let mut disk = Disk::new("answer-stuck");
    disk.write = Duration::from_secs(60);
    let d = disk.open();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    *world.unread.lock().unwrap() = Some("decision");
    let started = Instant::now();
    d.answer(&card, reply(&card, allow(), "ok")).unwrap();
    d.wait("書き始め", || world.blocked.load(Ordering::SeqCst));
    d.others_go_on().await;
    d.h.service.interrupt_session(&id).unwrap();
    assert!(world.blocked.load(Ordering::SeqCst));
    assert_eq!(disk.delivery(&card), PENDING);
    d.h.service.close_session(&id).unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    d.wait("送り終わり", || disk.delivery(&card) != PENDING);
    let end = disk.delivery(&card);
    assert!(end.starts_with("unknown delivery_uncertain "), "{end}");
    let [line] = &disk.undelivered(&id, "ls")[..] else {
        panic!("1行残る");
    };
    assert!(line.contains("途中まで行われた可能性"), "{line}");
}

/// 同じコマンドの確認が2件あっても、答えた方だけに返る。
#[tokio::test]
async fn an_answer_goes_to_its_own_request() {
    let disk = Disk::new("answer-twins");
    let d = disk.open();
    let (_, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    d.card().await;
    world.ask(2, "ls", &ALL);
    let [first, second] = d.cards().await.try_into().unwrap();
    d.answer(&second, reply(&second, allow(), "ok")).unwrap();
    d.settle(&disk, &second, WRITTEN);
    assert_eq!(d.card().await.id, first.id);
    d.assert_heard(&world, &[(2, "accept")]);
}

/// 取消も断りも返せない要求では、作業を止めて断る。断れているので、届かなかったとは知らせない。
#[tokio::test]
async fn a_refusal_that_stops_the_turn_is_not_reported_as_lost() {
    let disk = Disk::new("answer-interrupt");
    let d = disk.open();
    let (id, world) = d.working().await;
    world.script.lock().unwrap().ack_interrupt = true;
    world.ask(1, "ls", &["accept"]);
    let card = d.card().await;
    assert_eq!(offer(&card).choices, ["allow_once", "cancel"]);
    d.answer(&card, reply(&card, deny(), "ok")).unwrap();
    d.settle(
        &disk,
        &card,
        "not_sent cancel_unrepresentable interrupt_requested",
    );
    d.until(&id, SessionState::Idle).await;
    d.assert_heard(&world, &[]);
    assert!(disk.undelivered(&id, "ls").is_empty());
}

/// 答えを渡す係が落ちたら、許可は出さずに断り直し、分からないと1行残す。
#[tokio::test]
async fn a_lost_allow_is_refused_and_told() {
    let disk = Disk::new("answer-lost");
    let (d, door) = disk.with_door();
    let (id, world) = d.working().await;
    world.ask(1, "ls", &ALL);
    let card = d.card().await;
    *door.before.lock().unwrap() = Some(Box::new(|_| panic!("係が落ちる（試験）")));
    d.answer(&card, reply(&card, allow(), "ok")).unwrap();
    d.settle(&disk, &card, "unknown sender_lost not_needed");
    d.wait("断り", || world.decisions().len() == 1);
    d.assert_refused(&world, &[1]);
    assert_eq!(disk.undelivered(&id, "ls").len(), 1);
}

/// 開いたまま再起動した確認は、前提が変わったのではなく、再起動で答えられなくなったと出す（#2173）。
#[tokio::test]
async fn a_card_lost_in_a_restart_says_so() {
    for crash in [false, true] {
        let disk = Disk::new(&format!("approve-lost-{crash}"));
        let d = disk.open();
        let (_, world) = d.working().await;
        world.ask(1, "ls", &ALL);
        let card = d.card().await;
        if !crash {
            d.h.service.shutdown();
        }
        drop(d);
        let d = disk.open();
        assert!(d.cards().await.is_empty());
        assert_eq!(
            d.summary(&card),
            "失効（Deck の再起動で答えられなくなった）"
        );
    }
}

/// 答えを渡している途中で Deck が止まったら、次の起動で「分からない」にして、1行残す。送り直さない。
#[tokio::test]
async fn an_answer_being_sent_when_deck_stops_is_told_after_the_restart() {
    for (pressed, word) in [
        (allow(), "途中まで行われた可能性"),
        (deny(), "許可は送っていない"),
    ] {
        let disk = Disk::new(&format!(
            "answer-restart-{}",
            matches!(pressed, AttentionAnswer::Allow(_))
        ));
        let (d, door) = disk.with_door();
        let (id, world) = d.working().await;
        world.ask(1, "touch secret-name", &ALL);
        let card = d.card().await;
        let halted = door.halt();
        d.answer(&card, reply(&card, pressed, "ok")).unwrap();
        halted.wait();
        drop(d);
        let d = disk.open();
        assert_eq!(disk.delivery(&card), "unknown service_stopped -");
        let [line] = &disk.undelivered(&id, "secret-name")[..] else {
            panic!("1行残る");
        };
        assert!(line.contains(word), "{line}");
        // つなぎ直した画面にも、今の送達が出る。
        assert!(d.summary(&card).contains(word));
        drop(d);
        let _d = disk.open();
        assert_eq!(disk.undelivered(&id, "secret-name").len(), 1);
        assert!(world.decisions().is_empty());
    }
}
