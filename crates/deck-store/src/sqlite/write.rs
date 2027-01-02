//! 出来事を表に当てはめる。呼ぶ側がトランザクションを持つ。

use deck_api::{
    AgentSession, AgentSettings, ApprovalMode, AttentionAnswer, AttentionItem, AttentionResolved,
    AttentionStatus, BindingTarget, ChannelRef, ChoiceAnswer, ContentBlock, ConversationMessage,
    DeckEvent, DotApproval, IdeaIssueSetting, MergeQueueEntry, NewThread, Ownership, PrReview,
    ProgressReport, ProjectSummary, Rev, SettingsTarget, SourceStatus, ThreadPost, ThreadSession,
    TimelineEntry, Timestamp, Track, TrackItem, Truncation, TurnFinished, WorkBinding, WorkSummary,
};
use rusqlite::{Connection, OptionalExtension, named_params, params};

use super::value::{text, text_opt, work_columns};
use crate::StoreError;

/// 出来事1件を `rev` の版として記録し、今の状態に反映する。
///
/// `TimelineAppended` の `rev` と `at` は、出来事の中の値ではなく引数の値を保存する。
pub(super) fn apply(
    c: &Connection,
    rev: Rev,
    at: Timestamp,
    event: &DeckEvent,
) -> Result<(), StoreError> {
    let kind = match event {
        DeckEvent::ProjectUpdated(_) => "project_updated",
        DeckEvent::WorkUpdated(_) => "work_updated",
        DeckEvent::SessionUpdated(_) => "session_updated",
        DeckEvent::BindingAdded(_) => "binding_added",
        DeckEvent::BindingRemoved(_) => "binding_removed",
        DeckEvent::MessageAppended(_) => "message_appended",
        DeckEvent::TurnFinished(_) => "turn_finished",
        DeckEvent::AttentionOpened(_) => "attention_opened",
        DeckEvent::AttentionResolved(_) => "attention_resolved",
        DeckEvent::TimelineAppended(_) => "timeline_appended",
        DeckEvent::SourceUpdated(_) => "source_updated",
        DeckEvent::AgentSettingsUpdated(_) => "agent_settings_updated",
        DeckEvent::DotApprovalUpdated(_) => "dot_approval_updated",
        DeckEvent::ReportPosted(_) => "report_posted",
        DeckEvent::ThreadCreated(_) => "thread_created",
        DeckEvent::ThreadPostAdded(_) => "thread_post_added",
        DeckEvent::ThreadPostDraftUpdated(_) => "thread_post_draft_updated",
        DeckEvent::TrackUpdated(_) => "track_updated",
        DeckEvent::ThreadSessionStarted(_) => "thread_session_started",
        DeckEvent::IdeaIssueSettingUpdated(_) => "idea_issue_setting_updated",
        DeckEvent::MergeQueueUpdated(_) => "merge_queue_updated",
        DeckEvent::PrReviewUpdated(_) => "pr_review_updated",
        DeckEvent::MessageDelta(_) | DeckEvent::Gap(_) => return Err(StoreError::NotPersisted),
    };
    c.execute(
        "INSERT INTO events(rev, at, kind) VALUES (?1, ?2, ?3)",
        params![rev.0, at.unix_secs(), kind],
    )?;
    match event {
        DeckEvent::ProjectUpdated(project) => insert_project(c, rev, project),
        DeckEvent::WorkUpdated(work) => insert_work(c, rev, work),
        DeckEvent::SessionUpdated(session) => insert_session(c, rev, session),
        DeckEvent::BindingAdded(binding) => insert_binding(c, rev, binding, true),
        DeckEvent::BindingRemoved(binding) => insert_binding(c, rev, binding, false),
        DeckEvent::MessageAppended(message) => insert_message(c, rev, message),
        DeckEvent::TurnFinished(turn) => insert_turn(c, rev, turn),
        DeckEvent::AttentionOpened(item) => insert_attention(c, rev, item),
        DeckEvent::AttentionResolved(resolved) => resolve_attention(c, rev, resolved),
        DeckEvent::TimelineAppended(entry) => insert_timeline(c, rev, at, entry),
        DeckEvent::SourceUpdated(status) => insert_source_status(c, rev, status),
        DeckEvent::AgentSettingsUpdated(settings) => insert_agent_settings(c, rev, settings),
        DeckEvent::DotApprovalUpdated(approval) => insert_dot_approval(c, rev, approval),
        DeckEvent::ReportPosted(report) => insert_report(c, rev, report),
        DeckEvent::ThreadCreated(new_thread) => insert_thread(c, rev, new_thread),
        DeckEvent::ThreadPostAdded(post) => insert_thread_post(c, rev, post),
        DeckEvent::ThreadPostDraftUpdated(post) => upsert_draft(c, rev, post),
        DeckEvent::TrackUpdated(track) => insert_track(c, rev, track),
        DeckEvent::ThreadSessionStarted(started) => insert_thread_session(c, rev, started),
        DeckEvent::IdeaIssueSettingUpdated(setting) => insert_idea_issue_setting(c, rev, setting),
        DeckEvent::MergeQueueUpdated(entry) => insert_merge_queue_entry(c, rev, entry),
        DeckEvent::PrReviewUpdated(review) => insert_pr_review(c, rev, review),
        DeckEvent::MessageDelta(_) | DeckEvent::Gap(_) => Err(StoreError::NotPersisted),
    }
}

fn insert_project(c: &Connection, rev: Rev, project: &ProjectSummary) -> Result<(), StoreError> {
    c.execute(
        "INSERT INTO project_versions(rev, id, name, board_column, priority, updated_at, active,
             icon_version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            rev.0,
            project.id.0,
            project.name,
            text(&project.column)?,
            text_opt(project.priority.as_ref())?,
            project.updated_at.map(Timestamp::unix_secs),
            project.active,
            project.icon_version,
        ],
    )?;
    for (pos, tag) in project.tags.iter().enumerate() {
        c.execute(
            "INSERT INTO project_version_tags(rev, pos, tag) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, tag.0],
        )?;
    }
    for (pos, kind) in project.kinds.iter().enumerate() {
        c.execute(
            "INSERT INTO project_version_kinds(rev, pos, kind) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, text(kind)?],
        )?;
    }
    for (pos, repo) in project.repos.iter().enumerate() {
        c.execute(
            "INSERT INTO project_version_repos(rev, pos, owner, name) VALUES (?1, ?2, ?3, ?4)",
            params![rev.0, pos as i64, repo.owner, repo.name],
        )?;
    }
    c.execute(
        "INSERT INTO projects(id, rev) VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET rev = excluded.rev",
        params![project.id.0, rev.0],
    )?;
    Ok(())
}

fn insert_work(c: &Connection, rev: Rev, work: &WorkSummary) -> Result<(), StoreError> {
    let pr = work.pr.as_ref();
    let origin = pr.and_then(|p| p.origin.as_ref());
    let key = &work.work;
    c.execute(
        "INSERT INTO work_versions(rev, project, owner, repo, issue, title, board_column,
             priority, pr_number, pr_url, pr_state, pr_head_sha, updated_at, pr_ci,
             pr_author, pr_head_branch, pr_cross_repo, outside_author, triage, pr_ci_note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
             ?19, ?20)",
        params![
            rev.0,
            key.project.0,
            key.repo.owner,
            key.repo.name,
            key.issue.0,
            work.title,
            text(&work.column)?,
            text_opt(work.priority.as_ref())?,
            pr.map(|p| p.number),
            pr.map(|p| p.url.as_str()),
            text_opt(pr.map(|p| &p.state))?,
            pr.and_then(|p| p.head_sha.as_deref()),
            work.updated_at.map(Timestamp::unix_secs),
            text_opt(pr.and_then(|p| p.ci.as_ref()))?,
            origin.map(|o| o.author.as_str()),
            origin.map(|o| o.head_branch.as_str()),
            origin.map(|o| o.cross_repository),
            work.outside_author.as_deref(),
            work.triage
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|error| StoreError::Io(error.to_string()))?,
            pr.and_then(|p| p.ci_note.as_ref())
                .map(serde_json::to_string)
                .transpose()
                .map_err(|error| StoreError::Io(error.to_string()))?,
        ],
    )?;
    for (pos, tag) in work.tags.iter().enumerate() {
        c.execute(
            "INSERT INTO work_version_tags(rev, pos, tag) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, tag.0],
        )?;
    }
    c.execute(
        "INSERT INTO works(project, owner, repo, issue, rev) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(project, owner, repo, issue) DO UPDATE SET rev = excluded.rev",
        params![
            key.project.0,
            key.repo.owner,
            key.repo.name,
            key.issue.0,
            rev.0
        ],
    )?;
    Ok(())
}

fn insert_track(c: &Connection, rev: Rev, track: &Track) -> Result<(), StoreError> {
    let auto_start = track.auto_start.as_ref();
    let started = auto_start.and_then(|a| a.started.as_ref());
    c.execute(
        "INSERT INTO track_versions(rev, id, project, title, board_column, priority, created_at,
             updated_at, archived_at, auto_start, auto_start_prompt, auto_started_at,
             auto_started_session, auto_start_error, model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            rev.0,
            track.id.0,
            track.project.0,
            track.title,
            text(&track.column)?,
            text_opt(track.priority.as_ref())?,
            track.created_at.unix_secs(),
            track.updated_at.unix_secs(),
            track.archived_at.map(|at| at.unix_secs()),
            track.auto_start.is_some(),
            auto_start.and_then(|a| a.prompt.as_deref()),
            started.map(|s| s.at.unix_secs()),
            started
                .and_then(|s| s.session.as_ref())
                .map(|id| id.0.as_str()),
            started.and_then(|s| s.error.as_deref()),
            track.model.as_deref(),
        ],
    )?;
    for (pos, tag) in track.tags.iter().enumerate() {
        c.execute(
            "INSERT INTO track_version_tags(rev, pos, tag) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, tag.0],
        )?;
    }
    for (pos, before) in track.after.iter().enumerate() {
        c.execute(
            "INSERT INTO track_version_after(rev, pos, track) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, before.0],
        )?;
    }
    for (pos, lane) in track.lanes.iter().enumerate() {
        c.execute(
            "INSERT INTO track_version_lanes(rev, pos, lane) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, lane],
        )?;
    }
    for (pos, link) in track.links.iter().enumerate() {
        let (kind, github, path) = match &link.item {
            TrackItem::Issue(item) => ("issue", Some(item), None),
            TrackItem::Pr(item) => ("pr", Some(item), None),
            TrackItem::Doc(doc) => ("doc", None, Some(doc.path.as_str())),
        };
        c.execute(
            "INSERT INTO track_version_links(rev, pos, kind, origin, owner, repo, number, path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                rev.0,
                pos as i64,
                kind,
                text(&link.origin)?,
                github.map(|g| g.repo().owner.as_str()),
                github.map(|g| g.repo().name.as_str()),
                github.map(|g| g.number().0),
                path,
            ],
        )?;
    }
    c.execute(
        "INSERT INTO tracks(id, rev) VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET rev = excluded.rev",
        params![track.id.0, rev.0],
    )?;
    // （リポジトリ、番号）から Track を引く表を、この Track の分だけ作り直す。しまった Track は
    // 何も持たず、つないでいた Issue・PR をほかの Track に入れられるようにする。
    c.execute("DELETE FROM track_items WHERE track = ?1", [&track.id.0])?;
    if track.archived_at.is_some() {
        return Ok(());
    }
    for item in track.links.iter().filter_map(|link| link.item.github()) {
        let (owner, repo, number) = (&item.repo().owner, &item.repo().name, item.number().0);
        let holder: Option<String> = c
            .query_row(
                "SELECT track FROM track_items WHERE owner = ?1 AND repo = ?2 AND number = ?3",
                params![owner, repo, number],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(holder) = holder {
            return Err(StoreError::track_item_taken(item, &holder, &track.id));
        }
        c.execute(
            "INSERT INTO track_items(owner, repo, number, track) VALUES (?1, ?2, ?3, ?4)",
            params![owner, repo, number, track.id.0],
        )?;
    }
    Ok(())
}

fn insert_session(c: &Connection, rev: Rev, session: &AgentSession) -> Result<(), StoreError> {
    let (owned_pid, external_source) = match &session.ownership {
        Ownership::Owned(owned) => (Some(owned.pid), None),
        Ownership::External(external) => (None, Some(text(&external.source)?)),
    };
    let observed_at = session.observed.as_ref().map(|o| o.at.unix_secs());
    let observed_source = text_opt(session.observed.as_ref().map(|o| &o.source))?;
    let usage = session.usage.as_ref();
    c.execute(
        "INSERT INTO session_versions(rev, id, provider, role, owned_pid, external_source, state,
             observed_at, observed_source, freshness, host, cwd, name, model, permission_mode,
             cli_version, parent, input_tokens, output_tokens, cache_read_tokens, cost_usd,
             context_tokens, last_message_preview, effort)
         VALUES (:rev, :id, :provider, :role, :owned_pid, :external_source, :state,
             :observed_at, :observed_source, :freshness, :host, :cwd, :name, :model,
             :permission_mode, :cli_version, :parent, :input_tokens, :output_tokens,
             :cache_read_tokens, :cost_usd, :context_tokens, :last_message_preview, :effort)",
        named_params! {
            ":rev": rev.0,
            ":id": session.id.0,
            ":provider": text(&session.provider)?,
            ":role": text_opt(session.role.as_ref())?,
            ":owned_pid": owned_pid,
            ":external_source": external_source,
            ":state": text(&session.state)?,
            ":observed_at": observed_at,
            ":observed_source": observed_source,
            ":freshness": text(&session.freshness)?,
            ":host": session.host.0,
            ":cwd": session.cwd,
            ":name": session.name,
            ":model": session.model,
            ":effort": text_opt(session.effort.as_ref())?,
            ":permission_mode": session.permission_mode,
            ":cli_version": session.cli_version,
            ":parent": session.parent.as_ref().map(|p| p.0.as_str()),
            ":input_tokens": usage.map(|u| u.input_tokens),
            ":output_tokens": usage.map(|u| u.output_tokens),
            ":cache_read_tokens": usage.map(|u| u.cache_read_tokens),
            ":cost_usd": usage.map(|u| u.cost_usd),
            ":context_tokens": session.context_tokens,
            ":last_message_preview": session.last_message_preview,
        },
    )?;
    c.execute(
        "INSERT INTO sessions(id, rev, observed_at, observed_source) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET rev = excluded.rev, observed_at = excluded.observed_at,
             observed_source = excluded.observed_source",
        params![session.id.0, rev.0, observed_at, observed_source],
    )?;
    // 再起動のあとの扱い（#491）は、渡した扱いがそれまでの扱いと違い、古くないときだけ足す。ほかの版は前の
    // 扱いをそのまま読む（`read::restart_handling`）ので、扱いを決めたあとの版が値を渡さなくても消えず、
    // 前に読んだ古い扱いを渡しても巻き戻らない。
    if let Some(handling) = &session.restart_handling
        && super::read::restart_handling(c, &session.id, Rev(rev.0 - 1))?
            .is_none_or(|latest| &latest != handling && handling.at >= latest.at)
    {
        c.execute(
            "INSERT INTO session_restart_handlings(session, rev, at, action, reason)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                session.id.0,
                rev.0,
                handling.at.unix_secs(),
                text(&handling.action)?,
                handling.reason
            ],
        )?;
    }
    Ok(())
}

fn insert_binding(
    c: &Connection,
    rev: Rev,
    binding: &WorkBinding,
    added: bool,
) -> Result<(), StoreError> {
    let (kind, project, owner, repo, issue) = match &binding.target {
        BindingTarget::Project(id) => ("project", id.0.as_str(), "", "", 0),
        // Track の id は `project` の列に入れる（V11 の説明）。
        BindingTarget::Track(id) => ("track", id.0.as_str(), "", "", 0),
        BindingTarget::Work(work) => (
            "work",
            work.project.0.as_str(),
            work.repo.owner.as_str(),
            work.repo.name.as_str(),
            work.issue.0,
        ),
    };
    let values = params![rev.0, kind, project, owner, repo, issue, binding.session.0];
    c.execute(
        "INSERT INTO binding_events(rev, target_kind, project, owner, repo, issue, session)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        values,
    )?;
    if added {
        // 同じ紐づけをもう一度足しても、並び順は最初のままにする。
        c.execute(
            "INSERT OR IGNORE INTO bindings(rev, target_kind, project, owner, repo, issue, session)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            values,
        )?;
    } else {
        c.execute(
            "DELETE FROM bindings WHERE target_kind = ?1 AND project = ?2 AND owner = ?3
                 AND repo = ?4 AND issue = ?5 AND session = ?6",
            params![kind, project, owner, repo, issue, binding.session.0],
        )?;
    }
    Ok(())
}

fn insert_message(
    c: &Connection,
    rev: Rev,
    message: &ConversationMessage,
) -> Result<(), StoreError> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE session = ?1 AND seq = ?2)",
        params![message.session.0, message.seq],
        |row| row.get(0),
    )?;
    if exists {
        return Err(StoreError::Conflict(format!(
            "{} の seq {} はもうある",
            message.session, message.seq
        )));
    }
    c.execute(
        "INSERT INTO messages(rev, session, seq, role, at, turn_id, uuid, parent_uuid,
             parent_tool_use_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            rev.0,
            message.session.0,
            message.seq,
            text(&message.role)?,
            message.at.unix_secs(),
            message.turn_id.as_ref().map(|t| t.0.as_str()),
            message.uuid,
            message.parent_uuid,
            message.parent_tool_use_id,
        ],
    )?;
    for (pos, block) in message.blocks.iter().enumerate() {
        insert_block(c, rev, pos as i64, block)?;
    }
    Ok(())
}

#[derive(Default)]
struct BlockRow<'a> {
    kind: &'a str,
    block_id: Option<&'a str>,
    tool_use_id: Option<&'a str>,
    name: Option<&'a str>,
    text: Option<&'a str>,
    is_error: Option<bool>,
    truncation: Option<&'a Truncation>,
    attachment_bytes: Option<u32>,
    media_type: Option<&'a str>,
    omit_reason: Option<String>,
}

fn insert_block(
    c: &Connection,
    rev: Rev,
    pos: i64,
    block: &ContentBlock,
) -> Result<(), StoreError> {
    let row = match block {
        ContentBlock::Text(b) => BlockRow {
            kind: "text",
            text: Some(&b.text),
            ..Default::default()
        },
        ContentBlock::ToolUse(b) => BlockRow {
            kind: "tool_use",
            block_id: Some(&b.block_id.0),
            tool_use_id: Some(&b.tool_use_id),
            name: Some(&b.name),
            text: Some(&b.input_preview),
            truncation: b.truncation.as_ref(),
            ..Default::default()
        },
        ContentBlock::ToolResult(b) => BlockRow {
            kind: "tool_result",
            block_id: Some(&b.block_id.0),
            tool_use_id: Some(&b.tool_use_id),
            text: Some(&b.preview),
            is_error: Some(b.is_error),
            truncation: b.truncation.as_ref(),
            ..Default::default()
        },
        ContentBlock::Attachment(b) => BlockRow {
            kind: "attachment",
            block_id: Some(&b.block_id.0),
            media_type: Some(&b.media_type),
            attachment_bytes: Some(b.total_bytes),
            ..Default::default()
        },
        ContentBlock::Omitted(b) => BlockRow {
            kind: "omitted",
            block_id: b.block_id.as_ref().map(|id| id.0.as_str()),
            omit_reason: Some(text(&b.reason)?),
            ..Default::default()
        },
    };
    c.execute(
        "INSERT INTO message_blocks(rev, pos, kind, block_id, tool_use_id, name, text, is_error,
             shown_chars, total_bytes, media_type, omit_reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            rev.0,
            pos,
            row.kind,
            row.block_id,
            row.tool_use_id,
            row.name,
            row.text,
            row.is_error,
            row.truncation.map(|t| t.shown_chars),
            row.truncation
                .map(|t| t.total_bytes)
                .or(row.attachment_bytes),
            row.media_type,
            row.omit_reason,
        ],
    )?;
    Ok(())
}

fn insert_report(c: &Connection, rev: Rev, report: &ProgressReport) -> Result<(), StoreError> {
    let known: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM reports WHERE id = ?1)",
        [&report.id.0],
        |row| row.get(0),
    )?;
    if known {
        return Err(StoreError::Conflict(format!("{} はもうある", report.id)));
    }
    c.execute(
        "INSERT INTO reports(rev, id, project, title, summary, author, posted_at, media_kind,
             content_type, size_bytes, width, height)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            rev.0,
            report.id.0,
            report.project.0,
            report.title,
            report.summary,
            report.author,
            report.posted_at.unix_secs(),
            text(&report.media.kind)?,
            report.media.content_type,
            report.media.size_bytes,
            report.media.width,
            report.media.height,
        ],
    )?;
    for (pos, link) in report.links.iter().enumerate() {
        c.execute(
            "INSERT INTO report_links(rev, pos, kind, owner, repo, number)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                rev.0,
                pos as i64,
                text(&link.kind)?,
                link.repo.owner,
                link.repo.name,
                link.number
            ],
        )?;
    }
    Ok(())
}

fn insert_source_status(c: &Connection, rev: Rev, status: &SourceStatus) -> Result<(), StoreError> {
    c.execute(
        "INSERT INTO source_status_events(rev, source, state, last_success_at, message, held_writes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            rev.0,
            text(&status.source)?,
            text(&status.state)?,
            status.last_success_at.map(Timestamp::unix_secs),
            status.message,
            status.held_writes,
        ],
    )?;
    Ok(())
}

fn insert_agent_settings(
    c: &Connection,
    rev: Rev,
    settings: &AgentSettings,
) -> Result<(), StoreError> {
    let (kind, id) = match &settings.target {
        SettingsTarget::Project(id) => ("project", id.0.as_str()),
        SettingsTarget::Session(id) => ("session", id.0.as_str()),
    };
    c.execute(
        "INSERT INTO agent_settings_events(rev, target_kind, target_id, model, effort)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rev.0,
            kind,
            id,
            settings.model,
            text_opt(settings.effort.as_ref())?
        ],
    )?;
    if settings.is_empty() {
        c.execute(
            "DELETE FROM agent_settings WHERE target_kind = ?1 AND target_id = ?2",
            params![kind, id],
        )?;
    } else {
        c.execute(
            "INSERT INTO agent_settings(target_kind, target_id, rev) VALUES (?1, ?2, ?3)
             ON CONFLICT(target_kind, target_id) DO UPDATE SET rev = excluded.rev",
            params![kind, id, rev.0],
        )?;
    }
    Ok(())
}

fn insert_idea_issue_setting(
    c: &Connection,
    rev: Rev,
    setting: &IdeaIssueSetting,
) -> Result<(), StoreError> {
    c.execute(
        "INSERT INTO idea_issue_setting_events(rev, project, mode) VALUES (?1, ?2, ?3)",
        params![rev.0, setting.project.0, text(&setting.mode)?],
    )?;
    if setting.mode == ApprovalMode::Manual {
        c.execute(
            "DELETE FROM idea_issue_settings WHERE project = ?1",
            [&setting.project.0],
        )?;
    } else {
        c.execute(
            "INSERT INTO idea_issue_settings(project, rev) VALUES (?1, ?2)
             ON CONFLICT(project) DO UPDATE SET rev = excluded.rev",
            params![setting.project.0, rev.0],
        )?;
    }
    Ok(())
}

fn insert_merge_queue_entry(
    c: &Connection,
    rev: Rev,
    entry: &MergeQueueEntry,
) -> Result<(), StoreError> {
    let body = serde_json::to_string(entry).map_err(|error| StoreError::Io(error.to_string()))?;
    c.execute(
        "INSERT INTO merge_queue_versions(rev, id, body) VALUES (?1, ?2, ?3)",
        params![rev.0, entry.id.0, body],
    )?;
    c.execute(
        "INSERT INTO merge_queue(id, rev, first_rev) VALUES (?1, ?2, ?2)
         ON CONFLICT(id) DO UPDATE SET rev = excluded.rev",
        params![entry.id.0, rev.0],
    )?;
    Ok(())
}

fn insert_pr_review(c: &Connection, rev: Rev, review: &PrReview) -> Result<(), StoreError> {
    let body = serde_json::to_string(review).map_err(|error| StoreError::Io(error.to_string()))?;
    c.execute(
        "INSERT INTO pr_review_versions(rev, id, body) VALUES (?1, ?2, ?3)",
        params![rev.0, review.id.0, body],
    )?;
    c.execute(
        "INSERT INTO pr_reviews(id, rev, first_rev) VALUES (?1, ?2, ?2)
         ON CONFLICT(id) DO UPDATE SET rev = excluded.rev",
        params![review.id.0, rev.0],
    )?;
    Ok(())
}

fn insert_dot_approval(c: &Connection, rev: Rev, approval: &DotApproval) -> Result<(), StoreError> {
    let manual = serde_json::to_string(&approval.manual)
        .map_err(|error| StoreError::Io(error.to_string()))?;
    c.execute(
        "INSERT INTO dot_approval_events(rev, project, manual) VALUES (?1, ?2, ?3)",
        params![rev.0, approval.project.0, manual],
    )?;
    if approval.manual.is_empty() {
        c.execute(
            "DELETE FROM dot_approvals WHERE project = ?1",
            params![approval.project.0],
        )?;
    } else {
        c.execute(
            "INSERT INTO dot_approvals(project, rev) VALUES (?1, ?2)
             ON CONFLICT(project) DO UPDATE SET rev = excluded.rev",
            params![approval.project.0, rev.0],
        )?;
    }
    Ok(())
}

fn insert_turn(c: &Connection, rev: Rev, turn: &TurnFinished) -> Result<(), StoreError> {
    c.execute(
        "INSERT INTO turns_finished(rev, session, turn_id, is_error, stop_reason, duration_ms,
             input_tokens, output_tokens, cache_read_tokens, cost_usd, models)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            rev.0,
            turn.session.0,
            turn.turn_id.as_ref().map(|t| t.0.as_str()),
            turn.is_error,
            turn.stop_reason,
            turn.duration_ms,
            turn.usage.input_tokens,
            turn.usage.output_tokens,
            turn.usage.cache_read_tokens,
            turn.usage.cost_usd,
            models_json(&turn.models)?,
        ],
    )?;
    Ok(())
}

/// `turns_finished.models` の値。分からない（空）なら NULL。
fn models_json(models: &[String]) -> Result<Option<String>, StoreError> {
    if models.is_empty() {
        return Ok(None);
    }
    let text = serde_json::to_string(models).map_err(|error| StoreError::Io(error.to_string()))?;
    Ok(Some(text))
}

fn insert_answer(
    c: &Connection,
    rev: Rev,
    answer: Option<&AttentionAnswer>,
) -> Result<(), StoreError> {
    let Some(answer) = answer else {
        return Ok(());
    };
    let edited_allow;
    let (kind, body, remember, indexes) = match answer {
        // 修正して選んだ・許可したときの中身は、種類と列を増やさずに `text` に入れる（前の版は
        // `choice`・`allow` の `text` を読まないので、修正のない答えとして読める）。
        AttentionAnswer::Choice(a) => ("choice", a.edits.as_deref(), None, a.indexes.as_slice()),
        AttentionAnswer::Text(a) => ("text", Some(a.text.as_str()), None, &[][..]),
        AttentionAnswer::Allow(a) => {
            // 直した入力の段階が見せた入力と違えば、段階を1行目に置く（直した入力は JSON のオブジェクトで
            // `{` から始まるので、読むときに見分けられる）。
            edited_allow = match (&a.edited_input, a.edited_risk) {
                (Some(input), Some(risk)) => Some(format!("{}\n{input}", text(&risk)?)),
                (input, _) => input.clone(),
            };
            ("allow", edited_allow.as_deref(), Some(a.remember), &[][..])
        }
        AttentionAnswer::Deny(a) => ("deny", Some(a.message.as_str()), None, &[][..]),
        AttentionAnswer::Dismiss(a) => ("dismiss", a.reason.as_deref(), None, &[][..]),
    };
    c.execute(
        "INSERT INTO answers(rev, kind, text, remember) VALUES (?1, ?2, ?3, ?4)",
        params![rev.0, kind, body, remember],
    )?;
    // 理由のある答えにだけ書く（#203）。理由のないものは NULL のままで、列のない旧い版の保存先（旧版の挙動を
    // 確かめる試験）にも書ける。
    if let AttentionAnswer::Choice(ChoiceAnswer {
        reason: Some(reason),
        ..
    }) = answer
    {
        c.execute(
            "UPDATE answers SET reason = ?2 WHERE rev = ?1",
            params![rev.0, reason],
        )?;
    }
    for (pos, choice) in indexes.iter().enumerate() {
        c.execute(
            "INSERT INTO answer_indexes(rev, pos, choice) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, choice],
        )?;
    }
    Ok(())
}

fn insert_attention(c: &Connection, rev: Rev, item: &AttentionItem) -> Result<(), StoreError> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM attention WHERE id = ?1)",
        [&item.id.0],
        |row| row.get(0),
    )?;
    if exists {
        return Err(StoreError::Conflict(format!("{} はもうある", item.id)));
    }
    let (work_project, work_owner, work_repo, work_issue) = work_columns(item.work.as_ref());
    let permission = item.permission.as_ref();
    let truncation = permission.and_then(|p| p.truncation.as_ref());
    c.execute(
        "INSERT INTO attention(id, rev, kind, status, ask, multi_select, recommended,
             work_project, work_owner, work_repo, work_issue, session, permission_request_id,
             permission_tool_name, permission_tool_use_id, permission_input_preview,
             permission_shown_chars, permission_total_bytes, permission_blocked_path,
             permission_block_id, created_at, resolved_at, deadline, on_timeout, premise,
             replaces, risk, by_policy, reversibility, reversal_how, reversal_until)
         VALUES (:id, :rev, :kind, :status, :ask, :multi_select, :recommended,
             :work_project, :work_owner, :work_repo, :work_issue, :session, :request_id,
             :tool_name, :tool_use_id, :input_preview, :shown_chars, :total_bytes,
             :blocked_path, :block_id, :created_at, :resolved_at, :deadline, :on_timeout,
             :premise, :replaces, :risk, :by_policy, :reversibility, :reversal_how,
             :reversal_until)",
        named_params! {
            ":id": item.id.0,
            ":rev": rev.0,
            ":kind": text(&item.kind)?,
            ":status": text(&item.status)?,
            ":ask": item.ask,
            ":multi_select": item.multi_select,
            ":recommended": item.recommended,
            ":work_project": work_project,
            ":work_owner": work_owner,
            ":work_repo": work_repo,
            ":work_issue": work_issue,
            ":session": item.session.as_ref().map(|s| s.0.as_str()),
            ":request_id": permission.map(|p| p.request_id.as_str()),
            ":tool_name": permission.map(|p| p.tool_name.as_str()),
            ":tool_use_id": permission.and_then(|p| p.tool_use_id.as_deref()),
            ":input_preview": permission.map(|p| p.input_preview.as_str()),
            ":shown_chars": truncation.map(|t| t.shown_chars),
            ":total_bytes": truncation.map(|t| t.total_bytes),
            ":blocked_path": permission.and_then(|p| p.blocked_path.as_deref()),
            ":block_id": permission.and_then(|p| p.block_id.as_ref()).map(|b| b.0.as_str()),
            ":created_at": item.created_at.unix_secs(),
            ":resolved_at": item.resolved_at.map(Timestamp::unix_secs),
            ":deadline": item.deadline.map(Timestamp::unix_secs),
            ":on_timeout": text(&item.on_timeout)?,
            ":premise": item.premise,
            ":replaces": item.replaces.as_ref().map(|r| r.0.as_str()),
            ":risk": text_opt(item.risk.as_ref())?,
            ":by_policy": item.by_policy,
            ":reversibility": text_opt(item.reversal.as_ref().map(|r| &r.reversibility))?,
            ":reversal_how": item.reversal.as_ref().and_then(|r| r.how.as_deref()),
            ":reversal_until": item
                .reversal
                .as_ref()
                .and_then(|r| r.until)
                .map(Timestamp::unix_secs),
        },
    )?;
    // 印のある質問だけに書く（#829）。印のないものは NULL のままで、列のない旧い版の保存先（旧版の挙動を
    // 確かめる試験）にも書ける。
    if item.high_impact.is_some() {
        c.execute(
            "UPDATE attention SET high_impact = ?2 WHERE rev = ?1",
            params![rev.0, item.high_impact],
        )?;
    }
    // 提案の判断待ちにだけ、中身を JSON の本文で書く（#203）。ほかは NULL のまま。
    if let Some(suggestion) = &item.suggestion {
        let body = serde_json::to_string(suggestion)
            .map_err(|error| StoreError::Io(format!("提案を保存できない: {error}")))?;
        c.execute(
            "UPDATE attention SET suggestion = ?2 WHERE rev = ?1",
            params![rev.0, body],
        )?;
    }
    for (pos, label) in item.options.iter().enumerate() {
        c.execute(
            "INSERT INTO attention_options(rev, pos, label) VALUES (?1, ?2, ?3)",
            params![rev.0, pos as i64, label],
        )?;
    }
    insert_answer(c, rev, item.answer.as_ref())
}

fn resolve_attention(
    c: &Connection,
    rev: Rev,
    resolved: &AttentionResolved,
) -> Result<(), StoreError> {
    let status: String = c
        .query_row(
            "SELECT coalesce(r.status, a.status) FROM attention a
             LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
             WHERE a.id = ?1",
            [&resolved.id.0],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(StoreError::NotFound)?;
    if status != text(&AttentionStatus::Open)? {
        return Err(StoreError::Conflict(format!(
            "{} はもう閉じている",
            resolved.id
        )));
    }
    if resolved.status == AttentionStatus::Answered {
        let record = super::approvals::record(c, &resolved.id)?;
        crate::approvals::check_resolved(resolved, record.as_ref())?;
    }
    c.execute(
        "INSERT INTO attention_resolutions(rev, id, status, resolved_at, resolution)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rev.0,
            resolved.id.0,
            text(&resolved.status)?,
            resolved.resolved_at.unix_secs(),
            text_opt(resolved.resolution.as_ref())?,
        ],
    )?;
    insert_answer(c, rev, resolved.answer.as_ref())?;
    c.execute(
        "UPDATE attention SET resolution_rev = ?1 WHERE id = ?2",
        params![rev.0, resolved.id.0],
    )?;
    Ok(())
}

fn insert_timeline(
    c: &Connection,
    rev: Rev,
    at: Timestamp,
    entry: &TimelineEntry,
) -> Result<(), StoreError> {
    let (work_project, work_owner, work_repo, work_issue) = work_columns(entry.work.as_ref());
    c.execute(
        "INSERT INTO timeline(rev, at, kind, summary, work_project, work_owner, work_repo,
             work_issue, session)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            rev.0,
            at.unix_secs(),
            text(&entry.kind)?,
            entry.summary,
            work_project,
            work_owner,
            work_repo,
            work_issue,
            entry.session.as_ref().map(|s| s.0.as_str()),
        ],
    )?;
    Ok(())
}

fn insert_thread_post_row(
    c: &Connection,
    event_rev: Rev,
    post: &ThreadPost,
) -> Result<(), StoreError> {
    let (media_kind, content_type, size_bytes, width, height) = match &post.media {
        Some(m) => (
            Some(text(&m.kind)?),
            Some(m.content_type.as_str()),
            Some(m.size_bytes),
            Some(m.width),
            Some(m.height),
        ),
        None => (None, None, None, None, None),
    };
    c.execute(
        "INSERT INTO thread_posts(id, event_rev, thread, pos, body, author, media_kind,
             content_type, size_bytes, width, height, posted_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            post.id.0,
            event_rev.0,
            post.thread.0,
            post.pos,
            post.body,
            post.author,
            media_kind,
            content_type,
            size_bytes,
            width,
            height,
            post.posted_at.unix_secs(),
        ],
    )?;
    Ok(())
}

fn insert_thread(c: &Connection, rev: Rev, new_thread: &NewThread) -> Result<(), StoreError> {
    let known: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE id = ?1)",
        [&new_thread.thread.0],
        |row| row.get(0),
    )?;
    if known {
        return Err(StoreError::Conflict(format!(
            "{} はもうある",
            new_thread.thread
        )));
    }
    let anchor = new_thread.full_anchor();
    let track = match &anchor.channel {
        ChannelRef::Project(_) => None,
        ChannelRef::Track(track) => Some(track.0.as_str()),
    };
    c.execute(
        "INSERT INTO threads(id, created_rev, project, title, created_at, track,
             origin_session, origin_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            new_thread.thread.0,
            rev.0,
            new_thread.project.0,
            new_thread.title,
            new_thread.created_at.unix_secs(),
            track,
            anchor.message.as_ref().map(|m| m.session.0.as_str()),
            anchor.message.as_ref().map(|m| m.seq),
        ],
    )?;
    insert_thread_post_row(c, rev, &new_thread.first_post)
}

fn insert_thread_post(c: &Connection, rev: Rev, post: &ThreadPost) -> Result<(), StoreError> {
    let known: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE id = ?1)",
        [&post.thread.0],
        |row| row.get(0),
    )?;
    if !known {
        return Err(StoreError::NotFound);
    }
    insert_thread_post_row(c, rev, post)
}

/// スレッドのセッションは1度だけ決める。
fn insert_thread_session(
    c: &Connection,
    rev: Rev,
    started: &ThreadSession,
) -> Result<(), StoreError> {
    let (known, set): (bool, bool) = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE id = ?1),
                EXISTS(SELECT 1 FROM thread_sessions WHERE thread = ?1)",
        [&started.thread.0],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !known {
        return Err(StoreError::NotFound);
    }
    if set {
        return Err(StoreError::Conflict(format!(
            "{} のセッションはもうある",
            started.thread
        )));
    }
    c.execute(
        "INSERT INTO thread_sessions(event_rev, thread, session) VALUES (?1, ?2, ?3)",
        params![rev.0, started.thread.0, started.session.0],
    )?;
    Ok(())
}

fn upsert_draft(c: &Connection, rev: Rev, post: &ThreadPost) -> Result<(), StoreError> {
    let Some(draft) = &post.draft else {
        return Err(StoreError::Io(
            "ThreadPostDraftUpdated の投稿に draft がない".into(),
        ));
    };
    let known: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_posts WHERE id = ?1)",
        [&post.id.0],
        |row| row.get(0),
    )?;
    if !known {
        return Err(StoreError::NotFound);
    }
    c.execute(
        "INSERT INTO thread_post_drafts(event_rev, post_id, text, state, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rev.0,
            post.id.0,
            draft.text,
            text(&draft.state)?,
            draft.updated_at.unix_secs(),
        ],
    )?;
    Ok(())
}
