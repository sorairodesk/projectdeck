//! Idea の保存。1件を1つの Markdown（`<dir>/<id>.md`）にする。このファイルが正本で、SQLite には置かない。
//!
//! 先頭の frontmatter（YAML）に作成時刻と Issue 化の状態を持ち、その下に本文をそのまま書くので、
//! Obsidian でも読める。文字列の値は JSON の文字列として書く（YAML としても読め、改行や記号で
//! frontmatter が壊れない）。

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use deck_api::{
    Idea, IdeaDraft, IdeaId, IdeaIssue, IdeaState, IdeaTarget, IdempotencyKey, IssueNumber,
    IssueText, ProjectId, RepoRef, Timestamp,
};

use crate::StoreError;

/// 保存した Idea と、API の型に出さない情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaRecord {
    pub idea: Idea,
    pub key: IdempotencyKey,
    /// 最初に Issue の作成を頼んだ時刻。作れたか分からないときに、ここから先を探す。
    pub attempted_at: Option<Timestamp>,
    /// Issue の作成に使った題。作成を始めるときに保存し、作れたか分からない Issue を引き継ぐときも使う。
    /// ないのは、下書きの機能より前に作成を始めた Idea。
    pub issue_title: Option<String>,
}

/// 消した Idea を移すフォルダ（Idea のフォルダの中）。名前が `.md` で終わらないので一覧に出ない。
const DELETED_DIR: &str = ".deleted";

/// Idea のフォルダ。書き手は1つ（呼び出し側が排他する）。
#[derive(Debug, Clone)]
pub struct IdeaStore {
    dir: PathBuf,
}

impl IdeaStore {
    /// フォルダは最初に保存するときに作る。
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// 新しい順。読めないファイルは飛ばし、ファイル名と理由を2つ目の値で返す。
    pub fn list(&self) -> Result<(Vec<IdeaRecord>, Vec<String>), StoreError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Default::default()),
            Err(error) => return Err(io(error)),
        };
        let mut records = Vec::new();
        let mut broken = Vec::new();
        for entry in entries {
            let name = entry.map_err(io)?.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".md"))
                .map(|stem| IdeaId(stem.into()))
                .filter(is_valid_id)
            else {
                continue;
            };
            match self.get(&id) {
                Ok(record) => records.push(record),
                Err(error) => broken.push(format!("{id}.md: {error}")),
            }
        }
        records
            .sort_by(|a, b| (b.idea.created_at, &b.idea.id).cmp(&(a.idea.created_at, &a.idea.id)));
        Ok((records, broken))
    }

    /// ID の形が違うものは、ファイルを探さずに [`StoreError::NotFound`] にする。
    pub fn get(&self, id: &IdeaId) -> Result<IdeaRecord, StoreError> {
        if !is_valid_id(id) {
            return Err(StoreError::NotFound);
        }
        let path = self.path(id);
        // シンボリックリンクは追わない（フォルダの外を読ませない）。
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(StoreError::NotFound),
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(StoreError::NotFound),
            Err(error) => return Err(io(error)),
        }
        let content = fs::read_to_string(&path).map_err(io)?;
        parse(id, &content).ok_or_else(|| StoreError::Io("Idea の形式として読めない".into()))
    }

    /// 本文と作る予定の先を、下書きが作成中の Idea として保存する。2つ目の値は、新しく作ったか。
    /// 同じ鍵の Idea があれば、それを返す（本文か先が違えば [`StoreError::Conflict`]）。
    pub fn create(
        &self,
        text: &str,
        target: Option<IdeaTarget>,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<(IdeaRecord, bool), StoreError> {
        if let Some(found) = self.list()?.0.into_iter().find(|r| &r.key == key) {
            // Issue の作成を始めると `target` は実際の先に変わるので、始める前だけ比べる。
            let same_target = found.idea.state != IdeaState::Saved || found.idea.target == target;
            if found.idea.text != text || !same_target {
                return Err(StoreError::Conflict(
                    "同じ idempotency_key で違う内容を送っている".into(),
                ));
            }
            return Ok((found, false));
        }
        fs::create_dir_all(&self.dir).map_err(io)?;
        let stamp: String = now
            .to_string()
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        let (date, time) = stamp.split_at(8);
        let mut number = 1u32;
        let id = loop {
            let id = IdeaId(format!("{date}-{time}-{number}"));
            if fs::symlink_metadata(self.path(&id)).is_err() {
                break id;
            }
            number += 1;
        };
        let record = IdeaRecord {
            idea: Idea {
                id,
                text: text.into(),
                created_at: now,
                state: IdeaState::Saved,
                target,
                issue: None,
                error: None,
                draft: Some(IdeaDraft::Pending),
            },
            key: key.clone(),
            attempted_at: None,
            issue_title: None,
        };
        self.save(&record)?;
        Ok((record, true))
    }

    /// 一時ファイルに書いてから名前を変えるので、途中で止まっても書きかけは残らない。
    pub fn save(&self, record: &IdeaRecord) -> Result<(), StoreError> {
        if !is_valid_id(&record.idea.id) {
            return Err(StoreError::NotFound);
        }
        let mut file = tempfile::Builder::new()
            .prefix(".idea-")
            .tempfile_in(&self.dir)
            .map_err(io)?;
        file.write_all(render(record).as_bytes()).map_err(io)?;
        file.as_file().sync_all().map_err(io)?;
        file.persist(self.path(&record.idea.id))
            .map_err(|error| io(error.error))?;
        // 名前の変更まで残す。Issue を作る前に書く「作成中」の印は、停電でも失わないようにする。
        fs::File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .map_err(io)
    }

    /// 一覧から消す。ファイルは `.deleted/` に移すだけで、手で戻せる（同じ ID の古いものは置き換える）。
    pub fn delete(&self, id: &IdeaId) -> Result<(), StoreError> {
        // ない ID や形の違う ID は、ここで NotFound にする。
        self.get(id)?;
        let trash = self.dir.join(DELETED_DIR);
        fs::create_dir_all(&trash).map_err(io)?;
        fs::rename(self.path(id), trash.join(format!("{id}.md"))).map_err(io)?;
        fs::File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .map_err(io)
    }

    /// [`IdeaStore::delete`] で消した Idea か。一覧にないだけ（置き場が空に見える、手で動かしたなど）では
    /// 消したことにしない。
    pub fn was_deleted(&self, id: &IdeaId) -> bool {
        is_valid_id(id)
            && matches!(self.get(id), Err(StoreError::NotFound))
            && self
                .dir
                .join(DELETED_DIR)
                .join(format!("{id}.md"))
                .is_file()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &IdeaId) -> PathBuf {
        self.dir.join(format!("{id}.md"))
    }
}

/// ファイル名にしてよい ID。`YYYYMMDD-HHMMSS-<番号>` の数字とハイフンだけ。
fn is_valid_id(id: &IdeaId) -> bool {
    !id.0.is_empty()
        && id.0.len() <= 32
        && id.0.starts_with(|c: char| c.is_ascii_digit())
        && id.0.chars().all(|c| c.is_ascii_digit() || c == '-')
}

fn io(error: std::io::Error) -> StoreError {
    StoreError::Io(error.to_string())
}

fn render(record: &IdeaRecord) -> String {
    let idea = &record.idea;
    let quoted = |value: &str| serde_json::Value::from(value).to_string();
    let state = match idea.state {
        IdeaState::Saved => "saved",
        IdeaState::Creating => "creating",
        IdeaState::ColumnPending => "column_pending",
        IdeaState::Promoted => "promoted",
    };
    let mut out = format!(
        "---\ncreated: {}\nstate: {state}\nidempotency_key: {}\n",
        quoted(&idea.created_at.to_string()),
        quoted(&record.key.0),
    );
    if let Some(at) = record.attempted_at {
        out += &format!("attempted: {}\n", quoted(&at.to_string()));
    }
    if let Some(target) = &idea.target {
        out += &format!(
            "project: {}\nrepo: {}\n",
            quoted(&target.project.0),
            quoted(&format!("{}/{}", target.repo.owner, target.repo.name)),
        );
    }
    if let Some(issue) = &idea.issue {
        out += &format!(
            "issue_number: {}\nissue_url: {}\n",
            issue.number.0,
            quoted(&issue.url)
        );
    }
    if let Some(error) = &idea.error {
        out += &format!("error: {}\n", quoted(error));
    }
    if let Some(title) = &record.issue_title {
        out += &format!("issue_title: {}\n", quoted(title));
    }
    match &idea.draft {
        None => {}
        Some(IdeaDraft::Pending) => out += "draft: pending\n",
        Some(IdeaDraft::Ready(draft)) => {
            out += &format!(
                "draft: ready\ndraft_title: {}\ndraft_body: {}\n",
                quoted(&draft.title),
                quoted(&draft.body),
            );
        }
        Some(IdeaDraft::Failed(reason)) => {
            out += &format!("draft: failed\ndraft_error: {}\n", quoted(reason));
        }
    }
    format!("{out}---\n\n{}\n", idea.text)
}

fn parse(id: &IdeaId, content: &str) -> Option<IdeaRecord> {
    let rest = content.strip_prefix("---\n")?;
    let (front, body) = rest.split_once("\n---\n")?;
    let mut fields = BTreeMap::new();
    for line in front.lines() {
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        // Obsidian で書き直して引用符が外れても読めるようにする。
        let value = serde_json::from_str::<String>(value).unwrap_or_else(|_| value.to_string());
        fields.insert(name.trim(), value);
    }
    let state = match fields.get("state")?.as_str() {
        "saved" => IdeaState::Saved,
        "creating" => IdeaState::Creating,
        "column_pending" => IdeaState::ColumnPending,
        "promoted" => IdeaState::Promoted,
        _ => return None,
    };
    let target = match (fields.get("project"), fields.get("repo")) {
        (Some(project), Some(repo)) => {
            let (owner, name) = repo.split_once('/')?;
            Some(IdeaTarget {
                project: ProjectId(project.clone()),
                repo: RepoRef {
                    owner: owner.into(),
                    name: name.into(),
                },
            })
        }
        _ => None,
    };
    let issue = match (fields.get("issue_number"), fields.get("issue_url")) {
        (Some(number), Some(url)) => Some(IdeaIssue {
            number: IssueNumber(number.parse().ok()?),
            url: url.clone(),
        }),
        _ => None,
    };
    let attempted_at = match fields.get("attempted") {
        Some(at) => Some(Timestamp::parse_rfc3339(at).ok()?),
        None => None,
    };
    let draft = match fields.get("draft").map(String::as_str) {
        None => None,
        Some("pending") => Some(IdeaDraft::Pending),
        Some("ready") => Some(IdeaDraft::Ready(IssueText {
            title: fields.get("draft_title")?.clone(),
            body: fields.get("draft_body")?.clone(),
        })),
        Some("failed") => Some(IdeaDraft::Failed(fields.get("draft_error")?.clone())),
        Some(_) => return None,
    };
    // 書くときに入れた区切りの空行と末尾の改行を除く。
    let body = body.strip_prefix('\n').unwrap_or(body);
    let text = body.strip_suffix('\n').unwrap_or(body);
    Some(IdeaRecord {
        idea: Idea {
            id: id.clone(),
            text: text.into(),
            created_at: Timestamp::parse_rfc3339(fields.get("created")?).ok()?,
            state,
            target,
            issue,
            error: fields.get("error").cloned(),
            draft,
        },
        key: IdempotencyKey(fields.get("idempotency_key")?.clone()),
        attempted_at,
        issue_title: fields.get("issue_title").cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(unix_secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(unix_secs).unwrap()
    }

    fn key(text: &str) -> IdempotencyKey {
        IdempotencyKey(text.into())
    }

    fn store() -> (tempfile::TempDir, IdeaStore) {
        let temp = tempfile::tempdir().unwrap();
        let store = IdeaStore::new(temp.path().join("ideas"));
        (temp, store)
    }

    #[test]
    fn saved_as_markdown_and_read_back() {
        let (_temp, store) = store();
        assert_eq!(store.list().unwrap(), Default::default());
        // frontmatter の区切りや引用符を本文に入れても、そのまま戻る。
        let text = "一言\n---\nstate: promoted\n\"引用\"";
        let (record, new) = store
            .create(text, None, &key("k\n1"), at(1_790_000_000))
            .unwrap();
        assert!(new);
        assert_eq!(record.idea.draft, Some(IdeaDraft::Pending));
        assert_eq!(record.idea.state, IdeaState::Saved);
        let content = fs::read_to_string(store.path(&record.idea.id)).unwrap();
        assert!(content.starts_with("---\ncreated: \"2026-"), "{content}");
        assert!(content.ends_with(&format!("---\n\n{text}\n")), "{content}");
        assert_eq!(store.get(&record.idea.id).unwrap(), record);
        assert_eq!(store.list().unwrap().0, vec![record]);
    }

    #[test]
    fn a_deleted_idea_leaves_the_list_but_its_file_is_kept() {
        let (_temp, store) = store();
        let (old, _) = store.create("残す", None, &key("a"), at(0)).unwrap();
        let (gone, _) = store.create("消す", None, &key("b"), at(1)).unwrap();
        store.delete(&gone.idea.id).unwrap();
        assert_eq!(store.list().unwrap(), (vec![old], Vec::new()));
        assert!(matches!(
            store.get(&gone.idea.id),
            Err(StoreError::NotFound)
        ));
        let moved = store
            .dir()
            .join(DELETED_DIR)
            .join(format!("{}.md", gone.idea.id));
        assert!(fs::read_to_string(moved).unwrap().ends_with("消す\n"));
        // もう一度消す・ない ID・形の違う ID は NotFound。
        for id in [
            gone.idea.id,
            IdeaId("19990101-000000-1".into()),
            IdeaId("../x".into()),
        ] {
            assert!(matches!(store.delete(&id), Err(StoreError::NotFound)));
        }
    }

    #[test]
    fn promotion_fields_round_trip() {
        let (_temp, store) = store();
        let (mut record, _) = store.create("a", None, &key("k"), at(0)).unwrap();
        record.idea.state = IdeaState::ColumnPending;
        record.attempted_at = Some(at(5));
        record.idea.target = Some(IdeaTarget {
            project: ProjectId("deck".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
        });
        record.idea.issue = Some(IdeaIssue {
            number: IssueNumber(7),
            url: "https://github.com/o/r/issues/7".into(),
        });
        record.idea.error = Some("列がない: \"Idea\"\n2行目".into());
        record.issue_title = Some("題: \"引用\"".into());
        for draft in [
            None,
            Some(IdeaDraft::Pending),
            Some(IdeaDraft::Ready(IssueText {
                title: "下書きの題".into(),
                body: "## 目的\n---\ndraft: failed\n".into(),
            })),
            Some(IdeaDraft::Failed("時間切れ".into())),
        ] {
            record.idea.draft = draft;
            store.save(&record).unwrap();
            assert_eq!(store.get(&record.idea.id).unwrap(), record);
        }
    }

    #[test]
    fn same_key_returns_the_first_idea() {
        let (_temp, store) = store();
        let (first, _) = store.create("a", None, &key("k"), at(0)).unwrap();
        assert_eq!(
            store.create("a", None, &key("k"), at(9)).unwrap(),
            (first.clone(), false)
        );
        let target = IdeaTarget {
            project: ProjectId("deck".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
        };
        for (text, target) in [("b", None), ("a", Some(target))] {
            assert!(matches!(
                store.create(text, target, &key("k"), at(9)),
                Err(StoreError::Conflict(_))
            ));
        }
        let (second, _) = store.create("b", None, &key("k2"), at(0)).unwrap();
        assert_ne!(second.idea.id, first.idea.id);
        assert_eq!(store.list().unwrap().0.len(), 2);
    }

    #[test]
    fn newest_first_and_broken_files_are_reported() {
        let (_temp, store) = store();
        let (old, _) = store.create("old", None, &key("1"), at(100)).unwrap();
        let (new, _) = store.create("new", None, &key("2"), at(200)).unwrap();
        fs::write(store.dir().join("20260101-000000-1.md"), "frontmatter なし").unwrap();
        fs::write(store.dir().join("メモ.md"), "手で置いたファイル").unwrap();
        let (records, broken) = store.list().unwrap();
        assert_eq!(records, vec![new, old]);
        assert_eq!(broken.len(), 1, "{broken:?}");
    }

    #[test]
    fn ids_outside_the_folder_and_symlinks_are_not_read() {
        let (temp, store) = store();
        let (record, _) = store.create("a", None, &key("k"), at(0)).unwrap();
        let outside = temp.path().join("outside.md");
        fs::copy(store.path(&record.idea.id), &outside).unwrap();
        for id in ["../outside", "", "a", "1/../2"] {
            assert_eq!(
                store.get(&IdeaId(id.into())),
                Err(StoreError::NotFound),
                "{id}"
            );
        }
        std::os::unix::fs::symlink(&outside, store.dir().join("2-2-2.md")).unwrap();
        assert_eq!(
            store.get(&IdeaId("2-2-2".into())),
            Err(StoreError::NotFound)
        );
    }
}
