//! Deck の Vault：企画ごとの書類の置き場所。決まりは `deck_api` の `vault.rs` の冒頭、HTTP は
//! `http/vault.rs`。
//!
//! 置き場所は `<data_dir>/docs/<企画 ID>/`。クラウドの MCP の書類（`cloud.rs`）と同じ場所で、版の求め方
//! （中身の SHA-256 の頭16桁）と前の中身の残し方（`<data_dir>/docs/.history/`）も同じにする。
//!
//! SMBで他の端末も同じファイルを書き換える。Deck の中の書き込みどうしは [`VaultFiles`] のロックで
//! 1つずつにするが、SMB の書き込みとは調停できない。保存は書く直前に版を確かめ、新しい書類は
//! `hard_link` で置いて、すでにあるファイルを上書きしない。
//!
//! 読むときは、パスを確かめたあとに [`open_beneath`] で要素ごとに symlink をたどらずに開き直し、開いた
//! ハンドルで読む。確かめてから開くまでの間に SMB で途中を symlink へ差し替えられても、企画のフォルダの外を
//! 読まない。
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

    /// 除く名前の要素か。完全一致と `-<名前>` で終わる名前の両方を除く（設定の説明と同じ）。
    fn excluded(&self, part: &str) -> bool {
        let part = part.to_ascii_lowercase();
        self.exclude_names
            .iter()
            .any(|name| part == *name || part.ends_with(&format!("-{name}")))
    }

    /// 企画のフォルダの中の、書類のファイルの場所。途中に symlink があれば断る。`create` なら、なかった
    /// 親のフォルダを作る。
    fn file(&self, project: &ProjectId, path: &str, create: bool) -> Result<PathBuf, ApiError> {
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
        if create {
            fs::create_dir_all(&current).map_err(internal)?;
            no_symlink(&current)?;
        }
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
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if create && !last {
                        fs::create_dir(&current).map_err(internal)?;
                    }
                }
                Err(error) => return Err(internal(error)),
            }
        }
        Ok(current)
    }

    /// 書類を読むために開く。[`Self::file`] でパスを確かめたあと、置き場所から要素ごとに symlink を
    /// たどらずに開き直すので、確かめてから開くまでの間に途中を symlink へ差し替えられても外を読まない。
    /// なければ `not_found`。
    fn open(&self, project: &ProjectId, path: &str) -> Result<(File, fs::Metadata), ApiError> {
        self.file(project, path, false)?;
        no_symlink(&self.root)?;
        open_beneath(&self.root, &format!("{}/{path}", project.0), path)
    }

    /// 企画のフォルダ。置き場所と企画のフォルダが symlink なら断る。
    fn project_dir(&self, project: &ProjectId) -> Result<PathBuf, ApiError> {
        check_project_dir(project)?;
        no_symlink(&self.root)?;
        let dir = self.root.join(&project.0);
        no_symlink(&dir)?;
        Ok(dir)
    }

    /// 上書きする前の中身を `<root>/.history/<企画>/<パス>@<秒>-<版>` に残す。
    fn keep_history(
        &self,
        project: &ProjectId,
        path: &str,
        bytes: &[u8],
        now: Timestamp,
    ) -> Result<(), ApiError> {
        let history = self.root.join(".history").join(&project.0).join(format!(
            "{path}@{}-{}",
            now.unix_secs(),
            doc_version(bytes)
        ));
        if let Some(parent) = history.parent() {
            fs::create_dir_all(parent).map_err(internal)?;
        }
        fs::write(&history, bytes).map_err(internal)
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

/// `base` の下の `relative`（`/` 区切りで、確かめ済みのパス）を読むために開く。`base` から要素ごとに
/// `O_NOFOLLOW` で開いていき、途中のフォルダも最後のファイルも symlink なら断る。開いたハンドルの上で次を
/// 開くので、確かめたあとに途中を差し替えられても、たどる先は変わらない。`shown` は断るときに見せるパス。
/// 開いたのが普通のファイルでなければ断る。
#[cfg(unix)]
fn open_beneath(
    base: &Path,
    relative: &str,
    shown: &str,
) -> Result<(File, fs::Metadata), ApiError> {
    use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, fcntl_setfl, openat, statat};
    use rustix::io::Errno;

    let parts: Vec<&str> = relative.split('/').collect();
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // FIFO などを開いて止まらないように、最後のファイルは待たずに開き、普通のファイルと確かめてから戻す。
    let file_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    // 開けなかった理由を、symlink・フォルダでない途中・ないものに分ける。
    let refused = |parent: &rustix::fd::OwnedFd, name: &str, last: bool, error: Errno| {
        if error == Errno::NOENT {
            return not_found(format!("書類 {shown}"));
        }
        match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
                forbidden(format!("{shown} は symlink を通るので使えない"))
            }
            Ok(_) if !last && error == Errno::NOTDIR => {
                invalid(format!("{shown} の途中がフォルダではない"))
            }
            _ => internal(io::Error::from(error)),
        }
    };
    let mut dir = match openat(CWD, base, dir_flags, Mode::empty()) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Err(not_found(format!("書類 {shown}"))),
        Err(Errno::LOOP | Errno::NOTDIR) => {
            return Err(forbidden(format!(
                "書類の置き場所 {} が symlink なので使えない",
                base.display()
            )));
        }
        Err(error) => return Err(internal(io::Error::from(error))),
    };
    let (name, folders) = parts.split_last().expect("split は1つ以上を返す");
    for part in folders {
        dir = openat(&dir, *part, dir_flags, Mode::empty())
            .map_err(|error| refused(&dir, part, false, error))?;
    }
    let fd = openat(&dir, *name, file_flags, Mode::empty())
        .map_err(|error| refused(&dir, name, true, error))?;
    let file = File::from(fd);
    let meta = file.metadata().map_err(internal)?;
    if meta.is_dir() {
        return Err(invalid(format!("{shown} はフォルダ")));
    }
    if !meta.is_file() {
        return Err(invalid(format!("{shown} はファイルではない")));
    }
    fcntl_setfl(&file, OFlags::empty()).map_err(|error| internal(io::Error::from(error)))?;
    Ok((file, meta))
}

/// Unix のほかでは symlink を作る人を考えないので、確かめた場所をそのまま開く。
#[cfg(not(unix))]
fn open_beneath(
    base: &Path,
    relative: &str,
    shown: &str,
) -> Result<(File, fs::Metadata), ApiError> {
    let file = match File::open(base.join(relative)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(not_found(format!("書類 {shown}")));
        }
        Err(error) => return Err(internal(error)),
    };
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file() {
        return Err(invalid(format!("{shown} はファイルではない")));
    }
    Ok((file, meta))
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

/// 企画のフォルダの中のファイル（相対パスと、その情報）。隠しファイル、symlink、除く名前の
/// フォルダは出さない。`limit` を超えたら止め、`true` を返す。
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
        if name.starts_with('.')
            || exclude_names
                .iter()
                .any(|excluded| excluded == &name.to_ascii_lowercase())
        {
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
                    .file(project, path, false)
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
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(internal)?;
            (doc_version(&bytes), String::from_utf8(bytes).ok())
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
            // 先に、作らずに場所を確かめる（断るパスのフォルダを作らない）。
            let file = self.vault.file(project, path, false)?;
            match fs::read(&file) {
                Ok(bytes) if bytes == request.text.as_bytes() => {}
                Ok(_) => {
                    return Err(api_error(
                        ApiErrorKind::Conflict,
                        format!("{path} はもうある。開いて保存する"),
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let file = self.vault.file(project, path, true)?;
                    let tmp = tmp_path(&file);
                    fs::write(&tmp, request.text.as_bytes()).map_err(internal)?;
                    // `hard_link` は置き先があれば失敗するので、SMB で同時に作られたファイルを上書きしない。
                    let placed = fs::hard_link(&tmp, &file);
                    let _ = fs::remove_file(&tmp);
                    match placed {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            return Err(api_error(
                                ApiErrorKind::Conflict,
                                format!("{path} は作る途中に他で作られた。開いて確かめる"),
                            ));
                        }
                        Err(error) => return Err(internal(error)),
                    }
                }
                Err(error) => return Err(internal(error)),
            }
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
        let file = self.vault.file(project, path, false)?;
        {
            let _writing = lock(&self.vault.writing);
            let current = match fs::read(&file) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(not_found(format!(
                        "書類 {path}（開いたあとに消されたか、移された）"
                    )));
                }
                Err(error) => return Err(internal(error)),
            };
            if current != request.text.as_bytes() {
                let version = doc_version(&current);
                if version != request.version {
                    return Err(api_error(
                        ApiErrorKind::Conflict,
                        format!(
                            "{path} は開いたあとに他で書き換わった（今の版 {version}）。上書きしていない"
                        ),
                    ));
                }
                self.vault
                    .keep_history(project, path, &current, self.clock.now())?;
                let tmp = tmp_path(&file);
                fs::write(&tmp, request.text.as_bytes()).map_err(internal)?;
                fs::rename(&tmp, &file).map_err(internal)?;
            }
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
        self.vault.file(project, path, false)?;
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

/// 書き込む前の一時のファイル。`.` で始めて、一覧と SMB に出さない。
fn tmp_path(file: &Path) -> PathBuf {
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("doc");
    file.with_file_name(format!(".{name}.vault-tmp"))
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
            assert!(files.file(&project, bad, true).is_err(), "{bad}");
        }
        for project in ["../x", "", ".x", "a/b"] {
            assert!(
                files
                    .file(&ProjectId(project.into()), "a.md", true)
                    .is_err(),
                "{project}"
            );
        }
        assert!(!dir.path().join("x.md").exists());
        let ok = files.file(&project, "notes/a.md", true).unwrap();
        assert!(ok.starts_with(dir.path().join("docs").join("PD-DEV-0001")));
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
        assert!(files.file(&project, "link/secret.md", false).is_err());
        assert!(files.file(&project, "link/new.md", true).is_err());
        assert!(files.file(&project, "file.md", false).is_err());
        assert!(!outside.join("new.md").exists());
        let mut found = Vec::new();
        walk(&root, "", 100, &files.exclude_names, &mut found);
        assert!(found.is_empty(), "symlink は一覧に出さない: {found:?}");

        // 企画のフォルダそのものが symlink でも断る。
        let other = ProjectId("PD-DEV-0002".into());
        std::os::unix::fs::symlink(&outside, dir.path().join("docs").join("PD-DEV-0002")).unwrap();
        assert!(files.file(&other, "secret.md", false).is_err());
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
        files.file(&project, "notes/plan.md", false).unwrap();
        fs::rename(root.join("notes"), root.join("notes-old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("notes")).unwrap();
        let error = open_beneath(&root, "notes/plan.md", "notes/plan.md").unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        assert_eq!(
            read("notes/plan.md").unwrap_err().kind,
            ApiErrorKind::Forbidden
        );

        // 最後のファイルを差し替えても同じ。
        files.file(&project, "top.md", false).unwrap();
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
