//! ブランチの上で動いた GitHub Actions の実行を読む（`gh`、読むだけ）。「CI が赤くなったら Track を作る」
//! 予定（deck-service の `schedules/events.rs`、#843）が使う。
//!
//! commit に付いた検査ではなく、実行の並びを読む。続けて merge されている間は、結果がいつも先頭より古い
//! commit に付くのと、同じ commit から作った別の PR の検査が混ざるため。GitHub Actions のほかの CI は見ない。

use deck_api::RepoRef;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::command::{SystemRunner, stderr_excerpt};
use crate::{CommandRunner, GhAccounts, SourceError};

/// 使う欄だけにする。元の応答は1件が大きく、100件で1 MB を超える。
const RUNS: &str = "[.workflow_runs[]|{id,workflow_id,name,run_number,run_attempt,event,status,conclusion,head_sha}]";
const JOBS: &str = "{total_count,jobs:[.jobs[]|{name,conclusion}]}";

/// ワークフローの実行1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRun {
    pub id: u64,
    pub workflow: u64,
    pub workflow_name: String,
    /// ワークフローごとの通し番号。
    pub number: u64,
    /// 何回目の実行か（回し直すと進む）。
    pub attempt: u32,
    pub sha: String,
    pub end: RunEnd,
}

/// 実行の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    Green,
    /// どの job が落ちたかで、赤と数えるかを決める。
    Failed,
    /// 全体の時間切れか、始められなかった。
    Broken,
    /// まだ途中か、止められた・飛ばされたなどで、何も確かめていない。
    Unknown,
}

/// 実行の job のうち、落ちたもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunJobs {
    pub failed: Vec<String>,
    /// 止められた job か、読み切れなかった job がある。ほかに落ちたものがないとは言えない。
    pub unclear: bool,
}

/// ブランチの CI を読む相手。
pub trait BranchCi: Send + Sync {
    /// `branch` の上で動いた、新しい100件までの実行。そのブランチから出た PR の実行は入れない。
    fn runs(&self, repo: &RepoRef, branch: &str) -> Result<Vec<BranchRun>, SourceError>;
    /// `run` の `attempt` 回目の job。
    fn jobs(&self, repo: &RepoRef, run: u64, attempt: u32) -> Result<RunJobs, SourceError>;
}

/// `gh` を使う [`BranchCi`]。
pub struct GitHubBranchCi {
    runner: Box<dyn CommandRunner>,
    accounts: GhAccounts,
}

impl GitHubBranchCi {
    pub fn new(accounts: GhAccounts) -> Self {
        Self::with_runner(Box::new(SystemRunner::reads()), accounts)
    }

    pub fn with_runner(runner: Box<dyn CommandRunner>, accounts: GhAccounts) -> Self {
        Self { runner, accounts }
    }

    fn read<T: DeserializeOwned>(
        &self,
        repo: &RepoRef,
        path: &str,
        pick: &str,
    ) -> Result<T, SourceError> {
        let path = format!("repos/{}/{}/actions/{path}", repo.owner, repo.name);
        let output = self
            .accounts
            .runner(&*self.runner, &repo.owner)
            .run("gh", &["api", &path, "--jq", pick])?;
        if output.code != Some(0) {
            let message = format!("gh api {path}: {}", stderr_excerpt(&output));
            return Err(match output.stderr.contains("HTTP 401") {
                true => SourceError::Unauthorized(message),
                false => SourceError::Failed(message),
            });
        }
        serde_json::from_str(&output.stdout).map_err(|error| {
            SourceError::Failed(format!("gh api {path} の応答の形が想定と違う: {error}"))
        })
    }
}

#[derive(Deserialize)]
struct ApiRun {
    id: u64,
    workflow_id: u64,
    name: Option<String>,
    run_number: u64,
    run_attempt: Option<u32>,
    event: String,
    status: Option<String>,
    conclusion: Option<String>,
    head_sha: String,
}

impl From<ApiRun> for BranchRun {
    fn from(run: ApiRun) -> Self {
        let conclusion = run
            .conclusion
            .as_deref()
            .filter(|_| run.status.as_deref() == Some("completed"));
        Self {
            end: match conclusion {
                Some("success") => RunEnd::Green,
                Some("failure") => RunEnd::Failed,
                Some("timed_out" | "startup_failure") => RunEnd::Broken,
                _ => RunEnd::Unknown,
            },
            id: run.id,
            workflow: run.workflow_id,
            workflow_name: run.name.unwrap_or_default(),
            number: run.run_number,
            attempt: run.run_attempt.unwrap_or(1),
            sha: run.head_sha,
        }
    }
}

#[derive(Deserialize)]
struct ApiJobs {
    total_count: usize,
    jobs: Vec<ApiJob>,
}

#[derive(Deserialize)]
struct ApiJob {
    name: String,
    conclusion: Option<String>,
}

impl BranchCi for GitHubBranchCi {
    fn runs(&self, repo: &RepoRef, branch: &str) -> Result<Vec<BranchRun>, SourceError> {
        // `/` は、そのまま渡しても値の中の文字として読まれる。ほかの文字は、予定を作るときに断っている。
        let path = format!("runs?branch={branch}&per_page=100");
        let runs: Vec<ApiRun> = self.read(repo, &path, RUNS)?;
        Ok(runs
            .into_iter()
            .filter(|run| {
                matches!(
                    run.event.as_str(),
                    "push" | "workflow_dispatch" | "schedule"
                )
            })
            .map(BranchRun::from)
            .collect())
    }

    fn jobs(&self, repo: &RepoRef, run: u64, attempt: u32) -> Result<RunJobs, SourceError> {
        let path = format!("runs/{run}/attempts/{attempt}/jobs?per_page=100");
        let read: ApiJobs = self.read(repo, &path, JOBS)?;
        let mut found = RunJobs {
            unclear: read.total_count > read.jobs.len(),
            ..Default::default()
        };
        for job in read.jobs {
            match job.conclusion.as_deref() {
                Some("failure" | "timed_out" | "startup_failure") => found.failed.push(job.name),
                Some("cancelled") => found.unclear = true,
                _ => {}
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::CommandOutput;
    use crate::testing::FakeRunner;

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn runs_line() -> String {
        format!("gh api repos/o/r/actions/runs?branch=develop&per_page=100 --jq {RUNS}")
    }

    fn github(fake: &Arc<FakeRunner>) -> GitHubBranchCi {
        let accounts = GhAccounts::new([("o".to_string(), PathBuf::from("/gh/o"))]);
        GitHubBranchCi::with_runner(Box::new(fake.clone()), accounts)
    }

    fn run(number: u64, event: &str, status: &str, conclusion: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": 100 + number, "workflow_id": 7, "name": "CI", "run_number": number,
            "run_attempt": 1, "event": event, "status": status, "conclusion": conclusion,
            "head_sha": "abc",
        })
    }

    #[test]
    fn reads_only_what_ran_on_the_branch_with_the_account_of_the_owner() {
        let reply = serde_json::json!([
            run(6, "push", "in_progress", None),
            run(5, "pull_request", "completed", Some("failure")),
            run(4, "push", "completed", Some("failure")),
            run(3, "workflow_dispatch", "completed", Some("cancelled")),
            run(2, "schedule", "completed", Some("timed_out")),
            run(1, "push", "completed", Some("success")),
        ]);
        let fake = Arc::new(FakeRunner::default().ok(&runs_line(), &reply.to_string()));
        let runs = github(&fake).runs(&repo(), "develop").unwrap();
        let ends: Vec<_> = runs.iter().map(|run| (run.number, run.end)).collect();
        assert_eq!(
            ends,
            [
                (6, RunEnd::Unknown),
                (4, RunEnd::Failed),
                (3, RunEnd::Unknown),
                (2, RunEnd::Broken),
                (1, RunEnd::Green),
            ]
        );
        assert_eq!((runs[1].id, runs[1].workflow), (104, 7));
        assert_eq!(*fake.dirs.lock().unwrap(), [Some("/gh/o".to_string())]);
    }

    #[test]
    fn tells_the_jobs_that_failed_and_whether_that_is_all() {
        let line =
            format!("gh api repos/o/r/actions/runs/104/attempts/2/jobs?per_page=100 --jq {JOBS}");
        let (test, cancelled) = (("test", Some("failure")), ("wasm", Some("cancelled")));
        let (clippy, late) = (("clippy", Some("success")), ("late", None));
        for (total, jobs, unclear) in [
            (3, vec![test, clippy, late], false),
            (3, vec![test, clippy, cancelled], true),
            // 100件に入りきらなかった。
            (4, vec![test, clippy, late], true),
        ] {
            let jobs: Vec<_> = (jobs.iter())
                .map(|(name, end)| serde_json::json!({"name": name, "conclusion": end}))
                .collect();
            let reply = serde_json::json!({"total_count": total, "jobs": jobs});
            let fake = Arc::new(FakeRunner::default().ok(&line, &reply.to_string()));
            let jobs = github(&fake).jobs(&repo(), 104, 2).unwrap();
            assert_eq!(
                (jobs.failed, jobs.unclear),
                (vec!["test".to_owned()], unclear)
            );
        }
    }

    #[test]
    fn a_failed_read_is_an_error() {
        let output = |stderr: &str| {
            Ok(CommandOutput {
                code: Some(1),
                stdout: String::new(),
                stderr: stderr.into(),
            })
        };
        let read = |response| {
            let fake = Arc::new(FakeRunner::default().respond(&runs_line(), response));
            github(&fake).runs(&repo(), "develop").unwrap_err()
        };
        assert!(matches!(
            read(output("gh: Bad credentials (HTTP 401)")),
            SourceError::Unauthorized(_)
        ));
        assert!(matches!(
            read(output("gh: Not Found (HTTP 404)")),
            SourceError::Failed(_)
        ));
    }
}
