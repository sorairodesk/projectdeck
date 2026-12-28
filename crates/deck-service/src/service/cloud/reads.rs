//! 窓口から読んでよい企画（#646 の決まったこと 2 の、読ませる設定）。
//!
//! 研究室など既定でない Claude のアカウントで動く企画は、窓口（Duet・Muse など）に会話と便りの本文を
//! 出さない（[`super::sessions`]）。利用者が企画ごとに「窓口から読んでよい」にしたときだけ、
//! `read_session`・`read_events`・`read_mailbox`・`list_sessions`・`read_idea_judgments` が中身を返す。既定は読ませない。
//!
//! 変えられるのは利用者だけ：設定の API（`GET /v2/cloud/project-reads`、
//! `PUT /v2/cloud/project-reads/{project}`。画面の API の待ち受けにだけあり、利用者のトークンで入る）と、
//! それを呼ぶ CLI（`deck-cli gateway-reads`）。窓口の MCP の道具と bot の道具には出さない。
//!
//! # 保存
//!
//! `<data_dir>/gateway-reads.json`（本人だけが読める）。読んでよい企画と、だれがいつ変えたかの記録
//! （新しい [`HISTORY_KEPT`] 件）。DB の形は変えない。古い版はこのファイルを読まず、どの企画も今までどおり
//! 伏せる。読めないファイルは `.json.bad` へ寄せ、どの企画も読ませない状態から始める（伏せる側に倒す）。

use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// 残す変更の記録の数。
const HISTORY_KEPT: usize = 200;
/// 設定の API に返す、新しい変更の記録の数。
const HISTORY_SHOWN: usize = 20;

/// 読んでよいにした企画1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ReadMark {
    pub changed_at: Timestamp,
    /// 変えた口（`cli`・`web`・`api`）。どれも利用者のトークンで入る。
    pub changed_by: String,
}

/// 変更の記録1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ReadChange {
    pub at: Timestamp,
    pub project: ProjectId,
    pub readable: bool,
    pub by: String,
}

/// ファイルの中身。知らない欄は読み飛ばす（後の版が足しても読める）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ReadsState {
    /// 読んでよいにした企画（ID の文字列から）。ない企画は読ませない。
    #[serde(default)]
    pub projects: BTreeMap<String, ReadMark>,
    /// 変更の記録（古い順）。
    #[serde(default)]
    pub history: Vec<ReadChange>,
}

/// 窓口から読んでよい企画の設定。
pub(super) struct ProjectReads {
    file: PathBuf,
    state: Mutex<ReadsState>,
}

impl ProjectReads {
    pub(super) fn open(file: PathBuf) -> io::Result<Self> {
        let state = match fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(state) => state,
                Err(error) => {
                    let aside = file.with_extension("json.bad");
                    eprintln!(
                        "deck-service: 窓口から読んでよい企画: {} が読めないので {} へ寄せ、どの企画も読ませない状態から始める: {error}",
                        file.display(),
                        aside.display()
                    );
                    fs::rename(&file, &aside)?;
                    ReadsState::default()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => ReadsState::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            file,
            state: Mutex::new(state),
        })
    }

    /// 読んでよいにした企画。
    pub(super) fn readable(&self) -> BTreeSet<ProjectId> {
        lock(&self.state)
            .projects
            .keys()
            .map(|id| ProjectId(id.clone()))
            .collect()
    }

    fn save(&self, state: &ReadsState) -> Result<(), ApiError> {
        let mut text = serde_json::to_string_pretty(state).map_err(internal)?;
        text.push('\n');
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(internal)?;
        }
        let tmp = self.file.with_extension("json.tmp");
        write_private(&tmp, text.as_bytes()).map_err(internal)?;
        fs::rename(&tmp, &self.file).map_err(internal)
    }

    /// 企画を読んでよい・読ませないにする。同じ値なら書かず、記録も足さない。変えたら `true`。
    fn set(
        &self,
        project: &ProjectId,
        readable: bool,
        by: &str,
        now: Timestamp,
    ) -> Result<bool, ApiError> {
        let mut state = lock(&self.state);
        if state.projects.contains_key(&project.0) == readable {
            return Ok(false);
        }
        let mut next = state.clone();
        if readable {
            next.projects.insert(
                project.0.clone(),
                ReadMark {
                    changed_at: now,
                    changed_by: by.to_owned(),
                },
            );
        } else {
            next.projects.remove(&project.0);
        }
        next.history.push(ReadChange {
            at: now,
            project: project.clone(),
            readable,
            by: by.to_owned(),
        });
        if next.history.len() > HISTORY_KEPT {
            let drop = next.history.len() - HISTORY_KEPT;
            next.history.drain(..drop);
        }
        self.save(&next)?;
        *state = next;
        Ok(true)
    }

    fn snapshot(&self) -> ReadsState {
        lock(&self.state).clone()
    }
}

/// `PUT /v2/cloud/project-reads/{project}` の本文。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetReadsBody {
    readable: bool,
    /// 変えた口。省くと `api`。
    #[serde(default)]
    by: Option<String>,
}

impl Service {
    /// 窓口から読んでよいにした企画。クラウドの MCP を設定していなければ空（窓口もない）。
    pub(super) fn gateway_readable_projects(&self) -> BTreeSet<ProjectId> {
        self.cloud_access()
            .map(|access| access.project_reads.readable())
            .unwrap_or_default()
    }

    /// `GET /v2/cloud/project-reads`：既定でないアカウントの企画と読んでよいにした企画、変更の記録。
    pub(crate) fn cloud_project_reads(&self) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        Ok(self.project_reads_view(access))
    }

    fn project_reads_view(&self, access: &CloudAccess) -> Value {
        let state = access.project_reads.snapshot();
        let chosen = self.chosen_accounts();
        let mut projects: BTreeSet<String> = state.projects.keys().cloned().collect();
        projects.extend(
            chosen
                .iter()
                .filter(|(_, account)| account.is_some())
                .map(|(project, _)| project.0.clone()),
        );
        let rows: Vec<Value> = projects
            .into_iter()
            .map(|project| {
                let mark = state.projects.get(&project);
                let account = chosen.get(&ProjectId(project.clone())).cloned().flatten();
                json!({
                    "project": project,
                    "account": account,
                    "readable": mark.is_some(),
                    "changed_at": mark.map(|m| m.changed_at),
                    "changed_by": mark.map(|m| m.changed_by.as_str()),
                    // 窓口に中身を出さない（既定でないアカウントで、読んでよいにしていない）。
                    "withheld": account.is_some() && mark.is_none(),
                })
            })
            .collect();
        let history: Vec<&ReadChange> = state.history.iter().rev().take(HISTORY_SHOWN).collect();
        json!({
            "projects": rows,
            "history": history,
            "note": "既定でない Claude のアカウントの企画は、読んでよい（readable）にしたときだけ、窓口の read_session・read_events・read_mailbox・list_sessions・read_idea_judgments が中身を返す。変えるのは PUT /v2/cloud/project-reads/{project}（readable）。",
        })
    }

    /// `PUT /v2/cloud/project-reads/{project}`：企画を窓口から読んでよい・読ませないにする。利用者の操作
    /// だけ（設定の API にだけあり、窓口と bot の道具には出さない）。
    pub(crate) fn cloud_set_project_reads(
        &self,
        project: &ProjectId,
        body: &[u8],
    ) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let body: SetReadsBody = serde_json::from_slice(body)
            .map_err(|error| invalid(format!("本文は {{\"readable\": true か false}}: {error}")))?;
        let by = body.by.as_deref().unwrap_or("api");
        if !matches!(by, "cli" | "web" | "api") {
            return Err(invalid("by は cli・web・api のどれか"));
        }
        check_target(&lock(&self.inner), &BindingTarget::Project(project.clone()))?;
        let changed = access
            .project_reads
            .set(project, body.readable, by, self.clock.now())?;
        if changed {
            eprintln!(
                "deck-service: 企画 {} を窓口から{}にした（{by}）",
                project.0,
                if body.readable {
                    "読んでよい"
                } else {
                    "読ませない"
                }
            );
        }
        let mut view = self.project_reads_view(access);
        view["changed"] = json!(changed);
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn changes_are_saved_with_who_and_when_and_a_broken_file_hides_everything() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gateway-reads.json");
        let reads = ProjectReads::open(file.clone()).unwrap();
        let p = ProjectId("p".into());
        assert!(reads.set(&p, true, "cli", at(10)).unwrap());
        // 同じ値は書かず、記録も足さない。
        assert!(!reads.set(&p, true, "cli", at(11)).unwrap());
        assert!(reads.set(&p, false, "web", at(12)).unwrap());
        assert!(reads.set(&p, true, "api", at(13)).unwrap());
        let reopened = ProjectReads::open(file.clone()).unwrap();
        assert_eq!(reopened.readable(), BTreeSet::from([p.clone()]));
        let saved = reopened.snapshot();
        assert_eq!(saved.history.len(), 3);
        assert_eq!(
            (saved.history[1].readable, saved.history[1].by.as_str()),
            (false, "web")
        );
        assert_eq!(saved.projects["p"].changed_at, at(13));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::write(&file, b"{broken").unwrap();
        let broken = ProjectReads::open(file.clone()).unwrap();
        assert!(broken.readable().is_empty());
        assert!(file.with_extension("json.bad").exists());
    }

    #[test]
    fn history_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let reads = ProjectReads::open(dir.path().join("gateway-reads.json")).unwrap();
        let p = ProjectId("p".into());
        for i in 0..(HISTORY_KEPT + 5) {
            reads.set(&p, i % 2 == 0, "api", at(i as i64)).unwrap();
        }
        let saved = reads.snapshot();
        assert_eq!(saved.history.len(), HISTORY_KEPT);
        assert_eq!(saved.history[0].at, at(5));
    }
}
