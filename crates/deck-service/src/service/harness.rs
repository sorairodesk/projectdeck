//! 企画ごとに選ぶハーネス（#296、docs/harness.md）。

use deck_api::*;

use deck_store::{StoreError, StoredState};

use super::start_waits::StartWaits;
use super::{
    MAX_PAGE, Service, attention_timeout, check_target, conflict, invalid, lock, project_of,
    track_order,
};

impl Service {
    /// 今選べるハーネスと、企画ごとの選択。AI の構成を渡していなければ、選べるものはない。
    pub fn harnesses(&self) -> Result<HarnessesResponse, ApiError> {
        let choices = self.harness_choices();
        let selected = lock(&self.inner).store.project_harnesses()?;
        Ok(HarnessesResponse { choices, selected })
    }

    /// 企画のハーネスを選ぶか、組み込みに戻す。保存するだけで、動いているセッションは変えない（次に
    /// 起動するセッションから効く）。選べるのは今の [`HarnessesResponse::choices`] にあるものだけ。
    pub fn set_project_harness(
        &self,
        request: SetProjectHarnessRequest,
    ) -> Result<HarnessesResponse, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SettingsRoute::SetProjectHarness, "", &request);
        let key = request.idempotency_key.clone();
        let choices = self.harness_choices();
        let (response, _) = self.once(&key, print, || {
            if let Some(harness) = &request.harness
                && !choices.iter().any(|choice| &choice.harness == harness)
            {
                return Err(invalid(format!(
                    "選べるハーネスにない: {}/{}",
                    harness.repo, harness.name
                )));
            }
            let mut inner = lock(&self.inner);
            check_target(&inner, &BindingTarget::Project(request.project.clone()))?;
            let now = self.clock.now();
            inner
                .store
                .set_project_harness(&request.project, request.harness.as_ref(), now)?;
            let selected = inner.store.project_harnesses()?;
            Ok((
                HarnessesResponse {
                    choices: choices.clone(),
                    selected,
                },
                Vec::new(),
            ))
        })?;
        Ok(response)
    }

    fn harness_choices(&self) -> Vec<HarnessChoice> {
        self.agent_plugins
            .get()
            .map(|plugins| plugins.harness_choices())
            .unwrap_or_default()
    }
}

/// 起動に重ねる、企画が選んだハーネス（今の `current` で読んだもの）。
pub(super) struct HarnessUse {
    /// セッションの記録に残す名前（`<別リポジトリ>/harnesses/<ハーネス>`）と commit。
    pub(super) used: crate::UsedAgentConfig,
    pub(super) harness: crate::LoadedHarness,
}

/// 権限の確認を省く広さの順（狭い順）。知らない値は最も広いとみなす。
fn permission_breadth(mode: &str) -> usize {
    match mode {
        "default" => 0,
        "acceptEdits" => 1,
        "auto" => 2,
        _ => 3,
    }
}

/// 作業の権限のモード。ハーネスは本番の設定（`work_permission_mode`）より緩められず、狭めるときだけ
/// 効く。本番の設定がない（`claude` の既定に任せる）ときは、ハーネスでも変えない。
pub(crate) fn narrower_permission_mode(
    configured: Option<String>,
    harness: Option<&str>,
) -> Option<String> {
    match (configured, harness) {
        (Some(configured), Some(harness))
            if permission_breadth(harness) < permission_breadth(&configured) =>
        {
            Some(harness.to_string())
        }
        (configured, _) => configured,
    }
}

/// ハーネスの作業の追記・プラグイン・権限のモードを `spec` に重ねる。組み込みの指示と、AI の構成の
/// プラグインのあとに足すだけで、何も消さない。モデルと推論の強さは、企画・セッションの設定を先に
/// するので、起動の前に呼ぶ側で決める。
pub(super) fn apply_harness(spec: &mut deck_agent::LaunchSpec, harness: &HarnessUse) {
    apply_work_harness(spec, &harness.harness);
}

/// [`apply_harness`] の中身。回帰の比べ（deck-eval）も、作業セッションと同じ重ね方で使う。
pub fn apply_work_harness(spec: &mut deck_agent::LaunchSpec, loaded: &crate::LoadedHarness) {
    if let Some(append) = &loaded.work_append {
        spec.system_prompt_files.push(append.clone());
    }
    // AI の構成ですでに渡すフォルダ（同じ別リポジトリの同じプラグイン）は重ねない。
    for dir in &loaded.work_plugins {
        if !spec.plugin_dirs.contains(dir) {
            spec.plugin_dirs.push(dir.clone());
        }
    }
    spec.permission_mode = narrower_permission_mode(
        spec.permission_mode.take(),
        loaded.work_permission_mode.as_deref(),
    );
}

/// 企画が選んだハーネスを読めなかったこと。
pub(super) struct Unreadable {
    pub(super) pick: HarnessRef,
    pub(super) reason: String,
}

impl Unreadable {
    fn message(&self, project: &ProjectId) -> String {
        format!(
            "企画 {} が選んだハーネス {}/{} を読めないので、作業を始めない（{}）。\
             ハーネスを直すか、企画のハーネスを組み込みに戻す",
            project.0, self.pick.repo, self.pick.name, self.reason
        )
    }
}

impl Service {
    /// 企画が選んだハーネスを、今の `current` で読む。選んでいなければ `None`（組み込みで動く）。選んだ
    /// ものが読めなければ `conflict` で、その企画の作業は始めない（組み込みで黙って動かさない）。
    pub(super) fn project_harness(
        &self,
        project: &ProjectId,
    ) -> Result<Option<HarnessUse>, ApiError> {
        self.read_project_harness(project)?
            .map_err(|unreadable| conflict(unreadable.message(project)))
    }

    /// [`Self::project_harness`] の中身。読めないときは、選んだものと理由を返す（外の `Err` は保存先を
    /// 読めないとき）。読めたら、その時刻を覚える（読めない判断待ちで「待つ」と答えたあとに、また
    /// 読めなくなったかを見分ける）。
    pub(super) fn read_project_harness(
        &self,
        project: &ProjectId,
    ) -> Result<Result<Option<HarnessUse>, Unreadable>, StoreError> {
        let selected = lock(&self.inner)
            .store
            .project_harnesses()?
            .into_iter()
            .find(|selected| &selected.project == project);
        let Some(selected) = selected else {
            return Ok(Ok(None));
        };
        let pick = selected.harness;
        let loaded = self
            .agent_plugins
            .get()
            .ok_or_else(|| "AI の構成を渡していない".to_string())
            .and_then(|plugins| plugins.load_harness(&pick));
        match loaded {
            Ok((used, harness)) => {
                lock(&self.harness_readable).insert(ask_head(project, &pick), self.clock.now());
                Ok(Ok(Some(HarnessUse {
                    used: crate::UsedAgentConfig {
                        name: format!(
                            "{}/{}/{}",
                            used.name,
                            crate::harness::HARNESS_DIR,
                            harness.name
                        ),
                        commit: used.commit,
                    },
                    harness,
                })))
            }
            Err(reason) => Ok(Err(Unreadable { pick, reason })),
        }
    }

    /// 企画の統括 bot に重ねるハーネスの追記（`coordinator.append`）と、組み込みの指示に書き添える文。
    /// 全体の bot と、別の端末で動く bot には重ねない（ハーネスのフォルダはサービスの PC にある）。
    /// 選んだハーネスが読めないときも bot は止めず（利用者が bot と話して直せるように）、追記なしで
    /// 起動して、そのことを書き添える。書き添える文には別リポジトリの中身とパスを入れない。
    pub(crate) fn coordinator_harness(
        &self,
        project: Option<&ProjectId>,
        remote: bool,
    ) -> (Vec<std::path::PathBuf>, Option<String>) {
        let Some(project) = project else {
            return (Vec::new(), None);
        };
        match self.project_harness(project) {
            Ok(None) => (Vec::new(), None),
            Ok(Some(_)) if remote => (
                Vec::new(),
                Some(
                    "この bot は別の端末で動いているので、企画で選んだハーネスの統括 bot への追記は\
                     重ねていません。"
                        .into(),
                ),
            ),
            Ok(Some(harness)) => (harness.harness.coordinator_append.into_iter().collect(), None),
            Err(_) => (
                Vec::new(),
                Some(
                    "この企画で選んだハーネスが今は読めないので、その追記なしで動いています。\
                     この企画の作業セッションは始まりません。利用者に、画面の「モデルと推論」の\
                     「企画のハーネス」で選び直すか、別リポジトリのハーネスを直すよう伝えてください。"
                        .into(),
                ),
            ),
        }
    }

    /// 紐づけ先（最初のもの）の企画のハーネス。作業用で、サービスの PC で動くものだけ（ハーネスの
    /// フォルダはサービスの PC にある）。
    pub(super) fn work_harness(
        &self,
        role: SessionRole,
        remote: bool,
        targets: &[BindingTarget],
    ) -> Result<Option<HarnessUse>, ApiError> {
        if role != SessionRole::Work {
            return Ok(None);
        }
        let Some(target) = targets.first() else {
            return Ok(None);
        };
        let project = {
            let state = lock(&self.inner).store.state()?;
            project_of(target, &state.tracks).cloned()
        };
        let Some(project) = project else {
            return Ok(None);
        };
        let harness = self.project_harness(&project)?;
        if remote && let Some(harness) = harness {
            eprintln!(
                "deck-service: 別の端末で動く作業セッションには、企画 {} のハーネス {} を重ねない",
                project.0,
                harness.used.short()
            );
            return Ok(None);
        }
        Ok(harness)
    }
}

/// 自動の開始で企画のハーネスを読めなかったときに、Deck が出す判断待ちの ID の頭（#296）。ID は
/// `harness-unreadable:<企画>:<別リポジトリ>:<ハーネス>:<理由の印>:<開いた時刻>`（URL の道のりに
/// そのまま置けるよう、`/` を使わない）。
pub(crate) const HARNESS_UNREADABLE_PREFIX: &str = "harness-unreadable:";

/// 推す選択肢：企画のハーネスを組み込みに戻す。
const REVERT_OPTION: &str = "組み込みのハーネスに戻す";
/// もう1つの選択肢：直すまで待つ（読めるようになったら自動で始まる）。
const WAIT_OPTION: &str = "直すまで待つ";
/// 戻し方（組み込みに戻したあと、また選び直せる）。
const REVERT_HOW: &str = "画面の「モデルと推論」の「企画のハーネス」で、同じハーネスをもう一度選ぶ";

/// 企画のハーネスが読めない判断待ちか。
pub(crate) fn is_harness_unreadable_ask(id: &AttentionId) -> bool {
    id.0.starts_with(HARNESS_UNREADABLE_PREFIX)
}

/// 企画と選んだハーネスで決まる ID の頭（理由の印の前まで、`:` で終わる）。
fn ask_head(project: &ProjectId, pick: &HarnessRef) -> String {
    format!(
        "{HARNESS_UNREADABLE_PREFIX}{}:{}:{}:",
        project.0, pick.repo, pick.name
    )
}

/// 企画・選んだハーネス・読めない理由で決まる ID の頭（開いた時刻の前まで、`:` で終わる）。同じものが
/// 開いていれば重ねない。
fn ask_key(project: &ProjectId, pick: &HarnessRef, reason: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(reason.as_bytes());
    let mark: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("{}{mark}:", ask_head(project, pick))
}

/// 読めないハーネスの判断待ち。選択肢は「組み込みに戻す」（推す）と「直すまで待つ」。期限はなく、
/// ハーネスが読めるようになるか、企画のハーネスを選び直すと、Deck が閉じる。
fn unreadable_item(
    project: &ProjectId,
    unreadable: &Unreadable,
    now: Timestamp,
    replaces: Option<AttentionId>,
) -> AttentionItem {
    let pick = &unreadable.pick;
    AttentionItem {
        id: AttentionId(format!(
            "{}{:x}",
            ask_key(project, pick, &unreadable.reason),
            now.unix_secs()
        )),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "企画 {} が選んだハーネス {}/{} を読めないので、この企画の作業を自動で始めずに止めています\
             （{}）。組み込みのハーネスに戻すと、止めている作業は次の見回りで組み込みのハーネスで\
             始まります。待つなら、ハーネスが読めるようになったときに自動で始まります。",
            project.0, pick.repo, pick.name, unreadable.reason
        ),
        options: vec![REVERT_OPTION.into(), WAIT_OPTION.into()],
        multi_select: false,
        recommended: Some(0),
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: Some(format!(
            "ハーネス {}/{} を読めない理由: {}",
            pick.repo, pick.name, unreadable.reason
        )),
        replaces,
        resolution: None,
        risk: Some(RiskTier::ReversibleWrite),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: Some(REVERT_HOW.into()),
            until: None,
        }),
        display: None,
        suggestion: None,
    }
}

/// 企画に、自動で始めるのを待っている Track があるか。採用していない Track は始まらないので数えない。採用の
/// 判定は、始めるとき（`track_order.rs` の `pending_starts`）と同じ（#845）。
fn waiting_tracks(state: &StoredState, waits: &StartWaits, project: &ProjectId) -> bool {
    state.tracks.iter().any(|track| {
        &track.project == project
            && track.archived_at.is_none()
            && track_order::pending_auto(track)
            && (track_order::adopted(track, state) || waits.approved(track).is_some())
    })
}

/// 「待つ」と答えて閉じた判断待ちか（Deck が失効させたもの・組み込みに戻すと答えたものは除く）。
fn waited(item: &AttentionItem) -> bool {
    item.status != AttentionStatus::Open
        && item.resolution.is_none()
        && !matches!(&item.answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

impl Service {
    /// 同じ企画・ハーネス・理由の判断待ちに「待つ」と答えてから、まだ一度もハーネスを読めていないか。
    /// 答えた時刻は覚えておき、再起動のあとで覚えがなければ、閉じた判断待ちから探す（見つけたら覚える）。
    fn still_waiting(
        &self,
        inner: &super::Inner,
        head: &str,
        key: &str,
    ) -> Result<bool, StoreError> {
        let known = lock(&self.harness_waited).get(key).copied();
        let waited_at = match known {
            Some(at) => Some(at),
            None => {
                let found = inner
                    .store
                    .closed_attention(MAX_PAGE)?
                    .into_iter()
                    .filter(|item| item.id.0.starts_with(key))
                    .max_by_key(|item| item.resolved_at)
                    .filter(waited)
                    .and_then(|item| item.resolved_at);
                if let Some(at) = found {
                    lock(&self.harness_waited).insert(key.to_string(), at);
                }
                found
            }
        };
        let Some(waited_at) = waited_at else {
            return Ok(false);
        };
        let readable = lock(&self.harness_readable).get(head).copied();
        Ok(readable.is_none_or(|at| at < waited_at))
    }

    /// 自動の開始でハーネスを読めなかったので、判断待ちを1つ出す（定期の処理から、`runtime` のロックを
    /// 持ったまま呼ぶ）。同じ企画・ハーネス・理由で開いているものがあれば重ねない。理由が変わったら、前の
    /// ものを失効させて出し直す。同じ理由で「待つ」と答えたあと、まだ一度も読めていなければ出さない。
    pub(super) fn ask_harness_unreadable(
        &self,
        project: &ProjectId,
        unreadable: &Unreadable,
    ) -> Result<(), StoreError> {
        let head = ask_head(project, &unreadable.pick);
        let key = ask_key(project, &unreadable.pick, &unreadable.reason);
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        // bot 一時停止（#773）：聞くのは自動の開始だけ。停止も `inner` の内側でフェンスを閉じるので、停止が
        // 先なら1件も開かない。再開したあとの回に聞く。
        if !self.bot_running() {
            return Ok(());
        }
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|item| item.id.0.starts_with(&head))
            .map(|item| item.id)
            .collect();
        if open.iter().any(|id| id.0.starts_with(&key)) {
            return Ok(());
        }
        if open.is_empty() && self.still_waiting(&inner, &head, &key)? {
            return Ok(());
        }
        let mut events: Vec<DeckEvent> = open
            .iter()
            .map(|id| attention_timeout::superseded(id, now))
            .collect();
        let item = unreadable_item(project, unreadable, now, open.last().cloned());
        let id = item.id.clone();
        events.push(DeckEvent::AttentionOpened(item));
        self.record_all(&mut inner, now, events)?;
        eprintln!(
            "deck-service: 企画 {} のハーネス {}/{} を読めないので、作業を始めずに聞いた（{}）",
            project.0, unreadable.pick.repo, unreadable.pick.name, id.0
        );
        Ok(())
    }

    /// 開いている「ハーネスを読めない」判断待ちのうち、もう当てはまらないもの（ハーネスが読めるように
    /// なった、企画のハーネスを選び直した・組み込みに戻した）を失効させて閉じる（定期の処理から、
    /// `runtime` のロックを持ったまま呼ぶ）。
    pub(super) fn settle_harness_asks(&self, state: &StoredState) -> Result<(), StoreError> {
        let asks: Vec<&AttentionId> = state
            .open_attention
            .iter()
            .filter(|item| is_harness_unreadable_ask(&item.id))
            .map(|item| &item.id)
            .collect();
        if asks.is_empty() {
            return Ok(());
        }
        let selected = lock(&self.inner).store.project_harnesses()?;
        let waiting =
            |project: &ProjectId| waiting_tracks(state, &lock(&self.start_waits), project);
        for id in asks {
            let current = selected
                .iter()
                .find(|s| id.0.starts_with(&ask_head(&s.project, &s.harness)));
            let settled = match current {
                // 選び直した（組み込みに戻したものを含む）。
                None => true,
                // その企画で自動で始めるのを待っている Track がもうない（しまった・自動の開始を外した・
                // 採用を取り消した）。
                Some(selected) if !waiting(&selected.project) => true,
                Some(selected) => self.read_project_harness(&selected.project)?.is_ok(),
            };
            if !settled {
                continue;
            }
            let now = self.clock.now();
            let mut inner = lock(&self.inner);
            if inner.store.attention(id)?.status != AttentionStatus::Open {
                continue;
            }
            self.record(&mut inner, now, attention_timeout::superseded(id, now))?;
        }
        Ok(())
    }

    /// 「ハーネスを読めない」判断待ちへの答え。「組み込みに戻す」なら、企画のハーネスがまだ聞いたときの
    /// ものなら組み込みに戻す（止めていた作業は次の見回りで始まる）。「待つ」・取り下げは閉じるだけ。
    /// `runtime` のロックを持ったまま呼ぶ（[`Self::set_project_harness`] と同じ保存をする）。
    pub(super) fn deliver_harness_answer(&self, item: &AttentionItem) {
        let now = self.clock.now();
        if waited(item) {
            // ID の最後（開いた時刻）を除いたものが、企画・ハーネス・理由の鍵。
            if let Some((key, _)) = item.id.0.rsplit_once(':') {
                lock(&self.harness_waited)
                    .insert(format!("{key}:"), item.resolved_at.unwrap_or(now));
            }
            return;
        }
        let mut inner = lock(&self.inner);
        let selected = match inner.store.project_harnesses() {
            Ok(selected) => selected,
            Err(error) => {
                eprintln!(
                    "deck-service: 企画のハーネスを読めないので、組み込みに戻せない: {error}"
                );
                return;
            }
        };
        let Some(current) = selected
            .into_iter()
            .find(|s| item.id.0.starts_with(&ask_head(&s.project, &s.harness)))
        else {
            // もう選び直している。
            return;
        };
        match inner.store.set_project_harness(&current.project, None, now) {
            Ok(()) => eprintln!(
                "deck-service: 企画 {} のハーネスを、判断待ちの答えで組み込みに戻した（{}/{}）",
                current.project.0, current.harness.repo, current.harness.name
            ),
            Err(error) => eprintln!(
                "deck-service: 企画 {} のハーネスを組み込みに戻せない: {error}",
                current.project.0
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::narrower_permission_mode as narrower;
    use super::{HarnessUse, apply_harness};
    use std::path::PathBuf;

    /// AI の構成ですでに渡すプラグインのフォルダは、ハーネスに書いてあっても重ねて渡さない。
    #[test]
    fn a_harness_does_not_pass_a_plugin_dir_twice() {
        let shared = PathBuf::from("/deck/agent-config/s/abc/plugins/dev");
        let extra = PathBuf::from("/deck/agent-config/s/abc/plugins/hackathon");
        let mut spec = super::super::launch_spec(
            deck_api::SessionRole::Work,
            PathBuf::from("/w"),
            deck_agent::StartFrom::New,
            None,
        );
        spec.plugin_dirs = vec![shared.clone()];
        let harness = HarnessUse {
            used: crate::UsedAgentConfig {
                name: "s".into(),
                commit: "abc".into(),
            },
            harness: crate::LoadedHarness {
                work_plugins: vec![shared.clone(), extra.clone(), extra.clone()],
                ..Default::default()
            },
        };
        apply_harness(&mut spec, &harness);
        assert_eq!(spec.plugin_dirs, [shared, extra]);
    }

    #[test]
    fn a_harness_only_narrows_the_configured_permission_mode() {
        let some = |mode: &str| Some(mode.to_string());
        assert_eq!(
            narrower(some("auto"), Some("acceptEdits")),
            some("acceptEdits")
        );
        assert_eq!(narrower(some("auto"), Some("default")), some("default"));
        assert_eq!(
            narrower(some("bypassPermissions"), Some("auto")),
            some("auto")
        );
        assert_eq!(narrower(some("default"), Some("auto")), some("default"));
        assert_eq!(
            narrower(some("acceptEdits"), Some("auto")),
            some("acceptEdits")
        );
        assert_eq!(narrower(some("auto"), Some("auto")), some("auto"));
        assert_eq!(narrower(some("auto"), None), some("auto"));
        assert_eq!(narrower(None, Some("default")), None);
    }
}
