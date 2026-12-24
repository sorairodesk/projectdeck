//! Idea の保存、Issue の下書き、Issue 化。GitHub に書くのは Issue 化の処理（`promote_locked`）だけで、
//! 呼ぶのは [`Service::promote_idea`]、自動の設定の企画で下書きができたとき、bot の道具
//! （[`Service::dot_create_issue`]）の3つ。bot の道具の書き込みだけは、停止の台帳を通す（[`ByBot`]）。
//!
//! 下書きは保存した Idea を返したあとに別のスレッドで作る。AI の失敗や遅れは、Idea の保存に
//! 影響しない。
//!
//! 同じ Idea から Issue を2つ作らないために、次の順で進める。
//!
//! 1. Issue 化の要求は1件ずつ処理する。
//! 2. 作成を頼む前に、状態を `creating` にして保存する。
//! 3. Issue の本文に Idea の目印を入れる。`creating` のままの Idea をもう一度 Issue 化するときは、
//!    先に目印を持つ Issue を探し、あればそれを使う。

use std::sync::Arc;

use deck_agent::AgentError;
use deck_api::*;
use deck_sources::SourceError;
use deck_store::{IdeaRecord, StoreError};

use super::bot_control::{NotCreated, ToolSet, ToolTarget, is_pause_refusal};
use super::{
    Service, api_error, check_target, conflict, internal, invalid, lock, not_found, upstream,
};

/// Issue の題名の長さの上限（本文の1行目から取る）。
const TITLE_CHARS: usize = 100;

/// 停止か保護で、bot が看板の列に入れられなかったときの、画面の文。
const COLUMN_HELD: &str = "Issue はできたが、bot が停止中かリポジトリが保護中なので、看板の Idea の列には入れていない。ここから続けるか、解けてから bot に頼み直す";

const KEY_MAX_CHARS: usize = 200;

/// 最初に作成を頼んだ時刻より前から Issue を探す幅。サーバーと GitHub の時計のずれを見込む。
const SEARCH_MARGIN_SECS: i64 = 3600;

/// bot の道具が頼んだ Issue 化。GitHub への書き込みは、bot の停止の台帳を通す（#1186）。
struct ByBot<'a> {
    /// できた Issue をあとで付ける Track。
    track: Option<&'a TrackId>,
    /// 道具が動き始めたときの、bot の世代。
    permit: u64,
}

impl Service {
    pub fn ideas(&self) -> Result<IdeaList, ApiError> {
        let (records, broken) = lock(&self.ideas).list().map_err(idea_error)?;
        for reason in broken {
            eprintln!("deck-service: Idea を読めない: {reason}");
        }
        Ok(IdeaList {
            ideas: records.into_iter().map(|record| record.idea).collect(),
        })
    }

    pub fn get_idea(&self, id: &IdeaId) -> Result<Idea, ApiError> {
        Ok(self.idea_record(id)?.idea)
    }

    /// 保存してから、下書きを裏で作り始める。
    pub fn create_idea(self: &Arc<Self>, request: CreateIdeaRequest) -> Result<Idea, ApiError> {
        let key = &request.idempotency_key;
        if key.0.is_empty() || key.0.chars().count() > KEY_MAX_CHARS {
            return Err(invalid("idempotency_key は 1〜200 文字にする"));
        }
        let text = check_idea_text(&request.text)?;
        let text = text.as_str();
        let target = match (&request.project, &request.repo) {
            (Some(project), repo) => Some(
                self.issues
                    .target(project, repo.as_ref())
                    .map_err(invalid)?,
            ),
            (None, Some(_)) => return Err(invalid("repo は project と一緒に指定する")),
            (None, None) => None,
        };
        let (record, created) = lock(&self.ideas)
            .create(text, target, key, self.clock.now())
            .map_err(idea_error)?;
        if created {
            self.draft_later(record.idea.id.clone(), record.idea.text.clone(), true);
        }
        Ok(record.idea)
    }

    /// Issue の作成を始める前の Idea の本文を書き直し、下書きを作り直す。作り直した下書きは、
    /// 自動の設定の企画でも Issue にしない（画面で確かめてから作る）。
    pub fn update_idea(
        self: &Arc<Self>,
        id: &IdeaId,
        request: UpdateIdeaRequest,
    ) -> Result<Idea, ApiError> {
        let text = check_idea_text(&request.text)?;
        let _one_at_a_time = lock(&self.promotion);
        let mut record = self.idea_record(id)?;
        if record.idea.state != IdeaState::Saved {
            return Err(conflict(
                "Issue の作成を始めた Idea の本文は直せない（Issue の方を直す）",
            ));
        }
        if record.idea.text == text {
            return Ok(record.idea);
        }
        record.idea.text = text.clone();
        record.idea.draft = Some(IdeaDraft::Pending);
        record.idea.error = None;
        self.save_idea(&record)?;
        self.draft_later(id.clone(), text, false);
        Ok(record.idea)
    }

    /// 一覧から消す（ファイルは `.deleted/` に移す）。作った Issue は GitHub に残す。Issue の作成の
    /// 途中で消すと、作れたか分からない Issue を引き取れなくなるので断る。
    pub fn delete_idea(&self, id: &IdeaId) -> Result<Idea, ApiError> {
        let _one_at_a_time = lock(&self.promotion);
        let record = self.idea_record(id)?;
        if matches!(
            record.idea.state,
            IdeaState::Creating | IdeaState::ColumnPending
        ) {
            return Err(conflict(
                "Issue の作成の途中の Idea は消せない（Issue にし終えてから消す）",
            ));
        }
        lock(&self.ideas).delete(id).map_err(|error| match error {
            StoreError::NotFound => not_found(format!("Idea {id}")),
            other => idea_error(other),
        })?;
        self.close_measurement_asks_of(id);
        Ok(record.idea)
    }

    /// 下書きを作り直す。作成中なら、今の Idea をそのまま返す。作り直した下書きは、自動の設定の
    /// 企画でも Issue にせず、画面で確かめてから作る。
    pub fn create_idea_draft(self: &Arc<Self>, id: &IdeaId) -> Result<Idea, ApiError> {
        let _one_at_a_time = lock(&self.promotion);
        let mut record = self.idea_record(id)?;
        if record.idea.state != IdeaState::Saved {
            return Err(conflict("Issue の作成を始めた Idea の下書きは作り直せない"));
        }
        if record.idea.draft != Some(IdeaDraft::Pending) {
            record.idea.draft = Some(IdeaDraft::Pending);
            record.idea.error = None;
            self.save_idea(&record)?;
            self.draft_later(id.clone(), record.idea.text.clone(), false);
        }
        Ok(record.idea)
    }

    /// 企画ごとの、下書きから Issue を作るときの設定を置き換える。保存した Idea と下書きは変えない。
    pub fn set_idea_issue_setting(
        &self,
        request: SetIdeaIssueSettingRequest,
    ) -> Result<IdeaIssueSetting, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(IdeaRoute::SetIdeaIssueSetting, "", &request);
        let key = request.idempotency_key.clone();
        let (setting, _) = self.once(&key, print, || {
            let inner = lock(&self.inner);
            check_target(&inner, &BindingTarget::Project(request.project.clone()))?;
            let current = mode_of(&inner.store.state()?.idea_issue_settings, &request.project);
            let setting = IdeaIssueSetting {
                project: request.project,
                mode: request.mode,
            };
            let events = match current == setting.mode {
                true => Vec::new(),
                false => vec![DeckEvent::IdeaIssueSettingUpdated(setting.clone())],
            };
            Ok((setting, events))
        })?;
        Ok(setting)
    }

    /// 前の実行で作成中のままになった下書きを、失敗にする。自動では作り直さない。
    pub(super) fn fail_interrupted_drafts(&self) {
        let ideas = lock(&self.ideas);
        let records = match ideas.list() {
            Ok((records, _)) => records,
            Err(error) => {
                eprintln!("deck-service: Idea を読めない: {error}");
                return;
            }
        };
        for mut record in records {
            if record.idea.draft != Some(IdeaDraft::Pending) {
                continue;
            }
            record.idea.draft = Some(IdeaDraft::Failed(
                "下書きの作成中にサービスが止まった".into(),
            ));
            if let Err(error) = ideas.save(&record) {
                eprintln!(
                    "deck-service: Idea {} を保存できない: {error}",
                    record.idea.id
                );
            }
        }
    }

    /// 裏で下書きを作る。`auto` で、作成先の企画が自動の設定なら、できた下書きで Issue も作る。
    fn draft_later(self: &Arc<Self>, id: IdeaId, text: String, auto: bool) {
        let service = self.clone();
        std::thread::spawn(move || {
            let drafted = {
                let _one_at_a_time = lock(&service.drafting);
                service.drafter.draft(&text)
            };
            if let Err(error) = service.finish_draft(&id, &text, drafted, auto) {
                eprintln!(
                    "deck-service: Idea {id} の下書きを反映できない: {}",
                    error.message
                );
            }
        });
    }

    /// `text` は下書きのもとにした本文。そのあと本文が直されたか Idea が消されたら、何もしない
    /// （直したときに作り始めた下書きが反映する）。
    fn finish_draft(
        &self,
        id: &IdeaId,
        text: &str,
        drafted: Result<IssueText, AgentError>,
        auto: bool,
    ) -> Result<(), ApiError> {
        let checked = drafted
            .map_err(|error| error.to_string())
            .and_then(|text| check_issue_text(text).map_err(|error| error.message));
        let _one_at_a_time = lock(&self.promotion);
        let mut record = match lock(&self.ideas).get(id) {
            Ok(record) if record.idea.text == text => record,
            Ok(_) | Err(StoreError::NotFound) => return Ok(()),
            Err(error) => return Err(idea_error(error)),
        };
        // 自動で作るかは、下書きを見せる前に決める。見せたあとに読むと、下書きができてから変えた
        // 設定で Issue を作ってしまう。
        let auto = match (auto, &record.idea.target) {
            (true, Some(target)) => {
                let settings = lock(&self.inner).store.state()?.idea_issue_settings;
                mode_of(&settings, &target.project) == ApprovalMode::Auto
            }
            _ => false,
        };
        // 作成中にそのまま Issue にした Idea でも、下書きは残す。
        record.idea.draft = Some(match &checked {
            Ok(text) => IdeaDraft::Ready(text.clone()),
            Err(reason) => IdeaDraft::Failed(reason.clone()),
        });
        self.save_idea(&record)?;
        let (Ok(content), true, IdeaState::Saved, Some(target)) =
            (checked, auto, record.idea.state, record.idea.target)
        else {
            return Ok(());
        };
        let request = PromoteIdeaRequest {
            project: target.project,
            repo: Some(target.repo),
            content: Some(content),
        };
        // 失敗しても再試行しない。理由を Idea に残し、画面から続きを進めてもらう。
        if let Err(error) = self.promote_locked(id, request, None) {
            let mut record = self.idea_record(id)?;
            record.idea.error = Some(error.message.clone());
            self.save_idea(&record)?;
            return Err(error);
        }
        Ok(())
    }

    /// 途中で失敗した Idea は、もう一度呼ぶと続きから進める。
    pub fn promote_idea(&self, id: &IdeaId, request: PromoteIdeaRequest) -> Result<Idea, ApiError> {
        let content = request.content.map(check_issue_text).transpose()?;
        let _one_at_a_time = lock(&self.promotion);
        self.promote_locked(id, PromoteIdeaRequest { content, ..request }, None)
    }

    /// bot が頼んだ Issue を作る（`dot_writes.rs` の `create_issue`）。`idea` を省くと、題と本文から
    /// 新しい Idea を保存してから作る。画面の Issue 化と同じ道を通すので、同じ Idea から2つ作らず、
    /// Idea 列へも入れる。AI の下書きは作らない（bot が書いた題と本文をそのまま使う）。`track` を渡せば
    /// Issue はその Track に付けるので、新しい Track は作らない。
    pub(super) fn dot_create_issue(
        &self,
        project: &ProjectId,
        repo: Option<&RepoRef>,
        content: IssueText,
        idea: Option<&IdeaId>,
        track: Option<&TrackId>,
    ) -> Result<Idea, ApiError> {
        let permit = self.bot_generation();
        let content = check_issue_text(content)?;
        let _one_at_a_time = lock(&self.promotion);
        let id = match idea {
            Some(id) => {
                let idea = self.idea_record(id)?.idea;
                if idea.state != IdeaState::Promoted {
                    // Issue ができていれば、残りはその Issue の列だけ。まだなら、頼まれた作成先に書く。
                    let made = idea
                        .target
                        .filter(|_| idea.state == IdeaState::ColumnPending);
                    let target = match made {
                        Some(target) => target,
                        None => self.issues.target(project, repo).map_err(invalid)?,
                    };
                    self.bot_tool_ready(&target.repo)?;
                }
                id.clone()
            }
            None => {
                let target = self.issues.target(project, repo).map_err(invalid)?;
                // 書けないうちは、Idea も残さない。
                self.bot_tool_ready(&target.repo)?;
                let text: String = format!("{}\n\n{}", content.title, content.body)
                    .trim()
                    .chars()
                    .take(IDEA_TEXT_MAX_CHARS)
                    .collect();
                let text = text.trim_end();
                // 同じ内容を2回許可しても、Idea も Issue も1つにする。
                let key = IdempotencyKey(format!(
                    "dot-issue:{:016x}",
                    stable_hash(&[&project.0, &target.repo.owner, &target.repo.name, text])
                ));
                let (record, _) = lock(&self.ideas)
                    .create(text, Some(target), &key, self.clock.now())
                    .map_err(idea_error)?;
                record.idea.id
            }
        };
        let request = PromoteIdeaRequest {
            project: project.clone(),
            repo: repo.cloned(),
            content: Some(content),
        };
        self.promote_locked(&id, request, Some(ByBot { track, permit }))
    }

    /// 呼ぶ側が `promotion` のロックを持つ。`bot` は、bot の道具が頼んだとき。その `track` がなければ、Issue の
    /// カードと一緒に Track も作る。
    fn promote_locked(
        &self,
        id: &IdeaId,
        request: PromoteIdeaRequest,
        bot: Option<ByBot<'_>>,
    ) -> Result<Idea, ApiError> {
        let mut record = self.idea_record(id)?;
        match record.idea.state {
            IdeaState::Promoted => return Ok(record.idea),
            IdeaState::ColumnPending => {}
            IdeaState::Saved | IdeaState::Creating => {
                self.create_issue(&mut record, request, bot.as_ref())?
            }
        }
        self.put_in_column(record, bot.as_ref())
    }

    pub(super) fn idea_record(&self, id: &IdeaId) -> Result<IdeaRecord, ApiError> {
        lock(&self.ideas).get(id).map_err(|error| match error {
            StoreError::NotFound => not_found(format!("Idea {id}")),
            other => idea_error(other),
        })
    }

    /// Issue を作り（作成済みなら見つけて）、`column_pending` にして保存する。
    fn create_issue(
        &self,
        record: &mut IdeaRecord,
        request: PromoteIdeaRequest,
        bot: Option<&ByBot<'_>>,
    ) -> Result<(), ApiError> {
        let marker = format!("<!-- project-deck-idea: {} -->", record.idea.id);
        // 前の作成の結果が分からなければ、そのときの作成先を先に確かめる。今回の要求や設定が
        // 変わっていても、作成済みの Issue は引き取る。
        if record.idea.state == IdeaState::Creating
            && let Some(previous) = record.idea.target.clone()
        {
            let from = record.attempted_at.unwrap_or(record.idea.created_at);
            let since = Timestamp::from_unix_secs(from.unix_secs() - SEARCH_MARGIN_SECS)
                .ok_or_else(|| internal("Issue を探す起点の時刻が範囲外"))?;
            let found = self
                .issues
                .find_issue(&previous.repo, &marker, since)
                .map_err(upstream)?;
            if let Some(issue) = found {
                return self.save_issue(record, issue);
            }
        }
        // bot が前に頼んだ作成の結果が分からない間は、bot からは作り直さない（二重にできる）。
        if bot.is_some()
            && let Some((repo, issue)) = self.bot_tool_issue_sent(&record.idea.id)?
        {
            // そのあとに利用者が別のリポジトリへ作ろうとしていても、できた Issue のほうに合わせる。
            let known = record.idea.target.iter().map(|target| &target.project);
            let target = known
                .chain([&request.project])
                .find_map(|project| self.issues.target(project, Some(&repo)).ok());
            record.idea.target = Some(target.unwrap_or(IdeaTarget {
                project: request.project,
                repo,
            }));
            return self.save_issue(record, issue);
        }
        let before = record.clone();
        let target = self
            .issues
            .target(&request.project, request.repo.as_ref())
            .map_err(invalid)?;
        record.attempted_at.get_or_insert_with(|| self.clock.now());
        record.idea.state = IdeaState::Creating;
        record.idea.target = Some(target.clone());
        record.idea.error = None;
        let (title, body) = match request.content {
            Some(content) => (content.title, content.body),
            None => (title(&record.idea.text), record.idea.text.clone()),
        };
        record.issue_title = Some(title.clone());
        self.save_idea(record)?;
        let body = format!("{body}\n\n{marker}\n");
        let send = |body: &str| self.issues.create_issue(&target.repo, &title, body);
        let created = match bot {
            None => send(&body).map_err(NotCreated::Failed),
            Some(bot) => {
                self.bot_tool_create_issue(&record.idea.id, &target.repo, bot.permit, |mark| {
                    send(&format!("{body}{mark}\n"))
                })
            }
        };
        let (shown, error) = match created {
            Ok(issue) => return self.save_issue(record, issue),
            // 停止や保護で送っていないので、作成を始めなかったことにする。
            Err(NotCreated::Held(error)) => {
                *record = before;
                self.save_idea(record)?;
                return Err(error);
            }
            // 画面からの続きは、見つからなければ作り直すので、bot に返す文とは分ける。
            Err(NotCreated::Failed(error)) => match (bot, &error) {
                (Some(_), SourceError::Failed(why)) => (
                    format!(
                        "bot が頼んだ Issue ができたか分からない。GitHub で確かめてから続ける（続けると、できた Issue を探し、見つからなければ作り直す）: {why}"
                    ),
                    super::bot_control::issue_failed(error),
                ),
                _ => (error.to_string(), upstream(error)),
            },
        };
        record.idea.error = Some(shown);
        self.save_idea(record)?;
        Err(error)
    }

    fn save_issue(&self, record: &mut IdeaRecord, issue: IdeaIssue) -> Result<(), ApiError> {
        record.idea.state = IdeaState::ColumnPending;
        record.idea.issue = Some(issue);
        record.idea.error = None;
        self.save_idea(record)
    }

    /// Issue を Idea 列に入れる。失敗しても Issue はできているので、`column_pending` のまま返す。
    fn put_in_column(
        &self,
        mut record: IdeaRecord,
        bot: Option<&ByBot<'_>>,
    ) -> Result<Idea, ApiError> {
        let (Some(target), Some(issue)) = (record.idea.target.clone(), record.idea.issue.clone())
        else {
            return Err(api_error(
                ApiErrorKind::Internal,
                "Idea のファイルに作成先か Issue がない",
            ));
        };
        let item = GitHubItem::new(target.repo.clone(), issue.number);
        let put = || self.issues.put_in_idea_column(&target.project, &item);
        let put = match bot {
            // 看板のない企画では何も送らないので、台帳を通さない（停止中も終えられる）。
            Some(bot) if self.issues.has_board(&target.project) => {
                let to = ToolTarget {
                    repo: &target.repo,
                    issue: issue.number,
                    permit: bot.permit,
                };
                self.bot_tool_set(&to, ToolSet::IdeaColumn, put)
            }
            _ => put().map_err(upstream),
        };
        match put {
            Ok(()) => {
                record.idea.state = IdeaState::Promoted;
                record.idea.error = None;
            }
            Err(error) if is_pause_refusal(&error.message) => {
                record.idea.error = Some(COLUMN_HELD.into());
            }
            Err(error) => record.idea.error = Some(error.message),
        }
        self.save_idea(&record)?;
        // GitHub への反映は済んでいるので、カードを出せなくても失敗にしない（次の取得で出る）。
        if record.idea.state == IdeaState::Promoted
            && let Err(error) =
                self.show_new_work(&record, target, issue.number, bot.and_then(|b| b.track))
        {
            eprintln!("deck-service: Idea の Issue をカードに出せない: {error:?}");
        }
        Ok(record.idea)
    }

    /// 次の GitHub の取得を待たずに、新しい Issue のカードを Deck に出す。Issue の Track も同じ書き込みで
    /// 作るか（`track` がなければ）、渡した Track に付ける。作った直後に `start_track_session` で作業を
    /// 始められ、取得が間に入っても同じ Issue の Track を2つ作らない（#474）。
    fn show_new_work(
        &self,
        record: &IdeaRecord,
        target: IdeaTarget,
        issue: IssueNumber,
        track: Option<&TrackId>,
    ) -> Result<(), ApiError> {
        let work = WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: target.project,
                repo: target.repo,
                issue,
            },
            title: record
                .issue_title
                .clone()
                .unwrap_or_else(|| title(&record.idea.text)),
            column: Column::Idea,
            priority: None,
            tags: Vec::new(),
            pr: None,
            updated_at: Some(self.clock.now()),
        };
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        // 先に取得が取り込んでいたら、そちらを正とする（取得は Track も一緒に作る）。
        if state.works.iter().any(|w| w.work == work.work) {
            return Ok(());
        }
        let now = self.clock.now();
        self.record_new_issue(&mut inner, &state, work, track, now)
    }

    /// 企画の Track のうち、Issue を持つ、しまっていないもの。
    pub(super) fn issue_track(
        &self,
        project: &ProjectId,
        item: &GitHubItem,
    ) -> Result<Option<TrackId>, ApiError> {
        let issue = TrackItem::Issue(item.clone());
        let state = lock(&self.inner).store.state()?;
        Ok(state
            .tracks
            .iter()
            .filter(|track| track.archived_at.is_none() && &track.project == project)
            .find(|track| track.links.iter().any(|link| link.item == issue))
            .map(|track| track.id.clone()))
    }

    fn save_idea(&self, record: &IdeaRecord) -> Result<(), ApiError> {
        lock(&self.ideas).save(record).map_err(idea_error)
    }
}

fn idea_error(error: StoreError) -> ApiError {
    match error {
        StoreError::Conflict(message) => api_error(ApiErrorKind::Conflict, message),
        other => internal(other),
    }
}

pub(super) fn mode_of(settings: &[IdeaIssueSetting], project: &ProjectId) -> ApprovalMode {
    settings
        .iter()
        .find(|setting| &setting.project == project)
        .map(|setting| setting.mode)
        .unwrap_or(ApprovalMode::Manual)
}

/// 実行ごとに変わらないハッシュ（FNV-1a）。区切りを入れて、境目の違う並びを同じにしない。
fn stable_hash(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain([0xff]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

/// 改行とタブのほかの制御文字があるか。
/// Idea の本文の形を整えて確かめる（改行を `\n` にそろえ、前後の空白を除く）。
fn check_idea_text(text: &str) -> Result<String, ApiError> {
    let text = text.replace("\r\n", "\n");
    let text = text.trim();
    if text.is_empty() || text.chars().count() > IDEA_TEXT_MAX_CHARS {
        return Err(invalid(format!(
            "Idea の本文は 1〜{IDEA_TEXT_MAX_CHARS} 文字にする"
        )));
    }
    if has_control(text) {
        return Err(invalid("Idea の本文に制御文字は入れられない"));
    }
    Ok(text.into())
}

fn has_control(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
}

/// Issue の題と本文の形を整えて確かめる。下書きと、画面で直した内容の両方に使う。
pub(super) fn check_issue_text(text: IssueText) -> Result<IssueText, ApiError> {
    let title = text.title.trim();
    let body = text.body.replace("\r\n", "\n");
    let body = body.trim();
    if title.is_empty()
        || title.chars().count() > IDEA_ISSUE_TITLE_MAX_CHARS
        || title.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "Issue の題は 1〜{IDEA_ISSUE_TITLE_MAX_CHARS} 文字の1行にする"
        )));
    }
    if body.chars().count() > IDEA_ISSUE_BODY_MAX_CHARS || has_control(body) {
        return Err(invalid(format!(
            "Issue の本文は {IDEA_ISSUE_BODY_MAX_CHARS} 文字までで、制御文字を入れない"
        )));
    }
    Ok(IssueText {
        title: title.into(),
        body: body.into(),
    })
}

/// 本文の1行目を題名にする。長ければ切って「…」を付ける。
fn title(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= TITLE_CHARS {
        return line.to_string();
    }
    let head: String = line.chars().take(TITLE_CHARS - 1).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_is_the_first_line() {
        assert_eq!(title("一言\n詳しい話"), "一言");
        let long = "あ".repeat(101);
        assert_eq!(title(&long).chars().count(), TITLE_CHARS);
        assert!(title(&long).ends_with('…'));
    }
}
