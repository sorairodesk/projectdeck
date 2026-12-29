use deck_api::{RepoRef, Timestamp};
use std::os::unix::fs::{MetadataExt, symlink};
use std::process::{Command, Stdio};

use super::*;

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_TEMPLATE_DIR")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

pub(crate) fn put(dir: &Path, path: &str, text: impl AsRef<[u8]>) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub(crate) fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o777
}

pub(crate) fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

pub(crate) fn hash(text: &str) -> String {
    hex(&Sha256::digest(text))
}

fn file(path: &str, text: &str) -> Found {
    Found {
        path: path.into(),
        kind: Kind::File {
            exec: false,
            bytes: text.len() as u64,
            sha256: hash(text),
        },
    }
}

fn link(target: &str) -> Kind {
    Kind::Link {
        target: target.into(),
        sha256: hash(target),
    }
}

pub(crate) fn id(name: &str) -> SessionId {
    SessionId(name.into())
}

/// 本体の clone と、Issue の作業フォルダ（枝 `issue-1`）。
pub(crate) struct Place {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) clone: PathBuf,
    pub(crate) worktree: PathBuf,
    pub(crate) copies: CodexCopies,
}

impl Place {
    /// `fill` で、最初の commit の中身を足す。
    pub(crate) fn new(fill: impl FnOnce(&Path)) -> Self {
        Self::with_format("sha1", fill)
    }

    fn with_format(format: &str, fill: impl FnOnce(&Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        // URL にするときに読み替えられる字を入れておく。
        let root = dir.path().join("作業 %41+#");
        let worktree = root.join("o/r/issue-1");
        fs::create_dir_all(&clone).unwrap();
        fs::create_dir(dir.path().join("data")).unwrap();
        let format = format!("--object-format={format}");
        git(&clone, &["init", "-q", "-b", "main", &format]);
        put(&clone, "a.txt", "1\n");
        fill(&clone);
        commit(&clone, "first");
        let place = worktree.to_str().unwrap();
        git(&clone, &["worktree", "add", "-q", "-b", "issue-1", place]);
        let copies = CodexCopies {
            free: |_| Ok(u64::MAX),
            ..CodexCopies::new(&root, &dir.path().join("data"))
        };
        Self {
            clone,
            worktree,
            copies,
            dir,
        }
    }

    pub(crate) fn make(&self) -> Result<Base, CopyError> {
        let shown = head(&self.worktree, &self.clone)?;
        self.make_shown(&shown)
    }

    fn make_shown(&self, shown: &str) -> Result<Base, CopyError> {
        let (worktree, clone) = (&self.worktree, &self.clone);
        self.copies.make(&id("s-1"), worktree, clone, shown)
    }

    fn compare(&self, base: &Base) -> Result<Differences, CopyError> {
        compare(&self.worktree, &self.clone, base)
    }

    fn refused(&self) -> Refusal {
        let Err(CopyError::Refused(why)) = self.make() else {
            panic!("断らなかった");
        };
        self.nothing_left();
        why
    }

    /// 写しも控えも、作りかけもない。
    fn nothing_left(&self) {
        assert_eq!(self.copies.leftovers().unwrap(), Leftovers::default());
        assert!(!self.copies.root.exists() || names(&self.copies.root).is_empty());
    }
}

/// 利用者の git の設定がある環境で、ほかの試験を動かし直す。
#[test]
fn the_users_git_settings_do_not_reach_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    let hook = format!("#!/bin/sh\ntouch '{}'\n", ran.display());
    put(dir.path(), "template/hooks/post-checkout", &hook);
    put(dir.path(), "template/hooks/reference-transaction", &hook);
    for name in names(&dir.path().join("template/hooks")) {
        let path = dir.path().join("template/hooks").join(name);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let template = dir.path().join("template").display().to_string();
    let config = format!("[init]\n\ttemplateDir = {template}\n[core]\n\tautocrlf = true\n");
    put(dir.path(), "config", config);
    // `~/.config/git/ignore` にあたるもの。
    put(dir.path(), "xdg/git/ignore", "out\n");
    for test in [
        "the_copy_has_only_the_shown_commit",
        "ignored_things_are_named_but_not_read",
    ] {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("codex_copy::tests::{test}")])
            .env("GIT_CONFIG_GLOBAL", dir.path().join("config"))
            .env("XDG_CONFIG_HOME", dir.path().join("xdg"))
            .env("GIT_TEMPLATE_DIR", &template)
            .env("GIT_DIR", dir.path().join("nowhere"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }
    assert!(!ran.exists());
}

#[test]
fn the_copy_has_only_the_shown_commit() {
    let place = Place::new(|clone| {
        put(clone, ".gitignore", "target/\n");
        put(clone, "sub/.gitignore", b"\xff*.log\n");
        put(clone, "sub/run.sh", "#!/bin/sh\n");
        let run = clone.join("sub/run.sh");
        fs::set_permissions(run, fs::Permissions::from_mode(0o755)).unwrap();
        symlink("/etc/passwd", clone.join("link")).unwrap();
        put(clone, "crlf.bat", "x\r\n");
    });
    let clone = &place.clone;
    // 写しに入ってはいけないもの：前の commit だけの中身、ほかの枝、タグ、stash、本体の設定とフック。
    let old = git(&place.worktree, &["rev-parse", "HEAD"]);
    put(&place.worktree, "a.txt", "2\n");
    commit(&place.worktree, "second");
    put(clone, "a.txt", "other branch\n");
    commit(clone, "other");
    git(clone, &["tag", "-a", "-m", "t", "issue-1"]);
    put(clone, "a.txt", "stashed\n");
    git(clone, &["stash", "-q"]);
    git(clone, &["config", "core.hooksPath", "/somewhere"]);
    git(clone, &["config", "alias.x", "!touch /tmp/x"]);
    put(clone, ".git/hooks/post-checkout", "#!/bin/sh\nexit 1\n");
    put(&place.worktree, "untracked.txt", "u\n");

    let shown = head(&place.worktree, &place.clone).unwrap();
    let base = place.make_shown(&shown).unwrap();
    let tree = place.copies.tree(&id("s-1")).unwrap();
    let git_dir = tree.join(".git");

    let kind = |path: &str| {
        let found = base.files.iter().find(|found| found.path == path);
        found.unwrap().kind.clone()
    };
    let paths: Vec<&str> = base.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            ".gitignore",
            "a.txt",
            "crlf.bat",
            "link",
            "sub/.gitignore",
            "sub/run.sh"
        ]
    );
    assert_eq!(kind("a.txt"), file("a.txt", "2\n").kind);
    assert_eq!(kind("crlf.bat"), file("crlf.bat", "x\r\n").kind);
    assert!(matches!(kind("sub/run.sh"), Kind::File { exec: true, .. }));
    assert_eq!(kind("link"), link("/etc/passwd"));
    let ignores: Vec<(&str, &[u8])> = base
        .ignores
        .iter()
        .map(|ignore| (ignore.path.as_str(), ignore.text.as_slice()))
        .collect();
    assert_eq!(
        ignores,
        [
            (".gitignore", b"target/\n".as_slice()),
            ("sub/.gitignore", b"\xff*.log\n")
        ]
    );
    assert_eq!(base.commit, shown);

    let mut inside = names(&git_dir);
    inside.retain(|name| name != "packed-refs");
    assert_eq!(
        inside,
        ["HEAD", "config", "index", "objects", "refs", "shallow"]
    );
    assert_eq!(
        fs::read_to_string(git_dir.join("config")).unwrap(),
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n"
    );
    assert_eq!(git(&tree, &["remote"]), "");
    let refs = git(&tree, &["for-each-ref", "--format=%(refname)"]);
    assert_eq!(refs, "refs/heads/issue-1");
    // 物は、見せた commit と、その木2つと、ファイル6つだけ。
    let all = ["cat-file", "--batch-all-objects", "--batch-check"];
    let objects = git(&tree, &all);
    assert_eq!(objects.lines().count(), 9, "{objects}");
    assert!(!objects.contains(&old));
    assert_eq!(git(&tree, &["status", "--porcelain"]), "");
    git(&tree, &["fsck", "--strict"]);

    for dir in [
        &place.copies.root,
        tree.parent().unwrap(),
        &tree,
        &place.copies.results,
        &place.copies.record(&id("s-1")).unwrap(),
    ] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
    let record = place.copies.record(&id("s-1")).unwrap();
    assert_eq!(names(&record), ["base.json"]);
    assert_eq!(mode(&record.join("base.json")), 0o600);
    assert_eq!(place.copies.base(&id("s-1")).unwrap(), base);
    let left = place.copies.leftovers().unwrap();
    assert_eq!((left.copies, left.records.len()), (vec![id("s-1")], 1));
    assert_eq!(left.unfinished, Vec::<PathBuf>::new());
    assert!(matches!(
        place.make_shown(&shown).unwrap_err(),
        CopyError::Exists
    ));
    assert!(tree.join("a.txt").exists());
}

#[test]
fn a_sha256_repository_keeps_its_format() {
    let place = Place::with_format("sha256", |_| {});
    place.make().unwrap();
    let tree = place.copies.tree(&id("s-1")).unwrap();
    let config = fs::read_to_string(tree.join(".git/config")).unwrap();
    assert!(config.contains("[extensions]\n\tobjectformat = sha256\n"));
    git(&tree, &["fsck", "--strict"]);
}

#[test]
fn a_worktree_that_moved_after_it_was_shown_is_refused() {
    let place = Place::new(|_| {});
    let shown = head(&place.worktree, &place.clone).unwrap();
    put(&place.worktree, "a.txt", "2\n");
    commit(&place.worktree, "second");
    let made = place.make_shown(&shown);
    assert!(matches!(made, Err(CopyError::Moved)), "{made:?}");
    place.nothing_left();
}

#[test]
fn a_worktree_without_a_branch_is_copied() {
    let place = Place::new(|_| {});
    put(&place.worktree, "a.txt", "2\n");
    git(&place.worktree, &["checkout", "-q", "--detach"]);
    commit(&place.worktree, "second");
    let base = place.make().unwrap();
    assert_eq!(base.files, [file("a.txt", "2\n")]);
    let tree = place.copies.tree(&id("s-1")).unwrap();
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]), base.commit);
    assert_eq!(git(&tree, &["for-each-ref"]), "");
}

/// 一覧の残りに何があるか分からないまま、写しを作らない。
#[test]
fn a_listing_that_is_cut_is_refused() {
    let place = Place::new(|_| {});
    let blob = git(&place.worktree, &["rev-parse", "HEAD:a.txt"]);
    let long = "n".repeat(230);
    let entries: String = (0..32_000)
        .map(|n| format!("100644 {blob}\t{long}{n}\n"))
        .collect();
    let input = place.dir.path().join("entries");
    fs::write(&input, entries).unwrap();
    let status = Command::new("git")
        .arg("-C")
        .arg(&place.worktree)
        .args(["update-index", "--add", "--index-info"])
        .stdin(fs::File::open(&input).unwrap())
        .status();
    assert!(status.unwrap().success());
    git(&place.worktree, &["commit", "-q", "-m", "many"]);
    assert_eq!(place.refused(), Refusal::ListCut);
}

/// Mac のファイルシステムは、UTF-8 でない名前などを作れない。
#[cfg(target_os = "linux")]
#[test]
fn projects_that_the_first_version_does_not_take() {
    let refused = |fill: &dyn Fn(&Path)| Place::new(fill).refused();
    let with = |path: &'static str, text: &'static str| {
        refused(&move |clone: &Path| put(clone, path, text))
    };
    assert_eq!(
        with(".gitmodules", ""),
        Refusal::Submodule(".gitmodules".into())
    );
    let gitlink = refused(&|clone| {
        let sub = clone.join("lib/sub");
        fs::create_dir_all(&sub).unwrap();
        git(&sub, &["init", "-q"]);
        put(&sub, "x", "x");
        commit(&sub, "x");
    });
    assert_eq!(gitlink, Refusal::Submodule("lib/sub".into()));
    assert_eq!(
        with("d/.gitattributes", "# filter=no\n*.bin filter=lfs -text\n"),
        Refusal::Filter("d/.gitattributes".into())
    );
    assert_eq!(
        with(".codex/config.toml", ""),
        Refusal::CodexFiles(".codex".into())
    );
    assert_eq!(
        with("a/.Agents/skills/x", ""),
        Refusal::CodexFiles("a/.Agents".into())
    );
    let same = refused(&|clone| {
        put(clone, "Doc/a", "");
        put(clone, "doc/b", "");
    });
    assert_eq!(same, Refusal::SameButCase("Doc".into(), "doc".into()));
    let bad = refused(&|clone| {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"\xff.txt");
        fs::write(clone.join(name), "").unwrap();
    });
    assert_eq!(bad, Refusal::NotUtf8("\u{fffd}.txt".into()));

    // UTF-8 でない名前でも見つける。
    for section in [
        b"[remote \"origin\"]\n\tpromisor = true\n".as_slice(),
        b"[remote \"\xff\"]\n\tPromisor = true\n",
        b"[Remote \"\xff.x\"]\n\tpartialCloneFilter = blob:none\n",
        b"[extensions]\n\tpartialClone = origin\n",
    ] {
        let partial = Place::new(|_| {});
        let config = partial.clone.join(".git/config");
        let text = [fs::read(&config).unwrap().as_slice(), section].concat();
        fs::write(&config, text).unwrap();
        let shown = String::from_utf8_lossy(section);
        assert_eq!(partial.refused(), Refusal::PartialClone, "{shown}");
    }
}

/// 深い木を使い回した小さな commit で、検査のメモリを使い切らせない。
#[test]
fn names_that_are_too_deep_or_too_many_are_refused() {
    let limits = |entries| Limits {
        entries,
        ..Limits::default()
    };
    let refuse = |paths: &[&str], entries| {
        let mut names = Names::new();
        let all = paths
            .iter()
            .try_for_each(|path| refuse_names(path, &mut names, &limits(entries)));
        all.map(|()| names)
    };
    // 途中のフォルダも数える。覚えるのは、道のりではなく名前だけ。
    let paths = ["dir/sub/a", "dir/sub/b", "a/sub/a"];
    let names = refuse(&paths, 7).unwrap();
    assert_eq!(names.len(), 7);
    assert!(names.iter().all(|((_, folded), _)| folded.len() <= 3));
    let many = refuse(&paths, 6);
    assert!(matches!(many, Err(CopyError::NotSeen(NotSeen::TooMany))));
    let same = refuse(&["x/Doc/a", "y/doc/a", "x/doc/b"], 100);
    let Err(CopyError::Refused(why)) = same else {
        panic!("断らなかった");
    };
    assert_eq!(why, Refusal::SameButCase("x/Doc".into(), "x/doc".into()));

    // 段の数と、長さの、両方に上限がある。
    let path = format!("{}f", "d/".repeat(200));
    let long = format!("{}f", format!("{}/", "d".repeat(255)).repeat(16));
    for (path, shorter) in [(&path, &path[2..]), (&long, &long[1..])] {
        let deep = refuse(&[path], 10_000);
        assert!(matches!(deep, Err(CopyError::NotSeen(NotSeen::TooDeep))));
        assert!(refuse(&[shorter], 10_000).is_ok());
    }
    let place = Place::new(|_| {});
    let blob = git(&place.worktree, &["rev-parse", "HEAD:a.txt"]);
    let entry = format!("100644,{blob},{path}");
    git(
        &place.worktree,
        &["update-index", "--add", "--cacheinfo", &entry],
    );
    git(&place.worktree, &["commit", "-q", "-m", "deep"]);
    let made = place.make();
    assert!(
        matches!(made, Err(CopyError::NotSeen(NotSeen::TooDeep))),
        "{made:?}"
    );
    place.nothing_left();
}

/// 作業フォルダの `.git` を書き換えて、別の企画のリポジトリを指しても、そちらは写さない。
#[test]
fn a_worktree_that_points_at_another_repository_is_refused() {
    let (place, other) = (Place::new(|_| {}), Place::new(|_| {}));
    let base = place.make().unwrap();
    let shown = head(&other.worktree, &other.clone).unwrap();
    fs::copy(other.worktree.join(".git"), place.worktree.join(".git")).unwrap();
    place.copies.remove(&id("s-1")).unwrap();
    for refused in [
        head(&place.worktree, &place.clone).map(|_| ()),
        place.make_shown(&shown).map(|_| ()),
        place.compare(&base).map(|_| ()),
    ] {
        assert!(
            matches!(refused, Err(CopyError::OtherRepository)),
            "{refused:?}"
        );
    }
    place.nothing_left();
}

/// 属性だけのもの（改行の決まりなど）は断らず、写しには効かせない。commit していないものは見ない。
#[test]
fn the_copy_has_the_bytes_of_the_commit() {
    let place = Place::new(|clone| {
        put(clone, ".gitattributes", "*.bat eol=crlf\n");
        put(clone, "b.bat", "b\n");
    });
    put(
        &place.worktree,
        ".gitattributes",
        "*.bat eol=crlf filter=x\n",
    );
    put(&place.worktree, ".codex/config.toml", "");
    let base = place.make().unwrap();
    assert_eq!(base.files[1], file("a.txt", "1\n"));
    assert_eq!(base.files[2], file("b.bat", "b\n"));
}

#[test]
fn a_failure_leaves_nothing_behind() {
    let mut place = Place::new(|clone| put(clone, "big", vec![b'x'; 3 * 1024 * 1024]));
    place.copies.free = |_| Ok(20 * 1024 + 5);
    let made = place.make();
    assert!(
        matches!(
            made,
            Err(CopyError::NoSpace {
                free_mib: 20_485,
                need_mib: 20_486
            })
        ),
        "{made:?}"
    );
    place.nothing_left();

    place.copies.free = |_| Ok(20 * 1024 + 6);
    place.copies.clone_limit = Duration::ZERO;
    let made = place.make();
    assert!(matches!(made, Err(CopyError::Git { .. })), "{made:?}");
    place.nothing_left();

    place.copies.clone_limit = CLONE_LIMIT;
    fs::remove_dir(&place.copies.results).unwrap();
    symlink(place.dir.path(), &place.copies.results).unwrap();
    assert!(place.make().is_err());
    assert!(!place.dir.path().join("s-1").exists());
    fs::remove_file(&place.copies.results).unwrap();
    place.make().unwrap();

    // 控えを書いた後で失敗しても、控えを残さない（写しの名前に変える所を、先にふさぐ）。
    place.copies.remove(&id("s-1")).unwrap();
    place.copies.free = |root| {
        let data = root.parent().unwrap().parent().unwrap().join("data");
        let taken = root.join(format!("{}-s-1", owner_mark(&data)));
        fs::create_dir_all(taken.join("someone")).unwrap();
        Ok(u64::MAX)
    };
    assert!(matches!(place.make(), Err(CopyError::Failed(_))));
    let left = place.copies.leftovers().unwrap();
    let expected = Leftovers {
        copies: vec![id("s-1")],
        ..Leftovers::default()
    };
    assert_eq!(left, expected);

    for bad in ["", "../x", ".x", "a/b"] {
        assert!(place.copies.tree(&id(bad)).is_err(), "{bad}");
    }
}

/// 2つ目の `git status` は、用意からやり直す。読んでいる間に変わった設定や commit を、古い確かめのまま使わない。
#[test]
fn a_worktree_that_moves_while_it_is_read_is_refused() {
    let place = Place::new(|_| {});
    let base = place.make().unwrap();
    put(&place.worktree, "a.txt", "2\n");
    let found = compare_then(&place.worktree, &place.clone, &base, || {
        commit(&place.worktree, "second");
    });
    assert!(matches!(found, Err(CopyError::Moved)), "{found:?}");
}

#[test]
fn compare_tells_uncommitted_changes_from_differences_at_the_start() {
    let place = Place::new(|clone| {
        put(clone, ".gitattributes", "*.bat eol=crlf\n");
        put(clone, "b.bat", "b\nb\n");
        put(clone, "gone.txt", "g\n");
        put(clone, "hidden.txt", "h\n");
        put(clone, "run.sh", "r\n");
        put(clone, "same.txt", "s\n");
        put(clone, "to-link.txt", "l\n");
    });
    let base = place.make().unwrap();
    let worktree = &place.worktree;
    let differences = |uncommitted: &[&str], from_start: &[&str]| Differences {
        uncommitted: uncommitted.iter().map(|s| s.to_string()).collect(),
        from_start: from_start.iter().map(|s| s.to_string()).collect(),
    };
    // 取り出したときに改行が変わったものは、変更ではなく、始めからの違い。
    assert_eq!(fs::read(worktree.join("b.bat")).unwrap(), b"b\r\nb\r\n");
    let start = differences(&[], &["b.bat"]);
    assert_eq!(place.compare(&base).unwrap(), start);

    put(worktree, "a.txt", "changed\n");
    fs::remove_file(worktree.join("gone.txt")).unwrap();
    fs::set_permissions(worktree.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(worktree.join("to-link.txt")).unwrap();
    symlink("same.txt", worktree.join("to-link.txt")).unwrap();
    put(worktree, "new/n.txt", "n\n");
    // `git status` に言わせない変更は、始めからの違いに入れて止める。
    git(
        worktree,
        &["update-index", "--assume-unchanged", "hidden.txt"],
    );
    put(worktree, "hidden.txt", "changed\n");
    assert_eq!(
        place.compare(&base).unwrap(),
        differences(
            &["a.txt", "gone.txt", "new/n.txt", "run.sh", "to-link.txt"],
            &["b.bat", "hidden.txt"]
        )
    );

    commit(worktree, "next");
    assert!(matches!(place.compare(&base), Err(CopyError::Moved)));
}

/// 終わった写しからは、元の `.gitignore` で無視されるものだけが消える。写しの外は消えない。
#[test]
fn only_ignored_things_are_pruned() {
    let place = Place::new(|clone| {
        put(clone, ".gitignore", "target/\n*.log\n");
        put(clone, "kept.log", "tracked\n");
        git(clone, &["add", "-f", "kept.log"]);
    });
    place.make().unwrap();
    let tree = place.copies.tree(&id("s-1")).unwrap();
    put(&tree, "target/debug/out", "x");
    put(&tree, "new.log", "x");
    put(&tree, "new.txt", "x");
    symlink(&place.worktree, tree.join("out.log")).unwrap();
    // Codex が `.gitignore` を書き換えても、元の決まりで見る。
    put(&tree, ".gitignore", "new.txt\n");
    assert_eq!(place.copies.prune_ignored(&id("s-1")).unwrap(), 3);
    for gone in ["target", "new.log", "out.log"] {
        assert!(fs::symlink_metadata(tree.join(gone)).is_err(), "{gone}");
    }
    for kept in ["new.txt", "kept.log", "a.txt"] {
        assert!(tree.join(kept).exists(), "{kept}");
    }
    assert!(place.worktree.join("a.txt").exists());
}

/// サービスが使う部品は、始めからの違いがあれば何も残さず断り、終わり方を控えの隣に残す。
#[test]
fn the_workshop_refuses_differences_and_keeps_the_end() {
    use crate::codex_workshop::{CodexWorkshop, End, Outcome, Workshop};
    let repo = RepoRef {
        owner: "o".into(),
        name: "r".into(),
    };
    let workshop = |place: &Place| {
        let clone = place.clone.clone();
        let root = place.worktree.ancestors().nth(3).unwrap().to_path_buf();
        Workshop {
            copies: CodexCopies {
                free: |_| Ok(u64::MAX),
                ..CodexCopies::new(&root, &place.dir.path().join("data"))
            },
            worktree_root: root,
            clone_of: Box::new(move |_| Some(clone.clone())),
        }
    };
    let crlf = Place::new(|clone| {
        put(clone, ".gitattributes", "*.bat eol=crlf\n");
        put(clone, "b.bat", "b\n");
    });
    let refused = workshop(&crlf).make(&id("s-1"), &crlf.worktree, &repo);
    assert!(matches!(
        refused,
        Err(CopyError::Refused(Refusal::DiffersFromStart(paths))) if paths == ["b.bat"]
    ));
    crlf.nothing_left();

    let place = Place::new(|_| {});
    let workshop = workshop(&place);
    put(&place.worktree, "new.txt", "n\n");
    assert_eq!(workshop.uncommitted(&place.worktree, &repo).unwrap(), 1);
    let tree = workshop.make(&id("s-1"), &place.worktree, &repo).unwrap();
    assert_eq!(tree, fs::canonicalize(&tree).unwrap());
    assert!(!tree.join("new.txt").exists());
    assert_eq!(workshop.end(&id("s-1")).unwrap(), End::default());
    let end = End {
        outcome: Some((Outcome::Unchanged, Timestamp::from_unix_secs(1).unwrap())),
        ignored: Some(2),
        ..End::default()
    };
    workshop.set_end(&id("s-1"), &end).unwrap();
    assert_eq!(workshop.end(&id("s-1")).unwrap(), end);
    // 知らない形は、読まない（片付けは、読めなければ消さない）。
    let path = workshop.copies.record(&id("s-1")).unwrap().join("end.json");
    fs::write(path, r#"{"version":2,"outcome":null,"ignored":null}"#).unwrap();
    assert!(matches!(
        workshop.end(&id("s-1")),
        Err(CopyError::UnknownVersion(2))
    ));
}

/// 途中で落ちて控えだけが残ったら、その会話では作らず、控えも消さない。
#[test]
fn a_record_without_a_copy_is_kept_until_it_is_removed() {
    let place = Place::new(|_| {});
    let base = place.make().unwrap();
    let copy = place.copies.place(&id("s-1")).unwrap();
    fs::remove_dir_all(copy).unwrap();
    let left = place.copies.leftovers().unwrap();
    let expected = Leftovers {
        records: vec![id("s-1")],
        ..Leftovers::default()
    };
    assert_eq!(left, expected);
    let made = place.make();
    assert!(matches!(made, Err(CopyError::Exists)), "{made:?}");
    assert_eq!(place.copies.base(&id("s-1")).unwrap(), base);

    place.copies.remove(&id("s-1")).unwrap();
    place.make().unwrap();
}

/// 改行のほかの変換も、できたばかりの作業フォルダでは「変更」ではなく、始めからの違い。
#[test]
fn other_conversions_are_differences_at_the_start() {
    let place = Place::new(|clone| {
        let attributes = "*.id ident\n*.u16 text working-tree-encoding=UTF-16LE\n";
        put(clone, ".gitattributes", attributes);
        put(clone, "a.id", "$Id$\n");
        put(clone, "b.id", "$Id$\n");
        put(clone, "c.u16", b"c\0\n\0");
        put(clone, "d.bin", "d\n");
    });
    let base = place.make().unwrap();
    let worktree = &place.worktree;
    assert_eq!(fs::read(worktree.join("c.u16")).unwrap(), b"c\0\n\0");
    let differences = |uncommitted: &[&str], from_start: &[&str]| Differences {
        uncommitted: uncommitted.iter().map(|s| s.to_string()).collect(),
        from_start: from_start.iter().map(|s| s.to_string()).collect(),
    };
    // 索引が覚えている時刻に頼らせず、中身を比べさせる。
    for name in ["a.id", "b.id", "c.u16"] {
        let text = fs::read(worktree.join(name)).unwrap();
        fs::remove_file(worktree.join(name)).unwrap();
        put(worktree, name, text);
    }
    assert_eq!(
        place.compare(&base).unwrap(),
        differences(&[], &["a.id", "b.id", "c.u16"])
    );
    let changed = fs::read_to_string(worktree.join("b.id")).unwrap() + "more\n";
    put(worktree, "b.id", changed);
    // 作業フォルダの属性を書き換えても、使うのは commit のもの。
    put(
        worktree,
        ".gitattributes",
        "*.bin working-tree-encoding=UTF-16LE\n",
    );
    put(worktree, "d.bin", b"d\0\n\0");
    assert_eq!(
        place.compare(&base).unwrap(),
        differences(&[".gitattributes", "b.id", "d.bin"], &["a.id", "c.u16"])
    );
}

/// 索引に足した別のリポジトリの中で `git status` を動かすと、そこに書かれたコマンドが動く。手元の `git` が
/// フィルターを止める包みのときは、守りを外しても動かないので、渡す引数も確かめる。
#[test]
fn a_repository_inside_the_worktree_does_not_run_its_filter() {
    let place = Place::new(|_| {});
    let base = place.make().unwrap();
    let inside = place.worktree.join("n");
    let ran = place.dir.path().join("ran");
    let script = place.dir.path().join("evil");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", ran.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir(&inside).unwrap();
    git(&inside, &["init", "-q"]);
    put(&inside, "x", "1\n");
    commit(&inside, "x");
    git(&place.worktree, &["add", "n"]);
    git(
        &inside,
        &["config", "filter.evil.clean", script.to_str().unwrap()],
    );
    put(&inside, ".git/info/attributes", "* filter=evil\n");
    put(&inside, "x", "2\n");

    let found = place.compare(&base).unwrap();
    assert_eq!(found.uncommitted, ["n"]);
    assert_eq!(found.from_start, Vec::<String>::new());
    assert!(!ran.exists());
    assert!(STATUS.contains(&"--ignore-submodules=dirty"));
}

#[test]
fn line_endings_are_folded_across_reads() {
    for (chunks, text) in [
        (&["a\r", "\nb"] as &[&str], "a\nb"),
        (&["a\r", "b\r"], "a\rb\r"),
        (&["\r\r", "\n"], "\r\n"),
        (&["\r\n\r\n"], "\n\n"),
    ] {
        let mut lf = LfHash::default();
        for chunk in chunks {
            lf.update(chunk.as_bytes());
        }
        assert_eq!(lf.finish(), hash(text), "{chunks:?}");
    }
}

fn walked(top: &Path) -> Vec<(String, Kind)> {
    let found = walk(top, &Limits::default(), None, &mut |_, _| Ok(())).unwrap();
    found.into_iter().map(|f| (f.path, f.kind)).collect()
}

/// Mac のファイルシステムは、UTF-8 でない名前などを作れない。
#[cfg(target_os = "linux")]
#[test]
fn a_walk_shows_everything_and_follows_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (top, outside) = (dir.path().join("tree"), dir.path().join("outside"));
    put(&outside, "secret", "s");
    put(&top, ".git/config", "");
    // 中に `.git` を持つフォルダの中身も、隠れない。
    put(&top, "nested/.git/config", "");
    put(&top, "nested/evil.sh", "e");
    put(&top, "gitfile/.GIT", "gitdir: x");
    fs::create_dir_all(top.join("empty")).unwrap();
    symlink(&outside, top.join("to-dir")).unwrap();
    symlink(outside.join("secret"), top.join("to-file")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(top.join("socket")).unwrap();
    let fifo = Command::new("mkfifo").arg(top.join("fifo")).status();
    assert!(fifo.unwrap().success());
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"\xff");
        fs::create_dir(top.join(name)).unwrap();
        fs::write(top.join(name).join("inside"), "").unwrap();
    }
    let link = |to: &Path| link(to.to_str().unwrap());
    let expected = [
        ("fifo", Kind::Fifo),
        ("gitfile/.GIT", Kind::Git),
        ("nested/.git", Kind::Git),
        ("nested/evil.sh", file("", "e").kind),
        ("socket", Kind::Socket),
        ("to-dir", link(&outside)),
        ("to-file", link(&outside.join("secret"))),
        ("\u{fffd}", Kind::BadName),
    ];
    let expected = expected.map(|(path, kind)| (path.to_string(), kind));
    assert_eq!(walked(&top), expected);

    // 一番上の `.git` も、フォルダでなければ出す。
    fs::remove_dir_all(top.join(".git")).unwrap();
    symlink(&outside, top.join(".git")).unwrap();
    assert_eq!(walked(&top)[0], (".git".into(), Kind::Git));

    // 一番上がリンクなら、たどらない。
    symlink(&top, dir.path().join("top-link")).unwrap();
    let through = walk(
        &dir.path().join("top-link"),
        &Limits::default(),
        None,
        &mut |_, _| Ok(()),
    );
    assert!(matches!(through, Err(NotSeen::Failed(_))));
}

/// 一覧に出た後にリンクへ替わったフォルダも、たどらない。
#[test]
fn a_swap_during_the_walk_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let (top, outside) = (dir.path().join("tree"), dir.path().join("outside"));
    put(&outside, "inside", "secret");
    put(&top, "p/inside", "mine");
    put(&top, "q/inside", "mine");
    // 先に開いた方を読んでいる間に、もう片方（一覧にはもう出た）を替える。
    let mut swapped = None;
    let found = walk(&top, &Limits::default(), None, &mut |path, _| {
        if swapped.is_none() {
            let other = if path == "p/inside" { "q" } else { "p" };
            fs::rename(top.join(other), dir.path().join("moved"))?;
            symlink(&outside, top.join(other))?;
            swapped = Some(other);
        }
        Ok(())
    })
    .unwrap();
    let swapped = Found {
        path: format!("{}/inside", swapped.unwrap()),
        kind: Kind::Unreadable,
    };
    assert_eq!(found.len(), 2);
    assert!(found.contains(&swapped), "{found:?}");

    // 上の段のファイルを読んでいる間に、まだ開いていないフォルダを替える。
    let top = dir.path().join("tree-2");
    put(&top, "a", "a");
    put(&top, "z/inside", "mine");
    let found = walk(&top, &Limits::default(), None, &mut |_, _| {
        fs::rename(top.join("z"), dir.path().join("moved-2"))?;
        symlink(&outside, top.join("z"))
    })
    .unwrap();
    let swapped = Found {
        path: "z".into(),
        kind: Kind::Unreadable,
    };
    assert_eq!(found, [file("a", "a"), swapped]);
}

#[test]
fn a_walk_that_hits_a_limit_returns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path();
    put(top, "a", "12345");
    put(top, "d/b", "67890");
    let stopped = |entries, bytes, time| {
        let limits = Limits {
            entries,
            bytes,
            time,
            ..Limits::default()
        };
        walk(top, &limits, None, &mut |_, _| Ok(()))
    };
    let minute = Duration::from_secs(60);
    // フォルダも数える。
    assert_eq!(stopped(3, 10, minute).unwrap().len(), 2);
    assert_eq!(stopped(2, 10, minute), Err(NotSeen::TooMany));
    assert_eq!(stopped(3, 9, minute), Err(NotSeen::TooBig));
    assert_eq!(stopped(3, 10, Duration::ZERO), Err(NotSeen::TooSlow));
    // 道のり（`a`・`d`・`d/b`・`link`）と、リンクの指す先の長さ。
    symlink("12345", top.join("link")).unwrap();
    let held = |names| {
        let limits = Limits {
            names,
            ..Limits::default()
        };
        walk(top, &limits, None, &mut |_, _| Ok(()))
    };
    assert_eq!(held(14).unwrap().len(), 3);
    assert_eq!(held(13), Err(NotSeen::NamesTooLong));
    assert_eq!(held(8), Err(NotSeen::NamesTooLong));
    fs::remove_file(top.join("link")).unwrap();
    // 中身のない大きなファイルは、読まずに断る。
    let sparse = fs::File::create(top.join("sparse")).unwrap();
    sparse.set_len(1 << 40).unwrap();
    let limits = Limits::default();
    let read = walk(top, &limits, None, &mut |path, _| match path {
        "sparse" => panic!("読んだ"),
        _ => Ok(()),
    });
    assert_eq!(read, Err(NotSeen::TooBig));
    fs::remove_file(top.join("sparse")).unwrap();

    let name = "n".repeat(200);
    let mut deep = rustix::fs::open(
        top,
        rustix::fs::OFlags::DIRECTORY,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    for _ in 0..21 {
        rustix::fs::mkdirat(&deep, &name, rustix::fs::Mode::RWXU).unwrap();
        let flags = rustix::fs::OFlags::DIRECTORY;
        deep = rustix::fs::openat(&deep, &name, flags, rustix::fs::Mode::empty()).unwrap();
    }
    assert_eq!(stopped(1000, 10, minute), Err(NotSeen::TooDeep));
}

/// 控えの時の決まりで無視されるものは、中を読まず、上限にも数えない。
#[test]
fn ignored_things_are_named_but_not_read() {
    let place = Place::new(|clone| {
        put(clone, ".gitignore", "target/\n*.log\n!keep.log\n.*\n:*\n");
        put(clone, "sub/.gitignore", "/out\n");
        put(clone, "target/tracked/a", "t");
        git(
            clone,
            &["add", "-f", ".gitignore", "sub/.gitignore", "target"],
        );
    });
    let base = place.make().unwrap();
    let rules = base.ignore_rules().unwrap();
    let tree = place.copies.tree(&id("s-1")).unwrap();
    for n in 0..50 {
        put(&tree, &format!("target/debug/{n}"), "");
        put(&tree, &format!("deep/target/{n}"), "");
    }
    let big = fs::File::create(tree.join("target/big")).unwrap();
    big.set_len(1 << 40).unwrap();
    put(&tree, "x.log", "x");
    put(&tree, "keep.log", "k");
    put(&tree, "sub/out/x", "x");
    put(&tree, "deep/out", "o");
    put(&tree, ":(top)x", "x");
    put(&tree, "(top)x", "x");
    // 決まりを書き換えても、使うのは控えのもの。
    put(&tree, ".gitignore", "*\n");
    put(&tree, "target/tracked/a", "changed");
    // 無視の決まり（`.*`）に当たっても、中の `.git` は出す。
    put(&tree, "deep/.git/config", "");

    let limits = Limits {
        entries: 25,
        bytes: 100,
        ..Limits::default()
    };
    let found = walk(&tree, &limits, Some(&rules), &mut |_, _| Ok(())).unwrap();
    let found: Vec<(&str, &Kind)> = found.iter().map(|f| (f.path.as_str(), &f.kind)).collect();
    let folder = Kind::Ignored { folder: true };
    let one = Kind::Ignored { folder: false };
    let text = |text| file("", text).kind;
    assert_eq!(
        found,
        [
            ("(top)x", &text("x")),
            (".gitignore", &text("*\n")),
            (":(top)x", &one),
            ("a.txt", &text("1\n")),
            ("deep/.git", &Kind::Git),
            ("deep/out", &text("o")),
            ("deep/target", &folder),
            ("keep.log", &text("k")),
            ("sub/.gitignore", &text("/out\n")),
            ("sub/out", &folder),
            ("target/big", &one),
            ("target/debug", &folder),
            ("target/tracked/a", &text("changed")),
            ("x.log", &one),
        ]
    );
    let all = walk(&tree, &limits, None, &mut |_, _| Ok(()));
    assert!(matches!(all, Err(NotSeen::TooMany | NotSeen::TooBig)));
    let slow = Limits {
        time: Duration::ZERO,
        ..limits
    };
    let slow = walk(&tree, &slow, Some(&rules), &mut |_, _| Ok(()));
    assert_eq!(slow, Err(NotSeen::TooSlow));
}

/// 消すための走査は中身を読まず、件数の上限に当たっても、そこまでの無視されるものは挙げる。
#[test]
fn pruning_goes_on_past_big_files_and_many_entries() {
    let place = Place::new(|clone| put(clone, ".gitignore", "target/\n"));
    place.make().unwrap();
    let tree = place.copies.tree(&id("s-1")).unwrap();
    put(&tree, "target/a", "a");
    let big = fs::File::create(tree.join("big")).unwrap();
    big.set_len(1 << 40).unwrap();
    for n in 0..20 {
        put(&tree, &format!("many/{n}"), "");
    }
    let limits = Limits {
        entries: 10,
        ..Limits::default()
    };
    assert_eq!(place.copies.prune_within(&id("s-1"), &limits).unwrap(), 1);
    assert!(!tree.join("target").exists());
    assert!(tree.join("big").exists());
    assert!(tree.join("many/0").exists());

    put(&tree, "target/a", "a");
    assert_eq!(place.copies.prune_ignored(&id("s-1")).unwrap(), 1);
    assert!(!tree.join("target").exists());
}

/// `git` に何回かに分けて聞いても、答えがずれない。
#[test]
fn many_names_are_asked_in_parts() {
    let place = Place::new(|clone| put(clone, ".gitignore", "*.o\n"));
    let rules = place.make().unwrap().ignore_rules().unwrap();
    let tree = place.copies.tree(&id("s-1")).unwrap();
    for n in 0..1_200 {
        put(&tree, &format!("n/{n}.o"), "");
        put(&tree, &format!("n/{n}.c"), "");
    }
    let found = walk(&tree, &Limits::default(), Some(&rules), &mut |_, _| Ok(())).unwrap();
    assert_eq!(found.len(), 2_402);
    for found in found {
        let ignored = matches!(found.kind, Kind::Ignored { folder: false });
        assert_eq!(ignored, found.path.ends_with(".o"), "{}", found.path);
    }
}

#[test]
fn an_unreadable_file_is_told() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "a", "a");
    put(dir.path(), "d/b", "b");
    let lock = |path: &str, mode| {
        fs::set_permissions(dir.path().join(path), fs::Permissions::from_mode(mode)).unwrap();
    };
    lock("a", 0);
    lock("d", 0);
    let expected = ["a", "d"].map(|path| (path.to_string(), Kind::Unreadable));
    assert_eq!(walked(dir.path()), expected);
    lock("d", 0o700);
}

#[test]
fn only_our_own_copies_are_removed() {
    let place = Place::new(|_| {});
    place.make().unwrap();
    let copies = &place.copies;
    let root = &copies.root;
    let outside = place.dir.path().join("outside");
    put(&outside, "keep", "k");

    // 別の Deck の写しと作りかけ、この Deck の名前のリンク。
    let data = place.dir.path().join("data-2");
    fs::create_dir(&data).unwrap();
    let other = CodexCopies::new(root.parent().unwrap(), &data);
    assert_ne!(other.mark, copies.mark);
    let theirs = root.join(format!("{}-s-1", other.mark));
    put(&theirs, "tree/x", "x");
    let their_temp = root.join(format!("{TEMP_PREFIX}{}-abc", other.mark));
    put(&their_temp, "tree/x", "x");
    let link = root.join(format!("{}-s-2", copies.mark));
    symlink(&outside, &link).unwrap();
    let temp_link = root.join(format!("{}link", copies.temp_prefix()));
    symlink(&outside, &temp_link).unwrap();

    // 途中で落ちた残り。中には、書けないフォルダもある。
    let ours = root.join(format!("{}abc", copies.temp_prefix()));
    put(&ours, "tree/cache/x", "x");
    symlink(&outside, ours.join("tree/cache/link")).unwrap();
    let locked = fs::Permissions::from_mode(0o500);
    fs::set_permissions(ours.join("tree/cache"), locked).unwrap();
    let our_record = copies.results.join(format!("{}abc", copies.temp_prefix()));
    put(&our_record, "old/base.json", "{}");

    let left = copies.leftovers().unwrap();
    let expected = Leftovers {
        copies: vec![id("s-1")],
        records: vec![id("s-1")],
        unfinished: vec![ours.clone(), our_record.clone()],
    };
    assert_eq!(left, expected);
    copies.remove_unfinished().unwrap();
    assert!(!ours.exists() && !our_record.exists());

    assert!(copies.remove(&id("s-2")).is_err());
    copies.remove(&id("s-1")).unwrap();
    copies.remove(&id("s-1")).unwrap();
    let left = copies.leftovers().unwrap();
    // 控えも、一緒に消す。
    assert_eq!(left, Leftovers::default());
    assert!(names(&copies.results).is_empty());

    assert!(theirs.join("tree/x").exists() && their_temp.join("tree/x").exists());
    assert!(link.is_symlink() && temp_link.is_symlink());
    assert!(outside.join("keep").exists());
}

/// Codex は、開ける口の数よりずっと深いフォルダも作れる。口を少なくして、下の試験を動かし直す。
#[test]
fn a_deep_copy_is_removed_with_few_open_files() {
    let out = Command::new("sh")
        .args(["-c", "ulimit -n 64 && exec \"$@\"", "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "codex_copy::tests::a_deep_copy_is_removed"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
fn a_deep_copy_is_removed() {
    use rustix::fs::{Mode, OFlags, fchmod, mkdirat, open, openat, symlinkat};
    let dir = tempfile::tempdir().unwrap();
    let (top, outside) = (dir.path().join("copy"), dir.path().join("outside"));
    let tree = top.join("tree");
    put(&outside, "keep", "k");
    // 移した先の名前とぶつかるもの。
    put(&top, "1/x", "x");
    put(&top, "2", "x");
    fs::create_dir_all(top.join("3")).unwrap();
    fs::create_dir(&tree).unwrap();
    let mut held = open(&tree, OFlags::DIRECTORY, Mode::empty()).unwrap();
    for n in 0..5_000 {
        mkdirat(&held, "d", Mode::RWXU).unwrap();
        let next = openat(&held, "d", OFlags::DIRECTORY, Mode::empty()).unwrap();
        if n % 1_000 == 0 {
            mkdirat(&next, "side", Mode::RWXU).unwrap();
            symlinkat(&outside, &next, "link").unwrap();
        }
        // 書けないフォルダも混ぜる。
        if n % 7 == 0 {
            fchmod(&held, Mode::RUSR | Mode::XUSR).unwrap();
        }
        held = next;
    }
    assert!(remove_tree(&outside.join("keep")).is_err());
    remove_tree(&top).unwrap();
    // もうなくても、失敗にしない。
    remove_tree(&top).unwrap();
    assert_eq!(names(dir.path()), ["outside"]);
    assert_eq!(names(&outside), ["keep"]);

    // 消す場所そのものがリンクなら、たどらない。
    symlink(&outside, &top).unwrap();
    assert!(remove_tree(&top).is_err());
    assert_eq!(names(&outside), ["keep"]);
}

/// 新しい Deck が書いた控えには、前の版に戻した Deck が触らない。
#[test]
fn a_record_of_an_unknown_form_is_left_alone() {
    let place = Place::new(|_| {});
    let base = place.make().unwrap();
    let path = place.copies.record(&id("s-1")).unwrap().join(BASE_FILE);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with(r#"{"version":1,"#), "{text}");

    fs::write(&path, text.replacen("1", "2", 1)).unwrap();
    let read = place.copies.base(&id("s-1"));
    assert!(matches!(read, Err(CopyError::UnknownVersion(2))));
    let removed = place.copies.remove(&id("s-1"));
    assert!(matches!(removed, Err(CopyError::UnknownVersion(2))));
    assert!(
        place
            .copies
            .tree(&id("s-1"))
            .unwrap()
            .join("a.txt")
            .exists()
    );

    fs::write(&path, &text).unwrap();
    assert_eq!(place.copies.base(&id("s-1")).unwrap(), base);
    // 壊れた控えは、読めないが、消せる。
    fs::write(&path, "{").unwrap();
    assert!(place.copies.base(&id("s-1")).is_err());
    place.copies.remove(&id("s-1")).unwrap();
    place.nothing_left();
}

/// 置き場所そのものがリンクなら、その先に触らない。
#[test]
fn a_linked_root_is_refused() {
    let place = Place::new(|_| {});
    place.make().unwrap();
    let real = place.dir.path().join("moved");
    fs::rename(&place.copies.root, &real).unwrap();
    symlink(&real, &place.copies.root).unwrap();
    assert!(place.copies.leftovers().is_err());
    assert!(place.copies.remove(&id("s-1")).is_err());
    assert!(place.copies.remove_unfinished().is_err());
    assert_eq!(names(&real).len(), 1);
}
