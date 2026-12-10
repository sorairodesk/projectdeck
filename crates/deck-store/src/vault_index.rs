//! Deck の Vault の検索・リンク・タグの索引。本文の正本は `<data_dir>/docs/` のファイルで、ここは
//! 索引だけを `<data_dir>/vault-index.sqlite3` に持つ（Deck の状態の SQLite とは別のファイル）。決まりは
//! `deck_api` の `vault.rs` の冒頭。ファイルを歩いて読み、リンクとタグを読み出すのは deck-service
//! （`service/vault/index.rs`）で、ここは渡されたものを入れて引くだけ。
//!
//! 索引の形の版（[`VAULT_INDEX_SCHEMA_VERSION`]）が違うときと、開けない・読めないときは、ファイルを
//! 捨てて作り直す。中身はファイルだけから決まるので、作り直しても同じ答えになる。

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use deck_api::VaultFileKind;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::StoreError;

/// 索引の形の版。変えたら、古い索引は捨てて作り直す。
pub const VAULT_INDEX_SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE files (
    project TEXT NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    modified_at INTEGER NOT NULL,
    PRIMARY KEY (project, path)
);
CREATE VIRTUAL TABLE bodies USING fts5(body, tokenize = 'trigram');
CREATE TABLE links (
    file_id INTEGER NOT NULL,
    ord INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    raw TEXT NOT NULL,
    key TEXT NOT NULL,
    line INTEGER NOT NULL,
    context TEXT NOT NULL
);
CREATE INDEX links_file ON links (file_id);
CREATE INDEX links_key ON links (key);
CREATE TABLE tags (
    file_id INTEGER NOT NULL,
    tag TEXT NOT NULL,
    line INTEGER NOT NULL
);
CREATE INDEX tags_file ON tags (file_id);
CREATE INDEX tags_tag ON tags (tag);
";

/// 索引に入れるファイル1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultIndexFile {
    /// 企画のフォルダから見たパス。
    pub path: String,
    pub kind: VaultFileKind,
    pub size: i64,
    /// 更新時刻（ナノ秒）。外での変更を見分けるのに、大きさと合わせて比べる。
    pub mtime_ns: i64,
    /// 更新時刻（秒）。
    pub modified_at: i64,
    /// 本文。文章の種類で読めたものだけ。
    pub body: Option<String>,
    pub links: Vec<VaultIndexLink>,
    /// `(タグ, 行)`。
    pub tags: Vec<(String, u32)>,
}

/// 書いてあるリンク1つ。`kind` は deck-service が決める数（`[[名前]]` か Markdown のリンクか）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultIndexLink {
    pub kind: i64,
    pub raw: String,
    pub key: String,
    pub line: u32,
    pub context: String,
}

/// 引いたファイル1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultIndexRow {
    pub path: String,
    pub kind: VaultFileKind,
    pub modified_at: i64,
    pub body: Option<String>,
}

/// バックリンクの候補（ほかの書類のリンク）1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultBacklinkRow {
    pub source: String,
    pub link: VaultIndexLink,
}

/// 索引のファイルと、その接続。
pub struct VaultIndex {
    file: PathBuf,
    conn: Mutex<Option<Connection>>,
}

fn io(error: impl std::fmt::Display) -> StoreError {
    StoreError::Io(format!("Vault の索引：{error}"))
}

fn kind_name(kind: VaultFileKind) -> &'static str {
    match kind {
        VaultFileKind::Markdown => "markdown",
        VaultFileKind::Text => "text",
        VaultFileKind::Image => "image",
        VaultFileKind::Pdf => "pdf",
        VaultFileKind::Other => "other",
    }
}

fn kind_of_name(name: &str) -> VaultFileKind {
    match name {
        "markdown" => VaultFileKind::Markdown,
        "text" => VaultFileKind::Text,
        "image" => VaultFileKind::Image,
        "pdf" => VaultFileKind::Pdf,
        _ => VaultFileKind::Other,
    }
}

/// `LIKE` の中で `%`・`_`・`\` をそのままの文字にする。
fn like_pattern(term: &str) -> String {
    let mut out = String::from("%");
    for c in term.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn read_link(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<VaultIndexLink> {
    Ok(VaultIndexLink {
        kind: row.get(at)?,
        raw: row.get(at + 1)?,
        key: row.get(at + 2)?,
        line: row.get(at + 3)?,
        context: row.get(at + 4)?,
    })
}

impl VaultIndex {
    pub fn new(file: PathBuf) -> Self {
        Self {
            file,
            conn: Mutex::default(),
        }
    }

    /// 索引を開いて（なければ作って）`f` を呼ぶ。失敗したら接続を捨て、次は開き直す。
    fn with<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if conn.is_none() {
            *conn = Some(self.open()?);
        }
        let result = f(conn.as_mut().expect("opened above"));
        if result.is_err() {
            *conn = None;
        }
        result.map_err(io)
    }

    /// 索引のファイルを開く。形の版が違うか読めなければ、捨てて作り直す。
    fn open(&self) -> Result<Connection, StoreError> {
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        if let Ok(Some(conn)) = self.try_open() {
            return Ok(conn);
        }
        for suffix in ["", "-wal", "-shm"] {
            let mut name = self.file.clone().into_os_string();
            name.push(suffix);
            let _ = fs::remove_file(PathBuf::from(name));
        }
        let conn = Connection::open(&self.file).map_err(io)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(io)?;
        conn.execute_batch(SCHEMA).map_err(io)?;
        conn.pragma_update(None, "user_version", VAULT_INDEX_SCHEMA_VERSION)
            .map_err(io)?;
        Ok(conn)
    }

    /// 今の形の索引なら開く。
    fn try_open(&self) -> rusqlite::Result<Option<Connection>> {
        if !self.file.exists() {
            return Ok(None);
        }
        let conn = Connection::open(&self.file)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != VAULT_INDEX_SCHEMA_VERSION {
            return Ok(None);
        }
        conn.query_row("SELECT count(*) FROM files", [], |row| row.get::<_, i64>(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
        Ok(Some(conn))
    }

    /// 索引にある企画のファイルと、その `(大きさ, 更新時刻のナノ秒)`。
    pub fn known(&self, project: &str) -> Result<HashMap<String, (i64, i64)>, StoreError> {
        self.with(|conn| {
            let mut statement =
                conn.prepare("SELECT path, size, mtime_ns FROM files WHERE project = ?1")?;
            let rows = statement.query_map([project], |row| {
                Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?)))
            })?;
            rows.collect()
        })
    }

    /// `removed` を消し、`files` を入れ直す（同じパスの古い行は消す）。1つのトランザクションで行う。
    pub fn apply(
        &self,
        project: &str,
        removed: &[String],
        files: &[VaultIndexFile],
    ) -> Result<(), StoreError> {
        self.with(|conn| {
            let tx = conn.transaction()?;
            let paths = removed.iter().chain(files.iter().map(|file| &file.path));
            for path in paths {
                let rowid: Option<i64> = tx
                    .query_row(
                        "SELECT rowid FROM files WHERE project = ?1 AND path = ?2",
                        params![project, path],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(rowid) = rowid {
                    for sql in [
                        "DELETE FROM bodies WHERE rowid = ?1",
                        "DELETE FROM links WHERE file_id = ?1",
                        "DELETE FROM tags WHERE file_id = ?1",
                        "DELETE FROM files WHERE rowid = ?1",
                    ] {
                        tx.execute(sql, [rowid])?;
                    }
                }
            }
            for file in files {
                tx.execute(
                    "INSERT INTO files (project, path, kind, size, mtime_ns, modified_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        project,
                        file.path,
                        kind_name(file.kind),
                        file.size,
                        file.mtime_ns,
                        file.modified_at
                    ],
                )?;
                let rowid = tx.last_insert_rowid();
                if let Some(body) = &file.body {
                    tx.execute(
                        "INSERT INTO bodies (rowid, body) VALUES (?1, ?2)",
                        params![rowid, body],
                    )?;
                }
                for (ord, link) in file.links.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO links (file_id, ord, kind, raw, key, line, context) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            rowid,
                            i64::try_from(ord).unwrap_or(i64::MAX),
                            link.kind,
                            link.raw,
                            link.key,
                            link.line,
                            link.context
                        ],
                    )?;
                }
                for (tag, line) in &file.tags {
                    tx.execute(
                        "INSERT INTO tags (file_id, tag, line) VALUES (?1, ?2, ?3)",
                        params![rowid, tag, line],
                    )?;
                }
            }
            tx.commit()
        })
    }

    /// 語をすべて含む（パスか本文）ファイルを、新しい順（同じならパスの順）に `limit` まで。`LIKE` なので
    /// 英字の大文字と小文字は区別しない。
    pub fn search(
        &self,
        project: &str,
        terms: &[String],
        limit: u32,
    ) -> Result<Vec<VaultIndexRow>, StoreError> {
        self.with(|conn| {
            let mut sql = String::from(
                "SELECT f.path, f.kind, f.modified_at, b.body FROM files f \
                 LEFT JOIN bodies b ON b.rowid = f.rowid WHERE f.project = ?1",
            );
            let mut values = vec![project.to_string()];
            for term in terms {
                values.push(like_pattern(term));
                let n = values.len();
                // 本文は trigram の索引で引く（3文字未満の語は全部を見る）。
                sql.push_str(&format!(
                    " AND (f.path LIKE ?{n} ESCAPE '\\' OR f.rowid IN \
                     (SELECT rowid FROM bodies WHERE body LIKE ?{n} ESCAPE '\\'))"
                ));
            }
            sql.push_str(&format!(
                " ORDER BY f.modified_at DESC, f.path LIMIT {limit}"
            ));
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(params_from_iter(values.iter()), |row| {
                Ok(VaultIndexRow {
                    path: row.get(0)?,
                    kind: kind_of_name(&row.get::<_, String>(1)?),
                    modified_at: row.get(2)?,
                    body: row.get(3)?,
                })
            })?;
            rows.collect()
        })
    }

    /// 企画のファイルのパス。
    pub fn paths(&self, project: &str) -> Result<BTreeSet<String>, StoreError> {
        self.with(|conn| {
            let mut statement = conn.prepare("SELECT path FROM files WHERE project = ?1")?;
            let rows = statement.query_map([project], |row| row.get(0))?;
            rows.collect()
        })
    }

    /// ファイルのリンク（書いてある順）とタグ（重なりなし、名前の順）。索引にないなら `None`。
    #[allow(clippy::type_complexity)]
    pub fn links_of(
        &self,
        project: &str,
        path: &str,
    ) -> Result<Option<(Vec<VaultIndexLink>, Vec<String>)>, StoreError> {
        self.with(|conn| {
            let Some(rowid) = conn
                .query_row(
                    "SELECT rowid FROM files WHERE project = ?1 AND path = ?2",
                    params![project, path],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
            else {
                return Ok(None);
            };
            let mut statement = conn.prepare(
                "SELECT kind, raw, key, line, context FROM links WHERE file_id = ?1 ORDER BY ord",
            )?;
            let links = statement
                .query_map([rowid], |row| read_link(row, 0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut statement =
                conn.prepare("SELECT DISTINCT tag FROM tags WHERE file_id = ?1 ORDER BY tag")?;
            let tags = statement
                .query_map([rowid], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(Some((links, tags)))
        })
    }

    /// `path` を指しうるリンク：パスが `path` の Markdown のリンク（`kind == path_kind`）と、鍵が `names`
    /// のどれかの `[[名前]]`（`kind == name_kind`）。書いた書類のパスの順、行の順。
    pub fn backlink_candidates(
        &self,
        project: &str,
        path: &str,
        path_kind: i64,
        names: &[String],
        name_kind: i64,
    ) -> Result<Vec<VaultBacklinkRow>, StoreError> {
        self.with(|conn| {
            let placeholders = (0..names.len())
                .map(|i| format!("?{}", i + 5))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT f.path, l.kind, l.raw, l.key, l.line, l.context FROM links l \
                 JOIN files f ON f.rowid = l.file_id WHERE f.project = ?1 \
                 AND ((l.kind = ?3 AND l.key = ?2) OR (l.kind = ?4 AND l.key IN ({placeholders}))) \
                 ORDER BY f.path, l.line, l.ord"
            );
            let mut values: Vec<rusqlite::types::Value> = vec![
                project.to_string().into(),
                path.to_string().into(),
                path_kind.into(),
                name_kind.into(),
            ];
            values.extend(names.iter().map(|name| name.clone().into()));
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(params_from_iter(values.iter()), |row| {
                Ok(VaultBacklinkRow {
                    source: row.get(0)?,
                    link: read_link(row, 1)?,
                })
            })?;
            rows.collect()
        })
    }

    /// 企画のタグと、付けたファイルの数（名前の順）。
    pub fn tags(&self, project: &str) -> Result<Vec<(String, u32)>, StoreError> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT t.tag, count(DISTINCT t.file_id) FROM tags t \
                 JOIN files f ON f.rowid = t.file_id WHERE f.project = ?1 \
                 GROUP BY t.tag ORDER BY t.tag",
            )?;
            let rows = statement.query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
    }

    /// タグを付けたファイル（パスの順、本文なし）。
    pub fn tag_docs(&self, project: &str, tag: &str) -> Result<Vec<VaultIndexRow>, StoreError> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT DISTINCT f.path, f.kind, f.modified_at FROM tags t \
                 JOIN files f ON f.rowid = t.file_id WHERE f.project = ?1 AND t.tag = ?2 \
                 ORDER BY f.path",
            )?;
            let rows = statement.query_map(params![project, tag], |row| {
                Ok(VaultIndexRow {
                    path: row.get(0)?,
                    kind: kind_of_name(&row.get::<_, String>(1)?),
                    modified_at: row.get(2)?,
                    body: None,
                })
            })?;
            rows.collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, body: &str, tags: &[&str]) -> VaultIndexFile {
        VaultIndexFile {
            path: path.into(),
            kind: VaultFileKind::Markdown,
            size: body.len() as i64,
            mtime_ns: 1,
            modified_at: 1,
            body: Some(body.into()),
            links: vec![],
            tags: tags.iter().map(|t| (t.to_string(), 1)).collect(),
        }
    }

    #[test]
    fn broken_or_old_indexes_are_rebuilt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault-index.sqlite3");
        let index = VaultIndex::new(path.clone());
        index
            .apply("p", &[], &[file("a.md", "日本語の本文", &["x"])])
            .unwrap();
        let found = index.search("p", &["本".into()], 10).unwrap();
        assert_eq!(found.len(), 1);
        assert!(index.search("q", &["本".into()], 10).unwrap().is_empty());
        drop(index);

        fs::write(&path, b"not a database").unwrap();
        let index = VaultIndex::new(path.clone());
        assert!(index.known("p").unwrap().is_empty(), "壊れた索引は作り直す");
        index.apply("p", &[], &[file("a.md", "x", &[])]).unwrap();
        drop(index);
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", VAULT_INDEX_SCHEMA_VERSION + 1)
            .unwrap();
        assert!(VaultIndex::new(path).known("p").unwrap().is_empty());
    }

    #[test]
    fn replacing_and_removing_files() {
        let dir = tempfile::tempdir().unwrap();
        let index = VaultIndex::new(dir.path().join("i.sqlite3"));
        index
            .apply(
                "p",
                &[],
                &[file("a.md", "古い", &["t"]), file("b.md", "b", &["t"])],
            )
            .unwrap();
        index
            .apply("p", &["b.md".into()], &[file("a.md", "新しい", &[])])
            .unwrap();
        assert!(index.search("p", &["古い".into()], 10).unwrap().is_empty());
        assert_eq!(index.search("p", &["新し".into()], 10).unwrap().len(), 1);
        assert!(index.tags("p").unwrap().is_empty());
        assert_eq!(
            index.paths("p").unwrap().into_iter().collect::<Vec<_>>(),
            ["a.md"]
        );
        assert_eq!(like_pattern("50%_\\"), "%50\\%\\_\\\\%");
    }
}
