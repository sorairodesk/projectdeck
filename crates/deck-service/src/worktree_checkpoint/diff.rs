//! チェックポイントからの差分（`GET /v2/sessions/{session}/checkpoints/{checkpoint}/diff`）。
//!
//! 読むだけで、worktree・`HEAD`・ブランチ・利用者の索引には触らず、元のリポジトリの `.git` にも何も
//! 積まない。今の worktree の状態を作るのも tree を比べるのも、使い捨てのリポジトリ（[`Scratch`]）を
//! 借りて動かす（[`borrowed`]）。
//!
//! 今の決まりで git が無視するファイルは出さない。無視される前に残したチェックポイントには `.env` などが
//! 入っていることがあるので、比べる両側の tree から外してから `git diff` に掛ける（名前の変更の片側に
//! なって、中身が前後の行に出ないように）。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use deck_api::{DiffFile, DiffFileStatus};

use super::{
    CheckpointError, ErrorKind, Found, INDEX_CONFIG, UserExcludes, borrowed, checkpoint_git,
    found_all, session_part, state_commit, temp_index,
};
use crate::worktree_diff::{Budget, Git, Limits, diff_files, is_sha};
use crate::worktree_overlap::Scratch;

/// 読んだ差分。
#[derive(Debug)]
pub(crate) struct Compared {
    pub from: Found,
    /// 今の worktree と比べたときは `None`。
    pub to: Option<Found>,
    pub files: Vec<DiffFile>,
    pub omitted_files: u32,
    pub truncated: bool,
}

/// `from` のチェックポイントから、`to`（`None` なら今の worktree）までの変更。
pub(crate) fn compare(
    dir: &Path,
    session: &str,
    from: u32,
    to: Option<u32>,
    limits: Limits,
    user: &UserExcludes,
) -> Result<Compared, CheckpointError> {
    let session = session_part(session)?;
    let dir = fs::canonicalize(dir)
        .map_err(|error| CheckpointError::git(format!("{}: {error}", dir.display())))?;
    let git = checkpoint_git(&dir, user)?;
    let all = found_all(&git, session)?;
    let find = |number: u32| {
        all.iter()
            .find(|found| found.number == number)
            .cloned()
            .ok_or_else(|| CheckpointError {
                kind: ErrorKind::NotFound,
                shown: format!("チェックポイント {number} はない"),
                detail: String::new(),
            })
    };
    let from = find(from)?;
    let to = to.map(find).transpose()?;

    let place = git.text(&["rev-parse", "--git-common-dir", "--show-object-format"])?;
    let mut place = place.lines();
    let common = dir.join(place.next().unwrap_or_default());
    let format = place.next().unwrap_or("sha1");
    let common = fs::canonicalize(&common)
        .map_err(|error| CheckpointError::git(format!("{}: {error}", common.display())))?;
    let scratch = Scratch::new().map_err(CheckpointError::git)?;
    let repo = scratch
        .repo(&common, format)
        .map_err(CheckpointError::git)?;

    let target = match &to {
        Some(found) => found.tree.clone(),
        None => state_commit(&dir, &repo.git_dir, repo.objects.clone()).map_err(unreadable_now)?,
    };
    let write = borrowed(&git, &dir, &repo.git_dir, repo.objects);
    let tracked: HashSet<Vec<u8>> = names(&git, &["ls-files", "-z", "--"])?
        .into_iter()
        .collect();
    let old = without_ignored(&write, &from.tree, &tracked)?;
    let new = without_ignored(&write, &target, &tracked)?;

    let mut budget = Budget::new(limits);
    let mut files = diff_files(&write, &[&old, &new], &mut budget)?;
    if to.is_none() {
        let untracked: HashSet<String> = names(
            &git,
            &["ls-files", "--others", "--exclude-standard", "-z", "--"],
        )?
        .iter()
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
        for file in &mut files {
            if file.status == DiffFileStatus::Added && untracked.contains(&file.path) {
                file.status = DiffFileStatus::Untracked;
            }
        }
    }
    Ok(Compared {
        from,
        to,
        files,
        omitted_files: budget.omitted_files,
        truncated: budget.truncated,
    })
}

/// 今の状態を作れなかったときの文。残すときの文のままだと、何を断られたのか分からないので足す。
fn unreadable_now(error: CheckpointError) -> CheckpointError {
    match error.kind {
        ErrorKind::Conflict => CheckpointError {
            shown: format!("今の作業フォルダとは比べられない：{}", error.shown),
            ..error
        },
        _ => error,
    }
}

/// NUL で区切ったパスの一覧を読む。読み切れなければ、無視するファイルを外し切れないので断る。
fn names(git: &Git<'_>, args: &[&str]) -> Result<Vec<Vec<u8>>, CheckpointError> {
    let out = git.run(args)?;
    if out.cut {
        return Err(CheckpointError::conflict(
            "ファイルが多すぎて差分を作れない",
            format!("git {}: 出力が上限を超えた", args[0]),
        ));
    }
    if !out.ok() {
        return Err(CheckpointError::git(format!(
            "git {}: {}",
            args[0],
            out.stderr.trim()
        )));
    }
    Ok(out
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// `tree`（コミットでもよい）から、今の決まりで無視するファイルを外した tree。利用者の索引が追跡して
/// いるもの（`tracked`）は、決まりに当たっても残す（git と同じく、追跡しているファイルは無視しない）。
/// パスの一覧は一時の索引に聞くので、今の worktree でフォルダが symlink に替わっていても読める。
fn without_ignored(
    git: &Git<'_>,
    tree: &str,
    tracked: &HashSet<Vec<u8>>,
) -> Result<String, CheckpointError> {
    let (temp, index) = temp_index()?;
    let indexed = git.with_index(&index);
    let step = |args: &[&str], input: Stdio| -> Result<(), CheckpointError> {
        let mut all: Vec<&str> = INDEX_CONFIG.to_vec();
        all.extend_from_slice(args);
        let out = indexed.run_with(&all, input)?;
        if out.ok() {
            return Ok(());
        }
        Err(CheckpointError::git(format!(
            "git {}: {}",
            args[0],
            out.stderr.trim()
        )))
    };
    step(&["read-tree", tree], Stdio::null())?;
    let ignored: Vec<Vec<u8>> = names(
        &indexed,
        &[
            "ls-files",
            "--cached",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--",
        ],
    )?
    .into_iter()
    .filter(|name| !tracked.contains(name))
    .collect();
    if !ignored.is_empty() {
        let list = temp.path().join("ignored");
        let input = (|| -> std::io::Result<File> {
            let mut out = File::create(&list)?;
            for name in &ignored {
                out.write_all(name)?;
                out.write_all(&[0])?;
            }
            out.flush()?;
            File::open(&list)
        })()
        .map_err(|error| CheckpointError::git(format!("一時のファイルを書けない: {error}")))?;
        step(
            &["update-index", "--force-remove", "-z", "--stdin"],
            Stdio::from(input),
        )?;
    }
    let tree = indexed.text(&["write-tree"])?.trim().to_string();
    if !is_sha(&tree) {
        return Err(CheckpointError::git(format!("git write-tree: {tree:?}")));
    }
    Ok(tree)
}
