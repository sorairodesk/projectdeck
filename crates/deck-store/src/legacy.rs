//! 旧形式の `catalog.sqlite3` からの移行。作者の以前の非公開実装からの移行用で、新しく使う人には不要。
//!
//! 元のファイルは読むだけで変えない。catalog は読み取り専用で開いて Online Backup API で一時
//! フォルダに写し、Markdown の本文もファイルを写してから読む。
//! 企画と作業（Issue）は新しい表へ、新しい型に置き場のないものは `legacy_*` の表へ移す。
//!
//! - 旧実装の Codex の紐づけと、claude.ai の `session_...` の紐づけは `SessionId` にしない
//!   （[`LegacyCodexLink`]、[`LegacyClaudeLink`]）。
//! - ChatGPT のリンクは移さない。
//! - Markdown の本文は、catalog と同じフォルダの `<企画 ID>/<パス>` から読んで `legacy_documents` に
//!   入れる。ファイルがなければ移行を止める。
//! - 移さないもの：Issue の本文と `source_status`（GitHub から取り直す）、`runtime_status` と Codex の
//!   状態の観測（古い観測を今の状態として扱わない）、モデルの設定（Codex 向け）、タグの色、
//!   `orphaned_issue_refs`（枝が指す Issue の番号は `legacy_branches` に残る）。

use std::collections::BTreeMap;
use std::path::{Component, Path};

use deck_api::{
    Column, DeckEvent, IssueNumber, Priority, ProjectId, ProjectSummary, RepoRef, Rev, Tag,
    Timestamp, WorkRef, WorkSummary,
};
use rusqlite::{Connection, Transaction, params};
use serde::Deserialize;

use crate::backup::{
    check_integrity, copy_database, copy_to_new_file, ensure_absent, now, open_read_only,
};
use crate::sqlite::apply_events;
use crate::{SqliteStore, StoreError, StoreLocation};

/// 旧データの紐づけ先。`issue` がなければ企画そのもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTarget {
    pub project: ProjectId,
    pub issue: Option<IssueNumber>,
}

/// 旧実装で保存した Codex の会話への紐づけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyCodexLink {
    pub target: LegacyTarget,
    pub chat_id: String,
    pub host: String,
    pub mock: bool,
    pub app_url: Option<String>,
}

/// 旧実装で保存した claude.ai のセッション（`session_...`）への紐づけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyClaudeLink {
    pub target: LegacyTarget,
    pub session_id: String,
}

/// 移行した件数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub projects: u32,
    pub works: u32,
    pub codex_links: u32,
    pub claude_links: u32,
    pub rev: Rev,
}

#[derive(Deserialize)]
struct OldProject {
    #[serde(default)]
    dummy: bool,
    updated_at: i64,
    project_id: String,
    initiative: String,
    #[serde(default = "idea")]
    initiative_status: String,
    links: OldLinks,
    #[serde(default)]
    branches: Vec<OldBranch>,
    #[serde(default)]
    issues: Vec<OldIssue>,
    #[serde(default)]
    documents: Vec<OldDocument>,
    #[serde(default)]
    tags: Vec<OldTag>,
    source: Option<OldSource>,
    project_chat: Option<OldCodexLink>,
    project_claude_session: Option<OldClaudeLink>,
    #[serde(default)]
    orphaned_claude_issue_links: BTreeMap<u32, OldClaudeLink>,
    next_action: Option<String>,
}

fn idea() -> String {
    "Idea".into()
}

#[derive(Deserialize)]
struct OldLinks {
    implementation_project: String,
}

#[derive(Deserialize)]
struct OldBranch {
    id: u32,
    parent: Option<u32>,
    title: String,
    collapsed: bool,
    issue_id: Option<u32>,
    note: Option<String>,
    log: Option<String>,
}

#[derive(Deserialize)]
struct OldIssue {
    id: u32,
    title: String,
    github_status: String,
    url: String,
    pr_url: Option<String>,
    #[serde(default)]
    waiting_for_decision: bool,
    decision_reason: Option<String>,
    codex_chat: Option<OldCodexLink>,
    claude_session: Option<OldClaudeLink>,
    #[serde(default)]
    tags: Vec<OldTag>,
}

#[derive(Deserialize)]
struct OldDocument {
    path: String,
}

#[derive(Deserialize)]
struct OldTag {
    name: String,
}

#[derive(Deserialize)]
struct OldSource {
    kind: String,
    captured_at: i64,
    #[serde(default)]
    evidence_links: Vec<String>,
}

#[derive(Clone, Deserialize)]
struct OldCodexLink {
    chat_id: String,
    host: String,
    #[serde(default)]
    mock: bool,
    app_url: Option<String>,
}

#[derive(Deserialize)]
struct OldClaudeLink {
    session_id: String,
}

/// 旧 catalog から読んだ1企画。Codex の紐づけは、設定の表の上書きを当てたあとの値。
struct Imported {
    project: OldProject,
    /// Issue の番号（0 は企画）ごとの Codex の紐づけ。
    codex: BTreeMap<u32, OldCodexLink>,
    /// `documents` と同じ順の本文。
    markdown: Vec<String>,
}

fn invalid(message: String) -> StoreError {
    StoreError::Conflict(format!("旧データを移行できない: {message}"))
}

/// 旧 catalog を読む。`copy` は元の写し。
fn read_catalog(copy: &Connection) -> Result<Vec<Imported>, StoreError> {
    let version: i64 = copy.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let application_id: i64 = copy.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != 0 || !(1..=2).contains(&version) {
        return Err(invalid(format!(
            "旧実装の catalog の版 1・2 ではない（版 {version}）"
        )));
    }
    check_integrity(copy)?;
    let mut statement = copy.prepare("SELECT id, json FROM projects ORDER BY id")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut imported = Vec::new();
    for (id, json) in rows {
        let project: OldProject = serde_json::from_str(&json)
            .map_err(|error| invalid(format!("{id} の JSON を読めない: {error}")))?;
        if project.project_id != id {
            return Err(invalid(format!("{id} の行と JSON の企画 ID が違う")));
        }
        if project.dummy {
            return Err(invalid(format!("{id} はダミーのデータ")));
        }
        let mut codex = BTreeMap::new();
        if let Some(link) = &project.project_chat {
            codex.insert(0, link.clone());
        }
        for issue in &project.issues {
            if let Some(link) = &issue.codex_chat {
                codex.insert(issue.id, link.clone());
            }
        }
        // 版2の設定の表は JSON より新しい。NULL の行は、利用者が紐づけを外したことを表す。
        if version >= 2 {
            let mut statement = copy.prepare(
                "SELECT issue_id, json FROM codex_chat_preferences WHERE project_id = ?1",
            )?;
            let preferences = statement
                .query_map([&id], |row| {
                    Ok((row.get::<_, u32>(0)?, row.get::<_, Option<String>>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (issue, json) in preferences {
                match json {
                    Some(json) => {
                        let link = serde_json::from_str(&json).map_err(|error| {
                            invalid(format!("{id} の Codex の紐づけを読めない: {error}"))
                        })?;
                        codex.insert(issue, link);
                    }
                    None => {
                        codex.remove(&issue);
                    }
                }
            }
        }
        imported.push(Imported {
            project,
            codex,
            markdown: Vec::new(),
        });
    }
    Ok(imported)
}

/// 旧実装の保存先 `root` にある Markdown を、`work` に写してから読む。旧実装と同じく、保存先の外を
/// 指すパスと symlink は使わない。
fn read_documents(imported: &mut [Imported], root: &Path, work: &Path) -> Result<(), StoreError> {
    // 写しは元の権限を引き継ぐので、読み取り専用の文書に上書きしないように1件ずつ名前を変える。
    let mut copies = 0u32;
    for Imported {
        project, markdown, ..
    } in imported
    {
        for document in &project.documents {
            let relative = Path::new(&project.project_id).join(&document.path);
            let mut path = root.to_path_buf();
            for component in relative.components() {
                if !matches!(component, Component::Normal(_)) {
                    return Err(invalid(format!("文書のパスが不正: {}", relative.display())));
                }
                path.push(component);
                let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                    invalid(format!("文書を読めない: {}（{error}）", path.display()))
                })?;
                if metadata.file_type().is_symlink() {
                    return Err(invalid(format!("文書が symlink: {}", path.display())));
                }
            }
            copies += 1;
            let copy = work.join(format!("document-{copies}.md"));
            std::fs::copy(&path, &copy)?;
            markdown.push(std::fs::read_to_string(&copy)?);
        }
    }
    Ok(())
}

fn column(status: &str) -> Result<Column, StoreError> {
    Ok(match status {
        "Idea" => Column::Idea,
        "Todo" => Column::Todo,
        "In progress" => Column::InProgress,
        "Preview" => Column::Preview,
        "Done" => Column::Done,
        other => return Err(invalid(format!("知らない進捗の列: {other}"))),
    })
}

/// タグ `priority:0/1/2/3/4` の中でいちばん高いもの。ほかの付け方（`priority:P0` など）と、この版では
/// まだ付けない値（[`Priority::WRITABLE`] にない `priority:0`・`priority:4`）はタグのまま残す。
fn priority(tags: &[OldTag]) -> Option<Priority> {
    tags.iter()
        .filter_map(|tag| Priority::from_github_label(&tag.name))
        .filter(|priority| priority.is_writable())
        .min()
}

fn tags(tags: &[OldTag]) -> Vec<Tag> {
    tags.iter().map(|tag| Tag(tag.name.clone())).collect()
}

fn github_path(url: &str) -> Option<Vec<&str>> {
    let path = url.strip_prefix("https://github.com/")?;
    let parts: Vec<_> = path.trim_end_matches('/').split('/').collect();
    parts.iter().all(|part| !part.is_empty()).then_some(parts)
}

fn github_repo(url: &str) -> Option<RepoRef> {
    match github_path(url)?.as_slice() {
        // `users/<名前>` と `orgs/<名前>` は Project などのページで、リポジトリではない。
        [owner, name] if *owner != "users" && *owner != "orgs" => Some(RepoRef {
            owner: (*owner).into(),
            name: name.strip_suffix(".git").unwrap_or(name).into(),
        }),
        _ => None,
    }
}

fn github_issue(url: &str) -> Option<(RepoRef, u32)> {
    match github_path(url)?.as_slice() {
        [owner, name, "issues", number] => Some((
            RepoRef {
                owner: (*owner).into(),
                name: (*name).into(),
            },
            number.parse().ok()?,
        )),
        _ => None,
    }
}

/// GitHub はリポジトリの名前の大文字と小文字を区別しないので、同じものは1回だけ入れる。
fn add_repo(repos: &mut Vec<RepoRef>, repo: RepoRef) {
    let known = repos.iter().any(|r| {
        r.owner.eq_ignore_ascii_case(&repo.owner) && r.name.eq_ignore_ascii_case(&repo.name)
    });
    if !known {
        repos.push(repo);
    }
}

fn events(imported: &[Imported]) -> Result<Vec<DeckEvent>, StoreError> {
    let mut projects = Vec::new();
    let mut works = Vec::new();
    for Imported { project, .. } in imported {
        let id = ProjectId(project.project_id.clone());
        let mut repos: Vec<RepoRef> = Vec::new();
        let evidence = project
            .source
            .iter()
            .flat_map(|source| source.evidence_links.iter())
            .chain([&project.links.implementation_project]);
        for repo in evidence.filter_map(|url| github_repo(url)) {
            add_repo(&mut repos, repo);
        }
        for issue in &project.issues {
            let Some((repo, number)) = github_issue(&issue.url) else {
                return Err(invalid(format!(
                    "{id} の #{} の URL が GitHub の Issue ではない",
                    issue.id
                )));
            };
            if number != issue.id {
                return Err(invalid(format!(
                    "{id} の #{} と URL の番号が違う",
                    issue.id
                )));
            }
            add_repo(&mut repos, repo.clone());
            works.push(DeckEvent::WorkUpdated(WorkSummary {
                outside_author: None,
                triage: None,
                work: WorkRef {
                    project: id.clone(),
                    repo,
                    issue: IssueNumber(issue.id),
                },
                title: issue.title.clone(),
                column: column(&issue.github_status)?,
                priority: priority(&issue.tags),
                tags: tags(&issue.tags),
                // 旧データには PR の状態がないので作らない。URL は legacy_issues に残す。
                pr: None,
                updated_at: None,
            }));
        }
        projects.push(DeckEvent::ProjectUpdated(ProjectSummary {
            id,
            name: project.initiative.clone(),
            column: column(&project.initiative_status)?,
            active: true,
            icon_version: None,
            priority: priority(&project.tags),
            tags: tags(&project.tags),
            kinds: vec![],
            tone: None,
            hue: None,
            repos,
            updated_at: Timestamp::from_unix_secs(project.updated_at),
        }));
    }
    projects.extend(works);
    Ok(projects)
}

fn insert_legacy(tx: &Transaction<'_>, imported: &Imported) -> Result<(), StoreError> {
    let project = &imported.project;
    let id = &project.project_id;
    tx.execute(
        "INSERT INTO legacy_projects(project, implementation_project, next_action, source_kind,
             source_captured_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            id,
            project.links.implementation_project,
            project.next_action,
            project.source.as_ref().map(|s| s.kind.as_str()),
            project.source.as_ref().map(|s| s.captured_at),
        ],
    )?;
    let evidence = project.source.iter().flat_map(|s| s.evidence_links.iter());
    for (pos, url) in evidence.enumerate() {
        tx.execute(
            "INSERT INTO legacy_evidence_links(project, pos, url) VALUES (?1, ?2, ?3)",
            params![id, pos as i64, url],
        )?;
    }
    for issue in &project.issues {
        if issue.pr_url.is_none() && !issue.waiting_for_decision && issue.decision_reason.is_none()
        {
            continue;
        }
        tx.execute(
            "INSERT INTO legacy_issues(project, issue, pr_url, waiting_for_decision,
                 decision_reason)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                id,
                issue.id,
                issue.pr_url,
                issue.waiting_for_decision,
                issue.decision_reason
            ],
        )?;
    }
    for (issue, link) in &imported.codex {
        tx.execute(
            "INSERT INTO legacy_codex_links(project, issue, chat_id, host, mock, app_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, issue, link.chat_id, link.host, link.mock, link.app_url],
        )?;
    }
    // Issue が一覧から消えている間の紐づけ（orphaned）も、番号を保って移す。今の紐づけがあれば
    // そちらを優先する。
    let mut claude: BTreeMap<u32, &str> = project
        .orphaned_claude_issue_links
        .iter()
        .map(|(issue, link)| (*issue, link.session_id.as_str()))
        .collect();
    if let Some(link) = &project.project_claude_session {
        claude.insert(0, &link.session_id);
    }
    for issue in &project.issues {
        if let Some(link) = &issue.claude_session {
            claude.insert(issue.id, &link.session_id);
        }
    }
    for (issue, session_id) in claude {
        tx.execute(
            "INSERT INTO legacy_claude_links(project, issue, session_id) VALUES (?1, ?2, ?3)",
            params![id, issue, session_id],
        )?;
    }
    for branch in &project.branches {
        tx.execute(
            "INSERT INTO legacy_branches(project, branch, parent, title, collapsed, issue, note,
                 log)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                branch.id,
                branch.parent,
                branch.title,
                branch.collapsed,
                branch.issue_id,
                branch.note,
                branch.log
            ],
        )?;
    }
    let documents = project.documents.iter().zip(&imported.markdown);
    for (pos, (document, markdown)) in documents.enumerate() {
        tx.execute(
            "INSERT INTO legacy_documents(project, pos, path, markdown) VALUES (?1, ?2, ?3, ?4)",
            params![id, pos as i64, document.path, markdown],
        )?;
    }
    Ok(())
}

/// 旧 catalog `source` を、新しい保存先 `destination` に移す。`source` は読むだけで変えない。
/// `destination` がもうあれば断る。失敗したら `destination` を作らない。
pub fn import_legacy(source: &Path, destination: &Path) -> Result<ImportReport, StoreError> {
    ensure_absent(destination)?;
    // 一時フォルダは自分だけが読める。抜けるときに中身ごと消える。
    let work = private_temp_dir()?;

    let copy_path = work.path().join("legacy-catalog.sqlite3");
    {
        let original = open_read_only(source)?;
        copy_database(&original, &mut Connection::open(&copy_path)?)?;
    }
    let mut imported = read_catalog(&open_read_only(&copy_path)?)?;
    let root = match source.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    read_documents(&mut imported, root, work.path())?;
    let events = events(&imported)?;

    let mut store = SqliteStore::open(StoreLocation {
        database: work.path().join("deck.sqlite3"),
        backup_dir: work.path().join("backups"),
    })?;
    let at = now()?;
    let tx = store.write_transaction()?;
    let rev = apply_events(&tx, at, &events)?;
    for project in &imported {
        insert_legacy(&tx, project)?;
    }
    let count = |table: &str| -> Result<u32, StoreError> {
        Ok(
            tx.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })?,
        )
    };
    let report = ImportReport {
        projects: count("projects")?,
        works: count("works")?,
        codex_links: count("legacy_codex_links")?,
        claude_links: count("legacy_claude_links")?,
        rev,
    };
    // 同じ企画の中で番号が重なる Issue があると、作業の数が元より減る。黙って落とさない。
    let works = events
        .iter()
        .filter(|event| matches!(event, DeckEvent::WorkUpdated(_)))
        .count();
    if report.works as usize != works || report.projects as usize != imported.len() {
        return Err(invalid("企画か作業の番号が重なっている".into()));
    }
    tx.commit()?;
    copy_to_new_file(&store.connection, destination, |_| Ok(()))?;
    Ok(report)
}

fn private_temp_dir() -> Result<tempfile::TempDir, StoreError> {
    use std::os::unix::fs::PermissionsExt;
    Ok(tempfile::Builder::new()
        .prefix("deck-import-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

fn target(project: String, issue: u32) -> LegacyTarget {
    LegacyTarget {
        project: ProjectId(project),
        issue: (issue != 0).then_some(IssueNumber(issue)),
    }
}

impl SqliteStore {
    /// 移行した旧 Codex の紐づけ。
    pub fn legacy_codex_links(&self) -> Result<Vec<LegacyCodexLink>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT project, issue, chat_id, host, mock, app_url FROM legacy_codex_links
             ORDER BY project, issue",
        )?;
        let links = statement
            .query_map([], |row| {
                Ok(LegacyCodexLink {
                    target: target(row.get(0)?, row.get(1)?),
                    chat_id: row.get(2)?,
                    host: row.get(3)?,
                    mock: row.get(4)?,
                    app_url: row.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(links)
    }

    /// 移行した旧 claude.ai の紐づけ。
    pub fn legacy_claude_links(&self) -> Result<Vec<LegacyClaudeLink>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT project, issue, session_id FROM legacy_claude_links ORDER BY project, issue",
        )?;
        let links = statement
            .query_map([], |row| {
                Ok(LegacyClaudeLink {
                    target: target(row.get(0)?, row.get(1)?),
                    session_id: row.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(links)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities_the_previous_version_cannot_read_stay_tags() {
        let old = |names: &[&str]| -> Vec<OldTag> {
            names
                .iter()
                .map(|name| OldTag {
                    name: (*name).to_owned(),
                })
                .collect()
        };
        assert_eq!(priority(&old(&["priority:0"])), None);
        assert_eq!(priority(&old(&["priority:4"])), None);
        assert_eq!(
            priority(&old(&["priority:0", "priority:2"])),
            Some(Priority::P2)
        );
        assert_eq!(tags(&old(&["priority:0"])), [Tag("priority:0".into())]);
    }
}
