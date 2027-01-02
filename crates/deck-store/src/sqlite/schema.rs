//! 表の定義と版の移行。
//!
//! 出来事は [`events`] の1行と、種類ごとの表の行（`rev` が同じ）に分けて持つ。企画・作業・
//! セッションは版（`*_versions`）を残し、今の状態は最新の版を指す行（`projects` など）で表す。
//! このため、出来事の記録と今の状態で同じ値を二重に持たない。

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::{SchemaVersion, StoreError};

/// Deck の保存の形式の印（`PRAGMA application_id`）。旧実装の `catalog.sqlite3` は 0 のままで、
/// `user_version` が重なるため、この印で見分ける。
pub(crate) const APPLICATION_ID: i64 = 0x4445_4b32; // "DEK2"

/// 版 n の保存先を作るまでの SQL。添字 i が版 i から版 i+1 への移行。**公開した版の SQL は書き換えない。**
pub(crate) const MIGRATIONS: &[&str] = &[
    V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17, V18, V19, V20, V21,
    V22, V23, V24, V25, V26, V27, V28, V29, V30, V31, V32, V33, V34, V35, V36, V37, V38, V39, V40,
    V41, V42, V43, V44, V45, V46, V47, V48, V49, V50, V51,
];

pub(crate) const SUPPORTED: SchemaVersion = SchemaVersion(MIGRATIONS.len() as u32);

/// このコードが書いた保存先を読める、最も古い版（その版のコードが知っている `user_version`）。
///
/// 切り替えのあとに前の版のサービスへすぐ戻せるように、移行は古い版でも読める形（表・NULL を許す
/// 列・索引を足すだけ）で入れ、この値は変えない。古い版が読めない移行（列を消す・名前や意味を変える、
/// 既定値のない NOT NULL の列を足す、行を書き換えるなど）を足すときだけ、この値をその移行の版に上げる。
/// 上げた版へ切り替えたあとに戻すには、移行の前に取った写し（`backups/deck-v<n>-*.sqlite3`）から
/// 復元する。決まりの全体は `docs/data-compat.md`。
pub(crate) const MIN_READER: u32 = 22;

/// 判断の説明パックの移行（#246）の版。この移行は表を足すだけで [`MIN_READER`] を上げないが、区分を
/// 初めて ON にした取引で、保存先の `min_reader` をこの版に上げる（`set_decision_scopes`）。
pub(crate) const DECISION_EXPLANATION_VERSION: u32 = 43;

/// bot の一時停止の移行（#773）の版。停止中など、この表を知らない版に開かせてはいけない間だけ、`min_reader` を
/// この版にする（`bot_control::update_min_reader`）。
pub(crate) const BOT_CONTROL_VERSION: u32 = 45;
/// Codex のための表（`approvals`・`send_queue_marks`・`executor_bindings`）を足した版（#90）。
const EXECUTOR_VERSION: u32 = 46;

/// Codex のための表がある版か。表を足す前の版の形の保存先（前の版の挙動を確かめる試験）でだけ偽。移行済みなのに表が
/// ないことは、開くときに [`check_added_tables`] が断る。
pub(crate) fn has_executor_tables(connection: &Connection) -> Result<bool, StoreError> {
    let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(version >= EXECUTOR_VERSION)
}

/// Codex のための表に書く口は、表のない保存先では動かない（書いたことにすると、二度渡したり、守りが抜けたりする）。
pub(crate) fn require_executor_tables(connection: &Connection) -> Result<(), StoreError> {
    match has_executor_tables(connection)? {
        true => Ok(()),
        false => Err(StoreError::Conflict(
            "この版の保存先には、Codex のための記録を書けない".into(),
        )),
    }
}

/// 作業フォルダの守り（`executor_bindings`）を知る最初の版（#90）。守りの行が残っている間は、これより古い版に保存先を
/// 開かせない（`bot_control::update_min_reader`）。
pub(crate) const EXECUTOR_GUARD_VERSION: u32 = 47;

/// 読める最も古い版を書いておく表。移行（`user_version`）とは別に持ち、版を進めない。
/// この表を知らない版は、この表を読まずに無視する。
const COMPAT_TABLE: &str = "
CREATE TABLE IF NOT EXISTS deck_compat (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    min_reader INTEGER NOT NULL
);
";

/// 企画の種類のタグ。表を足すだけで、既存の企画は種類なしになる。色は保存せず、読むときに
/// `deck_api::project_tone` で作る。
const V15: &str = "
CREATE TABLE project_version_kinds (
    rev INTEGER NOT NULL REFERENCES project_versions(rev),
    pos INTEGER NOT NULL,
    kind TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
";

/// PR の CI と、取得元の状態の「送っていない変更の件数」。列を足すだけで、既存の行は値なしになる。
const V12: &str = "
ALTER TABLE work_versions ADD COLUMN pr_ci TEXT;
ALTER TABLE source_status_events ADD COLUMN held_writes INTEGER;
";

/// 企画の Active とアイコンの版。列を足すだけで、既存の企画は Active、アイコンなしになる。
/// アイコンの画像は表に入れず、[`crate::IconStore`] のファイルに置く。
const V6: &str = "
ALTER TABLE project_versions ADD COLUMN active INTEGER NOT NULL DEFAULT 1;
ALTER TABLE project_versions ADD COLUMN icon_version TEXT;
";

/// スレッドの起点と、スレッドの会話のセッション。列と表を足すだけで、既存のスレッドは企画の
/// チャンネルの、起点の発言がないスレッドになる。
///
/// - `threads.track` が NULL なら企画（`project`）のチャンネル、そうでなければその Track のチャンネル。
/// - `origin_session` と `origin_seq` は起点の発言。両方あるか、両方 NULL。
/// - `thread_sessions` は1つのスレッドに1行で、`event_rev` は出来事の再送に使う。
const V16: &str = "
ALTER TABLE threads ADD COLUMN track TEXT;
ALTER TABLE threads ADD COLUMN origin_session TEXT;
ALTER TABLE threads ADD COLUMN origin_seq INTEGER;
CREATE TABLE thread_sessions (
    event_rev INTEGER PRIMARY KEY REFERENCES events(rev),
    thread TEXT NOT NULL UNIQUE REFERENCES threads(id),
    session TEXT NOT NULL
);
";

/// Track（Issue・PR・書類・会話をまとめた単位）と、GitHub Projects への反映。表を足すだけ。
///
/// - `track_versions` などは Work と同じ版ごとの記録で、`tracks` が今の版を指す。カードの計算した欄
///   （`activity` など）は持たず、deck-service が読むときに計算する。行は消さず、しまった Track は
///   `archived_at` に時刻が入る。
/// - `track_items` は（owner、repo、番号）から、しまっていない Track を引く。1つの Issue・PR は高々1つの
///   Track に入る。owner と repo は小文字にそろえて入れる。
/// - セッションと Track の紐づけは `bindings` の `target_kind = 'track'` で、Track の id を `project` に入れる。
/// - `board_items` は GitHub Projects の項目の対応、`board_outbox` は GitHub へ書く列の変更の待ち行列。
///   どちらも Project（`board_owner`、`board_number`）ごとに分ける。`seq` は AUTOINCREMENT で、消した番号を
///   使い回さない（送っている間に積み直した変更を見分ける）。
const V11: &str = "
CREATE TABLE track_versions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    board_column TEXT NOT NULL,
    priority TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    archived_at INTEGER
);
CREATE TABLE track_version_tags (
    rev INTEGER NOT NULL REFERENCES track_versions(rev),
    pos INTEGER NOT NULL,
    tag TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
CREATE TABLE track_version_links (
    rev INTEGER NOT NULL REFERENCES track_versions(rev),
    pos INTEGER NOT NULL,
    kind TEXT NOT NULL,
    origin TEXT NOT NULL,
    owner TEXT,
    repo TEXT,
    number INTEGER,
    path TEXT,
    PRIMARY KEY (rev, pos)
);
CREATE TABLE tracks (
    id TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES track_versions(rev)
);
CREATE TABLE track_items (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    track TEXT NOT NULL REFERENCES tracks(id),
    PRIMARY KEY (owner, repo, number)
);
CREATE INDEX track_items_track ON track_items(track);

CREATE TABLE board_items (
    board_owner TEXT NOT NULL,
    board_number INTEGER NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    project_item_id TEXT NOT NULL,
    status TEXT,
    github_updated_at INTEGER NOT NULL,
    PRIMARY KEY (board_owner, board_number, owner, repo, number)
);
CREATE TABLE board_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    board_owner TEXT NOT NULL,
    board_number INTEGER NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    board_column TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    last_error TEXT,
    enqueued_at INTEGER NOT NULL,
    UNIQUE (board_owner, board_number, owner, repo, number)
);
CREATE INDEX board_outbox_next_at ON board_outbox(next_at);
";

/// スレッドの投稿の下書き。出来事ごとに1行（`event_rev` が主キー）。イベントリプレイのため
/// 全履歴を残す。投稿ごとの最新の下書きは `event_rev` の最大値で求める。
const V10: &str = "
CREATE TABLE thread_post_drafts (
    event_rev INTEGER PRIMARY KEY REFERENCES events(rev),
    post_id TEXT NOT NULL REFERENCES thread_posts(id),
    text TEXT NOT NULL,
    state TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX thread_post_drafts_post_id ON thread_post_drafts(post_id);
";

/// 報告のスレッド。`thread_created` で1件のスレッドと最初の投稿を作る。`thread_post_added` で
/// 既存のスレッドに投稿を追加する。既存の報告はスレッドに移行する。
/// `created_rev`・`event_rev` は出来事の再送に使う。移行した行は `reports` の `rev` を使う。
const V9: &str = "
CREATE TABLE threads (
    id TEXT PRIMARY KEY,
    created_rev INTEGER NOT NULL,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE thread_posts (
    id TEXT PRIMARY KEY,
    event_rev INTEGER,
    thread TEXT NOT NULL REFERENCES threads(id),
    pos INTEGER NOT NULL,
    body TEXT NOT NULL,
    author TEXT,
    media_kind TEXT,
    content_type TEXT,
    size_bytes INTEGER,
    width INTEGER,
    height INTEGER,
    posted_at INTEGER NOT NULL,
    UNIQUE(thread, pos)
);
INSERT INTO threads (id, created_rev, project, title, created_at)
    SELECT id, rev, project, title, posted_at FROM reports;
INSERT INTO thread_posts (id, event_rev, thread, pos, body, author, media_kind, content_type, size_bytes, width, height, posted_at)
    SELECT id, rev, id, 0, summary, author, media_kind, content_type, size_bytes, width, height, posted_at FROM reports;
";

/// 節目の報告（`report_posted`）。ファイルの本体はデータのフォルダに置き、ここには持たない。
const V8: &str = "
CREATE TABLE reports (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL UNIQUE,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    author TEXT,
    posted_at INTEGER NOT NULL,
    media_kind TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL
);
CREATE TABLE report_links (
    rev INTEGER NOT NULL REFERENCES reports(rev),
    pos INTEGER NOT NULL,
    kind TEXT NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    PRIMARY KEY (rev, pos)
);
";

/// 企画とセッションのモデルと推論の強さの設定。`agent_settings` は今の値の版を指し、消した先の行は消す。
const V4: &str = "
CREATE TABLE agent_settings_events (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    model TEXT,
    effort TEXT
);
CREATE TABLE agent_settings (
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    rev INTEGER NOT NULL REFERENCES agent_settings_events(rev),
    PRIMARY KEY (target_kind, target_id)
);
";

/// セッションを起動したときの推論の強さ。列を足すだけで、既存の行は NULL のまま。
const V7: &str = "
ALTER TABLE session_versions ADD COLUMN effort TEXT;
";

/// 統括 dot の索引と世代の履歴。記憶と引き継ぎの本文は Markdown のファイルに置き、ここにはファイル名を
/// 持つ。表を足すだけ。
const V5: &str = "
CREATE TABLE coordinators (
    id TEXT PRIMARY KEY,
    project TEXT,
    created_at INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    session TEXT,
    generation_started_at INTEGER,
    used INTEGER NOT NULL,
    context_tokens INTEGER,
    last_handoff_at INTEGER,
    last_handoff_file TEXT,
    last_error TEXT
);
CREATE TABLE coordinator_sessions (
    coordinator TEXT NOT NULL REFERENCES coordinators(id),
    session TEXT NOT NULL,
    generation INTEGER NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    reason TEXT,
    handoff_file TEXT,
    PRIMARY KEY (coordinator, session)
);
";

/// 権限の確認の `block_id`（入力の全文を取る ID）。列を足すだけで、既存の行は NULL のまま。
const V3: &str = "
ALTER TABLE attention ADD COLUMN permission_block_id TEXT;
";

/// 取得元の状態の出来事（`source_updated`）の中身。今の状態は deck-service がメモリで持つので、
/// 出来事の記録だけを残す。
const V2: &str = "
CREATE TABLE source_status_events (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    source TEXT NOT NULL,
    state TEXT NOT NULL,
    last_success_at INTEGER,
    message TEXT
);
";

const V1: &str = "
-- バックアップから復元するたびに1行増える。以後の rev は floor より後にする。復元の前に配った rev を
-- 中身の違う出来事に割り当て直すと、クライアントが食い違いに気づけないため。
CREATE TABLE restores (
    floor INTEGER NOT NULL
);

CREATE TABLE events (
    rev INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL
);

CREATE TABLE project_versions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    board_column TEXT NOT NULL,
    priority TEXT,
    updated_at INTEGER
);
CREATE TABLE project_version_tags (
    rev INTEGER NOT NULL REFERENCES project_versions(rev),
    pos INTEGER NOT NULL,
    tag TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
CREATE TABLE project_version_repos (
    rev INTEGER NOT NULL REFERENCES project_versions(rev),
    pos INTEGER NOT NULL,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES project_versions(rev)
);

CREATE TABLE work_versions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    project TEXT NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    issue INTEGER NOT NULL,
    title TEXT NOT NULL,
    board_column TEXT NOT NULL,
    priority TEXT,
    pr_number INTEGER,
    pr_url TEXT,
    pr_state TEXT,
    pr_head_sha TEXT,
    updated_at INTEGER
);
CREATE TABLE work_version_tags (
    rev INTEGER NOT NULL REFERENCES work_versions(rev),
    pos INTEGER NOT NULL,
    tag TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
CREATE TABLE works (
    project TEXT NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    issue INTEGER NOT NULL,
    rev INTEGER NOT NULL REFERENCES work_versions(rev),
    PRIMARY KEY (project, owner, repo, issue)
);

CREATE TABLE session_versions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL,
    provider TEXT NOT NULL,
    role TEXT,
    owned_pid INTEGER,
    external_source TEXT,
    state TEXT NOT NULL,
    observed_at INTEGER,
    observed_source TEXT,
    freshness TEXT NOT NULL,
    host TEXT NOT NULL,
    cwd TEXT,
    name TEXT,
    model TEXT,
    permission_mode TEXT,
    cli_version TEXT,
    parent TEXT,
    input_tokens INTEGER,
    output_tokens INTEGER,
    cache_read_tokens INTEGER,
    cost_usd REAL,
    context_tokens INTEGER,
    last_message_preview TEXT
);
-- observed_at と observed_source は observe で書き換える今の観測。版の側は出来事の時点の値。
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES session_versions(rev),
    observed_at INTEGER,
    observed_source TEXT
);

-- binding_added と binding_removed の中身。どちらかは events.kind で分かる。
-- 企画への紐づけは owner と repo を空、issue を 0 にする。
CREATE TABLE binding_events (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    target_kind TEXT NOT NULL,
    project TEXT NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    issue INTEGER NOT NULL,
    session TEXT NOT NULL
);
CREATE TABLE bindings (
    target_kind TEXT NOT NULL,
    project TEXT NOT NULL,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    issue INTEGER NOT NULL,
    session TEXT NOT NULL,
    rev INTEGER NOT NULL REFERENCES binding_events(rev),
    PRIMARY KEY (target_kind, project, owner, repo, issue, session)
);

CREATE TABLE messages (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    session TEXT NOT NULL,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL,
    at INTEGER NOT NULL,
    turn_id TEXT,
    uuid TEXT,
    parent_uuid TEXT,
    parent_tool_use_id TEXT,
    UNIQUE (session, seq)
);
CREATE TABLE message_blocks (
    rev INTEGER NOT NULL REFERENCES messages(rev),
    pos INTEGER NOT NULL,
    kind TEXT NOT NULL,
    block_id TEXT,
    tool_use_id TEXT,
    name TEXT,
    text TEXT,
    is_error INTEGER,
    shown_chars INTEGER,
    total_bytes INTEGER,
    media_type TEXT,
    omit_reason TEXT,
    PRIMARY KEY (rev, pos)
);

CREATE TABLE turns_finished (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    session TEXT NOT NULL,
    turn_id TEXT,
    is_error INTEGER NOT NULL,
    stop_reason TEXT,
    duration_ms INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cost_usd REAL NOT NULL
);

-- 判断待ちの回答。開いた出来事か閉じた出来事の rev ごとに持つ。
CREATE TABLE answers (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    kind TEXT NOT NULL,
    text TEXT,
    remember INTEGER
);
CREATE TABLE answer_indexes (
    rev INTEGER NOT NULL REFERENCES answers(rev),
    pos INTEGER NOT NULL,
    choice INTEGER NOT NULL,
    PRIMARY KEY (rev, pos)
);
-- 開いたときの値。閉じたあとの値は resolution_rev が指す attention_resolutions にある。
CREATE TABLE attention (
    id TEXT PRIMARY KEY,
    rev INTEGER NOT NULL UNIQUE REFERENCES events(rev),
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    ask TEXT NOT NULL,
    multi_select INTEGER NOT NULL,
    recommended INTEGER,
    work_project TEXT,
    work_owner TEXT,
    work_repo TEXT,
    work_issue INTEGER,
    session TEXT,
    permission_request_id TEXT,
    permission_tool_name TEXT,
    permission_tool_use_id TEXT,
    permission_input_preview TEXT,
    permission_shown_chars INTEGER,
    permission_total_bytes INTEGER,
    permission_blocked_path TEXT,
    created_at INTEGER NOT NULL,
    resolved_at INTEGER,
    resolution_rev INTEGER REFERENCES attention_resolutions(rev)
);
CREATE TABLE attention_options (
    rev INTEGER NOT NULL REFERENCES attention(rev),
    pos INTEGER NOT NULL,
    label TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
CREATE TABLE attention_resolutions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL REFERENCES attention(id),
    status TEXT NOT NULL,
    resolved_at INTEGER NOT NULL
);

CREATE TABLE timeline (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    summary TEXT NOT NULL,
    work_project TEXT,
    work_owner TEXT,
    work_repo TEXT,
    work_issue INTEGER,
    session TEXT
);

-- 再送の鍵。response はサービスが作った応答の文字列で、保存の側は中身を読まない。
CREATE TABLE idempotency (
    key TEXT PRIMARY KEY,
    response TEXT NOT NULL
);

-- ここから下は旧形式から移した、新しい型に置き場のないデータ。
-- issue が 0 の行は企画そのものを指す。
CREATE TABLE legacy_projects (
    project TEXT PRIMARY KEY,
    implementation_project TEXT NOT NULL,
    next_action TEXT,
    source_kind TEXT,
    source_captured_at INTEGER
);
CREATE TABLE legacy_evidence_links (
    project TEXT NOT NULL REFERENCES legacy_projects(project),
    pos INTEGER NOT NULL,
    url TEXT NOT NULL,
    PRIMARY KEY (project, pos)
);
CREATE TABLE legacy_issues (
    project TEXT NOT NULL REFERENCES legacy_projects(project),
    issue INTEGER NOT NULL,
    pr_url TEXT,
    waiting_for_decision INTEGER NOT NULL,
    decision_reason TEXT,
    PRIMARY KEY (project, issue)
);
CREATE TABLE legacy_codex_links (
    project TEXT NOT NULL REFERENCES legacy_projects(project),
    issue INTEGER NOT NULL,
    chat_id TEXT NOT NULL,
    host TEXT NOT NULL,
    mock INTEGER NOT NULL,
    app_url TEXT,
    PRIMARY KEY (project, issue)
);
-- 旧実装の Claude の紐づけは claude.ai の session_... で、SessionId（Claude Code の UUID）とは別。
CREATE TABLE legacy_claude_links (
    project TEXT NOT NULL REFERENCES legacy_projects(project),
    issue INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY (project, issue)
);
CREATE TABLE legacy_branches (
    project TEXT NOT NULL REFERENCES legacy_projects(project),
    branch INTEGER NOT NULL,
    parent INTEGER,
    title TEXT NOT NULL,
    collapsed INTEGER NOT NULL,
    issue INTEGER,
    note TEXT,
    log TEXT,
    PRIMARY KEY (project, branch)
);
CREATE TABLE legacy_documents (
    project TEXT NOT NULL REFERENCES legacy_projects(project),
    pos INTEGER NOT NULL,
    path TEXT NOT NULL,
    markdown TEXT NOT NULL,
    PRIMARY KEY (project, pos)
);
";

/// UI pick の指示メモと、企画ごとの mod の設定。表を足すだけ。指示メモは型ごと JSON で持ち、並べて引く
/// 列だけを分ける。指示メモに添える画像は表に入れず、[`crate::PickImageStore`] のファイルに置く。
const V13: &str = "
CREATE TABLE project_mods (
    project TEXT NOT NULL,
    kind TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    config TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project, kind)
);
CREATE TABLE ui_notes (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    note TEXT NOT NULL
);
CREATE INDEX ui_notes_by_project ON ui_notes(project, created_at);
";

/// 企画の dot の書き込みの承認の設定。`manual` は「手動」にした種類の JSON の配列。`dot_approvals` は
/// 今の値の版を指し、すべて「自動」に戻した企画の行は消す。
const V14: &str = "
CREATE TABLE dot_approval_events (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    project TEXT NOT NULL,
    manual TEXT NOT NULL
);
CREATE TABLE dot_approvals (
    project TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES dot_approval_events(rev)
);
";

/// 企画の「Idea を Issue にするときの設定」。`idea_issue_settings` は今の値の版を指し、既定（manual）に
/// 戻した企画の行は消す。表を足すだけ。
const V17: &str = "
CREATE TABLE idea_issue_setting_events (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    project TEXT NOT NULL,
    mode TEXT NOT NULL
);
CREATE TABLE idea_issue_settings (
    project TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES idea_issue_setting_events(rev)
);
";

/// Track の依存（前の Track）と、前の Track が終わったら作業のセッションを自動で始める設定。
/// 表と列を足すだけで、既存の Track は依存なし、自動で始めない。
///
/// - `track_version_after` は Track の版ごとの前の Track（`pos` の順）。
/// - `auto_start` が 0 なら自動で始めない（`auto_start_*` は NULL）。`auto_started_at` があれば始めた
///   （または始めようとした）結果で、`auto_started_session` と `auto_start_error` のどちらかを持つ。
const V18: &str = "
CREATE TABLE track_version_after (
    rev INTEGER NOT NULL REFERENCES track_versions(rev),
    pos INTEGER NOT NULL,
    track TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
ALTER TABLE track_versions ADD COLUMN auto_start INTEGER NOT NULL DEFAULT 0;
ALTER TABLE track_versions ADD COLUMN auto_start_prompt TEXT;
ALTER TABLE track_versions ADD COLUMN auto_started_at INTEGER;
ALTER TABLE track_versions ADD COLUMN auto_started_session TEXT;
ALTER TABLE track_versions ADD COLUMN auto_start_error TEXT;
";

/// マージキュー。1件の版は JSON（`deck_api::MergeQueueEntry`）で持ち、`merge_queue` は今の版と、
/// 最初に入れた版（並べる順）を指す。表を足すだけ。
const V19: &str = "
CREATE TABLE merge_queue_versions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL,
    body TEXT NOT NULL
);
CREATE TABLE merge_queue (
    id TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES merge_queue_versions(rev),
    first_rev INTEGER NOT NULL REFERENCES merge_queue_versions(rev)
);
";

/// マージキューの前のレビュー。1件の版は JSON（`deck_api::PrReview`）で持ち、`pr_reviews` は今の版と、
/// 最初の版（並べる順）を指す。表を足すだけ。
const V20: &str = "
CREATE TABLE pr_review_versions (
    rev INTEGER PRIMARY KEY REFERENCES events(rev),
    id TEXT NOT NULL,
    body TEXT NOT NULL
);
CREATE TABLE pr_reviews (
    id TEXT PRIMARY KEY,
    rev INTEGER NOT NULL REFERENCES pr_review_versions(rev),
    first_rev INTEGER NOT NULL REFERENCES pr_review_versions(rev)
);
";

/// 送る欄の順番待ち。渡した発言は消すので、版は残さない。`seq` が渡す順で、本文を書き直しても
/// 変えない。`target_kind` は `session` か `coordinator`。表を足すだけ。
const V21: &str = "
CREATE TABLE send_queue (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    target_kind TEXT NOT NULL,
    target TEXT NOT NULL,
    text TEXT NOT NULL,
    queued_at INTEGER NOT NULL
);
CREATE INDEX send_queue_by_target ON send_queue(target_kind, target, seq);
";

/// Track の区画（`deck_api::Track::lanes`）。Track の版ごとの区画を `pos` の順に持つ。表を足すだけで、
/// 既存の Track は区画なし。
const V22: &str = "
CREATE TABLE track_version_lanes (
    rev INTEGER NOT NULL REFERENCES track_versions(rev),
    pos INTEGER NOT NULL,
    lane TEXT NOT NULL,
    PRIMARY KEY (rev, pos)
);
";

/// 判断待ちの期限・期限切れのときの既定・前提の印・出し直す前の判断待ちと、答えではない理由で閉じた
/// ときの理由。NULL を許す列を足すだけで、既存の判断待ちは期限なし・`hold`（`on_timeout` が NULL）、
/// 既存の閉じた記録は理由なしになる。
const V23: &str = "
ALTER TABLE attention ADD COLUMN deadline INTEGER;
ALTER TABLE attention ADD COLUMN on_timeout TEXT;
ALTER TABLE attention ADD COLUMN premise TEXT;
ALTER TABLE attention ADD COLUMN replaces TEXT;
ALTER TABLE attention_resolutions ADD COLUMN resolution TEXT;
";

/// 判断待ちのリスクの段階と、リスクの段階の設定で Deck が聞かずに答えた印。NULL を許す列を足すだけで、
/// 既存の判断待ちは段階なし・印なしになる。
const V24: &str = "
ALTER TABLE attention ADD COLUMN risk TEXT;
ALTER TABLE attention ADD COLUMN by_policy INTEGER;
";

/// 作業の PR の出どころ（`deck_api::PrRef::origin`）。NULL を許す列を足すだけで、既存の行と前の版が
/// 書いた行は出どころなし（3つの列のどれかが NULL なら持たない）になり、次の取得で埋まる。
const V25: &str = "
ALTER TABLE work_versions ADD COLUMN pr_author TEXT;
ALTER TABLE work_versions ADD COLUMN pr_head_branch TEXT;
ALTER TABLE work_versions ADD COLUMN pr_cross_repo INTEGER;
";

/// 作業セッションの起動に使った AI の構成（別リポジトリの名前と commit、起動の時刻）。表を足すだけで、
/// 既存の表へは外部キーを張らない。前の版は知らずに無視し、前の版で起動したセッションは行を持たない。
const V26: &str = "
CREATE TABLE session_agent_configs (
    session TEXT NOT NULL,
    name TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX session_agent_configs_by_session ON session_agent_configs(session);
";

/// 企画ごとに選んだハーネス（#296）。表を足すだけなので、前の版でも読める。
const V27: &str = "
CREATE TABLE project_harness (
    project TEXT PRIMARY KEY,
    repo TEXT NOT NULL,
    name TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// GitHub へ書く待ちに、採用のラベルを付ける・外すを足す（`docs/github.md`）。NULL を許す列を足す
/// だけなので、前の版でも読める。前の版が積み直した待ちは NULL（ラベルに触らない）になる。
const V28: &str = "
ALTER TABLE board_outbox ADD COLUMN adopted_label INTEGER;
";

/// 作業の Issue を書いた外の人（`deck_api::WorkSummary::outside_author`、#319）。NULL を許す列を足す
/// だけなので、前の版でも読める。既存の行と前の版が書いた行は外の人なし（Deck の Issue）になり、次の
/// 取得で埋まる。
const V29: &str = "
ALTER TABLE work_versions ADD COLUMN outside_author TEXT;
";

/// Track ごとの作業のモデル（`deck_api::Track::model`、#308）。NULL を許す列を足すだけなので、前の版でも
/// 読める。既存の行と前の版が書いた行はモデルなし（継承）になる。
const V30: &str = "
ALTER TABLE track_versions ADD COLUMN model TEXT;
";

/// Idea の作業の精査と保留（`deck_api::WorkSummary::triage`、#163）。Issue のコメントから読んだ写しを
/// JSON で持つ。NULL を許す列を足すだけなので、前の版でも読める。既存の行と前の版が書いた行は精査なしに
/// なり、次の取得で埋まる。
const V31: &str = "
ALTER TABLE work_versions ADD COLUMN triage TEXT;
";

/// 再起動のあと、Deck が作業セッションをどう扱ったか（`deck_api::AgentSession::restart_handling`、
/// #491）。`rev` は扱いを載せて記録したセッションの版の出来事。表を足すだけで、既存の表へは外部キーを
/// 張らない。前の版は知らずに無視し、前の版が記録したセッションの版にも、それより前の扱いを読む。
const V32: &str = "
CREATE TABLE session_restart_handlings (
    session TEXT NOT NULL,
    rev INTEGER NOT NULL,
    at INTEGER NOT NULL,
    action TEXT NOT NULL,
    reason TEXT NOT NULL
);
CREATE INDEX session_restart_handlings_by_session ON session_restart_handlings(session, rev);
";

/// エージェントの実行の記録（`deck_api::TraceSpan`、#160）。出来事とは別に持ち、始まりと終わりで
/// 同じ行を書き換える。古い行は消す（`TraceStore::prune_spans`）。表を足すだけなので、前の版は知らずに
/// 無視する。
const V33: &str = "
CREATE TABLE trace_spans (
    session TEXT NOT NULL,
    span_id TEXT NOT NULL,
    parent_id TEXT,
    turn_id TEXT,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    started_ms INTEGER NOT NULL,
    duration_ms INTEGER,
    input_tokens INTEGER,
    output_tokens INTEGER,
    cache_read_tokens INTEGER,
    waited_ms INTEGER,
    error TEXT,
    PRIMARY KEY (session, span_id)
);
CREATE INDEX trace_spans_by_start ON trace_spans(started_ms);
CREATE INDEX trace_spans_by_session ON trace_spans(session, started_ms);
";

/// #524: Claude Code 自身のトレースから分かった細かいこと。`trace_spans` の行に読むときにつなぐ。
/// 別の表にするのは、届く順番がスパンの記録と前後してもよいように（先に届けば、あとから行ができる）。
const V34: &str = "
CREATE TABLE trace_span_details (
    session TEXT NOT NULL,
    span_id TEXT NOT NULL,
    ttft_ms INTEGER,
    attempts INTEGER,
    error_class TEXT,
    run_ms INTEGER,
    waited_ms INTEGER,
    received_ms INTEGER NOT NULL,
    PRIMARY KEY (session, span_id)
);
CREATE INDEX trace_span_details_by_received ON trace_span_details(received_ms);
";

/// #225: セッションを起動したときの実行役と主な設定（出所の記録）。表を足すだけで、前の版は知らずに
/// 無視する。前の版で起動したセッションは行を持たない。設定は値でなくハッシュで持つ（秘密を入れない）。
const V35: &str = "
CREATE TABLE session_launches (
    session TEXT NOT NULL,
    at INTEGER NOT NULL,
    executor TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    permission_mode TEXT,
    settings_hash TEXT NOT NULL
);
CREATE INDEX session_launches_by_session ON session_launches(session);
";

/// #268: 判断待ちの戻せるか・戻し方・戻せる期限（`deck_api::ReversalPlan`）。NULL を許す列を足すだけで、
/// 前の版は知らずに無視し、既存の判断待ちは印なし（`reversibility` が NULL なら持たない）になる。
const V36: &str = "
ALTER TABLE attention ADD COLUMN reversibility TEXT;
ALTER TABLE attention ADD COLUMN reversal_how TEXT;
ALTER TABLE attention ADD COLUMN reversal_until INTEGER;
";

/// #613: 起動のモデルを決めた層（`deck_api::ModelSource`）。NULL を許す列を足すだけで、前の版は知らずに
/// 無視し、前の版の記録は層なし（NULL）になる。
const V37: &str = "
ALTER TABLE session_launches ADD COLUMN model_source TEXT;
";

/// #671: 起動した実行役の CLI の版（`deck_api::LaunchStamp::cli_version`）。NULL を許す列を足すだけで、
/// 前の版は知らずに無視し、前の版の記録は版なし（NULL）になる。
const V38: &str = "
ALTER TABLE session_launches ADD COLUMN cli_version TEXT;
";

/// #319: Track を作った人と採用の記録（`deck_api::TrackProvenance`）。表を足すだけで、前の版は知らずに
/// 無視する。行のない Track（前の版で作った Track、GitHub から取り込んだ Track）は「取り込み」と読む。
/// `actor` は `deck_api::TrackActor` の JSON。
const V39: &str = "
CREATE TABLE track_creators (
    track TEXT PRIMARY KEY,
    actor TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE track_adoptions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    track TEXT NOT NULL,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    approval TEXT
);
CREATE INDEX track_adoptions_by_track ON track_adoptions(track);
";

/// 企画ごとの判断待ちの上限と1日の目安（#272）。表を足すだけなので、前の版でも読める。行がない企画は
/// 既定の上限（10）で動く。
const V40: &str = "
CREATE TABLE project_attention_limits (
    project TEXT PRIMARY KEY,
    hold_limit INTEGER NOT NULL,
    daily_target INTEGER,
    updated_at INTEGER NOT NULL
);
";

/// #646: 作業セッションを起こした Claude のアカウントの名前（`deck_api::LaunchStamp::claude_account`）。
/// NULL を許す列を足すだけで、前の版は知らずに無視し、前の版の記録は名前なし（NULL）になる。
const V41: &str = "
ALTER TABLE session_launches ADD COLUMN claude_account TEXT;
ALTER TABLE session_launches ADD COLUMN claude_default_login INTEGER;
";

/// 注意予算と生成側の背圧（#272、設計 v2.7）。表を足すだけで、前の版は知らずに無視する。
///
/// - `attention_pressure_policy`：企画ごとの新ポリシー。行がなければ世代0の未設定 observe。`generation` は
///   新設定・旧設定の行の有無・旧 `hold_limit/daily_target` のどれかが変わったときだけ進める（旧設定を
///   消しても世代は残す）。`since_*` は段のランタイム欄で、世代を進めない。旧設定は
///   `project_attention_limits` が唯一の正本で、ここへ複製しない。
/// - `attention_settings_idempotency`：設定 API の成功済みの応答の控え。設定・世代・監査と同じ
///   トランザクションで確定する。
/// - `attention_pressure_audit`：設定変更の監査。主体・世代・要点だけを持つ。
const V42: &str = "
CREATE TABLE attention_pressure_policy (
    project TEXT PRIMARY KEY,
    generation INTEGER NOT NULL,
    mode TEXT NOT NULL,
    l1_trigger INTEGER,
    l1_release INTEGER,
    l1_source TEXT,
    l2_trigger INTEGER,
    l2_release INTEGER,
    l2_source TEXT,
    l3_release INTEGER,
    l3_source TEXT,
    max_concurrent INTEGER,
    needs_reconfirm INTEGER NOT NULL,
    blocked_l1 INTEGER NOT NULL,
    blocked_l2 INTEGER NOT NULL,
    checked_hold_limit INTEGER,
    since_l1 INTEGER,
    since_l2 INTEGER,
    since_l3 INTEGER,
    updated_at INTEGER NOT NULL
);
CREATE TABLE attention_settings_idempotency (
    principal TEXT NOT NULL,
    route TEXT NOT NULL,
    project TEXT NOT NULL,
    key TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    status INTEGER NOT NULL,
    headers TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (principal, route, project, key)
);
CREATE TABLE attention_pressure_audit (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    at INTEGER NOT NULL,
    operation TEXT NOT NULL,
    principal TEXT NOT NULL,
    generation INTEGER NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX attention_pressure_audit_by_project ON attention_pressure_audit(project, seq);
";

/// #246: 判断の説明パック。表を足すだけで、前の版は無視する。区分を初めて ON にした取引で、保存先の
/// `min_reader` をこの版に上げる（`DECISION_EXPLANATION_VERSION`）。既存の行と旧控え（JSONL）は移さず、
/// 設定は全部 OFF（行なし）で始まる。後続版の補助原因の表はここに含めない。
const V43: &str = "
CREATE TABLE decision_presentations (
    presentation_id TEXT PRIMARY KEY,
    judgment_id TEXT NOT NULL,
    project TEXT NOT NULL,
    scope TEXT NOT NULL,
    seq INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    model_version INTEGER NOT NULL,
    canonical_version INTEGER NOT NULL,
    presentation_hash TEXT NOT NULL,
    body TEXT NOT NULL,
    is_current INTEGER NOT NULL DEFAULT 1 CHECK (is_current IN (0, 1)),
    UNIQUE (judgment_id, seq)
);
CREATE UNIQUE INDEX decision_presentations_current ON decision_presentations(judgment_id)
    WHERE is_current = 1;
CREATE INDEX decision_presentations_by_project ON decision_presentations(project, created_at);

CREATE TABLE decision_explanation_packs (
    pack_id TEXT PRIMARY KEY,
    judgment_id TEXT NOT NULL UNIQUE,
    closure_rev INTEGER NOT NULL UNIQUE,
    project TEXT NOT NULL,
    scope TEXT NOT NULL,
    presentation_id TEXT NOT NULL REFERENCES decision_presentations(presentation_id),
    schema_version INTEGER NOT NULL,
    canonical_version INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX decision_explanation_packs_by_project ON decision_explanation_packs(project, created_at);

CREATE TABLE decision_explanation_corrections (
    correction_id TEXT PRIMARY KEY,
    pack_id TEXT NOT NULL REFERENCES decision_explanation_packs(pack_id),
    original_hash TEXT NOT NULL,
    corrected_at INTEGER NOT NULL,
    corrected_by TEXT NOT NULL,
    reason TEXT NOT NULL,
    body TEXT NOT NULL
);
CREATE INDEX decision_explanation_corrections_by_pack ON decision_explanation_corrections(pack_id);

CREATE TABLE decision_explanation_scopes (
    project TEXT NOT NULL,
    scope TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    revision INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    -- 区分を最後に実際に変えた取引で記録した出来事の rev。
    changed_rev INTEGER NOT NULL,
    PRIMARY KEY (project, scope)
);

CREATE TABLE decision_scope_enrollments (
    judgment_id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    scope TEXT NOT NULL,
    generation INTEGER NOT NULL,
    issuer TEXT NOT NULL,
    open_rev INTEGER NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);

CREATE TABLE decision_explanation_receipts (
    response_key TEXT PRIMARY KEY,
    principal_ref TEXT,
    judgment_id TEXT NOT NULL UNIQUE,
    pack_id TEXT NOT NULL REFERENCES decision_explanation_packs(pack_id),
    closure_rev INTEGER NOT NULL
);

CREATE TABLE decision_closure_causes (
    closure_rev INTEGER PRIMARY KEY,
    judgment_id TEXT NOT NULL UNIQUE,
    route_class TEXT NOT NULL,
    cause TEXT NOT NULL
);

-- 確定の後続配信（頼んだ dot への答えの知らせ）の未配信印。確定と同じトランザクションで入れ、
-- 配信できたら delivered_at を入れる。起動後に未配信分を再送する。
CREATE TABLE decision_answer_deliveries (
    judgment_id TEXT PRIMARY KEY,
    closure_rev INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    delivered_at INTEGER
);
";

/// #829: 判断待ちが main・費用・権限・公開にかかわるか（`AttentionItem::high_impact`）。NULL を許す列を
/// 足すだけで、前の版は知らずに無視し、前の版が開いた判断待ちは印なし（かかわるか分からない）になる。
const V44: &str = "
ALTER TABLE attention ADD COLUMN high_impact INTEGER;
";

/// #773: Bot 一時停止の永続表。表と、空を許す欄を足すだけなので、前の版でも読める。
/// `bot_outbox` は bot の発言の順番待ちで、前の版は読まない（渡したか分からない発言を渡し直さない）。`send_queue` の
/// `origin` は、前の版が書かないので空になる（bot のものかもしれないとして扱う）。制御状態は1行（版つきの比較更新）、
/// 監査は足すだけ、ほかの表は ID ごとの本文（JSON）。
const V45: &str = "
CREATE TABLE bot_control (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_control_audit (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    body TEXT NOT NULL
);
CREATE TABLE bot_external_issuance (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_control_grants (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_control_approvals (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_control_read_delegations (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_service_boots (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_control_requests (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_session_origins (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_test_ideas (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE bot_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    target_kind TEXT NOT NULL,
    target TEXT NOT NULL,
    repos TEXT NOT NULL,
    text TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    after_seq INTEGER NOT NULL
);
ALTER TABLE send_queue ADD COLUMN origin TEXT;
";

/// #90: Codex のための表3つ。表を足すだけなので、前の版でも読める。前の版の削除が失敗しないよう、既存の表への
/// 外部キーは張らない。値が増えても前の版が困らないよう、値は `CHECK` で縛らない。
///
/// - `approvals`：版を確かめて答える確認（`deck_api::ApprovalOffer`）の、確定と送達。判断待ち1件に1行。`route` は
///   開いたときの経路、`choices` は選べる答えの名前の JSON の配列。`choice` は人が選んだ答えで、答える前と、
///   期限切れなど人が答えずに閉じたときは NULL。`delivery` は送達の段階、`reason` は渡していない・分からない理由の
///   名前、`recovery` は送った後か、送らずに終わった後の後始末。
/// - `send_queue_marks`：渡している途中か、受け付けられなかったか、届いたか分からない発言の印。`queue` は発言の
///   ある表（`send_queue` か `bot_outbox`）、`message` はその `id`、`attempt` は試行の ID。前の版が発言の行だけを
///   消すことがあるので、行のない印は無視する。
/// - `executor_bindings`：Codex のセッションの、起こす前の予約と、作業フォルダの守り。`service_boot` は起こした
///   サービスの起動の世代（`bot_service_boots` の `boot_generation`）、`generation` は会話の世代、`guard` は `live` か
///   `reclaimed`、`permission_limit` は権限の上限の JSON。`thread` は準備が終わるまで NULL で、2つの行に同じものは
///   入らない。
const V46: &str = "
CREATE TABLE approvals (
    attention TEXT NOT NULL PRIMARY KEY,
    route TEXT NOT NULL,
    session TEXT NOT NULL,
    generation TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    choices TEXT NOT NULL,
    choice TEXT,
    delivery TEXT,
    reason TEXT,
    recovery TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE send_queue_marks (
    queue TEXT NOT NULL,
    message TEXT NOT NULL,
    state TEXT NOT NULL,
    generation TEXT NOT NULL,
    attempt TEXT NOT NULL,
    reason TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (queue, message)
);
CREATE TABLE executor_bindings (
    session TEXT NOT NULL PRIMARY KEY,
    route TEXT NOT NULL,
    host_id TEXT NOT NULL,
    service_boot INTEGER NOT NULL,
    generation TEXT NOT NULL,
    guard TEXT NOT NULL,
    workdir TEXT NOT NULL,
    worktree TEXT,
    codex_home TEXT NOT NULL,
    codex_home_hash TEXT NOT NULL,
    profile TEXT NOT NULL,
    profile_version TEXT NOT NULL,
    permission_limit TEXT NOT NULL,
    thread TEXT UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// 作業フォルダの守りを知る版の印（#90）。表は変えない。番号が要るのは、守りの行が残っている間、守りを知らない版に
/// 開かせないため（[`EXECUTOR_GUARD_VERSION`]）。
const V47: &str = "SELECT 1;";

/// CI の読めなかった・時間切れの注記（#1346）。NULL を許す列なので、前の版も読める。
const V48: &str = "ALTER TABLE work_versions ADD COLUMN pr_ci_note TEXT;";

/// #203: Idea の提案の判断待ちの中身（JSON の本文）と、答えを選んだ理由。NULL を許す列なので前の版も読め、
/// 前の版が書いた行は「ない」と読む。提案の確度は目安で、権限の判断には使わない。
const V49: &str = "
ALTER TABLE attention ADD COLUMN suggestion TEXT;
ALTER TABLE answers ADD COLUMN reason TEXT;
";

/// #1769: 実行の「遅い」の企画ごとのしきい値と、遅かった実行の記録。表と索引を足すだけなので、前の版も読める。
/// `minutes` の NULL は「警告しない」。`closed` は、終わりを確かめた行（時刻が分からなければ `ended_at` は
/// NULL のまま）。索引は、作業中の並びの始まりを、そのセッションの版だけを読んで出すため。
const V50: &str = "
CREATE TABLE slow_run_settings (
    project TEXT PRIMARY KEY,
    minutes INTEGER
);
CREATE TABLE slow_runs (
    track TEXT NOT NULL,
    session TEXT NOT NULL,
    running_since INTEGER NOT NULL,
    first_rev INTEGER NOT NULL,
    threshold_minutes INTEGER NOT NULL,
    noticed_at INTEGER NOT NULL,
    ended_at INTEGER,
    closed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (track, session, running_since)
);
CREATE INDEX session_versions_by_session ON session_versions(id, rev, state);
";

/// #2832: ターンで実際に動いたモデル（名前の JSON の配列）。NULL を許す列を足すだけなので、前の版も読み書き
/// できる。前の版が書いた行は NULL のままで、「モデルは分からない」と読む。
const V51: &str = "
ALTER TABLE turns_finished ADD COLUMN models TEXT;
";

/// V46 が足す表と欄（[`check_added_tables`] が起動時に照らす）。
const EXECUTOR_SCHEMA: &[(&str, &[&str])] = &[
    (
        "approvals",
        &[
            "attention",
            "route",
            "session",
            "generation",
            "fingerprint",
            "choices",
            "choice",
            "delivery",
            "reason",
            "recovery",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "send_queue_marks",
        &[
            "queue",
            "message",
            "state",
            "generation",
            "attempt",
            "reason",
            "updated_at",
        ],
    ),
    (
        "executor_bindings",
        &[
            "session",
            "route",
            "host_id",
            "service_boot",
            "generation",
            "guard",
            "workdir",
            "worktree",
            "codex_home",
            "codex_home_hash",
            "profile",
            "profile_version",
            "permission_limit",
            "thread",
            "created_at",
            "updated_at",
        ],
    ),
];

/// V45 が足す表と欄。V45 へ表や欄を足すときは、ここにも足す（[`check_added_tables`] が起動時に照らす）。
const BOT_CONTROL_SCHEMA: &[(&str, &[&str])] = &[
    ("bot_control", &["id", "revision", "body", "updated_at"]),
    ("bot_control_audit", &["seq", "at", "body"]),
    ("bot_external_issuance", &["id", "body", "updated_at"]),
    ("bot_control_grants", &["id", "body", "updated_at"]),
    ("bot_control_approvals", &["id", "body", "updated_at"]),
    (
        "bot_control_read_delegations",
        &["id", "body", "updated_at"],
    ),
    ("bot_service_boots", &["id", "body", "updated_at"]),
    ("bot_control_requests", &["id", "body", "updated_at"]),
    ("bot_session_origins", &["id", "body", "updated_at"]),
    ("bot_test_ideas", &["id", "body", "updated_at"]),
    (
        "bot_outbox",
        &[
            "seq",
            "id",
            "target_kind",
            "target",
            "repos",
            "text",
            "queued_at",
            "state",
            "after_seq",
        ],
    ),
];

/// V45 が前からある表に足す欄。
const BOT_CONTROL_COLUMN: (&str, &str) = ("send_queue", "origin");

/// V45 と V46 の表と欄が、保存先の版と合っているかを確かめる。
///
/// V45 の表は、開発中に別の版の番号（42 と 44）で作られたことがあり、中身もあとから増えた。移行は版の
/// 番号だけを見るので、そのまま開くと表が重なるか、足した表がないまま動く。そこで、V45 より前の版
/// なのに表がある保存先と、V45 以降なのに表か欄が欠けている保存先を、どちらも断る。V46 の表も同じに見る
/// （発言の印の表が欠けたまま動くと、渡した発言を消せずに、ターンのたびに渡し続ける）。
/// 移行と写しの前と、移行のあとに呼ぶ。
pub(crate) fn check_added_tables(connection: &Connection) -> Result<(), StoreError> {
    let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let version = version as usize;
    let refuse = |detail: String| {
        Err(StoreError::Conflict(format!(
            "開発中の版で作った保存先なので開かない。作り直す（{detail}）"
        )))
    };
    let added = [
        (BOT_CONTROL_VERSION, BOT_CONTROL_SCHEMA),
        (EXECUTOR_VERSION, EXECUTOR_SCHEMA),
    ];
    let added = added
        .iter()
        .flat_map(|(since, tables)| tables.iter().map(move |table| (*since as usize, table)));
    for (since, (table, columns)) in added {
        let mut statement = connection.prepare("SELECT name FROM pragma_table_info(?1)")?;
        let found = statement
            .query_map([table], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if version < since {
            if !found.is_empty() {
                return refuse(format!("版 {version} なのに表 {table} がある"));
            }
            continue;
        }
        if found.is_empty() {
            return refuse(format!("表 {table} がない"));
        }
        if let Some(column) = columns.iter().find(|c| !found.iter().any(|f| f == *c)) {
            return refuse(format!("欄 {table}.{column} がない"));
        }
    }
    let (table, column) = BOT_CONTROL_COLUMN;
    let there: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, column],
        |row| row.get(0),
    )?;
    if there != (version >= BOT_CONTROL_VERSION as usize) {
        return refuse(if there {
            format!("版 {version} なのに欄 {table}.{column} がある")
        } else {
            format!("欄 {table}.{column} がない")
        });
    }
    Ok(())
}

/// 保存先のファイルが何かを、書き込まずに調べた結果。
pub(crate) enum Found {
    /// 表が1つもない。
    Empty,
    Deck(SchemaVersion),
}

/// 保存先の印と版を読む。Deck の形式でないファイルは断る。
///
/// 知っている版より新しい保存先は、新しい版が「この版でも読める」と書いていれば（[`MIN_READER`]）
/// 移行せずにそのまま開き、書いていなければ断る。
pub(crate) fn inspect(connection: &Connection, migrations: usize) -> Result<Found, StoreError> {
    let application_id: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if application_id == APPLICATION_ID && version > 0 {
        if version as usize > migrations {
            let readable =
                min_reader(connection)?.is_some_and(|floor| floor as usize <= migrations);
            if !readable {
                return Err(StoreError::NewerSchema {
                    found: SchemaVersion(version),
                    supported: SchemaVersion(migrations as u32),
                });
            }
        }
        return Ok(Found::Deck(SchemaVersion(version)));
    }
    let objects: i64 =
        connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))?;
    if application_id == 0 && version == 0 && objects == 0 {
        Ok(Found::Empty)
    } else {
        Err(StoreError::Conflict(
            "Deck の保存の形式ではないファイルなので開かない（旧実装の catalog.sqlite3 は \
             deck-store-admin import-legacy で移す）"
                .into(),
        ))
    }
}

/// 保存先に書いてある、読める最も古い版。表がなければ（この決まりより前の版が作った保存先）`None`。
pub(crate) fn min_reader(connection: &Connection) -> Result<Option<u32>, StoreError> {
    let has_table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'deck_compat')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    Ok(connection
        .query_row(
            "SELECT min_reader FROM deck_compat WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

/// 移行を終えた保存先に、読める最も古い版を書く。開くだけでは、前に書いた値より下げない（古い版が読めない移行を
/// 一度でも当てたら、その先の版でも読めないままにする。機能の側の理由がなくなったかは、ここでは分からない。
/// 理由ごとの計算は `bot_control::update_min_reader`）。知っている版より新しい保存先には書かない。
pub(crate) fn raise_min_reader(
    connection: &mut Connection,
    migrations: usize,
) -> Result<(), StoreError> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version as usize != migrations {
        return Ok(());
    }
    // 試験で途中の版までの保存先を作るときは、その版を超えない。
    let floor = MIN_READER.min(migrations as u32);
    tx.execute_batch(COMPAT_TABLE)?;
    tx.execute(
        "INSERT INTO deck_compat(id, min_reader) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET min_reader = max(min_reader, excluded.min_reader)",
        [floor],
    )?;
    tx.commit()?;
    Ok(())
}

/// 残りの移行を、版ごとに1つのトランザクションで当てる。
pub(crate) fn migrate(connection: &mut Connection, migrations: &[&str]) -> Result<(), StoreError> {
    loop {
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = match inspect(&tx, migrations.len())? {
            Found::Empty => 0,
            Found::Deck(version) => version.0 as usize,
        };
        let Some(sql) = migrations.get(version) else {
            return Ok(());
        };
        tx.execute_batch(sql)?;
        // 外部キーは移行の間は強制せず（表の作り直しができるように）、確定の前にまとめて確かめる。
        let violations: i64 =
            tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if violations != 0 {
            return Err(StoreError::Io(format!(
                "移行で外部キーの食い違いが {violations} 件できた"
            )));
        }
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", version as i64 + 1)?;
        tx.commit()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 守りの版の番号は、何もしない移行を指す。別の移行に当てると、守りを知らない版を見分けられない。
    #[test]
    fn the_guard_version_points_to_the_empty_migration() {
        let index = EXECUTOR_GUARD_VERSION as usize - 1;
        assert_eq!(MIGRATIONS[index], "SELECT 1;");
    }

    fn names(c: &Connection, sql: &str) -> Vec<String> {
        let mut statement = c.prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    /// `without` のほかの表と欄が、一覧と一致する。
    fn matches_the_list(c: &Connection, without: &str, list: &[(&str, &[&str])]) {
        let mut made = names(
            c,
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        );
        made.retain(|name| name != without);
        let listed: Vec<&str> = list.iter().map(|(table, _)| *table).collect();
        assert_eq!(made, listed);
        for (table, columns) in list {
            let made = names(c, &format!("SELECT name FROM pragma_table_info('{table}')"));
            assert_eq!(made, *columns, "{table}");
        }
    }

    /// #203: V49 は列を足すだけで、前の行は NULL になり、列を名指ししない前の版の書き込みと読み出しも通る。
    #[test]
    fn the_suggestion_columns_leave_old_rows_and_old_statements_working() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate(&mut c, &MIGRATIONS[..48]).unwrap();
        // 親の出来事の行は、この試験では要らない。
        c.pragma_update(None, "foreign_keys", false).unwrap();
        let write =
            "INSERT INTO answers(rev, kind, text, remember) VALUES (?1, 'choice', NULL, NULL)";
        c.execute(write, [1]).unwrap();

        c.execute_batch(V49).unwrap();
        c.execute(write, [2]).unwrap();
        let reasons: i64 = c
            .query_row(
                "SELECT count(*) FROM answers WHERE reason IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reasons, 2);
        let columns = names(&c, "SELECT name FROM pragma_table_info('attention')");
        assert!(columns.iter().any(|name| name == "suggestion"));
    }

    /// #2832: V51 は列を足すだけで、前の行は NULL になり、列を名指ししない前の版の書き込みと読み出しも通る。
    #[test]
    fn the_turn_models_column_leaves_old_rows_and_old_statements_working() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate(&mut c, &MIGRATIONS[..50]).unwrap();
        c.pragma_update(None, "foreign_keys", false).unwrap();
        let write = "INSERT INTO turns_finished(rev, session, is_error, duration_ms, input_tokens,
                output_tokens, cache_read_tokens, cost_usd) VALUES (?1, 's', 0, 0, 0, 0, 0, 0)";
        c.execute(write, [1]).unwrap();

        c.execute_batch(V51).unwrap();
        c.execute(write, [2]).unwrap();
        let unknown: i64 = c
            .query_row(
                "SELECT count(*) FROM turns_finished WHERE models IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unknown, 2);
    }

    /// 起動時に照らす一覧が、V46 の SQL が作る表と欄に一致する。
    #[test]
    fn the_executor_list_matches_the_migration() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(V46).unwrap();
        matches_the_list(&c, "", EXECUTOR_SCHEMA);
    }

    /// 起動時に照らす一覧が、V45 の SQL が作る表と欄に一致する（足し忘れを見つける）。
    #[test]
    fn the_bot_control_list_matches_the_migration() {
        let c = Connection::open_in_memory().unwrap();
        // 欄を足す先の表は、前の版が作る。
        c.execute_batch(V21).unwrap();
        let (table, column) = BOT_CONTROL_COLUMN;
        let columns = format!("SELECT name FROM pragma_table_info('{table}')");
        let before = names(&c, &columns);
        c.execute_batch(V45).unwrap();
        assert_eq!(
            names(&c, &columns),
            [before, vec![column.to_owned()]].concat()
        );
        matches_the_list(&c, table, BOT_CONTROL_SCHEMA);
    }
}
