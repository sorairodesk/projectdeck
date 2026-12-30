use std::process::{Command, Stdio};

use deck_api::DiffFileStatus;

use super::*;
use crate::worktree_diff::Limits;

const SESSION: &str = "s-1";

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

fn meta(label: Option<&str>, kind: CheckpointKind, at: i64) -> Meta {
    Meta {
        label: label.map(str::to_string),
        kind,
        created_at: Timestamp::from_unix_secs(at).unwrap(),
        message_seq: Some(7),
        message_uuid: Some("0f1e2d3c-uuid".into()),
    }
}

fn manual(at: i64) -> Meta {
    meta(Some("ここまで"), CheckpointKind::Manual, at)
}

fn before() -> Meta {
    meta(None, CheckpointKind::BeforeRestore, 2_000)
}

/// コミットが1つある repo（`target/` と `*.log` を無視する）。
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), "target/\n*.log\n").unwrap();
    fs::write(repo.join("a.txt"), "1\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "base"]);
    dir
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

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// 利用者の側から見た git の状態（`HEAD`・ブランチ・索引の中身）。
fn user_view(repo: &Path) -> (String, String, Vec<u8>) {
    (
        git(repo, &["rev-parse", "HEAD"]),
        git(repo, &["symbolic-ref", "HEAD"]),
        fs::read(repo.join(".git/index")).unwrap(),
    )
}

#[test]
fn create_list_and_restore_round_trip() {
    let dir = repo();
    let repo = dir.path();
    // 未コミットの変更、ステージした変更、追跡していないファイル、無視するファイル。
    fs::write(repo.join("a.txt"), "2\n").unwrap();
    fs::write(repo.join("staged.txt"), "s\n").unwrap();
    git(repo, &["add", "staged.txt"]);
    fs::write(repo.join("b.txt"), "b\n").unwrap();
    fs::create_dir_all(repo.join("d")).unwrap();
    fs::write(repo.join("d/x.txt"), "x\n").unwrap();
    fs::create_dir_all(repo.join("target")).unwrap();
    fs::write(repo.join("target/keep"), "build\n").unwrap();
    let view = user_view(repo);

    let first = create(repo, SESSION, &manual(1_000), 50).unwrap();
    assert_eq!(first.number, 1);
    assert_eq!(first.meta, manual(1_000));
    // 利用者の HEAD・ブランチ・索引は変わらない。
    assert_eq!(user_view(repo), view);
    let files = git(repo, &["ls-tree", "-r", "--name-only", &first.commit]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        [".gitignore", "a.txt", "b.txt", "d/x.txt", "staged.txt"]
    );
    assert_eq!(
        git(repo, &["rev-parse", &format!("{}^", first.commit)]),
        view.0
    );
    assert_eq!(
        git(repo, &["rev-parse", "refs/deck/checkpoints/s-1/1"]).trim(),
        first.commit
    );

    // そのあとの作業：変える、消す、足す、無視するファイルを足す。
    fs::write(repo.join("a.txt"), "3\n").unwrap();
    fs::remove_file(repo.join("b.txt")).unwrap();
    fs::write(repo.join("c.txt"), "c\n").unwrap();
    fs::create_dir_all(repo.join("e")).unwrap();
    fs::write(repo.join("e/new.txt"), "n\n").unwrap();
    fs::write(repo.join("e/run.log"), "log\n").unwrap();
    fs::write(repo.join("target/new"), "build2\n").unwrap();

    // 一覧は worktree を読まない（オブジェクトを増やさない）。
    let objects = object_count(repo);
    let listed = list(repo, SESSION).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].to_api().changes, None);
    assert_eq!(object_count(repo), objects);
    assert_eq!(user_view(repo), view);

    let restored = restore(repo, SESSION, 1, &before(), 50).unwrap();
    assert_eq!(restored.target.number, 1);
    assert_eq!(restored.kept.number, 2);
    assert_eq!(restored.kept.meta.kind, CheckpointKind::BeforeRestore);
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("2\n"));
    assert_eq!(read(&repo.join("b.txt")).as_deref(), Some("b\n"));
    assert_eq!(read(&repo.join("d/x.txt")).as_deref(), Some("x\n"));
    assert!(!repo.join("c.txt").exists());
    assert!(!repo.join("e/new.txt").exists());
    // 無視するファイルは消さない（中に残るフォルダも消さない）。
    assert_eq!(read(&repo.join("e/run.log")).as_deref(), Some("log\n"));
    assert_eq!(read(&repo.join("target/keep")).as_deref(), Some("build\n"));
    assert_eq!(read(&repo.join("target/new")).as_deref(), Some("build2\n"));
    assert_eq!(user_view(repo), view);

    // 「戻す前」へ戻せば、戻したことを取り消せる。
    let undone = restore(repo, SESSION, 2, &before(), 50).unwrap();
    assert_eq!(undone.kept.number, 3);
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("3\n"));
    assert!(!repo.join("b.txt").exists());
    assert_eq!(read(&repo.join("c.txt")).as_deref(), Some("c\n"));
    assert_eq!(read(&repo.join("e/new.txt")).as_deref(), Some("n\n"));
    assert_eq!(user_view(repo), view);

    let numbers: Vec<_> = list(repo, SESSION)
        .unwrap()
        .iter()
        .map(|found| (found.number, found.meta.kind))
        .collect();
    assert_eq!(
        numbers,
        [
            (3, CheckpointKind::BeforeRestore),
            (2, CheckpointKind::BeforeRestore),
            (1, CheckpointKind::Manual),
        ]
    );
    // 今の状態は 2（最初に戻す前）と同じで、3（取り消す前）は 1 と同じ。
    let trees: Vec<_> = list(repo, SESSION)
        .unwrap()
        .into_iter()
        .map(|found| found.tree)
        .collect();
    assert_eq!(
        trees[0],
        git(repo, &["rev-parse", &format!("{}^{{tree}}", first.commit)]).trim()
    );
    assert_ne!(trees[1], trees[0]);
    assert!(matches!(
        restore(repo, SESSION, 9, &before(), 50),
        Err(CheckpointError {
            kind: ErrorKind::NotFound,
            ..
        })
    ));
}

#[test]
fn files_restored_unchanged_keep_their_modified_time() {
    let dir = repo();
    let repo = dir.path();
    fs::write(repo.join("same.txt"), "same\n").unwrap();
    create(repo, SESSION, &manual(1_000), 50).unwrap();
    let before_mtime = fs::metadata(repo.join("same.txt"))
        .unwrap()
        .modified()
        .unwrap();
    std::thread::sleep(Duration::from_millis(20));
    fs::write(repo.join("a.txt"), "changed\n").unwrap();
    restore(repo, SESSION, 1, &before(), 50).unwrap();
    let after_mtime = fs::metadata(repo.join("same.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(before_mtime, after_mtime);
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("1\n"));
}

#[test]
fn ignored_files_in_the_way_stop_the_restore() {
    let dir = repo();
    let repo = dir.path();
    fs::write(repo.join("zz"), "file\n").unwrap();
    fs::create_dir_all(repo.join("p")).unwrap();
    fs::write(repo.join("p/f.txt"), "f\n").unwrap();
    create(repo, SESSION, &manual(1_000), 50).unwrap();

    // 戻す先のファイル zz の場所に、無視するファイルの入ったフォルダがある。
    fs::remove_file(repo.join("zz")).unwrap();
    fs::create_dir_all(repo.join("zz")).unwrap();
    fs::write(repo.join("zz/i.log"), "keep\n").unwrap();
    fs::write(repo.join("a.txt"), "changed\n").unwrap();
    let error = restore(repo, SESSION, 1, &before(), 50).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(error.shown.contains("zz/i.log"), "{}", error.shown);
    // 何も書き換えず、「戻す前」も残さない。
    assert_eq!(read(&repo.join("zz/i.log")).as_deref(), Some("keep\n"));
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("changed\n"));
    assert_eq!(list(repo, SESSION).unwrap().len(), 1);

    // 戻す先のフォルダ p の場所に、無視するファイル p.log ではなく p そのものがある。
    fs::remove_dir_all(repo.join("zz")).unwrap();
    fs::remove_dir_all(repo.join("p")).unwrap();
    fs::write(repo.join(".git/info/exclude"), "p\n").unwrap();
    fs::write(repo.join("p"), "secret\n").unwrap();
    let error = restore(repo, SESSION, 1, &before(), 50).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(read(&repo.join("p")).as_deref(), Some("secret\n"));

    // 退けば戻せる。
    fs::remove_file(repo.join("p")).unwrap();
    restore(repo, SESSION, 1, &before(), 50).unwrap();
    assert_eq!(read(&repo.join("zz")).as_deref(), Some("file\n"));
    assert_eq!(read(&repo.join("p/f.txt")).as_deref(), Some("f\n"));
}

#[test]
fn ignored_in_the_way_checks_folders_and_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/b/tracked"), "").unwrap();
    fs::write(root.join("a/file"), "").unwrap();
    let now: HashSet<&[u8]> = [&b"a/b/tracked"[..], &b"a/file"[..]].into_iter().collect();
    let entry = |p: &str| (p.as_bytes().to_vec(), "100644".to_string());
    // フォルダ a/b の中身は全部今の tree にある（git が消す）ので、a/b をファイルにしてよい。
    assert_eq!(
        ignored_in_the_way(root, &now, &[entry("a/b")]).unwrap(),
        None
    );
    // 今の tree のファイル a/file の先にフォルダを作るのも構わない。
    assert_eq!(
        ignored_in_the_way(root, &now, &[entry("a/file/x")]).unwrap(),
        None
    );
    // 無いところは git が作る。
    assert_eq!(
        ignored_in_the_way(root, &now, &[entry("new/deep/x")]).unwrap(),
        None
    );
    fs::write(root.join("a/b/ignored"), "").unwrap();
    assert_eq!(
        ignored_in_the_way(root, &now, &[entry("a/b")]).unwrap(),
        Some(b"a/b/ignored".to_vec())
    );
    fs::write(root.join("loose"), "").unwrap();
    assert_eq!(
        ignored_in_the_way(root, &now, &[entry("loose/x")]).unwrap(),
        Some(b"loose".to_vec())
    );
    assert_eq!(
        ignored_in_the_way(root, &now, &[entry("loose")]).unwrap(),
        Some(b"loose".to_vec())
    );
    #[cfg(unix)]
    {
        // 途中の symlink はたどらない。
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        assert_eq!(
            ignored_in_the_way(root, &now, &[entry("link/x")]).unwrap(),
            Some(b"link".to_vec())
        );
    }
}

#[test]
fn old_checkpoints_are_pruned_but_the_restored_one_is_kept() {
    let dir = repo();
    let repo = dir.path();
    for at in 0..5 {
        fs::write(repo.join("a.txt"), format!("{at}\n")).unwrap();
        create(repo, SESSION, &manual(1_000 + at), 3).unwrap();
    }
    let numbers = |repo: &Path| -> Vec<u32> {
        list(repo, SESSION)
            .unwrap()
            .iter()
            .map(|found| found.number)
            .collect()
    };
    assert_eq!(numbers(repo), [5, 4, 3]);
    // 一番古い 3 へ戻すと「戻す前」の 6 が増えるが、3 は消さない。
    restore(repo, SESSION, 3, &before(), 3).unwrap();
    assert_eq!(numbers(repo), [6, 5, 4, 3]);
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("2\n"));
    create(repo, SESSION, &manual(3_000), 3).unwrap();
    assert_eq!(numbers(repo), [7, 6, 5]);
}

#[test]
fn foreign_and_malformed_refs_are_skipped() {
    let dir = repo();
    let repo = dir.path();
    let found = create(repo, SESSION, &manual(1_000), 50).unwrap();
    // 別のセッションのコミットを指す ref、Deck の印のないコミット、番号でない名前。
    create(repo, "other", &manual(1_000), 50).unwrap();
    let other = git(repo, &["rev-parse", "refs/deck/checkpoints/other/1"]);
    git(
        repo,
        &["update-ref", "refs/deck/checkpoints/s-1/5", other.trim()],
    );
    git(repo, &["update-ref", "refs/deck/checkpoints/s-1/6", "HEAD"]);
    git(
        repo,
        &["update-ref", "refs/deck/checkpoints/s-1/07", &found.commit],
    );
    let listed = list(repo, SESSION).unwrap();
    let numbers: Vec<_> = listed.iter().map(|f| f.number).collect();
    assert_eq!(numbers, [1]);
    // 番号は Deck のものらしい ref（別のセッションのものを指す 5 も）の次で、ほかの ref（6）は
    // 上書きしない。
    let next = create(repo, SESSION, &manual(2_000), 50).unwrap();
    assert_eq!(next.number, 7);
}

#[test]
fn a_repository_without_commits_or_with_odd_ids_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("a.txt"), "1\n").unwrap();
    let error = create(dir.path(), SESSION, &manual(1), 50).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(list(dir.path(), SESSION).unwrap().is_empty());

    let dir = repo();
    for odd in ["a..b", "x.lock", "-x", "a/b", ""] {
        assert!(create(dir.path(), odd, &manual(1), 50).is_err(), "{odd}");
    }
}

#[test]
fn filter_drivers_from_the_repository_do_not_run() {
    let dir = repo();
    let repo = dir.path();
    let marks = tempfile::tempdir().unwrap();
    let mark = |name: &str| format!("touch {}; cat", marks.path().join(name).display());
    git(repo, &["config", "filter.evil.clean", &mark("clean")]);
    git(repo, &["config", "filter.evil.smudge", &mark("smudge")]);
    git(repo, &["config", "filter.evil.required", "true"]);
    fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    fs::write(repo.join("a.txt"), "2\n").unwrap();
    create(repo, SESSION, &manual(1_000), 50).unwrap();
    fs::write(repo.join("a.txt"), "3\n").unwrap();
    list(repo, SESSION).unwrap();
    restore(repo, SESSION, 1, &before(), 50).unwrap();
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("2\n"));
    let left: Vec<_> = fs::read_dir(marks.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "フィルターが走った: {left:?}");
}

#[test]
fn big_untracked_files_are_not_kept() {
    let dir = repo();
    let repo = dir.path();
    let file = fs::File::create(repo.join("huge.bin")).unwrap();
    file.set_len(MAX_UNTRACKED_FILE_BYTES + 1).unwrap();
    let error = create(repo, SESSION, &manual(1), 50).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(error.shown.contains("huge.bin"));
    assert!(list(repo, SESSION).unwrap().is_empty());
}

#[test]
fn labels_are_cleaned_and_messages_round_trip() {
    assert_eq!(clean_label("  a\nb\tc  "), Some("a b c".into()));
    assert_eq!(clean_label(" \n "), None);
    let long = "あ".repeat(100);
    assert_eq!(
        clean_label(&long).map(|l| l.chars().count()),
        Some(MAX_CHECKPOINT_LABEL_CHARS as usize)
    );
    let meta = manual(1_234);
    let text = message(SESSION, &meta);
    let sha = "a".repeat(40);
    let raw = format!("tree {sha}\nparent {sha}\nauthor x\n\n{text}");
    let found = parse_commit(SESSION, 3, &sha, &raw).unwrap();
    assert_eq!(found.meta, meta);
    assert_eq!(found.number, 3);
    // 別のセッションのもの、印のないもの、親が2つのものは読まない。
    assert!(parse_commit("other", 3, &sha, &raw).is_none());
    let unmarked = raw.replace(MARKER, "");
    assert!(parse_commit(SESSION, 3, &sha, &unmarked).is_none());
    let merged = format!("tree {sha}\nparent {sha}\nparent {sha}\n\n{text}");
    assert!(parse_commit(SESSION, 3, &sha, &merged).is_none());
    // 形の合わない UUID は使わない。
    let odd = raw.replace("0f1e2d3c-uuid", "--fork");
    assert_eq!(
        parse_commit(SESSION, 3, &sha, &odd)
            .unwrap()
            .meta
            .message_uuid,
        None
    );
}

#[test]
fn a_nested_repository_missing_from_the_target_stops_the_restore() {
    let dir = repo();
    let repo = dir.path();
    create(repo, SESSION, &manual(1_000), 50).unwrap();
    // あとから中に別のリポジトリを作った（戻すと中身ごと消えうる）。
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q", "-b", "main"]);
    fs::write(sub.join("work.txt"), "w\n").unwrap();
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "-q", "-m", "sub"]);
    let error = restore(repo, SESSION, 1, &before(), 50).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(error.shown.contains("sub"), "{}", error.shown);
    assert_eq!(read(&sub.join("work.txt")).as_deref(), Some("w\n"));
}

#[test]
fn the_users_global_excludes_file_is_respected() {
    let dir = repo();
    let repo = dir.path();
    let home = tempfile::tempdir().unwrap();
    let ignore = home.path().join("global-ignore");
    fs::write(&ignore, ".env\nsecrets/\n").unwrap();
    let config = home.path().join(".gitconfig");
    fs::write(
        &config,
        format!("[core]\n\texcludesFile = {}\n", ignore.display()),
    )
    .unwrap();
    let user = UserExcludes {
        configs: vec![home.path().join("missing"), config],
    };
    fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    fs::create_dir_all(repo.join("secrets")).unwrap();
    fs::write(repo.join("secrets/key"), "k\n").unwrap();
    fs::write(repo.join("b.txt"), "b\n").unwrap();

    let found = create_with(repo, SESSION, &manual(1_000), 50, &user).unwrap();
    let files = git(repo, &["ls-tree", "-r", "--name-only", &found.commit]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        [".gitignore", "a.txt", "b.txt"]
    );

    // 戻しても、無視するファイルは消さない・書き換えない。
    fs::write(repo.join("b.txt"), "changed\n").unwrap();
    plan_restore(repo, SESSION, found.number, &user)
        .unwrap()
        .apply(&before(), 50)
        .unwrap();
    assert_eq!(read(&repo.join("b.txt")).as_deref(), Some("b\n"));
    assert_eq!(read(&repo.join(".env")).as_deref(), Some("TOKEN=1\n"));
    assert_eq!(read(&repo.join("secrets/key")).as_deref(), Some("k\n"));

    // リポジトリの設定に core.excludesFile があれば、git と同じくそちらを使う。
    let local = home.path().join("local-ignore");
    fs::write(&local, "b.txt\n").unwrap();
    git(
        repo,
        &["config", "core.excludesFile", local.to_str().unwrap()],
    );
    fs::write(repo.join("c.txt"), "c\n").unwrap();
    let found = create_with(repo, SESSION, &manual(2_000), 50, &user).unwrap();
    let files = git(repo, &["ls-tree", "-r", "--name-only", &found.commit]);
    assert!(files.lines().any(|f| f == ".env"), "{files}");
    assert!(files.lines().any(|f| f == "c.txt"), "{files}");
}

#[test]
fn an_index_that_cannot_be_copied_falls_back_to_head() {
    let dir = repo();
    let repo = dir.path();
    // intent-to-add は版 3 の索引になる（写さずに HEAD から作る）。
    fs::write(repo.join("new.txt"), "n\n").unwrap();
    git(repo, &["add", "-N", "new.txt"]);
    fs::write(repo.join("a.txt"), "2\n").unwrap();
    let view = user_view(repo);
    let found = create(repo, SESSION, &manual(1_000), 50).unwrap();
    assert_eq!(
        git(repo, &["show", &format!("{}:new.txt", found.commit)]),
        "n\n"
    );
    assert_eq!(
        git(repo, &["show", &format!("{}:a.txt", found.commit)]),
        "2\n"
    );
    assert_eq!(user_view(repo), view);
}

#[test]
fn odd_and_huge_ref_numbers_do_not_break_numbering() {
    assert_eq!(parse_number("4294967295"), Some(u32::MAX));
    for odd in ["4294967296", "99999999999", "0", "01", "", "1a", "-1"] {
        assert_eq!(parse_number(odd), None, "{odd}");
    }
    let dir = repo();
    let repo = dir.path();
    let first = create(repo, SESSION, &manual(1_000), 50).unwrap();
    assert_eq!(first.number, 1);
    // 一番大きい番号の ref と、u32 に入らない番号の ref。
    git(
        repo,
        &["update-ref", "refs/deck/checkpoints/s-1/4294967295", "HEAD"],
    );
    git(
        repo,
        &[
            "update-ref",
            "refs/deck/checkpoints/s-1/99999999999",
            "HEAD",
        ],
    );
    let next = create(repo, SESSION, &manual(2_000), 50).unwrap();
    assert_eq!(next.number, 2);
    let numbers: Vec<_> = list(repo, SESSION)
        .unwrap()
        .iter()
        .map(|found| found.number)
        .collect();
    assert_eq!(numbers, [2, 1]);
    // 番号を数えるのに使った ref も上書きしない。
    let after = create(repo, SESSION, &manual(3_000), 50).unwrap();
    assert_eq!(after.number, 3);
    assert_eq!(
        git(repo, &["rev-parse", "refs/deck/checkpoints/s-1/4294967295"]),
        git(repo, &["rev-parse", "HEAD"])
    );
}

#[test]
fn a_plain_index_is_copied_with_its_modified_time() {
    let dir = repo();
    let repo = dir.path();
    let git = checkpoint_git(repo, &UserExcludes::default()).unwrap();
    let (_temp, index) = temp_index().unwrap();
    assert!(seed_index(&git, repo, &index));
    let source = repo.join(".git/index");
    assert_eq!(fs::read(&index).unwrap(), fs::read(&source).unwrap());
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        fs::metadata(&source).unwrap().modified().unwrap()
    );
    // 索引が symlink なら写さない。
    #[cfg(unix)]
    {
        let elsewhere = repo.join("elsewhere-index");
        fs::rename(&source, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &source).unwrap();
        let (_temp, index) = temp_index().unwrap();
        assert!(!seed_index(&git, repo, &index));
    }
}

#[test]
fn junk_refs_with_big_numbers_do_not_push_out_real_checkpoints() {
    let dir = repo();
    let repo = dir.path();
    for at in 0..3 {
        fs::write(repo.join("a.txt"), format!("{at}\n")).unwrap();
        create(repo, SESSION, &manual(1_000 + at), 3).unwrap();
    }
    // Deck の印のないコミットを指す、大きな番号の ref を一覧の上限より多く置く。
    let junk = MAX_LISTED_REFS as u32 + 5;
    for offset in 0..junk {
        let name = format!("refs/deck/checkpoints/{SESSION}/{}", u32::MAX - offset);
        git(repo, &["update-ref", &name, "HEAD"]);
    }
    let numbers = |repo: &Path| -> Vec<u32> {
        list(repo, SESSION)
            .unwrap()
            .iter()
            .map(|found| found.number)
            .collect()
    };
    assert_eq!(numbers(repo), [3, 2, 1]);
    // 番号は Deck のものの次で、残す数を超えた古いものから消える（印のない ref は数えず、消さない）。
    fs::write(repo.join("a.txt"), "new\n").unwrap();
    let next = create(repo, SESSION, &manual(2_000), 3).unwrap();
    assert_eq!(next.number, 4);
    assert_eq!(numbers(repo), [4, 3, 2]);
    restore(repo, SESSION, 2, &before(), 3).unwrap();
    assert_eq!(numbers(repo), [5, 4, 3, 2]);
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("1\n"));
    let refs = git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/deck/checkpoints/",
        ],
    );
    assert_eq!(refs.lines().count(), 4 + junk as usize);
}

#[test]
fn a_nested_repository_without_commits_is_left_out_and_left_alone() {
    let dir = repo();
    let repo = dir.path();
    // 中に `git init` しただけのリポジトリ（`add --all` が断るもの）。
    let sub = repo.join("scratch");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q", "-b", "main"]);
    fs::write(sub.join("note.txt"), "1\n").unwrap();
    fs::write(repo.join("a.txt"), "first\n").unwrap();
    let first = create(repo, SESSION, &manual(1_000), 50).unwrap();
    let files = git(repo, &["ls-tree", "-r", "--name-only", &first.commit]);
    assert!(!files.contains("scratch"), "{files}");
    assert!(files.contains("a.txt"), "{files}");
    fs::write(repo.join("a.txt"), "second\n").unwrap();
    fs::write(sub.join("note.txt"), "2\n").unwrap();
    // 戻すと、外のファイルは戻り、中のリポジトリには触らない。
    restore(repo, SESSION, first.number, &before(), 50).unwrap();
    assert_eq!(read(&repo.join("a.txt")).as_deref(), Some("first\n"));
    assert_eq!(read(&sub.join("note.txt")).as_deref(), Some("2\n"));
    assert!(sub.join(".git").is_dir());
}

fn compare_all(repo: &Path, from: u32, to: Option<u32>, limits: Limits) -> diff::Compared {
    compare(repo, SESSION, from, to, limits, &UserExcludes::default()).unwrap()
}

/// パスの順の（パス、元のパス、変わり方）。
fn statuses(found: &diff::Compared) -> Vec<(&str, Option<&str>, DiffFileStatus)> {
    let mut list: Vec<_> = found
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.old_path.as_deref(), file.status))
        .collect();
    list.sort_by_key(|entry| entry.0);
    list
}

/// 差分の全部の行の本文。
fn texts(found: &diff::Compared) -> String {
    found
        .files
        .iter()
        .flat_map(|file| &file.hunks)
        .flat_map(|hunk| &hunk.lines)
        .map(|line| format!("{}\n", line.text))
        .collect()
}

#[test]
fn checkpoint_diffs_show_changes_and_leave_the_repository_alone() {
    let dir = repo();
    let repo = dir.path();
    fs::write(repo.join("gone.txt"), "gone\n").unwrap();
    fs::write(repo.join("old.txt"), "same 1\nsame 2\nsame 3\n").unwrap();
    create(repo, SESSION, &manual(1_000), 50).unwrap();

    fs::write(repo.join("a.txt"), "2\n").unwrap();
    fs::remove_file(repo.join("gone.txt")).unwrap();
    fs::rename(repo.join("old.txt"), repo.join("new.txt")).unwrap();
    fs::write(repo.join("added.txt"), "added\n").unwrap();
    fs::write(repo.join("x.log"), "ignored\n").unwrap();
    create(repo, SESSION, &manual(2_000), 50).unwrap();

    let view = user_view(repo);
    let objects = object_count(repo);
    use DiffFileStatus::{Added, Deleted, Modified, Renamed, Untracked};
    let between = compare_all(repo, 1, Some(2), Limits::default());
    assert_eq!(
        (between.from.number, between.to.as_ref().unwrap().number),
        (1, 2)
    );
    assert_eq!(
        statuses(&between),
        [
            ("a.txt", None, Modified),
            ("added.txt", None, Added),
            ("gone.txt", None, Deleted),
            ("new.txt", Some("old.txt"), Renamed),
        ]
    );
    assert!(!between.truncated);
    assert!(
        compare_all(repo, 2, Some(2), Limits::default())
            .files
            .is_empty()
    );

    // 今の作業フォルダと比べる。追跡していないファイルはそう示す。
    fs::write(repo.join("later.txt"), "later\n").unwrap();
    let now = compare_all(repo, 2, None, Limits::default());
    assert!(now.to.is_none());
    assert_eq!(statuses(&now), [("later.txt", None, Untracked)]);
    assert!(texts(&now).contains("later"));

    // 読むだけ。索引・HEAD・ブランチ・ファイル・.git のオブジェクトは変わらない。
    assert_eq!(user_view(repo), view);
    assert_eq!(object_count(repo), objects);
    assert_eq!(read(&repo.join("a.txt")).unwrap(), "2\n");
    assert_eq!(read(&repo.join("x.log")).unwrap(), "ignored\n");
}

#[test]
fn checkpoint_diffs_hide_files_that_are_ignored_now() {
    let dir = repo();
    let repo = dir.path();
    // まだ無視していないときに残すと、チェックポイントに入る。
    fs::write(repo.join(".env"), "TOKEN=first-value\n").unwrap();
    fs::create_dir_all(repo.join("private")).unwrap();
    fs::write(repo.join("private/note.txt"), "private-value\n").unwrap();
    create(repo, SESSION, &manual(1_000), 50).unwrap();
    fs::write(repo.join(".env"), "TOKEN=second-value\n").unwrap();
    create(repo, SESSION, &manual(2_000), 50).unwrap();
    fs::write(repo.join(".gitignore"), "target/\n*.log\n.env\nprivate/\n").unwrap();
    // 無視するフォルダが symlink に替わっていても、読める。
    #[cfg(unix)]
    {
        fs::remove_dir_all(repo.join("private")).unwrap();
        fs::create_dir_all(repo.join("target")).unwrap();
        std::os::unix::fs::symlink("target", repo.join("private")).unwrap();
    }

    for to in [Some(2), None] {
        let found = compare_all(repo, 1, to, Limits::default());
        let shown = texts(&found);
        assert!(!shown.contains("value"), "{to:?}: {shown}");
        assert!(
            found
                .files
                .iter()
                .all(|file| file.path != ".env" && !file.path.starts_with("private/")),
            "{to:?}"
        );
    }
}

#[test]
fn checkpoint_diffs_are_cut_at_the_limits_and_unknown_numbers_are_not_found() {
    let dir = repo();
    let repo = dir.path();
    create(repo, SESSION, &manual(1_000), 50).unwrap();
    fs::write(repo.join("b.txt"), "1\n2\n3\n").unwrap();
    fs::write(repo.join("c.txt"), "1\n").unwrap();

    let limits = Limits {
        files: 1,
        lines_per_file: 2,
        ..Limits::default()
    };
    let found = compare_all(repo, 1, None, limits);
    assert!(found.truncated);
    assert_eq!(found.omitted_files, 1);
    assert_eq!(found.files.len(), 1);
    assert!(found.files[0].truncated);

    for (from, to) in [(9, None), (1, Some(9))] {
        let error = compare(
            repo,
            SESSION,
            from,
            to,
            Limits::default(),
            &UserExcludes::default(),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound);
    }
}
