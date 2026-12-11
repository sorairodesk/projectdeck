//! Vault の検索・リンク・タグの、索引の取り込みと引き方。索引そのもの（SQLite）は deck-store の
//! `VaultIndex`（`<data_dir>/vault-index.sqlite3`）で、本文の正本はファイル。決まりは `deck_api` の
//! `vault.rs` の冒頭。
//!
//! SMB などで外から変わったファイルは、問い合わせのたびに（企画ごとに [`SYNC_INTERVAL`] に1回まで）
//! 企画のフォルダを歩き、大きさと更新時刻（ナノ秒）が索引と違うファイルだけを読み直す。消えたファイルは
//! 索引から消す。
//!
//! 歩くのは [`VAULT_LIST_MAX`] 件までで、それを超えた企画では、歩けなかったファイルは前の行（本文・
//! リンク・タグ）のまま残り、読み直さない（変わっても索引に入らない。新しく足したファイルも入らない
//! ことがある）。消えたファイルの行だけは、1つずつ確かめて消す。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use deck_store::{VaultIndex, VaultIndexFile, VaultIndexLink, VaultIndexRow};

use super::parse::{self, LinkKind};
use super::*;

/// 同じ企画のフォルダを歩き直すまでの間。SMB での変更は、長くてもこの時間のあとの問い合わせで反映される。
pub(crate) const SYNC_INTERVAL: Duration = Duration::from_secs(2);
/// 一度に索引へ入れるファイルの数（本文を持ちすぎない）。
const APPLY_BATCH: usize = 100;

/// 索引と、企画ごとに最後に歩いた時刻。
pub(crate) struct VaultSearch {
    index: VaultIndex,
    synced: Mutex<HashMap<String, Instant>>,
    /// 歩く上限を超えていると、ログに出した企画（上限を下回るまで出し直さない）。
    capped: Mutex<HashSet<String>>,
    /// 索引に入れないフォルダの名前（小文字。設定の `exclude_names`）。
    exclude_names: Vec<String>,
}

fn mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

fn timestamp(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(secs).unwrap_or_else(|| Timestamp::from_unix_secs(0).unwrap())
}

fn hit(row: VaultIndexRow, snippet: Option<String>) -> VaultHit {
    VaultHit {
        path: row.path,
        kind: row.kind,
        modified_at: timestamp(row.modified_at),
        snippet,
    }
}

impl VaultSearch {
    pub(crate) fn new(file: PathBuf, exclude_names: Vec<String>) -> Self {
        Self {
            index: VaultIndex::new(file),
            synced: Mutex::default(),
            capped: Mutex::default(),
            exclude_names,
        }
    }

    /// 次の問い合わせで、企画のフォルダを歩き直させる（Deck の中で書き込んだあと）。
    pub(crate) fn touch(&self, project: &ProjectId) {
        lock(&self.synced).remove(&project.0);
    }

    /// 企画を取り込み直してから（間が空いていれば）`f` を呼ぶ。取り込みと問い合わせは1つずつ行う。
    fn with<T>(
        &self,
        project: &ProjectId,
        dir: &Path,
        f: impl FnOnce(&VaultIndex) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut synced = lock(&self.synced);
        let due = synced
            .get(&project.0)
            .is_none_or(|at| at.elapsed() >= SYNC_INTERVAL);
        if due {
            let capped = sync(
                &self.index,
                project,
                dir,
                &self.exclude_names,
                VAULT_LIST_MAX,
            )?;
            synced.insert(project.0.clone(), Instant::now());
            let mut logged = lock(&self.capped);
            if !capped {
                logged.remove(&project.0);
            } else if logged.insert(project.0.clone()) {
                eprintln!(
                    "deck-service: 企画 {} の Vault が {VAULT_LIST_MAX} 件を超えるので、歩けなかった\
                     ファイルは前の索引のまま（変わっても読み直さない）",
                    project.0
                );
            }
        }
        f(&self.index)
    }

    /// 検索。語をすべて含む（パスか本文）ファイルを、新しい順に `limit + 1` まで。
    pub(super) fn search(
        &self,
        project: &ProjectId,
        dir: &Path,
        terms: &[String],
        limit: u32,
    ) -> Result<Vec<(VaultHit, Option<String>)>, ApiError> {
        self.with(project, dir, |index| {
            let rows = index.search(&project.0, terms, limit.saturating_add(1))?;
            Ok(rows
                .into_iter()
                .map(|mut row| {
                    let body = row.body.take();
                    (hit(row, None), body)
                })
                .collect())
        })
    }

    /// 書類のリンク先・バックリンク・タグ。索引にない（ファイルがない）なら `None`。
    pub(super) fn links(
        &self,
        project: &ProjectId,
        dir: &Path,
        path: &str,
    ) -> Result<Option<VaultDocLinks>, ApiError> {
        self.with(project, dir, |index| {
            let Some((links, tags)) = index.links_of(&project.0, path)? else {
                return Ok(None);
            };
            let paths = index.paths(&project.0)?;
            let resolver = Resolver::new(&paths);
            let links = links
                .into_iter()
                .map(|link| VaultLink {
                    target: resolver.resolve(LinkKind::from_code(link.kind), path, &link.key),
                    raw: link.raw,
                    line: link.line,
                })
                .collect();
            // Markdown のリンクはパスで、`[[名前]]` は当たりうる名前で拾い、先を決め直して確かめる。
            let backlinks = index
                .backlink_candidates(
                    &project.0,
                    path,
                    LinkKind::Path.code(),
                    &wiki_names(path),
                    LinkKind::Wiki.code(),
                )?
                .into_iter()
                .filter(|row| {
                    let kind = LinkKind::from_code(row.link.kind);
                    resolver
                        .resolve(kind, &row.source, &row.link.key)
                        .as_deref()
                        == Some(path)
                })
                .map(|row| VaultBacklink {
                    path: row.source,
                    line: row.link.line,
                    context: row.link.context,
                })
                .collect();
            Ok(Some(VaultDocLinks {
                path: path.to_string(),
                links,
                backlinks,
                tags,
            }))
        })
    }

    /// 企画のタグと、付けた書類の数。
    pub(super) fn tags(
        &self,
        project: &ProjectId,
        dir: &Path,
    ) -> Result<Vec<VaultTagCount>, ApiError> {
        self.with(project, dir, |index| {
            Ok(index
                .tags(&project.0)?
                .into_iter()
                .map(|(name, count)| VaultTagCount { name, count })
                .collect())
        })
    }

    /// タグを付けた書類（パスの順）。
    pub(super) fn tag_docs(
        &self,
        project: &ProjectId,
        dir: &Path,
        tag: &str,
    ) -> Result<Vec<VaultHit>, ApiError> {
        self.with(project, dir, |index| {
            Ok(index
                .tag_docs(&project.0, tag)?
                .into_iter()
                .map(|row| hit(row, None))
                .collect())
        })
    }
}

/// 企画のフォルダを歩き、索引を合わせる。歩くのは `limit` 件までで、それを超えたら、歩けなかった
/// ところにある索引の行は、ファイルがまだあるかを1つずつ確かめ、消えたものだけを消す（上限を超えた分を
/// 消してしまわない）。
///
/// 上限を超えたときに歩けなかったファイルは、前の行（本文・リンク・タグ）のまま残し、読み直さない
/// （大きさや更新時刻を見ていないので、変わったかも分からない）。上限を超えて歩けなかったところが
/// あれば `true` を返す。
fn sync(
    index: &VaultIndex,
    project: &ProjectId,
    dir: &Path,
    exclude_names: &[String],
    limit: usize,
) -> Result<bool, ApiError> {
    let mut files = Vec::new();
    let truncated = walk(dir, "", limit, exclude_names, &mut files);
    let known = index.known(&project.0)?;
    let seen: BTreeSet<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    let removed: Vec<String> = known
        .keys()
        .filter(|path| !seen.contains(path.as_str()))
        .filter(|path| !truncated || !still_there(dir, path, exclude_names))
        .cloned()
        .collect();
    let changed: Vec<&(String, fs::Metadata)> = files
        .iter()
        .filter(|(path, meta)| {
            let now = (
                i64::try_from(meta.len()).unwrap_or(i64::MAX),
                mtime_ns(meta),
            );
            known.get(path) != Some(&now)
        })
        .collect();
    if !removed.is_empty() && changed.is_empty() {
        index.apply(&project.0, &removed, &[])?;
    }
    for (batch, chunk) in changed.chunks(APPLY_BATCH).enumerate() {
        let entries: Vec<VaultIndexFile> = chunk
            .iter()
            .map(|(path, meta)| read_entry(dir, path, meta))
            .collect();
        let removed: &[String] = if batch == 0 { &removed } else { &[] };
        index.apply(&project.0, removed, &entries)?;
    }
    Ok(truncated)
}

/// 索引にあるファイルが、歩いたときに出すファイルとしてまだあるか（隠しファイル、除く名前のフォルダ、
/// symlink は出さないので、ないことにする）。
fn still_there(dir: &Path, path: &str, exclude_names: &[String]) -> bool {
    let mut at = dir.to_path_buf();
    for part in path.split('/') {
        if part.is_empty()
            || part.starts_with('.')
            || exclude_names
                .iter()
                .any(|excluded| excluded == &part.to_ascii_lowercase())
        {
            return false;
        }
        at.push(part);
        // symlink はたどらない。途中のフォルダが symlink でも、ないことにする。
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    fs::symlink_metadata(&at).is_ok_and(|meta| meta.is_file())
}

/// 企画のフォルダの中のファイルを、symlink をたどらずに開いて読む。歩いたあとに途中を差し替えられても、
/// 外のファイルの中身を索引（検索の抜き出し）に入れない。歩いたあとに上限を超えて伸びていれば読まない。
fn read_beneath(dir: &Path, path: &str) -> Option<Vec<u8>> {
    let (file, _) = open_beneath(dir, path, path).ok()?;
    let mut bytes = Vec::new();
    file.take(VAULT_TEXT_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= VAULT_TEXT_MAX_BYTES).then_some(bytes)
}

/// ファイルを読んで索引に入れるものにする。文章の種類で上限までの大きさなら本文を、Markdown ならリンクと
/// タグも。読めない（書いている途中で消えた、UTF-8 でない、歩いたあとに symlink へ差し替わった）ファイルは、
/// パスだけを入れる。
fn read_entry(dir: &Path, path: &str, meta: &fs::Metadata) -> VaultIndexFile {
    let kind = VaultFileKind::of(path);
    let body = (kind.is_text() && meta.len() <= VAULT_TEXT_MAX_BYTES as u64)
        .then(|| read_beneath(dir, path))
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let parsed = match (&body, kind) {
        (Some(text), VaultFileKind::Markdown) => parse::parse(path, text),
        _ => parse::Parsed::default(),
    };
    VaultIndexFile {
        path: path.to_string(),
        kind,
        size: i64::try_from(meta.len()).unwrap_or(i64::MAX),
        mtime_ns: mtime_ns(meta),
        modified_at: modified_at(meta).unix_secs(),
        body,
        links: parsed
            .links
            .into_iter()
            .map(|link| VaultIndexLink {
                kind: link.kind.code(),
                raw: link.raw,
                key: link.key,
                line: link.line,
                context: link.context,
            })
            .collect(),
        tags: parsed.tags,
    }
}

/// Markdown の拡張子を除いた名前。Markdown でなければ `None`。
fn markdown_stem(path: &str) -> Option<&str> {
    let lower = path.to_ascii_lowercase();
    [".md", ".markdown"]
        .into_iter()
        .find(|ext| lower.ends_with(ext) && lower.len() > ext.len())
        .map(|ext| &path[..path.len() - ext.len()])
}

/// `[[名前]]` で `path` を指しうる名前（後ろからのパスの並びと、その `.md` を除いたもの）。
fn wiki_names(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut names = Vec::new();
    for start in 0..parts.len() {
        let name = parts[start..].join("/");
        if let Some(stem) = markdown_stem(&name) {
            names.push(stem.to_string());
        }
        names.push(name);
    }
    names
}

/// リンクの先を、企画のファイルの集まりから決める。
pub(super) struct Resolver<'a> {
    paths: &'a BTreeSet<String>,
    /// ファイルの名前（と Markdown なら拡張子を除いた名前）から、パス。
    by_name: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Resolver<'a> {
    pub(super) fn new(paths: &'a BTreeSet<String>) -> Self {
        let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
        for path in paths {
            let name = path.rsplit('/').next().unwrap_or(path);
            by_name.entry(name).or_default().push(path);
            if let Some(stem) = markdown_stem(name) {
                by_name.entry(stem).or_default().push(path);
            }
        }
        Self { paths, by_name }
    }

    pub(super) fn resolve(&self, kind: LinkKind, source: &str, key: &str) -> Option<String> {
        match kind {
            LinkKind::Path => self.paths.contains(key).then(|| key.to_string()),
            LinkKind::Wiki => self.wiki(source, key),
        }
    }

    /// `[[名前]]` の先。同じフォルダ、企画のフォルダから見たパス、名前が同じファイル（いちばん短い
    /// パス、同じ長さならパスの順）の順に探す。`.md` は省いてよい。
    fn wiki(&self, source: &str, name: &str) -> Option<String> {
        let name = name.trim_start_matches('/');
        let dir = parse::dir_of(source);
        let mut tries = Vec::new();
        if !dir.is_empty() {
            tries.push(format!("{dir}/{name}"));
            tries.push(format!("{dir}/{name}.md"));
        }
        tries.push(name.to_string());
        tries.push(format!("{name}.md"));
        if let Some(found) = tries.into_iter().find(|p| self.paths.contains(p)) {
            return Some(found);
        }
        let last = name.rsplit('/').next().unwrap_or(name);
        let suffix = format!("/{name}");
        let suffix_md = format!("/{name}.md");
        self.by_name
            .get(last)?
            .iter()
            .filter(|path| {
                !name.contains('/') || path.ends_with(&suffix) || path.ends_with(&suffix_md)
            })
            .min_by_key(|path| (path.len(), **path))
            .map(|path| path.to_string())
    }
}

/// 本文の中で最初に当たった語の前後。
pub(super) fn snippet(body: &str, terms: &[String]) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let at = terms
        .iter()
        .filter_map(|term| lower.find(&term.to_ascii_lowercase()))
        .min()?;
    let start = body[..at]
        .char_indices()
        .rev()
        .nth(29)
        .map_or(0, |(index, _)| index);
    let end = body[at..]
        .char_indices()
        .nth(80)
        .map_or(body.len(), |(index, _)| at + index);
    let text: String = body[start..end]
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    Some(format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        text.trim(),
        if end < body.len() { "…" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn wiki_links_find_the_nearest_file() {
        let paths = set(&[
            "計画.md",
            "notes/計画.md",
            "notes/sub/メモ.md",
            "a/b/メモ.md",
            "図.png",
        ]);
        let r = Resolver::new(&paths);
        let wiki = |source: &str, name: &str| r.resolve(LinkKind::Wiki, source, name);
        assert_eq!(
            wiki("notes/day.md", "計画").as_deref(),
            Some("notes/計画.md")
        );
        assert_eq!(wiki("other/day.md", "計画").as_deref(), Some("計画.md"));
        assert_eq!(wiki("day.md", "メモ").as_deref(), Some("a/b/メモ.md"));
        assert_eq!(
            wiki("day.md", "sub/メモ").as_deref(),
            Some("notes/sub/メモ.md")
        );
        assert_eq!(wiki("day.md", "図.png").as_deref(), Some("図.png"));
        assert_eq!(wiki("day.md", "ない"), None);
        assert!(wiki_names("notes/sub/メモ.md").contains(&"sub/メモ".to_string()));
    }

    /// 索引の答えを、比べられる形で全部書き出す。
    fn dump(index: &VaultSearch, project: &ProjectId, dir: &Path) -> String {
        let terms = ["計画".to_string()];
        let found = index.search(project, dir, &terms, 50).unwrap();
        let links = ["a.md", "sub/b.md"].map(|path| index.links(project, dir, path).unwrap());
        let tags = index.tags(project, dir).unwrap();
        let tagged = index.tag_docs(project, dir, "設計").unwrap();
        format!("{found:?}\n{links:?}\n{tags:?}\n{tagged:?}")
    }

    #[test]
    fn a_rebuilt_index_gives_the_same_answers() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("docs").join("p");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.md"), "# 計画\n[[b]] #設計\n").unwrap();
        fs::write(
            dir.join("sub/b.md"),
            "---\ntags: [設計]\n---\n[戻る](../a.md) 計画の続き\n",
        )
        .unwrap();
        fs::write(dir.join("c.txt"), "計画のメモ").unwrap();
        let project = ProjectId("p".into());
        let file = home.path().join("vault-index.sqlite3");

        let first = dump(&VaultSearch::new(file.clone(), Vec::new()), &project, &dir);
        assert!(
            first.contains("[戻る]") || first.contains("../a.md"),
            "{first}"
        );
        assert!(first.contains("sub/b.md"), "{first}");
        fs::remove_file(&file).unwrap();
        assert_eq!(
            dump(&VaultSearch::new(file, Vec::new()), &project, &dir),
            first
        );
    }

    #[test]
    fn files_past_the_walk_limit_stay_in_the_index() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("docs").join("p");
        fs::create_dir_all(&dir).unwrap();
        for name in ["a.md", "b.md", "c.md"] {
            fs::write(dir.join(name), "計画").unwrap();
        }
        let project = ProjectId("p".into());
        let index = VaultIndex::new(home.path().join("vault-index.sqlite3"));
        let known = |index: &VaultIndex| -> Vec<String> {
            let mut paths: Vec<String> = index.known(&project.0).unwrap().into_keys().collect();
            paths.sort();
            paths
        };
        assert!(!sync(&index, &project, &dir, &[], 3).unwrap());
        assert_eq!(known(&index), ["a.md", "b.md", "c.md"]);

        // 上限を超えて、歩けなかった c.md は消さない。上限を超えたことを返す。
        fs::write(dir.join("0.md"), "計画").unwrap();
        assert!(sync(&index, &project, &dir, &[], 3).unwrap());
        assert_eq!(known(&index), ["0.md", "a.md", "b.md", "c.md"]);

        // 歩けなかった c.md は、書き換えても前の行のまま（読み直さない）。
        let before = index.known(&project.0).unwrap()["c.md"];
        fs::write(dir.join("c.md"), "書き換えた計画").unwrap();
        assert!(sync(&index, &project, &dir, &[], 3).unwrap());
        assert_eq!(index.known(&project.0).unwrap()["c.md"], before);

        // 本当に消えたものは、歩けなくても消す。
        fs::remove_file(dir.join("c.md")).unwrap();
        fs::write(dir.join("00.md"), "計画").unwrap();
        assert!(sync(&index, &project, &dir, &[], 3).unwrap());
        assert_eq!(known(&index), ["0.md", "00.md", "a.md", "b.md"]);
    }

    #[test]
    fn snippets_cut_on_characters() {
        let body = format!("{}検索の語{}", "あ".repeat(40), "い".repeat(100));
        let text = snippet(&body, &["検索".to_string()]).unwrap();
        assert!(text.starts_with('…') && text.ends_with('…'));
        assert!(text.contains("検索の語"));
        assert_eq!(
            snippet("ABC def", &["abc".to_string()]).as_deref(),
            Some("ABC def")
        );
    }
}
