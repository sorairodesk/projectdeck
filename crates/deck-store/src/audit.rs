//! 保存先の写しの整合性の監査（#242）。見つけて数えるだけで、直さない。
//!
//! 毎日のバックアップは壊れたデータもそのまま写すので、壊れ方に早く気づけるように、写しを調べて
//! 項目ごとの件数と見本を出す。直す案は、レポートを見て人が決める。賛成した案を直すのは
//! [`crate::plan_repair`]（#242 の④）。
//!
//! 調べるもの:
//!
//! - **壊れ（[`AuditLevel::Broken`]）:** SQLite の `PRAGMA integrity_check` と `PRAGMA foreign_key_check`
//!   （`integrity_check` は外部キーを見ないので、両方回す）。
//! - **参照切れ（[`AuditLevel::Reference`]）:** 表どうしを外部キーで結んでいない参照（作業の企画、
//!   紐づけのセッションと先、判断待ちのセッションと作業、発言のセッションなど）が、ない相手を指している。
//!   保存はセッション・企画・作業・Track を消さないので、ない相手を指すのは記録の取りこぼしか壊れ。
//! - **状態の矛盾（[`AuditLevel::Contradiction`]）:** 終わったセッションの権限の確認が開いたまま、など。
//!
//! 写しは書き換えない。壊れの検査は写しを読むだけで行い、参照の検査は写しを一時フォルダに戻して
//! （[`restore_database`]）サービスと同じく開いて（古い形なら移行も当てて）読む。壊れが見つかったら、
//! 戻せないので参照の検査はしない。
//!
//! 参考にしたもの: Gitea の `gitea doctor`（`check-db-consistency` は持ち主のないレコードを数えて出し、
//! 直すのは `--fix` のときだけ）。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use deck_api::*;
use rusqlite::Connection;
use serde::Serialize;

use crate::backup::{now, open_read_only};
use crate::sqlite::current_rev;
use crate::{DeckStore, SqliteStore, StoreError, StoreLocation, newest_backup, restore_database};

/// 見本に出す数の上限。
pub const AUDIT_SAMPLES: usize = 5;

/// 調べる項目の `id` と名前（[`AuditCheck::title`]）。名前は判断待ちの選択肢の頭に入るので、選択肢の
/// 文から項目を引き直すのにも使う（項目の対応を覚えていない前の版の判断待ち）。
pub const AUDIT_CHECKS: &[(&str, &str)] = &[
    (
        "sqlite_integrity",
        "SQLite の検査（integrity_check）で見つかった壊れ",
    ),
    (
        "sqlite_foreign_keys",
        "外部キーの食い違い（foreign_key_check）",
    ),
    ("work_without_project", "企画がない作業"),
    ("track_without_project", "企画がない Track"),
    ("thread_without_project", "企画がないスレッド"),
    ("binding_without_session", "セッションがない紐づけ"),
    (
        "binding_without_target",
        "紐づけ先（企画・作業・Track）がない紐づけ",
    ),
    (
        "open_attention_without_session",
        "セッションがない、開いた判断待ち",
    ),
    ("open_attention_without_work", "作業がない、開いた判断待ち"),
    ("messages_without_session", "セッションがない会話の発言"),
    (
        "thread_chat_without_session",
        "セッションがないスレッドの会話",
    ),
    (
        "open_permission_on_ended_session",
        "終わったセッションの、開いたままの権限の確認",
    ),
];

/// 見つけたものの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditLevel {
    /// SQLite の検査で壊れていた。写しから戻しても壊れたまま。
    Broken,
    /// ない相手を指している。
    Reference,
    /// 状態が食い違っている。
    Contradiction,
}

/// 調べた項目1つ。見つからなかった項目も `count` 0 で入れる（推移を比べるため）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditCheck {
    /// 項目の名前（変えない。推移を比べるときの鍵）。
    pub id: &'static str,
    pub level: AuditLevel,
    /// 何を調べたか。
    pub title: &'static str,
    /// 見つけた数。
    pub count: u64,
    /// 見つけたものの見本（ID など）。[`AUDIT_SAMPLES`] 件まで。
    pub samples: Vec<String>,
}

/// 監査の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditReport {
    /// 調べた写し。
    pub backup: PathBuf,
    pub audited_at: Timestamp,
    /// 写しの形の版（`user_version`）。
    pub schema_version: u32,
    /// 写しの最後の出来事の版。
    pub rev: Rev,
    /// 壊れが見つかって、参照と状態の検査をしなかった。
    pub skipped_references: bool,
    pub checks: Vec<AuditCheck>,
}

impl AuditReport {
    /// SQLite の検査で壊れていた。
    pub fn broken(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.level == AuditLevel::Broken && c.count > 0)
    }

    /// 見つけたものの合計。
    pub fn found(&self) -> u64 {
        self.checks.iter().map(|c| c.count).sum()
    }
}

/// 見つけたものを数えながら、見本を集める。
struct Tally {
    id: &'static str,
    level: AuditLevel,
    title: &'static str,
    count: u64,
    samples: Vec<String>,
}

impl Tally {
    fn new(id: &'static str, level: AuditLevel, title: &'static str) -> Self {
        Self {
            id,
            level,
            title,
            count: 0,
            samples: Vec::new(),
        }
    }

    fn add(&mut self, sample: impl FnOnce() -> String) {
        self.count += 1;
        if self.samples.len() < AUDIT_SAMPLES {
            self.samples.push(sample());
        }
    }

    fn done(self) -> AuditCheck {
        AuditCheck {
            id: self.id,
            level: self.level,
            title: self.title,
            count: self.count,
            samples: self.samples,
        }
    }
}

/// 写し `backup` を監査する。`backup` がフォルダなら、その中のいちばん新しい保存先の写しを使う。
/// 写しは書き換えない。一時フォルダ（`TMPDIR` の下の `.deck-partial-audit-*`）は終わったら消す。
pub fn audit_database(backup: &Path) -> Result<AuditReport, StoreError> {
    let backup = if fs::metadata(backup)?.is_dir() {
        newest_backup(backup)?
    } else {
        backup.to_path_buf()
    };
    let (schema_version, rev, mut checks) = {
        let connection = open_read_only(&backup)?;
        let schema_version: u32 =
            connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let rev = current_rev(&connection)?;
        (schema_version, rev, broken_checks(&connection)?)
    };
    let skipped_references = checks.iter().any(|c| c.count > 0);
    if !skipped_references {
        let work = tempfile::Builder::new()
            .prefix(".deck-partial-audit-")
            .tempdir()?;
        let location = StoreLocation {
            database: work.path().join("deck.sqlite3"),
            backup_dir: work.path().join("backups"),
        };
        restore_database(&backup, &location.database)?;
        {
            let store = SqliteStore::open(location)?;
            checks.extend(reference_checks(&store)?);
        }
        work.close()?;
    }
    Ok(AuditReport {
        backup,
        audited_at: now()?,
        schema_version,
        rev,
        skipped_references,
        checks,
    })
}

/// SQLite の検査。
fn broken_checks(connection: &Connection) -> Result<Vec<AuditCheck>, StoreError> {
    let mut integrity = Tally::new(
        "sqlite_integrity",
        AuditLevel::Broken,
        "SQLite の検査（integrity_check）で見つかった壊れ",
    );
    let mut statement = connection.prepare("PRAGMA integrity_check")?;
    let lines = statement.query_map([], |row| row.get::<_, String>(0))?;
    for line in lines {
        let line = line?;
        if line != "ok" {
            integrity.add(|| line);
        }
    }
    let mut foreign = Tally::new(
        "sqlite_foreign_keys",
        AuditLevel::Broken,
        "外部キーの食い違い（foreign_key_check）",
    );
    let mut statement =
        connection.prepare("SELECT \"table\", rowid, parent FROM pragma_foreign_key_check")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (table, rowid, parent) = row?;
        foreign.add(|| match rowid {
            Some(rowid) => format!("{table} の行 {rowid} → {parent}"),
            None => format!("{table} → {parent}"),
        });
    }
    Ok(vec![integrity.done(), foreign.done()])
}

fn work_name(work: &WorkRef) -> String {
    format!(
        "{}:{}/{}#{}",
        work.project.0, work.repo.owner, work.repo.name, work.issue.0
    )
}

fn target_name(target: &BindingTarget) -> String {
    match target {
        BindingTarget::Project(project) => format!("企画 {}", project.0),
        BindingTarget::Work(work) => format!("作業 {}", work_name(work)),
        BindingTarget::Track(track) => format!("Track {}", track.0),
    }
}

/// `table` の `column` のセッションのうち、セッションの表にないもの（セッションごとの行の数）。
fn unknown_sessions(
    connection: &Connection,
    table: &str,
    column: &str,
) -> Result<BTreeMap<String, u64>, StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {column}, count(*) FROM {table}
         WHERE {column} NOT IN (SELECT id FROM sessions)
         GROUP BY {column} ORDER BY {column}"
    ))?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut found = BTreeMap::new();
    for row in rows {
        let (session, count) = row?;
        found.insert(session, u64::try_from(count).unwrap_or(0));
    }
    Ok(found)
}

/// 参照と状態の検査。移行を当てて開いた保存先で行う。
fn reference_checks(store: &SqliteStore) -> Result<Vec<AuditCheck>, StoreError> {
    let state = store.state()?;
    let projects: HashSet<&ProjectId> = state.projects.iter().map(|p| &p.id).collect();
    let works: HashSet<&WorkRef> = state.works.iter().map(|w| &w.work).collect();
    let tracks: HashSet<&TrackId> = state.tracks.iter().map(|t| &t.id).collect();
    let sessions: HashSet<&SessionId> = state.sessions.iter().map(|s| &s.id).collect();
    let ended: HashSet<&SessionId> = state
        .sessions
        .iter()
        .filter(|s| matches!(s.state, SessionState::Done | SessionState::Failed))
        .map(|s| &s.id)
        .collect();

    let mut work_project = Tally::new(
        "work_without_project",
        AuditLevel::Reference,
        "企画がない作業",
    );
    for work in &state.works {
        if !projects.contains(&work.work.project) {
            work_project.add(|| work_name(&work.work));
        }
    }
    let mut track_project = Tally::new(
        "track_without_project",
        AuditLevel::Reference,
        "企画がない Track",
    );
    for track in &state.tracks {
        if !projects.contains(&track.project) {
            track_project.add(|| format!("{}（企画 {}）", track.id.0, track.project.0));
        }
    }
    let mut thread_project = Tally::new(
        "thread_without_project",
        AuditLevel::Reference,
        "企画がないスレッド",
    );
    for thread in &state.threads {
        if !projects.contains(&thread.project) {
            thread_project.add(|| format!("{}（企画 {}）", thread.id.0, thread.project.0));
        }
    }
    let mut binding_session = Tally::new(
        "binding_without_session",
        AuditLevel::Reference,
        "セッションがない紐づけ",
    );
    let mut binding_target = Tally::new(
        "binding_without_target",
        AuditLevel::Reference,
        "紐づけ先（企画・作業・Track）がない紐づけ",
    );
    for binding in &state.bindings {
        if !sessions.contains(&binding.session) {
            binding_session
                .add(|| format!("{} → {}", binding.session.0, target_name(&binding.target)));
        }
        let known = match &binding.target {
            BindingTarget::Project(project) => projects.contains(project),
            BindingTarget::Work(work) => works.contains(work),
            BindingTarget::Track(track) => tracks.contains(track),
        };
        if !known {
            binding_target
                .add(|| format!("{} → {}", binding.session.0, target_name(&binding.target)));
        }
    }
    let mut attention_session = Tally::new(
        "open_attention_without_session",
        AuditLevel::Reference,
        "セッションがない、開いた判断待ち",
    );
    let mut attention_work = Tally::new(
        "open_attention_without_work",
        AuditLevel::Reference,
        "作業がない、開いた判断待ち",
    );
    let mut permission_ended = Tally::new(
        "open_permission_on_ended_session",
        AuditLevel::Contradiction,
        "終わったセッションの、開いたままの権限の確認",
    );
    for item in &state.open_attention {
        if let Some(session) = &item.session {
            if !sessions.contains(session) {
                attention_session.add(|| format!("{}（セッション {}）", item.id.0, session.0));
            } else if item.kind == AttentionKind::Permission && ended.contains(session) {
                permission_ended.add(|| format!("{}（セッション {}）", item.id.0, session.0));
            }
        }
        if let Some(work) = &item.work
            && !works.contains(work)
        {
            attention_work.add(|| format!("{}（作業 {}）", item.id.0, work_name(work)));
        }
    }
    let mut message_session = Tally::new(
        "messages_without_session",
        AuditLevel::Reference,
        "セッションがない会話の発言",
    );
    for (session, count) in unknown_sessions(&store.connection, "messages", "session")? {
        message_session.count += count;
        if message_session.samples.len() < AUDIT_SAMPLES {
            message_session
                .samples
                .push(format!("{session}（発言 {count}）"));
        }
    }
    let mut thread_session = Tally::new(
        "thread_chat_without_session",
        AuditLevel::Reference,
        "セッションがないスレッドの会話",
    );
    for (session, _) in unknown_sessions(&store.connection, "thread_sessions", "session")? {
        thread_session.add(|| session);
    }
    Ok(vec![
        work_project.done(),
        track_project.done(),
        thread_project.done(),
        binding_session.done(),
        binding_target.done(),
        attention_session.done(),
        attention_work.done(),
        message_session.done(),
        thread_session.done(),
        permission_ended.done(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 項目の表が、監査の出すものと同じ（きれいな保存先では全部の項目が 0 件で出る）。
    #[test]
    fn the_check_table_matches_what_the_audit_reports() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        drop(SqliteStore::open(location.clone()).unwrap());
        let copy = crate::backup_database(&location.database, &dir.path().join("copies")).unwrap();
        let report = audit_database(&copy).unwrap();
        let found: Vec<(&str, &str)> = report.checks.iter().map(|c| (c.id, c.title)).collect();
        let mut table = AUDIT_CHECKS.to_vec();
        let mut found_sorted = found.clone();
        table.sort();
        found_sorted.sort();
        assert_eq!(found_sorted, table);
    }
}
