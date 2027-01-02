//! SQLite の [`DeckStore`]。

mod agent_config;
mod approvals;
mod attention_limits;
mod attention_pressure;
mod board;
mod bot_control;
mod bot_outbox;
mod coordinator;
mod decision_explanation;
mod executors;
mod harness;
mod messages;
mod provenance;
mod read;
mod schema;
mod send_queue;
mod slow_run;
mod trace;
mod ui_pick;
mod value;
mod write;

use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use deck_api::{
    AgentSession, AttentionId, AttentionItem, AttentionStatus, DeckEvent, EventEnvelope,
    IdempotencyKey, MessagePage, MessagePageQuery, ProgressReport, ReportId, Rev, SessionId,
    SessionObservation, ThreadId, ThreadPage, ThreadPost, ThreadPostId, TimelinePage,
    TimelineQuery, Timestamp, Track, TrackId, WorkSummary,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

pub(crate) use read::current_rev;
pub(crate) use schema::{Found, SUPPORTED, inspect};

use crate::backup::{backup_into_dir, now};
use crate::{
    DeckStore, EventsSince, IdempotentResponse, SchemaVersion, StoreError, StoreLocation,
    StoreWrite, StoredState, TimelineScope, TrackRecord,
};

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        StoreError::Io(error.to_string())
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        StoreError::Io(error.to_string())
    }
}

/// この版が読める保存先の版。`deck-service --features` が `store-v<番号>` として出し、deckctl が版と一緒に書いておく。
/// 保存先の `min_reader` がこれより大きければ、この版では開けない（`docs/data-compat.md`）。
pub const SUPPORTED_SCHEMA: u32 = SUPPORTED.0;

/// SQLite のファイルに保存する [`DeckStore`]。
pub struct SqliteStore {
    pub(crate) connection: Connection,
    location: StoreLocation,
    /// セッションを初めて記録した時刻（[`AgentSession::started_at`]）の覚え。版は消さないので、一度
    /// 分かった時刻は変わらない。
    started: Mutex<Started>,
    /// 今の作業・Track・セッションの版の覚え（[`Kept`]）。
    kept: Mutex<Kept>,
    /// #773 の表を知らない版に開かせてはいけない間かの決まり。
    bot_reader_rule: Option<crate::BotReaderRule>,
}

/// [`SqliteStore::started`] の中身。
#[derive(Default)]
struct Started {
    /// 全部のセッションをまとめて読んだか。初めて要るときに1回だけ読む（開くだけの CLI に読ませない）。
    loaded: bool,
    at: HashMap<SessionId, Timestamp>,
}

/// 今の状態の、版ごとの行の覚え。版の行は一度書いたら書き換えず、消しもしないので、`rev` が同じなら中身も同じ。
/// 件数が増えると、1件ごとに何度か問い合わせる読み方では、状態を1回読むだけで何秒もかかる（#2451）。
#[derive(Default)]
struct Kept {
    works: Versions<WorkSummary>,
    tracks: Versions<Track>,
    /// Track を最初に作った版。
    created: FirstRevs,
    /// セッションごとの版。
    moves: SessionRevs,
    /// 版の列だけ。観測と再起動のあとの扱いは版の外にあるので、読むたびに埋める。
    sessions: Versions<AgentSession>,
}

/// Track ごとの、最初の版の覚え。`track_versions` には id の索引がなく、並べるたびに引くと件数の2乗で重くなる。
/// 読んだ所を覚え、次からは新しい版だけを読む。
#[derive(Default)]
struct FirstRevs {
    read_to: Rev,
    first: HashMap<TrackId, Rev>,
}

impl FirstRevs {
    fn read(&mut self, c: &Connection) -> Result<&HashMap<TrackId, Rev>, StoreError> {
        let added = read::many(
            c,
            "SELECT id, rev FROM track_versions WHERE rev > ?1 ORDER BY rev",
            [self.read_to.0],
            |row| Ok((TrackId(row.get(0)?), Rev(row.get(1)?))),
        )?;
        for (id, rev) in added {
            self.first.entry(id).or_insert(rev);
            self.read_to = rev;
        }
        Ok(&self.first)
    }
}

/// セッションごとの版の番号（古い順）の覚え。`session_versions` にも id の索引がなく、版の少ないセッションの版を
/// 引くと、表の先頭まで読む。起動した直後はセッションの数だけ引くので、まとめて1回だけ読む。
#[derive(Default)]
struct SessionRevs {
    read_to: Rev,
    revs: HashMap<SessionId, Vec<Rev>>,
}

impl SessionRevs {
    /// `session` の `as_of` までの版を、古い順に返す。
    fn read(
        &mut self,
        c: &Connection,
        session: &SessionId,
        as_of: Rev,
    ) -> Result<&[Rev], StoreError> {
        let added = read::many(
            c,
            "SELECT id, rev FROM session_versions WHERE rev > ?1 ORDER BY rev",
            [self.read_to.0],
            |row| Ok((SessionId(row.get(0)?), Rev(row.get(1)?))),
        )?;
        for (id, rev) in added {
            self.revs.entry(id).or_default().push(rev);
            self.read_to = rev;
        }
        let revs = self.revs.get(session).map_or(&[][..], Vec::as_slice);
        Ok(&revs[..revs.partition_point(|rev| *rev <= as_of)])
    }
}

/// 前の回に読んだ版。
struct Versions<T>(HashMap<Rev, T>);

impl<T> Default for Versions<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T: Clone> Versions<T> {
    /// `revs` の版を、並びのまま返す。覚えていない版だけを `read` で読む。`revs` にない版（もう今の版でない）は忘れる。
    fn read(
        &mut self,
        revs: Vec<Rev>,
        read: impl Fn(Rev) -> Result<T, StoreError>,
    ) -> Result<Vec<T>, StoreError> {
        let mut before = std::mem::take(&mut self.0);
        self.0.reserve(revs.len());
        let mut found = Vec::with_capacity(revs.len());
        for rev in revs {
            let value = match before.remove(&rev) {
                Some(value) => value,
                None => read(rev)?,
            };
            found.push(value.clone());
            self.0.insert(rev, value);
        }
        Ok(found)
    }
}

impl SqliteStore {
    /// 保存先を開く。ファイルがなければ作り、古い版なら `backup_dir` に写しを取ってから移行する。
    ///
    /// 新しすぎる版と、Deck の形式でないファイルは、書き換えずに断る。新しい版でも、その版が
    /// 「この版でも読める」と書いた保存先（`docs/data-compat.md`）は、移行せずにそのまま開く。
    pub fn open(location: StoreLocation) -> Result<Self, StoreError> {
        Self::open_with(location, schema::MIGRATIONS)
    }

    fn open_with(location: StoreLocation, migrations: &[&str]) -> Result<Self, StoreError> {
        if let Some(parent) = location.database.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(&location.database)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let found = inspect(&connection, migrations.len())?;
        schema::check_added_tables(&connection)?;
        if let Found::Deck(version) = found
            && (version.0 as usize) < migrations.len()
        {
            backup_into_dir(
                &connection,
                &location.backup_dir,
                &format!("deck-v{}", version.0),
                now()?,
            )?;
        }
        connection.pragma_update(None, "foreign_keys", false)?;
        schema::migrate(&mut connection, migrations)?;
        schema::check_added_tables(&connection)?;
        schema::raise_min_reader(&mut connection, migrations.len())?;
        connection.pragma_update(None, "foreign_keys", true)?;
        Ok(Self {
            connection,
            location,
            started: Mutex::default(),
            kept: Mutex::default(),
            bot_reader_rule: None,
        })
    }

    /// セッションを初めて記録した時刻を埋める。保存する欄はなく、いちばん古い版の出来事の時刻を使う。
    ///
    /// session_versions には id の索引がないので、覚えにない id を探すと表を読み通す。初めは全部の
    /// セッションをまとめて読む。この接続で初めて書いたセッションは書いたときに覚えるので、あとで
    /// 1つずつ探すのは、ほかのプロセスが書いた新しいセッションだけになる。
    fn fill_started<'a>(
        &self,
        c: &Connection,
        sessions: impl IntoIterator<Item = &'a mut AgentSession>,
    ) -> Result<(), StoreError> {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        for session in sessions {
            if !started.loaded && !started.at.contains_key(&session.id) {
                started.at = read::many(
                    c,
                    "SELECT f.id, e.at FROM
                         (SELECT id, min(rev) AS rev FROM session_versions GROUP BY id) f
                     JOIN events e ON e.rev = f.rev",
                    [],
                    |row| Ok((SessionId(row.get(0)?), value::time(row.get(1)?)?)),
                )?
                .into_iter()
                .collect();
                started.loaded = true;
            }
            let at = match started.at.get(&session.id) {
                Some(at) => Some(*at),
                None => {
                    let found = c
                        .query_row(
                            "SELECT e.at FROM session_versions v JOIN events e ON e.rev = v.rev
                             WHERE v.id = ?1 ORDER BY v.rev LIMIT 1",
                            [&session.id.0],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .map(value::time)
                        .transpose()?;
                    if let Some(at) = found {
                        started.at.insert(session.id.clone(), at);
                    }
                    found
                }
            };
            session.started_at = at;
        }
        Ok(())
    }

    /// 初めて記録したセッションの時刻を覚える。確定した後に呼ぶ（戻った書き込みの時刻を残さない）。
    fn remember_started(&self, id: &SessionId, at: Timestamp) {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        started.at.entry(id.clone()).or_insert(at);
    }

    pub fn schema_version(&self) -> Result<SchemaVersion, StoreError> {
        Ok(SchemaVersion(self.connection.pragma_query_value(
            None,
            "user_version",
            |row| row.get(0),
        )?))
    }

    /// テスト用：指定した版数までの移行だけを当てた保存先を作る。
    /// 例えば `target = 8` は V9 を当てる前の状態を作る。
    #[doc(hidden)]
    pub fn create_up_to_version(
        location: StoreLocation,
        target: usize,
    ) -> Result<Self, StoreError> {
        Self::open_with(location, &schema::MIGRATIONS[..target])
    }

    /// `backup_dir` に今の内容の写しを作り、そのパスを返す。同じ名前のファイルがあれば断る。
    pub fn backup(&self, at: Timestamp) -> Result<std::path::PathBuf, StoreError> {
        backup_into_dir(&self.connection, &self.location.backup_dir, "deck", at)
    }

    /// 書き込みのトランザクション。先に書き込みの鍵を取る。
    pub(crate) fn write_transaction(&mut self) -> Result<Transaction<'_>, StoreError> {
        Ok(self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

/// この鍵で前に残した応答。
pub(crate) fn known_response(
    c: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<String>, StoreError> {
    let sql = "SELECT response FROM idempotency WHERE key = ?1";
    Ok(c.query_row(sql, [&key.0], |row| row.get(0)).optional()?)
}

/// 再送の鍵と応答を残す。
pub(crate) fn remember_response(
    c: &Connection,
    key: &IdempotencyKey,
    response: &str,
) -> Result<(), StoreError> {
    c.execute(
        "INSERT INTO idempotency(key, response) VALUES (?1, ?2)",
        params![key.0, response],
    )?;
    Ok(())
}

/// 出来事を順に当てはめて、最後の `rev` を返す。確定は呼ぶ側がする。
pub(crate) fn apply_events(
    tx: &Transaction<'_>,
    at: Timestamp,
    events: &[DeckEvent],
) -> Result<Rev, StoreError> {
    let mut rev = read::current_rev(tx)?;
    for event in events {
        rev = Rev(rev.0 + 1);
        write::apply(tx, rev, at, event)?;
    }
    Ok(rev)
}

/// [`apply_events`] と同じで、出来事ごとに割り当てた `rev` も返す（閉鎖のイベント固有の rev を捕まえる）。
pub(crate) fn apply_events_revs(
    tx: &Transaction<'_>,
    at: Timestamp,
    events: &[DeckEvent],
) -> Result<(Rev, Vec<Rev>), StoreError> {
    let mut rev = read::current_rev(tx)?;
    let mut revs = Vec::with_capacity(events.len());
    for event in events {
        rev = Rev(rev.0 + 1);
        write::apply(tx, rev, at, event)?;
        revs.push(rev);
    }
    Ok((rev, revs))
}

impl DeckStore for SqliteStore {
    fn write(&mut self, at: Timestamp, write: StoreWrite) -> Result<Rev, StoreError> {
        self.write_with_records(at, write, &[], None)
    }

    fn write_with_records(
        &mut self,
        at: Timestamp,
        write: StoreWrite,
        records: &[TrackRecord],
        decision_pack: Option<crate::DecisionPackCommit>,
    ) -> Result<Rev, StoreError> {
        let tx = self.write_transaction()?;
        if let Some(IdempotentResponse { key, .. }) = &write.response {
            let known: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM idempotency WHERE key = ?1)",
                [&key.0],
                |row| row.get(0),
            )?;
            if known {
                return Err(StoreError::idempotency_known(key));
            }
        }
        // 初めて記録するセッション。確定したら開始時刻を覚える（覚えにないと表を読み通して探すので）。
        let mut new_sessions = Vec::new();
        for event in &write.events {
            if let DeckEvent::SessionUpdated(session) = event
                && !new_sessions.contains(&session.id)
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                    [&session.id.0],
                    |row| row.get::<_, bool>(0),
                )?
            {
                new_sessions.push(session.id.clone());
            }
        }
        // 判断の説明パック（#246）：イベント適用の前に、厳格範囲の閉鎖のタグ・パック・登録を検査する。
        let plan = decision_explanation::plan(&tx, &write, decision_pack.as_ref())?;
        // 版を確かめて答える確認（#90）：経路のない確認や、もう答えの入った確認を開く書き込みは、ここで断る。
        approvals::open(&tx, at, &write.events, &write.approvals)?;
        let (rev, revs) = apply_events_revs(&tx, at, &write.events)?;
        decision_explanation::finish(&tx, at, &write, &plan, &revs)?;
        board::enqueue(&tx, at, &write.moves)?;
        send_queue::append(&tx, &write.queue)?;
        bot_outbox::append(&tx, &write.bot_queue)?;
        if let Some(IdempotentResponse { key, response }) = &write.response {
            tx.execute(
                "INSERT INTO idempotency(key, response) VALUES (?1, ?2)",
                params![key.0, response],
            )?;
        }
        provenance::record(&tx, at.unix_secs(), records)?;
        tx.commit()?;
        for id in &new_sessions {
            self.remember_started(id, at);
        }
        Ok(rev)
    }

    fn observe(
        &mut self,
        session: &SessionId,
        observation: SessionObservation,
    ) -> Result<(), StoreError> {
        let changed = self.connection.execute(
            "UPDATE sessions SET observed_at = ?1, observed_source = ?2 WHERE id = ?3",
            params![
                observation.at.unix_secs(),
                value::text(&observation.source)?,
                session.0
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    fn track_provenance(
        &self,
        track: &deck_api::TrackId,
    ) -> Result<deck_api::TrackProvenance, StoreError> {
        provenance::provenance(&self.connection, track)
    }

    fn session_rev(&self, session: &SessionId) -> Result<Option<Rev>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT rev FROM sessions WHERE id = ?1",
                [&session.0],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(Rev))
    }

    fn session_moved_at(
        &self,
        session: &SessionId,
        as_of: Rev,
    ) -> Result<Option<Timestamp>, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let revs = kept.moves.read(&tx, session, as_of)?;
        crate::base::moved_at(revs.iter().rev().map(|&rev| {
            let at = tx
                .prepare_cached("SELECT at FROM events WHERE rev = ?1")?
                .query_row([rev.0], |row| row.get(0))?;
            Ok((read::session_version(&tx, rev)?, value::time(at)?))
        }))
    }

    fn session_start(&self, session: &SessionId) -> Result<crate::SessionStart, StoreError> {
        read::session_start(&self.connection, session)
    }

    fn state(&self) -> Result<StoredState, StoreError> {
        // 途中でほかの接続が書いても、同じ時点の内容を読むようにまとめる。
        let tx = self.connection.unchecked_transaction()?;
        let revs = |sql: &str| read::many(&tx, sql, [], |row| Ok(Rev(row.get(0)?)));
        // 企画は最初に登録した順にする。Active やアイコンを変えても、並びが動かないようにする。
        let projects = revs(
            "SELECT rev FROM projects p ORDER BY
                 (SELECT min(v.rev) FROM project_versions v WHERE v.id = p.id)",
        )?
        .into_iter()
        .map(|rev| read::project(&tx, rev))
        .collect::<Result<_, _>>()?;
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let works = kept
            .works
            .read(revs("SELECT rev FROM works ORDER BY rev")?, |rev| {
                read::work(&tx, rev)
            })?;
        let bound = read::many(
            &tx,
            "SELECT b.*, e.at AS bound_at FROM bindings b LEFT JOIN events e ON e.rev = b.rev
             ORDER BY b.rev",
            [],
            |row| Ok((read::binding(row)?, value::time_opt(row.get("bound_at")?)?)),
        )?;
        let bound_at = bound
            .iter()
            .filter_map(|(binding, at)| Some((binding.clone(), (*at)?)))
            .collect();
        let bindings = bound.into_iter().map(|(binding, _)| binding).collect();
        let open = value::text(&AttentionStatus::Open)?;
        let open_ids = read::many(
            &tx,
            "SELECT a.id FROM attention a
             LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
             WHERE coalesce(r.status, a.status) = ?1 ORDER BY a.rev",
            [open],
            |row| Ok(AttentionId(row.get(0)?)),
        )?;
        let open_attention = open_ids
            .iter()
            .map(|id| read::attention(&tx, id))
            .collect::<Result<_, _>>()?;
        let agent_settings = revs("SELECT rev FROM agent_settings ORDER BY rev")?
            .into_iter()
            .map(|rev| read::agent_settings(&tx, rev))
            .collect::<Result<_, _>>()?;
        let idea_issue_settings = revs("SELECT rev FROM idea_issue_settings ORDER BY rev")?
            .into_iter()
            .map(|rev| read::idea_issue_setting(&tx, rev))
            .collect::<Result<_, _>>()?;
        let dot_approvals = revs("SELECT rev FROM dot_approvals ORDER BY rev")?
            .into_iter()
            .map(|rev| read::dot_approval(&tx, rev))
            .collect::<Result<_, _>>()?;
        let reports = revs("SELECT rev FROM reports ORDER BY rev")?
            .into_iter()
            .map(|rev| read::report(&tx, rev))
            .collect::<Result<_, _>>()?;
        let threads = read::thread_list(&tx)?;
        let mut sessions = read::current_sessions(&tx, |revs| {
            kept.sessions
                .read(revs, |rev| read::session_version(&tx, rev))
        })?;
        self.fill_started(&tx, &mut sessions)?;
        // Track は最初に作った順にする。列や題名を変えても、並びが動かないようにする。
        let created = kept.created.read(&tx)?;
        let mut current_tracks = read::many(
            &tx,
            "SELECT t.id, t.rev FROM tracks t JOIN track_versions now ON now.rev = t.rev
             WHERE now.archived_at IS NULL",
            [],
            |row| Ok((TrackId(row.get(0)?), Rev(row.get(1)?))),
        )?;
        // 表の並びは決まっていないので、必ず並べ直す。
        current_tracks.sort_by_key(|(id, _)| created.get(id).copied());
        let current_tracks = current_tracks.into_iter().map(|(_, rev)| rev).collect();
        let tracks = kept
            .tracks
            .read(current_tracks, |rev| read::track(&tx, rev))?;
        drop(kept);
        let merge_queue = revs("SELECT rev FROM merge_queue ORDER BY first_rev")?
            .into_iter()
            .map(|rev| read::merge_queue_entry(&tx, rev))
            .collect::<Result<_, _>>()?;
        let pr_reviews = revs("SELECT rev FROM pr_reviews ORDER BY first_rev")?
            .into_iter()
            .map(|rev| read::pr_review(&tx, rev))
            .collect::<Result<_, _>>()?;
        let attention_limits = attention_limits::read(&tx)?;
        Ok(StoredState {
            attention_limits,
            tracks,
            merge_queue,
            pr_reviews,
            reports,
            threads,
            rev: read::current_rev(&tx)?,
            projects,
            works,
            sessions,
            bindings,
            bound_at,
            open_attention,
            agent_settings,
            dot_approvals,
            idea_issue_settings,
        })
    }

    fn events_since(&self, since: Rev, limit: u32) -> Result<EventsSince, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let current = read::current_rev(&tx)?;
        // 出来事は捨てないので、続きを送れる最も古い rev は 1（空なら 0）。復元したあとは、復元より
        // 前の rev からの続きを送らず、スナップショットを取り直させる。
        let floor = read::restore_floor(&tx)?;
        let oldest_kept = if floor.0 > 0 {
            Rev(floor.0 + 1)
        } else {
            Rev(
                tx.query_row("SELECT coalesce(min(rev), 0) FROM events", [], |row| {
                    row.get(0)
                })?,
            )
        };
        if since > current || since.0.saturating_add(1) < oldest_kept.0 {
            return Ok(EventsSince::Gap { oldest_kept });
        }
        let rows = read::many(
            &tx,
            "SELECT rev, at, kind FROM events WHERE rev > ?1 ORDER BY rev LIMIT ?2",
            params![since.0, limit],
            |row| {
                Ok((
                    Rev(row.get(0)?),
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        let mut events = rows
            .into_iter()
            .map(|(rev, at, kind)| {
                Ok(EventEnvelope {
                    rev,
                    at: value::time(at)?,
                    event: read::event(&tx, rev, &kind)?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.fill_started(
            &tx,
            events
                .iter_mut()
                .filter_map(|envelope| match &mut envelope.event {
                    DeckEvent::SessionUpdated(session) => Some(session),
                    _ => None,
                }),
        )?;
        Ok(EventsSince::Events(events))
    }

    fn messages(
        &self,
        session: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<MessagePage, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        // after があれば古いほうから、なければ新しいほうから limit 件を取る。
        let forward = query.after.is_some();
        let sql = if forward {
            "SELECT rev FROM messages WHERE session = ?1 AND (?2 IS NULL OR seq < ?2)
                 AND (?3 IS NULL OR seq > ?3) ORDER BY seq ASC LIMIT ?4"
        } else {
            "SELECT rev FROM messages WHERE session = ?1 AND (?2 IS NULL OR seq < ?2)
                 AND (?3 IS NULL OR seq > ?3) ORDER BY seq DESC LIMIT ?4"
        };
        let mut revs = read::many(
            &tx,
            sql,
            params![
                session.0,
                query.before,
                query.after,
                i64::from(query.limit) + 1
            ],
            |row| Ok(Rev(row.get(0)?)),
        )?;
        let has_more = revs.len() > query.limit as usize;
        revs.truncate(query.limit as usize);
        if !forward {
            revs.reverse();
        }
        Ok(MessagePage {
            session: session.clone(),
            messages: revs
                .into_iter()
                .map(|rev| read::message(&tx, rev))
                .collect::<Result<_, _>>()?,
            has_more,
        })
    }

    fn said_gists(
        &self,
        session: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<crate::SaidGistPage, StoreError> {
        read::said_gists(
            &self.connection,
            session,
            query.before,
            query.after,
            query.limit,
        )
    }

    fn tool_calls(
        &self,
        session: &SessionId,
        names: &[&str],
        after: Option<u32>,
    ) -> Result<Vec<crate::ToolCall>, StoreError> {
        read::tool_calls(&self.connection, session, names, after)
    }

    fn tool_outputs(
        &self,
        session: &SessionId,
        calls: &[String],
        after: Option<u32>,
    ) -> Result<Vec<crate::ToolOutput>, StoreError> {
        read::tool_outputs(&self.connection, session, calls, after)
    }

    fn latest_messages(
        &self,
        sessions: &[SessionId],
    ) -> Result<std::collections::HashMap<SessionId, (u32, deck_api::Timestamp)>, StoreError> {
        read::latest_messages(&self.connection, sessions)
    }

    fn finished_turns(
        &self,
        since: deck_api::Timestamp,
        until: deck_api::Timestamp,
    ) -> Result<Vec<(deck_api::Timestamp, deck_api::TurnFinished)>, StoreError> {
        read::finished_turns(&self.connection, since, until)
    }

    fn finished_turns_after(
        &self,
        after: Rev,
    ) -> Result<Vec<(Rev, deck_api::TurnFinished)>, StoreError> {
        read::finished_turns_after(&self.connection, after)
    }

    fn track_columns(
        &self,
        since: deck_api::Timestamp,
        until: deck_api::Timestamp,
    ) -> Result<Vec<crate::TrackColumnAt>, StoreError> {
        read::track_columns(&self.connection, since, until)
    }

    fn timeline(&self, query: &TimelineQuery) -> Result<TimelinePage, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let mut revs = read::many(
            &tx,
            "SELECT rev FROM timeline WHERE (?1 IS NULL OR rev < ?1) ORDER BY rev DESC LIMIT ?2",
            params![query.before.map(|rev| rev.0), i64::from(query.limit) + 1],
            |row| Ok(Rev(row.get(0)?)),
        )?;
        let has_more = revs.len() > query.limit as usize;
        revs.truncate(query.limit as usize);
        Ok(TimelinePage {
            entries: revs
                .into_iter()
                .map(|rev| read::timeline_entry(&tx, rev))
                .collect::<Result<_, _>>()?,
            has_more,
        })
    }

    fn project_timeline(
        &self,
        scope: &TimelineScope,
        query: &TimelineQuery,
    ) -> Result<TimelinePage, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        // セッションの数は決まっていないので、JSON の配列で渡して json_each で開く。
        let sessions = serde_json::Value::from(
            scope
                .sessions
                .iter()
                .map(|session| session.0.as_str())
                .collect::<Vec<_>>(),
        )
        .to_string();
        let mut revs = read::many(
            &tx,
            "SELECT rev FROM timeline
             WHERE (?1 IS NULL OR rev < ?1)
               AND (work_project = ?2 OR session IN (SELECT value FROM json_each(?3)))
             ORDER BY rev DESC LIMIT ?4",
            params![
                query.before.map(|rev| rev.0),
                scope.project.0,
                sessions,
                i64::from(query.limit) + 1
            ],
            |row| Ok(Rev(row.get(0)?)),
        )?;
        let has_more = revs.len() > query.limit as usize;
        revs.truncate(query.limit as usize);
        Ok(TimelinePage {
            entries: revs
                .into_iter()
                .map(|rev| read::timeline_entry(&tx, rev))
                .collect::<Result<_, _>>()?,
            has_more,
        })
    }

    fn attention(&self, id: &AttentionId) -> Result<AttentionItem, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        read::attention(&tx, id)
    }

    fn closed_attention(&self, limit: u32) -> Result<Vec<AttentionItem>, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let open = value::text(&AttentionStatus::Open)?;
        let ids = read::many(
            &tx,
            "SELECT a.id FROM attention a
             LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
             WHERE coalesce(r.status, a.status) != ?1
             ORDER BY coalesce(a.resolution_rev, a.rev) DESC LIMIT ?2",
            params![open, limit],
            |row| Ok(AttentionId(row.get(0)?)),
        )?;
        ids.iter().map(|id| read::attention(&tx, id)).collect()
    }

    fn closed_attention_by_policy(
        &self,
        by_policy: bool,
        limit: u32,
    ) -> Result<Vec<AttentionItem>, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let open = value::text(&AttentionStatus::Open)?;
        // 印のない前の版の判断待ち（NULL）は、Deck が答えたものではない。
        let ids = read::many(
            &tx,
            "SELECT a.id FROM attention a
             LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
             WHERE coalesce(r.status, a.status) != ?1 AND (coalesce(a.by_policy, 0) != 0) = ?3
             ORDER BY coalesce(a.resolution_rev, a.rev) DESC LIMIT ?2",
            params![open, limit, by_policy],
            |row| Ok(AttentionId(row.get(0)?)),
        )?;
        ids.iter().map(|id| read::attention(&tx, id)).collect()
    }

    fn report(&self, id: &ReportId) -> Result<ProgressReport, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let rev: Option<i64> = tx
            .query_row("SELECT rev FROM reports WHERE id = ?1", [&id.0], |row| {
                row.get(0)
            })
            .optional()?;
        match rev {
            Some(rev) => read::report(&tx, Rev(rev)),
            None => Err(StoreError::NotFound),
        }
    }

    fn thread(&self, id: &ThreadId) -> Result<ThreadPage, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        read::thread(&tx, id)
    }

    fn thread_post(&self, id: &ThreadPostId) -> Result<ThreadPost, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        read::thread_post_by_id(&tx, id)
    }

    fn idempotent_response(&self, key: &IdempotencyKey) -> Result<Option<String>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT response FROM idempotency WHERE key = ?1",
                [&key.0],
                |row| row.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn location(dir: &Path) -> StoreLocation {
        StoreLocation {
            database: dir.join("deck.sqlite3"),
            backup_dir: dir.join("backups"),
        }
    }

    fn backups(location: &StoreLocation) -> usize {
        match fs::read_dir(&location.backup_dir) {
            Ok(entries) => entries.count(),
            Err(_) => 0,
        }
    }

    fn finished(models: &[&str]) -> DeckEvent {
        DeckEvent::TurnFinished(deck_api::TurnFinished {
            session: SessionId("s".into()),
            turn_id: None,
            is_error: false,
            stop_reason: None,
            duration_ms: 1,
            usage: deck_api::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
                cost_usd: 0.5,
            },
            models: models.iter().map(ToString::to_string).collect(),
        })
    }

    fn read_models(store: &SqliteStore) -> Vec<(f64, Vec<String>)> {
        store
            .finished_turns_after(Rev(0))
            .unwrap()
            .into_iter()
            .map(|(_, turn)| (turn.usage.cost_usd, turn.models))
            .collect()
    }

    #[test]
    fn a_turn_without_models_is_kept_as_null() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(location(dir.path())).unwrap();
        let now = Timestamp::from_unix_secs(1).unwrap();
        store.commit(now, vec![finished(&[])]).unwrap();
        let kept: Option<String> = store
            .connection
            .query_row("SELECT models FROM turns_finished", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, None);
        assert_eq!(read_models(&store), [(0.5, Vec::new())]);
    }

    #[test]
    fn unreadable_models_do_not_hide_the_cost_of_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(location(dir.path())).unwrap();
        let now = Timestamp::from_unix_secs(1).unwrap();
        for broken in ["[\"a\"", "{\"a\":1}", "[1]"] {
            store.commit(now, vec![finished(&["m"])]).unwrap();
            store
                .connection
                .execute(
                    "UPDATE turns_finished SET models = ?1
                     WHERE rev = (SELECT max(rev) FROM turns_finished)",
                    [broken],
                )
                .unwrap();
        }
        assert_eq!(read_models(&store), vec![(0.5, Vec::new()); 3]);
        let by_time = store
            .finished_turns(
                Timestamp::from_unix_secs(0).unwrap(),
                Timestamp::from_unix_secs(2).unwrap(),
            )
            .unwrap();
        assert_eq!(by_time.len(), 3);
    }

    #[test]
    fn creates_and_reopens_without_backup() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        let store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SUPPORTED);
        drop(store);
        SqliteStore::open(location.clone()).unwrap();
        assert_eq!(backups(&location), 0);
    }

    #[test]
    fn upgrading_takes_a_backup_of_the_old_version_first() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        drop(SqliteStore::open(location.clone()).unwrap());
        let next = [schema::MIGRATIONS, &["CREATE TABLE added(value TEXT);"]].concat();
        let store = SqliteStore::open_with(location.clone(), &next).unwrap();
        assert_eq!(
            store.schema_version().unwrap(),
            SchemaVersion(SUPPORTED.0 + 1)
        );
        let backup = fs::read_dir(&location.backup_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let old = Connection::open(backup).unwrap();
        let version: u32 = old
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SUPPORTED.0);
    }

    /// 版の番号は、増えた分だけを覚え足す。何度読んでも重ねない（#2451）。
    #[test]
    fn session_versions_are_remembered_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(location(dir.path())).unwrap();
        let add = |rev: i64, id: &str| {
            let sql = "INSERT INTO session_versions(rev, id) VALUES (?1, ?2)";
            store.connection.execute(sql, params![rev, id]).unwrap();
        };
        // 読むのは番号だけなので、ほかの欄のない表で足りる。
        let table = "PRAGMA foreign_keys = OFF; DROP TABLE session_versions;
            CREATE TABLE session_versions(rev INTEGER PRIMARY KEY, id TEXT NOT NULL);";
        store.connection.execute_batch(table).unwrap();
        let (s, t) = (SessionId("s".into()), SessionId("t".into()));
        let mut kept = SessionRevs::default();
        let mut read = |id: &SessionId, as_of: i64| {
            let revs = kept.read(&store.connection, id, Rev(as_of)).unwrap();
            revs.iter().map(|rev| rev.0).collect::<Vec<_>>()
        };
        add(1, "s");
        add(2, "t");
        assert_eq!(read(&s, 9), [1]);
        assert_eq!(read(&s, 9), [1]);
        add(5, "s");
        assert_eq!(read(&t, 9), [2]);
        assert_eq!(read(&s, 9), [1, 5]);
        assert_eq!(read(&s, 4), [1]);
        assert_eq!(read(&SessionId("none".into()), 9), [] as [i64; 0]);
    }

    fn min_reader_of(location: &StoreLocation) -> Option<u32> {
        schema::min_reader(&Connection::open(&location.database).unwrap()).unwrap()
    }

    #[test]
    fn min_reader_never_exceeds_the_supported_version() {
        const { assert!(schema::MIN_READER <= SUPPORTED.0) };
    }

    #[test]
    fn a_new_store_records_the_oldest_version_that_can_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        drop(SqliteStore::open(location.clone()).unwrap());
        assert_eq!(min_reader_of(&location), Some(schema::MIN_READER));
    }

    #[test]
    fn older_code_opens_a_newer_store_that_says_it_can() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        // 次の版が表を足すだけの移行を当てた（古い版でも読める）。
        let next = [schema::MIGRATIONS, &["CREATE TABLE added(value TEXT);"]].concat();
        drop(SqliteStore::open_with(location.clone(), &next).unwrap());
        assert_eq!(min_reader_of(&location), Some(schema::MIN_READER));

        // 今の版に戻しても、移行せず、印も下げずに開ける。
        let store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(
            store.schema_version().unwrap(),
            SchemaVersion(SUPPORTED.0 + 1)
        );
        store.state().unwrap();
        drop(store);
        assert_eq!(min_reader_of(&location), Some(schema::MIN_READER));

        // 写しも取れる。
        let backup = crate::backup_database(&location.database, &dir.path().join("copies"));
        assert!(backup.is_ok(), "{backup:?}");
    }

    #[test]
    fn a_store_without_the_record_is_not_opened_by_older_code() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        drop(SqliteStore::open(location.clone()).unwrap());
        // この決まりより前の版が新しい移行を当てた保存先（印の表がない）。
        Connection::open(&location.database)
            .unwrap()
            .execute_batch(&format!(
                "DROP TABLE deck_compat; PRAGMA user_version = {};",
                SUPPORTED.0 + 1
            ))
            .unwrap();
        assert!(matches!(
            SqliteStore::open(location),
            Err(StoreError::NewerSchema { .. })
        ));
    }

    /// 開くだけでは下げない（理由がなくなったときに下げるのは、理由ごとの計算だけ。`bot_control.rs`）。
    #[test]
    fn opening_never_lowers_min_reader() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        drop(SqliteStore::open(location.clone()).unwrap());
        Connection::open(&location.database)
            .unwrap()
            .execute("UPDATE deck_compat SET min_reader = ?1", [SUPPORTED.0 + 1])
            .unwrap();
        drop(SqliteStore::open(location.clone()).unwrap());
        assert_eq!(min_reader_of(&location), Some(SUPPORTED.0 + 1));
    }

    #[test]
    fn version_1_is_upgraded_and_keeps_its_events() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        let v1 = SqliteStore::open_with(location.clone(), &schema::MIGRATIONS[..1]).unwrap();
        v1.connection
            .execute(
                "INSERT INTO events(rev, at, kind) VALUES (1, 0, 'turn_finished')",
                [],
            )
            .unwrap();
        drop(v1);
        let store = SqliteStore::open(location).unwrap();
        assert_eq!(store.schema_version().unwrap(), SUPPORTED);
        assert_eq!(store.state().unwrap().rev, Rev(1));
    }

    #[test]
    fn projects_saved_before_version_6_become_active_without_icons() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        let v5 = SqliteStore::open_with(location.clone(), &schema::MIGRATIONS[..5]).unwrap();
        v5.connection
            .execute_batch(
                "INSERT INTO events(rev, at, kind) VALUES (1, 0, 'project_updated');
                 INSERT INTO project_versions(rev, id, name, board_column)
                     VALUES (1, 'P1', 'one', 'idea');
                 INSERT INTO projects(id, rev) VALUES ('P1', 1);",
            )
            .unwrap();
        drop(v5);
        let store = SqliteStore::open(location.clone()).unwrap();
        let projects = store.state().unwrap().projects;
        assert_eq!(projects.len(), 1);
        assert!(projects[0].active);
        assert_eq!(projects[0].icon_version, None);
        assert_eq!(backups(&location), 1);
    }

    #[test]
    fn failed_migration_keeps_the_old_version() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        drop(SqliteStore::open(location.clone()).unwrap());
        let broken = [
            schema::MIGRATIONS,
            &["CREATE TABLE half(value TEXT); THIS IS NOT SQL;"],
        ]
        .concat();
        assert!(SqliteStore::open_with(location.clone(), &broken).is_err());
        let store = SqliteStore::open(location).unwrap();
        assert_eq!(store.schema_version().unwrap(), SUPPORTED);
        let half: i64 = store
            .connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'half'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(half, 0);
    }

    #[test]
    fn newer_and_foreign_files_are_refused_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let location = location(dir.path());
        drop(SqliteStore::open(location.clone()).unwrap());
        // 新しい版が「古い版では読めない」と書いた保存先。
        Connection::open(&location.database)
            .unwrap()
            .execute_batch("PRAGMA user_version = 99; UPDATE deck_compat SET min_reader = 99;")
            .unwrap();
        let before = fs::read(&location.database).unwrap();
        assert!(matches!(
            SqliteStore::open(location.clone()),
            Err(StoreError::NewerSchema {
                found: SchemaVersion(99),
                ..
            })
        ));
        assert_eq!(fs::read(&location.database).unwrap(), before);

        // 旧実装の catalog は user_version が 2 で、application_id がない。
        let old = dir.path().join("catalog.sqlite3");
        Connection::open(&old)
            .unwrap()
            .execute_batch(
                "CREATE TABLE projects(id TEXT PRIMARY KEY, json TEXT NOT NULL);
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        let before = fs::read(&old).unwrap();
        let foreign = StoreLocation {
            database: old.clone(),
            ..location.clone()
        };
        assert!(matches!(
            SqliteStore::open(foreign.clone()),
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(fs::read(&old).unwrap(), before);

        fs::write(&old, b"not a database").unwrap();
        assert!(SqliteStore::open(foreign).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"not a database");
        assert_eq!(backups(&location), 0);
    }
}
