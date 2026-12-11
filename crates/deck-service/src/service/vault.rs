//! Deck の Vault：企画ごとの書類の置き場所。決まりは `deck_api` の `vault.rs` の冒頭、HTTP は
//! `http/vault.rs`。
//!
//! 置き場所は `<data_dir>/docs/<企画 ID>/`。クラウドの MCP の書類（`cloud.rs`）と同じ場所で、版の求め方
//! （中身の SHA-256 の頭16桁）と前の中身の残し方（`<data_dir>/docs/.history/`）も同じにする。
//!
//! SMBで他の端末も同じファイルを書き換える。Deck の中の書き込みどうし（クラウドの MCP の書き込みも）は
//! [`VaultFiles`] のロックで1つずつにするが、SMB の書き込みとは調停できない。保存は書く直前に版を確かめ、新しい書類は
//! `linkat` で置いて、すでにあるファイルを上書きしない。
//!
//! 読み書きは、パスを確かめたあとに `doc_files.rs` の [`open_beneath`] と [`open_dir_beneath`] で要素ごとに
//! symlink をたどらずに開き直し、開いたハンドル（書くときは書類のフォルダのハンドル）の上で行う。確かめて
//! から開くまでの間に SMB で途中を symlink へ差し替えられても、企画のフォルダの外を読み書きしない。
//!
//! 検索・リンク・タグは `vault/index.rs` の索引で答える。本文の読み出しは `vault/parse.rs`。

mod index;
mod parse;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use super::doc_files::{DocDir, keep_history, open_beneath, open_dir_beneath, split_path};
use super::*;

/// 索引のファイルの名前（`<data_dir>` の下）。
const INDEX_FILE: &str = "vault-index.sqlite3";
/// frontmatter の `track:` を探すのに読む頭の大きさ。
const FRONTMATTER_MAX_BYTES: u64 = 8 * 1024;

/// Vault のファイルの置き場所と、Deck の中の書き込みのロック。
pub(crate) struct VaultFiles {
    /// `<data_dir>/docs`。
    root: PathBuf,
    /// 扱わないフォルダの名前（小文字。設定の `exclude_names`）。この名前の要素を通るパスは扱わない。
    exclude_names: Vec<String>,
    writing: Mutex<()>,
    /// 検索・リンク・タグの索引（`<data_dir>/vault-index.sqlite3`）。
    index: index::VaultSearch,
}

impl VaultFiles {
    pub(crate) fn new(root: PathBuf, exclude_names: Vec<String>) -> Self {
        let data_dir = root.parent().map(Path::to_path_buf).unwrap_or_default();
        let exclude_names: Vec<String> = exclude_names
            .iter()
            .map(|name| name.to_ascii_lowercase())
            .collect();
        Self {
            index: index::VaultSearch::new(data_dir.join(INDEX_FILE), exclude_names.clone()),
            root,
            exclude_names,
            writing: Mutex::default(),
        }
    }

    /// Deck の中の書き込みのロック。同じ置き場所に書くクラウドの MCP（`cloud.rs`）も、今の中身を読んで
    /// から置き換えるまでこのロックを持つ。
    pub(crate) fn write_lock(&self) -> &Mutex<()> {
        &self.writing
    }

    /// 除く名前の要素か。完全一致と `-<名前>` で終わる名前の両方を除く（設定の説明と同じ）。
    pub(crate) fn excluded(&self, part: &str) -> bool {
        excluded_name(&self.exclude_names, part)
    }

    /// `/` で区切った相対パスが、除く名前の要素を通るか。クラウドの MCP の書類の読み書きも、
    /// 画面の Vault と同じくこれで断る。
    pub(crate) fn excludes_path(&self, path: &str) -> bool {
        path.split('/').any(|part| self.excluded(part))
    }

    /// 企画のフォルダの中の、書類のファイルの場所。途中に symlink があれば断る。ここで確かめたパスは
    /// そのまま使わず、[`open_beneath`] などで開き直す。
    fn file(&self, project: &ProjectId, path: &str) -> Result<PathBuf, ApiError> {
        check_project_dir(project)?;
        check_doc_path(path)?;
        let parts: Vec<&str> = path.split('/').collect();
        if parts.iter().any(|part| part.starts_with('.')) {
            return Err(invalid(format!(
                "{path} は隠しファイル（`.` で始まる名前）を通るので使えない"
            )));
        }
        if parts.iter().any(|part| self.excluded(part)) {
            return Err(forbidden(format!(
                "{path} は除くフォルダを通るので使えない"
            )));
        }
        let mut current = self.project_dir(project)?;
        for (index, part) in parts.iter().enumerate() {
            current.push(part);
            let last = index + 1 == parts.len();
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(forbidden(format!("{path} は symlink を通るので使えない")));
                }
                Ok(meta) if !last && !meta.is_dir() => {
                    return Err(invalid(format!("{path} の途中がフォルダではない")));
                }
                Ok(meta) if last && meta.is_dir() => {
                    return Err(invalid(format!("{path} はフォルダ")));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(internal(error)),
            }
        }
        Ok(current)
    }

    /// 書類を読むために開く。[`Self::file`] でパスを確かめたあと、置き場所から要素ごとに symlink を
    /// たどらずに開き直すので、確かめてから開くまでの間に途中を symlink へ差し替えられても外を読まない。
    /// なければ `not_found`。
    fn open(&self, project: &ProjectId, path: &str) -> Result<(File, fs::Metadata), ApiError> {
        self.file(project, path)?;
        no_symlink(&self.root)?;
        open_beneath(&self.root, &format!("{}/{path}", project.0), path)
    }

    /// 書類の入るフォルダを、置き場所から要素ごとに symlink をたどらずに開き、最後の名前と返す。`create`
    /// なら、ないフォルダを作る。パスは [`Self::file`] で確かめ済みのもの。
    fn open_parent<'a>(
        &self,
        project: &ProjectId,
        path: &'a str,
        create: bool,
    ) -> Result<(DocDir, &'a str), ApiError> {
        let (folders, name) = split_path(path);
        let mut parts = vec![project.0.as_str()];
        parts.extend(folders);
        Ok((open_dir_beneath(&self.root, &parts, path, create)?, name))
    }

    /// 新しい書類を置く。同じ中身がもうあれば（再送）、何もしない。Deck の中の書き込みのロックを持って呼ぶ。
    fn create_doc(&self, project: &ProjectId, path: &str, text: &[u8]) -> Result<(), ApiError> {
        // 先に、作らずに場所を確かめる（断るパスのフォルダを作らない）。
        self.file(project, path)?;
        self.create_checked(project, path, text)
    }

    /// [`Self::create_doc`] の、パスを確かめたあと。読むのも置くのも、開いたフォルダのハンドルの上で行う。
    fn create_checked(&self, project: &ProjectId, path: &str, text: &[u8]) -> Result<(), ApiError> {
        let current = match self.open_parent(project, path, false) {
            Ok((dir, name)) => dir.read(name, VAULT_TEXT_MAX_BYTES as u64)?,
            Err(error) if error.kind == ApiErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        match current {
            Some(bytes) if bytes == text => Ok(()),
            Some(_) => Err(api_error(
                ApiErrorKind::Conflict,
                format!("{path} はもうある。開いて保存する"),
            )),
            None => {
                let (dir, name) = self.open_parent(project, path, true)?;
                let tmp = dir.write_tmp(name, text)?;
                // `linkat` は置き先があれば失敗するので、SMB で同時に作られたファイルを上書きしない。
                let placed = dir.link_new(&tmp, name);
                let _ = dir.remove(&tmp);
                match placed {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(api_error(
                        ApiErrorKind::Conflict,
                        format!("{path} は作る途中に他で作られた。開いて確かめる"),
                    )),
                    Err(error) => Err(internal(error)),
                }
            }
        }
    }

    /// 版を確かめて書類を保存する。今の中身が同じなら（再送）、書かない。Deck の中の書き込みのロックを
    /// 持って呼ぶ。
    fn save_doc(
        &self,
        project: &ProjectId,
        path: &str,
        text: &[u8],
        version: &str,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        self.file(project, path)?;
        self.save_checked(project, path, text, version, now)
    }

    /// [`Self::save_doc`] の、パスを確かめたあと。今の中身を読むのも、前の中身を残すのも、置き換えるのも、
    /// 開いたハンドルの上で行う。
    fn save_checked(
        &self,
        project: &ProjectId,
        path: &str,
        text: &[u8],
        version: &str,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        let gone = || not_found(format!("書類 {path}（開いたあとに消されたか、移された）"));
        let (dir, name) = match self.open_parent(project, path, false) {
            Err(error) if error.kind == ApiErrorKind::NotFound => return Err(gone()),
            opened => opened?,
        };
        let current = dir
            .read(name, VAULT_TEXT_MAX_BYTES as u64)?
            .ok_or_else(gone)?;
        if current == text {
            return Ok(());
        }
        let current_version = doc_version(&current);
        if current_version != version {
            return Err(api_error(
                ApiErrorKind::Conflict,
                format!(
                    "{path} は開いたあとに他で書き換わった（今の版 {current_version}）。上書きしていない"
                ),
            ));
        }
        keep_history(
            &self.root,
            &project.0,
            path,
            &current,
            &current_version,
            now.unix_secs(),
        )?;
        let tmp = dir.write_tmp(name, text)?;
        if let Err(error) = dir.replace(&tmp, name) {
            let _ = dir.remove(&tmp);
            return Err(internal(error));
        }
        Ok(())
    }

    /// 企画のフォルダ。置き場所と企画のフォルダが symlink なら断る。
    fn project_dir(&self, project: &ProjectId) -> Result<PathBuf, ApiError> {
        check_project_dir(project)?;
        no_symlink(&self.root)?;
        let dir = self.root.join(&project.0);
        no_symlink(&dir)?;
        Ok(dir)
    }
}

fn forbidden(message: impl Into<String>) -> ApiError {
    api_error(ApiErrorKind::Forbidden, message)
}

/// 書類の版。中身の SHA-256 の頭16桁（クラウドの MCP と同じ値）。
pub(crate) fn doc_version(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// 大きいファイルも、少しずつ読んで版を求める。
fn file_version(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
    }
    Ok(hasher.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// 企画の ID が、フォルダの名前に使えるか。
fn check_project_dir(project: &ProjectId) -> Result<(), ApiError> {
    match is_plain_id(&project.0) {
        true => Ok(()),
        false => Err(invalid(format!(
            "企画の ID {project} は書類の置き場所に使えない"
        ))),
    }
}

fn no_symlink(path: &Path) -> Result<(), ApiError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(forbidden(format!(
            "書類の置き場所 {} が symlink なので使えない",
            path.display()
        ))),
        _ => Ok(()),
    }
}

fn modified_at(meta: &fs::Metadata) -> Timestamp {
    let secs = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    Timestamp::from_unix_secs(secs).unwrap_or_else(|| Timestamp::from_unix_secs(0).unwrap())
}

fn size32(meta: &fs::Metadata) -> u32 {
    u32::try_from(meta.len()).unwrap_or(u32::MAX)
}

/// 除く名前（小文字）に当たるパスの要素か。完全一致と `-<名前>` で終わる名前の両方を除く
/// （設定の `exclude_names` の説明と同じ）。一覧・索引・読み書きのどれもこれで決める。
pub(crate) fn excluded_name(exclude_names: &[String], part: &str) -> bool {
    let part = part.to_ascii_lowercase();
    exclude_names.iter().any(|name| {
        part.strip_suffix(name.as_str())
            .is_some_and(|head| head.is_empty() || head.ends_with('-'))
    })
}

/// 企画のフォルダの中のファイル（相対パスと、その情報）。隠しファイル、symlink、除く名前の
/// フォルダとファイルは出さない。`limit` を超えたら止め、`true` を返す。
fn walk(
    dir: &Path,
    prefix: &str,
    limit: usize,
    exclude_names: &[String],
    out: &mut Vec<(String, fs::Metadata)>,
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') || excluded_name(exclude_names, &name) {
            continue;
        }
        // `DirEntry::metadata` は symlink をたどらない。
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let path = match prefix {
            "" => name,
            _ => format!("{prefix}/{name}"),
        };
        if meta.is_dir() {
            if walk(&entry.path(), &path, limit, exclude_names, out) {
                return true;
            }
        } else if meta.is_file() {
            if out.len() >= limit {
                return true;
            }
            out.push((path, meta));
        }
    }
    false
}

/// Markdown の頭の frontmatter（`---` で挟んだ部分）にある `track:`（`tracks:` も）の値。値は1つでも、
/// `[a, b]` でも、`- a` の並びでもよい。frontmatter が閉じていなければ何も返さない。
fn frontmatter_tracks(head: &str) -> Vec<String> {
    parse::frontmatter(head).map_or_else(Vec::new, |front| {
        front
            .values(&["track", "tracks"])
            .map(|(value, _)| value.to_string())
            .collect()
    })
}

/// 企画のフォルダの中のファイルの頭を読み、frontmatter の `track:` を返す。
fn read_frontmatter_tracks(dir: &Path, path: &str) -> Vec<String> {
    let mut head = Vec::new();
    let read = open_beneath(dir, path, path).map(|(file, _)| {
        file.take(FRONTMATTER_MAX_BYTES)
            .read_to_end(&mut head)
            .is_ok()
    });
    match read {
        Ok(true) => frontmatter_tracks(&String::from_utf8_lossy(&head)),
        _ => Vec::new(),
    }
}

/// 企画のしまっていない Track の、書類の link。
struct Links {
    /// Track の順。
    tracks: Vec<Track>,
    known: HashSet<TrackId>,
}

impl Links {
    fn doc_links(&self) -> impl Iterator<Item = (&TrackId, &str)> {
        self.tracks.iter().flat_map(|track| {
            track.links.iter().filter_map(move |link| match &link.item {
                TrackItem::Doc(doc) => Some((&track.id, doc.path.as_str())),
                _ => None,
            })
        })
    }

    /// 書類を結んだ Track（link のあとに frontmatter）。企画にある Track だけ、重なりなし。
    fn tracks_of(&self, path: &str, frontmatter: Vec<String>) -> Vec<TrackId> {
        let mut out: Vec<TrackId> = Vec::new();
        let linked = self
            .doc_links()
            .filter(|(_, p)| *p == path)
            .map(|(id, _)| id.clone());
        let marked = frontmatter
            .into_iter()
            .map(TrackId)
            .filter(|id| self.known.contains(id));
        for id in linked.chain(marked) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
        out
    }
}

impl Service {
    fn vault_links(&self, project: &ProjectId) -> Result<Links, ApiError> {
        let inner = lock(&self.inner);
        stored_project(&inner, project)?;
        let tracks: Vec<Track> = inner
            .store
            .state()?
            .tracks
            .into_iter()
            .filter(|t| &t.project == project && t.archived_at.is_none())
            .collect();
        let known = tracks.iter().map(|t| t.id.clone()).collect();
        Ok(Links { tracks, known })
    }

    /// 企画の書類の一覧と、先にファイルがない Track の link。
    pub fn list_vault(&self, project: &ProjectId) -> Result<VaultList, ApiError> {
        let links = self.vault_links(project)?;
        let dir = self.vault.project_dir(project)?;
        let mut files = Vec::new();
        let truncated = walk(
            &dir,
            "",
            VAULT_LIST_MAX,
            &self.vault.exclude_names,
            &mut files,
        );
        let entries = files
            .into_iter()
            .map(|(path, meta)| {
                let kind = VaultFileKind::of(&path);
                let frontmatter = match kind {
                    VaultFileKind::Markdown => read_frontmatter_tracks(&dir, &path),
                    _ => Vec::new(),
                };
                VaultEntry {
                    tracks: links.tracks_of(&path, frontmatter),
                    kind,
                    size: size32(&meta),
                    modified_at: modified_at(&meta),
                    path,
                }
            })
            .collect();
        let missing = links
            .doc_links()
            .filter(|(_, path)| {
                !self
                    .vault
                    .file(project, path)
                    .is_ok_and(|file| fs::symlink_metadata(file).is_ok_and(|m| m.is_file()))
            })
            .map(|(track, path)| VaultMissingLink {
                track: track.clone(),
                path: path.to_string(),
            })
            .collect();
        Ok(VaultList {
            project: project.clone(),
            entries,
            missing,
            truncated,
        })
    }

    /// 書類1つ。なければ `not_found`。
    pub fn vault_doc(&self, project: &ProjectId, path: &str) -> Result<VaultDoc, ApiError> {
        let links = self.vault_links(project)?;
        self.read_vault_doc(&links, project, path)
    }

    /// 書類を開いて、開いたハンドルで読む。
    fn read_vault_doc(
        &self,
        links: &Links,
        project: &ProjectId,
        path: &str,
    ) -> Result<VaultDoc, ApiError> {
        let (mut file, meta) = self.vault.open(project, path)?;
        let kind = VaultFileKind::of(path);
        let (version, text) = if kind.is_text() && meta.len() <= VAULT_TEXT_MAX_BYTES as u64 {
            // 開いたあとに伸びても、上限の次の1バイトまでしか持たない。超えたら大きいファイルとして扱う。
            let mut bytes = Vec::new();
            (&mut file)
                .take(VAULT_TEXT_MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(internal)?;
            if bytes.len() <= VAULT_TEXT_MAX_BYTES {
                (doc_version(&bytes), String::from_utf8(bytes).ok())
            } else {
                (
                    file_version(bytes.as_slice().chain(file)).map_err(internal)?,
                    None,
                )
            }
        } else {
            (file_version(file).map_err(internal)?, None)
        };
        let frontmatter = match (kind, &text) {
            (VaultFileKind::Markdown, Some(text)) => frontmatter_tracks(text),
            _ => Vec::new(),
        };
        Ok(VaultDoc {
            path: path.to_string(),
            kind,
            size: size32(&meta),
            modified_at: modified_at(&meta),
            version,
            text,
            tracks: links.tracks_of(path, frontmatter),
        })
    }

    /// `GetVaultFile` で送るファイル（パスを確かめて開いたハンドル）と種類。なければ `not_found`。
    pub fn vault_file(
        &self,
        project: &ProjectId,
        path: &str,
    ) -> Result<(File, VaultFileKind), ApiError> {
        {
            let inner = lock(&self.inner);
            stored_project(&inner, project)?;
        }
        let (file, _) = self.vault.open(project, path)?;
        Ok((file, VaultFileKind::of(path)))
    }

    /// 新しい書類を作る。同じ中身がもうあれば（再送）、そのまま返す。
    pub fn create_vault_doc(
        &self,
        project: &ProjectId,
        request: CreateVaultDocRequest,
    ) -> Result<VaultDoc, ApiError> {
        let path = request.path.as_str();
        check_text(path, &request.text)?;
        let links = self.vault_links(project)?;
        if let Some(track) = &request.track
            && !links.known.contains(track)
        {
            return Err(invalid(format!(
                "Track {track} は企画 {project} のしまっていない Track ではない"
            )));
        }
        {
            let _writing = lock(&self.vault.writing);
            self.vault
                .create_doc(project, path, request.text.as_bytes())?;
        }
        if let Some(track) = &request.track {
            self.add_track_link(
                track,
                TrackLinkRequest {
                    item: TrackItem::Doc(DocItem { path: path.into() }),
                    idempotency_key: request.idempotency_key.clone(),
                },
            )?;
        }
        self.vault.index.touch(project);
        let links = self.vault_links(project)?;
        self.read_vault_doc(&links, project, path)
    }

    /// 版を確かめて書類を保存する。今の中身が同じなら（再送）、書かずに返す。
    pub fn save_vault_doc(
        &self,
        project: &ProjectId,
        request: SaveVaultDocRequest,
    ) -> Result<VaultDoc, ApiError> {
        let path = request.path.as_str();
        check_text(path, &request.text)?;
        let links = self.vault_links(project)?;
        {
            let _writing = lock(&self.vault.writing);
            self.vault.save_doc(
                project,
                path,
                request.text.as_bytes(),
                &request.version,
                self.clock.now(),
            )?;
        }
        self.vault.index.touch(project);
        self.read_vault_doc(&links, project, path)
    }

    /// 企画があることを確かめ、企画のフォルダを返す。
    fn vault_project_dir(&self, project: &ProjectId) -> Result<PathBuf, ApiError> {
        {
            let inner = lock(&self.inner);
            stored_project(&inner, project)?;
        }
        self.vault.project_dir(project)
    }

    /// 本文とパスの検索。
    pub fn search_vault(
        &self,
        project: &ProjectId,
        query: VaultSearchQuery,
    ) -> Result<VaultSearchResult, ApiError> {
        let text = query.q.trim().to_string();
        let terms: Vec<String> = text.split_whitespace().map(str::to_string).collect();
        if terms.is_empty() {
            return Err(invalid("検索の語が空"));
        }
        let limit = query
            .limit
            .unwrap_or(VAULT_SEARCH_DEFAULT_LIMIT)
            .clamp(1, VAULT_SEARCH_MAX_LIMIT);
        let dir = self.vault_project_dir(project)?;
        let mut rows = self.vault.index.search(project, &dir, &terms, limit)?;
        let truncated = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let hits = rows
            .into_iter()
            .map(|(hit, body)| VaultHit {
                snippet: body
                    .as_deref()
                    .and_then(|body| index::snippet(body, &terms)),
                ..hit
            })
            .collect();
        Ok(VaultSearchResult {
            project: project.clone(),
            query: text,
            hits,
            truncated,
        })
    }

    /// 書類のリンク先・バックリンク・タグ。ファイルがなければ `not_found`。
    pub fn vault_doc_links(
        &self,
        project: &ProjectId,
        path: &str,
    ) -> Result<VaultDocLinks, ApiError> {
        let dir = self.vault_project_dir(project)?;
        // パスの決まり（外へ出ない、symlink を通らない）を、ほかのルートと同じに確かめる。
        self.vault.file(project, path)?;
        self.vault
            .index
            .links(project, &dir, path)?
            .ok_or_else(|| not_found(format!("書類 {path}")))
    }

    /// 企画のタグの一覧。
    pub fn vault_tags(&self, project: &ProjectId) -> Result<VaultTags, ApiError> {
        let dir = self.vault_project_dir(project)?;
        Ok(VaultTags {
            project: project.clone(),
            tags: self.vault.index.tags(project, &dir)?,
        })
    }

    /// タグを付けた書類。
    pub fn vault_tag_docs(
        &self,
        project: &ProjectId,
        query: VaultTagQuery,
    ) -> Result<VaultTagDocs, ApiError> {
        let tag = query.name.trim().trim_start_matches('#').to_string();
        if tag.is_empty() {
            return Err(invalid("タグの名前が空"));
        }
        let dir = self.vault_project_dir(project)?;
        Ok(VaultTagDocs {
            project: project.clone(),
            hits: self.vault.index.tag_docs(project, &dir, &tag)?,
            tag,
        })
    }
}

/// 書けるのは文章の種類で、上限までの大きさ。
fn check_text(path: &str, text: &str) -> Result<(), ApiError> {
    if !VaultFileKind::of(path).is_text() {
        return Err(invalid(format!(
            "{path} は文章の種類（.md、.txt など）ではないので、Deck の中では書けない"
        )));
    }
    if text.len() > VAULT_TEXT_MAX_BYTES {
        return Err(invalid(format!("本文は {VAULT_TEXT_MAX_BYTES} バイトまで")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::FileTypeExt;

    fn files() -> (tempfile::TempDir, VaultFiles) {
        let dir = tempfile::tempdir().unwrap();
        let files = VaultFiles::new(dir.path().join("docs"), vec!["company".into()]);
        (dir, files)
    }

    #[test]
    fn paths_stay_inside_the_project_folder() {
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        for bad in [
            "../x.md",
            "/etc/passwd",
            "a/../../x.md",
            "a//b.md",
            "a\\b.md",
            "%2e%2e/x.md",
            "C:/x.md",
            ".hidden.md",
            "a/.git/config",
            "company/x.md",
            "work/Company/x.md",
            "",
        ] {
            assert!(files.file(&project, bad).is_err(), "{bad}");
        }
        for project in ["../x", "", ".x", "a/b"] {
            assert!(
                files.file(&ProjectId(project.into()), "a.md").is_err(),
                "{project}"
            );
        }
        assert!(!dir.path().join("x.md").exists());
        let ok = files.file(&project, "notes/a.md").unwrap();
        assert!(ok.starts_with(dir.path().join("docs").join("PD-DEV-0001")));
    }

    #[test]
    fn excluded_names_match_whole_names_and_dash_suffixes() {
        let names = vec!["company".to_string()];
        for hit in ["company", "Company", "acme-company", "x-COMPANY"] {
            assert!(excluded_name(&names, hit), "{hit}");
        }
        for miss in ["companyx", "mycompany", "company-notes", "notes", ""] {
            assert!(!excluded_name(&names, miss), "{miss}");
        }
        // 設定に書かなければ何も除かない。
        assert!(!excluded_name(&[], "company"));
    }

    #[test]
    fn listing_skips_the_same_folders_that_reading_refuses() {
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        let root = dir.path().join("docs").join("PD-DEV-0001");
        for folder in ["notes", "company", "acme-company", "companyx"] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("a.md"), "x").unwrap();
        }
        let mut found = Vec::new();
        walk(&root, "", 100, &files.exclude_names, &mut found);
        let found: Vec<&str> = found.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(found, ["companyx/a.md", "notes/a.md"]);
        // 一覧に出ないものは、開くこともできない。
        for path in ["company/a.md", "acme-company/a.md"] {
            assert!(files.excludes_path(path), "{path}");
            assert!(files.file(&project, path).is_err(), "{path}");
        }
        for path in found {
            assert!(!files.excludes_path(path), "{path}");
            assert!(files.file(&project, path).is_ok(), "{path}");
        }
    }

    #[test]
    fn excluded_names_apply_to_file_names_too() {
        // 除く名前はフォルダだけでなくファイルの名前にも効く。ファイルは拡張子まで含めた名前で比べる。
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        let root = dir.path().join("docs").join("PD-DEV-0001");
        fs::create_dir_all(root.join("notes")).unwrap();
        for file in [
            "x-company",
            "company",
            "notes/acme-COMPANY",
            "company.md",
            "notes/a.md",
        ] {
            fs::write(root.join(file), "x").unwrap();
        }
        let mut found = Vec::new();
        walk(&root, "", 100, &files.exclude_names, &mut found);
        let found: Vec<&str> = found.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(found, ["company.md", "notes/a.md"]);
        for path in ["x-company", "company", "notes/acme-COMPANY"] {
            assert!(files.excludes_path(path), "{path}");
            assert!(files.file(&project, path).is_err(), "{path}");
        }
        assert!(!files.excludes_path("company.md"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_refused() {
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        let root = dir.path().join("docs").join("PD-DEV-0001");
        fs::create_dir_all(&root).unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.md"), "s").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), root.join("file.md")).unwrap();
        assert!(files.file(&project, "link/secret.md").is_err());
        assert!(files.file(&project, "link/new.md").is_err());
        assert!(files.file(&project, "file.md").is_err());
        assert!(!outside.join("new.md").exists());
        let mut found = Vec::new();
        walk(&root, "", 100, &files.exclude_names, &mut found);
        assert!(found.is_empty(), "symlink は一覧に出さない: {found:?}");

        // 企画のフォルダそのものが symlink でも断る。
        let other = ProjectId("PD-DEV-0002".into());
        std::os::unix::fs::symlink(&outside, dir.path().join("docs").join("PD-DEV-0002")).unwrap();
        assert!(files.file(&other, "secret.md").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn open_refuses_symlinks_even_when_swapped_in_after_the_check() {
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        let root = dir.path().join("docs").join("PD-DEV-0001");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/plan.md"), "inside").unwrap();
        fs::write(root.join("top.md"), "inside").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("plan.md"), "secret").unwrap();
        fs::write(outside.join("top.md"), "secret").unwrap();

        let read = |path: &str| {
            let (mut file, _) = files.open(&project, path)?;
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            Ok::<_, ApiError>(text)
        };
        assert_eq!(read("notes/plan.md").unwrap(), "inside");

        // パスを確かめたあと、開く前に途中のフォルダを外への symlink へ差し替える。
        files.file(&project, "notes/plan.md").unwrap();
        fs::rename(root.join("notes"), root.join("notes-old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("notes")).unwrap();
        let error = open_beneath(&root, "notes/plan.md", "notes/plan.md").unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        assert_eq!(
            read("notes/plan.md").unwrap_err().kind,
            ApiErrorKind::Forbidden
        );

        // 最後のファイルを差し替えても同じ。
        files.file(&project, "top.md").unwrap();
        fs::remove_file(root.join("top.md")).unwrap();
        std::os::unix::fs::symlink(outside.join("top.md"), root.join("top.md")).unwrap();
        let error = open_beneath(&root, "top.md", "top.md").unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);

        // 企画のフォルダそのものを差し替えても、置き場所から開くので外を読まない。
        fs::rename(&root, dir.path().join("docs").join("moved")).unwrap();
        std::os::unix::fs::symlink(&outside, &root).unwrap();
        let error =
            open_beneath(&dir.path().join("docs"), "PD-DEV-0001/plan.md", "plan.md").unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);

        // フォルダやないものは、それぞれの理由で断る。
        fs::remove_file(&root).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("file.md"), "x").unwrap();
        for (path, kind) in [
            ("sub", ApiErrorKind::Invalid),
            ("file.md/x.md", ApiErrorKind::Invalid),
            ("none.md", ApiErrorKind::NotFound),
            ("none/x.md", ApiErrorKind::NotFound),
        ] {
            assert_eq!(
                open_beneath(&root, path, path).unwrap_err().kind,
                kind,
                "{path}"
            );
            assert_eq!(read(path).unwrap_err().kind, kind, "{path}");
        }
        assert_eq!(read("file.md").unwrap(), "x");
    }

    #[cfg(unix)]
    #[test]
    fn writes_refuse_symlinks_swapped_in_after_the_check() {
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        let docs = dir.path().join("docs");
        let root = docs.join("PD-DEV-0001");
        let now = Timestamp::from_unix_secs(1_000).unwrap();
        files
            .create_doc(&project, "notes/plan.md", b"inside")
            .unwrap();
        // 同じ中身の再送は、何もしない。
        files
            .create_doc(&project, "notes/plan.md", b"inside")
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("notes/plan.md")).unwrap(),
            "inside"
        );
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("plan.md"), "secret").unwrap();
        let secret_version = doc_version(b"secret");

        // パスを確かめたあと、書く前に途中のフォルダを外への symlink へ差し替える。
        files.file(&project, "notes/plan.md").unwrap();
        fs::rename(root.join("notes"), root.join("notes-old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("notes")).unwrap();
        let error = files
            .save_checked(&project, "notes/plan.md", b"written", &secret_version, now)
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        let error = files
            .save_checked(&project, "notes/plan.md", b"written", "0000", now)
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        assert!(!error.message.contains(&secret_version), "外の版を見せない");
        let error = files
            .create_checked(&project, "notes/new.md", b"written")
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        // 検査からでも断る。
        assert_eq!(
            files
                .save_doc(&project, "notes/plan.md", b"written", &secret_version, now)
                .unwrap_err()
                .kind,
            ApiErrorKind::Forbidden
        );
        assert_eq!(
            fs::read_to_string(outside.join("plan.md")).unwrap(),
            "secret"
        );
        assert!(!outside.join("new.md").exists());
        assert!(!docs.join(".history").exists(), "外の中身を残さない");

        // 戻すと保存でき、前の中身を残す。古い版では上書きしない。
        fs::remove_file(root.join("notes")).unwrap();
        fs::rename(root.join("notes-old"), root.join("notes")).unwrap();
        files
            .save_doc(
                &project,
                "notes/plan.md",
                b"second",
                &doc_version(b"inside"),
                now,
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("notes/plan.md")).unwrap(),
            "second"
        );
        let kept = docs
            .join(".history/PD-DEV-0001/notes")
            .join(format!("plan.md@1000-{}", doc_version(b"inside")));
        assert_eq!(fs::read(kept).unwrap(), b"inside");
        assert_eq!(
            files
                .save_doc(
                    &project,
                    "notes/plan.md",
                    b"third",
                    &doc_version(b"inside"),
                    now
                )
                .unwrap_err()
                .kind,
            ApiErrorKind::Conflict
        );
        let left: Vec<_> = fs::read_dir(root.join("notes"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(left, ["plan.md"], "一時のファイルを残さない");

        // 前の中身の置き場所の途中が symlink でも、外に書かず、書類も書き換えない。
        fs::remove_dir_all(docs.join(".history/PD-DEV-0001")).unwrap();
        std::os::unix::fs::symlink(&outside, docs.join(".history/PD-DEV-0001")).unwrap();
        let error = files
            .save_doc(
                &project,
                "notes/plan.md",
                b"third",
                &doc_version(b"second"),
                now,
            )
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        assert!(!outside.join("notes").exists());
        assert_eq!(
            fs::read_to_string(root.join("notes/plan.md")).unwrap(),
            "second"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifos_and_sockets_at_the_target_do_not_hang() {
        let (dir, files) = files();
        let project = ProjectId("PD-DEV-0001".into());
        let root = dir.path().join("docs").join("PD-DEV-0001");
        fs::create_dir_all(root.join("notes")).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(root.join("notes/pipe.md"))
            .status()
            .unwrap();
        assert!(made.success());
        let _socket = std::os::unix::net::UnixListener::bind(root.join("notes/sock.md")).unwrap();

        // 止まったら試験が終わらないので、別のスレッドで動かして待つ時間を限る。
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let now = Timestamp::from_unix_secs(0).unwrap();
            let kinds: Vec<_> = ["notes/pipe.md", "notes/sock.md"]
                .into_iter()
                .flat_map(|path| {
                    [
                        files.create_doc(&project, path, b"x").map_err(|e| e.kind),
                        files
                            .save_doc(&project, path, b"x", "0000", now)
                            .map_err(|e| e.kind),
                        files.open(&project, path).map(|_| ()).map_err(|e| e.kind),
                    ]
                })
                .collect();
            let _ = sent.send(kinds);
        });
        let kinds = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("FIFO やソケットを開いて止まらない");
        assert_eq!(kinds, vec![Err(ApiErrorKind::Invalid); 6]);
        assert!(
            fs::symlink_metadata(root.join("notes/pipe.md"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
    }

    #[test]
    fn frontmatter_tracks_are_read_in_three_forms() {
        assert_eq!(frontmatter_tracks("---\ntrack: t1\n---\nbody"), ["t1"]);
        assert_eq!(
            frontmatter_tracks("\u{feff}---\ntitle: x\ntracks: [\"t1\", t2]\n---\n"),
            ["t1", "t2"]
        );
        assert_eq!(
            frontmatter_tracks("---\ntrack:\n  - t1\n  - 't2'\ndate: 1\n---\n"),
            ["t1", "t2"]
        );
        assert!(
            frontmatter_tracks("track: t1\n").is_empty(),
            "frontmatter の外"
        );
        assert!(
            frontmatter_tracks("---\ntrack: t1\n").is_empty(),
            "閉じていない"
        );
        assert!(frontmatter_tracks("---\ntrack: \"\"\n---\n").is_empty());
    }

    #[test]
    fn version_matches_the_cloud_documents() {
        // クラウドの MCP の `doc_version`（SHA-256 の16進の頭16桁）と同じ値になる。
        assert_eq!(doc_version(b"abc"), "ba7816bf8f01cfea");
        let (dir, _) = files();
        let file = dir.path().join("a.bin");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(
            file_version(File::open(&file).unwrap()).unwrap(),
            "ba7816bf8f01cfea"
        );
    }
}
