//! 表から API の型を組み立てる。

use std::collections::HashMap;

use deck_api::{
    AgentSession, AgentSettings, AllowAnswer, AttachmentBlock, AttentionAnswer, AttentionId,
    AttentionItem, AttentionResolved, AutoStart, AutoStarted, BindingTarget, BlockId, ChannelRef,
    ChoiceAnswer, CiNote, ContentBlock, ConversationMessage, DeckEvent, DenyAnswer, DismissAnswer,
    DocItem, DotApproval, ExternalSession, HostId, IdeaIssueSetting, IdeaTriage, IssueNumber,
    MergeQueueEntry, MessageRef, NewThread, OmittedBlock, OwnedProcess, Ownership,
    PermissionRequest, PostDraft, PrOrigin, PrRef, PrReview, ProgressReport, ProjectId,
    ProjectKind, ProjectSummary, RepoRef, ReportId, ReportLink, ReportMedia, RestartHandling, Rev,
    ReversalPlan, Reversibility, SessionId, SessionObservation, SettingsTarget, SourceStatus, Tag,
    TextAnswer, TextBlock, ThreadAnchor, ThreadId, ThreadListItem, ThreadPage, ThreadPost,
    ThreadPostId, ThreadSession, TimelineEntry, ToolResultBlock, ToolUseBlock, Track, TrackId,
    TrackItem, TrackLink, Truncation, TurnFinished, TurnId, Usage, WorkBinding, WorkRef,
    WorkSummary, derived_hue, project_tone,
};
use rusqlite::types::FromSql;
use rusqlite::{Connection, OptionalExtension, Params, Row};

use super::value::{
    parse, parse_known, parse_opt, read_github, read_usage, read_work, time, time_opt,
};
use crate::StoreError;

/// 1行を読む。行がなければ `NotFound`。
fn one<T>(
    c: &Connection,
    sql: &str,
    params: impl Params,
    read: impl FnOnce(&Row<'_>) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let mut statement = c.prepare_cached(sql)?;
    let mut rows = statement.query(params)?;
    let row = rows.next()?.ok_or(StoreError::NotFound)?;
    read(row)
}

pub(super) fn many<T>(
    c: &Connection,
    sql: &str,
    params: impl Params,
    mut read: impl FnMut(&Row<'_>) -> Result<T, StoreError>,
) -> Result<Vec<T>, StoreError> {
    let mut statement = c.prepare_cached(sql)?;
    let mut rows = statement.query(params)?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        values.push(read(row)?);
    }
    Ok(values)
}

/// 今の版番号。最後の出来事の rev と、復元で上げた下限の大きいほう。
pub(crate) fn current_rev(c: &Connection) -> Result<Rev, StoreError> {
    one(
        c,
        "SELECT max(coalesce((SELECT max(rev) FROM events), 0),
                    coalesce((SELECT max(floor) FROM restores), 0))",
        [],
        |row| Ok(Rev(row.get(0)?)),
    )
}

/// 最後の復元で決めた rev の下限。復元していなければ 0。
pub(super) fn restore_floor(c: &Connection) -> Result<Rev, StoreError> {
    one(
        c,
        "SELECT coalesce(max(floor), 0) FROM restores",
        [],
        |row| Ok(Rev(row.get(0)?)),
    )
}

/// `kind` の出来事の中身を読む。
pub(super) fn event(c: &Connection, rev: Rev, kind: &str) -> Result<DeckEvent, StoreError> {
    Ok(match kind {
        "project_updated" => DeckEvent::ProjectUpdated(project(c, rev)?),
        "work_updated" => DeckEvent::WorkUpdated(work(c, rev)?),
        "session_updated" => DeckEvent::SessionUpdated(session(c, rev)?),
        "binding_added" => DeckEvent::BindingAdded(binding_event(c, rev)?),
        "binding_removed" => DeckEvent::BindingRemoved(binding_event(c, rev)?),
        "message_appended" => DeckEvent::MessageAppended(message(c, rev)?),
        "turn_finished" => DeckEvent::TurnFinished(turn(c, rev)?),
        "attention_opened" => DeckEvent::AttentionOpened(opened_attention(c, rev)?),
        "attention_resolved" => DeckEvent::AttentionResolved(resolution(c, rev)?),
        "timeline_appended" => DeckEvent::TimelineAppended(timeline_entry(c, rev)?),
        "source_updated" => DeckEvent::SourceUpdated(source_status(c, rev)?),
        "agent_settings_updated" => DeckEvent::AgentSettingsUpdated(agent_settings(c, rev)?),
        "dot_approval_updated" => DeckEvent::DotApprovalUpdated(dot_approval(c, rev)?),
        "report_posted" => DeckEvent::ReportPosted(report(c, rev)?),
        "thread_created" => DeckEvent::ThreadCreated(thread_created(c, rev)?),
        "thread_post_added" => DeckEvent::ThreadPostAdded(thread_post_by_rev(c, rev)?),
        "thread_post_draft_updated" => {
            DeckEvent::ThreadPostDraftUpdated(thread_post_by_draft_rev(c, rev)?)
        }
        "track_updated" => DeckEvent::TrackUpdated(track(c, rev)?),
        "thread_session_started" => {
            DeckEvent::ThreadSessionStarted(thread_session_started(c, rev)?)
        }
        "idea_issue_setting_updated" => {
            DeckEvent::IdeaIssueSettingUpdated(idea_issue_setting(c, rev)?)
        }
        "merge_queue_updated" => DeckEvent::MergeQueueUpdated(merge_queue_entry(c, rev)?),
        "pr_review_updated" => DeckEvent::PrReviewUpdated(pr_review(c, rev)?),
        other => return Err(StoreError::Io(format!("知らない出来事の種類: {other}"))),
    })
}

fn tags(c: &Connection, sql: &str, rev: Rev) -> Result<Vec<Tag>, StoreError> {
    many(c, sql, [rev.0], |row| Ok(Tag(row.get(0)?)))
}

pub(super) fn project(c: &Connection, rev: Rev) -> Result<ProjectSummary, StoreError> {
    let tags = tags(
        c,
        "SELECT tag FROM project_version_tags WHERE rev = ?1 ORDER BY pos",
        rev,
    )?;
    let kinds: Vec<ProjectKind> = many(
        c,
        "SELECT kind FROM project_version_kinds WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| parse(row.get(0)?),
    )?;
    let tone = project_tone(&kinds);
    let repos = many(
        c,
        "SELECT owner, name FROM project_version_repos WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| {
            Ok(RepoRef {
                owner: row.get("owner")?,
                name: row.get("name")?,
            })
        },
    )?;
    one(
        c,
        "SELECT * FROM project_versions WHERE rev = ?1",
        [rev.0],
        |row| {
            let id = ProjectId(row.get("id")?);
            Ok(ProjectSummary {
                // 色相は保存しない（#172）。種類の色と同じく、読むときに決める。
                hue: Some(derived_hue(&id)),
                id,
                name: row.get("name")?,
                column: parse(row.get("board_column")?)?,
                active: row.get("active")?,
                icon_version: row.get("icon_version")?,
                priority: parse_opt(row.get("priority")?)?,
                tags,
                kinds,
                tone,
                repos,
                updated_at: time_opt(row.get("updated_at")?)?,
            })
        },
    )
}

/// 作業の PR の出どころ。3つの列がそろっているときだけ持つ（前の版が書いた行は NULL）。
fn pr_origin(row: &Row<'_>) -> rusqlite::Result<Option<PrOrigin>> {
    let author: Option<String> = row.get("pr_author")?;
    let head_branch: Option<String> = row.get("pr_head_branch")?;
    let cross_repository: Option<bool> = row.get("pr_cross_repo")?;
    Ok(match (author, head_branch, cross_repository) {
        (Some(author), Some(head_branch), Some(cross_repository)) => Some(PrOrigin {
            author,
            head_branch,
            cross_repository,
        }),
        _ => None,
    })
}

/// 作業の精査と保留（JSON）。読めない形（あとの版が形を変えたなど）は、次の取得で埋まるので無しにする。
fn triage(row: &Row<'_>) -> rusqlite::Result<Option<IdeaTriage>> {
    let text: Option<String> = row.get("triage")?;
    Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
}

/// 作業の PR の CI の注記（JSON）。読めない形は、次の取得で埋まるので無しにする。
fn ci_note(row: &Row<'_>) -> rusqlite::Result<Option<CiNote>> {
    let text: Option<String> = row.get("pr_ci_note")?;
    Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
}

pub(super) fn work(c: &Connection, rev: Rev) -> Result<WorkSummary, StoreError> {
    let tags = tags(
        c,
        "SELECT tag FROM work_version_tags WHERE rev = ?1 ORDER BY pos",
        rev,
    )?;
    one(
        c,
        "SELECT * FROM work_versions WHERE rev = ?1",
        [rev.0],
        |row| {
            let pr = match row.get::<_, Option<u32>>("pr_number")? {
                Some(number) => Some(PrRef {
                    number,
                    url: row.get("pr_url")?,
                    state: parse(row.get("pr_state")?)?,
                    head_sha: row.get("pr_head_sha")?,
                    ci: parse_opt(row.get("pr_ci")?)?,
                    ci_note: ci_note(row)?,
                    origin: pr_origin(row)?,
                }),
                None => None,
            };
            Ok(WorkSummary {
                outside_author: row.get("outside_author")?,
                triage: triage(row)?,
                work: WorkRef {
                    project: ProjectId(row.get("project")?),
                    repo: RepoRef {
                        owner: row.get("owner")?,
                        name: row.get("repo")?,
                    },
                    issue: IssueNumber(row.get("issue")?),
                },
                title: row.get("title")?,
                column: parse(row.get("board_column")?)?,
                priority: parse_opt(row.get("priority")?)?,
                tags,
                pr,
                updated_at: time_opt(row.get("updated_at")?)?,
            })
        },
    )
}

pub(super) fn track(c: &Connection, rev: Rev) -> Result<Track, StoreError> {
    let tags = tags(
        c,
        "SELECT tag FROM track_version_tags WHERE rev = ?1 ORDER BY pos",
        rev,
    )?;
    let links = many(
        c,
        "SELECT * FROM track_version_links WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| {
            let kind: String = row.get("kind")?;
            let item = match kind.as_str() {
                "issue" => TrackItem::Issue(read_github(row)?),
                "pr" => TrackItem::Pr(read_github(row)?),
                "doc" => TrackItem::Doc(DocItem {
                    path: row.get("path")?,
                }),
                other => return Err(StoreError::Io(format!("知らない Track の中身: {other}"))),
            };
            Ok(TrackLink {
                item,
                origin: parse(row.get("origin")?)?,
            })
        },
    )?;
    let after = many(
        c,
        "SELECT track FROM track_version_after WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| Ok(TrackId(row.get("track")?)),
    )?;
    let lanes = many(
        c,
        "SELECT lane FROM track_version_lanes WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| row.get::<_, String>("lane").map_err(Into::into),
    )?;
    one(
        c,
        "SELECT * FROM track_versions WHERE rev = ?1",
        [rev.0],
        |row| {
            let auto_start = if row.get::<_, bool>("auto_start")? {
                let started = match time_opt(row.get("auto_started_at")?)? {
                    Some(at) => Some(AutoStarted {
                        at,
                        session: row
                            .get::<_, Option<String>>("auto_started_session")?
                            .map(SessionId),
                        error: row.get("auto_start_error")?,
                    }),
                    None => None,
                };
                Some(AutoStart {
                    prompt: row.get("auto_start_prompt")?,
                    started,
                })
            } else {
                None
            };
            Ok(Track {
                id: TrackId(row.get("id")?),
                project: ProjectId(row.get("project")?),
                title: row.get("title")?,
                column: parse(row.get("board_column")?)?,
                priority: parse_opt(row.get("priority")?)?,
                tags,
                links,
                created_at: time(row.get("created_at")?)?,
                updated_at: time(row.get("updated_at")?)?,
                archived_at: time_opt(row.get("archived_at")?)?,
                after,
                auto_start,
                lanes,
                model: row.get("model")?,
            })
        },
    )
}

fn observation(row: &Row<'_>) -> Result<Option<SessionObservation>, StoreError> {
    let Some(at) = row.get::<_, Option<i64>>("observed_at")? else {
        return Ok(None);
    };
    Ok(Some(SessionObservation {
        at: time(at)?,
        source: parse(row.get("observed_source")?)?,
    }))
}

/// 出来事の時点のセッション。
pub(super) fn session(c: &Connection, rev: Rev) -> Result<AgentSession, StoreError> {
    let mut session = session_version(c, rev)?;
    session.restart_handling = restart_handling(c, &session.id, rev)?;
    Ok(session)
}

/// セッションの版 `rev` の列だけ（再起動のあとの扱いは埋めない）。
pub(super) fn session_version(c: &Connection, rev: Rev) -> Result<AgentSession, StoreError> {
    one(
        c,
        "SELECT * FROM session_versions WHERE rev = ?1",
        [rev.0],
        |row| {
            let ownership = match row.get::<_, Option<u32>>("owned_pid")? {
                Some(pid) => Ownership::Owned(OwnedProcess { pid }),
                None => Ownership::External(ExternalSession {
                    source: parse(row.get("external_source")?)?,
                }),
            };
            Ok(AgentSession {
                id: SessionId(row.get("id")?),
                provider: parse(row.get("provider")?)?,
                role: parse_opt(row.get("role")?)?,
                ownership,
                state: parse(row.get("state")?)?,
                observed: observation(row)?,
                freshness: parse(row.get("freshness")?)?,
                host: HostId(row.get("host")?),
                cwd: row.get("cwd")?,
                name: row.get("name")?,
                model: row.get("model")?,
                effort: parse_opt(row.get("effort")?)?,
                permission_mode: row.get("permission_mode")?,
                cli_version: row.get("cli_version")?,
                parent: row.get::<_, Option<String>>("parent")?.map(SessionId),
                usage: read_usage(row)?,
                context_tokens: row.get("context_tokens")?,
                last_message_preview: row.get("last_message_preview")?,
                started_at: None,
                restart_handling: None,
                paused_for_update: None,
                paused_hold: None,
            })
        },
    )
}

/// `session` の版 `rev` の時点で、いちばん新しい再起動のあとの扱い（#491）。知らない扱い（後の版が
/// 足したもの）は、状態全体を読めなくせず、扱いなしとして読む。
pub(super) fn restart_handling(
    c: &Connection,
    session: &SessionId,
    rev: Rev,
) -> Result<Option<RestartHandling>, StoreError> {
    let row = c
        .prepare_cached(
            "SELECT at, action, reason FROM session_restart_handlings
             WHERE session = ?1 AND rev <= ?2 ORDER BY rev DESC LIMIT 1",
        )?
        .query_row((session.0.as_str(), rev.0), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    row.map(|(at, action, reason)| handling_of(at, action, reason))
        .transpose()
        .map(Option::flatten)
}

fn handling_of(
    at: i64,
    action: String,
    reason: String,
) -> Result<Option<RestartHandling>, StoreError> {
    let Some(action) = parse_known(Some(action)) else {
        return Ok(None);
    };
    Ok(Some(RestartHandling {
        at: time(at)?,
        action,
        reason,
    }))
}

/// セッションごとのいちばん新しい再起動のあとの扱い。今の状態を読むときに、セッションごとに問い合わせず
/// 1回で読む（今の版より後の行はないので、版で絞らない）。
fn latest_restart_handlings(
    c: &Connection,
) -> Result<HashMap<SessionId, RestartHandling>, StoreError> {
    let rows = many(
        c,
        "SELECT h.session, h.at, h.action, h.reason FROM session_restart_handlings h
         WHERE h.rev = (SELECT max(rev) FROM session_restart_handlings WHERE session = h.session)",
        [],
        |row| {
            Ok((
                SessionId(row.get(0)?),
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    )?;
    let mut latest = HashMap::new();
    for (session, at, action, reason) in rows {
        if let Some(handling) = handling_of(at, action, reason)? {
            latest.insert(session, handling);
        }
    }
    Ok(latest)
}

/// 今のセッション。観測の時刻は `observe` で書き換えた値にする。
pub(super) fn current_sessions(
    c: &Connection,
    versions: impl FnOnce(Vec<Rev>) -> Result<Vec<AgentSession>, StoreError>,
) -> Result<Vec<AgentSession>, StoreError> {
    let current = many(
        c,
        "SELECT rev, observed_at, observed_source FROM sessions ORDER BY rev",
        [],
        |row| Ok((Rev(row.get("rev")?), observation(row)?)),
    )?;
    let (revs, observed): (Vec<_>, Vec<_>) = current.into_iter().unzip();
    let mut handlings = latest_restart_handlings(c)?;
    let mut sessions = versions(revs)?;
    for (session, observed) in sessions.iter_mut().zip(observed) {
        session.observed = observed;
        session.restart_handling = handlings.remove(&session.id);
    }
    Ok(sessions)
}

/// セッションの今の行（[`current_sessions`] の1件分）。知らないセッションなら `None`。
pub(super) fn current_session(
    c: &Connection,
    id: &SessionId,
) -> Result<Option<AgentSession>, StoreError> {
    let current = many(
        c,
        "SELECT rev, observed_at, observed_source FROM sessions WHERE id = ?1",
        [&id.0],
        |row| Ok((Rev(row.get("rev")?), observation(row)?)),
    )?;
    current
        .into_iter()
        .next()
        .map(|(rev, observed)| {
            Ok(AgentSession {
                observed,
                ..session(c, rev)?
            })
        })
        .transpose()
}

/// [`crate::DeckStore::session_start`]。同じ時点の内容を読むように、1つの文で聞く。
pub(super) fn session_start(
    c: &Connection,
    id: &SessionId,
) -> Result<crate::SessionStart, StoreError> {
    one(
        c,
        "SELECT (SELECT v.role FROM sessions s JOIN session_versions v ON v.rev = s.rev
                 WHERE s.id = ?1) AS role,
                EXISTS (SELECT 1 FROM tracks t JOIN track_versions v ON v.rev = t.rev
                        WHERE v.archived_at IS NULL AND v.auto_start
                          AND v.auto_started_at IS NOT NULL
                          AND v.auto_started_session = ?1) AS auto_started",
        [&id.0],
        |row| {
            Ok(crate::SessionStart {
                role: parse_opt(row.get("role")?)?,
                auto_started: row.get("auto_started")?,
            })
        },
    )
}

pub(super) fn binding(row: &Row<'_>) -> Result<WorkBinding, StoreError> {
    let kind: String = row.get("target_kind")?;
    let project = ProjectId(row.get("project")?);
    let target = match kind.as_str() {
        "project" => BindingTarget::Project(project),
        "track" => BindingTarget::Track(TrackId(project.0)),
        "work" => BindingTarget::Work(WorkRef {
            project,
            repo: RepoRef {
                owner: row.get("owner")?,
                name: row.get("repo")?,
            },
            issue: IssueNumber(row.get("issue")?),
        }),
        other => return Err(StoreError::Io(format!("知らない紐づけ先: {other}"))),
    };
    Ok(WorkBinding {
        target,
        session: SessionId(row.get("session")?),
    })
}

fn binding_event(c: &Connection, rev: Rev) -> Result<WorkBinding, StoreError> {
    one(
        c,
        "SELECT * FROM binding_events WHERE rev = ?1",
        [rev.0],
        binding,
    )
}

fn truncation(row: &Row<'_>, shown: &str, total: &str) -> Result<Option<Truncation>, StoreError> {
    let Some(shown_chars) = row.get::<_, Option<u32>>(shown)? else {
        return Ok(None);
    };
    Ok(Some(Truncation {
        shown_chars,
        total_bytes: row.get(total)?,
    }))
}

fn block(row: &Row<'_>) -> Result<ContentBlock, StoreError> {
    let kind: String = row.get("kind")?;
    Ok(match kind.as_str() {
        "text" => ContentBlock::Text(TextBlock {
            text: row.get("text")?,
        }),
        "tool_use" => ContentBlock::ToolUse(ToolUseBlock {
            block_id: BlockId(row.get("block_id")?),
            tool_use_id: row.get("tool_use_id")?,
            name: row.get("name")?,
            input_preview: row.get("text")?,
            truncation: truncation(row, "shown_chars", "total_bytes")?,
        }),
        "tool_result" => ContentBlock::ToolResult(ToolResultBlock {
            block_id: BlockId(row.get("block_id")?),
            tool_use_id: row.get("tool_use_id")?,
            is_error: row.get("is_error")?,
            preview: row.get("text")?,
            truncation: truncation(row, "shown_chars", "total_bytes")?,
        }),
        "attachment" => ContentBlock::Attachment(AttachmentBlock {
            block_id: BlockId(row.get("block_id")?),
            media_type: row.get("media_type")?,
            total_bytes: row.get("total_bytes")?,
        }),
        "omitted" => ContentBlock::Omitted(OmittedBlock {
            reason: parse(row.get("omit_reason")?)?,
            block_id: row.get::<_, Option<String>>("block_id")?.map(BlockId),
        }),
        other => return Err(StoreError::Io(format!("知らない発言の区切り: {other}"))),
    })
}

/// 未読の数え方に読む本文の先頭の長さ（文字）。知らせの印（「［Deck からの…の知らせ］」）が収まればよい。
const GIST_TEXT_CHARS: i64 = 64;

/// 本文の区切りの先頭から落とす空白。先頭の形と、空白でない文字があるかだけを見るので、区切りごとに
/// 先頭の空白を落としてから先頭を切り出す（空白だけの長い区切りで本文を見落とさないように）。
const GIST_BLANKS: &str = " \t\n\r\u{3000}";

/// [`crate::DeckStore::said_gists`]。発言の表と、区切りの表の種類と本文の先頭だけを読む。
pub(super) fn said_gists(
    c: &Connection,
    session: &SessionId,
    before: Option<u32>,
    after: Option<u32>,
    limit: u32,
) -> Result<crate::SaidGistPage, StoreError> {
    // after があれば古いほうから、なければ新しいほうから limit 件を取る（DeckStore::messages と同じ）。
    let forward = after.is_some();
    let order = if forward { "ASC" } else { "DESC" };
    let sql = format!(
        "SELECT m.seq, m.role, m.at, m.parent_tool_use_id IS NOT NULL,
             EXISTS (SELECT 1 FROM message_blocks b WHERE b.rev = m.rev AND b.kind = 'tool_use'),
             (SELECT group_concat(substr(ltrim(b.text, ?5), 1, ?6), char(10) ORDER BY b.pos)
                FROM message_blocks b WHERE b.rev = m.rev AND b.kind = 'text')
         FROM messages m WHERE m.session = ?1 AND (?2 IS NULL OR m.seq < ?2)
             AND (?3 IS NULL OR m.seq > ?3) ORDER BY m.seq {order} LIMIT ?4"
    );
    let mut gists = many(
        c,
        &sql,
        rusqlite::params![
            session.0,
            before,
            after,
            i64::from(limit) + 1,
            GIST_BLANKS,
            GIST_TEXT_CHARS
        ],
        |row| {
            let role = parse(row.get(1)?)?;
            let text: Option<String> = row.get(5)?;
            Ok(crate::SaidGist {
                seq: row.get(0)?,
                at: time(row.get(2)?)?,
                kind: deck_api::said_kind_of(
                    role,
                    row.get(3)?,
                    row.get(4)?,
                    text.as_deref().unwrap_or_default(),
                    false,
                ),
            })
        },
    )?;
    let has_more = gists.len() > limit as usize;
    gists.truncate(limit as usize);
    if !forward {
        gists.reverse();
    }
    Ok(crate::SaidGistPage { gists, has_more })
}

/// [`crate::DeckStore::tool_calls`]。セッションの発言から区切りへ引く（`CROSS JOIN` は、区切りの表を先に
/// なめないように順を決める）。
pub(super) fn tool_calls(
    c: &Connection,
    session: &SessionId,
    names: &[&str],
    after: Option<u32>,
) -> Result<Vec<crate::ToolCall>, StoreError> {
    many(
        c,
        "SELECT m.seq, m.turn_id, b.tool_use_id, b.name, b.text
         FROM messages m CROSS JOIN message_blocks b
         WHERE m.session = ?1 AND m.seq > ?2 AND m.parent_tool_use_id IS NULL
             AND b.rev = m.rev AND b.kind = 'tool_use'
             AND b.name IN (SELECT value FROM json_each(?3))
         ORDER BY m.seq, b.pos",
        rusqlite::params![
            session.0,
            after.map_or(-1, i64::from),
            serde_json::json!(names).to_string()
        ],
        |row| {
            Ok(crate::ToolCall {
                seq: row.get(0)?,
                turn_id: row.get::<_, Option<String>>(1)?.map(TurnId),
                tool_use_id: row.get(2)?,
                name: row.get(3)?,
                input: row.get(4)?,
            })
        },
    )
}

/// [`crate::DeckStore::tool_outputs`]。
pub(super) fn tool_outputs(
    c: &Connection,
    session: &SessionId,
    calls: &[String],
    after: Option<u32>,
) -> Result<Vec<crate::ToolOutput>, StoreError> {
    many(
        c,
        "SELECT m.seq, b.tool_use_id, b.is_error, b.text
         FROM messages m CROSS JOIN message_blocks b
         WHERE m.session = ?1 AND m.seq > ?2
             AND b.rev = m.rev AND b.kind = 'tool_result'
             AND b.tool_use_id IN (SELECT value FROM json_each(?3))
         ORDER BY m.seq, b.pos",
        rusqlite::params![
            session.0,
            after.map_or(-1, i64::from),
            serde_json::json!(calls).to_string()
        ],
        |row| {
            Ok(crate::ToolOutput {
                seq: row.get(0)?,
                tool_use_id: row.get(1)?,
                is_error: row.get(2)?,
                text: row.get(3)?,
            })
        },
    )
}

/// [`crate::DeckStore::latest_messages`]。セッションごとに索引（session, seq）の最後を引く。
pub(super) fn latest_messages(
    c: &Connection,
    sessions: &[SessionId],
) -> Result<HashMap<SessionId, (u32, deck_api::Timestamp)>, StoreError> {
    // セッションの数は決まっていないので、JSON の配列で渡して json_each で開く。
    let list = serde_json::Value::from(
        sessions
            .iter()
            .map(|session| session.0.as_str())
            .collect::<Vec<_>>(),
    )
    .to_string();
    let rows = many(
        c,
        "SELECT m.session, m.seq, m.at
         FROM json_each(?1) CROSS JOIN messages m
         WHERE m.session = value
             AND m.seq = (SELECT MAX(seq) FROM messages WHERE session = value)",
        [list],
        |row| Ok((SessionId(row.get(0)?), (row.get(1)?, time(row.get(2)?)?))),
    )?;
    Ok(rows.into_iter().collect())
}

pub(super) fn message(c: &Connection, rev: Rev) -> Result<ConversationMessage, StoreError> {
    let blocks = many(
        c,
        "SELECT * FROM message_blocks WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        block,
    )?;
    one(c, "SELECT * FROM messages WHERE rev = ?1", [rev.0], |row| {
        Ok(ConversationMessage {
            attachments: Vec::new(),
            session: SessionId(row.get("session")?),
            seq: row.get("seq")?,
            role: parse(row.get("role")?)?,
            blocks,
            at: time(row.get("at")?)?,
            turn_id: row.get::<_, Option<String>>("turn_id")?.map(TurnId),
            uuid: row.get("uuid")?,
            parent_uuid: row.get("parent_uuid")?,
            parent_tool_use_id: row.get("parent_tool_use_id")?,
        })
    })
}

pub(super) fn agent_settings(c: &Connection, rev: Rev) -> Result<AgentSettings, StoreError> {
    let (kind, id, model, effort): (String, String, Option<String>, Option<String>) = one(
        c,
        "SELECT target_kind, target_id, model, effort FROM agent_settings_events WHERE rev = ?1",
        [rev.0],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let target = match kind.as_str() {
        "project" => SettingsTarget::Project(ProjectId(id)),
        "session" => SettingsTarget::Session(SessionId(id)),
        other => return Err(StoreError::Io(format!("知らない設定の先: {other}"))),
    };
    Ok(AgentSettings {
        target,
        model,
        effort: effort.map(parse).transpose()?,
    })
}

pub(super) fn merge_queue_entry(c: &Connection, rev: Rev) -> Result<MergeQueueEntry, StoreError> {
    let body: String = one(
        c,
        "SELECT body FROM merge_queue_versions WHERE rev = ?1",
        [rev.0],
        |row| Ok(row.get(0)?),
    )?;
    serde_json::from_str(&body).map_err(|error| StoreError::Io(error.to_string()))
}

pub(super) fn pr_review(c: &Connection, rev: Rev) -> Result<PrReview, StoreError> {
    let body: String = one(
        c,
        "SELECT body FROM pr_review_versions WHERE rev = ?1",
        [rev.0],
        |row| Ok(row.get(0)?),
    )?;
    serde_json::from_str(&body).map_err(|error| StoreError::Io(error.to_string()))
}

pub(super) fn idea_issue_setting(c: &Connection, rev: Rev) -> Result<IdeaIssueSetting, StoreError> {
    let (project, mode): (String, String) = one(
        c,
        "SELECT project, mode FROM idea_issue_setting_events WHERE rev = ?1",
        [rev.0],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(IdeaIssueSetting {
        project: ProjectId(project),
        mode: parse(mode)?,
    })
}

pub(super) fn dot_approval(c: &Connection, rev: Rev) -> Result<DotApproval, StoreError> {
    let (project, manual): (String, String) = one(
        c,
        "SELECT project, manual FROM dot_approval_events WHERE rev = ?1",
        [rev.0],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(DotApproval {
        project: ProjectId(project),
        manual: serde_json::from_str(&manual).map_err(|error| StoreError::Io(error.to_string()))?,
    })
}

pub(super) fn report(c: &Connection, rev: Rev) -> Result<ProgressReport, StoreError> {
    let links = many(
        c,
        "SELECT kind, owner, repo, number FROM report_links WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| {
            Ok(ReportLink {
                kind: parse(row.get(0)?)?,
                repo: RepoRef {
                    owner: row.get(1)?,
                    name: row.get(2)?,
                },
                number: row.get(3)?,
            })
        },
    )?;
    one(c, "SELECT * FROM reports WHERE rev = ?1", [rev.0], |row| {
        Ok(ProgressReport {
            id: ReportId(row.get("id")?),
            project: ProjectId(row.get("project")?),
            title: row.get("title")?,
            summary: row.get("summary")?,
            author: row.get("author")?,
            posted_at: time(row.get("posted_at")?)?,
            media: ReportMedia {
                kind: parse(row.get("media_kind")?)?,
                content_type: row.get("content_type")?,
                size_bytes: row.get("size_bytes")?,
                width: row.get("width")?,
                height: row.get("height")?,
            },
            links: links.clone(),
        })
    })
}

fn source_status(c: &Connection, rev: Rev) -> Result<SourceStatus, StoreError> {
    one(
        c,
        "SELECT * FROM source_status_events WHERE rev = ?1",
        [rev.0],
        |row| {
            Ok(SourceStatus {
                source: parse(row.get("source")?)?,
                state: parse(row.get("state")?)?,
                last_success_at: time_opt(row.get("last_success_at")?)?,
                message: row.get("message")?,
                held_writes: row.get("held_writes")?,
            })
        },
    )
}

fn turn(c: &Connection, rev: Rev) -> Result<TurnFinished, StoreError> {
    one(
        c,
        "SELECT * FROM turns_finished WHERE rev = ?1",
        [rev.0],
        read_turn,
    )
}

fn read_turn(row: &Row<'_>) -> Result<TurnFinished, StoreError> {
    Ok(TurnFinished {
        session: SessionId(row.get("session")?),
        turn_id: row.get::<_, Option<String>>("turn_id")?.map(TurnId),
        is_error: row.get("is_error")?,
        stop_reason: row.get("stop_reason")?,
        duration_ms: row.get("duration_ms")?,
        usage: Usage {
            input_tokens: row.get("input_tokens")?,
            output_tokens: row.get("output_tokens")?,
            cache_read_tokens: row.get("cache_read_tokens")?,
            cost_usd: row.get("cost_usd")?,
        },
        // 読めない値は、費用の記録まで読めなくしないように「分からない」にする。
        models: row
            .get::<_, Option<String>>("models")?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
    })
}

/// [`crate::DeckStore::finished_turns`]。終わった時刻は出来事（`events.at`）から取る。
pub(super) fn finished_turns(
    c: &Connection,
    since: deck_api::Timestamp,
    until: deck_api::Timestamp,
) -> Result<Vec<(deck_api::Timestamp, TurnFinished)>, StoreError> {
    many(
        c,
        "SELECT e.at AS finished_at, t.* FROM turns_finished t JOIN events e ON e.rev = t.rev
         WHERE e.at >= ?1 AND e.at < ?2 ORDER BY t.rev",
        [since.unix_secs(), until.unix_secs()],
        |row| Ok((time(row.get("finished_at")?)?, read_turn(row)?)),
    )
}

/// [`crate::DeckStore::finished_turns_after`]。
pub(super) fn finished_turns_after(
    c: &Connection,
    after: Rev,
) -> Result<Vec<(Rev, TurnFinished)>, StoreError> {
    many(
        c,
        "SELECT * FROM turns_finished WHERE rev > ?1 ORDER BY rev",
        [after.0],
        |row| Ok((Rev(row.get("rev")?), read_turn(row)?)),
    )
}

/// [`crate::DeckStore::track_columns`]。版の時刻は出来事（`events.at`）から取る。期間の前の最後の版は
/// Track ごとに1つ選び、時刻を `since` に直す。
pub(super) fn track_columns(
    c: &Connection,
    since: deck_api::Timestamp,
    until: deck_api::Timestamp,
) -> Result<Vec<crate::TrackColumnAt>, StoreError> {
    let since_secs = since.unix_secs();
    many(
        c,
        "SELECT max(e.at, ?1) AS at, v.id, v.project, v.board_column,
                v.archived_at IS NOT NULL AS archived
         FROM track_versions v JOIN events e ON e.rev = v.rev
         WHERE (e.at >= ?1 AND e.at < ?2)
            OR v.rev IN (SELECT max(v2.rev) FROM track_versions v2 JOIN events e2 ON e2.rev = v2.rev
                         WHERE e2.at < ?1 GROUP BY v2.id)
         ORDER BY v.rev",
        [since_secs, until.unix_secs()],
        |row| {
            Ok(crate::TrackColumnAt {
                at: time(row.get("at")?)?,
                track: TrackId(row.get("id")?),
                project: ProjectId(row.get("project")?),
                column: parse(row.get("board_column")?)?,
                archived: row.get("archived")?,
            })
        },
    )
}

fn answer(c: &Connection, rev: Rev) -> Result<Option<AttentionAnswer>, StoreError> {
    // 列のない旧い版の保存先も読めるように、列は名前で取る。
    let row = c
        .query_row("SELECT * FROM answers WHERE rev = ?1", [rev.0], |row| {
            Ok((
                row.get::<_, String>("kind")?,
                row.get::<_, Option<String>>("text")?,
                row.get::<_, Option<bool>>("remember")?,
                added_column(row, "reason")?,
            ))
        })
        .optional()?;
    let Some((kind, body, remember, reason)) = row else {
        return Ok(None);
    };
    let required = |body: Option<String>| {
        body.ok_or_else(|| StoreError::Io(format!("回答の本文がない: rev {rev}")))
    };
    Ok(Some(match kind.as_str() {
        "choice" => AttentionAnswer::Choice(ChoiceAnswer {
            indexes: many(
                c,
                "SELECT choice FROM answer_indexes WHERE rev = ?1 ORDER BY pos",
                [rev.0],
                |row| Ok(row.get(0)?),
            )?,
            edits: body,
            reason,
        }),
        "text" => AttentionAnswer::Text(TextAnswer {
            text: required(body)?,
        }),
        "allow" => {
            // 直した入力の段階が見せた入力と違えば、1行目にある（`insert_answer`）。
            let (edited_risk, edited_input) = match body {
                Some(body) if !body.starts_with('{') => match body.split_once('\n') {
                    Some((risk, input)) => (parse_known(Some(risk.into())), Some(input.into())),
                    None => (None, Some(body)),
                },
                body => (None, body),
            };
            AttentionAnswer::Allow(AllowAnswer {
                remember: remember.unwrap_or(false),
                edited_input,
                edited_risk,
            })
        }
        "deny" => AttentionAnswer::Deny(DenyAnswer {
            message: required(body)?,
        }),
        "dismiss" => AttentionAnswer::Dismiss(DismissAnswer { reason: body }),
        other => return Err(StoreError::Io(format!("知らない回答の種類: {other}"))),
    }))
}

/// あとの移行で足した、NULL を許す列。列のない旧い版の保存先（旧版の挙動を確かめる試験）では `None`。
fn added_column<T: FromSql>(row: &Row<'_>, name: &str) -> rusqlite::Result<Option<T>> {
    match row.get(name) {
        Err(rusqlite::Error::InvalidColumnName(_)) => Ok(None),
        read => read,
    }
}

/// 開いた出来事の時点の判断待ち。版を確かめる確認（#90）には版と選べる答えを入れ、送達は入れない。
fn opened_attention(c: &Connection, rev: Rev) -> Result<AttentionItem, StoreError> {
    let mut item = attention_row(c, rev)?;
    if let Some(permission) = &mut item.permission {
        permission.approval = super::approvals::record(c, &item.id)?.map(|record| record.offer());
    }
    Ok(item)
}

/// 開いたときの行。
fn attention_row(c: &Connection, rev: Rev) -> Result<AttentionItem, StoreError> {
    let options = many(
        c,
        "SELECT label FROM attention_options WHERE rev = ?1 ORDER BY pos",
        [rev.0],
        |row| Ok(row.get(0)?),
    )?;
    let answer = answer(c, rev)?;
    one(
        c,
        "SELECT * FROM attention WHERE rev = ?1",
        [rev.0],
        |row| {
            let permission = match row.get::<_, Option<String>>("permission_request_id")? {
                Some(request_id) => Some(PermissionRequest {
                    request_id,
                    tool_name: row.get("permission_tool_name")?,
                    tool_use_id: row.get("permission_tool_use_id")?,
                    block_id: row
                        .get::<_, Option<String>>("permission_block_id")?
                        .map(BlockId),
                    input_preview: row.get("permission_input_preview")?,
                    truncation: truncation(
                        row,
                        "permission_shown_chars",
                        "permission_total_bytes",
                    )?,
                    blocked_path: row.get("permission_blocked_path")?,
                    approval: None,
                }),
                None => None,
            };
            Ok(AttentionItem {
                id: AttentionId(row.get("id")?),
                kind: parse(row.get("kind")?)?,
                status: parse(row.get("status")?)?,
                ask: row.get("ask")?,
                options,
                multi_select: row.get("multi_select")?,
                recommended: row.get("recommended")?,
                work: read_work(row)?,
                session: row.get::<_, Option<String>>("session")?.map(SessionId),
                permission,
                answer,
                created_at: time(row.get("created_at")?)?,
                resolved_at: time_opt(row.get("resolved_at")?)?,
                deadline: time_opt(row.get("deadline")?)?,
                // 前の版が書いた行は NULL で、期限なし・`hold`。知らない値（後の版が足した既定）も、
                // 状態全体を読めなくせず、いちばん安全な `hold` として読む。
                on_timeout: parse_known(row.get("on_timeout")?).unwrap_or_default(),
                premise: row.get("premise")?,
                replaces: row.get::<_, Option<String>>("replaces")?.map(AttentionId),
                resolution: None,
                // 知らない段階（後の版が足したもの）は、状態全体を読めなくせず、段階なしとして読む。
                risk: parse_known(row.get("risk")?),
                // 列のない旧い版の保存先は、どの質問も印なし（かかわるか分からない）として読む。
                high_impact: added_column(row, "high_impact")?,
                by_policy: row.get("by_policy")?,
                // 知らない値（後の版が足した段階）は、状態全体を読めなくせず、印なしとして読む。
                reversal: match parse_known::<Reversibility>(row.get("reversibility")?) {
                    Some(reversibility) => Some(ReversalPlan {
                        reversibility,
                        how: row.get("reversal_how")?,
                        until: time_opt(row.get("reversal_until")?)?,
                    }),
                    None => None,
                },
                display: None,
                // 前の版が書いた行は NULL。読めない中身（後の版が足した勧めなど）は、状態全体を読めなくせず、
                // 提案なしとして読む。
                suggestion: added_column::<String>(row, "suggestion")?
                    .and_then(|body| serde_json::from_str(&body).ok()),
            })
        },
    )
}

fn resolution(c: &Connection, rev: Rev) -> Result<AttentionResolved, StoreError> {
    let answer = answer(c, rev)?;
    one(
        c,
        "SELECT * FROM attention_resolutions WHERE rev = ?1",
        [rev.0],
        |row| {
            Ok(AttentionResolved {
                id: AttentionId(row.get("id")?),
                status: parse(row.get("status")?)?,
                answer,
                resolved_at: time(row.get("resolved_at")?)?,
                // 知らない理由（後の版が足したもの）は、状態全体を読めなくせず、理由なしとして読む。
                resolution: parse_known(row.get("resolution")?),
            })
        },
    )
}

/// 今の判断待ち（閉じていれば、閉じたときの状態と回答を重ねる）。
pub(super) fn attention(c: &Connection, id: &AttentionId) -> Result<AttentionItem, StoreError> {
    let (rev, resolution_rev) = one(
        c,
        "SELECT rev, resolution_rev FROM attention WHERE id = ?1",
        [&id.0],
        |row| Ok((Rev(row.get(0)?), row.get::<_, Option<i64>>(1)?.map(Rev))),
    )?;
    let mut item = attention_row(c, rev)?;
    if let Some(permission) = &mut item.permission
        && let Some(record) = super::approvals::record(c, id)?
    {
        permission.approval = Some(deck_api::ApprovalOffer {
            delivery: record.delivery(),
            ..record.offer()
        });
    }
    if let Some(resolution_rev) = resolution_rev {
        let resolved = resolution(c, resolution_rev)?;
        item.status = resolved.status;
        item.answer = resolved.answer;
        item.resolved_at = Some(resolved.resolved_at);
        item.resolution = resolved.resolution;
    }
    Ok(item)
}

pub(super) fn timeline_entry(c: &Connection, rev: Rev) -> Result<TimelineEntry, StoreError> {
    one(c, "SELECT * FROM timeline WHERE rev = ?1", [rev.0], |row| {
        Ok(TimelineEntry {
            rev,
            at: time(row.get("at")?)?,
            kind: parse(row.get("kind")?)?,
            summary: row.get("summary")?,
            work: read_work(row)?,
            session: row.get::<_, Option<String>>("session")?.map(SessionId),
        })
    })
}

const THREAD_POST_WITH_DRAFT: &str =
    "SELECT tp.*, d.text AS draft_text, d.state AS draft_state, d.updated_at AS draft_updated_at
     FROM thread_posts tp
     LEFT JOIN thread_post_drafts d ON d.event_rev = (
         SELECT MAX(event_rev) FROM thread_post_drafts WHERE post_id = tp.id
     )";

fn read_thread_post_row(row: &Row<'_>) -> Result<ThreadPost, StoreError> {
    let media_kind: Option<String> = row.get("media_kind")?;
    let media = match media_kind {
        None => None,
        Some(kind_str) => Some(ReportMedia {
            kind: parse(kind_str)?,
            content_type: row.get("content_type")?,
            size_bytes: row.get("size_bytes")?,
            width: row.get("width")?,
            height: row.get("height")?,
        }),
    };
    let draft = match row.get::<_, Option<String>>("draft_text")? {
        None => None,
        Some(text) => Some(PostDraft {
            text,
            state: parse(row.get::<_, String>("draft_state")?)?,
            updated_at: time(row.get("draft_updated_at")?)?,
        }),
    };
    Ok(ThreadPost {
        id: ThreadPostId(row.get("id")?),
        thread: ThreadId(row.get("thread")?),
        pos: row.get("pos")?,
        body: row.get("body")?,
        author: row.get("author")?,
        media,
        posted_at: time(row.get("posted_at")?)?,
        draft,
    })
}

pub(super) fn thread_post_by_rev(c: &Connection, rev: Rev) -> Result<ThreadPost, StoreError> {
    one(
        c,
        &format!("{THREAD_POST_WITH_DRAFT} WHERE tp.event_rev = ?1"),
        [rev.0],
        read_thread_post_row,
    )
}

pub(super) fn thread_post_by_id(
    c: &Connection,
    id: &ThreadPostId,
) -> Result<ThreadPost, StoreError> {
    one(
        c,
        &format!("{THREAD_POST_WITH_DRAFT} WHERE tp.id = ?1"),
        [&id.0],
        read_thread_post_row,
    )
}

/// `thread_post_draft_updated` 出来事から投稿を読む。下書きの `event_rev` で検索する。
pub(super) fn thread_post_by_draft_rev(c: &Connection, rev: Rev) -> Result<ThreadPost, StoreError> {
    // この event_rev の下書き行を直接 JOIN して返す。最新状態でなく事象時点の状態を返す。
    one(
        c,
        "SELECT tp.*, d.text AS draft_text, d.state AS draft_state, d.updated_at AS draft_updated_at
         FROM thread_posts tp
         JOIN thread_post_drafts d ON d.post_id = tp.id
         WHERE d.event_rev = ?1",
        [rev.0],
        read_thread_post_row,
    )
}

/// `threads` の行の起点の列を読む。
fn thread_anchor(row: &Row<'_>) -> Result<ThreadAnchor, StoreError> {
    let channel = match row.get::<_, Option<String>>("track")? {
        Some(track) => ChannelRef::Track(TrackId(track)),
        None => ChannelRef::Project(ProjectId(row.get("project")?)),
    };
    let session: Option<String> = row.get("origin_session")?;
    let seq: Option<u32> = row.get("origin_seq")?;
    Ok(ThreadAnchor {
        channel,
        message: session.zip(seq).map(|(session, seq)| MessageRef {
            session: SessionId(session),
            seq,
        }),
    })
}

fn thread_session_started(c: &Connection, rev: Rev) -> Result<ThreadSession, StoreError> {
    one(
        c,
        "SELECT thread, session FROM thread_sessions WHERE event_rev = ?1",
        [rev.0],
        |row| {
            Ok(ThreadSession {
                thread: ThreadId(row.get("thread")?),
                session: SessionId(row.get("session")?),
            })
        },
    )
}

pub(super) fn thread(c: &Connection, id: &ThreadId) -> Result<ThreadPage, StoreError> {
    let thread_row = one(
        c,
        "SELECT t.*, s.session AS thread_session
         FROM threads t LEFT JOIN thread_sessions s ON s.thread = t.id
         WHERE t.id = ?1",
        [&id.0],
        |row| {
            Ok((
                ProjectId(row.get("project")?),
                row.get::<_, String>("title")?,
                time(row.get("created_at")?)?,
                thread_anchor(row)?,
                row.get::<_, Option<String>>("thread_session")?,
            ))
        },
    )?;
    let posts = many(
        c,
        &format!("{THREAD_POST_WITH_DRAFT} WHERE tp.thread = ?1 ORDER BY tp.pos"),
        [&id.0],
        read_thread_post_row,
    )?;
    Ok(ThreadPage {
        id: id.clone(),
        project: thread_row.0,
        title: thread_row.1,
        created_at: thread_row.2,
        posts,
        anchor: thread_row.3,
        session: thread_row.4.map(SessionId),
        origin: None,
    })
}

pub(super) fn thread_created(c: &Connection, rev: Rev) -> Result<NewThread, StoreError> {
    let (thread_id, project, title, created_at, anchor) = one(
        c,
        "SELECT * FROM threads WHERE created_rev = ?1",
        [rev.0],
        |row| {
            Ok((
                ThreadId(row.get("id")?),
                ProjectId(row.get("project")?),
                row.get::<_, String>("title")?,
                time(row.get("created_at")?)?,
                thread_anchor(row)?,
            ))
        },
    )?;
    let first_post = one(
        c,
        &format!("{THREAD_POST_WITH_DRAFT} WHERE tp.thread = ?1 AND tp.pos = 0"),
        [&thread_id.0],
        read_thread_post_row,
    )?;
    // 企画のチャンネルで起点の発言がないときは、書いたときと同じく `None`。
    let anchor = (anchor != ThreadAnchor::project(project.clone())).then_some(anchor);
    Ok(NewThread {
        thread: thread_id,
        project,
        title,
        created_at,
        first_post,
        anchor,
    })
}

/// 全スレッドの一覧。最終投稿の新しい順。
pub(super) fn thread_list(c: &Connection) -> Result<Vec<ThreadListItem>, StoreError> {
    many(
        c,
        "WITH agg AS (
             SELECT thread,
                    COUNT(*) AS post_count,
                    MAX(posted_at) AS last_post_at
             FROM thread_posts
             GROUP BY thread
         ),
         latest AS (
             SELECT tp.id, tp.thread, tp.media_kind, tp.content_type, tp.size_bytes,
                    tp.width, tp.height
             FROM thread_posts tp
             INNER JOIN agg ON agg.thread = tp.thread AND agg.last_post_at = tp.posted_at
             WHERE tp.pos = (
                 SELECT MAX(pos) FROM thread_posts
                 WHERE thread = tp.thread AND posted_at = agg.last_post_at
             )
         )
         SELECT t.id, t.project, t.title, t.created_at,
                t.track, t.origin_session, t.origin_seq,
                COALESCE(a.post_count, 0) AS post_count,
                COALESCE(a.last_post_at, t.created_at) AS last_post_at,
                COALESCE(l.id, t.id) AS latest_post_id,
                l.media_kind, l.content_type, l.size_bytes, l.width, l.height,
                s.session AS thread_session
         FROM threads t
         LEFT JOIN agg a ON a.thread = t.id
         LEFT JOIN latest l ON l.thread = t.id
         LEFT JOIN thread_sessions s ON s.thread = t.id
         ORDER BY COALESCE(a.last_post_at, t.created_at) DESC",
        [],
        |row| {
            let media_kind: Option<String> = row.get("media_kind")?;
            let latest_media = match media_kind {
                None => None,
                Some(kind_str) => Some(ReportMedia {
                    kind: parse(kind_str)?,
                    content_type: row.get("content_type")?,
                    size_bytes: row.get("size_bytes")?,
                    width: row.get("width")?,
                    height: row.get("height")?,
                }),
            };
            Ok(ThreadListItem {
                id: ThreadId(row.get("id")?),
                project: ProjectId(row.get("project")?),
                title: row.get("title")?,
                post_count: row.get("post_count")?,
                created_at: time(row.get("created_at")?)?,
                last_post_at: time(row.get("last_post_at")?)?,
                latest_post_id: ThreadPostId(row.get("latest_post_id")?),
                latest_media,
                anchor: thread_anchor(row)?,
                session: row
                    .get::<_, Option<String>>("thread_session")?
                    .map(SessionId),
            })
        },
    )
}
