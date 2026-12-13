//! 並列の作業の worktree が、merge でぶつかるかを git で確かめる（#248）。どの worktree を比べるかは
//! `service/overlap_watch.rs` が決める。
//!
//! - 今の状態：worktree の今の状態（まだコミットしていない変更と、git が無視しない追跡していない
//!   ファイルを含む）を、利用者の索引・`HEAD`・ブランチに触らずにコミットにする
//!   （[`crate::worktree_checkpoint::state_commit`]。ref には置かない）。
//! - 変えたファイル：起点（`origin/develop` など。変更の画面と同じ選び方 [`pick_base`]）との分かれ目から、
//!   今の状態までに変えたファイルの名前。
//! - ぶつかる場所：2つの今の状態を `git merge-tree --write-tree` で merge してみて、ぶつかるファイル。
//!   worktree にも ref にも触らない（merge の結果のオブジェクトだけを積む）。同じファイルを変えていても、
//!   git がそのまま合わせられるものは数えない。
//! - git は変更を読むとき（[`crate::worktree_diff`]）と同じ守りの設定で動かす。属性を空の tree から
//!   読ませる（`--attr-source`。リポジトリの `.gitattributes` が merge の道具を起こさないように）ため、
//!   git 2.40 より前では確かめない（[`supported`]）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::worktree_checkpoint::state_commit;
use crate::worktree_diff::{Prepared, REQUEST_TIMEOUT, git_version, is_sha, pick_base, prepare};

/// 1つの worktree の今の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Look {
    /// リポジトリの共有の `.git`（実体のパス）。同じものどうしの worktree だけを比べられる。
    pub common_dir: PathBuf,
    /// 今の状態のコミット（ref に置かない）。
    pub commit: String,
    /// 起点との分かれ目から今の状態までに変えたファイル（新しい側の名前と、消したファイルの名前）。
    pub changed: BTreeSet<String>,
}

/// この PC の git で確かめられるか（`merge-tree --write-tree` と `--attr-source` が使えるか）。
pub(crate) fn supported() -> bool {
    git_version().is_some_and(|version| version >= (2, 40))
}

/// `dir`（worktree の一番上）の今の状態。`bases` は起点の候補（変更の画面と同じ）。起点が見つからなければ
/// 断る（何を変えた作業か分からないため）。
pub(crate) fn look(dir: &Path, bases: &[String]) -> Result<Look, String> {
    let commit = state_commit(dir).map_err(|error| format!("{}: {}", error.shown, error.detail))?;
    let Prepared { git, .. } =
        prepare(dir, Instant::now() + REQUEST_TIMEOUT).map_err(|error| error.detail)?;
    let common = git
        .text(&["rev-parse", "--git-common-dir"])
        .map_err(|error| error.detail)?;
    let common = dir.join(common.trim_end_matches(['\n', '\r']));
    let common_dir =
        std::fs::canonicalize(&common).map_err(|error| format!("{}: {error}", common.display()))?;
    let Some(picked) = pick_base(&git, bases).map_err(|error| error.detail)? else {
        return Err("起点（origin/develop など）が見つからない".into());
    };
    let out = git
        .run(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            &picked.merge_base,
            &commit,
            "--",
        ])
        .map_err(|error| error.detail)?;
    if !out.ok() || out.cut {
        return Err(format!("git diff: {}", out.stderr.trim()));
    }
    let changed = out
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    Ok(Look {
        common_dir,
        commit,
        changed,
    })
}

/// `ours` と `theirs`（同じリポジトリのコミット）を merge したときにぶつかるファイル。ぶつからなければ空。
/// `dir` はそのリポジトリの worktree のどれか。
pub(crate) fn conflicts(dir: &Path, ours: &str, theirs: &str) -> Result<BTreeSet<String>, String> {
    if !is_sha(ours) || !is_sha(theirs) {
        return Err("コミットの形でない".into());
    }
    let Prepared { git, .. } =
        prepare(dir, Instant::now() + REQUEST_TIMEOUT).map_err(|error| error.detail)?;
    let out = git
        .run(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            ours,
            theirs,
        ])
        .map_err(|error| error.detail)?;
    if out.cut {
        return Err("git merge-tree の出力が多すぎる".into());
    }
    match out.code() {
        Some(0) => Ok(BTreeSet::new()),
        // 1 はぶつかった。出力は、merge した tree、ぶつかったファイルの名前（-z で区切る）、空の区切りの順。
        Some(1) => Ok(out
            .stdout
            .split(|byte| *byte == 0)
            .skip(1)
            .take_while(|name| !name.is_empty())
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect()),
        _ => Err(format!("git merge-tree: {}", out.stderr.trim())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::{Command, Stdio};

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// 起点（`origin/develop`）と、そこから分けた2つの worktree（`one`・`two`）。
    struct Repos {
        _dir: tempfile::TempDir,
        one: PathBuf,
        two: PathBuf,
        bases: Vec<String>,
    }

    fn repos() -> Repos {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "develop"]);
        let lines: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        fs::write(origin.join("shared.rs"), &lines).unwrap();
        fs::write(origin.join("other.rs"), "other\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "base"]);
        let one = dir.path().join("one");
        let clone = Command::new("git")
            .arg("clone")
            .arg("-q")
            .arg(&origin)
            .arg(&one)
            .status()
            .unwrap();
        assert!(clone.success());
        let two = dir.path().join("two");
        git(
            &one,
            &["worktree", "add", "-q", "-b", "two", two.to_str().unwrap()],
        );
        git(&one, &["checkout", "-q", "-b", "one"]);
        Repos {
            _dir: dir,
            one,
            two,
            bases: vec!["origin/develop".into()],
        }
    }

    fn edit_line(dir: &Path, line: usize, text: &str) {
        let path = dir.join("shared.rs");
        let mut lines: Vec<String> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        lines[line - 1] = text.to_string();
        fs::write(&path, lines.join("\n") + "\n").unwrap();
    }

    fn status(dir: &Path) -> String {
        git(dir, &["status", "--porcelain"])
    }

    #[test]
    fn edits_to_the_same_lines_conflict_even_before_they_are_committed() {
        if !supported() {
            return;
        }
        let r = repos();
        edit_line(&r.one, 3, "one");
        git(&r.one, &["commit", "-q", "-am", "one"]);
        // two はコミットしていない。
        edit_line(&r.two, 3, "two");
        fs::write(r.two.join("new.rs"), "new\n").unwrap();
        let before = status(&r.two);

        let one = look(&r.one, &r.bases).unwrap();
        let two = look(&r.two, &r.bases).unwrap();
        assert_eq!(one.common_dir, two.common_dir);
        assert_eq!(one.changed, BTreeSet::from(["shared.rs".to_string()]));
        assert_eq!(
            two.changed,
            BTreeSet::from(["new.rs".to_string(), "shared.rs".to_string()])
        );
        let found = conflicts(&r.one, &one.commit, &two.commit).unwrap();
        assert_eq!(found, BTreeSet::from(["shared.rs".to_string()]));
        // 利用者の索引・作業フォルダ・ブランチはそのまま。
        assert_eq!(status(&r.two), before);
        assert_eq!(
            git(&r.two, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
            "two"
        );
        assert!(git(&r.two, &["diff", "--cached", "--name-only"]).is_empty());
    }

    #[test]
    fn edits_git_can_merge_or_to_other_files_do_not_conflict() {
        if !supported() {
            return;
        }
        let r = repos();
        edit_line(&r.one, 2, "one");
        edit_line(&r.two, 18, "two");
        let one = look(&r.one, &r.bases).unwrap();
        let two = look(&r.two, &r.bases).unwrap();
        assert!(
            conflicts(&r.one, &one.commit, &two.commit)
                .unwrap()
                .is_empty()
        );

        fs::write(r.two.join("other.rs"), "two\n").unwrap();
        let two = look(&r.two, &r.bases).unwrap();
        assert!(two.changed.contains("other.rs"));
        assert!(
            conflicts(&r.two, &one.commit, &two.commit)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_worktree_without_a_base_is_not_looked_at() {
        if !supported() {
            return;
        }
        let r = repos();
        assert!(look(&r.one, &["origin/nothing".into()]).is_err());
        assert!(conflicts(&r.one, "nope", "nope").is_err());
    }
}
