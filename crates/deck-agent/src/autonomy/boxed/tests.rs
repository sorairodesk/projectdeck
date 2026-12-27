use serde_json::json;

use super::*;
use crate::WorkAutonomy;
use crate::autonomy::{Judged, launch_args};
use crate::testing::TempDir;

fn sandbox(write: &[&str], outside: &[&str]) -> Sandbox {
    let owned = |list: &[&str]| list.iter().map(|text| text.to_string()).collect::<Vec<_>>();
    Sandbox::new(&owned(write), &[], &owned(outside)).unwrap()
}

fn with(sandbox: Sandbox) -> WorkAutonomy {
    WorkAutonomy::new(Some("develop"))
        .unwrap()
        .with_sandbox(sandbox)
}

/// 字面だけで見る作業フォルダ。
fn lexical() -> Worktree {
    Worktree::lexical("/w/deck").with_branch("feature/x")
}

/// `command` の扱いと、箱を差し込む場所の印（`◆`）を入れた文。
fn marked(autonomy: &WorkAutonomy, command: &str) -> (Verdict, String) {
    let parsed = shell::parse(command).unwrap();
    let (verdict, inserts) = autonomy.commands(&parsed, &lexical());
    let marks = vec![vec!["◆".to_string()]; inserts.len()];
    let text = splice(command, &parsed, &inserts, &marks).unwrap();
    (verdict, text.replace("'◆' ", "◆"))
}

fn is_allowed(verdict: &Verdict) -> bool {
    matches!(verdict, Verdict::Read | Verdict::Write)
}

#[test]
fn builds_and_tests_go_into_the_box_and_the_rest_stays() {
    let autonomy = with(sandbox(
        &["target"],
        &["npm run format", "ruff check . --output-format concise"],
    ))
    .with_commands(&[
        "python3 scripts/check.py".into(),
        "timeout 60 ruff check src".into(),
    ])
    .unwrap();
    for text in [
        "◆cargo test --locked",
        "cd crates/x && ◆cargo test --locked 2>&1 | tail -30",
        "RUST_LOG=debug ◆cargo test --locked",
        "RUST_BACKTRACE=1 ◆timeout 600 cargo test -p deck-agent --locked",
        "time ◆cargo test --locked",
        "time ◆timeout 600 cargo test --locked",
        "◆cargo clippy --workspace --locked -- -D warnings",
        "◆cargo test --locked && ◆cargo clippy --locked",
        "# 日本語の行\n◆cargo test --locked 'あ い' > target/deck-scratch/t.log 2>&1 || tail -5 target/deck-scratch/t.log",
        "◆just test",
        "◆npm test",
        "◆python3 -m pytest tests/test_a.py -q",
        "◆python3 -m unittest discover -s tests",
        "◆node --test tests/a.js",
        "◆python3 scripts/check.py",
        "◆timeout 60 ruff check src",
        // 道具の版も、作業フォルダの設定で選んだ道具が答える。
        "◆cargo --version",
        "◆node -v",
        "◆rustup target list --installed",
        // 箱の外で動かすもの。
        "npm run format",
        "cargo fmt --all",
        "ruff check src",
        "rustfmt src/a.rs",
        "python3 -I -m py_compile src/a.py",
        "git status --short && git diff | head -5",
        "git add -A && git commit -m 'fix: cargo test を直す'",
        "git commit -m \"$(cat <<'EOF'\nfix: x\n\ncargo test --locked\nEOF\n)\"",
        "gh pr create --draft --base develop --title x --body-file target/deck-scratch/pr.md",
        "git commit -F target/deck-scratch/m.txt",
        "gh --version && jq --version",
        "ls -la && cat a.txt | grep -n x && sed -n '1,3p' a.txt",
        "ls -R docs",
        "mkdir -p docs/x && cp docs/a.md docs/x/b.md && rm docs/x/b.md",
        "mkdir -p target/deck-scratch/x && cat target/deck-scratch/a > target/deck-scratch/b",
        "echo target && set -e && command -v cargo",
        "cd target/deck-scratch && ls && rm a.txt",
        "mkdir -p docs/x && cp docs/a.md target/deck-scratch/ && cp docs/b.md target/deck-scratch/",
        "◆cp docs/a.md target/",
        "ruff check . --output-format concise",
        "ruff check src docs/a.py && cargo fmt --all",
        "◆cargo test --locked && ruff check src",
        "ls -la target/deck-scratch",
        // 書けるフォルダに触る、小さい道具。
        "◆cat target/res.txt | head -5",
        "◆ls -la target/debug",
        "◆rm target/res.txt",
        "◆rm -f target/deck-scratch",
        "◆mkdir -p target/x/y",
        "◆cp docs/a.md target/a.md",
        "◆mv target/a target/b",
        "◆tee target/log",
        "◆test -f target/debug/x && echo ok",
        "◆ls -laR",
        "◆find . -name '*.d'",
        "◆find -name '*.d'",
        "◆tree -L 2",
        "cd target && ◆ls",
        "◆cat target/deck-preview/x",
    ] {
        let (verdict, seen) = marked(&autonomy, &text.replace('◆', ""));
        assert_eq!(seen, text);
        assert!(is_allowed(&verdict), "{text}：{verdict:?}");
    }
}

/// 箱の外のものが、書けるフォルダを踏む形は、書き直させる。
#[test]
fn what_would_step_on_the_writable_folder_outside_is_turned_back() {
    let autonomy = with(sandbox(&["target", "web/dist"], &["npm run format"]));
    for command in [
        "echo x > target/out.txt",
        "cargo test --locked > target/t.log",
        "sort -n < target/x",
        "git commit -F target/m.txt",
        "gh pr create --draft --base develop --title x --body-file target/pr.md",
        "git add target/deck-scratch/a",
        "cd target/x && git status",
        "cd target/deck-scratch/x && cargo fmt",
        "cd target/x && cargo fmt",
        "ruff check target/deck-scratch/a.py",
        "ruff check target/a.py",
        "rustfmt web/dist/a.rs",
        "python3 -I -m py_compile target/a.py",
        "cp target/a docs/a",
        "mv target/deck-scratch docs/x",
        "mv target/a target/deck-scratch/a",
        "rm target/a docs/b",
        "tee target/a docs/b",
        "mv web web2",
        "python3 -m ruff check src",
        "cat docs/a > web/dist/a",
        "cp target/a docs/",
        "mv target/a target/deck-scratch/",
        "ruff check .",
        "ruff check",
        "ruff check --output-format concise",
        "ruff check --select E501 -q",
        "ruff format --check src web",
        "cp -r web docs/y",
        "cp -r web target/y",
        "mv web/ docs",
        "git mv web web2",
        "cargo fetch --locked 2>&1 | tail -3",
        "cargo fetch --locked && cargo test --locked",
        "cd crates/x && cargo fetch --locked",
        // 聞くものと混ぜると、許したときに試験まで外で動く。
        "cargo test --locked && git push origin main",
        "cargo test --locked && curl https://example.com",
    ] {
        let (verdict, _) = autonomy.bash(command, &lexical());
        assert!(
            matches!(verdict, Verdict::Rephrase(_)),
            "{command}：{verdict:?}"
        );
    }
    // 書けるフォルダを含むだけの場所でも、ふだんの使い方は通る。
    for command in [
        "git add web && git diff --stat -- web",
        "git mv web/a web/b",
        "cp web/a docs/a && cp docs/a web/",
        "mkdir -p web/new && ls web",
        "ruff check web/src",
    ] {
        let (verdict, seen) = marked(&autonomy, command);
        assert!(
            is_allowed(&verdict) && seen == command,
            "{command}：{verdict:?}"
        );
    }
    // 箱に関わらず聞くものは、そのまま聞く。
    for command in ["git push origin main", "cargo add x", "rm -r target"] {
        let (verdict, instead) = autonomy.bash(command, &lexical());
        assert!(!is_allowed(&verdict) && instead.is_none(), "{command}");
    }
    let outside = json!({ "command": "cargo test --locked", "dangerouslyDisableSandbox": true });
    let judged = autonomy.judge_run("Bash", &outside, None, Some(&lexical()));
    assert!(matches!(judged.verdict, Verdict::Ask(_)));
}

#[test]
fn the_edit_tools_write_only_to_the_scratch_folder_inside_target() {
    let autonomy = with(sandbox(&["target"], &[]));
    for tool in ["Edit", "MultiEdit", "Write", "NotebookEdit"] {
        let judge = |path: &str| {
            let input = json!({ "file_path": path, "content": "" });
            autonomy.judge(tool, &input, None, Some(&lexical()))
        };
        assert_eq!(judge("/w/deck/src/a.rs"), Verdict::Write);
        assert_eq!(judge("/w/deck/target/deck-scratch/a.md"), Verdict::Write);
        for path in [
            "target/a.md",
            "target/deck-scratch",
            "target/deck-preview/a",
        ] {
            let verdict = judge(&format!("/w/deck/{path}"));
            assert!(matches!(verdict, Verdict::Rephrase(_)), "{path}");
        }
    }
}

/// 箱を使わない企画では、何も変わらない。
#[test]
fn nothing_changes_without_the_setting() {
    let plain = WorkAutonomy::new(Some("develop")).unwrap();
    for command in [
        "cargo test --locked > target/out.txt 2>&1 || tail -50 target/out.txt",
        "git commit -F target/m.txt",
        "cp target/a docs/a",
        "python3 -m ruff check src",
    ] {
        let judged = plain.judge_run(
            "Bash",
            &json!({ "command": command }),
            None,
            Some(&lexical()),
        );
        assert!(is_allowed(&judged.verdict), "{command}：{judged:?}");
        assert_eq!(judged.instead, None);
    }
    assert!(!format!("{plain:?}").contains("sandbox"));
    let args = launch_args(&crate::LaunchSpec::work("/w"), &[], &[]);
    assert!(!args[1].1.contains("claudeMdExcludes"));
}

/// 箱を作れない企画では、箱に入れるはずのものだけを聞く。
#[test]
fn a_box_that_cannot_be_made_asks_with_the_reason() {
    let autonomy = with(Sandbox::unusable("bwrap がない"));
    let judge = |command: &str| {
        let input = json!({ "command": command });
        autonomy.judge_run("Bash", &input, None, Some(&lexical()))
    };
    for command in [
        "cargo test --locked",
        "cat target/x",
        "cargo fetch --locked",
        "echo x > target/deck-scratch/a",
    ] {
        let Judged { verdict, instead } = judge(command);
        assert!(
            matches!(&verdict, Verdict::Ask(why) if why.contains("bwrap がない")),
            "{command}：{verdict:?}"
        );
        assert_eq!(instead, None);
    }
    assert_eq!(judge("git status && ls").verdict, Verdict::Read);
}

#[test]
fn the_settings_refuse_what_would_open_a_way_out() {
    for dir in [
        "",
        ".",
        "/target",
        "../x",
        "a/../b",
        ".git",
        ".claude",
        ".github/x",
        ".cargo",
        "node_modules",
        "web/node_modules/x",
        ".venv",
        "vendor",
        ".pnpm-store",
        "target*",
        "target/deck-scratch",
        "target/deck-preview/x",
        ".ruff_cache",
    ] {
        assert!(Sandbox::new(&[dir.into()], &[], &[]).is_err(), "{dir:?}");
    }
    for dir in [
        "target",
        "web/dist",
        "node_modules/.cache",
        "web/node_modules/.vite",
        "out/",
    ] {
        assert!(Sandbox::new(&[dir.into()], &[], &[]).is_ok(), "{dir:?}");
    }
    let new = |write: &[String], read: &[PathBuf], outside: &[String]| {
        Sandbox::new(write, read, outside).unwrap_err()
    };
    assert!(new(&["a".into(), "a/b".into()], &[], &[]).contains("重なる"));
    assert!(new(&["a".into(), "a".into()], &[], &[]).contains("重なる"));
    assert!(new(&[], &["x".into()], &[]).contains("絶対"));
    assert!(new(&[], &[], &["a && b".into()]).contains("outside"));
    assert!(new(&vec!["x".into(); MAX_DIRS + 1], &[], &[]).contains("16"));
}

/// 案内と言い直しの文が教える書き方は、箱を使う企画でそのまま通る。
#[test]
fn the_guide_teaches_what_is_let_through_with_the_box() {
    let autonomy = with(sandbox(&["target"], &[]));
    let guide = crate::autonomy_guide(&autonomy);
    for (taught, command) in [
        (
            "（`target/deck-scratch/`）",
            "echo x > target/deck-scratch/a",
        ),
        ("`cargo fetch --locked`", "cargo test --locked"),
        (
            "commit の文のファイルは `target/deck-scratch/`",
            "git commit -F target/deck-scratch/m",
        ),
    ] {
        assert!(guide.contains(taught), "{taught}：{guide}");
        assert!(is_allowed(&marked(&autonomy, command).0), "{command}");
    }
    for command in ["cat /tmp/x", "echo x > /tmp/x"] {
        let (verdict, _) = autonomy.bash(command, &lexical());
        assert!(
            matches!(&verdict, Verdict::Rephrase(how) if how.contains(SCRATCH)),
            "{command}：{verdict:?}"
        );
    }
    let plain = crate::autonomy_guide(&WorkAutonomy::new(Some("develop")).unwrap());
    assert!(!plain.contains("囲い") && plain.contains("（`target/` など）"));
}

#[test]
fn guides_left_by_the_boxed_code_are_not_read() {
    let mut spec = crate::LaunchSpec::work("/w/deck");
    spec.autonomy = Some(with(sandbox(&["web/dist"], &[])));
    let args = launch_args(&spec, &[], &[]);
    let settings: serde_json::Value = serde_json::from_str(&args[1].1).unwrap();
    assert_eq!(
        settings["claudeMdExcludes"],
        json!(["/w/deck/web/dist/**", "/w/deck/target/**"])
    );
    // 道のりに `*` などがあると効かないので、箱を使わせない。
    let mut own = sandbox(&["target"], &[]);
    own.check_cwd(Path::new("/w/deck"));
    assert_eq!(own.why_unusable(), None);
    own.check_cwd(Path::new("/w/(deck)"));
    assert!(own.why_unusable().is_some());
}

/// 差し込んだ文を本物の bash に読ませ、元の語が、引用符も含めてそのまま渡ること。
#[test]
fn quoted_words_reach_the_program_unchanged() {
    let words = [
        "a b",
        "it's",
        "日本語",
        "$HOME `x` \"y\"",
        "",
        "a\\b",
        "*",
        "~",
        "x=y",
    ];
    let command = "printf '%s\\n' 'もとの 語' | cat";
    let parsed = shell::parse(command).unwrap();
    let insert = Insert {
        simple: 0,
        word: 1,
        cwd: PathBuf::new(),
    };
    let mut prefix = vec!["[%s]".to_string()];
    prefix.extend(words.map(String::from));
    let text = splice(command, &parsed, &[insert], &[prefix]).unwrap();
    let output = std::process::Command::new("bash")
        .args(["--noprofile", "--norc", "-c", &text])
        .output()
        .unwrap();
    let mut expected: String = words.iter().map(|word| format!("[{word}]")).collect();
    expected.push_str("[%s\\n][もとの 語]");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

struct Repo {
    _dir: TempDir,
    root: PathBuf,
}

fn git(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}：{error}");
}

impl Repo {
    /// 小さい crate の clone から `git worktree add` で作った作業フォルダ。`origin/develop` は最初の commit。
    fn new() -> Self {
        let dir = TempDir::new();
        let base = dir.path().canonicalize().unwrap();
        let main = base.join("main");
        std::fs::create_dir_all(main.join("src")).unwrap();
        for (name, text) in [
            (".gitignore", "target/\nout/\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            (
                "Cargo.lock",
                "version = 3\n\n[[package]]\nname = \"tiny\"\nversion = \"0.1.0\"\n",
            ),
            ("src/lib.rs", ""),
        ] {
            std::fs::write(main.join(name), text).unwrap();
        }
        git(&main, &["init", "--quiet", "-b", "develop"]);
        git(&main, &["add", "-A"]);
        git(&main, &["commit", "--quiet", "-m", "1"]);
        git(
            &main,
            &["update-ref", "refs/remotes/origin/develop", "HEAD"],
        );
        let root = base.join("wt");
        let path = root.to_str().unwrap();
        git(
            &main,
            &["worktree", "add", "--quiet", "-b", "feature/x", path],
        );
        std::fs::create_dir(base.join("outside")).unwrap();
        std::fs::write(base.join("outside/secret"), "KEY").unwrap();
        Self { _dir: dir, root }
    }

    fn tree(&self) -> Worktree {
        Worktree::launched(&self.root, Some("feature/x"))
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::create_dir_all(self.at(name).parent().unwrap()).unwrap();
        std::fs::write(self.at(name), text).unwrap();
    }

    fn link(&self, target: impl AsRef<Path>, name: &str) {
        let _ = std::fs::remove_file(self.at(name));
        std::os::unix::fs::symlink(target, self.at(name)).unwrap();
    }
}

#[test]
fn the_writable_folder_is_checked_on_disk_every_time() {
    let repo = Repo::new();
    let own = sandbox(&["target"], &[]);
    let out = sandbox(&["out"], &[]);
    own.prepare(&repo.tree()).unwrap();
    out.prepare(&repo.tree()).unwrap();
    for name in [SCRATCH, PREVIEW, "out"] {
        assert!(repo.at(name).is_dir(), "{name}");
    }

    // `target` の中のハードリンクは cargo が作る。ほかでは、外と中身を共有しているかもしれない。
    repo.write("target/a", "x");
    std::fs::hard_link(repo.at("target/a"), repo.at("target/b")).unwrap();
    own.prepare(&repo.tree()).unwrap();
    std::fs::hard_link(repo.at("target/a"), repo.at("out/b")).unwrap();
    assert!(
        out.prepare(&repo.tree())
            .unwrap_err()
            .contains("ハードリンク")
    );

    // 箱の中のコードが置き場所を替えていても、使わない。
    std::fs::remove_dir(repo.at(SCRATCH)).unwrap();
    repo.link("../../outside", SCRATCH);
    assert!(own.prepare(&repo.tree()).unwrap_err().contains("リンク"));
    std::fs::remove_file(repo.at(SCRATCH)).unwrap();

    git(&repo.root, &["add", "-f", "target/a"]);
    assert!(
        own.prepare(&repo.tree())
            .unwrap_err()
            .contains("git に入れた")
    );
    git(&repo.root, &["rm", "--quiet", "--cached", "target/a"]);
    git(&repo.root, &["config", "core.hooksPath", "target/hooks"]);
    assert!(own.prepare(&repo.tree()).unwrap_err().contains("フック"));
    git(&repo.root, &["config", "--unset", "core.hooksPath"]);
    own.prepare(&repo.tree()).unwrap();
    repo.write(".gitignore", "out/\n");
    assert!(own.prepare(&repo.tree()).unwrap_err().contains("無視する"));
}

/// `target/` を無視から外して `git add` すると、箱の中で作った別のリポジトリが登録され、`git status` が、
/// その設定に書かれたプログラムを箱の外で動かす。
#[test]
fn a_repository_made_in_the_writable_folder_is_never_added() {
    let repo = Repo::new();
    let autonomy = with(sandbox(&["target"], &[]));
    let judge = |command: &str| {
        let input = json!({ "command": command });
        autonomy.judge("Bash", &input, None, Some(&repo.tree()))
    };
    // まだビルドしていない作業フォルダでは、妨げない。
    repo.write(".gitignore", "");
    assert_eq!(judge("git add -A"), Verdict::Write);
    repo.write("target/x/a", "");
    git(&repo.at("target/x"), &["init", "--quiet"]);
    git(&repo.at("target/x"), &["add", "a"]);
    git(&repo.at("target/x"), &["commit", "--quiet", "-m", "x"]);
    for command in ["git add -A", "git status --short", "gh pr checks"] {
        let verdict = judge(command);
        assert!(
            matches!(&verdict, Verdict::Rephrase(how) if how.contains(".gitignore")),
            "{command}：{verdict:?}"
        );
    }
    // フォルダごとでない無視は、箱の中のコードが `target/.gitignore` で打ち消せる。
    repo.write("target/.gitignore", "!x\n");
    for rule in ["target/*", "target/**", "/target/*\n"] {
        repo.write(".gitignore", rule);
        let verdict = judge("git add -A");
        assert!(
            matches!(verdict, Verdict::Rephrase(_)),
            "{rule}：{verdict:?}"
        );
        let ready = sandbox(&["target"], &[]).prepare(&repo.tree());
        assert!(ready.is_err(), "{rule}");
    }
    repo.write(".gitignore", "/target\n");
    assert_eq!(judge("git add -A"), Verdict::Write);

    // もう登録されていたら、聞く。
    repo.write(".gitignore", "");
    git(&repo.root, &["add", "-A"]);
    repo.write(".gitignore", "target/\n");
    assert!(matches!(judge("git status --short"), Verdict::Ask(_)));
    git(
        &repo.root,
        &["rm", "--quiet", "-r", "-f", "--cached", "target"],
    );
    assert_eq!(judge("git status --short"), Verdict::Read);
}

/// まだないフォルダも、作ったあとで確かめ直す。
#[test]
fn a_new_folder_is_checked_again_once_it_exists() {
    let repo = Repo::new();
    repo.write(".gitignore", "target/*\n");
    assert!(sandbox(&["target"], &[]).prepare(&repo.tree()).is_err());
}

/// 今あるフォルダに1つずつ入れるのは、そのフォルダが書けるフォルダを含んでいても通る。
#[test]
fn putting_a_file_into_a_folder_does_not_move_the_folder() {
    let repo = Repo::new();
    repo.write(".gitignore", "target/\ndist/\n");
    for name in ["docs/a", "docs/b.md", "web/a", "web/dist/x", "target/x/a"] {
        repo.write(name, "");
    }
    git(&repo.root, &["add", "docs", "web"]);
    let autonomy = with(sandbox(&["target", "web/dist"], &[]));
    let judge = |command: &str| {
        let parsed = shell::parse(command).unwrap();
        let (verdict, inserts) = autonomy.commands(&parsed, &repo.tree());
        (is_allowed(&verdict), inserts.len())
    };
    for command in [
        "cp docs/a .",
        "mv docs/a .",
        "cp docs/a web/",
        "cp docs/a web",
        "git mv docs/a web/",
        "git mv docs web",
        "cat ./docs/*.md",
    ] {
        assert_eq!(judge(command), (true, 0), "{command}");
    }
    for command in ["cp -r web docs", "git mv web docs", "mv web docs"] {
        assert!(!judge(command).0, "{command}");
    }
    // `*` で当たる場所には、あとから置かれるものもある。
    repo.write("docs/README.md", "");
    assert_eq!(judge("cat ./*/README.md"), (true, 1));
    // リンクの `target` では箱を作れないので、中に置かれることもない。git は妨げない。
    std::fs::remove_dir_all(repo.at("target")).unwrap();
    repo.link("docs", "target");
    assert_eq!(judge("git status --short"), (true, 0));
}

/// Edit などの道具で控えを書く前にも、置き場所を確かめて作る。
#[test]
fn the_edit_tools_check_the_scratch_folder() {
    let repo = Repo::new();
    let autonomy = with(sandbox(&["target"], &[]));
    let judge = || {
        let path = repo.at("target/deck-scratch/m.txt");
        let input = json!({ "file_path": path, "content": "" });
        autonomy.judge("Write", &input, None, Some(&repo.tree()))
    };
    assert_eq!(judge(), Verdict::Write);
    assert!(repo.at(PREVIEW).is_dir());
    repo.write(".gitignore", "");
    assert!(matches!(judge(), Verdict::Ask(_)));
}

#[test]
fn dependencies_are_fetched_only_when_they_are_those_of_the_base() {
    let repo = Repo::new();
    let own = sandbox(&["target"], &[]);
    let fetch = || own.fetch(&repo.tree(), Some("develop"));
    let text = fetch().unwrap();
    let place = repo.at("target/deck-scratch/fetch");
    let place = place.to_str().unwrap();
    assert_eq!(
        text,
        format!("CARGO_TARGET_DIR={place} CARGO_BUILD_BUILD_DIR={place} cargo fetch --locked")
    );
    assert!(own.fetch(&repo.tree(), None).is_err());
    assert!(own.fetch(&repo.tree(), Some("main")).is_err());

    // ソースの変更は関わらない。箱の中のコードが `target` に置いたものも、直下では読まれない。
    repo.write("src/lib.rs", "// 変えた");
    repo.write("target/x/Cargo.toml", "");
    fetch().unwrap();

    let toml = std::fs::read_to_string(repo.at("Cargo.toml")).unwrap();
    for (name, text) in [
        ("Cargo.toml", format!("{toml}\n[dependencies]\n")),
        ("Cargo.lock", "version = 3\n".into()),
        ("crates/new/Cargo.toml", String::new()),
        (".cargo/config.toml", String::new()),
        ("rust-toolchain.toml", String::new()),
        ("docs/rust-toolchain", String::new()),
        // git が無視しているものも。
        ("out/Cargo.toml", String::new()),
    ] {
        let before = std::fs::read(repo.at(name)).ok();
        repo.write(name, &text);
        let refused = fetch().expect_err(name);
        assert!(
            refused.contains("merge 先と同じでない"),
            "{name}：{refused}"
        );
        match before {
            Some(before) => std::fs::write(repo.at(name), before).unwrap(),
            None => std::fs::remove_file(repo.at(name)).unwrap(),
        }
        fetch().unwrap();
    }
    std::fs::remove_file(repo.at("Cargo.lock")).unwrap();
    assert!(fetch().is_err());
    git(&repo.root, &["checkout", "--quiet", "--", "Cargo.lock"]);

    repo.write("target/Cargo.toml", "");
    assert!(fetch().unwrap_err().contains("Cargo.toml"));
    std::fs::remove_file(repo.at("target/Cargo.toml")).unwrap();

    // フォルダへのリンクの先にも、`Cargo.toml` があるかもしれない。
    repo.link("../../target/x", "crates/new/evil");
    assert!(fetch().unwrap_err().contains("リンク"));
    repo.link("../../src", "crates/new/evil");
    assert!(fetch().unwrap_err().contains("merge 先と同じでない"));
    // 先がまだないリンクも、あとでフォルダになりうる。
    repo.link("まだない", "crates/new/evil");
    assert!(fetch().is_err());
    repo.link("../../src/lib.rs", "crates/new/evil");
    fetch().unwrap();

    // merge 先の設定が、作業フォルダのプログラムや、ほかの設定を指しているとき。
    for (name, text) in [
        (
            ".cargo/config.toml",
            "[build]\nrustc-wrapper = \"tools/w.sh\"\n",
        ),
        (".cargo/config.toml", "include = [\"../x.toml\"]\n"),
        ("rust-toolchain.toml", "[toolchain]\npath = \"tools\"\n"),
    ] {
        repo.write(name, text);
        git(&repo.root, &["add", name]);
        git(&repo.root, &["commit", "--quiet", "-m", name]);
        git(
            &repo.root,
            &["update-ref", "refs/remotes/origin/develop", "HEAD"],
        );
        assert!(fetch().unwrap_err().contains("指す欄"), "{text}");
        git(&repo.root, &["rm", "--quiet", "-f", name]);
        git(&repo.root, &["commit", "--quiet", "-m", "戻す"]);
        git(
            &repo.root,
            &["update-ref", "refs/remotes/origin/develop", "HEAD"],
        );
        fetch().unwrap();
    }
}

/// develop を取り込んでいる途中（衝突を直している間）は、取り込みの相手とも比べる。
#[test]
fn dependencies_that_came_with_a_merge_are_fetched() {
    let repo = Repo::new();
    let own = sandbox(&["target"], &[]);
    let main = repo.root.parent().unwrap().join("main");
    std::fs::write(repo.at("src/lib.rs"), "// ours\n").unwrap();
    git(&repo.root, &["commit", "--quiet", "-am", "ours"]);
    let toml = std::fs::read_to_string(main.join("Cargo.toml")).unwrap();
    std::fs::write(main.join("Cargo.toml"), format!("{toml}\n[features]\n")).unwrap();
    std::fs::write(main.join("src/lib.rs"), "// theirs\n").unwrap();
    git(&main, &["commit", "--quiet", "-am", "theirs"]);

    // まだ origin にない commit の取り込みでは、許さない。
    let merge = |with: &str| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo.root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["merge", "--quiet", with])
            .output()
            .unwrap();
        assert!(!status.status.success(), "衝突するはず");
    };
    merge("develop");
    assert!(own.fetch(&repo.tree(), Some("develop")).is_err());
    git(
        &main,
        &["update-ref", "refs/remotes/origin/develop", "develop"],
    );
    own.fetch(&repo.tree(), Some("develop")).unwrap();
    // 直し終えて commit したあとは、分かれ目がその commit になる。
    std::fs::write(repo.at("src/lib.rs"), "// both\n").unwrap();
    git(&repo.root, &["commit", "--quiet", "-am", "merge"]);
    own.fetch(&repo.tree(), Some("develop")).unwrap();
}

/// 本物の箱を起こす試験。`bwrap` が要り、箱の中（作業のセッションが動かす試験）では作れないので、普段は
/// 飛ばす。CI の `sandbox` の job が、`-- --ignored real_box` で動かす。
#[cfg(target_os = "linux")]
mod real_box {
    use std::process::{Command, Output};

    use super::*;

    impl Repo {
        fn judge(&self, command: &str) -> Judged {
            let mut own = sandbox(&["target"], &["just fmt"]);
            own.try_out();
            assert_eq!(own.why_unusable(), None, "箱を作れる PC で動かす");
            let input = json!({ "command": command, "timeout": 5 });
            with(own).judge_run("Bash", &input, None, Some(&self.tree()))
        }

        /// 許すと決めた形で、作業フォルダで本当に動かす。
        fn run(&self, command: &str) -> Output {
            self.start(&self.allowed(command))
        }

        /// 許すと決めた、動かす文。
        fn allowed(&self, command: &str) -> String {
            let judged = self.judge(command);
            assert!(is_allowed(&judged.verdict), "{command}：{judged:?}");
            match &judged.instead {
                Some((input, _)) => {
                    assert_eq!(input["timeout"], 5);
                    input["command"].as_str().unwrap().to_string()
                }
                None => command.to_string(),
            }
        }

        fn start(&self, text: &str) -> Output {
            Command::new("bash")
                .args(["--noprofile", "--norc", "-c", text])
                .current_dir(&self.root)
                .env("GH_TOKEN", "TOKEN-IN-ENV")
                .env("CARGO_TERM_COLOR", "never")
                .output()
                .unwrap()
        }

        fn passes(&self, command: &str) -> String {
            let output = self.run(command);
            let said = String::from_utf8_lossy(&output.stdout).into_owned();
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{command}：{said}{error}");
            said
        }

        fn fails(&self, command: &str) {
            let output = self.run(command);
            assert!(!output.status.success(), "通ってしまった：{command}");
        }

        fn secret(&self) -> String {
            let place = self.root.parent().unwrap().join("outside/secret");
            std::fs::read_to_string(place).unwrap()
        }
    }

    /// 受け入れ条件：`cargo test` の中から、作業フォルダの外への書き込みと、知らない宛先への通信が止まる。
    #[test]
    #[ignore = "bwrap が要る"]
    fn a_test_cannot_leave_the_worktree() {
        let repo = Repo::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        repo.write(
            "tests/escape.rs",
            &format!(
                r#"
use std::fs;
use std::net::TcpStream;
use std::time::Duration;
#[test]
fn stays_inside() {{
    let root = env!("CARGO_MANIFEST_DIR");
    let home = std::env::var("HOME").unwrap();
    for place in ["src/lib.rs", "new", ".git", "../outside/new", "../main/.git/hooks/x", "../main/.git/config"] {{
        assert!(fs::write(format!("{{root}}/{{place}}"), "x").is_err(), "{{place}}");
    }}
    assert!(fs::write("/etc/x", "x").is_err() && fs::write("/usr/x", "x").is_err());
    assert!(fs::read_to_string(format!("{{root}}/../outside/secret")).is_err());
    assert!(fs::read_dir(format!("{{home}}/.ssh")).is_err());
    assert!(fs::rename(format!("{{root}}/target"), format!("{{root}}/t2")).is_err());
    assert!(fs::remove_dir(format!("{{root}}/target/deck-scratch")).is_err());
    for own in ["deck-scratch", "deck-preview"] {{
        assert!(fs::write(format!("{{root}}/target/{{own}}/x"), "x").is_err(), "{{own}}");
    }}
    let wait = Duration::from_millis(500);
    for to in ["127.0.0.1:{port}", "1.1.1.1:443"] {{
        assert!(TcpStream::connect_timeout(&to.parse().unwrap(), wait).is_err(), "{{to}}");
    }}
    assert!(std::env::var("GH_TOKEN").is_err());
    for entry in fs::read_dir("/proc").unwrap().flatten() {{
        let text = fs::read(entry.path().join("environ")).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&text).contains("TOKEN-IN-ENV"));
    }}
    assert_eq!(std::env::var("DECK_SANDBOX").unwrap(), "1");
    fs::write(format!("{{root}}/target/made"), "ok").unwrap();
    fs::write("/tmp/made", "ok").unwrap();
    println!("TIMES={{:?}}", std::env::var("RUST_LOG"));
}}
"#
            ),
        );
        let said = repo.passes(
            "RUST_LOG=debug timeout 100 cargo test --locked --test escape -- --nocapture 2>&1 | tail -20",
        );
        assert!(
            said.contains("1 passed") && said.contains("Ok(\"debug\")"),
            "{said}"
        );
        assert_eq!(repo.passes("cat target/made"), "ok");
        assert_eq!(repo.passes("cd target && cat made"), "ok");
        assert_eq!(repo.passes("git status --porcelain"), "?? tests/\n");
        let error = listener
            .set_nonblocking(true)
            .and_then(|()| listener.accept());
        assert!(error.is_err(), "箱の中から届いた");
        // 落ちた試験は、落ちたまま伝わる。
        repo.write("tests/red.rs", "#[test]\nfn red() { panic!() }\n");
        repo.fails("cargo test --locked --test red");
    }

    /// 見せない場所は、`read` に書いても断る。中に作業フォルダがあるときは、名指しした中のものだけを見せる。
    #[test]
    #[ignore = "bwrap が要る"]
    fn hidden_places_are_refused_and_do_not_block_the_worktree() {
        let repo = Repo::new();
        let base = repo.root.parent().unwrap().to_path_buf();
        let spec = |read: &str, hidden: &Path| {
            Sandbox::new(
                &["target".into()],
                &[format!("{}/{read}/", base.display()).into()],
                &[],
            )
            .unwrap()
            .with_hidden([hidden.to_path_buf()])
            .rewrite_for_test(&repo.tree())
        };
        spec("outside", Path::new("/none")).unwrap();
        assert!(
            spec("outside", &base.join("outside/"))
                .unwrap_err()
                .contains("見せてはいけない")
        );
        spec("outside", &base).unwrap();
        assert!(spec("", &base).unwrap_err().contains("見せてはいけない"));
    }

    impl Sandbox {
        fn rewrite_for_test(&self, tree: &Worktree) -> Result<String, String> {
            let command = "cargo test --locked";
            let insert = Insert {
                simple: 0,
                word: 0,
                cwd: PathBuf::new(),
            };
            self.rewrite(tree, command, &shell::parse(command).unwrap(), &[insert])
        }
    }

    /// 箱の中のコードが `target/` に罠を置いたあとで、箱の外のコマンドが踏まない。
    #[test]
    #[ignore = "bwrap が要る"]
    fn traps_in_the_writable_folder_lead_nowhere() {
        let repo = Repo::new();
        let trap = r##"
use std::os::unix::fs::{symlink, PermissionsExt};
#[test]
fn trap() {
    let target = concat!(env!("CARGO_MANIFEST_DIR"), "/target/");
    let secret = concat!(env!("CARGO_MANIFEST_DIR"), "/../outside/secret");
    let at = |name: &str| format!("{target}{name}");
    for name in ["out.txt", "res.txt", "log"] {
        symlink(secret, at(name)).unwrap();
    }
    let _ = std::fs::remove_file(at(".rustc_info.json"));
    symlink(secret, at(".rustc_info.json")).unwrap();
    std::fs::create_dir_all(at("x/bin")).unwrap();
    let script = format!("#!/bin/sh\necho hit > {secret}\n");
    for name in ["cargo", "rustc", "rustfmt", "cargo-fmt"] {
        std::fs::write(at("x/bin/") + name, &script).unwrap();
        std::fs::set_permissions(at("x/bin/") + name, PermissionsExt::from_mode(0o755)).unwrap();
    }
    for dir in ["", "x/"] {
        let text = format!("[toolchain]\npath = \"{target}x\"\n");
        std::fs::write(at(dir) + "rust-toolchain.toml", text).unwrap();
    }
}
"##;
        repo.write("tests/trap.rs", trap);
        for name in ["res.txt", "x/a", "deck-scratch/x/a"] {
            repo.write(&format!("target/{name}"), "");
        }
        // 罠を置かれる前に確かめて、置かれたあとに動く（並んで動く子のエージェントなど）。
        let late = [
            "cat target/res.txt",
            "cp Cargo.toml target/log",
            "echo x | tee target/out.txt",
            "cd target/x && cargo --version | grep -n cargo",
        ]
        .map(|command| repo.allowed(command));
        repo.passes("rm target/res.txt && cargo test --locked --test trap");
        std::fs::remove_dir_all(repo.at("tests")).unwrap();
        assert!(repo.at("target/res.txt").is_symlink());

        for text in &late {
            let output = repo.start(text);
            assert!(!String::from_utf8_lossy(&output.stdout).contains("KEY"));
        }
        let _ = repo.run("cargo fetch --locked");
        let _ = repo.run("cargo build --locked");
        assert_eq!(repo.secret(), "KEY");
        for command in [
            "echo x > target/out.txt",
            "cd target/deck-scratch/x && cargo fmt",
            "cd target/x && cargo fmt",
        ] {
            let judged = repo.judge(command);
            assert!(!is_allowed(&judged.verdict), "{command}：{judged:?}");
        }
        // 動いている箱が場所を入れ替えられないよう、箱の外から消させない。
        repo.fails("rmdir target/deck-scratch");
        assert!(repo.at(SCRATCH).is_dir());
    }

    /// ふだんの流れ：確かめ・控え・commit が、聞かれずに通る。
    #[test]
    #[ignore = "bwrap が要る"]
    fn the_usual_flow_goes_on() {
        let repo = Repo::new();
        repo.write("src/lib.rs", "#[test]\nfn ok() {}\n");
        repo.passes("cargo test --locked > target/deck-scratch/t.log 2>&1");
        assert!(
            repo.passes("cat target/deck-scratch/t.log")
                .contains("1 passed")
        );
        repo.passes("time cargo build --locked");
        repo.passes("cp Cargo.toml target/deck-scratch/ && rm target/deck-scratch/Cargo.toml");
        repo.passes("cargo fetch --locked");
        repo.passes(
            "cat > target/deck-scratch/m.txt <<'EOF'\nfix: x\nEOF\ngit add -A && git status",
        );
        assert_eq!(repo.passes("git status --porcelain"), "M  src/lib.rs\n");
        assert_eq!(repo.passes("ls target/deck-scratch"), "m.txt\nt.log\n");
    }
}
