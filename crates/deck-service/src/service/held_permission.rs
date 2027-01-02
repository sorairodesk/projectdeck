//! 答えのない権限の確認を保留にして、作業を先へ進め、あとで許可されたらその操作だけを1回通す（#841）。
//!
//! 作業セッションの権限の確認に10分答えがないと、Deck は CLI に断りを返す（`attention_timeout.rs`）。CLI の
//! ターンは1つの答えを待つ間止まるので、待たせ続けるとほかの手順も進まないため。ここでは、断るのと同時に、
//! 期限のない「保留の確認」を開く。
//!
//! 1. 期限が来たら、保留の確認を記録してから断る（[`Service::hold_on_timeout`]）。断りの文で、その手順だけ
//!    飛ばして進めるよう伝える。
//! 2. 利用者が許可すると、同じ会話の順番待ちに知らせを入れる（[`Service::answer_held`]）。
//! 3. 会話が同じ操作をもう一度聞いてきたら、その1回だけを Deck が許可する（[`Service::settle_held_asks`]）。
//!
//! 通すのは、見せた入力そのもの（[`operation`]）で、名前のあるファイル・作業フォルダ・ブランチが保留のときと
//! 同じもの（[`deck_agent::hold_scene`]）だけ。許可が効くのは、知らせを渡したターンが終わるまで。
//!
//! 許可したかは DB の判断待ちだけが決める。`held_permissions.json` は、まだ使っていない許可の覚えで、ここに
//! なければ通さない。使うときは消してから CLI に答えるので、途中で落ちたときは2回通らず、もう一度聞く。
//!
//! 保留の確認の ID は `held-permission:<元の確認の ID>`（[`deck_api::is_held_permission`]）。

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_agent::{AgentRuntime, PermissionDecision};
use deck_store::QueueTarget;
use serde::{Deserialize, Serialize};

use super::attention_stale::unneeded;
use super::*;

/// 1つの会話で、答えを待つ保留の数の上限。
const MAX_OPEN: usize = 5;
/// 保留の間に同じ操作をまた聞かれたとき、待たせずに断る回数。それからは、ふつうに答えを待つ。
const REFUSE_AT_ONCE: u32 = 3;
/// 知らせを渡してから、許可が効く長さの上限（ターンが終わらないとき）。
const GRANT_SECS: i64 = 24 * 60 * 60;
/// 会話に伝える入力の長さの上限（文字）。
const INPUT_MAX_CHARS: usize = 4000;

/// 保留にした操作について、CLI に返す断りの文。
pub(crate) const HELD_MESSAGE: &str = "Deck: 10分たっても利用者の答えがなかったので、この操作は許可して\
いません。答えは保留にしました。この手順だけを飛ばし、これに頼らない手順を最後まで進めてください。許可されたら、\
この会話に知らせが届きます。それまで同じ操作を繰り返したり、別のやり方で同じことをしたりしないでください。最後の返答に、\
この手順を「許可待ち」として書いてください。";

/// 保留の間に同じ操作をまた聞かれたときの断りの文。
pub(crate) const STILL_HELD_MESSAGE: &str = "Deck: この操作は、まだ利用者の許可を待っています（保留）。\
許可されたら知らせが届くので、それまで繰り返さず、この手順を飛ばしてほかを進めてください。";

/// 保留にしたあとに、操作の場が変わっていたので許可を受けなかったときの断り。
const MOVED_MESSAGE: &str = "保留にしたあとに、この操作が使うファイルかブランチが変わったので、許可しなかった。今の中身で出し直した判断待ちを\
確かめてから答える";

/// 使わずに終わった許可の1行の頭。
const UNUSED: &str = "許可したが、行われなかった";

/// 閉じた保留の理由。
const ALREADY_ALLOWED: &str = "同じ操作をもう許可した";

/// 保留の確認を閉じる答えの、許可の覚え。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Grant {
    /// 許可で閉じた保留の確認。
    held: AttentionId,
    session: SessionId,
    /// 許可を伝える、順番待ちの行。
    queued: QueuedMessageId,
    /// 知らせを会話に渡した時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handed_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GrantsFile {
    version: u32,
    #[serde(default)]
    grants: Vec<Grant>,
}

/// まだ使っていない許可の覚え。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct HeldPermissions {
    path: Option<PathBuf>,
    grants: Vec<Grant>,
    /// 保留ごとに、待たせずに断った回数（メモリだけ）。
    refused: HashMap<AttentionId, u32>,
}

impl HeldPermissions {
    /// `dir`（dot の記憶を置くフォルダ）の `held_permissions.json` を読む。空のパスなら保存しない。読めなければ
    /// 覚えなしで始める（通さずに聞く側）。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("held_permissions.json");
        let read = fs::read_to_string(&path)
            .and_then(|text| serde_json::from_str::<GrantsFile>(&text).map_err(io::Error::other));
        let grants = match read {
            Ok(file) => file.grants,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!("deck-service: {} を読めない: {error}", path.display());
                }
                Vec::new()
            }
        };
        Self {
            path: Some(path),
            grants,
            refused: HashMap::new(),
        }
    }

    /// 覚えを変えて保存する。保存できなければ、変えない。
    fn change(&mut self, change: impl FnOnce(&mut Vec<Grant>)) -> io::Result<()> {
        let mut grants = self.grants.clone();
        change(&mut grants);
        if grants == self.grants {
            return Ok(());
        }
        if let Some(path) = &self.path {
            let file = GrantsFile { version: 1, grants };
            let text = serde_json::to_string_pretty(&file).map_err(io::Error::other)?;
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let temp = path.with_extension("json.tmp");
            fs::write(&temp, text)?;
            fs::rename(&temp, path)?;
            grants = file.grants;
        }
        self.grants = grants;
        Ok(())
    }

    fn of(&self, session: &SessionId) -> Vec<Grant> {
        let mine = self.grants.iter().filter(|g| &g.session == session);
        mine.cloned().collect()
    }
}

/// 権限の確認の操作：道具・止められたパス・入力。Bash の `description` は飾りの説明で、言い直すたびに変わるので
/// 外す。同じ操作かは、これが等しいかで決める。
type Operation = (String, Option<String>, serde_json::Value);

fn operation(permission: &PermissionRequest) -> Option<Operation> {
    if permission.truncation.is_some() || permission.approval.is_some() {
        return None;
    }
    let mut input: serde_json::Value = serde_json::from_str(&permission.input_preview).ok()?;
    if permission.tool_name == "Bash" {
        input.as_object_mut()?.remove("description");
    }
    Some((
        permission.tool_name.clone(),
        permission.blocked_path.clone(),
        input,
    ))
}

fn operation_of(item: &AttentionItem) -> Option<Operation> {
    item.permission.as_ref().and_then(operation)
}

/// CLI の権限の確認で、Deck がまだ答えていないものか。
fn is_plain_ask(item: &AttentionItem) -> bool {
    restart_permission::lost_on_restart(item) && !item.is_by_policy() && item.session.is_some()
}

/// 保留の答えで Deck が答えた確認か（`replaces` が保留を指す）。
pub(crate) fn answered_by_held(item: &AttentionItem) -> bool {
    item.is_by_policy() && item.replaces.as_ref().is_some_and(is_held_permission)
}

/// 同じ会話の、同じ操作か。
pub(super) fn same_step(a: &AttentionItem, b: &AttentionItem) -> bool {
    a.session == b.session && operation_of(a).is_some_and(|step| Some(step) == operation_of(b))
}

fn allowed(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Answered
        && matches!(item.answer, Some(AttentionAnswer::Allow(_)))
}

/// 期限の来た確認 `item` を保留にするときの問い。Deck が聞いた理由（`…よいですか（理由）`）も残す。
fn held_ask(item: &AttentionItem) -> String {
    let tool = item.permission.as_ref().map_or("?", |p| &p.tool_name);
    let why = item.ask.split_once("ですか（").map_or("", |(_, why)| why);
    let why = match why.strip_suffix('）') {
        Some(why) => format!("（{why}）"),
        None => String::new(),
    };
    format!(
        "10分答えがなかった {tool} の実行{why}を、あとから1回だけ許可しますか。作業はこの手順を飛ばして進んでいます。\
         許可すると、そのときの作業フォルダの中身で動きます"
    )
}

/// 出し直した保留の問いに足す文。
const CHANGED_NOTE: &str = "。保留にしたあとに、使うファイルかブランチが変わりました。今の中身を確かめてから答えてください";

/// `item` の代わりに開く保留の確認。問いは `item` のまま。`id` は新しい ID、`scene` は今の場の印。
fn held_item(item: &AttentionItem, id: String, scene: String, now: Timestamp) -> AttentionItem {
    AttentionItem {
        id: AttentionId(id),
        status: AttentionStatus::Open,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: Some(scene),
        resolution: None,
        by_policy: None,
        display: None,
        ..item.clone()
    }
}

/// 会話に伝える、操作の中身。
fn described(item: &AttentionItem) -> String {
    let Some(permission) = &item.permission else {
        return "?".into();
    };
    let input = crate::redact::redacted(&permission.input_preview);
    let cut = input.chars().count() > INPUT_MAX_CHARS;
    let shown: String = input.chars().take(INPUT_MAX_CHARS).collect();
    let note = if cut {
        "（長いので、ここで切った。前に頼んだときと同じ入力にする）"
    } else {
        ""
    };
    format!("道具: {}\n入力: {shown}{note}", permission.tool_name)
}

/// 前のターンが途中で止まっていた会話には、この知らせが続きの代わりになる。
const GO_ON: &str =
    "前のターンが途中で止まっていれば、どこまで済んだかを確かめて、その続きも進めてください。";

fn allowed_text(item: &AttentionItem, via: &str) -> String {
    format!(
        "［Deck からの自動の知らせ］保留にしていた次の操作を、利用者が許可しました{via}。\n{}\n\n\
         まだ要るなら、このターンのうちに、同じ入力のまま1回だけ行ってください（入力を変えると、もう一度確認になります）。\
         前に済んでいるか、もう要らなければ、行わないでください。{GO_ON}",
        described(item)
    )
}

fn denied_text(item: &AttentionItem, message: &str, via: &str) -> String {
    let why = match crate::redact::redacted(message.trim()) {
        why if why.is_empty() => String::new(),
        why => format!("\n理由: {why}"),
    };
    format!(
        "［Deck からの自動の知らせ］保留にしていた次の操作を、利用者が断りました{via}。\n{}{why}\n\n\
         この操作は行わず、断られたことを踏まえて、作業を終えるか、別のやり方を考えてください。{GO_ON}",
        described(item)
    )
}

/// 全体の流れに出す、操作の短い名前。
fn short(item: &AttentionItem) -> String {
    crate::redact::redacted(&restart_permission::what(item))
}

impl Service {
    /// 権限の確認の、今の場の印。保留にできない操作なら `None`。
    fn hold_scene_of(&self, session: &AgentSession, item: &AttentionItem) -> Option<String> {
        let permission = item.permission.as_ref()?;
        let input = serde_json::from_str(&permission.input_preview).ok()?;
        let root = Path::new(session.cwd.as_deref()?);
        deck_agent::hold_scene(&permission.tool_name, &input, root)
            .map(|scene| format!("scene={scene}"))
    }

    /// `session` の、答えを待つ保留。
    fn open_held(&self, session: &SessionId) -> Vec<AttentionItem> {
        let state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("deck-service: 保留の確認を読めない: {error}");
                return Vec::new();
            }
        };
        let open = state.open_attention.into_iter();
        open.filter(|item| is_held_permission(&item.id) && item.session.as_ref() == Some(session))
            .collect()
    }

    /// 答えを待つ保留の数（作業のターンが終わった知らせに添える）。
    pub(super) fn open_held_count(&self, session: &SessionId) -> usize {
        self.open_held(session).len()
    }

    /// 期限の来た確認 `item` を保留にし、代わりに CLI に返す文を返す。保留にできなければ `None`（今までどおり断る）。
    /// 記録してから断るので、断る前に落ちても、保留だけが残って利用者に見える。
    pub(super) fn hold_on_timeout(
        &self,
        runtime: &dyn AgentRuntime,
        item: &AttentionItem,
    ) -> Option<&'static str> {
        let (id, permission) = (item.session.as_ref()?, item.permission.as_ref()?);
        if !runtime.may_hold(id, &permission.request_id) {
            return None;
        }
        let operation = operation(permission)?;
        let session = self.find_session(&lock(&self.inner), id).ok()?;
        if session.role != Some(SessionRole::Work) || session.provider != Provider::ClaudeCode {
            return None;
        }
        let open = self.open_held(id);
        if open
            .iter()
            .any(|held| operation_of(held).as_ref() == Some(&operation))
        {
            return Some(HELD_MESSAGE);
        }
        if open.len() >= MAX_OPEN {
            return None;
        }
        let scene = self.hold_scene_of(&session, item)?;
        // 前の許可で通せなかった同じ操作は、この保留で答え直す。2回通さないように、前の許可は終わらせる。
        let again = Some("そのときは通せなかったので、もう一度保留にした");
        if !self.retire_grants(id, &operation, again) {
            return None;
        }
        let now = self.clock.now();
        let mut held = held_item(
            item,
            format!("{HELD_PERMISSION_PREFIX}{}", item.id.0),
            scene,
            now,
        );
        held.replaces = Some(item.id.clone());
        held.ask = held_ask(item);
        let opened = DeckEvent::AttentionOpened(held);
        match self.record(&mut lock(&self.inner), now, opened) {
            Ok(()) => Some(HELD_MESSAGE),
            Err(error) => {
                eprintln!("deck-service: {} を保留にできない: {error}", item.id);
                None
            }
        }
    }

    /// 断れなかった（会話がもうない）確認 `item` の保留を閉じる。
    pub(super) fn drop_held_of(&self, item: &AttentionItem) {
        let Some(session) = &item.session else {
            return;
        };
        for held in self.open_held(session) {
            if held.replaces.as_ref() == Some(&item.id) {
                self.close_held(&held, "作業のセッションがもうない");
            }
        }
    }

    fn close_held(&self, held: &AttentionItem, reason: &str) {
        let now = self.clock.now();
        let closed = unneeded(&held.id, reason, now);
        if let Err(error) = self.record(&mut lock(&self.inner), now, closed) {
            eprintln!(
                "deck-service: 保留の確認 {} を閉じられない: {error}",
                held.id
            );
        }
    }

    /// 保留の確認に答える。`runtime` のロックを持ったまま呼ぶ。答え・会話への知らせ・再送の鍵は1回で書く。
    pub(super) fn answer_held(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &AttentionId,
        request: &AnswerRequest,
        print: String,
    ) -> Result<AttentionItem, ApiError> {
        let mut granted = false;
        let answered = self.once_writing(&request.idempotency_key, print, || {
            let (mut item, session) = {
                let inner = lock(&self.inner);
                let item = inner.store.attention(id)?;
                let session = item.session.clone();
                let session = session.ok_or_else(|| internal("保留の確認にセッションがない"))?;
                (item, self.find_session(&inner, &session))
            };
            if item.status != AttentionStatus::Open {
                return Err(conflict("この判断待ちはもう閉じている"));
            }
            check_answer(&item, &request.answer)?;
            let session = session
                .ok()
                .filter(|session| !is_ended(session.state))
                .ok_or_else(|| conflict("作業のセッションが終わったので、もう続けられない"))?;
            let via = self.via_note(id);
            let text = match &request.answer {
                AttentionAnswer::Allow(_) => {
                    self.ensure_scene_kept(&session, &item)?;
                    allowed_text(&item, &via)
                }
                AttentionAnswer::Deny(deny) => denied_text(&item, &deny.message, &via),
                _ => return Err(invalid("権限の確認には allow か deny で答える")),
            };
            let target = QueueTarget::Session(session.id.clone());
            let row = self.queue_row(target, &text, &request.idempotency_key);
            if matches!(request.answer, AttentionAnswer::Allow(_)) {
                let grant = Grant {
                    held: id.clone(),
                    session: session.id.clone(),
                    queued: row.id.clone(),
                    handed_at: None,
                };
                // 先に覚える。ここで落ちても、DB に「許可」がないので通らない。
                lock(&self.held_permissions)
                    .change(|grants| {
                        // 答えを書く途中で落ちたときの、古い行。
                        grants.retain(|old| old.held != grant.held);
                        grants.push(grant);
                    })
                    .map_err(|error| internal(format!("許可を覚えられない: {error}")))?;
                granted = true;
            }
            let now = self.clock.now();
            item.status = AttentionStatus::Answered;
            item.answer = Some(request.answer.clone());
            item.resolved_at = Some(now);
            let resolved = AttentionResolved {
                id: id.clone(),
                status: item.status,
                answer: item.answer.clone(),
                resolved_at: now,
                resolution: None,
            };
            let events = vec![DeckEvent::AttentionResolved(resolved)];
            Ok((item, events, Some(QueuedRow::User(row))))
        });
        let (mut item, duplicate) = match answered {
            Ok(answered) => answered,
            Err(error) => {
                // 書けたあとの配信だけが失敗したのなら、許可は届いている。
                let stored = lock(&self.inner).store.attention(id);
                if granted && !stored.is_ok_and(|item| allowed(&item)) {
                    self.forget_grant(id);
                }
                return Err(error);
            }
        };
        if !duplicate {
            if granted {
                self.pass_waiting_ask(runtime, &item);
            }
            // 知らせは、次の取り出しで順番待ちから渡す。
            self.queue_dirty.store(true, Ordering::SeqCst);
        }
        crate::attention::decorate(&mut item);
        self.mark_explained(std::slice::from_mut(&mut item))?;
        Ok(item)
    }

    /// 場の印が保留のときと同じか確かめる。違えば、古い保留を閉じ、今の印で開き直してから断る。
    fn ensure_scene_kept(
        &self,
        session: &AgentSession,
        held: &AttentionItem,
    ) -> Result<(), ApiError> {
        let scene = self.hold_scene_of(session, held);
        if scene.is_some() && scene == held.premise {
            return Ok(());
        }
        let now = self.clock.now();
        let mut events = vec![unneeded(&held.id, "使うファイルかブランチが変わった", now)];
        let reopened = scene.is_some();
        if let Some(scene) = scene {
            let id = format!("{}~{:x}", held.id.0, now.unix_secs());
            let mut again = held_item(held, id, scene, now);
            if !again.ask.ends_with(CHANGED_NOTE) {
                again.ask.push_str(CHANGED_NOTE);
            }
            events.push(DeckEvent::AttentionOpened(again));
        }
        self.record_all(&mut lock(&self.inner), now, events)?;
        Err(conflict(match reopened {
            true => MOVED_MESSAGE,
            false => "保留にしたあとに、この操作が使うファイルが読めなくなったので、許可しなかった",
        }))
    }

    /// 許可した保留と同じ操作の、ふつうの確認が開いていれば、期限を待たずに、その許可で通す。
    fn pass_waiting_ask(&self, runtime: &mut dyn AgentRuntime, held: &AttentionItem) {
        let Ok(state) = lock(&self.inner).store.state() else {
            return;
        };
        let wanted = operation_of(held);
        let same = |item: &&AttentionItem| {
            is_plain_ask(item) && item.session == held.session && operation_of(item) == wanted
        };
        for item in state.open_attention.iter().filter(same) {
            if self.pass_with_grant(runtime, item).is_some() {
                self.pump_locked(runtime);
                return;
            }
        }
    }

    /// CLI から届いた確認のうち、許可した保留と同じものを1回だけ通し、保留のままのものを断る。記録する前に呼ぶ。
    /// CLI に答えたら `true`（閉じる出来事は deck-agent が出すので、呼んだ側がもう一度取り出す）。
    pub(super) fn settle_held_asks(
        &self,
        runtime: &mut dyn AgentRuntime,
        events: &mut [DeckEvent],
    ) -> bool {
        if self.stopping.load(Ordering::SeqCst) {
            return false;
        }
        let closed: HashSet<AttentionId> = events
            .iter()
            .filter_map(|event| match event {
                DeckEvent::AttentionResolved(resolved) => Some(resolved.id.clone()),
                _ => None,
            })
            .collect();
        let mut answered = false;
        for event in events {
            let DeckEvent::AttentionOpened(item) = event else {
                continue;
            };
            // 同じ回に取り下げられたものには、もう答えられない。
            if !is_plain_ask(item) || closed.contains(&item.id) {
                continue;
            }
            let passed = self.pass_with_grant(runtime, item);
            if let Some(held) = passed.or_else(|| self.refuse_still_held(runtime, item)) {
                item.by_policy = Some(true);
                item.replaces = Some(held);
                answered = true;
            }
        }
        answered
    }

    /// `item` が、許可した保留と同じ操作なら、その許可を使って通す。通したら保留の ID。
    fn pass_with_grant(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) -> Option<AttentionId> {
        let (id, permission) = (item.session.as_ref()?, item.permission.as_ref()?);
        let grants = lock(&self.held_permissions).of(id);
        if grants.is_empty()
            || self.draining()
            || !runtime.may_hold(id, &permission.request_id)
            || !self.deck_may_answer(item)
        {
            return None;
        }
        let operation = operation(permission)?;
        let (session, grant, held) = {
            let inner = lock(&self.inner);
            let session = self.find_session(&inner, id).ok()?;
            let (grant, held) = grants.into_iter().find_map(|grant| {
                let held = inner.store.attention(&grant.held).ok()?;
                let same = allowed(&held) && operation_of(&held).as_ref() == Some(&operation);
                same.then_some((grant, held))
            })?;
            (session, grant, held)
        };
        let scene = self.hold_scene_of(&session, item)?;
        if held.premise.as_ref() != Some(&scene) {
            return None;
        }
        // 渡し終えるまで、停止と保護を待たせる（#773）。
        let permit = self.deck_answer_permit(item).ok()?;
        // 先に使ったことにする。ここで落ちても、2回は通らない。
        if !self.forget_grant(&grant.held) {
            return None;
        }
        let allow = PermissionDecision::Allow {
            remember: false,
            updated_input: None,
        };
        let sent = runtime.answer_permission(id, &permission.request_id, allow);
        drop(permit);
        match sent {
            Ok(()) => {
                self.drop_notice(&grant);
                Some(grant.held)
            }
            Err(error) => {
                eprintln!("deck-service: 許可した操作を {id} に通せない: {error}");
                // CLI に何も渡していないと分かるときだけ、許可を戻す。
                let untouched = matches!(
                    error,
                    AgentError::UnknownRequest(_)
                        | AgentError::NotOwned(_)
                        | AgentError::Fenced { .. }
                );
                if !untouched {
                    // 通ったかもしれないので、戻さない。
                    self.drop_notice(&grant);
                    self.tell_grant_end(
                        &grant,
                        "許可したが、行われたか分からない",
                        "会話に渡す途中で失敗した",
                    );
                } else if let Err(error) =
                    lock(&self.held_permissions).change(|grants| grants.push(grant))
                {
                    eprintln!("deck-service: 使わなかった許可を戻せない: {error}");
                }
                None
            }
        }
    }

    /// 保留のままの操作をまた聞かれたら、待たせずに断る（[`REFUSE_AT_ONCE`] 回まで）。断ったら保留の ID。
    fn refuse_still_held(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) -> Option<AttentionId> {
        let (id, permission) = (item.session.as_ref()?, item.permission.as_ref()?);
        if !runtime.may_hold(id, &permission.request_id) {
            return None;
        }
        let operation = operation(permission)?;
        let held = self
            .open_held(id)
            .into_iter()
            .find(|held| operation_of(held).as_ref() == Some(&operation))?;
        {
            let mut permissions = lock(&self.held_permissions);
            let refused = permissions.refused.entry(held.id.clone()).or_default();
            if *refused >= REFUSE_AT_ONCE {
                return None;
            }
            *refused += 1;
        }
        let deny = PermissionDecision::Deny {
            message: STILL_HELD_MESSAGE.into(),
        };
        match runtime.answer_permission(id, &permission.request_id, deny) {
            Ok(()) => Some(held.id),
            Err(error) => {
                eprintln!("deck-service: 保留のままの操作を {id} に断れない: {error}");
                None
            }
        }
    }

    /// 利用者（か夜の Deck）がふつうの確認 `item` に答えた。同じ操作の、使っていない許可は終わらせる（許可したなら
    /// 2回、断ったなら断ったものが通るため）。許可したなら、同じ操作の保留も、もう要らない。
    pub(super) fn settle_same_held(&self, item: &AttentionItem, allowed: bool) {
        let (Some(session), Some(operation)) = (&item.session, operation_of(item)) else {
            return;
        };
        for held in self.open_held(session) {
            if allowed && operation_of(&held).as_ref() == Some(&operation) {
                self.close_held(&held, ALREADY_ALLOWED);
            }
        }
        let why = (!allowed).then_some("あとで、同じ操作を断った");
        self.retire_grants(session, &operation, why);
    }

    /// `operation` の、使っていない許可を終わらせる。`why` があれば、全体の流れに1行出す。覚えを消せなければ `false`。
    fn retire_grants(&self, session: &SessionId, operation: &Operation, why: Option<&str>) -> bool {
        let grants = lock(&self.held_permissions).of(session);
        grants.into_iter().all(|grant| {
            let held = lock(&self.inner).store.attention(&grant.held).ok();
            if held.as_ref().and_then(operation_of).as_ref() != Some(operation) {
                return true;
            }
            let forgotten = self.forget_grant(&grant.held);
            if forgotten {
                self.drop_notice(&grant);
                if let Some(why) = why {
                    self.tell_grant_end(&grant, UNUSED, why);
                }
            }
            forgotten
        })
    }

    /// 許可の覚えを消す。消せなければ `false`（通してはいけない）。
    fn forget_grant(&self, held: &AttentionId) -> bool {
        let gone = lock(&self.held_permissions)
            .change(|grants| grants.retain(|grant| &grant.held != held))
            .inspect_err(|error| {
                eprintln!("deck-service: 許可の覚え {held} を消せない: {error}");
            });
        gone.is_ok()
    }

    /// 使った許可の、まだ渡していない知らせを消す。
    fn drop_notice(&self, grant: &Grant) {
        if grant.handed_at.is_some() {
            return;
        }
        if let Err(error) = lock(&self.inner).store.remove_queued_message(&grant.queued) {
            eprintln!("deck-service: 要らなくなった許可の知らせを消せない: {error}");
        }
    }

    /// 順番待ちの行 `row` を会話に渡した（か、渡したかもしれない）。許可の知らせなら、ここから効く間を数える。
    /// 渡した直後、出来事を取り出す前に呼ぶ（すぐ終わったターンを見落とさないように）。
    pub(super) fn held_notice_handed(&self, row: &QueuedMessageId) {
        let now = self.clock.now();
        let mut held = lock(&self.held_permissions);
        let handed = held.change(|grants| {
            for grant in grants.iter_mut().filter(|grant| &grant.queued == row) {
                grant.handed_at = Some(now);
            }
        });
        if let Err(error) = handed {
            // 覚えられなくても、行がなくなるので、次の整理で終わる（通さない側）。
            eprintln!("deck-service: 許可の知らせを渡したことを覚えられない: {error}");
        }
    }

    /// 知らせを渡したターンが終わったら、使わなかった許可を終わらせる。途中で止まったターン（版の切り替え、枠切れ
    /// など）は、続きで行えるように終わりに数えない。
    pub(super) fn end_held_grants(&self, events: &[DeckEvent]) {
        for event in events {
            let DeckEvent::TurnFinished(turn) = event else {
                continue;
            };
            let cut = matches!(
                turn.stop_reason.as_deref(),
                Some("interrupted" | "process_exited" | deck_agent::OVERTAKEN)
            );
            if !turn.is_error && !cut {
                self.end_handed_grants(&turn.session);
            }
        }
    }

    /// `session` に知らせを渡した許可を終わらせる（ターンが終わった、利用者が中断した）。
    pub(super) fn end_handed_grants(&self, session: &SessionId) {
        // 終わらせるときに、もう一度ロックを取る。
        let grants = lock(&self.held_permissions).of(session);
        for grant in grants {
            if grant.handed_at.is_some() {
                self.end_unused(&grant, "会話がこの操作を行わずにターンを終えた");
            }
        }
    }

    /// 使わなかった許可を終わらせ、全体の流れに1行出す。
    fn end_unused(&self, grant: &Grant, why: &str) {
        if !self.forget_grant(&grant.held) {
            return;
        }
        self.drop_notice(grant);
        self.tell_grant_end(grant, UNUSED, why);
    }

    /// 許可がどう終わったかを、全体の流れに1行出す。
    fn tell_grant_end(&self, grant: &Grant, what: &str, why: &str) {
        let mut inner = lock(&self.inner);
        let Ok(held) = inner.store.attention(&grant.held) else {
            return;
        };
        let now = self.clock.now();
        let line = DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at: now,
            kind: TimelineKind::MessageSummary,
            summary: format!("{what}: {}（{why}）", short(&held)),
            work: held.work.clone(),
            session: Some(grant.session.clone()),
        });
        if let Err(error) = self.record(&mut inner, now, line) {
            eprintln!("deck-service: 使われなかった許可を記録できない: {error}");
        }
    }

    /// 許可の覚えを、今の様子に合わせる。定期整理から、`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn tend_held_permissions(&self) {
        let grants = lock(&self.held_permissions).grants.clone();
        let now = self.clock.now();
        for grant in grants {
            let (held, session, waiting) = {
                let inner = lock(&self.inner);
                let row = match inner.store.queued_message(&grant.queued) {
                    Ok(row) => row,
                    // 読めない間は決めない。
                    Err(_) => continue,
                };
                (
                    inner.store.attention(&grant.held).ok(),
                    self.find_session(&inner, &grant.session).ok(),
                    row.is_some(),
                )
            };
            if !held.as_ref().is_some_and(allowed) {
                // 覚えたあと、答えを書く前に落ちた。
                self.forget_grant(&grant.held);
            } else if session.is_none_or(|session| is_ended(session.state)) {
                self.end_unused(&grant, "作業のセッションが終わった");
            } else if grant.handed_at.is_none() && !waiting {
                self.end_unused(&grant, "知らせを渡す前に取り消された");
            } else if grant
                .handed_at
                .is_some_and(|at| at.secs_until(now) >= GRANT_SECS)
            {
                self.end_unused(&grant, "24時間たった");
            }
        }
        let open: Option<HashSet<AttentionId>> =
            lock(&self.inner).store.state().ok().map(|state| {
                let ids = state.open_attention.into_iter().map(|item| item.id);
                ids.filter(is_held_permission).collect()
            });
        if let Some(open) = open {
            lock(&self.held_permissions)
                .refused
                .retain(|id, _| open.contains(id));
        }
    }

    /// 利用枠が切れて、作業を `from` から次のアカウントの会話 `to` に移した。保留と、使っていない許可も移す。`to` が
    /// ない（区画の待ちに移った）ときは、閉じる。`from` を閉じる前に呼ぶ。
    pub(super) fn move_held(&self, from: &SessionId, to: Option<&SessionId>) {
        let now = self.clock.now();
        let open = self.open_held(from);
        let grants = lock(&self.held_permissions).of(from);
        let Some(to) = to else {
            const WAITS: &str = "作業が区画の待ちに移った。続きの会話で要れば、もう一度確認が出る";
            for held in &open {
                self.close_held(held, WAITS);
            }
            for grant in &grants {
                self.end_unused(grant, WAITS);
            }
            return;
        };
        for held in &open {
            let id = format!("{}~{:x}", held.id.0, now.unix_secs());
            let scene = held.premise.clone().unwrap_or_default();
            let moved = AttentionItem {
                session: Some(to.clone()),
                ..held_item(held, id, scene, now)
            };
            let events = vec![
                unneeded(&held.id, "次のアカウントの会話に移した", now),
                DeckEvent::AttentionOpened(moved),
            ];
            if let Err(error) = self.record_all(&mut lock(&self.inner), now, events) {
                eprintln!("deck-service: 保留の確認 {} を移せない: {error}", held.id);
            }
        }
        // 前の会話に残った知らせは、新しい会話の最初の指示に写っている。
        let moved = lock(&self.held_permissions).change(|grants| {
            for grant in grants.iter_mut().filter(|grant| &grant.session == from) {
                grant.session = to.clone();
                grant.handed_at = Some(now);
            }
        });
        if let Err(error) = moved {
            eprintln!("deck-service: 使っていない許可を {to} に移せない: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tool: &str, input: serde_json::Value) -> PermissionRequest {
        PermissionRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            tool_use_id: None,
            block_id: None,
            input_preview: input.to_string(),
            truncation: None,
            blocked_path: None,
            cwd: None,
            approval: None,
        }
    }

    #[test]
    fn only_the_description_of_a_command_may_differ() {
        use serde_json::json;
        let base = operation(&request(
            "Bash",
            json!({ "command": "npm i x", "description": "a", "timeout": 1 }),
        ))
        .unwrap();
        let same = json!({ "timeout": 1, "description": "b", "command": "npm i x" });
        assert_eq!(operation(&request("Bash", same)).unwrap(), base);
        for other in [
            json!({ "command": "npm i y", "timeout": 1 }),
            json!({ "command": "npm i x", "timeout": 2 }),
            json!({ "command": "npm i x" }),
            json!({ "command": "npm i x", "timeout": 1, "run_in_background": true }),
        ] {
            assert_ne!(operation(&request("Bash", other)).unwrap(), base);
        }
        // ほかの道具の `description` は、中身のことがある。
        let task = |text: &str| operation(&request("X", json!({ "description": text })));
        assert_ne!(task("a"), task("b"));
        let mut blocked = request("Bash", json!({ "command": "npm i x", "timeout": 1 }));
        blocked.blocked_path = Some("/etc".into());
        assert_ne!(operation(&blocked).unwrap(), base);
        blocked.input_preview = "not json".into();
        assert_eq!(operation(&blocked), None);
    }

    #[test]
    fn a_grant_that_cannot_be_written_is_not_forgotten() {
        let dir = std::env::temp_dir().join(format!("deck-held-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let grant = Grant {
            held: AttentionId("held-permission:a".into()),
            session: SessionId("s".into()),
            queued: QueuedMessageId("q".into()),
            handed_at: None,
        };
        let mut held = HeldPermissions::open(&dir);
        held.change(|grants| grants.push(grant.clone())).unwrap();
        let kept = HeldPermissions::open(&dir).of(&grant.session);
        assert_eq!(kept, std::slice::from_ref(&grant));
        fs::remove_dir_all(&dir).unwrap();
        fs::write(&dir, "").unwrap();
        assert!(held.change(Vec::clear).is_err());
        assert_eq!(held.of(&grant.session), [grant]);
        fs::remove_file(&dir).unwrap();
    }
}
