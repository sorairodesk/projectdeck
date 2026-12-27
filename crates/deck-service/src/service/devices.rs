//! 端末、サービスの PC の稼働状況、企画の PC、ホストごとの空き。

use std::collections::BTreeMap;

use deck_agent::RemoteHost;
use deck_api::*;
use serde_json::json;

use super::{Service, conflict, internal, is_ended, lock, not_found, stored_project, work_slots};
use crate::WorkHostError;
use crate::devices::PlaceError;
use crate::devices::placement::{AskedBy, Refusal};
use crate::host_status::{AccountUsage, ClaudeBlockLeft, HostMonitor, SessionInfo};
use deck_store::{StoreError, StoredState};

/// ホストが混んでいて、待てば始められる断りの文の頭。
const HOSTS_BUSY: &str = "ホストが混んでいるので、新しい作業はまだ始められない";

/// 端末につながらないだけの断りの文の頭。
const HOST_UNREACHABLE: &str = "端末につながらないので、新しい作業を始められない";

/// 端末につながらないだけの断りか。前から待っている作業は、つながるまで待たせる。
pub(super) fn is_unreachable_refusal(message: &str) -> bool {
    message.starts_with(HOST_UNREACHABLE)
}

/// ホストが混んでいるだけの断りか（#807）。始める側は失敗にせず、空くのを待つ。
pub(super) fn is_busy_refusal(message: &str) -> bool {
    message.starts_with(HOSTS_BUSY)
}

/// 「使っていいよ」がいつ切れるか（「OFF になります」の前に置く）。1日前の知らせに使う。
fn left_text(secs: i64) -> String {
    match (secs + 1_800) / 3_600 {
        ..=0 => "まもなく".to_owned(),
        hours => format!("あと約{hours}時間で"),
    }
}

impl Service {
    /// 判断待ちがまだ開いているか（ntfy の知らせを送る前に確かめる）。読めなければ `false`。
    pub(crate) fn attention_is_open(&self, id: &AttentionId) -> bool {
        lock(&self.inner)
            .store
            .attention(id)
            .is_ok_and(|item| item.status == AttentionStatus::Open)
    }

    /// 開いている判断待ちの全部（ntfy の知らせの見回りが読む、#1850）。
    pub(crate) fn open_attention(&self) -> Result<Vec<AttentionItem>, StoreError> {
        Ok(lock(&self.inner).store.state()?.open_attention)
    }

    /// 開発に使う端末と、その印。
    pub fn devices(&self) -> DeviceList {
        self.devices.list(self.clock.now())
    }

    /// 稼働状況を測るものを決める（本番の起動で、プロセスの上限を渡すため）。2回目は断る。
    pub fn enable_host_monitor(&self, monitor: HostMonitor) -> Result<(), String> {
        self.host_monitor
            .set(monitor)
            .map_err(|_| "稼働状況はもう設定してある".to_string())
    }

    /// サービスの PC の稼働状況（`GET /v2/host-status`）。呼ばれたときに測る。
    pub fn host_status(&self) -> Result<HostStatus, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let host = self.devices.service_host().clone();
        let sessions = SessionInfo::collect(&state.sessions, &state.bindings, &host);
        let monitor = self.host_monitor.get_or_init(|| HostMonitor::system(None));
        Ok(monitor.status(self.clock.now(), host, &sessions))
    }

    /// Claude の利用枠を、アカウントごとに数える（#646）。最初が既定のログインで、そのあとが
    /// `claude-accounts.json` に書いたアカウント。5時間のブロックはアカウントの中だけで分ける。
    pub fn claude_usage_by_account(&self) -> Result<Vec<AccountUsage>, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let host = self.devices.service_host().clone();
        let sessions = SessionInfo::collect(&state.sessions, &state.bindings, &host);
        let monitor = self.host_monitor.get_or_init(|| HostMonitor::system(None));
        Ok(monitor.claude_usage_by_account(self.clock.now(), &sessions))
    }

    /// アカウント（既定のログインは `None`）の今のブロックの残り（#683 の土台）。そのアカウントの記録の
    /// 置き場がこの PC になければ `None`。
    pub fn claude_block_left(
        &self,
        account: Option<&str>,
    ) -> Result<Option<ClaudeBlockLeft>, ApiError> {
        let now = self.clock.now();
        Ok(self
            .claude_usage_by_account()?
            .into_iter()
            .find(|usage| usage.account.as_deref() == account)
            .and_then(|usage| {
                let counted = usage.usage.as_ref()?;
                Some(ClaudeBlockLeft::of(usage.account.clone(), counted, now))
            }))
    }

    /// ホストごとの空きを測り直す（定期の処理、約1分ごと）。サービスの PC は稼働状況から、端末は SSH で
    /// 読む。つながらない端末は前の値を残す。
    pub fn refresh_host_capacity(&self) {
        self.refresh_service_capacity();
        for target in self.devices.probe_targets() {
            self.devices.capacity().probe(self.clock.now(), &target);
        }
    }

    /// サービスの PC の空きだけを測り直す。
    fn refresh_service_capacity(&self) {
        let host = self.devices.service_host().clone();
        match self.host_status() {
            Ok(status) => self
                .devices
                .capacity()
                .record_service(self.clock.now(), &status),
            Err(error) => self
                .devices
                .capacity()
                .record_service_error(&host, error.message),
        }
    }

    /// 作業を始める前に、サービスの PC を一度も測っていなければ測る（`runtime` のロックは持たずに呼ぶ）。
    /// 起動してすぐの回が、重さを知らないまま待ち行列を始めないようにするため。端末は SSH を待つので
    /// ここでは測らず、測れるまでは続けて始める数の決まりだけで抑える。
    pub fn measure_before_first_start(&self) {
        if self.devices.capacity().is_empty() {
            self.refresh_service_capacity();
        }
    }

    /// ホストごとの空き（`GET /v2/host-capacity`）。まだ一度も測っていなければ、その場で測る。
    pub fn host_capacity(&self) -> Result<HostCapacityList, ApiError> {
        if self.devices.capacity().is_empty() {
            self.refresh_host_capacity();
        }
        let state = lock(&self.inner).store.state()?;
        let work_sessions = self.work_sessions_by_host(&state);
        Ok(self.devices.capacity_list(self.clock.now(), &work_sessions))
    }

    /// セッションが動いた（動いている）ホスト。端末のセッションはその端末、ほかはサービスの PC。
    pub(super) fn session_host(&self, session: &AgentSession) -> HostId {
        match self.devices.find(&session.host) {
            Some(device) if device.remote.is_some() => session.host.clone(),
            _ => self.devices.service_host().clone(),
        }
    }

    /// ホストごとの、枠を使っている作業用のセッションの数（`work_slots.rs`）。待機中は数えない。
    fn work_sessions_by_host(&self, state: &StoredState) -> BTreeMap<HostId, u32> {
        let background = self.background_in_slots();
        let mut work_sessions: BTreeMap<HostId, u32> = BTreeMap::new();
        for session in &state.sessions {
            if work_slots::takes_slot(session, &background) {
                *work_sessions.entry(self.session_host(session)).or_default() += 1;
            }
        }
        work_sessions
    }

    /// 作業を始めたことを、そのホストの重さの見込みに入れる（`devices/placement.rs`）。
    pub(super) fn note_work_start(&self, role: SessionRole, session: &AgentSession) {
        if role == SessionRole::Work {
            let host = self.session_host(session);
            self.devices.capacity().note_start(&host, self.clock.now());
        }
    }

    /// 新しい作業用のセッションを、どのホストで起こし、どこにフォルダを置くか。`asked` に bot が
    /// 選んだホストが入る。空きは最後に測った値を使い、ここでは測り直さない（起動を待たせないため）。`except` は、
    /// 空きを見て選ぶときに外すホスト。頼みか企画で決まっているホストは、`except` にあっても変えない。
    pub(super) fn place_work(
        &self,
        state: &StoredState,
        project: Option<&ProjectId>,
        primary: &BindingTarget,
        asked: AskedBy,
        except: &[HostId],
    ) -> Result<HostPlan, ApiError> {
        let capacity = self
            .devices
            .capacity_list(self.clock.now(), &self.work_sessions_by_host(state));
        // 同じ作業を前に動かしたホスト（作業フォルダがそこにある）。紐づけの新しい順。
        let mut prefer: Vec<HostId> = Vec::new();
        for binding in state.bindings.iter().rev() {
            if &binding.target != primary {
                continue;
            }
            let Some(session) = state
                .sessions
                .iter()
                .find(|session| session.id == binding.session)
                .filter(|session| session.role == Some(SessionRole::Work))
            else {
                continue;
            };
            let host = self.session_host(session);
            if !prefer.contains(&host) {
                prefer.push(host);
            }
        }
        // サービスの PC でしか始められない作業は、空きを見て選ばない（#419）。
        let placed = match self.stays_on_service(primary) {
            true => self.devices.place_on_service(project, asked, &capacity),
            false => {
                let place = || {
                    self.devices
                        .place(project, asked, &capacity, &prefer, except)
                };
                let elsewhere = prefer
                    .iter()
                    .find(|id| !except.contains(id))
                    .is_some_and(|id| id != self.devices.service_host());
                // 作業フォルダがもうある端末と、選んである端末は、Deck の clone より優先する。Deck の clone があれば、
                // サービスの PC が `except` にあっても、ほかの端末には替えない（#2168）。
                match !elsewhere && self.uses_left_clone(primary) {
                    true => match self.devices.place_on_service(project, asked, &capacity) {
                        Err(PlaceError::NoClone(_)) => place(),
                        placed => placed,
                    },
                    false => place(),
                }
            }
        };
        placed.map_err(|error| self.place_refusal(error))
    }

    /// 同じ作業の、終わっていない会話が `host` に残っているか。push していない変更がそこにあるので、`host` のログインの
    /// 利用枠が切れていても、別のホストを選び直さない（#1823）。
    pub(super) fn conversation_stays_on(
        &self,
        state: &StoredState,
        primary: &BindingTarget,
        host: &HostId,
    ) -> bool {
        let bound = |id: &SessionId| {
            let mut bindings = state.bindings.iter();
            bindings.any(|binding| binding.session == *id && binding.target == *primary)
        };
        state.sessions.iter().any(|session| {
            session.role == Some(SessionRole::Work)
                && !is_ended(session.state)
                && self.session_host(session) == *host
                && bound(&session.id)
        })
    }

    fn place_refusal(&self, error: PlaceError) -> ApiError {
        let waits = matches!(&error, PlaceError::Refused(refused)
                if refused.iter().any(|(_, why)| why.passes()));
        let refused = conflict(self.place_error(error));
        match waits {
            true => refused.with_hint(ApiErrorHint::RetryLater),
            false => refused,
        }
    }

    /// 利用者の新しい Codex の作業を、サービスの PC で始められるか。
    pub(super) fn ensure_place_here(
        &self,
        state: &StoredState,
        project: Option<&ProjectId>,
    ) -> Result<(), ApiError> {
        let capacity = self
            .devices
            .capacity_list(self.clock.now(), &self.work_sessions_by_host(state));
        let placed = self
            .devices
            .place_on_service(project, AskedBy::User, &capacity);
        placed.map(|_| ()).map_err(|error| match error {
            PlaceError::NoClone(chosen) => conflict(format!(
                "Codex はサービスの PC でだけ動く。この企画は、動かす PC かデータの置き場所に {} を選んでいるので、どちらもサービスの PC にする",
                self.host_name(&chosen)
            )),
            error => self.place_refusal(error),
        })
    }

    /// dot が `start_track_session` の `host` に書いたホスト。サービスの PC の ID（または `service`）か、
    /// SSH の接続先がある端末の ID。
    pub(super) fn dot_host_choice(&self, host: &str) -> Result<WorkHostChoice, ApiError> {
        let id = HostId(host.trim().to_owned());
        if id.0 == "service" || &id == self.devices.service_host() {
            return Ok(WorkHostChoice::Service);
        }
        match self.devices.find(&id) {
            Some(device) if device.remote.is_some() => Ok(WorkHostChoice::Device(id)),
            Some(device) => Err(ApiError {
                hint: None,
                kind: ApiErrorKind::Invalid,
                message: format!(
                    "{} には SSH の接続先がないので、作業用のセッションを動かせない",
                    device.name
                ),
                approval_kind: None,
            }),
            None => Err(ApiError {
                hint: None,
                kind: ApiErrorKind::Invalid,
                message: format!(
                    "host の {} は、サービスの PC（{}）でも設定の端末でもない。deck_state の hosts で選べるホストが分かる",
                    id.0,
                    self.devices.service_host().0
                ),
                approval_kind: None,
            }),
        }
    }

    fn host_name(&self, host: &HostId) -> String {
        if host == self.devices.service_host() {
            return format!("サービスの PC（{}）", host.0);
        }
        self.devices
            .find(host)
            .map_or_else(|| host.0.clone(), |device| device.name.clone())
    }

    fn place_error(&self, error: PlaceError) -> String {
        match error {
            PlaceError::Plan(error) => self.plan_error(error),
            PlaceError::NoClone(host) => format!(
                "この企画の作業は、手元の clone か、選んだ起点の枝がサービスの PC にしかないので、{} では始められない。サービスの PC を選ぶ",
                self.host_name(&host)
            ),
            PlaceError::Unknown(host) => format!("{} という端末は設定にない", host.0),
            PlaceError::NoSessions(host) => format!(
                "{} には SSH の接続先がないので、作業用のセッションを動かせない",
                self.host_name(&host)
            ),
            PlaceError::NotAvailable(host) => format!(
                "{} の「開発に使える」の印が立っていない",
                self.host_name(&host)
            ),
            PlaceError::Refused(refused) => {
                let reasons: Vec<String> = refused
                    .iter()
                    .map(|(host, why)| format!("{}: {}", self.host_name(host), why.describe()))
                    .collect();
                // 1台でも、待てば空くホストがあれば待てる。
                let head = if refused.iter().any(|(_, why)| why.passes()) {
                    HOSTS_BUSY
                } else if refused.iter().any(|(_, why)| *why == Refusal::Unreachable) {
                    HOST_UNREACHABLE
                } else {
                    "新しい作業を置けるホストがない"
                };
                format!("{head}（{}）", reasons.join("、"))
            }
        }
    }

    /// 端末の「開発に使える」の印を切り替える。動いているセッションは止めない。携帯の印を立てると、
    /// 開いている dot の「使っていいよ」の頼みも閉じる。
    pub fn set_device_available(&self, id: &HostId, available: bool) -> Result<Device, ApiError> {
        let mut runtime = lock(&self.runtime);
        let device = self
            .devices
            .set_available(id, available, self.clock.now())
            .map_err(internal)?
            .ok_or_else(|| not_found(format!("端末 {}", id.0)))?;
        if device.kind == DeviceKind::Phone && available {
            self.close_go_ahead_requests(runtime.as_mut(), None)?;
        }
        Ok(device)
    }

    /// 7日たった「使っていいよ」（携帯の印）を下ろしてファイルに残し、切れる1日前に携帯の通知（ntfy）で1回だけ
    /// 知らせる（#865）。見回りから1分ごとに呼ぶ。
    ///
    /// おやすみモードの夜は送らず、夜のあとに送る。夜は24時間までなので、切れるのが夜の中なら、ふつうは夜に入る
    /// 前に送れている。夜を延ばしたときなど、どちらにも送れなければ、知らせずに切る。
    pub fn go_ahead_tick(&self) {
        match self.devices.settle_go_ahead() {
            Ok(off) => {
                for name in off {
                    println!("deck-service: 7日たったので、{name} の「使っていいよ」を OFF にした");
                }
            }
            Err(error) => {
                eprintln!(
                    "deck-service: 「使っていいよ」の期限を残せない（次の回に書き直す）: {error}"
                );
            }
        }
        let Some(closing) = self.devices.closing_go_ahead() else {
            return;
        };
        if self.is_overnight() {
            return;
        }
        let Some(notifications) = self.notifications.get() else {
            return;
        };
        let Some(ntfy) = notifications.sender() else {
            return;
        };
        let now = self.clock.now();
        if !self.devices.try_notice(now) {
            return;
        }
        let mut body = ntfy.test_message();
        body["title"] = json!(format!(
            "Deck: 「使っていいよ」が{} OFF になります",
            left_text(now.secs_until(closing.off_at))
        ));
        body["message"] = json!(
            "OFF になると、bot は作業を始める前に承認を待ちます（始めた作業は止まりません）。続けるなら、「その他」の「開発に使う端末」（アプリでは「設定」の中）で、いちど OFF にしてから ON にすると、そこからまた7日です。"
        );
        body["tags"] = json!(["hourglass_flowing_sand"]);
        let result = ntfy.send(&body);
        match &result {
            Ok(()) => {
                if let Err(error) = self.devices.told_closing(&closing) {
                    eprintln!(
                        "deck-service: 「使っていいよ」の期限を知らせたことを残せない: {error}"
                    );
                }
            }
            Err(error) => {
                eprintln!("deck-service: 「使っていいよ」の期限を ntfy に送れなかった: {error}");
            }
        }
        notifications.record(now, false, result);
    }

    /// 企画の端末（作業用のセッションを動かす端末）を決める。動いているセッションは動かさない。
    pub fn set_project_hosts(
        &self,
        project: &ProjectId,
        request: SetProjectHostsRequest,
    ) -> Result<ProjectHosts, ApiError> {
        stored_project(&lock(&self.inner), project)?;
        self.devices
            .set_project_hosts(project, request)
            .map_err(|error| match error {
                WorkHostError::UnknownDevice(id) => not_found(format!("端末 {}", id.0)),
                WorkHostError::NoSessions(name) => {
                    conflict(format!("{name} では作業用のセッションを動かせない"))
                }
                WorkHostError::Save(reason) => internal(reason),
            })
    }

    /// 作業用のセッションを始められないわけを、画面に出す文にする。
    pub(super) fn plan_error(&self, error: PlanError) -> String {
        let name = |host: &HostId| {
            self.devices
                .find(host)
                .map_or_else(|| host.0.clone(), |device| device.name.clone())
        };
        match error {
            PlanError::DataMissing(host) => format!(
                "この企画のデータの PC（{}）が設定にないか、SSH の接続先がない",
                name(&host)
            ),
            PlanError::DataUnreachable { work, data } => format!(
                "{} から {} のフォルダが見えず（設定の mounts）、{} の「開発に使える」の印も立っていない",
                work.as_ref()
                    .map_or_else(|| "サービスの PC".to_owned(), name),
                name(&data),
                name(&data)
            ),
        }
    }

    /// 端末で動いたセッションを続ける（fork する）ときの、その端末。サービスの PC で動いたなら `None`。
    /// 端末の印が下りていれば断る。
    pub(super) fn remote_for(
        &self,
        parent: &AgentSession,
        role: SessionRole,
    ) -> Result<Option<RemoteHost>, ApiError> {
        let Some(device) = self.devices.find(&parent.host) else {
            return Ok(None);
        };
        let Some(remote) = device.remote_host().filter(|_| role == SessionRole::Work) else {
            return Err(conflict(format!(
                "{} のセッションは Deck から続けられない。新しいセッションで始める",
                device.name
            ))
            .with_hint(ApiErrorHint::NewSession));
        };
        if !self.devices.is_available(&device.id) {
            return Err(conflict(format!(
                "{} の「開発に使える」の印が立っていない",
                device.name
            ))
            .with_hint(ApiErrorHint::RetryLater));
        }
        Ok(Some(remote))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_go_ahead_notice_says_soon_in_the_last_half_hour() {
        for (secs, want) in [
            (-1, "まもなく"),
            (0, "まもなく"),
            (1_799, "まもなく"),
            (1_800, "あと約1時間で"),
            (5_399, "あと約1時間で"),
            (5_400, "あと約2時間で"),
            (24 * 3_600, "あと約24時間で"),
        ] {
            assert_eq!(left_text(secs), want, "{secs}");
        }
    }
}
