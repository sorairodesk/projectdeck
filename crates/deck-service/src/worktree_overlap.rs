//! 並列の作業の worktree が、merge でぶつかるかを git で確かめる（#248）。どの worktree を比べるかは
//! `service/overlap_watch.rs` が決める。
//!
//! - 今の状態：worktree の今の状態（まだコミットしていない変更と、git が無視しない追跡していない
//!   ファイルを含む）を、利用者の索引・`HEAD`・ブランチに触らずにコミットにする
//!   （[`crate::worktree_checkpoint::state_commit`]。ref には置かない）。
//! - 変えたファイル：起点（`origin/develop` など。変更の画面と同じ選び方 [`pick_base`]）との分かれ目から、
//!   今の状態までに変えたファイルの名前。
//! - ぶつかる場所：2つの今の状態を `git merge-tree --write-tree` で merge してみて、ぶつかるファイル。
//!   同じファイルを変えていても、git がそのまま合わせられるものは数えない。
//! - 書くオブジェクト（今の状態のコミットと、merge の結果）は、1回の見張りの間だけの使い捨ての場所
//!   （[`Scratch`]）に置き、元のリポジトリの `.git` には積まない。元のオブジェクトは読むだけ
//!   （`GIT_ALTERNATE_OBJECT_DIRECTORIES`）。
//! - 見張りは、利用者が何もしなくてもエージェントの worktree を定期に読む。そこで、ファイルを足して今の
//!   状態を作る `git`、変えたファイルを比べる `git`、merge を試す `git` は、元のリポジトリの `.git` では
//!   なく、使い捨ての bare リポジトリ（[`Scratch`]。空の設定で、フックも `info/attributes` もない）で
//!   動かし、属性は空の tree から読ませる。エージェントが元のリポジトリの設定や属性に書いたフィルターや
//!   merge の道具（`merge.<名前>.driver`）を起こさないため。元のリポジトリからは、無視するファイルの決まり
//!   （`info/exclude` と `core.excludesFile`）と改行・ファイルの扱いの設定だけを、値として写す。git 2.40
//!   より前では確かめない（[`supported`]）。
//! - 元のリポジトリで動かす `git`（利用者の索引と追跡していないファイルを読む、起点を選ぶ）は、変更を
//!   読むとき（[`crate::worktree_diff`]）と同じ守りの設定で動かす。

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::worktree_checkpoint::{open_plain, state_commit};
use crate::worktree_diff::{
    ObjectDirs, Prepared, REQUEST_TIMEOUT, git_version, is_sha, pick_base, prepare, scratch_git,
};

/// この PC の git で確かめられるか（`merge-tree --write-tree` と `--attr-source` が使えるか）。
pub(crate) fn supported() -> bool {
    git_version().is_some_and(|version| version >= (2, 40))
}

/// 1回の見張りの間だけ使う場所。リポジトリ（共有の `.git`）ごとに、使い捨ての bare リポジトリを作る。
/// 落とすと全部消える。
pub(crate) struct Scratch {
    dir: tempfile::TempDir,
    repos: RefCell<Vec<(PathBuf, ScratchRepo)>>,
}

/// 使い捨ての bare リポジトリ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScratchRepo {
    pub(crate) git_dir: PathBuf,
    pub(crate) objects: ObjectDirs,
    format: String,
}

impl Scratch {
    pub(crate) fn new() -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix("deck-overlap-")
            .tempdir()
            .map_err(|error| format!("一時のフォルダを作れない: {error}"))?;
        Ok(Self {
            dir,
            repos: RefCell::new(Vec::new()),
        })
    }

    /// `common`（元のリポジトリの共有の `.git`）の使い捨てのリポジトリ。なければ作る。
    pub(crate) fn repo(&self, common: &Path, format: &str) -> Result<ScratchRepo, String> {
        if let Some((_, repo)) = self.repos.borrow().iter().find(|(c, _)| c == common) {
            if repo.format != format {
                return Err("同じリポジトリの形が読むたびに違う".into());
            }
            return Ok(repo.clone());
        }
        let n = self.repos.borrow().len();
        let git_dir = self.dir.path().join(format!("{n}.git"));
        let read = common.join("objects");
        let write = git_dir.join("objects");
        if !ObjectDirs::usable(&read) || !ObjectDirs::usable(&write) {
            return Err(format!(
                "git に渡せない文字を含むパス（{} か {}）",
                read.display(),
                write.display()
            ));
        }
        let config = match format {
            "sha1" => "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
            "sha256" => {
                "[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tobjectformat = sha256\n"
            }
            other => return Err(format!("扱えないオブジェクトの形: {other}")),
        };
        let made = (|| -> std::io::Result<()> {
            fs::create_dir_all(git_dir.join("refs").join("heads"))?;
            fs::create_dir_all(&write)?;
            fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n")?;
            fs::write(git_dir.join("config"), config)?;
            // 今の状態を作るときに無視するファイルの決まり。中身は決まりとして読ませるだけ。
            if let Some(exclude) = read_exclude(common)? {
                fs::create_dir_all(git_dir.join("info"))?;
                fs::write(git_dir.join("info").join("exclude"), exclude)?;
            }
            Ok(())
        })();
        made.map_err(|error| format!("使い捨てのリポジトリを作れない: {error}"))?;
        let repo = ScratchRepo {
            git_dir,
            objects: ObjectDirs { write, read },
            format: format.to_owned(),
        };
        self.repos
            .borrow_mut()
            .push((common.to_path_buf(), repo.clone()));
        Ok(repo)
    }

    fn find(&self, common: &Path) -> Option<ScratchRepo> {
        self.repos
            .borrow()
            .iter()
            .find(|(c, _)| c == common)
            .map(|(_, repo)| repo.clone())
    }
}

/// 元のリポジトリの `info/exclude` の中身。ないなら `None`。symlink・普通のファイルでない・大きすぎる
/// ときは断る（写せない決まりのまま今の状態を作ると、無視されるはずのファイルまで読んでしまうため）。
fn read_exclude(common: &Path) -> std::io::Result<Option<Vec<u8>>> {
    const MAX_EXCLUDE_BYTES: u64 = 1024 * 1024;
    let Some(file) = open_plain(&common.join("info").join("exclude"))? else {
        return Ok(None);
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_EXCLUDE_BYTES {
        return Err(std::io::Error::other("info/exclude を写せない"));
    }
    let mut out = Vec::new();
    file.take(MAX_EXCLUDE_BYTES).read_to_end(&mut out)?;
    Ok(Some(out))
}

/// 1つの worktree の今の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Look {
    /// リポジトリの共有の `.git`（実体のパス）。同じものどうしの worktree だけを比べられる。
    pub common_dir: PathBuf,
    /// 今の状態のコミット（ref に置かない。[`Scratch`] にだけある）。
    pub commit: String,
    /// 起点との分かれ目から今の状態までに変えたファイル（新しい側の名前と、消したファイルの名前）。
    pub changed: BTreeSet<String>,
}

/// `dir`（worktree の一番上）の今の状態。`bases` は起点の候補（変更の画面と同じ）。起点が見つからなければ
/// 断る（何を変えた作業か分からないため）。
pub(crate) fn look(dir: &Path, bases: &[String], scratch: &Scratch) -> Result<Look, String> {
    let Prepared { git, .. } =
        prepare(dir, Instant::now() + REQUEST_TIMEOUT).map_err(|error| error.detail)?;
    let found = git
        .text(&["rev-parse", "--git-common-dir", "--show-object-format"])
        .map_err(|error| error.detail)?;
    let mut found = found.lines();
    let common = dir.join(found.next().unwrap_or_default());
    let format = found.next().unwrap_or("sha1");
    let common_dir =
        fs::canonicalize(&common).map_err(|error| format!("{}: {error}", common.display()))?;
    let repo = scratch.repo(&common_dir, format)?;
    let commit = state_commit(dir, &repo.git_dir, repo.objects.clone())
        .map_err(|error| format!("{}: {}", error.shown, error.detail))?;
    let Some(picked) = pick_base(&git, bases).map_err(|error| error.detail)? else {
        return Err("起点（origin/develop など）が見つからない".into());
    };
    // 2つのコミットを比べるだけだが、これも使い捨てのリポジトリで動かす。
    let out = scratch_git(
        &repo.git_dir,
        repo.objects,
        &repo.format,
        Instant::now() + REQUEST_TIMEOUT,
    )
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

/// 同じリポジトリ（`common`）の2つの今の状態 `ours` と `theirs` を merge したときにぶつかるファイル。
/// ぶつからなければ空。どちらも [`look`] で同じ `scratch` に作ったもの。
pub(crate) fn conflicts(
    scratch: &Scratch,
    common: &Path,
    ours: &str,
    theirs: &str,
) -> Result<BTreeSet<String>, String> {
    if !is_sha(ours) || !is_sha(theirs) {
        return Err("コミットの形でない".into());
    }
    let Some(repo) = scratch.find(common) else {
        return Err("このリポジトリの今の状態を読んでいない".into());
    };
    let git = scratch_git(
        &repo.git_dir,
        repo.objects,
        &repo.format,
        Instant::now() + REQUEST_TIMEOUT,
    );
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

    /// `.git` のオブジェクトの数（ばらのものと pack の中のもの）。
    fn object_count(repo: &Path) -> u64 {
        git(repo, &["count-objects", "-v"])
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(": ")?;
                matches!(key, "count" | "in-pack").then(|| value.trim().parse::<u64>().ok())?
            })
            .sum()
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
        let scratch = Scratch::new().unwrap();
        let objects = object_count(&r.one);
        edit_line(&r.one, 3, "one");
        git(&r.one, &["commit", "-q", "-am", "one"]);
        let objects = object_count(&r.one).max(objects);
        // two はコミットしていない。
        edit_line(&r.two, 3, "two");
        fs::write(r.two.join("new.rs"), "new\n").unwrap();
        let before = status(&r.two);

        let one = look(&r.one, &r.bases, &scratch).unwrap();
        let two = look(&r.two, &r.bases, &scratch).unwrap();
        assert_eq!(one.common_dir, two.common_dir);
        assert_eq!(one.changed, BTreeSet::from(["shared.rs".to_string()]));
        assert_eq!(
            two.changed,
            BTreeSet::from(["new.rs".to_string(), "shared.rs".to_string()])
        );
        let found = conflicts(&scratch, &one.common_dir, &one.commit, &two.commit).unwrap();
        assert_eq!(found, BTreeSet::from(["shared.rs".to_string()]));
        // 利用者の索引・作業フォルダ・ブランチはそのまま。
        assert_eq!(status(&r.two), before);
        assert_eq!(
            git(&r.two, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
            "two"
        );
        assert!(git(&r.two, &["diff", "--cached", "--name-only"]).is_empty());
        // 元のリポジトリにはオブジェクトを積まない。
        assert_eq!(object_count(&r.one), objects);
    }

    /// リポジトリの設定と属性に merge の道具が書いてあっても、起こさない。
    #[test]
    fn a_merge_driver_in_the_repository_is_not_run() {
        if !supported() {
            return;
        }
        let r = repos();
        let scratch = Scratch::new().unwrap();
        let marker = r._dir.path().join("ran");
        let common = PathBuf::from(git(&r.one, &["rev-parse", "--absolute-git-dir"]).trim());
        fs::create_dir_all(common.join("info")).unwrap();
        fs::write(common.join("info").join("attributes"), "* merge=evil\n").unwrap();
        fs::write(r.one.join(".gitattributes"), "* merge=evil\n").unwrap();
        git(
            &r.one,
            &[
                "config",
                "merge.evil.driver",
                &format!("touch {} %A", marker.display()),
            ],
        );
        edit_line(&r.one, 3, "one");
        edit_line(&r.two, 3, "two");
        let one = look(&r.one, &r.bases, &scratch).unwrap();
        let two = look(&r.two, &r.bases, &scratch).unwrap();
        let found = conflicts(&scratch, &one.common_dir, &one.commit, &two.commit).unwrap();
        assert!(found.contains("shared.rs"), "{found:?}");
        assert!(!marker.exists());
    }

    #[test]
    fn the_state_follows_the_repository_ignore_rules_and_keeps_inner_repositories() {
        if !supported() {
            return;
        }
        let r = repos();
        let scratch = Scratch::new().unwrap();
        let common = PathBuf::from(git(&r.one, &["rev-parse", "--absolute-git-dir"]).trim());
        fs::create_dir_all(common.join("info")).unwrap();
        fs::write(common.join("info").join("exclude"), "secret.txt\n").unwrap();
        let ignore = r._dir.path().join("ignore");
        fs::write(&ignore, "local.log\n").unwrap();
        git(
            &r.one,
            &["config", "core.excludesFile", ignore.to_str().unwrap()],
        );
        fs::write(r.one.join("secret.txt"), "x\n").unwrap();
        fs::write(r.one.join("local.log"), "x\n").unwrap();
        fs::write(r.one.join("kept.txt"), "x\n").unwrap();
        let inner = r.one.join("inner");
        fs::create_dir(&inner).unwrap();
        git(&inner, &["init", "-q", "-b", "main"]);
        fs::write(inner.join("a"), "a\n").unwrap();
        git(&inner, &["add", "a"]);
        git(&inner, &["commit", "-q", "-m", "a"]);

        let seen = look(&r.one, &r.bases, &scratch).unwrap();
        let changed: Vec<&str> = seen.changed.iter().map(String::as_str).collect();
        assert_eq!(changed, vec!["inner", "kept.txt"]);
    }

    #[test]
    fn an_inner_repository_is_read_without_running_git_inside_it() {
        if !supported() {
            return;
        }
        let r = repos();
        let scratch = Scratch::new().unwrap();
        let inner = r.one.join("inner");
        fs::create_dir(&inner).unwrap();
        git(&inner, &["init", "-q", "-b", "main"]);
        fs::write(inner.join("a"), "a\n").unwrap();
        git(&inner, &["add", "a"]);
        git(&inner, &["commit", "-q", "-m", "a"]);
        git(&r.one, &["add", "inner"]);
        git(&r.one, &["commit", "-q", "-m", "inner"]);
        let moved = git(&inner, &["rev-parse", "HEAD"]).trim().to_string();
        // 中のリポジトリの設定のフィルターは、そこで git が動けば走る。
        let marker = r._dir.path().join("ran");
        git(
            &inner,
            &[
                "config",
                "filter.evil.clean",
                &format!("touch {}; cat", marker.display()),
            ],
        );
        fs::create_dir_all(inner.join(".git").join("info")).unwrap();
        fs::write(
            inner.join(".git").join("info").join("attributes"),
            "* filter=evil\n",
        )
        .unwrap();
        fs::write(inner.join("a"), "c\n").unwrap();
        // 利用者の索引と中のリポジトリの索引の stat を古くして、git が中を確かめたくなるようにする。
        for repo in [&r.one, &inner] {
            fs::remove_file(repo.join(".git").join("index")).unwrap();
            git(repo, &["read-tree", "HEAD"]);
        }

        let seen = look(&r.one, &r.bases, &scratch).unwrap();
        assert!(!marker.exists());
        assert!(seen.changed.contains("inner"), "{:?}", seen.changed);
        let tree = Command::new("git")
            .arg("-C")
            .arg(&r.one)
            .env(
                "GIT_OBJECT_DIRECTORY",
                scratch.find(&seen.common_dir).unwrap().objects.write,
            )
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                seen.common_dir.join("objects"),
            )
            .args(["ls-tree", &seen.commit, "inner"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&tree.stdout).contains(&moved));
    }

    #[test]
    fn edits_git_can_merge_or_to_other_files_do_not_conflict() {
        if !supported() {
            return;
        }
        let r = repos();
        let scratch = Scratch::new().unwrap();
        edit_line(&r.one, 2, "one");
        edit_line(&r.two, 18, "two");
        let one = look(&r.one, &r.bases, &scratch).unwrap();
        let two = look(&r.two, &r.bases, &scratch).unwrap();
        assert!(
            conflicts(&scratch, &one.common_dir, &one.commit, &two.commit)
                .unwrap()
                .is_empty()
        );

        fs::write(r.two.join("other.rs"), "two\n").unwrap();
        let two = look(&r.two, &r.bases, &scratch).unwrap();
        assert!(two.changed.contains("other.rs"));
        assert!(
            conflicts(&scratch, &one.common_dir, &one.commit, &two.commit)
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
        let scratch = Scratch::new().unwrap();
        assert!(look(&r.one, &["origin/nothing".into()], &scratch).is_err());
        assert!(conflicts(&scratch, &r.one, "nope", "nope").is_err());
        let sha = "0".repeat(40);
        // 読んでいないリポジトリでは試さない。
        assert!(conflicts(&scratch, &r.one, &sha, &sha).is_err());
    }
}
