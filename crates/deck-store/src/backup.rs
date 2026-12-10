//! バックアップと復元。SQLite の Online Backup API で写し、検査を通ったものだけを置く。
//! 既存のファイルは上書きしない。

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deck_api::Timestamp;
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};

use crate::StoreError;
use crate::sqlite::{Found, SUPPORTED, current_rev, inspect};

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

pub(crate) fn backup_into_dir(
    source: &Connection,
    backup_dir: &Path,
    prefix: &str,
    at: Timestamp,
) -> Result<PathBuf, StoreError> {
    fs::create_dir_all(backup_dir)?;
    let stamp = at.to_string().replace(['-', ':'], "");
    let destination = backup_dir.join(format!("{prefix}-{stamp}.sqlite3"));
    copy_to_new_file(source, &destination, |_| Ok(()))?;
    Ok(destination)
}

fn open_deck_read_only(path: &Path) -> Result<Connection, StoreError> {
    let connection = open_read_only(path)?;
    match inspect(&connection, SUPPORTED.0 as usize)? {
        Found::Deck(_) => {}
        Found::Empty => {
            return Err(StoreError::Conflict(format!(
                "Deck の保存先ではない: {}",
                path.display()
            )));
        }
    }
    check_integrity(&connection)?;
    Ok(connection)
}

/// 保存先 `database` の写しを `backup_dir` に作る。保存先は読むだけで、サービスが動いていてもよい。
pub fn backup_database(database: &Path, backup_dir: &Path) -> Result<PathBuf, StoreError> {
    let source = open_deck_read_only(database)?;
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
    let source = open_deck_read_only(backup)?;
    let millis = i64::try_from(since_epoch()?.as_millis())
        .map_err(|_| StoreError::Io("今の時刻を読めない".into()))?;
    copy_to_new_file(&source, destination, |restored| {
        let floor = millis.max(current_rev(restored)?.0 + 1);
        restored.execute("INSERT INTO restores(floor) VALUES (?1)", [floor])?;
        Ok(())
    })
}
