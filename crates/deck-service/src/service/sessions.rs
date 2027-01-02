//! セッションの読み取りと操作：会話、起動、fork、送信、中断、終了、紐づけ。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use deck_agent::{AgentError, AgentRuntime, LaunchSpec, RemoteHost, StartFrom, StartedBy};
use deck_api::*;

use super::bot_control::gate::BotTarget;
use super::bot_send::queued;
use super::claude_account::{UsageSeat, limit_refusal_until};
use super::devices::is_busy_refusal;
use super::dot_workers::{WORKER_NOTICE, tracks_of};
use super::executor_guard::{guard_refusal, is_guard_refusal};
use super::quoted::quoted;
use super::start_queue::WaitedSeats;
use super::{
    Chosen, MAX_PAGE, Service, agent_error, api_error, check_target, conflict, internal, invalid,
    is_ended, launch_spec, lock, not_found, page_limit, project_of, upstream,
};
use crate::devices::placement::AskedBy;
use crate::{DeviceSettings, GuardedDirs, WorkHint, WorkdirFailure, check_model, view};
use deck_sources::TranscriptBlock;
use std::cell::RefCell;
use std::path::PathBuf;

/// `owners` がすべて同じ設定のアカウントなら、そのフォルダを `GH_CONFIG_DIR` で渡す環境変数。
/// そうでなければ渡さない（サービスの環境の `gh` のまま）。アカウントが分かれて渡さないときは、設定した
/// アカウントがあるのにサービスの環境の `gh` で動く owner をログに出す。名義を決めた owner があれば、
/// 名義の関門（`gh_gate.rs`、#306）も足す。
pub(crate) fn gh_env_for<'a>(
    gh: &super::gh_gate::SessionGh,
    owners: impl IntoIterator<Item = &'a str>,
) -> Vec<(String, String)> {
    let accounts = gh.accounts();
    let owners: Vec<&str> = owners.into_iter().collect();
    // 設定を読むときに UTF-8 のパスに限っている。
    let mut env: Vec<(String, String)> = accounts
        .common_dir(owners.iter().copied())
        .and_then(|dir| dir.to_str())
        .map(|dir| vec![(deck_sources::GH_CONFIG_DIR.to_string(), dir.to_string())])
        .unwrap_or_default();
    if env.is_empty() {
        let used = accounts.used(owners.iter().copied());
        let left: Vec<String> = used
            .iter()
            .filter(|(dir, _)| dir.is_some())
            .flat_map(|(_, owners)| owners.iter().cloned())
            .collect();
        // どの owner もアカウントを決めていなければ、今までどおりなので出さない。
        if !left.is_empty() {
            let default: Vec<String> = used
                .iter()
                .filter(|(dir, _)| dir.is_none())
                .flat_map(|(_, owners)| owners.iter().cloned())
                .collect();
            eprintln!(
                "deck-service: セッションの紐づけ先の owner の gh のアカウントが分かれるので、GH_CONFIG_DIR を\
                 渡さず、サービスの環境の gh で動かす（アカウントを決めた owner: {}、決めていない owner: {}）",
                left.join(", "),
                if default.is_empty() {
                    "なし".to_string()
                } else {
                    default.join(", ")
                },
            );
        }
    }
    env.extend(gh.gate_env(owners));
    env
}

/// 会話の記録から添付の本体を同時に読む数。記録は数百 MB になり、本体は1つで十数 MB の base64 に
/// なるので、画面が一度に多く求めても読む量とメモリを抑える。
pub(crate) const CONCURRENT_BLOCK_READS: usize = 3;

/// その種類のまま返す添付。ブラウザが画像として出せるものに限る（SVG は返さない）。それ以外は
/// `application/octet-stream` で返す。
const SHOWN_AS_IS: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 会話に出した添付の本体（[`Service::block_reply`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockAttachment {
    /// 応答の `Content-Type`。
    pub(crate) content_type: &'static str,
    pub(crate) bytes: Vec<u8>,
}

/// `GET /v2/sessions/{session}/blocks/{block}` の答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlockReply {
    /// 添付の本体（JSON にせず、そのまま返す）。
    Attachment(BlockAttachment),
    /// 省いた本文。
    Body(BlockBody),
}

/// 記録から読んだ base64 の本体を、元のバイト列にする。読めなければ 404。
fn decode_attachment(
    encoded: deck_sources::EncodedAttachment,
    block: &BlockId,
) -> Result<BlockAttachment, ApiError> {
    let bytes = BASE64
        .decode(encoded.data.trim())
        .map_err(|_| not_found(format_args!("添付 {block}")))?;
    Ok(BlockAttachment {
        content_type: block_content_type(&encoded.media_type),
        bytes,
    })
}

/// 発言が `block` の ID の区切りを持つか。
fn has_block(message: &ConversationMessage, block: &BlockId) -> bool {
    message.blocks.iter().any(|shown| {
        let id = match shown {
            ContentBlock::ToolUse(tool) => Some(&tool.block_id),
            ContentBlock::ToolResult(result) => Some(&result.block_id),
            ContentBlock::Attachment(attachment) => Some(&attachment.block_id),
            ContentBlock::Omitted(omitted) => omitted.block_id.as_ref(),
            ContentBlock::Text(_) => None,
        };
        id == Some(block)
    })
}

/// 記録に書かれた種類から、応答の `Content-Type` を決める。
fn block_content_type(media_type: &str) -> &'static str {
    let media_type = media_type.trim().to_ascii_lowercase();
    SHOWN_AS_IS
        .into_iter()
        .find(|shown| *shown == media_type)
        .unwrap_or("application/octet-stream")
}

/// 会話を保存ではなく、Claude Code の会話の記録から読むセッションか。Deck が持たないものは、
/// 保存に発言がない。
fn from_transcript(session: &AgentSession) -> bool {
    session.provider == Provider::ClaudeCode && matches!(session.ownership, Ownership::External(_))
}

/// 端末に作業フォルダを用意できない断りの文の頭。
pub(super) const DEVICE_FOLDER: &str = "端末に作業フォルダを用意できない";

/// 作業を始められない断り。`failure` は、待っても直らないと分かる失敗の種類。
#[derive(Debug)]
pub(super) struct StartRefusal {
    pub error: ApiError,
    pub failure: Option<WorkdirFailure>,
}

impl From<ApiError> for StartRefusal {
    fn from(error: ApiError) -> Self {
        Self {
            error,
            failure: None,
        }
    }
}

impl From<deck_store::StoreError> for StartRefusal {
    fn from(error: deck_store::StoreError) -> Self {
        ApiError::from(error).into()
    }
}

impl From<StartRefusal> for ApiError {
    fn from(refusal: StartRefusal) -> Self {
        refusal.error
    }
}

/// 新しく起こすセッションの指定。
#[derive(Clone, Copy)]
pub(super) struct StartOptions<'a> {
    /// だれが始めるか（bot が選んだホストを含む）。重さの決まり（#807）と、停止で止める起動元（#773）の
    /// 両方を、ここから決める。
    pub asked: AskedBy<'a>,
    /// 起こす bot（dot）。あれば、最初に動く前に起動元として保存する（#773）。
    pub bot_origin: Option<&'a CoordinatorId>,
    /// Deck の画面を開いている人が始めるか。bot の停止中も始める（#1455）。
    pub person: bool,
    /// 先に並んで、利用枠の戻りを待っている作業。同じ枠を使うなら、追い越さずに断る（#1823）。
    pub ahead: &'a [UsageSeat],
    /// 枠切れで止まった会話の続きか。前の会話の中身がもう指示に入っているので、前の失敗のわけは添えない（#1031）。
    pub continues: bool,
}

/// 発言を渡した結果。再送の鍵と一緒に残す。前の版は `unconfirmed` を読まず、渡したものとして返す。
#[derive(serde::Serialize, serde::Deserialize)]
struct Handed {
    #[serde(flatten)]
    outcome: SendOutcome,
    /// 書いたが、届いたか分からない。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unconfirmed: bool,
}

impl Handed {
    fn unconfirmed() -> Self {
        Self {
            outcome: SendOutcome {
                turn_id: None,
                queued: false,
                duplicate: false,
            },
            unconfirmed: true,
        }
    }
}

impl From<SendOutcome> for Handed {
    fn from(outcome: SendOutcome) -> Self {
        Self {
            outcome,
            unconfirmed: false,
        }
    }
}

impl Service {
    pub fn session(&self, id: &SessionId) -> Result<SessionResponse, ApiError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        self.refresh_locked(&mut inner, now)?;
        let mut session = self.find_session(&inner, id)?;
        self.show_paused(&mut session);
        Ok(SessionResponse {
            generated_at: now,
            session,
            agent_configs: self.agent_configs_of(&inner, id)?,
            launches: self.launches_of(&inner, id),
        })
    }

    /// 入力欄の「/」で出す技能の一覧（#2431）。出すのは Claude Code の作業の会話だけ。CLI から取れた
    /// 一覧は実行役がメモリにだけ持つので、終わった会話と起こし直していない会話は「まだない」になる。
    pub fn session_skills(&self, id: &SessionId) -> Result<SessionSkillList, ApiError> {
        let session = self.session(id)?.session;
        let offered =
            session.provider == Provider::ClaudeCode && session.role == Some(SessionRole::Work);
        let (state, skills) = match offered {
            false => (SkillListState::NotOffered, Vec::new()),
            true => match lock(&self.runtime).skills(id) {
                Some(skills) => (SkillListState::Ready, skills),
                None => (SkillListState::NotYet, Vec::new()),
            },
        };
        Ok(SessionSkillList {
            session: session.id,
            state,
            skills,
        })
    }

    pub fn messages(
        &self,
        session: &SessionId,
        mut query: MessagePageQuery,
    ) -> Result<MessagePage, ApiError> {
        query.limit = page_limit(query.limit)?;
        let recorded = from_transcript(&self.find_session(&lock(&self.inner), session)?);
        // ファイルを読む間は、ロックを持たない。
        let transcript = match recorded {
            true => self.transcripts.page(session, &query).map_err(upstream)?,
            false => None,
        };
        // 記録がないセッション（起動した直後など）は、保存の発言を返す。
        let mut page = match transcript {
            Some(page) => page,
            None => lock(&self.inner).store.messages(session, &query)?,
        };
        for message in &mut page.messages {
            self.restore_attachments(message);
            view::message(message, query.detail);
        }
        Ok(page)
    }

    /// 区切りを読む枠（[`CONCURRENT_BLOCK_READS`]）。HTTP の層が、読み始める前に空くまで待って取る。
    pub(crate) fn block_read_slots(&self) -> std::sync::Arc<tokio::sync::Semaphore> {
        self.block_reads.clone()
    }

    /// 区切り1つ。添付（[`ContentBlock::Attachment`]）なら本体を、それ以外は省いた本文を返す。
    ///
    /// Deck は添付の本体を保存しない（出来事にも保存にも種類と大きさだけを持つ）。本体は Claude Code が
    /// 書いた会話の記録（JSONL）に base64 で残っているので、そこから読む。観測しているだけのセッションは
    /// 記録の行の位置から、Deck が持つセッションは deck-agent が付けた ID（ツールの呼び出しか発言の
    /// UUID と番号）で記録を探す。ID はファイルの場所に使わない。
    ///
    /// 記録の1行が [`deck_sources::MAX_TRANSCRIPT_LINE`]（16 MiB）を超えると、その行は読み飛ばすので、
    /// それより大きな添付（元の大きさで約 12 MiB を超える画像）は返せず 404 になる。
    pub(crate) fn block_reply(
        &self,
        session: &SessionId,
        block: &BlockId,
    ) -> Result<BlockReply, ApiError> {
        let found = self.find_session(&lock(&self.inner), session)?;
        // 記録から読んだ区切りの ID は「発言の seq-区切りの番号」なので、その1行だけを1度読む。
        // ファイルを読む間は、ロックを持たない。
        if from_transcript(&found) {
            match self.transcripts.block(session, block).map_err(upstream)? {
                Some(TranscriptBlock::Attachment(encoded)) => {
                    return Ok(BlockReply::Attachment(decode_attachment(encoded, block)?));
                }
                Some(TranscriptBlock::Message(message)) => {
                    if let Some(body) = view::block_body(&message, block) {
                        return Ok(BlockReply::Body(body));
                    }
                }
                None => {}
            }
        }
        let Some(message) = self.stored_message_with(session, block)? else {
            return Err(not_found(format_args!("本文 {block}")));
        };
        if let Some(body) = view::block_body(&message, block) {
            return Ok(BlockReply::Body(body));
        }
        let attachment = message
            .blocks
            .iter()
            .any(|shown| matches!(shown, ContentBlock::Attachment(a) if a.block_id == *block));
        if attachment && found.provider == Provider::ClaudeCode && !from_transcript(&found) {
            if let Some(encoded) = self
                .transcripts
                .keyed_attachment(session, block)
                .map_err(upstream)?
            {
                return Ok(BlockReply::Attachment(decode_attachment(encoded, block)?));
            }
            return Err(not_found(format_args!("添付 {block}")));
        }
        Err(not_found(format_args!("本文 {block}")))
    }

    /// 保存の発言のうち、`block` の区切りを持つもの。新しい発言からさかのぼって探す。
    fn stored_message_with(
        &self,
        session: &SessionId,
        block: &BlockId,
    ) -> Result<Option<ConversationMessage>, ApiError> {
        let inner = lock(&self.inner);
        let mut before = None;
        loop {
            let query = MessagePageQuery {
                before,
                after: None,
                limit: MAX_PAGE,
                detail: Detail::Full,
            };
            let mut page = inner.store.messages(session, &query)?;
            before = page.messages.first().map(|message| message.seq);
            if let Some(at) = page
                .messages
                .iter()
                .rposition(|message| has_block(message, block))
            {
                return Ok(Some(page.messages.swap_remove(at)));
            }
            if !page.has_more || before.is_none() {
                return Ok(None);
            }
        }
    }

    /// Deck が持つセッションであることを確かめる。
    pub(super) fn owned_session(&self, id: &SessionId) -> Result<AgentSession, ApiError> {
        let session = self.find_session(&lock(&self.inner), id)?;
        if !session.ownership.accepts_send() {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "観測しているだけのセッションは操作できない。続けるときは fork する",
            ));
        }
        Ok(session)
    }

    /// サービスの PC で起こすセッションに渡す環境変数。紐づけ先の GitHub の owner（Issue の作業は
    /// その repo の owner、企画と Track は企画のリポジトリと GitHub Projects の owner）がすべて同じ
    /// `gh` のアカウントなら、`GH_CONFIG_DIR` にそのフォルダを入れる（セッションの中の `gh` が、
    /// その owner のリポジトリを読み書きできるように）。アカウントが分かれるか、決めていない owner が1つでもあれば渡さず、
    /// サービスの環境の `gh` のまま（どれか1つのアカウントに寄せると、残りの owner を読めないため）。
    pub(crate) fn gh_env(&self, targets: &[BindingTarget]) -> Vec<(String, String)> {
        if targets.is_empty() || self.gh_accounts.is_empty() {
            return Vec::new();
        }
        let works: Option<Vec<&str>> = targets
            .iter()
            .map(|target| match target {
                BindingTarget::Work(work) => Some(work.repo.owner.as_str()),
                _ => None,
            })
            .collect();
        if let Some(owners) = works {
            return gh_env_for(&self.gh_accounts, owners);
        }
        let Ok(state) = lock(&self.inner).store.state() else {
            return Vec::new();
        };
        let mut owners = Vec::new();
        let mut unknown = false;
        for target in targets {
            if let BindingTarget::Work(work) = target {
                owners.push(work.repo.owner.as_str());
                continue;
            }
            let project = project_of(target, &state.tracks);
            // しまった Track の会話も続けられるので、名義は決める（アカウントは今までどおり渡さない）。
            let archived = match (project, target) {
                (None, BindingTarget::Track(id)) => self.project_of_archived(id),
                _ => None,
            };
            unknown |= archived.is_some();
            let project = project.or(archived.as_ref());
            let repos = project
                .and_then(|id| state.projects.iter().find(|p| &p.id == id))
                .map(|project| project.repos.as_slice())
                .unwrap_or_default();
            unknown |= repos.is_empty();
            owners.extend(repos.iter().map(|r| r.owner.as_str()));
            // 企画の取得（`project_owners`）と同じく、GitHub Projects の owner も数える。
            // Issue の作業は数えない（Project の Status はサービスが同期するため、作業のセッションは
            // その repo だけを読み書きする）。
            if let Some(board) = project.and_then(|id| self.boards.get(id)) {
                owners.push(board.owner());
            }
        }
        // リポジトリの分からない企画があれば、どのアカウントか決められない。名義は分かった owner で決める。
        if unknown {
            return self.gh_accounts.gate_env(owners);
        }
        gh_env_for(&self.gh_accounts, owners)
    }

    /// しまった Track の企画（今の一覧にはないので、版の記録から引く）。
    fn project_of_archived(&self, id: &TrackId) -> Option<ProjectId> {
        let now = self.clock.now();
        let columns = lock(&self.inner).store.track_columns(now, now).ok()?;
        columns
            .into_iter()
            .rev()
            .find(|column| &column.track == id)
            .map(|column| column.project)
    }

    /// 保存しているセッションの紐づけ先に合わせた環境変数（[`Service::gh_env`]）。`--resume` で
    /// 起こし直すときに使う。
    pub(super) fn gh_env_of_session(&self, id: &SessionId) -> Vec<(String, String)> {
        if self.gh_accounts.is_empty() {
            return Vec::new();
        }
        let Ok(state) = lock(&self.inner).store.state() else {
            return Vec::new();
        };
        let targets: Vec<BindingTarget> = state
            .bindings
            .into_iter()
            .filter(|b| &b.session == id)
            .map(|b| b.target)
            .collect();
        self.gh_env(&targets)
    }

    /// 作業セッションに渡す AI の構成（設定の `agent_repos` と `agent_config_dir`）。起動のときに1度だけ
    /// 渡す。渡さなければ、作業セッションにプラグインを渡さない。
    pub fn enable_agent_plugins(&self, plugins: crate::AgentPlugins) -> Result<(), String> {
        if plugins.is_empty() {
            return Ok(());
        }
        self.agent_plugins
            .set(plugins)
            .map_err(|_| "AI の構成はもう決めてある".to_string())
    }

    /// 紐づけ先の企画（最初の紐づけ先のもの。企画の設定と同じ）のプラグインを、今の `current` で解く。
    pub(super) fn agent_plugins_for(&self, targets: &[BindingTarget]) -> crate::ResolvedPlugins {
        let Some(plugins) = self.agent_plugins.get() else {
            return Default::default();
        };
        let Some(target) = targets.first() else {
            return Default::default();
        };
        let project = match target {
            BindingTarget::Project(id) => Some(id.clone()),
            BindingTarget::Work(work) => Some(work.project.clone()),
            BindingTarget::Track(_) => lock(&self.inner)
                .store
                .state()
                .ok()
                .and_then(|state| project_of(target, &state.tracks).cloned()),
        };
        project
            .map(|project| plugins.resolve(&project.0))
            .unwrap_or_default()
    }

    /// 保存しているセッションの紐づけ先の企画のプラグイン（[`Service::agent_plugins_for`]）。
    /// `--resume` で起こし直すときに使う。
    pub(super) fn agent_plugins_of_session(&self, id: &SessionId) -> crate::ResolvedPlugins {
        if self.agent_plugins.get().is_none() {
            return Default::default();
        }
        self.agent_plugins_for(&self.targets_of_session(id))
    }

    /// 保存しているセッションの紐づけ先。読めなければ空。
    pub(super) fn targets_of_session(&self, id: &SessionId) -> Vec<BindingTarget> {
        let Ok(state) = lock(&self.inner).store.state() else {
            return Vec::new();
        };
        state
            .bindings
            .into_iter()
            .filter(|b| &b.session == id)
            .map(|b| b.target)
            .collect()
    }

    /// 作業セッションに渡すプラグインを `spec` に入れ、使った commit を返す。作業用で、サービスの PC で
    /// 動くものだけ（会話用と統括 dot は skill を読まず、別の端末にはこのフォルダがない）。
    pub(super) fn add_agent_plugins(
        &self,
        spec: &mut LaunchSpec,
        resolve: impl FnOnce() -> crate::ResolvedPlugins,
    ) -> Vec<crate::UsedAgentConfig> {
        if spec.role != SessionRole::Work || spec.remote.is_some() || !spec.plugin_dirs.is_empty() {
            return Vec::new();
        }
        let resolved = resolve();
        spec.plugin_dirs = resolved.dirs;
        if let Some(guide) = resolved.guide {
            spec.system_prompt_texts.push(guide);
        }
        resolved.used
    }

    /// 起動したセッションが使った AI の構成を、セッションの記録（`SessionResponse::agent_configs`）に
    /// 足し、ログにも残す（名前と commit の短い ID だけ）。記録に失敗しても、起動したセッションは止めない。
    pub(super) fn note_agent_config(&self, id: &SessionId, used: &[crate::UsedAgentConfig]) {
        if used.is_empty() {
            return;
        }
        let names: Vec<String> = used.iter().map(crate::UsedAgentConfig::short).collect();
        eprintln!(
            "deck-service: セッション {} は AI の構成 {} で起動した",
            id.0,
            names.join(", ")
        );
        let at = self.clock.now();
        let uses: Vec<AgentConfigUse> = used
            .iter()
            .map(|used| AgentConfigUse {
                name: used.name.clone(),
                commit: used.commit.clone(),
                at,
            })
            .collect();
        if let Err(error) = lock(&self.inner).store.add_agent_config_uses(id, &uses) {
            eprintln!(
                "deck-service: セッション {} の AI の構成を記録できない: {error}",
                id.0
            );
        }
    }

    /// 起動の記録（実行役と主な設定、#225）を、そのセッションのいちばん新しい記録と違うときだけ足す。
    pub(super) fn note_launch(&self, id: &SessionId, stamp: LaunchStamp) {
        append_launch(&mut lock(&self.inner), id, stamp);
    }

    /// セッションの起動の記録（起動の古い順）。出所の記録なので、読めなくてもセッションの応答は返す
    /// （起動したばかりのプロセスを止めない）。
    fn launches_of(&self, inner: &super::Inner, id: &SessionId) -> Vec<LaunchStamp> {
        inner.store.launch_stamps(id).unwrap_or_else(|error| {
            eprintln!(
                "deck-service: セッション {} の起動の記録を読めない: {error}",
                id.0
            );
            Vec::new()
        })
    }

    /// セッションの起動に使った AI の構成（起動の古い順）。
    fn agent_configs_of(
        &self,
        inner: &super::Inner,
        id: &SessionId,
    ) -> Result<Vec<AgentConfigUse>, ApiError> {
        Ok(inner.store.agent_config_uses(id)?)
    }

    /// 子プロセスを起動し、紐づけて、そのセッションを返す。`settings` は起動したセッションの設定として残す。
    pub(super) fn launch(
        &self,
        runtime: &mut dyn AgentRuntime,
        mut spec: LaunchSpec,
        targets: Vec<BindingTarget>,
        settings: Chosen,
        harness: Option<super::harness::HarnessUse>,
        // モデルを決めた層と、予算の決まりで下げたなら下げる前のモデル（#721）。
        (model_source, lowered_from): (ModelSource, Option<String>),
    ) -> Result<SessionResponse, ApiError> {
        // ドレインの間は新しいプロセスを起こさない（スレッドの会話は止めない。`service/drain.rs`）。
        if spec.role != SessionRole::Chat {
            self.refuse_while_draining()?;
        }
        // bot 一時停止（#773）：bot の起動は、フェンスが開いていて、対象が保護中でない間だけ。起動と最初の発言を
        // 渡し終えるまで取っているので、停止のフェンス切替は待ち、起動は「登録済みで排出対象」か「開始されない」かの
        // どちらかになる。枠の順番待ちに入ったときは、起こす側が対象を確かめ直す（`bot_repos`）。
        let bot_gate = if spec.started_by == StartedBy::Bot {
            let repos = self.repos_of_targets(&targets)?;
            let guard = self.bot_launch_guard()?;
            if !self.bot.gate.allows(&BotTarget::of(&repos)) {
                return Err(super::bot_control::held());
            }
            spec.bot_repos = repos;
            Some(guard)
        } else {
            None
        };
        // 起動元の行のない bot の会話は、起動し直すと利用者の会話と見分けられない。起こす前に残す（#1455）。
        if spec.started_by == StartedBy::Bot && spec.session_id.is_none() {
            let id = deck_agent::new_session_id().map_err(agent_error)?;
            self.note_bot_work(&id)?;
            spec.session_id = Some(id);
        }
        // 別の端末で動かすセッションには渡さない（フォルダはサービスの PC のパス）。
        if spec.remote.is_none() && spec.env.is_empty() {
            spec.env = self.gh_env(&targets);
        }
        add_slot_env(&mut spec);
        // チェックポイントへ戻している worktree では起こさない（fork は元と同じフォルダで動く）。
        if spec.remote.is_none() {
            self.ensure_dir_free(&spec.cwd.to_string_lossy())?;
        }
        // worktree のフックの setup を動かす（#94、`worktree_hooks.rs`）。起動できたあとで見る。
        let setup_dir =
            (spec.remote.is_none() && spec.role == SessionRole::Work).then(|| spec.cwd.clone());
        let mut used = self.add_agent_plugins(&mut spec, || self.agent_plugins_for(&targets));
        self.add_mcp_servers(&mut spec);
        let screen = self.screen_launch(&spec);
        if let Some(harness) = harness {
            super::harness::apply_harness(&mut spec, &harness);
            used.push(harness.used);
        }
        self.apply_work_autonomy(&mut spec, &targets)?;
        let mut stamp = deck_agent::launch_stamp(runtime.executor_name(), &spec, self.clock.now());
        self.note_model_source(&mut stamp, spec.role, Some(model_source));
        stamp.budget_downgraded_from = lowered_from;
        let started = runtime.start(spec).map_err(agent_error)?;
        // `pump_locked` は順番待ちを起こすときに門を取るので、呼ぶ前に放す。
        drop(bot_gate);
        stamp.cli_version = started.cli_version.clone();
        self.note_agent_config(&started.id, &used);
        self.note_launch(&started.id, stamp);
        self.pump_locked(runtime);
        let response = self.bind_started(&started.id, targets, settings);
        if response.is_ok() {
            screen.bind(&started.id);
        }
        if response.is_ok()
            && let Some(dir) = &setup_dir
        {
            self.start_worktree_setup(&started.id, dir);
        }
        // 失敗を返すと同じ鍵の再送でもう1つ起動するので、起動したプロセスは止めてから返す。
        if response.is_err() {
            if let Err(error) = runtime.close(&started.id) {
                eprintln!("deck-service: 起動したセッションを止められない: {error}");
            }
            self.pump_locked(runtime);
        }
        response
    }

    fn bind_started(
        &self,
        id: &SessionId,
        targets: Vec<BindingTarget>,
        settings: Chosen,
    ) -> Result<SessionResponse, ApiError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        for target in targets {
            let binding = WorkBinding {
                target,
                session: id.clone(),
            };
            self.record(&mut inner, now, DeckEvent::BindingAdded(binding))?;
        }
        let settings = AgentSettings {
            target: SettingsTarget::Session(id.clone()),
            model: settings.model,
            effort: settings.effort,
        };
        if !settings.is_empty() {
            self.record(&mut inner, now, DeckEvent::AgentSettingsUpdated(settings))?;
        }
        Ok(SessionResponse {
            generated_at: now,
            session: self.find_session(&inner, id)?,
            agent_configs: self.agent_configs_of(&inner, id)?,
            launches: self.launches_of(&inner, id),
        })
    }

    /// `person` は、Deck の画面を開いている人の要求か（#1455）。
    pub fn start_session(
        &self,
        request: StartSessionRequest,
        person: bool,
    ) -> Result<SessionResponse, ApiError> {
        // Codex は、写しを作る間 `runtime` を放すので、鍵は中で取る。
        if request.provider == Some(Provider::Codex) {
            return self.start_codex(request, person);
        }
        let mut runtime = lock(&self.runtime);
        let print = Self::fingerprint(SessionRoute::StartSession, "", &request);
        let key = request.idempotency_key.clone();
        let (response, _) = self.once(&key, print, || {
            if request.role == SessionRole::Coordinator {
                return Err(invalid("coordinator はサービスが起動する"));
            }
            if let Some(model) = &request.model {
                check_model(model).map_err(invalid)?;
            }
            let own = Chosen {
                model: request.model,
                effort: request.effort,
            };
            let response = self.start_new_on(
                runtime.as_mut(),
                request.role,
                vec![request.target],
                request.prompt,
                own,
                StartOptions {
                    asked: AskedBy::User,
                    bot_origin: None,
                    person,
                    ahead: &[],
                    continues: false,
                },
            )?;
            self.user_started(runtime.as_ref(), &response.session);
            self.settle_lane_waits();
            Ok((response, Vec::new()))
        })?;
        Ok(response)
    }

    /// 起動に渡す権限のモード。作業用だけ設定の `work_permission_mode` を使う（会話用と統括 dot は
    /// deck-agent が決める）。
    pub(super) fn permission_mode_for(&self, role: SessionRole) -> Option<String> {
        match role {
            SessionRole::Work => self.models.work_permission_mode.clone(),
            SessionRole::Chat | SessionRole::Coordinator => None,
        }
    }

    /// 起動に渡すリスクの段階ごとの扱い。作業用だけ設定の `risk_policy` を使う（会話用と統括 dot は
    /// 権限の確認をすべて断るので、既定のまま）。
    pub(super) fn risk_policy_for(&self, role: SessionRole) -> deck_agent::RiskPolicy {
        match role {
            SessionRole::Work => self.models.risk_policy,
            SessionRole::Chat | SessionRole::Coordinator => deck_agent::RiskPolicy::default(),
        }
    }

    /// 紐づけ先で始められるかを見て、作業フォルダを決める紐づけ先（最初のもの）を返す。
    pub(super) fn check_start_targets<'a>(
        &self,
        role: SessionRole,
        targets: &'a [BindingTarget],
    ) -> Result<&'a BindingTarget, StartRefusal> {
        let primary = targets.first().ok_or_else(|| internal("紐づけ先がない"))?;
        {
            let inner = lock(&self.inner);
            for target in targets {
                check_target(&inner, target)?;
            }
            self.check_not_removed(targets, &inner.store.state()?.tracks)?;
        }
        if role == SessionRole::Work {
            self.check_in_use(targets, &lock(&self.inner).store.state()?.tracks)?;
            self.check_clone_ready(primary)?;
        }
        Ok(primary)
    }

    pub(super) fn work_summary(
        &self,
        target: &BindingTarget,
    ) -> Result<Option<WorkSummary>, ApiError> {
        let BindingTarget::Work(work) = target else {
            return Ok(None);
        };
        let works = lock(&self.inner).store.state()?.works;
        Ok(works.into_iter().find(|w| &w.work == work))
    }

    /// サービスの PC に作業フォルダを用意する。
    pub(super) fn folder_here(
        &self,
        role: SessionRole,
        primary: &BindingTarget,
        hint: WorkHint<'_>,
    ) -> Result<PathBuf, StartRefusal> {
        if role == SessionRole::Work {
            self.check_has_clone(primary)?;
        }
        (self.workspaces)(role, primary, hint).map_err(|reason| match is_guard_refusal(&reason) {
            true => guard_refusal(reason.into()).into(),
            false => StartRefusal {
                failure: reason.failure(),
                error: conflict(format!("作業フォルダを用意できない: {reason}")),
            },
        })
    }

    /// bot か Deck が始めようとした作業が、待っても直らないわけで始まらなかったら、ここで1回だけ Track の失敗に
    /// 数える。利用者が画面から始めたものは数えない。
    fn count_refused_start(
        &self,
        role: SessionRole,
        asked: AskedBy<'_>,
        targets: &[BindingTarget],
        refusal: StartRefusal,
    ) -> ApiError {
        if role == SessionRole::Work
            && matches!(asked, AskedBy::Bot(_))
            && let Some(failure) = refusal.failure
        {
            self.count_failed_start(targets, failure);
        }
        refusal.error
    }

    /// 新しいセッションを起動して `targets` に紐づける。作業フォルダと企画の設定は、最初の紐づけ先から
    /// 決める。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn start_new_on(
        &self,
        runtime: &mut dyn AgentRuntime,
        role: SessionRole,
        targets: Vec<BindingTarget>,
        prompt: Option<String>,
        own: Chosen,
        options: StartOptions<'_>,
    ) -> Result<SessionResponse, ApiError> {
        let StartOptions {
            asked,
            bot_origin,
            person,
            ahead,
            continues,
        } = options;
        let by = match asked {
            AskedBy::User => StartedBy::Manual,
            AskedBy::Bot(_) => StartedBy::Bot,
        };
        let primary = self
            .check_start_targets(role, &targets)
            .map_err(|refusal| self.count_refused_start(role, asked, &targets, refusal))?;
        // 企画ごとの上限（#484）。利用者が画面から始めるものは止めない。
        if role == SessionRole::Work && matches!(asked, AskedBy::Bot(_)) {
            self.check_project_cap(&targets)?;
        }
        let summary = self.work_summary(primary)?;
        let guarded = self.guarded_dirs();
        let hint = work_hint(summary.as_ref(), &guarded);
        let state = lock(&self.inner).store.state()?;
        let chosen_for = project_of(primary, &state.tracks);
        let (project, track_model) = {
            let project = chosen_for
                .map(|id| {
                    let target = SettingsTarget::Project(id.clone());
                    Chosen::saved(&state.agent_settings, &target)
                })
                .unwrap_or_default();
            // 作業用のセッションは、紐づけた Track が選んだモデル（#308）。手で始めても、自動で始めても
            // 同じ。作業だけに紐づけて始めたときは、その作業の Issue をつないだ Track のモデルを使う。会話用は
            // Track のモデルを使わない。
            let track_of = |target: &BindingTarget| match target {
                BindingTarget::Track(id) => state.tracks.iter().find(|t| &t.id == id),
                BindingTarget::Work(work) => state.tracks.iter().find(|t| {
                    t.archived_at.is_none()
                        && t.project == work.project
                        && t.links.iter().any(|link| match &link.item {
                            TrackItem::Issue(item) => {
                                item.number() == work.issue
                                    && super::dot_writes::same_repo(item.repo(), &work.repo)
                            }
                            _ => false,
                        })
                }),
                BindingTarget::Project(_) => None,
            };
            let tracks = targets
                .iter()
                .filter(|t| matches!(t, BindingTarget::Track(_)));
            let works = targets
                .iter()
                .filter(|t| matches!(t, BindingTarget::Work(_)));
            let track_model = match role {
                SessionRole::Work => tracks.chain(works).find_map(track_of),
                _ => None,
            }
            .and_then(|track| track.model.clone());
            (project, track_model)
        };
        let fallback = self.role_now(role);
        // 最後に利用枠で断ったときの、アカウントとモデル。
        let seat = RefCell::new(None);
        // 動かすホストとモデルが決まったあとの、アカウント・利用枠・予算の確かめ。
        let settle = |remote: Option<&RemoteHost>, model: String, source: ModelSource| {
            // 企画のアカウント（#646）。使えなければ作業フォルダを用意せずに断る（既定のアカウントには回さない）。
            // 使えない間は予算の判断待ちも出さないよう、予算より先に見る。
            let account = |model: &str| self.work_account(role, &targets, remote, model, by);
            let picked = account(&model)?;
            // 枠が切れている間は、Deck と bot の新しい作業を始めない（#484）。利用者が始めるものは止めない。
            let login = match (role, by) {
                (SessionRole::Work, StartedBy::Bot) => {
                    self.held_login(&targets, picked.as_ref(), remote)?
                }
                _ => None,
            };
            let limited = |model: &str| match &login {
                Some(login) => self.refuse_on_limit(login, model, ahead).inspect_err(|_| {
                    seat.replace(Some((login.clone(), model.to_owned())));
                }),
                None => Ok(()),
            };
            // 予算の決まり（#223）。新しく始める作業セッションだけを下げるか止める。
            // 止めるときは作業フォルダを用意しない。
            let asked_model = model.clone();
            let (model, lowered_from, once) =
                match self.budget_gate(role, &targets, model, source, by, &limited)? {
                    super::budget_policy::Gate::Start {
                        model,
                        lowered_from,
                        once,
                    } => (model, lowered_from, once),
                    super::budget_policy::Gate::Refuse(reason) => return Err(conflict(reason)),
                };
            // 予算でモデルを下げたら、そのモデルの枠（Sonnet だけ、など）で選び直す（#683）。
            let account = if model == asked_model {
                picked
            } else {
                account(&model)?
            };
            Ok((model, lowered_from, once, login, account))
        };
        // ログインの利用枠が切れていたホストと、その断り（いちばん早く戻るもの）。
        let mut spent: Vec<HostId> = Vec::new();
        let mut refused: Option<(Timestamp, ApiError)> = None;
        // そのときに待つことになる枠。同じ枠を待つ作業を、あとの頼みが追い越さないように覚える。
        let mut waited = WaitedSeats::default();
        let wait = |limit: ApiError, waited: &WaitedSeats| {
            self.note_usage_seats(&targets, waited);
            limit
        };
        // 前に選び直したとき、作業フォルダを用意できなかったホスト。選び直すときだけ外す。
        let without_folder = self.devices.without_folder(primary, self.clock.now());
        // ほかの作業のフォルダを用意できなかったばかりの端末も、この回の見回りの間は外す。
        let mut skipped = self.devices.without_folder_this_round();
        skipped.retain(|host| !without_folder.contains(host));
        let (host, data, remote, harness, source, (model, lowered_from, once, login, account)) = loop {
            // 作業用のセッションは、企画で決めた PC（決めていなければ、空きを見て選んだホスト）で動かし、
            // 作業フォルダは企画で決めたデータの PC に置く。
            let (run, data) = match role {
                SessionRole::Work => {
                    let except = match spent.is_empty() {
                        true => Vec::new(),
                        false => [&spent[..], &without_folder[..], &skipped[..]].concat(),
                    };
                    let plan = match self.place_work(&state, chosen_for, primary, asked, &except) {
                        Ok(plan) => plan,
                        Err(error) => {
                            let Some((_, limit)) = refused else {
                                return Err(error);
                            };
                            // 残りのホストには置けないので、枠が戻るのを待つ。
                            waited.host = is_busy_refusal(&error.message) || !skipped.is_empty();
                            return Err(wait(limit, &waited));
                        }
                    };
                    let find =
                        |host: Option<HostId>| host.and_then(|host| self.devices.find(&host));
                    (find(plan.run), find(plan.data))
                }
                _ => (None, None),
            };
            let host = run.map_or_else(|| self.devices.service_host(), |device| &device.id);
            // 外したホストがまた返るのは、頼みか企画でホストが決まっているとき。選び直さない。
            if spent.contains(host)
                && let Some((_, limit)) = refused
            {
                return Err(wait(limit, &waited));
            }
            let remote = run.and_then(DeviceSettings::remote_host);
            // 企画が選んだハーネスの既定は、起動の要求・Track・企画の設定より後、役割の既定より先。
            let harness = self.work_harness(role, remote.is_some(), &targets)?;
            // モデルを決めた層も一緒に残す（#613。振り分けの提案は手で決めた層を上書きしない）。
            let by_harness = harness.as_ref().and_then(|h| h.harness.work_model.clone());
            let (model, source) = [
                (own.model.clone(), ModelSource::Request),
                (track_model.clone(), ModelSource::Track),
                (project.model.clone(), ModelSource::Project),
                (by_harness, ModelSource::Harness),
            ]
            .into_iter()
            .find_map(|(model, source)| model.map(|model| (model, source)))
            .unwrap_or_else(|| (fallback.model.clone(), ModelSource::RoleDefault));
            let open = match spent.is_empty() {
                true => Ok(()),
                false => self.refuse_other_login_on_limit(&targets, host, &model),
            };
            let error = match open.and_then(|()| settle(remote.as_ref(), model, source)) {
                Ok(settled) => break (host, data, remote, harness, source, settled),
                Err(error) => error,
            };
            let Some(back) = limit_refusal_until(&error.message) else {
                return Err(error);
            };
            waited.seats.extend(seat.take());
            let sooner = refused.take().filter(|(soonest, _)| *soonest <= back);
            let limit = sooner.unwrap_or((back, error));
            // このホストを除いて、既定のログインに枠のある別のホストを選び直す（#1823）。
            if !self.uses_default_login(&targets)?
                || self.conversation_stays_on(&state, primary, host)
            {
                return Err(wait(limit.1, &waited));
            }
            refused = Some(limit);
            spent.push(host.clone());
        };
        let defaults = harness.as_ref().map(|h| &h.harness);
        let folder = match data.and_then(|device| device.remote.as_ref().zip(Some(device))) {
            Some((remote, device)) => {
                let hint = WorkHint {
                    guarded: &[],
                    ..hint
                };
                (remote.workspaces)(role, primary, hint).map_err(|reason| StartRefusal {
                    failure: reason.failure(),
                    error: conflict(format!("{DEVICE_FOLDER}（{}）: {reason}", device.name)),
                })
            }
            None => self.folder_here(role, primary, hint),
        };
        let cwd = match (folder, refused) {
            (Ok(cwd), _) => cwd,
            // 選び直したホストで始められないだけなので、枠が戻るのを待つ。フォルダのわけで断ると、待つのをやめてしまう。
            (Err(error), Some((_, limit))) => {
                self.devices.note_no_folder(host, primary, self.clock.now());
                eprintln!(
                    "deck-service: 利用枠が切れていない {} で作業を始められないので、枠が戻るのを待つ: {}",
                    host.0, error.error.message
                );
                return Err(wait(limit, &waited));
            }
            (Err(refusal), None) => {
                return Err(self.count_refused_start(role, asked, &targets, refusal));
            }
        };
        if !spent.is_empty() {
            let spent: Vec<&str> = spent.iter().map(|host| host.0.as_str()).collect();
            eprintln!(
                "deck-service: {} のログインの利用枠が切れているので、別の端末で作業を始める",
                spent.join("・")
            );
        }
        // 前の会話の失敗のわけを、次の会話に渡す。利用者が始めるものは、利用者の書いた指示だけで始める。
        let failures = match (role, by) {
            (SessionRole::Work, StartedBy::Bot) if !continues => self.past_failures(&targets),
            _ => None,
        };
        let prompt = match (prompt, failures) {
            (Some(prompt), Some(failures)) => Some(format!("{prompt}\n\n{failures}")),
            (prompt, _) => prompt,
        };
        let mut spec = launch_spec(role, cwd, StartFrom::New, prompt);
        // 起動の記録の `Manual` は、停止しても止めない起動。利用者が画面から始めたものだけ。
        spec.started_by = by;
        spec.by_person = person;
        spec.permission_mode = self.permission_mode_for(role);
        spec.risk_policy = self.risk_policy_for(role);
        spec.remote = remote;
        spec.claude_account = account;
        spec.model = Some(model.clone());
        spec.effort = own
            .effort
            .or(project.effort)
            .or_else(|| defaults.and_then(|h| h.work_effort))
            .or(fallback.effort);
        // bot が起こすセッションは、最初に動く前に ID を決めて起動元を保存する（#773）。保存できなければ起動しない。
        if let Some(dot) = bot_origin {
            let id = deck_agent::new_session_id().map_err(agent_error)?;
            self.persist_bot_origin(&id, dot)?;
            spec.session_id = Some(id);
        }
        let response = self.launch(runtime, spec, targets, own, harness, (source, lowered_from))?;
        if let Some(login) = login {
            self.note_new_start(&login, &model);
        }
        // 「今回だけ」は、始められてから使い切る。
        if let Some(once) = once {
            self.use_budget_once(once);
        }
        self.note_work_start(role, &response.session);
        Ok(response)
    }

    /// `person` は、Deck の画面を開いている人の要求か（#1455）。元が bot の会話でも、新しい会話は利用者のもの。
    pub fn fork_session(
        &self,
        id: &SessionId,
        request: ForkSessionRequest,
        person: bool,
    ) -> Result<SessionResponse, ApiError> {
        let mut runtime = lock(&self.runtime);
        let print = Self::fingerprint(SessionRoute::ForkSession, &id.0, &request);
        let key = request.idempotency_key.clone();
        let (response, _) = self.once(&key, print, || {
            let (parent, targets, own, project) = {
                let inner = lock(&self.inner);
                let parent = self.find_session(&inner, id)?;
                let state = inner.store.state()?;
                let targets: Vec<BindingTarget> = state
                    .bindings
                    .into_iter()
                    .filter(|b| &b.session == id)
                    .map(|b| b.target)
                    .collect();
                self.check_not_removed(&targets, &state.tracks)?;
                if parent.role == Some(SessionRole::Work) {
                    self.check_in_use(&targets, &state.tracks)?;
                }
                let target = SettingsTarget::Session(id.clone());
                let own = Chosen::saved(&state.agent_settings, &target);
                // 複数の企画に紐づくときは、最初の紐づけの企画の設定を使う。
                let project = targets
                    .first()
                    .and_then(|target| project_of(target, &state.tracks))
                    .map(|id| {
                        let target = SettingsTarget::Project(id.clone());
                        Chosen::saved(&state.agent_settings, &target)
                    });
                (parent, targets, own, project.unwrap_or_default())
            };
            if parent.provider != Provider::ClaudeCode
                || parent.role == Some(SessionRole::Coordinator)
            {
                return Err(api_error(
                    ApiErrorKind::Forbidden,
                    "このセッションは fork できない",
                ));
            }
            let remote = self.remote_for(&parent, parent.role.unwrap_or(SessionRole::Chat))?;
            let cwd = parent
                .cwd
                .ok_or_else(|| conflict("元のセッションの作業フォルダが分からない"))?;
            // 役割が分からない外部のセッションは、書き換えない会話用にする。
            let role = parent.role.unwrap_or(SessionRole::Chat);
            let start = StartFrom::Fork(id.clone());
            let mut spec = launch_spec(role, cwd.into(), start, request.prompt);
            // fork は利用者が画面から始める。
            spec.started_by = StartedBy::Manual;
            spec.by_person = person;
            spec.permission_mode = self.permission_mode_for(role);
            spec.risk_policy = self.risk_policy_for(role);
            spec.remote = remote;
            // 元のセッションに設定がなければ、同じ会話は元のモデルで続ける。元のモデルも分からなければ、
            // 企画の設定、役割の既定の順にする。
            let harness = self.work_harness(role, spec.remote.is_some(), &targets)?;
            // fork 先は、元のセッションに残ったアカウントで起こす（元の会話の記録はそのアカウントの
            // フォルダにある）。名前が残っていなければ、今の企画のアカウントで起こす（#646）。
            let recorded = self.recorded_account(id)?;
            spec.claude_account = self.session_account(
                role,
                &targets,
                spec.remote.as_ref(),
                &recorded,
                spec.started_by,
            )?;
            let defaults = harness.as_ref().map(|h| &h.harness);
            let fallback = self.role_now(role);
            let (model, source) = [
                (own.model.clone(), ModelSource::Request),
                (parent.model, ModelSource::Parent),
                (project.model, ModelSource::Project),
                (
                    defaults.and_then(|h| h.work_model.clone()),
                    ModelSource::Harness,
                ),
            ]
            .into_iter()
            .find_map(|(model, source)| model.map(|model| (model, source)))
            .unwrap_or((fallback.model, ModelSource::RoleDefault));
            // 予算の決まり（#223）。fork の元から引き継いだモデルは下げずに知らせるだけ。
            let (model, lowered_from, once) =
                match self
                    .budget_gate(role, &targets, model, source, spec.started_by, &|_| Ok(()))?
                {
                    super::budget_policy::Gate::Start {
                        model,
                        lowered_from,
                        once,
                    } => (model, lowered_from, once),
                    super::budget_policy::Gate::Refuse(reason) => return Err(conflict(reason)),
                };
            spec.model = Some(model);
            spec.effort = own
                .effort
                .or(project.effort)
                .or_else(|| defaults.and_then(|h| h.work_effort))
                .or(fallback.effort);
            // CLI の累計は fork 先に引き継がれるので、元の累計を渡して差分を数える。
            spec.prior_usage = parent.usage;
            let response = self.launch(
                runtime.as_mut(),
                spec,
                targets,
                own,
                harness,
                (source, lowered_from),
            )?;
            if let Some(once) = once {
                self.use_budget_once(once);
            }
            self.note_work_start(role, &response.session);
            self.user_started(runtime.as_ref(), &response.session);
            Ok((response, Vec::new()))
        })?;
        Ok(response)
    }

    /// 会話へ発言を送る。同じ鍵の再送は、前と同じ結果を返す。届いたか分からないまま終わった鍵も、もう一度は
    /// 書かずに「分からない」と返す（書いた分が遅れて届くと、2回になる。#487）。
    ///
    /// `person` は、Deck の画面を開いている人の発言か。止まっている会話を、bot の停止中も起こす（#1455）。
    pub fn send_message(
        &self,
        id: &SessionId,
        request: SendRequest,
        person: bool,
    ) -> Result<SendOutcome, ApiError> {
        let mut runtime = lock(&self.runtime);
        let print = Self::fingerprint(SessionRoute::SendMessage, &id.0, &request);
        let on_codex = |session: AgentSession| session.provider == Provider::Codex;
        if self.owned_session(id).is_ok_and(on_codex) {
            return self.send_to_codex(runtime.as_mut(), id, &request, person, print);
        }
        let target = deck_store::QueueTarget::Session(id.clone());
        // 順番待ちに足した発言の画像。印は、鍵と一緒に保存できたあとに置く（#804）。
        let mut kept = None;
        // 順番待ちに足した行。
        let mut added = None;
        let (handed, duplicate) = self.once_sending(&request.idempotency_key, print, || {
            // dot は定期整理の途中に割り込まないように、dot の窓口で受ける。
            if self.owned_session(id)?.role == Some(SessionRole::Coordinator) {
                return Err(api_error(
                    ApiErrorKind::Forbidden,
                    "統括 dot への送信は /v2/coordinators/{coordinator}/messages を使う",
                ));
            }
            let prepared = self.prepare_attachments(&request)?;
            let text = prepared.text(&request.text);
            // 今の状態で決める。作業中・判断待ちか、ためた発言が残っていれば、後ろに並べる。
            self.pump_locked(runtime.as_mut());
            let state = self.owned_session(id)?.state;
            if is_ended(state) {
                return Err(conflict(
                    "このセッションは終わっているので送れない。続けるときは fork するか、新しいセッションで始める",
                )
                .with_hint(ApiErrorHint::NewSession));
            }
            // 作業フォルダの worktree をチェックポイントへ戻している間は、送らず並べもしない。
            self.ensure_not_restoring(id)?;
            let mut row = || {
                let row = self.queue_row(target.clone(), &text, &request.idempotency_key);
                added = Some(row.id.clone());
                row
            };
            // ドレインの間は起こさずにためる。切り替えたあとの版が、起こし直して渡す。
            if self.draining() {
                kept = Some(prepared);
                return Ok((queued().into(), Some(row())));
            }
            // 版の切り替えで止めた会話に枠がなければ、プールの順番待ちに入れず、続きの知らせと一緒に渡せるまで
            // 保存先にためる（#1237）。
            let noted = lock(&self.dot_workers).paused(id).is_some();
            if noted && !runtime.can_run_now(id) {
                kept = Some(prepared);
                return Ok((queued().into(), Some(row())));
            }
            // 前の実行が持っていたセッションは、同じ会話を `--resume` で起こし直してから送る。
            let state = match state {
                SessionState::Unknown => {
                    self.revive_if_unknown(runtime.as_mut(), id, StartedBy::Manual, person)?;
                    self.owned_session(id)?.state
                }
                state => state,
            };
            let busy = super::send_queue::session_busy(state);
            // 前の発言が届いたか分からない実行には、もう書かない。並べると、急ぐ発言が渡らないまま待つので断る。
            if request.interrupt && runtime.write_unknown(id) {
                return Err(agent_error(AgentError::InputStuck));
            }
            // 「今すぐ伝える」（#487）は、順番待ちを残したまま追い越す。起きる順番や権限の確認・回答を待つ相手と、
            // 割り込む渡し方のない相手には、ふつうに並べる。
            let now = request.interrupt
                && (!busy || (state == SessionState::Working && runtime.can_send_now(id)));
            if !now && (busy || self.has_deliverable(&target)?) {
                kept = Some(prepared);
                return Ok((queued().into(), Some(row())));
            }
            let sent = self.send_noting_by(runtime.as_mut(), id, &text, |runtime, text| {
                match (person, now) {
                    (true, now) => runtime.send_by_person(id, text, now),
                    (false, true) => runtime.send_now(id, text, &[]),
                    (false, false) => runtime.send(id, text),
                }
            });
            let unknown = matches!(sent, Err(AgentError::DeliveryUnknown));
            let sent = sent.map_err(agent_error);
            self.mark_handed_attachments(&prepared, &sent);
            // 届いていれば利用者が進めたので、古い続きを頼まない（#1186）。
            if unknown {
                if let Err(error) = self.user_moved(id) {
                    eprintln!("deck-service: {id} の再開の判断待ちを閉じられない: {error}");
                }
                return Ok((Handed::unconfirmed(), None));
            }
            let outcome = sent?;
            self.pump_locked(runtime.as_mut());
            Ok((outcome.into(), None))
        })?;
        if handed.unconfirmed {
            return Err(agent_error(AgentError::DeliveryUnknown));
        }
        let mut outcome = handed.outcome;
        if person
            && !duplicate
            && let Some(row) = added
        {
            self.note_person_row(runtime.as_mut(), id, row);
        }
        self.mark_queued_attachments(&target, &request, kept, duplicate);
        // 発言はもう渡したので、ここの失敗では断らない（送り直すと2回届く）。
        if !duplicate && let Err(error) = self.user_moved(id) {
            eprintln!("deck-service: {id} の再開の判断待ちを閉じられない: {error}");
        }
        outcome.duplicate |= duplicate;
        Ok(outcome)
    }

    pub fn interrupt_session(&self, id: &SessionId) -> Result<SessionResponse, ApiError> {
        let mut runtime = lock(&self.runtime);
        // 下の取り出しで準備ができたと分かっても、頼んだときは準備の途中だった。もっと前に分かっていれば、まだ渡して
        // いなくても、ためた発言は残す。
        let preparing = self.codex_prepares(id);
        // 版の切り替えの準備で止まったばかりなら、先に記録してから取り消す（#1237）。
        self.pump_locked(runtime.as_mut());
        let AgentSession {
            state, provider, ..
        } = self.owned_session(id)?;
        let interrupted = runtime.interrupt(id);
        // 続きを待つだけの会話は、プロセスがなくても止められる。次のアカウントの新しい会話で続けるのもやめる。
        let moved = self.cancel_limit_move(id);
        let limited = self.drop_limit_stop(id) || moved;
        if !self.drop_continuation(runtime.as_mut(), id) && !limited {
            interrupted.map_err(agent_error)?;
        }
        if limited {
            // 残った裏のコマンドの知らせで CLI が自分で始めたターンが、また枠切れで終わっても、だれかが進めるまで
            // 続けない（#1720）。
            self.decline_continuation(runtime.as_ref(), id, true);
        }
        // 利用者が止めたターンで、許可した操作の続きは行わせない（#841）。
        self.end_handed_grants(id);
        // 起こす順番を待っているあいだと、Codex の準備の途中の中断は、ためた発言も取り消す（起動の発言と同じ扱い）。
        if state == SessionState::Queued || preparing {
            if provider == Provider::Codex {
                self.settle_interrupted_codex(id)?;
            }
            self.drop_queue(&deck_store::QueueTarget::Session(id.clone()))?;
        }
        self.pump_locked(runtime.as_mut());
        let response = self.session(id)?;
        if state == SessionState::Queued && response.session.state == SessionState::Done {
            self.tell_never_ran(id);
        }
        Ok(response)
    }

    /// bot が始めた作業を、一度も動かないうちに利用者が中断した（会話は終わる）。だれも進めない Track が残らない
    /// ように、受け持つ bot に知らせる（#1722）。
    fn tell_never_ran(&self, id: &SessionId) {
        let Some(dot) = lock(&self.dot_workers).dot_of(id) else {
            return;
        };
        let titles: String = match lock(&self.inner).store.state() {
            Ok(state) => {
                let own = tracks_of(&state, id);
                let own = state.tracks.iter().filter(|track| own.contains(&track.id));
                own.map(|track| format!("Track「{}」の", quoted(&track.title)))
                    .collect()
            }
            Err(error) => {
                eprintln!("deck-service: {id} の Track を読めない: {error}");
                String::new()
            }
        };
        let text = format!(
            "{WORKER_NOTICE}{titles}作業のセッション {id} を、起こす順番を待っている間に、利用者が中断しました。\
             一度も動いていないので、会話を終わらせました。最初の指示は渡っておらず、作業は進んでいません。\
             続けるかは、利用者に確かめてから決めてください。"
        );
        self.push_dot_result(&dot, self.repos_of_session(id), text);
    }

    /// 会話を閉じる。もう終わっていれば、成功として今の状態を返す。前の実行のもののまま残ったもの（`Unknown`）は、
    /// もう続けないものとして `Done` にする。まだ閉じられなければ、わけを返して断る（#1202）。
    pub fn close_session(&self, id: &SessionId) -> Result<SessionResponse, ApiError> {
        let mut runtime = lock(&self.runtime);
        self.pump_locked(runtime.as_mut());
        let session = self.owned_session(id)?;
        // 断るなら、続きの頼みを外す前に断る。
        let left = self.may_close_left(runtime.as_ref(), &session)?;
        // 閉じて終わる会話を、続きを頼むために残さない（#1237）。
        self.forget_paused(id);
        self.cancel_limit_move(id);
        self.drop_limit_stop(id);
        self.closing(id);
        let closed = runtime.close(id);
        if matches!(closed, Ok(()) | Err(AgentError::NotReaped)) {
            self.executor_closing(id);
        }
        self.pump_locked(runtime.as_mut());
        // 消えるのを待つものは、消えた記録が出るまで覚えておく。
        if !matches!(closed, Err(AgentError::NotReaped)) {
            self.not_closing(id);
        }
        let waiting = match closed {
            // 自分で終わったプロセスの後始末だけが残っていれば、`Ok` で返り、終わりの出来事は出ない。
            Ok(()) | Err(AgentError::NotOwned(_)) if left => {
                self.close_left(id)?;
                None
            }
            Err(AgentError::NotOwned(_))
                if is_ended(session.state) || session.state == SessionState::Unknown =>
            {
                None
            }
            // 終わらせると決まっていて、消えるのを待つだけなので、続きの頼みは下で外す。
            Err(AgentError::NotReaped) => Some(agent_error(AgentError::NotReaped)),
            closed => {
                closed.map_err(agent_error)?;
                None
            }
        };
        // 再起動で出し直した再開の判断待ちと、続きの頼みは、もう要らない。閉じている間に止まったものも外す。
        self.forget_paused(id);
        // 知らせると、もう続けられない会話を「頼めば再開する」と案内する（#1202）。
        if lock(&self.dot_workers).drop_stopped_idle(id) {
            let why = super::restart_record::reason::USER_CLOSED;
            self.record_restart_handling(id, RestartAction::Left, why);
        }
        self.user_moved(id)?;
        waiting.map_or_else(|| self.session(id), Err)
    }

    pub fn add_binding(&self, request: BindingRequest) -> Result<WorkBinding, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SessionRoute::AddBinding, "", &request);
        let (binding, _) = self.once(&request.idempotency_key, print, || {
            let binding = request.binding.clone();
            let inner = lock(&self.inner);
            self.find_session(&inner, &binding.session)?;
            check_target(&inner, &binding.target)?;
            let events = if inner.store.state()?.bindings.contains(&binding) {
                Vec::new()
            } else {
                vec![DeckEvent::BindingAdded(binding.clone())]
            };
            Ok((binding, events))
        })?;
        Ok(binding)
    }

    pub fn remove_binding(&self, request: BindingRequest) -> Result<WorkBinding, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SessionRoute::RemoveBinding, "", &request);
        let (binding, _) = self.once(&request.idempotency_key, print, || {
            let binding = request.binding.clone();
            let state = lock(&self.inner).store.state()?;
            if !state.bindings.contains(&binding)
                || self.hidden_ids(&state).contains(&binding.session)
            {
                return Err(api_error(ApiErrorKind::NotFound, "その紐づけはない"));
            }
            let event = DeckEvent::BindingRemoved(binding.clone());
            Ok((binding, vec![event]))
        })?;
        Ok(binding)
    }
}

pub(super) fn work_hint<'a>(
    summary: Option<&'a WorkSummary>,
    guarded: &'a [GuardedDirs],
) -> WorkHint<'a> {
    WorkHint {
        guarded,
        title: summary.map(|w| w.title.as_str()),
        // 閉じた PR とマージ済みの PR のブランチは使わず、新しいブランチで始める。
        pr: summary
            .and_then(|w| w.pr.as_ref())
            .filter(|pr| matches!(pr.state, PrState::Open | PrState::Draft))
            .map(|pr| pr.number),
    }
}

/// 作業用の worktree に記録したポートの帯と DB 名（#94、`workspace/slots.rs`）を足す。新しく起動する
/// ときも起こし直すときも同じに渡す。
pub(super) fn add_slot_env(spec: &mut LaunchSpec) {
    if spec.remote.is_none()
        && spec.role == SessionRole::Work
        && let Some(slot) = crate::workspace::slot_of(&spec.cwd)
    {
        spec.env.extend(slot.env());
    }
}

/// 起動の記録（実行役と主な設定、#225）を、そのセッションのいちばん新しい記録と違うときだけ足す
/// （同じ設定で起こし直すたびには増やさない）。記録に失敗しても、起動したセッションは止めない。
pub(crate) fn append_launch(inner: &mut super::Inner, id: &SessionId, stamp: LaunchStamp) {
    let last = match inner.store.launch_stamps(id) {
        Ok(stamps) => stamps.into_iter().last(),
        Err(error) => {
            eprintln!(
                "deck-service: セッション {} の起動の記録を読めない: {error}",
                id.0
            );
            return;
        }
    };
    // 起こし直しのように層を決めずに起こしたときは、前の記録の層を引き継ぐ（起こし直しは前の実行の
    // モデルを、CLI が解いた名前で渡すので、モデルの名前が変わっても同じ決めの続き）。
    let mut stamp = stamp;
    if stamp.model_source.is_none()
        && let Some(last) = &last
    {
        stamp.model_source = last.model_source;
        stamp.role_model_saved = last.role_model_saved;
        stamp.budget_downgraded_from = last.budget_downgraded_from.clone();
    }
    if last.is_some_and(|last| deck_agent::same_launch(&last, &stamp)) {
        return;
    }
    if let Err(error) = inner.store.add_launch_stamp(id, &stamp) {
        eprintln!(
            "deck-service: セッション {} の起動を記録できない: {error}",
            id.0
        );
    }
}
