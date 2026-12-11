//! バックアップと復元。SQLite の Online Backup API で写し、検査を通ったものだけを置く。
//! 既存のファイルは上書きしない。
//!
//! 復元の確かめ（[`drill_backup`]）と、古い写しの片付け（[`prune_backups`]）もここに置く。
//! 写しの置き場所のフォルダは持ち主だけが読めるように作る（0700）。

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deck_api::{Rev, Timestamp};
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};

use crate::sqlite::{Found, SUPPORTED, current_rev, inspect};
use crate::{DeckStore, SchemaVersion, SqliteStore, StoreError, StoreLocation};

fn since_epoch() -> Result<Duration, StoreError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| StoreError::Io("今の時刻を読めない".into()))
}

pub(crate) fn now() -> Result<Timestamp, StoreError> {
    i64::try_from(since_epoch()?.as_secs())
        .ok()
        .and_then(Timestamp::from_unix_secs)
        .ok_or_else(|| StoreError::Io("今の時刻を読めない".into()))
}

pub(crate) fn open_read_only(path: &Path) -> Result<Connection, StoreError> {
    if !fs::metadata(path)?.is_file() {
        return Err(StoreError::Io(format!(
            "通常のファイルではない: {}",
            path.display()
        )));
    }
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    Ok(connection)
}

pub(crate) fn check_integrity(connection: &Connection) -> Result<(), StoreError> {
    let quick_check: String = connection.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if quick_check != "ok" {
        return Err(StoreError::Io(format!(
            "SQLite の検査で壊れていた: {quick_check}"
        )));
    }
    let violations: i64 =
        connection.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if violations != 0 {
        return Err(StoreError::Io(format!(
            "外部キーの食い違いが {violations} 件ある"
        )));
    }
    Ok(())
}

/// `destination` と、SQLite が横に置くファイルがないことを確かめる。残った journal や WAL があると、
/// 新しく置いた DB に当てはめてしまう。
pub(crate) fn ensure_absent(destination: &Path) -> Result<(), StoreError> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut name = destination.as_os_str().to_owned();
        name.push(suffix);
        let path = PathBuf::from(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                return Err(StoreError::Conflict(format!(
                    "もうあるので上書きしない: {}",
                    path.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// `source` の内容を `target` に写す。1回の step で全ページを写すので、ほかの接続が書き続けていても
/// 最初からのやり直しを繰り返さない（その間の書き込みは待たされる）。
pub(crate) fn copy_database(
    source: &Connection,
    target: &mut Connection,
) -> Result<(), StoreError> {
    Backup::new(source, target)?.run_to_completion(i32::MAX, Duration::from_millis(10), None)?;
    Ok(())
}

/// `source` の写しを新しいファイル `destination` に作る。`finish` は置く前の写しに手を加える。
/// 途中で失敗したら何も残さない。
pub(crate) fn copy_to_new_file(
    source: &Connection,
    destination: &Path,
    finish: impl FnOnce(&Connection) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    ensure_absent(destination)?;
    let parent = match destination.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let work = tempfile::Builder::new()
        .prefix(".deck-partial-")
        .tempdir_in(parent)?;
    let partial = work.path().join("db.sqlite3");
    {
        let mut target = Connection::open(&partial)?;
        copy_database(source, &mut target)?;
        finish(&target)?;
        check_integrity(&target)?;
    }
    File::open(&partial)?.sync_all()?;
    // rename は既存のファイルを置き換えるので、既存があれば失敗する hard link で置く。
    fs::hard_link(&partial, destination)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// 写しの名前に入れる時刻（`20261211T093000Z`）。名前の順が時刻の順になる。
pub(crate) fn stamp(at: Timestamp) -> String {
    at.to_string().replace(['-', ':'], "")
}

/// 写しの置き場所のフォルダを作る。新しく作るフォルダは持ち主だけが読める（0700）。写しにはトークンなどが
/// 入ることがあるため。もうあるフォルダの権限は変えない。
pub(crate) fn create_backup_dir(dir: &Path) -> Result<(), StoreError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    Ok(())
}

pub(crate) fn backup_into_dir(
    source: &Connection,
    backup_dir: &Path,
    prefix: &str,
    at: Timestamp,
) -> Result<PathBuf, StoreError> {
    create_backup_dir(backup_dir)?;
    let destination = backup_dir.join(format!("{prefix}-{}.sqlite3", stamp(at)));
    copy_to_new_file(source, &destination, |_| Ok(()))?;
    Ok(destination)
}

/// Deck の保存先を読むだけで開き、形の版を返す。検査を通らなければ断る。
fn open_deck_read_only(path: &Path) -> Result<(Connection, SchemaVersion), StoreError> {
    let connection = open_read_only(path)?;
    let version = match inspect(&connection, SUPPORTED.0 as usize)? {
        Found::Deck(version) => version,
        Found::Empty => {
            return Err(StoreError::Conflict(format!(
                "Deck の保存先ではない: {}",
                path.display()
            )));
        }
    };
    check_integrity(&connection)?;
    Ok((connection, version))
}

/// 保存先 `database` の写しを `backup_dir` に作る。保存先は読むだけで、サービスが動いていてもよい。
pub fn backup_database(database: &Path, backup_dir: &Path) -> Result<PathBuf, StoreError> {
    let (source, _) = open_deck_read_only(database)?;
    backup_into_dir(&source, backup_dir, "deck", now()?)
}

/// バックアップ `backup` を新しい保存先 `destination` に復元する。既存の保存先は置き換えない
/// （切り替えは、サービスを止めてから利用者が行う）。
///
/// 復元した保存先の `rev` は、復元した時刻の UNIX 時刻のミリ秒まで飛ぶ。バックアップのあとに配った
/// `rev` より大きくして、クライアントにスナップショットを取り直させるためである。秒にすると、前の復元の
/// あとに1秒あたり1件より速く出来事が増えた場合に重なるので、ミリ秒にする。バックアップのファイルを
/// 手でコピーして使うとこの処理が抜けるので、復元はこの関数で行う。
pub fn restore_database(backup: &Path, destination: &Path) -> Result<(), StoreError> {
    let (source, _) = open_deck_read_only(backup)?;
    let millis = i64::try_from(since_epoch()?.as_millis())
        .map_err(|_| StoreError::Io("今の時刻を読めない".into()))?;
    copy_to_new_file(&source, destination, |restored| {
        let floor = millis.max(current_rev(restored)?.0 + 1);
        restored.execute("INSERT INTO restores(floor) VALUES (?1)", [floor])?;
        Ok(())
    })
}

/// 保存先の写し `backup`（`deck-<時刻>.sqlite3`）を、同じ名前でフォルダ `dir` に写し、置いた場所を返す。
///
/// 写しは [`backup_database`] と同じく Online Backup API で読み、検査を通ったものだけを置く。既存のファイルは
/// 上書きしない。同じディスクの一時の置き場所に [`backup_database`] で写してから、遅い置き場所（NAS や外付けの
/// ディスク）へ動かすときに使う。動いている保存先から遅い置き場所へ直に写すと、写し終わるまで保存先の読む
/// ロックを持ち続け、サービスの書き込みを待たせるため。
pub fn place_backup(backup: &Path, dir: &Path) -> Result<PathBuf, StoreError> {
    let name = backup
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| matches!(parse_copy_name(name), Some((CopyKind::Database, _))))
        .ok_or_else(|| {
            StoreError::Conflict(format!(
                "保存先の写しの名前（deck-<時刻>.sqlite3）ではない: {}",
                backup.display()
            ))
        })?;
    let (source, _) = open_deck_read_only(backup)?;
    create_backup_dir(dir)?;
    let destination = dir.join(name);
    copy_to_new_file(&source, &destination, |_| Ok(()))?;
    Ok(destination)
}

/// 復元の確かめ（[`drill_backup`]）で読めた内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrillReport {
    /// 確かめたバックアップ。
    pub backup: PathBuf,
    /// バックアップの形の版。
    pub backup_version: SchemaVersion,
    /// サービスと同じように開いた（移行も当てた）あとの形の版。
    pub schema_version: SchemaVersion,
    /// 復元したあとの `rev`（復元した時刻のミリ秒まで飛ぶ）。
    pub rev: Rev,
    pub projects: usize,
    pub works: usize,
    pub sessions: usize,
    /// 開いている判断待ち。
    pub open_attention: usize,
    /// 残っている出来事の数。
    pub events: u64,
}

/// バックアップ `backup` から本当に戻せるかを確かめる。`backup` がフォルダなら、その中のいちばん新しい
/// 保存先の写し（`deck-*.sqlite3`）を使う。
///
/// 一時フォルダ（`TMPDIR` の下の `.deck-partial-drill-*`）に [`restore_database`] で復元し、サービスと同じく [`SqliteStore::open`] で開いて
/// （古い版なら移行も当てて）、今の状態と出来事の数を読む。終わったら一時フォルダは消す。
/// バックアップのファイルは読むだけで、書き換えない。
pub fn drill_backup(backup: &Path) -> Result<DrillReport, StoreError> {
    let backup = if fs::metadata(backup)?.is_dir() {
        newest_backup(backup)?
    } else {
        backup.to_path_buf()
    };
    let backup_version = open_deck_read_only(&backup)?.1;
    // 途中で止まって残ったら、同じフォルダの片付け（[`prune_backups`]）で消せる名前にする。
    let work = tempfile::Builder::new()
        .prefix(".deck-partial-drill-")
        .tempdir()?;
    let location = StoreLocation {
        database: work.path().join("deck.sqlite3"),
        backup_dir: work.path().join("backups"),
    };
    restore_database(&backup, &location.database)?;
    let report = {
        let store = SqliteStore::open(location)?;
        check_integrity(&store.connection)?;
        let state = store.state()?;
        let events: i64 = store
            .connection
            .query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
        DrillReport {
            backup,
            backup_version,
            schema_version: store.schema_version()?,
            rev: state.rev,
            projects: state.projects.len(),
            works: state.works.len(),
            sessions: state.sessions.len(),
            open_attention: state.open_attention.len(),
            events: u64::try_from(events).unwrap_or(0),
        }
    };
    work.close()?;
    Ok(report)
}

/// バックアップのフォルダに置く写しの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyKind {
    /// 保存先の写し `deck-<時刻>.sqlite3`、移行の前の `deck-v<n>-<時刻>.sqlite3`。
    Database,
    /// DB の外のファイルの写し `deck-files-<時刻>/`（[`crate::backup_data_files`]）。
    Files,
}

/// `20261211T093000Z` の形か。
fn is_stamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 8 || i == 15 || b.is_ascii_digit())
}

/// 名前から写しの種類と時刻を読む。写しの名前でなければ `None`。
fn parse_copy_name(name: &str) -> Option<(CopyKind, &str)> {
    if let Some(stamp) = name.strip_prefix("deck-files-") {
        return is_stamp(stamp).then_some((CopyKind::Files, stamp));
    }
    let middle = name.strip_prefix("deck-")?.strip_suffix(".sqlite3")?;
    let stamp = middle.rsplit('-').next()?;
    is_stamp(stamp).then_some((CopyKind::Database, stamp))
}

/// フォルダの中の写しを、種類ごとに新しい順に並べる。名前の時刻で並べる（ファイルの更新時刻は、
/// 別の場所へ写すと変わることがあるので使わない）。名前の形が合っても、保存先の写しは通常のファイル、
/// ファイルの写しはフォルダでなければ（symlink も）数えない。
fn list_copies(dir: &Path, kind: CopyKind) -> Result<Vec<PathBuf>, StoreError> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((found_kind, stamp)) = parse_copy_name(name) else {
            continue;
        };
        if found_kind != kind {
            continue;
        }
        let file_type = entry.file_type()?;
        let right_type = match kind {
            CopyKind::Database => file_type.is_file(),
            CopyKind::Files => file_type.is_dir(),
        };
        if right_type {
            found.push((stamp.to_owned(), name.to_owned(), entry.path()));
        }
    }
    found.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
    Ok(found.into_iter().map(|(_, _, path)| path).collect())
}

/// フォルダの中でいちばん新しい保存先の写し。
pub fn newest_backup(dir: &Path) -> Result<PathBuf, StoreError> {
    list_copies(dir, CopyKind::Database)?
        .into_iter()
        .next()
        .ok_or_else(|| {
            StoreError::Io(format!(
                "保存先の写し（deck-*.sqlite3）がない: {}",
                dir.display()
            ))
        })
}

/// 古い写しの片付け（[`prune_backups`]）の結果。`kept` と `removed` は新しい順。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub kept: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    /// 消した、途中で止まった書きかけ（`.deck-partial-*`）。名前の順。
    pub stale: Vec<PathBuf>,
}

/// 書きかけ（`.deck-partial-*`）を、途中で止まって残ったものとみなすまでの時間。
pub const STALE_PARTIAL: Duration = Duration::from_secs(60 * 60);

/// フォルダ `dir` の直下の書きかけ（`.deck-partial-*`）のうち、`older_than` より前に変わったものを消す。
/// 写しや復元の確かめが途中で止まる（電源が落ちる、kill される）と残る。今まさに書いているものは
/// 新しいので消さない。symlink は指す先をたどらず symlink だけを消す。
fn remove_stale_partials(dir: &Path, older_than: SystemTime) -> Result<Vec<PathBuf>, StoreError> {
    let mut removed = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|name| name.starts_with(".deck-partial-"))
        {
            continue;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if meta.modified()? >= older_than {
            continue;
        }
        let result = if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => removed.push(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    removed.sort();
    Ok(removed)
}

/// フォルダ `dir` の写しを、種類ごとに新しい `keep` 個だけ残し、古いものを消す。
///
/// 数えるのは保存先の写し（`deck-*.sqlite3` で、名前の最後が時刻のもの）と、DB の外のファイルの写し
/// （`deck-files-<時刻>/`）で、種類ごとに別に数える。名前の形が違うものとサブフォルダの中には触らない。
/// `keep` が 0 なら、全部消すことになるので断る。
///
/// あわせて、途中で止まって残った書きかけ（`.deck-partial-*` で、[`STALE_PARTIAL`] より前に変わったもの）も消す。
pub fn prune_backups(dir: &Path, keep: usize) -> Result<PruneReport, StoreError> {
    if keep == 0 {
        return Err(StoreError::Conflict(
            "残す数は 1 以上にする（0 だと写しが全部消える）".into(),
        ));
    }
    let older_than = SystemTime::now()
        .checked_sub(STALE_PARTIAL)
        .unwrap_or(UNIX_EPOCH);
    let mut report = PruneReport {
        stale: remove_stale_partials(dir, older_than)?,
        ..PruneReport::default()
    };
    for kind in [CopyKind::Database, CopyKind::Files] {
        let copies = list_copies(dir, kind)?;
        let (kept, old) = copies.split_at(keep.min(copies.len()));
        report.kept.extend_from_slice(kept);
        for path in old {
            match kind {
                CopyKind::Database => fs::remove_file(path)?,
                CopyKind::Files => fs::remove_dir_all(path)?,
            }
            report.removed.push(path.clone());
        }
    }
    if !report.removed.is_empty() || !report.stale.is_empty() {
        File::open(dir)?.sync_all()?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_names_are_read_from_the_stamp() {
        assert_eq!(
            parse_copy_name("deck-20261211T093000Z.sqlite3"),
            Some((CopyKind::Database, "20261211T093000Z"))
        );
        assert_eq!(
            parse_copy_name("deck-v12-20261211T093000Z.sqlite3"),
            Some((CopyKind::Database, "20261211T093000Z"))
        );
        assert_eq!(
            parse_copy_name("deck-files-20261211T093000Z"),
            Some((CopyKind::Files, "20261211T093000Z"))
        );
        for other in [
            "deck.sqlite3",
            "deck-20261211T093000Z.sqlite3-wal",
            "deck-latest.sqlite3",
            "deck-files-latest",
            "other-20261211T093000Z.sqlite3",
            "deck-2026121XT093000Z.sqlite3",
        ] {
            assert_eq!(parse_copy_name(other), None, "{other}");
        }
        assert_eq!(
            stamp(Timestamp::from_unix_secs(1_796_117_400).unwrap()),
            "20261201T093000Z"
        );
    }
}
