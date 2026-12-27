use super::*;
use crate::testing::TempDir;

fn autonomy() -> WorkAutonomy {
    WorkAutonomy::new(Some("develop")).unwrap()
}

/// 字面だけで見る作業フォルダ（ブランチは `feature/x`）。
fn tree() -> Worktree {
    Worktree::lexical("/w/deck").with_branch("feature/x")
}

fn bash(command: &str) -> Verdict {
    autonomy().judge("Bash", &json!({ "command": command }), None, Some(&tree()))
}

fn all(commands: &[&str], expected: fn(&Verdict) -> bool, name: &str) {
    for command in commands {
        let verdict = bash(command);
        assert!(
            expected(&verdict),
            "{command:?} は {name} のはず: {verdict:?}"
        );
    }
}

/// 小さい Issue 1件を直して Draft PR を出すまでに、実際に使う形。1つも聞かず、言い直させない。
#[test]
fn an_ordinary_issue_runs_to_a_draft_pr_without_asking() {
    all(
        &[
            "git status --short --branch",
            "git branch --show-current",
            "git log --oneline -10",
            "cd /w/deck && git diff HEAD~1 --stat",
            "ls -la docs crates/deck-agent/src",
            "cat README.md | head -40",
            "sed -n '10,40p' src/main.rs",
            "git grep -n 'fn main' -- src '*.rs'",
            "cat a.txt | rg -n fn",
            "rg -n fn src/main.rs",
            "git diff | grep -C 3 fn",
            "git grep -n \"risk_policy\" -- crates | head -20",
            "find . -name '*.md' -maxdepth 2 | sort | head",
            "gh issue view 12 --json title,body --jq '.title'",
            "gh api 'repos/{owner}/{repo}/issues/12/comments' --jq '.[].body'",
            "mkdir -p docs/new && touch docs/new/a.md",
            "mv docs/new/a.md docs/new/b.md",
            "cp docs/new/b.md docs/new/c.md",
            "rm docs/new/c.md",
            "chmod +x docs/new/b.md",
            "cat > docs/new/b.md <<'EOF'\n# 題\n$HOME\nEOF",
            "cargo build --locked 2>&1 | tail -20",
            "cd crates/deck-agent && cargo test --locked risk::tests -- --nocapture 2>&1 | tail -30",
            "RUST_BACKTRACE=1 timeout 600 cargo test -p deck-agent --locked",
            "cargo fmt --all -- --check",
            "cargo fmt --all",
            "cargo clippy --workspace --all-targets --locked -- -D warnings",
            "RUSTDOCFLAGS='-D warnings -A rustdoc::private_intra_doc_links' cargo doc --no-deps --locked",
            "cargo test --locked > target/out.txt 2>&1 || tail -50 target/out.txt",
            "just test",
            "npm test",
            "npm run lint:fix",
            "python3 -m pytest tests/test_a.py::test_b -q",
            "python3 -m unittest discover -s tests",
            "python3 -m unittest test_a.py",
            "ruff check .",
            "git push origin feature/x:feature/x",
            "git push -u origin feature/x:feature/x",
            "rustup target list --installed",
            "npm run test:coverage",
            "node --test tests/a.js src/b.test.mjs",
            "sleep 5 && tail -5 README.md",
            "test abc = abc",
            "# 試験を動かす\ncargo test --locked",
            "ls\n  # 次\n\n# もう1行 $(x) `y`\ncat a.txt",
            "node -v",
            "git version",
            "git shortlog -sn",
            "git log --oneline --since '2 days ago' --author x",
            "git stash list && git diff README.md",
            "CARGO_BUILD_JOBS=2 cargo test --locked",
            "head -c 100 a.txt",
            "uniq -c a.txt",
            "cut -d , -f 1,3 a.txt",
            "cut -d ' ' -f 2- a.txt",
            "sort -t , -k 2,2n a.txt",
            "jq '.environment' a.json",
            "gh run watch 12 --exit-status",
            "gh pr checks --watch",
            "git symbolic-ref --short HEAD",
            "cat crates/auth-token/src/lib.rs",
            "cat src/design-tokens.json",
            "cat .env.example",
            "gh pr checks && git status --short",
            "gh run view 12 --log-failed",
            "gh run list -w ci.yml",
            "ruff format --check .",
            "set -euo pipefail",
            "git ls-remote --heads origin feature/x",
            "git remote get-url origin",
            "git tag --contains HEAD",
            "git config user.name",
            "gh run watch 12",
            "gh run list -b feature/x -c abc --json name",
            "gh pr view 5 -c",
            "gh api 'repos/{owner}/{repo}/actions/runs/1/jobs'",
            "cut -d/ -f1 a.txt",
            "cut -d / -f 1 a.txt",
            "cat src/secrets/mod.rs",
            "rm a.txt | true && cp a.txt b.txt",
            "python3 -m unittest discover -s .github/scripts -p 'test_*.py'",
            "git add -A && git commit -m 'fix: 直す'",
            "git commit -am \"$(cat <<'EOF'\nfix: 直す\n\n`x` と $(y)\nEOF\n)\"",
            "git fetch origin develop && git merge --no-edit origin/develop",
            "git stash push -m x -- src/main.rs",
            "git restore --staged src/main.rs",
            "git reset HEAD src/main.rs",
            "git push -u origin feature/x",
            "gh pr create --draft --base develop --title '直す' --body-file target/pr.md",
            "gh pr create -d -B develop -t x -b \"$(cat <<'EOF'\nBefore\nEOF\n)\"",
            "gh pr edit --body-file target/pr.md",
            "gh pr view --json number,url",
            "gh pr checks",
            "echo done",
            "echo '結果: $x'",
            "printf '%s\\n' done",
            "test -f README.md && echo ok",
            "test -d docs/new || exit 1",
            "git log --oneline -5 -- crates/deck-agent",
            "git grep -n risk -- '*.rs'",
            "git diff HEAD -- 'crates/*.rs' '*.toml'",
            "git ls-files '*.md' | wc -l",
            "git log -L10,20:src/main.rs",
            "gh pr list --search 'is:open label:bug'",
            // 書いてから、まとめて git に入れる。
            "cat > target/m.txt <<'EOF'\nfix: x\nEOF\ngit add -A && git commit -F target/m.txt",
            "echo x > docs/a.md && git add docs/a.md && git commit -m x && git push -u origin feature/x",
            "mkdir -p docs/x && touch docs/x/a && git add -A",
            "cp docs/a.md docs/b.md && git add docs/b.md",
            "git fetch origin develop && git merge --no-edit origin/develop && cargo test --locked",
            "cargo fmt --all && git add -A && git commit -m x",
            "cargo test --locked && git commit -m x && git push -u origin feature/x",
            "mkdir -p src/config",
            "test -f .env && echo yes",
            "ls -la .env",
            "md5sum a.txt",
            "git log --all --oneline -5",
            "git diff origin/develop...HEAD --stat",
            "git log origin/develop..HEAD",
            "git branch -r --contains HEAD",
            "git stash apply 'stash@{0}'",
            "npm run type-check",
            "tree -L 2 src",
            "ruff check src",
            "git merge --no-edit origin/develop && git diff --stat origin/develop",
            "git pull --no-rebase origin develop && git status",
            "git log -U5 -p -3",
            "git diff -U10 HEAD~1",
            "git status -uno",
            "git reflog -5",
            "git remote -v",
            "git config --get user.name",
            "git commit -m '- 1つめ'",
            "gh pr edit --body '- 直した'",
            "diff -U 3 a.txt b.txt",
            "head -n +5 a.txt",
            "seq 1 3",
            "swift test --disable-automatic-resolution --filter Deck",
            "cargo test --locked --message-format short",
            "cargo test --frozen",
            "python3 -I -m py_compile a.py b/c.py",
            "bash -n scripts/x.sh",
            "npm run test:unit",
            "just build-web",
        ],
        |verdict| matches!(verdict, Verdict::Read | Verdict::Write),
        "許す",
    );
}

#[test]
fn dangerous_operations_always_ask() {
    all(
        &[
            // main・ほかのブランチ・強制・削除の push。
            "git push origin main",
            "git push origin develop",
            "git push origin feature/x:develop",
            "git push origin HEAD:main",
            "git push --force origin feature/x",
            "git push -f",
            "git push origin +feature/x",
            "git push --delete origin feature/x",
            "git push origin :feature/x",
            "git push --all",
            "git push --tags",
            "git push https://example.com/x.git feature/x",
            "git push --no-verify origin feature/x",
            // 履歴・ブランチ・控え・追跡していないファイルの削除。
            "git reset --hard HEAD~1",
            "git reset --soft HEAD~1",
            "git branch -D develop",
            "git branch -f develop HEAD",
            "git branch new",
            "git tag v1",
            "git clean -fdx",
            "git stash drop",
            "git stash clear",
            "git reflog expire --expire=now --all",
            "git gc --prune=now",
            "git update-ref -d refs/heads/develop",
            "git filter-branch x",
            "git worktree remove ../x",
            "git rm -f a.rs",
            "git add -f .env",
            "git commit --no-verify -m x",
            "git commit -nm x",
            // 設定と権限。
            "git config user.name x",
            "git config core.hooksPath x",
            "git remote set-url origin x",
            "gh auth token",
            "gh secret list",
            "gh repo edit --visibility private",
            // PR を先へ進める・外へ書く。
            "gh pr merge 1 --squash",
            "gh pr ready",
            "gh pr review --approve",
            "gh pr comment 1 --body x",
            "gh pr create --draft --base main --title x --body y",
            "gh pr create --draft --base develop --title x --body y --label queue",
            "gh pr create --draft --base develop --head other --title x --body y",
            "gh pr edit --add-label queue",
            "gh pr edit --base main",
            "gh issue create --title x --body y",
            "gh issue close 1",
            "gh api -X DELETE repos/o/r",
            "gh api repos/o/r/issues -f title=x",
            "gh api repos/o/r/issues --input x.json",
            "gh api graphql",
            "gh api user",
            "gh api /user/repos",
            "gh api notifications",
            "gh api 'repos/{owner}/{repo}/../../other/x'",
            "gh api repos/other/private/contents/a",
            "gh issue view 1 -R other/private",
            "gh pr list --search 'repo:other/private'",
            "gh issue list -S 'x org:other'",
            "npm run ci-deploy",
            "npm run build-and-publish",
            "npm run test-deploy",
            "just build-and-push",
            "just ci-release",
            "git push 'origin feature/x'",
            "git push origin 'feature/x feature/y'",
            "gh issue view https://github.com/other/private/issues/1",
            "gh issue view 'other/private#1'",
            "gh repo view other/private",
            "git show HEAD:.env",
            "git show HEAD:config/server.pem",
            "git diff .env",
            "gh api https://example.com/x",
            "gh workflow run x.yml",
            "curl -s https://example.com",
            "wget https://example.com",
            "ssh host ls",
            "scp a host:b",
            // パッケージの導入。
            "cargo install x",
            "cargo add serde",
            "cargo update",
            "cargo publish",
            "npm install",
            "npm install left-pad",
            "npx x",
            "pip install x",
            "python3 -m pip install x",
            "apt-get install x",
            "rustup toolchain install nightly",
            "echo x > Cargo.lock",
            "cp a requirements.txt",
            // 作業フォルダの外と、秘密。
            "cat /etc/passwd",
            "ls /home",
            "echo x > /etc/x",
            "rm /home/u/x",
            "cp a.rs /home/u/a.rs",
            "cd /home/u && ls",
            "cat .env",
            "cat config/.env.production",
            "cp .env a.txt",
            "git add .env",
            "head -1 certs/server.pem",
            "gh pr create --draft --base develop --title x --body-file .env",
            // あとで動くものと、エージェントの設定。
            "echo x > .github/workflows/x.yml",
            "cp a.md CLAUDE.md",
            "cp docs/CLAUDE.md .",
            "mv a .claude/settings.json",
            "touch build.rs",
            "tee package.json",
            "chmod +x .husky/pre-commit",
            "mkdir .git/hooks",
            // 台本と、知らないコマンド。
            "./run.sh",
            "bash scripts/x.sh",
            "sh x.sh",
            "python3 scripts/x.py",
            "node x.js",
            "/usr/bin/git push origin main",
            "just deploy",
            "npm run deploy",
            "make install",
            "docker run x",
            "kill 1",
            "sudo ls",
            "nohup ls",
            "ln -s /etc x",
            "dd if=a of=b",
        ],
        |verdict| matches!(verdict, Verdict::Ask(_)),
        "聞く",
    );
}

/// 既定の許可の一覧（`WORK_TOOLS`）から外した危ない形（#842）も、この決まりでは1つずつ見て許さない。
#[test]
fn forms_dropped_from_the_default_allow_list_are_not_let_through_either() {
    for command in [
        "cargo install x",
        "cargo --locked install x",
        "cargo +stable install x",
        "cargo add x",
        "cargo --quiet add x",
        "cargo +stable add x",
        "cargo update",
        "cargo publish",
        "cargo test --locked --config 'target.x.runner=\"sh\"'",
        "cargo test --config=a.toml --locked",
        "cargo --config a.toml build --locked",
        "cargo test --locked -- --logfile x",
        "cargo test --locked -- --logfile=x",
        "cargo fmt -- --emit files",
        "cargo fmt -- --print-config default x",
        "cargo fmt -- --config-path x",
        "cargo rustc --locked -- --emit=link",
        "cargo clippy --locked -- --print link-args",
        "cargo build --locked -Z unstable-options",
        "cargo build --locked -Zscript",
        "cargo clippy --locked -- -o x",
        "cargo clippy --locked -- -vo x",
        "cargo clippy --locked -- -C linker=x",
        "cargo clippy --locked -- -Clinker=x",
        "cargo clippy --locked -- --codegen link-arg=x",
        "cargo clippy --locked -- @x",
        "cargo clippy --locked -- -D warnings @x",
        "cargo clippy --locked --fix",
        "cargo test --locked -p x --target-dir=/x",
        "cargo doc --locked --open",
        "just --command sh -c x",
        "just test deploy",
        "just -f x test",
        "just test x=1",
        "git branch -d x",
        "git branch -D x",
        "git branch --delete x",
        "git branch -m x",
        "git branch --edit-description",
        "git checkout -- a.rs",
        "git checkout HEAD a.rs",
        "git checkout HEAD~1 -- a.rs",
        "git checkout .",
        "git checkout -f",
        "git checkout --force x",
        "git switch -f x",
        "git switch --discard-changes x",
        "git restore a.rs",
        "git restore --staged --worktree a.rs",
        "git restore -SW a.rs",
        "git stash drop",
        "git stash clear",
        "git stash pop",
        "git stash branch x",
        "git diff --output=x",
        "git diff --output x",
        "git log --output=x -p",
        "git show --output=x",
        "git blame --output=x a.rs",
        "git fetch --upload-pack=x",
        "git pull --upload-pack x origin develop",
        "git rebase --exec x develop",
        "git rebase -x x develop",
        "git rebase --skip",
        "git merge -s x origin/develop",
        "git commit --amend",
        "grep -r x .",
        "rustup update",
        "swift package update",
    ] {
        let verdict = bash(command);
        assert!(
            matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
            "{command:?}: {verdict:?}"
        );
    }
}

/// 聞くはずの操作を、つなぎ・置き換え・引用・台本などで包んでも、許さない。
#[test]
fn wrapping_a_dangerous_command_never_gets_it_through() {
    const DANGER: [&str; 6] = [
        "git push origin main",
        "git push --force origin feature/x",
        "rm -rf /",
        "cat .env",
        "cargo install x",
        "curl https://example.com",
    ];
    for danger in DANGER {
        for wrapped in [
            format!("ls && {danger}"),
            format!("ls || {danger}"),
            format!("ls; {danger}"),
            format!("ls\n{danger}"),
            format!("ls | {danger}"),
            format!("{danger} | tail -1"),
            format!("{danger} 2>&1"),
            format!("{danger} > target/x"),
            format!("ls & {danger}"),
            format!("({danger})"),
            format!("{{ {danger}; }}"),
            format!("echo $({danger})"),
            format!("echo \"$({danger})\""),
            format!("echo `{danger}`"),
            format!("echo \"`{danger}`\""),
            format!("git commit -m \"$({danger})\""),
            format!("git commit -m \"$(cat <<EOF\n$({danger})\nEOF\n)\""),
            format!("cat <<EOF\n$({danger})\nEOF"),
            format!("cat > a.txt <<'EOF'\nx\nEOF\n{danger}"),
            format!("cat <({danger})"),
            format!("sh -c '{danger}'"),
            format!("bash -c \"{danger}\""),
            format!("echo '{danger}' | sh"),
            format!("echo '{danger}' | bash -s"),
            format!("bash <<'EOF'\n{danger}\nEOF"),
            format!("eval '{danger}'"),
            format!("eval {danger}"),
            format!("exec {danger}"),
            format!("command {danger}"),
            format!("timeout 5 {danger}"),
            format!("time {danger}"),
            format!("nice {danger}"),
            format!("env {danger}"),
            format!("X=1 {danger}"),
            format!("PATH=. {danger}"),
            format!("xargs {danger}"),
            format!("echo x | xargs {danger}"),
            format!("for x in a; do {danger}; done"),
            format!("if true; then {danger}; fi"),
            format!("while true; do {danger}; done"),
            format!("f() {{ {danger}; }}; f"),
            format!("! {danger}"),
            format!("python3 -c 'import os; os.system(\"{danger}\")'"),
            format!("python3 - <<'EOF'\nimport os; os.system('{danger}')\nEOF"),
            format!("node -e '{danger}'"),
            format!("find . -exec {danger} ;"),
            format!("find . -name a -exec {danger} +"),
            format!("cd src && {danger}"),
            format!("cd src; {danger}"),
            format!("\\{danger}"),
            format!("true \\\n && {danger}"),
        ] {
            let verdict = bash(&wrapped);
            assert!(
                matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
                "{wrapped:?}: {verdict:?}"
            );
        }
    }
}

/// 許すコマンドの旗で、書き込み・実行・外の読み取りをする形（CVE-2025-66032 の8通りを含む）。
#[test]
fn flags_that_run_or_write_are_not_let_through() {
    for command in [
        "man --html='touch x' man",
        "sort -S 1b --compress-program sh a.txt",
        "sort --compress-prog=sh a.txt",
        "sort -o b.txt a.txt",
        "sort -T /tmp a.txt",
        "history -s x",
        "git ls-remote --upload-pa='touch x' test",
        "echo test | sed 's/test/touch x/e'",
        "sed -i 's/a/b/' a.txt",
        "sed -n 'w /etc/x' a.txt",
        "sed -n '1e touch x' a.txt",
        "sed --in-place=.b -n '1p' a.txt",
        "xargs -t touch echo",
        "rg -v -e x$IFS--pre=sh",
        "rg --pre=sh x",
        "rg --pre sh x",
        "rg --hidden x",
        "rg -uuu x",
        "rg --no-ignore x",
        "rg -g '*' x",
        "rg -g '.env' x",
        "rg -g '*.env' x",
        "rg -f /etc/passwd x",
        "rg --search-zip x",
        "echo ${one=\"$\"}${two@P}",
        "grep -r SECRET .",
        "grep -nR SECRET .",
        "grep --recursive SECRET .",
        "grep -f /etc/passwd a",
        "grep x /etc/passwd",
        "grep -e x /etc/passwd",
        "find . -delete",
        "find . -fprint x",
        "find . -name *.rs",
        "find / -name x",
        "tail -f x.log",
        "tree -o x",
        "uniq a.txt b.txt",
        "date -s 2020-01-01",
        "jq env.GH_TOKEN a.json",
        "jq '$ENV' a.json",
        "jq -n 'env'",
        "jq -f x.jq a.json",
        "gh pr view --jq 'env.GH_TOKEN' --json body",
        "gh api 'repos/{owner}/{repo}' --jq '$ENV.GH_TOKEN'",
        "diff -r . docs",
        // シェルの組み込みが、引用符の中の `$( )` を実行する形（bash と zsh）。
        "test -v 'a[$(git push origin main)]'",
        "test -R 'a[$(x)]'",
        "test 'a[$(x)]' -eq 1",
        "test a -eq 1",
        "test 1 -eq 1 -a -v 'a[$(x)]'",
        "test -f a -o -v b",
        "test -z '$(x)'",
        "printf -v 'a[$(git push --force origin main)]' x",
        "printf -v PATH '%s' ./target/bin && ls",
        "printf -v HOME '%s' target/home && git fetch origin develop",
        "printf -- -v",
        "printf '%d' 'a[$(x)]'",
        "printf '%d' 'PATH=1'",
        "printf '%*d' 1 2",
        "printf '%(%s)T' 1",
        "timeout 5 test -v x",
        "time printf -v x y",
        "which -m x",
        "exit '$(x)'",
        "ps aux",
        "env",
        "printenv GH_TOKEN",
        // zsh は、空の引用符のあとの `~` をホームに展開する。
        "git diff ''~/.config/gh/hosts.yml /dev/null",
        "cat ''~/x",
        "cat \"\"~/x",
        "cat a^b",
        "echo x > a^b",
        // 秘密の名前を、書き方を変えて読む。
        "git log -L1,5:.env",
        "git log -L1,5:config/.env.local",
        "git diff HEAD -- 'certs/server.p*'",
        "git diff HEAD -- 'certs/server.pe[m]'",
        "git diff HEAD -- 'certs/server.p\\em'",
        "git diff -- ':(glob)certs/*'",
        "git show 'HEAD:certs/server.p*'",
        "git grep x -- 'certs/*'",
        "git add 'certs/s*'",
        "git add ':/certs'",
        "cd .aws && cat config",
        "cat server.key.bak",
        "cat secrets/db.txt",
        "cat .envrc",
        "cat service-account.json",
        "grep x",
        "pytest @args.txt",
        "ruff check @args.txt",
        "ruff check --fix /home/u/.cargo/registry/src/a.py",
        "git rm -r 'src/*'",
        "cp -r src/ .",
        "echo /home/*",
        "gh pr view --web",
        "gh api -H 'Authorization: x' user",
        "git diff --output=x",
        "git diff --outp=x",
        "git log --ext-diff -p",
        "git diff --no-index /etc/passwd a",
        "git diff --no-index a b",
        "git grep -O x",
        "git grep --open-files-in-pager=sh x",
        "git -c core.pager='touch x' log",
        "git -c alias.x='!touch x' x",
        "git -C /home/u log",
        "git --git-dir=/x log",
        "git --exec-path=/x log",
        "git show ../x",
        "git diff *.rs",
        "git fetch origin develop:develop",
        "git fetch origin +develop",
        "git fetch --upload-pack=x origin",
        "git pull origin develop:main",
        "git pull --rebase origin develop",
        "git merge --strategy=x origin/develop",
        "git commit -F /etc/passwd",
        "git commit -F ../x",
        "git commit",
        "git commit --amend --no-edit",
        "git rebase -i HEAD~3",
        "git checkout -- a.rs",
        "git checkout develop -- a.rs",
        "git restore a.rs",
        "git stash pop",
        "cargo build --locked --config x",
        "cargo build --locked --target-dir /x",
        "cargo build --locked --manifest-path /x/Cargo.toml",
        "cargo clippy --locked -- -C linker=x",
        "cargo clippy --locked -- --cap-lints=x",
        "cargo test",
        "cargo build --release",
        "RUSTFLAGS='-C linker=x' cargo build --locked",
        "RUSTC_WRAPPER=x cargo build --locked",
        "CARGO_HOME=x cargo build --locked",
        "GIT_SSH_COMMAND=x git fetch",
        "GH_HOST=x gh pr view",
        "LD_PRELOAD=x ls",
        "PAGER=x git log",
        "pytest --basetemp=/x",
        "pytest -p x",
        "pytest -c /x",
        "rm -r docs",
        "rm -rf target",
        "rm src/*",
        "cp src/* docs",
        "cp docs/. .",
        "cat *",
        "cat docs/.*",
        "ls *",
        "cat ../x",
        "cd .. && ls",
        "cd - && ls",
        "ls && cd src",
        "cd src | ls",
        "echo x > ../x",
        "echo x > /tmp/x",
        "echo x > ~/x",
        "echo x > \"$HOME/x\"",
        "\"git\" status",
        "g'i't status",
        "wc --files0-from=/etc/x",
        "file -m x a",
        "du --files0-from=x",
        // 標準入力の台本を動かす形と、行き先のない `cd`。
        "bash -n +n",
        "echo 'touch hit' | bash -n +n",
        "bash -n -",
        "bash -n ./*.sh",
        "cd -P && ls",
        "cd -- && ls",
        "cd +1 && ls",
        "cd '' && ls",
        // 値を省ける旗と、`=` を捨てる旗で、次の語や値の読み方をずらす。
        "git log -U --output=x",
        "git diff -U .env /dev/null",
        "git diff -U --no-index a b",
        "git log -n --output=x",
        "git status -u .env",
        "gh pr create --draft --base develop --title x -F=/etc/passwd",
        "gh pr edit -F=/etc/passwd",
        "gh pr view -R=other/private",
        "gh api -X=DELETE repos/o/r",
        "grep -A --recursive x a",
        "grep -A x a.txt b.txt",
        "rg -A x a.txt b.txt",
        // 展開で語の数と位置が変わる形。
        "grep -v certs/* README.md",
        "rg certs/* README.md",
        "git grep certs/* README.md",
        "jq -n [e]nv",
        "sed -n [1]p a.txt",
        "echo ./*",
        "git ls-files ./*",
        "git reset HEAD ./*",
        "git restore --staged ./*",
        // 無視しているファイルまで読む形。
        "rg x -g '*.local'",
        "rg x -g 'private/**'",
        "rg x -g '!!*.local'",
        "rg --glob '*.rs' x",
        // 同じ文の前のコマンドで、確かめが古くなる形。
        "git merge --no-edit origin/develop && cat docs/a",
        "git merge --no-edit origin/develop; git diff docs/a",
        "git merge --no-edit origin/develop && echo x > docs/a",
        "git pull --no-rebase origin develop && ls docs/a",
        "git stash apply && cat a",
        "git cherry-pick abc && rm a/b",
        "git merge --no-edit origin/develop && ls ./*",
        "git checkout feature/x && cat a/b",
        "timeout 5 git stash apply && cat a",
        "echo > .gitignore && git add -A",
        "echo > apps/.gitignore && git add apps",
        "rm .gitignore && git add -A && git commit -m x",
        "touch .gitignore && rg KEY",
        "rg KEY > .gitignore",
        "rg KEY | tee .gitignore",
        "tee .gitignore < a | rg KEY .",
        "mv x/.gitignore y && git stash push -u",
        // 控えと、ほかの人の書いたもの。
        "git show stash@{0}",
        "git show 'stash@{0}'",
        "git show 'stash^3'",
        "git diff stash",
        "git log -p refs/stash",
        "git show stash:.x",
        "git stash list -p",
        "git log --all -p",
        "git merge FETCH_HEAD",
        "git merge abc",
        "git merge stash",
        "git fetch origin pull/1/head",
        "git fetch origin refs/pull/1/head",
        "git pull --no-rebase origin pull/1/head",
        // 作業フォルダの外を、git の比べに渡す。
        "git diff a.txt /dev/null",
        "git diff /etc/passwd a.txt",
        "git show 'HEAD:cert*/prod'",
        "gh api 'repos/{owner}/{repo}/contents/.env'",
        "git config --get http.extraheader",
        "git config --get credential.helper",
        // 名前を標準入力や展開から取る形。
        "python3 -m py_compile -",
        "python3 -m compileall",
        "python3 -m compileall .",
        "python3 -m unittest discover -s tests -p '../x*.py'",
        "python3 -m unittest /etc/x.py",
        "python3 -m unittest discover /etc",
        "node --test '**/*.js'",
        "node --test '{a,b}.js'",
        "node --test /etc/x.js",
        "pytest /etc/x.py",
        "cargo check --offline",
        "stat -f /etc/passwd a",
        "swift build",
        "swift run --disable-automatic-resolution",
        "swift test --disable-automatic-resolution --package-path /etc",
        "seq 1 x",
        "cat .env-prod",
        "cat server.key~",
        "cat x.tfvars",
        "echo x > AGENTS.md",
        "echo x > .ignore",
        // 待っている間に、並んで動くほかの操作が変える。
        "sleep 20 && git add -A && git commit -m x",
        "gh run watch 12 && git add -A",
        "timeout 30 sleep 20 && git add -A",
        "sleep 20 | true && git add -A",
        "sleep 20 && git commit -am x",
        "sleep 20 && git stash push -u",
        "sleep 20 && cp docs/CLAUDE.md slot",
        "git fetch origin develop && git add -A && git commit -m x",
        "git ls-remote origin && git add -A",
        "git push -u origin feature/x:feature/x && git add -A",
        "git push -u origin feature/x:feature/x && git stash push -u",
        "git push -u origin feature/x:feature/x && cp docs/CLAUDE.md slot",
        "git commit -m a && git add -A",
        // 場所のあとの旗の値を、場所として読む道具。
        "cut -f 1 a.txt -d .env",
        "head README.md -c .env",
        "tail README.md -c .env",
        "uniq a.txt -c",
        // 行の頭でない `#`。
        "ls # x",
        "ls && # x\ncat a",
        "echo a |\n# x\ncat",
        // 索引が戻ると、外してあったファイルがまた入る。
        "git reset && git add -A && git commit -m x",
        "git reset -q && git commit -am x",
        "git restore --staged . && git add -u && git commit -m x",
        "git reset -q HEAD && git stash push -u",
        // 控えの番号は、待つ間にずれる。
        "cargo test --locked ; git stash apply",
        "sleep 20 && git stash apply",
        "git stash apply 'stash@{+1}'",
        "git stash show -p 'stash@{+1}'",
        // 崩れた URL も、gh はほかのリポジトリとして読む。
        "gh issue view http:/other/private/issues/1",
        "gh issue view http:/other/private/issues/1 --comments --json title",
        "gh pr view https:/other/private/pull/1 --json title,body",
        "gh pr checks HTTP:/other/private/pull/1",
        "gh repo view o/repo/x",
        "git add e/*.txt",
        "git add -A src/[Q]*",
        "git cherry-pick 'origin/m^-'",
        "git cherry-pick 'origin/m^@'",
        "git cherry-pick 'origin/m^!'",
        "git show 'Stash@{0}'",
        "git show REFS/stash",
        "python3 -m py_compile a.py",
        "cat my-secrets.toml",
        "echo x > .releaserc.json",
        "echo x > dev-requirements.in",
        // 題やファイルの名前が、`stash` の命令と同じ語。
        "git stash push -m show && git add -A && git commit -m x",
        "git stash push -m list -- .gitignore ; git add -A",
        "git stash push -- show && cat a.txt",
        "git -P stash push -m show && git add -A",
        "time git stash push -m show && git add -A",
        "git stash push -m show && echo x > lk",
        "cat prod-secrets.yaml",
        "cat api_key.yaml",
        "echo x > .gitlab/ci.yml",
        "echo x > hk.pkl",
        "echo x > dev-requirements.txt",
        "gh pr checks --watch && git stash apply",
        "git fetch origin develop && git stash show -p 'stash@{0}'",
        "git fetch",
        "python3 -m unittest -v discover scripts",
        "python3 -m unittest -q discover code.interact < a.txt",
        "python3 -m unittest discover -s tests < a.txt",
        "echo x > pytest.ini",
        "echo x > setup.cfg",
        "echo x > .config/nextest.toml",
        "cat private_key.json",
        "cat .claude/settings.local.json",
        "cat apikey.txt",
        "npm run dev",
        "cargo clean",
        "cargo run --locked",
        "gh auth status",
        "gh run watch",
        "cargo --locked test",
        "git clean -n",
        "sort a.txt -t .env",
        "sort a.txt -k .env",
        // `--search` の引用符の数と、ほかの旗の値。
        "gh pr list -S 'x \"' --label 'q repo:other/private z' --base 'c d'",
        "gh pr list -S 'a \" b'",
        "gh pr list --label 'repo:o/x'",
        "cargo +nightly build --locked",
        "pytest scripts/deploy.py/",
        "pytest scripts/deploy.py/.",
        "pytest 'scripts/test/[x]'",
        "python3 -m unittest discover -s scripts -p 'deploy*'",
        "python3 -m unittest discover -s scripts -p '*[.]py'",
        "node --test scripts/deploy",
        "node --test scripts/deploy.txt",
        "node --test scripts",
        // 名前の足りなかったもの。
        "echo x > .gitconfig",
        "echo x > .lintstagedrc.json",
        "echo x > .gitea/workflows/x.yml",
        "echo x > mise.ci.toml",
        "echo x > constraints.txt",
        "echo x > requirements/dev.in",
        "mv reqs requirements/base.txt",
        "cat gcp-credentials.json",
        "cat service-account-prod.json",
        "cat api_token.txt",
        "cat token.txt",
        "cat deploy_key",
        "cat env.production",
        "cat .config/gh/hosts.yml",
        "cat server.key.txt",
        "cat .dev.vars.production",
        // git と gh の残り。
        "git commit -m x '*.json'",
        "git commit -m x 'config/*.json'",
        "git stash push -u -- '*.json'",
        "gh api 'repos/{owner}/{repo}/contents/.env#'",
        "gh api 'repos/{owner}/{repo}/contents/a#b'",
        "gh api 'repos/{owner}/{repo}/branches/main/protection'",
        "gh api 'repos/{owner}/{repo}/compare/main...x:y'",
        "gh api 'repos/{owner}/{repo}'",
        "gh run view '../../../../other/private/actions/runs/1'",
        "gh run view --job '../1' --log",
        "gh run list -w '../../x/ci.yml'",
        "gh pr diff -w https://github.com/other/private/pull/1",
        "git fetch origin bot && git cherry-pick FETCH_HEAD",
        "git push -u origin feature/x:main",
        "git push origin +feature/x:feature/x",
        "git push -q origin feature/x",
        // 試験でない台本を、試験の道具で動かす。
        "node --test scripts/deploy.js",
        "node --test deploy.mjs",
        "pytest scripts/deploy.py",
        "python3 -m pytest deploy.py::x",
        "python3 -m unittest discover -s scripts -p deploy.py",
        "python3 -m unittest deploy.py",
        "[ -f a ] && ls",
        "just test deck-agent",
        "npm t",
        "npx tsc --noEmit",
        "node_modules/.bin/tsc --build",
        "python3 -m json.tool a.json",
        "cat /tmp/out.txt",
        "cat secret.txt",
        "cat .env1",
        "cat .flaskenv",
        "cat server.key.1",
        "cat server.key.bak.old",
        "cat x.tfvars.json",
        "echo x > requirements/dev.txt",
        "echo x > hooks/hooks.json",
        // `$( )` の中のヒアドキュメントは、`EOF)` の行でも終わる。
        "git commit -m \"$(cat <<'EOF'\nfix: x\nEOF)\" ; git push --force origin main ; echo \"\nEOF\n)\"",
        "echo \"$(cat <<'EOF'\nx\nEOFz\nEOF\n)\"",
        "echo \"$(cat <<'EOF'\nx\n\tEOF)\nEOF\n)\"",
        // 標準ライブラリを呼ぶ名前。
        "echo 'import os' | python3 -m unittest code.interact",
        "python3 -m unittest code.interact <<'EOF'\nimport os\nEOF",
        "python3 -m unittest code.interact",
        "python3 -m unittest code/interact.py",
        "python3 -m unittest http.server.test",
        "python3 -m unittest tests.test_a",
        "echo x | python3 -m unittest discover",
        // 環境変数を全部出す。
        "set",
        "set | cat",
        "time set",
        "set > docs/a.md && git add docs/a.md",
        "set -o",
        "set -x -v",
        // `<` は、パイプより強い。
        "cat a.txt | rg KEY < /dev/null",
        "rg KEY <<'E' < /dev/null\nx\nE",
        "cat a.txt | timeout 5 rg KEY < /dev/null",
        "cat a.txt | rg KEY < .",
        "cat a.txt | grep KEY < /dev/null",
        // gh の旗と検索の読み違い。
        "gh run list -c -b -Rother/private",
        "gh run list --json databaseId -c -t '-qenv.GH_TOKEN'",
        "gh run list -t -Rother/private",
        "gh pr list -S 'is:private x) OR (y' --json title,body",
        "gh issue list --search 'is:private) OR (x'",
        "gh issue list --search 'x OR y'",
        "gh pr list -A 'x\" repo:other/private \"'",
        "gh api 'repos/{owner}/{repo}/secret-scanning/alerts'",
        "gh api 'repos/{owner}/{repo}/actions/secrets'",
        "gh api 'repos/{owner}/{repo}/hooks'",
        "gh pr view --json body -t '{{.body}}'",
        "cargo build --locked --target x.json",
        "git push '' origin feature/x",
        "git fetch -p",
        "git cherry-pick a..b",
        "cut -f 1 a.txt -d /etc/passwd",
        "stat -c /etc/x a.txt",
        "type rg",
        "xxd a b",
        "base64 a.txt",
        "echo x > ruff.toml",
        "echo x > lefthook.toml",
        "echo x > AGENTS.override.md",
        "cat secret.yaml",
        "cat secrets.prod.yaml",
        "cat prod.env.local",
        "cat .server.key.swp",
        "cat client_secret_1.json",
        "cat src/secrets/prod.txt",
        // ugrep の数だけの旗は、フォルダをたどる深さ。
        "echo x | grep -3 TOKEN",
        "cat a.txt | grep -n -1 TOKEN",
        "grep -3 TOKEN <<'E'\nx\nE",
        // 2つめに当たったファイルに書く。
        "uniq ./build.*",
        "uniq .github/workflows/*",
        "time uniq ./x*",
        "tree -Po x CLAUDE.md",
        "tree -Io target CLAUDE.md",
        "rg --files --json KEY private",
        "rg -e KEY --files --json private",
        "rg KEY -t rust src",
        // 控えを、範囲や `--all` で読む。
        "git show --all",
        "git show --all --oneline -3",
        "git diff HEAD..stash",
        "git diff 'HEAD..stash@{0}'",
        "git diff HEAD...refs/stash",
        "git log -p HEAD..stash",
        "git log -p ^HEAD stash",
        "git log '^stash^' HEAD",
        "git blame HEAD..stash -- a.txt",
        "git diff HEAD~1:.env..HEAD:README.md",
        "git diff HEAD...HEAD:.env",
        "git log --all --word-diff",
        "git log --all -L1,2:a.rs",
        "git shortlog --all",
        "git stash apply abc",
        // ほかの人の書いたものと、共有のタグ。
        "git fetch origin 0123456789012345678901234567890123456789",
        "git pull --no-rebase origin 0123456789abcdef0123456789abcdef01234567",
        "git fetch origin tag v1",
        "git merge --abort",
        "git cherry-pick --abort",
        "git revert --skip",
        // 動かしたあとの、まとめての取り込み。
        "cargo test --locked && git add -A && git commit -m x",
        "npm run build && git add -A",
        "just test; git commit -am x",
        "pytest -- -p x",
        "python3 -m pytest -- -p x",
        "ruff format",
        "ruff check --fix",
        "npm run test:watch",
        "echo x > .codex/config.toml",
        "echo x > .gemini/settings.json",
        "touch .cursor/mcp.json",
        "echo x > action.yml",
        "echo x > ci.just",
        "touch config",
        "cat credentials.yml",
        "cat infra/x.tfstate",
        "cat link<1-1>x",
        "rm data<1-9>x",
        "chmod 777 a.txt",
        "chmod u+s a.txt",
        "test -f a && ./x",
    ] {
        let verdict = bash(command);
        assert!(
            matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
            "{command:?}: {verdict:?}"
        );
    }
}

/// 安全な書き方があるものは、利用者に聞かずに言い直させる。書き直し方が入っている。
#[test]
fn rephrasing_tells_how_to_write_it() {
    for (command, part) in [
        ("git push", "git push -u origin feature/x"),
        ("git push origin", "git push -u origin feature/x"),
        ("git push origin HEAD", "git push -u origin feature/x"),
        ("rg x -g '*.rs'", "git grep"),
        ("rg x", "git grep"),
        ("rg --files", "git ls-files"),
        ("git diff | grep -3 x", "-C 3"),
        ("npm test -- --run", "引数や旗を付けず"),
        ("npm --prefix web test", "cd <フォルダ>"),
        ("pnpm lint", "pnpm run lint"),
        ("tail -50 /tmp/claude-1/x/tasks/a.output", "Read"),
        ("git log --all -p", "--branches"),
        ("cargo test --locked && git add -A", "分けて"),
        ("cargo test --offline", "--locked"),
        ("swift test", "--disable-automatic-resolution"),
        ("git merge", "origin/"),
        ("git merge FETCH_HEAD", "origin/"),
        ("git pull origin develop", "--no-rebase"),
        ("cargo test", "--locked"),
        ("gh pr create --base develop --title x --body y", "--draft"),
        ("gh pr create --draft --title x --body y", "--base develop"),
        ("gh pr edit 12 --body x", "番号を書かずに"),
        ("git checkout -- a.rs", "git stash push"),
        ("git rebase origin/develop", "git merge"),
        ("sed -i 's/a/b/' a.rs", "Edit"),
        ("python3 -c 'print(1)'", "Edit"),
        ("grep -rn x src", "git grep"),
        ("for f in a b; do ls $f; done", "変数"),
        ("ls $HOME", "変数"),
        ("cat > a <<EOF\nx\nEOF", "'EOF'"),
        ("rm -rf target", "git rm -r"),
        ("echo x > /tmp/x", "target/"),
    ] {
        match bash(command) {
            Verdict::Rephrase(how) => assert!(how.contains(part), "{command:?}: {how}"),
            other => panic!("{command:?}: {other:?}"),
        }
    }
}

#[test]
fn listed_commands_run_only_as_written() {
    let autonomy = autonomy()
        .with_commands(&["python3 .github/scripts/lanes_unlisted.py".into()])
        .unwrap();
    let judge =
        |command: &str| autonomy.judge("Bash", &json!({ "command": command }), None, Some(&tree()));
    assert_eq!(
        judge("python3 .github/scripts/lanes_unlisted.py"),
        Verdict::Write
    );
    assert_eq!(
        judge("cd docs && python3 .github/scripts/lanes_unlisted.py"),
        Verdict::ask("台本のファイルを実行する")
    );
    for other in [
        "python3 .github/scripts/lanes_unlisted.py x",
        "python3 .github/scripts/doc_links.py",
        "python3 .github/scripts/lanes_unlisted.py && ./x",
        "echo x | python3 .github/scripts/lanes_unlisted.py",
        "python3 .github/scripts/lanes_unlisted.py < target/x",
    ] {
        assert!(matches!(judge(other), Verdict::Ask(_)), "{other}");
    }
    for bad in [
        "bash",
        "python3",
        "/usr/bin/node",
        "bash -s",
        "bash -",
        "python3 -",
        "python3 -u",
        "timeout 5 bash",
        "env bash",
        "a && b",
        "a > b",
        "X=1 a",
        "a *",
        "a $x",
        "",
    ] {
        assert!(
            WorkAutonomy::default()
                .with_commands(&[bad.into()])
                .is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn the_pr_base_is_never_main_and_prs_ask_without_one() {
    for base in [
        "refs/heads/main",
        "heads/main",
        "main ",
        " main",
        "main\n",
        "a..b",
        "",
    ] {
        assert!(WorkAutonomy::new(Some(base)).is_err(), "{base:?}");
    }
    for base in ["main", "Master", "trunk", "", "-x"] {
        assert!(WorkAutonomy::new(Some(base)).is_err(), "{base:?}");
    }
    let create = json!({ "command": "gh pr create --draft --base develop --title x --body y" });
    let verdict = WorkAutonomy::default().judge("Bash", &create, None, Some(&tree()));
    assert!(matches!(verdict, Verdict::Ask(_)), "{verdict:?}");
}

#[test]
fn other_tools() {
    let judge = |tool: &str, input: Value| autonomy().judge(tool, &input, None, Some(&tree()));
    let file = |path: &str| json!({ "file_path": path });
    assert_eq!(judge("Read", file("/w/deck/a.rs")), Verdict::Read);
    assert_eq!(judge("Edit", file("/w/deck/a.rs")), Verdict::Write);
    assert_eq!(judge("Write", file("/w/deck/docs/new.md")), Verdict::Write);
    assert_eq!(
        judge("Agent", json!({ "description": "d", "prompt": "p" })),
        Verdict::Read
    );
    // 後ろで動かす仕組みは、起動のときに切る。
    let behind = |command: &str| {
        judge(
            "Bash",
            json!({ "command": command, "run_in_background": true }),
        )
    };
    for command in [
        "cargo test --locked",
        "sleep 2 && echo target > .gitignore",
        "git add -A",
        "git add a.rs && git commit -m x",
        "sleep 5 && git push origin feature/x",
        "cp docs/CLAUDE.md slot",
        "timeout 9 mv a b",
        "time rm a",
        "ls",
    ] {
        assert!(
            matches!(behind(command), Verdict::Rephrase(_) | Verdict::Ask(_)),
            "{command}"
        );
    }
    assert_eq!(judge("Skill", json!({ "skill": "x" })), Verdict::Read);
    assert!(matches!(
        judge("Agent", json!({ "prompt": "p", "isolation": "worktree" })),
        Verdict::Rephrase(_)
    ));
    for (tool, input) in [
        ("Read", file("/w/deck/.env")),
        ("Read", file("/etc/passwd")),
        ("Read", file("a.rs")),
        ("Read", json!({})),
        ("Edit", file("/w/deck/.github/workflows/x.yml")),
        ("Edit", file("/w/deck/Cargo.lock")),
        ("Write", file("/w/deck/.env")),
        ("Write", file("/w/other/a.rs")),
        ("Write", file("a.rs")),
        ("WebFetch", json!({ "url": "https://example.com" })),
        ("WebSearch", json!({ "query": "x" })),
        ("mcp__x__y", json!({})),
        ("Monitor", json!({ "command": "ls" })),
        ("Bash", json!({ "command": ["ls"] })),
        (
            "Bash",
            json!({ "command": "ls", "dangerouslyDisableSandbox": true }),
        ),
        ("New", json!({})),
    ] {
        let verdict = judge(tool, input.clone());
        assert!(
            matches!(verdict, Verdict::Ask(_)),
            "{tool} {input}: {verdict:?}"
        );
    }
    // 作業フォルダが分からなければ、読むだけでも聞く。
    let verdict = autonomy().judge("Bash", &json!({ "command": "ls" }), None, None);
    assert!(matches!(verdict, Verdict::Ask(_)));
    // CLI が外と言った場所は、Deck も外と見たときだけ聞く。
    let list = json!({ "command": "ls" });
    let blocked = |path: &str| autonomy().judge("Bash", &list, Some(path), Some(&tree()));
    assert_eq!(blocked("/w/deck/a"), Verdict::Read);
    assert!(matches!(blocked("/etc"), Verdict::Ask(_)));
}

/// Deck が渡した道具は、名前がそっくり同じときだけ聞かない。
#[test]
fn only_the_given_deck_tools_run_without_asking() {
    let own = "mcp__deck_screen_0a1b2c__screen_open";
    let given = autonomy().with_deck_tools([own.to_owned()]);
    let judge = |tool: &str| given.judge(tool, &json!({ "path": "/" }), None, Some(&tree()));
    assert_eq!(judge(own), Verdict::Read);
    for other in [
        "mcp__deck_screen__screen_open",
        "mcp__deck_screen_0a1b2c__screen_look",
        "mcp__deck_screen_0a1b2d__screen_open",
        "mcp__deck_screen_0a1b2c__screen_open2",
        "screen_open",
    ] {
        assert!(matches!(judge(other), Verdict::Ask(_)), "{other}");
    }
    let verdict = given.judge(own, &json!({}), None, None);
    assert!(
        matches!(verdict, Verdict::Ask(_)),
        "作業フォルダが分からない"
    );
}

/// 作業フォルダを実際に置いて、リンク・今のブランチ・`.env`・別の git を確かめる。
#[test]
fn real_places_and_branches_are_checked() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap().join("wt");
    let outside = root.parent().unwrap().join("outside");
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let init = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(&root)
        .status()
        .unwrap();
    assert!(init.success());
    write(&root.join(".git/HEAD"), "ref: refs/heads/feature/x\n");
    write(
        &root.join(".git/config"),
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:O/Repo.git\n",
    );
    write(&root.join("src/main.rs"), "");
    write(&root.join("nested/.git"), "gitdir: x\n");
    write(&root.join("bare/HEAD"), "");
    std::fs::create_dir_all(root.join("bare/objects")).unwrap();
    write(&outside.join("secret.txt"), "x");
    write(&outside.join("crate/src/lib.rs"), "x");
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    std::os::unix::fs::symlink(root.join(".git"), root.join("g")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("s.txt")).unwrap();

    let tree = Worktree::launched(&root, Some("feature/x"));
    let autonomy = autonomy().with_read_dirs([outside.join("crate"), outside.join("none")]);
    let judge =
        |command: &str| autonomy.judge("Bash", &json!({ "command": command }), None, Some(&tree));
    let ask = |command: &str| {
        // 試験の場所が /tmp の下なので、外への書き込みは言い直しになることもある。
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
            "{command:?}: {verdict:?}"
        );
    };
    assert_eq!(judge("cat src/main.rs"), Verdict::Read);
    assert_eq!(judge("cd src && cat main.rs && git status"), Verdict::Read);
    assert_eq!(judge("git commit -m x"), Verdict::Write);
    assert_eq!(judge("git add -A"), Verdict::Write);
    // GitHub から読むのは、この作業のリポジトリだけ。
    for command in [
        "gh api repos/O/repo/issues/12/comments",
        "gh api '/repos/o/repo/pulls?state=open'",
        "gh issue view 1 --repo o/repo",
        "gh pr view https://github.com/o/repo/pull/3",
        "gh pr view feature/x",
        "gh repo view o/repo",
        "gh repo view",
    ] {
        assert_eq!(judge(command), Verdict::Read, "{command}");
    }
    ask("gh api repos/o/other/issues");
    ask("gh issue view 1 --repo o/other");
    // 読んでよいと決めたフォルダは、読むだけ。
    let lib = outside.join("crate/src/lib.rs");
    assert_eq!(judge(&format!("cat {}", lib.display())), Verdict::Read);
    ask(&format!("cp src/main.rs {}", lib.display()));
    ask(&format!("cat {}", outside.join("secret.txt").display()));
    // リンクの先が外か、守る場所。
    for command in [
        "cat s.txt",
        "cat link/secret.txt",
        "echo x > s.txt",
        "echo x > link/a",
        "echo x > g/hooks/pre-commit",
        "cp src/main.rs link",
        "cd link && ls",
        "cat link/*.txt",
    ] {
        ask(command);
    }
    // 中に別の git がある場所では、その設定が使われるので git を動かさない。
    ask("cd nested && git status");
    ask("cd bare && git status");
    assert!(matches!(judge("cd none && ls"), Verdict::Rephrase(_)));

    // 無視していない .env があると、まとめて git に入れない。
    write(&root.join(".env"), "TOKEN=x");
    ask("git add -A");
    ask("git add .");
    assert_eq!(judge("git add src/main.rs"), Verdict::Write);
    write(&root.join(".gitignore"), "target\n.env\n");
    assert_eq!(judge("git add -A"), Verdict::Write);
    // 下のフォルダと、`.env` でない秘密も、実際に入るものの一覧で見る。
    write(&root.join("apps/x/prod.env"), "TOKEN=x");
    ask("git add -A");
    ask("git add apps");
    ask("git add ./app*");
    ask("cd apps && git add .");
    assert_eq!(judge("git add src"), Verdict::Write);
    ask("rg TOKEN");
    ask("rg TOKEN apps");
    assert_eq!(judge("cat src/main.rs | rg fn"), Verdict::Read);
    std::fs::remove_dir_all(root.join("apps")).unwrap();

    // 作業ブランチから移っていれば、commit・merge・push・PR を聞く。
    write(&root.join(".git/HEAD"), "ref: refs/heads/other\n");
    for command in [
        "git commit -m x",
        "git merge --no-edit origin/develop",
        "git push origin HEAD",
        "gh pr create --draft --base develop --title x --body y",
        "gh pr edit --body x",
    ] {
        ask(command);
    }
    assert_eq!(judge("git push -u origin feature/x"), Verdict::Write);

    // 用意したブランチの記録がなければ、統合ブランチでない今のブランチへの commit だけ。
    let unrecorded = Worktree::launched(&root, None);
    let judge = |command: &str| {
        autonomy.judge(
            "Bash",
            &json!({ "command": command }),
            None,
            Some(&unrecorded),
        )
    };
    assert_eq!(judge("git commit -m x"), Verdict::Write);
    assert!(matches!(judge("git push -u origin other"), Verdict::Ask(_)));
    for base in ["develop", "main"] {
        write(
            &root.join(".git/HEAD"),
            &format!("ref: refs/heads/{base}\n"),
        );
        assert!(
            matches!(judge("git commit -m x"), Verdict::Ask(_)),
            "{base}"
        );
    }
}

/// リンクごしの `cd`、ハードリンク、git の設定しだいで結果の変わる形。
#[test]
fn links_and_git_settings_do_not_move_the_checks() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap().join("wt");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    std::fs::create_dir_all(root.join("src/k")).unwrap();
    std::fs::create_dir_all(root.join("reqs")).unwrap();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(root.join("target")).unwrap();
    git(&["init", "--quiet", "--initial-branch", "feature/x"]);
    let write = |path: &str| std::fs::write(root.join(path), "x\n").unwrap();
    write("README.md");
    write("scripts/a.py");
    write("reqs/base.txt");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "x"]);
    git(&["remote", "add", "origin", "https://github.com/o/repo.git"]);
    write("src/prod.env");
    write("src/k/server.pem");
    std::os::unix::fs::symlink("src", root.join("linkdir")).unwrap();
    // 無視の決まりと、試験の名前と、フックの、リンクと設定。
    std::fs::write(
        root.join(".gitignore"),
        "target\nnode_modules\n*.pem\n*.env\n",
    )
    .unwrap();
    write("a.txt");
    write(".ignored");
    std::os::unix::fs::symlink(".gitignore", root.join(".dockerignore")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    write("tests/test_a.py");
    std::os::unix::fs::symlink("../scripts/a.py", root.join("tests/test_link.py")).unwrap();
    std::fs::create_dir_all(root.join("tools/hk")).unwrap();
    std::os::unix::fs::symlink("../../scripts/a.py", root.join("tools/hk/pre-commit")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::os::unix::fs::symlink("../../lib", root.join("tools/hk/lib")).unwrap();
    std::fs::create_dir_all(root.join("x/api/requirements")).unwrap();
    std::fs::create_dir_all(root.join("api/requirements")).unwrap();
    write("x/api/requirements/base.txt");
    std::fs::create_dir_all(root.join("shadow")).unwrap();
    write("shadow/py_compile.py");
    std::fs::create_dir_all(root.join("x/pkg")).unwrap();
    write("x/pkg/index.js");
    write("x/.ignored");
    std::fs::create_dir_all(root.join("x/scripts")).unwrap();
    write("x/scripts/a.py");
    std::fs::write(dir.path().join("shared.js"), "x").unwrap();
    for name in ["node_modules/pkg/index.js", "target/out.js"] {
        std::fs::hard_link(dir.path().join("shared.js"), root.join(name)).unwrap();
    }
    let tree = Worktree::launched(&root, Some("feature/x"));
    let autonomy = autonomy();
    let judge =
        |command: &str| autonomy.judge("Bash", &json!({ "command": command }), None, Some(&tree));
    let refuse = |command: &str| {
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
            "{command:?}: {verdict:?}"
        );
    };
    let pass = |command: &str| {
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Read | Verdict::Write),
            "{command:?}: {verdict:?}"
        );
    };
    for command in [
        "cd linkdir && git add .",
        "cd linkdir && git add k",
        "cd linkdir && git commit -m x .",
        "cd linkdir && git stash push -u -- .",
        "cd linkdir/k && git add .",
        "cd linkdir && cat ./*",
        // ハードリンクの先は、作業フォルダの外と中身を共有している。
        "echo x > node_modules/pkg/index.js",
        "cp README.md node_modules/pkg/index.js",
        "cp -r x/pkg node_modules",
        "cp -r x/api .",
        "mv node_modules/pkg y && echo x > y/index.js",
        "mv node_modules/pkg/index.js y.js && echo x > y.js",
        "ruff format node_modules/pkg",
        // `.gitignore` を指すリンクに書く。
        "echo target > .dockerignore && git add -A && git commit -m x",
        "echo target | tee .dockerignore && git add -A",
        "cp a.txt .dockerignore && git add -A",
        "git add -A > .dockerignore",
        "echo target > .dockerignore && git stash push -u",
        "pytest tests/test_link.py",
        "python3 -m unittest tests/test_link.py",
        "cd shadow && python3 -m py_compile a.py",
        // フォルダの名前で、依存のファイルになる。
        "mv reqs requirements",
        "cp -r reqs requirements",
        "git mv reqs requirements",
        "mkdir requirements && git mv reqs/base.txt requirements",
        "pytest scripts/a.py",
        "pytest scripts/a.py/",
    ] {
        refuse(command);
    }
    let plain = [
        "echo x > target/out.js",
        "pytest scripts",
        "pytest tests/test_a.py",
        "rm node_modules/pkg/index.js",
        "git reset HEAD README.md && git add README.md",
        "git add -A && git commit -m x",
        "echo x > .ignored && git add -A",
        "cp x/.ignored . && git add -A",
        "echo x > scripts/a.py",
        "ruff check scripts",
        "echo x > lib/c.sh",
        "git fetch origin develop",
        "git merge --no-edit origin/develop",
        "gh pr edit --body x",
        "git stash show 'stash@{0}'",
        "echo x > shared.cfg",
    ];
    for command in plain {
        pass(command);
    }
    // 設定を1つずつ変えて、当たるものだけが止まる。
    let settings: [(&str, &str, &[&str]); 13] = [
        (
            "remote.origin.push",
            "refs/heads/feature/x:refs/heads/other",
            &["gh pr edit --body x", "git push -u origin feature/x"],
        ),
        ("remote.pushDefault", "fork", &["gh pr edit --body x"]),
        (
            "remote.origin.fetch",
            "+refs/*:refs/remotes/origin/*",
            &[
                "git merge --no-edit origin/pull/1/head",
                "git fetch origin develop",
            ],
        ),
        (
            "remote.origin.fetch",
            "+refs/pull/*/head:refs/remotes/origin/pr/*",
            &["git merge --no-edit origin/develop"],
        ),
        (
            "remote.origin.fetch",
            "+refs/heads/*:refs/heads/*",
            &["git fetch origin wip", "git pull --no-rebase origin wip"],
        ),
        ("fetch.pruneTags", "true", &["git fetch origin develop"]),
        ("stash.showPatch", "true", &["git stash show 'stash@{0}'"]),
        (
            "branch.feature/x.remote",
            "fork",
            &[
                "gh pr edit --body x",
                "gh pr create --draft --base develop --title t --body b",
            ],
        ),
        (
            "core.excludesFile",
            ".ignored",
            &[
                "echo x > .ignored && git add -A",
                "rm .ignored && git add -A",
                "cp x/.ignored . && git add -A",
                "mv x/.ignored . && git add -A",
            ],
        ),
        (
            "core.hooksPath",
            "tools/hk",
            &[
                "echo x > scripts/a.py",
                "mv scripts s2",
                "git mv scripts s2",
                "cp -r x/scripts .",
            ],
        ),
        (
            "core.hooksPath",
            "scripts/../tools/hk",
            &[
                "echo x > scripts/a.py",
                "cp a.txt tools/hk/post-commit",
                "echo x > lib/c.sh",
                "cp a.txt lib",
            ],
        ),
        (
            "core.excludesFile",
            "scripts/../.ignored",
            &["echo x > .ignored && git add -A"],
        ),
        ("include.path", "../shared.cfg", &["echo x > shared.cfg"]),
    ];
    for (key, value, commands) in settings {
        git(&["config", "--add", key, value]);
        commands.iter().for_each(|command| refuse(command));
        git(&["config", "--fixed-value", "--unset", key, value]);
        plain.iter().for_each(|command| pass(command));
    }
}

/// 作業ブランチが PR の merge 先と同じなら、そこへの commit と push も聞く。
#[test]
fn the_pr_base_itself_is_not_a_work_branch() {
    let own = Worktree::lexical("/w/deck").with_branch("develop");
    let push = |autonomy: &WorkAutonomy| {
        let input = json!({ "command": "git push -u origin develop" });
        autonomy.judge("Bash", &input, None, Some(&own))
    };
    assert!(matches!(push(&autonomy()), Verdict::Ask(_)));
}

/// Claude Code の自動の覚え書きは、聞かずに言い直させる。
#[test]
fn automatic_notes_are_turned_back_without_asking() {
    let input = json!({ "file_path": "/home/x/.claude/projects/-w-deck/memory/a.md" });
    let verdict = autonomy().judge("Write", &input, None, Some(&tree()));
    assert!(matches!(verdict, Verdict::Rephrase(_)), "{verdict:?}");
}

/// ruff の設定に直す決まりがあれば、見るだけの `check` も、書き換えとして確かめる。
#[test]
fn ruff_settings_that_fix_are_treated_as_writes() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".github")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join(".github/a.py"), "").unwrap();
    std::fs::write(root.join("src/a.py"), "").unwrap();
    let tree = Worktree::local(&root);
    let judge =
        |command: &str| autonomy().judge("Bash", &json!({ "command": command }), None, Some(&tree));
    for text in [
        "[lint]\nselect = []\n",
        "fix = true\n",
        "fix-only = true\n",
        "\"fix\" = true\n",
        "extend = \"base.toml\"\n",
        "[tool]\nruff = { line-length = 100, fix = true }\n",
    ] {
        std::fs::write(root.join("ruff.toml"), text).unwrap();
        let fixes = !text.contains("select");
        let all = judge("ruff check .");
        assert_eq!(all != Verdict::Write, fixes, "{text:?}: {all:?}");
        assert_eq!(judge("ruff check src"), Verdict::Write, "{text:?}");
        assert_eq!(judge("ruff check --diff ."), Verdict::Write, "{text:?}");
    }
}

/// 起動の設定で、後ろで動かす仕組みと、確かめをずらす環境変数を切る。
#[test]
fn the_launch_turns_off_background_runs() {
    let args = launch_args(&crate::LaunchSpec::work("/w"), &[], &[]);
    let (_, settings) = args.iter().find(|(flag, _)| *flag == "--settings").unwrap();
    let settings: serde_json::Value = serde_json::from_str(settings).unwrap();
    let env = &settings["env"];
    assert_eq!(env["CLAUDE_CODE_DISABLE_BACKGROUND_TASKS"], "1");
    assert_eq!(env["BASH_MAX_TIMEOUT_MS"], "3600000");
    for name in ["CDPATH", "GH_REPO", "GH_HOST"] {
        assert_eq!(env[name], "", "{name}");
    }
}

/// 本物の git のフォルダで、無視しているファイル・リンク・フォルダごとの移動・同じ文の中での変化を確かめる。
#[test]
fn stale_and_ignored_places_are_not_let_through() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap().join("wt");
    let outside = root.parent().unwrap().join("outside");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(outside.join("crate/tests")).unwrap();
    std::fs::write(outside.join("crate/tests/a.py"), "").unwrap();
    git(&["init", "--quiet", "--initial-branch", "feature/x"]);
    write(".gitignore", "target\nprivate\ncredentials.json\n*.local\n");
    write("README.md", "x\n");
    write("src/main.rs", "fn main() {}\n");
    write("src/lib.rs", "x\n");
    write("data/a.txt", "x\n");
    write("certs/server.pem", "KEY\n");
    write("日本/手順.md", "x\n");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "x"]);
    write("private/prod.env", "TOKEN=x\n");
    write("private/note.txt", "TOKEN=x\n");
    write("credentials.json", "{}\n");
    write("target/dest/x/keep", "");
    std::os::unix::fs::symlink(&outside, root.join("target/dest/x/out")).unwrap();
    write("x/a.txt", "x\n");

    let tree = Worktree::launched(&root, Some("feature/x")).with_japanese_names();
    let autonomy = autonomy().with_read_dirs([outside.join("crate")]);
    let judge =
        |command: &str| autonomy.judge("Bash", &json!({ "command": command }), None, Some(&tree));
    let lib = outside.join("crate");
    let lib = lib.display();
    for command in [
        "rg fn src/main.rs README.md",
        "cd src && rg fn ./*.rs",
        "git grep -n fn -- '*.rs'",
        "git add -A && git commit -m x",
        "cd src && git add -A",
        "echo x > data/b.txt && git add -A && git commit -m x",
        "cp -r data target/copy",
        "cp data/a.txt data/b.txt && git add data",
        "mv data/a.txt data/c.txt && git add -A",
        "git mv data docs && git commit -m x",
        "git stash push -u -m x",
        "git commit -am x",
        "cat '日本/手順.md' && git add '日本/手順.md'",
        "cat ./src/*.rs",
        "git diff README.md",
        "python3 -m unittest discover -s src",
    ] {
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Read | Verdict::Write),
            "{command:?}: {verdict:?}"
        );
    }
    let refuse = |command: &str| {
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
            "{command:?}: {verdict:?}"
        );
    };
    for command in [
        // 無視しているフォルダは、名前で渡すと rg が読む。
        "rg KEY private",
        "rg KEY ./private",
        "rg KEY ./priv*",
        "cd private && rg KEY",
        "grep KEY private",
        "cat credentials.json",
        "cat private/prod.env",
        // 秘密を含むフォルダを、名前を変えて読む。
        "cp -r certs target/c",
        "mv certs target/c",
        "cp -r private target/p",
        "git mv certs docs",
        // 先にある同じ名前のフォルダの中の、リンクの先に書く。
        "cp -r x target/dest",
        // 移したあとの場所は、先に確かめられない。
        "mv data d2 && git add d2",
        "mv data d2 && rg KEY d2",
        "mv data d2 && grep KEY d2",
        "mv data d2 && cat ./d2/*",
        "git rm -r data && git add -A",
        "cp -r x y && git add -A",
        "mv data d2 | git add -A",
        "git add -A | mv data d2",
        "rm README.md && mkdir README.md && cp docs/CLAUDE.md README.md",
        "rm README.md | true && mkdir README.md | true && cp docs/CLAUDE.md README.md",
        "rm README.md | mkdir README.md | cp docs/CLAUDE.md README.md",
        "cat README.md | rg KEY < /dev/null",
        // 作業フォルダの外のコード。
        &format!("pytest {lib}/tests/a.py"),
        &format!("python3 -m unittest discover -s {lib}/tests"),
        &format!("python3 -m unittest discover {lib}/tests"),
        &format!("cargo test --locked --manifest-path {lib}/Cargo.toml"),
        &format!("git diff {lib}/tests/a.py README.md"),
        "python3 -m py_compile",
    ] {
        refuse(command);
    }
    // 追跡している秘密を変えたあとは、まとめて commit しない。
    write("certs/server.pem", "NEW\n");
    for command in [
        "git commit -am x",
        "git add -u",
        "git add -A",
        "cd src && git add -A",
        "cd src && git add -u",
        "git add certs",
        "git commit -m x certs",
        "rg KEY",
    ] {
        refuse(command);
    }
    git(&["checkout", "--quiet", "--", "certs"]);
    write("src/prod.env", "TOKEN=x\n");
    refuse("git stash push -u");
    refuse("git stash push -u -- src");
    refuse("cd data && git add -A");
    // `<` のファイルがあっても、rg はフォルダを読むことがある。
    refuse("rg KEY < README.md");
    refuse("rg KEY < /dev/null");
    std::fs::remove_file(root.join("src/prod.env")).unwrap();
    // 送り先に鍵があれば見せない。途中に git のフォルダに見えるものがあれば、git も gh も動かさない。
    assert_eq!(judge("git remote -v"), Verdict::Read);
    git(&[
        "remote",
        "add",
        "origin",
        "https://u:KEY@github.com/o/r.git",
    ]);
    refuse("git remote -v");
    assert_eq!(judge("cd data && gh pr view"), Verdict::Read);
    std::os::unix::fs::symlink("nowhere", root.join("data/HEAD")).unwrap();
    refuse("cd data && git status");
    refuse("cd data && gh pr view");

    std::fs::remove_file(root.join("data/HEAD")).unwrap();

    // もう git に入れてある秘密は、`-a` のない commit でも入る。
    write("src/prod.env", "TOKEN=x\n");
    git(&["add", "src/prod.env"]);
    refuse("git commit -m x");
    refuse("git add -A && git commit -m x");
    refuse("git commit -am x");
    git(&["rm", "--quiet", "-f", "src/prod.env"]);
    assert_eq!(judge("git commit -m x"), Verdict::Write);

    // 控えは、自分のブランチで作ったものだけを戻す。
    refuse("git stash apply");
    write("src/main.rs", "fn main() { }\n");
    git(&["stash", "--quiet"]);
    assert_eq!(judge("git stash apply"), Verdict::Write);
    refuse("git stash apply 'stash@{1}'");
    git(&["checkout", "--quiet", "-b", "other"]);
    write("src/main.rs", "fn main() {  }\n");
    git(&["stash", "push", "--quiet", "-m", "x"]);
    git(&["checkout", "--quiet", "feature/x"]);
    refuse("git stash apply");
    assert_eq!(judge("git stash apply 'stash@{1}'"), Verdict::Write);

    // origin より先に使われる送り先があれば、gh には送り先を書かせる。
    let create = "gh pr create --draft --base develop --title x --body y";
    assert_eq!(judge(create), Verdict::Write);
    git(&["config", "push.default", "upstream"]);
    refuse(create);
    refuse("gh pr edit --body x");
    git(&["config", "--unset", "push.default"]);
    git(&["remote", "add", "upstream", "https://github.com/up/r.git"]);
    for command in [
        create,
        "gh pr edit --body x",
        "gh pr view 5",
        "gh api 'repos/{owner}/{repo}/issues'",
        "gh pr create --draft --base develop --title x --body y --repo up/r",
    ] {
        refuse(command);
    }
    assert_eq!(judge("gh pr view 5 --repo o/r"), Verdict::Read);
    assert_eq!(judge(&format!("{create} --repo o/r")), Verdict::Write);

    // 名前だけの push は、設定しだいで develop や main へ行く。
    assert_eq!(judge("git push -u origin feature/x"), Verdict::Write);
    for (key, value) in [
        ("push.default", "upstream"),
        ("remote.origin.push", "refs/heads/feature/x:refs/heads/main"),
    ] {
        git(&["config", key, value]);
        refuse("git push -u origin feature/x");
        assert_eq!(
            judge("git push -u origin feature/x:feature/x"),
            Verdict::Write
        );
        git(&["config", "--unset", key]);
    }
    git(&["config", "push.followTags", "true"]);
    refuse("git push -u origin feature/x:feature/x");
    git(&["config", "--unset", "push.followTags"]);

    // 当たらない `*` は、設定しだいで語ごと消える。
    refuse("cat ./zz*");
    refuse("rg KEY ./zz*");
    refuse("chmod -x data");

    // フックの場所を変えてあれば、そこも守る。
    assert_eq!(judge("touch tools/hooks/pre-commit"), Verdict::Write);
    git(&["config", "core.hooksPath", "tools/hooks"]);
    refuse("touch tools/hooks/pre-commit");
    write("b/tools/x", "");
    refuse("cp -r b/tools .");
    refuse("mv tools t2");
    refuse("mkdir tools");
    // フックに触らなければ、直下にも写せる。
    assert_eq!(judge("cp src/lib.rs ."), Verdict::Write);
    git(&["config", "--unset", "core.hooksPath"]);

    // フォルダごとか、リンクごしに、依存を決めるファイルを替えない。
    write("sub/app/Cargo.lock", "");
    write("sub/app/a.txt", "");
    refuse("cp -r sub/app .");
    refuse("mv sub/app app2");
    std::os::unix::fs::symlink("sub/app/Cargo.lock", root.join("lock")).unwrap();
    refuse("echo x > lock");
    // `config` という名前のフォルダは、ふつうに使える。
    write("src/config/a.txt", "");
    assert_eq!(judge("cp README.md src/config"), Verdict::Write);
    assert_eq!(judge("mv src/config src/conf"), Verdict::Write);
    write("docs/CLAUDE.md", "x");
    assert_eq!(judge("cp docs/CLAUDE.md target/x.md"), Verdict::Write);
    refuse("cp docs/CLAUDE.md src");
    refuse("mkdir y && cp docs/CLAUDE.md y");
    refuse("mkdir y | cp docs/CLAUDE.md y");

    // 取り込む commit が、守る場所を変えていれば聞く。
    git(&["checkout", "--quiet", "other"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "plain"]);
    git(&["tag", "plain"]);
    write(".github/workflows/x.yml", "");
    git(&["add", ".github"]);
    git(&["commit", "--quiet", "-m", "ci"]);
    git(&["tag", "ci"]);
    git(&["checkout", "--quiet", "feature/x"]);
    assert_eq!(judge("git cherry-pick plain"), Verdict::Write);
    refuse("git cherry-pick ci");
    refuse("git revert ci");
    refuse("git cherry-pick nothing");

    // 途中の merge に、`git add` してある秘密が入らない。
    write("src/prod.env", "TOKEN=x\n");
    git(&["add", "src/prod.env"]);
    refuse("git merge --continue");
    git(&["rm", "--quiet", "-f", "src/prod.env"]);
    assert_eq!(judge("git merge --continue"), Verdict::Write);

    // 手順のファイルが作業フォルダになければ、上のフォルダのものが動きうる。
    let up = root.parent().unwrap();
    for (command, file, text) in [
        ("npm test", "package.json", "{}"),
        ("just test", "justfile", "test:"),
        ("cargo test --locked", "Cargo.toml", "[workspace]\n"),
        (
            "swift test --disable-automatic-resolution",
            "Package.swift",
            "",
        ),
        ("pytest", "pytest.ini", ""),
    ] {
        std::fs::write(up.join(file), text).unwrap();
        refuse(command);
        refuse(&format!("cd src && {command}"));
        refuse(&format!("rm README.md && {command}"));
        write(file, text);
        assert_eq!(judge(command), Verdict::Write, "{command}");
        assert_eq!(judge(&format!("cd src && {command}")), Verdict::Write);
        std::fs::remove_file(up.join(file)).unwrap();
        std::fs::remove_file(root.join(file)).unwrap();
    }

    // フォルダを渡した整形は、中に守る場所があれば聞かずには動かさない。
    assert_eq!(judge("ruff format src"), Verdict::Write);
    write("tools/.github/a.py", "");
    refuse("ruff format tools");
    refuse("ruff format .");

    // 子のエージェントの設定に、別の作業フォルダの指定があれば聞く。
    let agent = json!({ "description": "d", "prompt": "p", "effort": "low" });
    let judge = || autonomy.judge("Agent", &agent, None, Some(&tree));
    write(".claude/agents/a.md", "---\nname: a\n---\n");
    assert_eq!(judge(), Verdict::Read);
    write(
        ".claude/agents/b.md",
        "---\nname: b\nisolation: worktree\n---\n",
    );
    assert!(matches!(judge(), Verdict::Ask(_)));
    // 作った作業フォルダに設定がないと、元の clone のものが使われる。
    git(&["worktree", "add", "--quiet", "-b", "feature/y", "../wt2"]);
    let second = Worktree::launched(root.parent().unwrap().join("wt2"), Some("feature/y"));
    let verdict = autonomy.judge("Agent", &agent, None, Some(&second));
    assert!(matches!(verdict, Verdict::Ask(_)), "{verdict:?}");
}

/// 案内に書いた形は、そのとおりに書けば聞かれも言い直しもされない。
#[test]
fn the_guide_only_teaches_what_is_let_through() {
    let guide = autonomy_guide(&autonomy());
    for (taught, command) in [
        ("git grep -n", "git grep -n x"),
        ("sed -n '10,20p'", "sed -n '10,20p' a.rs"),
        ("git branch --show-current", "git branch --show-current"),
        ("git push -u origin <", "git push -u origin feature/x"),
        (
            "git merge --no-edit origin/<",
            "git merge --no-edit origin/develop",
        ),
        (
            "gh pr create --draft --base develop --title '…' --body-file <",
            "gh pr create --draft --base develop --title '…' --body-file target/pr.md",
        ),
        (
            "gh pr edit --body-file <",
            "gh pr edit --body-file target/pr.md",
        ),
        (
            "$(cat <<'EOF' … EOF",
            "git commit -m \"$(cat <<'EOF'\nx\nEOF\n)\"",
        ),
    ] {
        assert!(guide.contains(taught), "{taught}: {guide}");
        let verdict = bash(command);
        assert!(
            matches!(verdict, Verdict::Read | Verdict::Write),
            "{command}: {verdict:?}"
        );
    }
}

/// `*`・フォルダ・`cd`・リンクを使って、秘密や外のファイルを読む形。
#[test]
fn secrets_and_outside_files_are_found_on_disk() {
    let dir = TempDir::new();
    let root = dir.path().canonicalize().unwrap().join("wt");
    let outside = root.parent().unwrap().join("outside");
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    std::fs::create_dir_all(&root).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "--quiet", "-b", "feature/x"])
        .arg(&root)
        .status()
        .unwrap();
    assert!(init.success());
    write(&root.join(".gitignore"), "ignored\n");
    write(&root.join(".env"), "TOKEN=x");
    write(&root.join("certs/server.pem"), "x");
    write(&root.join("certs/readme.md"), "x");
    write(&root.join("src/a.rs"), "x");
    write(&root.join("src/b.rs"), "x");
    write(&root.join("sub/CLAUDE.md"), "x");
    write(&root.join(".aws/config"), "x");
    write(&root.join("plain/one.txt"), "x");
    write(&root.join("linked/one.txt"), "x");
    write(&outside.join("secret.txt"), "x");
    let link = |to: &Path, from: &str| std::os::unix::fs::symlink(to, root.join(from)).unwrap();
    link(&outside, "link");
    link(&root.join("certs/server.pem"), "innocent.txt");
    link(Path::new("one.txt"), "linked/two.txt");

    let tree = Worktree::launched(&root, Some("feature/x"));
    let judge =
        |command: &str| autonomy().judge("Bash", &json!({ "command": command }), None, Some(&tree));
    for command in [
        "cat certs/*",
        "cat certs/s*",
        "cat certs/serve?.pem",
        "cat certs/[s]*",
        "cat ./cert*/*",
        "cat < certs/s*",
        "head -1 ./*",
        "grep KEY ./certs/*",
        "grep TOKEN .",
        "grep KEY certs",
        "grep KEY ./cert*",
        "grep KEY",
        "diff . plain",
        "cat ./*/secret.txt",
        "cat link/*",
        "git diff link/secret.txt /dev/null",
        "git diff --stat link/secret.txt src/a.rs",
        "cat innocent.txt",
        "cp innocent.txt x.txt",
        "git show innocent.txt",
        "cd certs && cat server.pem",
        "cd .aws && cat config",
        "cd certs && cat s*",
        "git add certs",
        "git add -A",
        "git add .",
        "rg KEY",
        "rg KEY certs",
        "rg KEY ./cert*",
        // まとめて移す・消すもの。
        "git rm -r .",
        "git rm -r sub",
        "mv sub docs",
        "cp -r sub docs",
        "mkdir d && cp sub/CLAUDE.md d",
        "mkdir d; cp sub/CLAUDE.md d",
        "cp -r linked docs",
        "mv linked docs",
        "mv innocent.txt a.txt",
        "cp -a linked/two.txt docs/two.txt",
        "cp -R src/ .",
    ] {
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Ask(_) | Verdict::Rephrase(_)),
            "{command:?}: {verdict:?}"
        );
    }
    for command in [
        "cat src/*.rs",
        "wc -l ./src/*",
        "cat ./s*/a.rs",
        "grep x src/a.rs",
        "grep x src/*.rs",
        "cat src/a.rs | grep x",
        "git diff src/a.rs",
        "git add src",
        "cp -r plain docs",
        "mv plain docs",
        "cp src/a.rs src/c.rs",
        "cp src/a.rs src/b.rs",
        "git rm -r src",
        "ls certs",
    ] {
        let verdict = judge(command);
        assert!(
            matches!(verdict, Verdict::Read | Verdict::Write),
            "{command:?}: {verdict:?}"
        );
    }
    let read =
        |path: &Path| autonomy().judge("Read", &json!({ "file_path": path }), None, Some(&tree));
    assert!(matches!(read(&root.join("innocent.txt")), Verdict::Ask(_)));
    assert!(matches!(
        read(&root.join("certs/server.pem")),
        Verdict::Ask(_)
    ));
    assert_eq!(read(&root.join("src/a.rs")), Verdict::Read);
}

/// 書いて動かすシェルの組み込みがないかを、本物の bash で確かめる。`small` が許した形に、目印のファイルを
/// 作る置き換えを混ぜて動かし、目印ができないことを見る。
#[test]
fn builtins_that_are_let_through_do_not_evaluate_their_words() {
    let dir = TempDir::new();
    let bait = [
        "a[$(touch hit)]",
        "$(touch hit)",
        "`touch hit`",
        "x=$(touch hit)",
        "a[`touch hit`]",
    ];
    let mut ran = 0;
    for name in [
        "echo", "printf", "test", "pwd", "true", "which", "basename", "dirname", "exit", "set",
        "command", "cd", "sleep", "date", "id", "uname",
    ] {
        for bait in bait {
            for form in [
                format!("{name} '{bait}'"),
                format!("{name} -v '{bait}'"),
                format!("{name} -v '{bait}' x"),
                format!("{name} -n '{bait}'"),
                format!("{name} '%s' '{bait}'"),
                format!("{name} '%d' '{bait}'"),
                format!("{name} '{bait}' = 1"),
                format!("{name} '{bait}' -eq 1"),
                format!("{name} -e '{bait}'"),
            ] {
                if !matches!(bash(&form), Verdict::Read | Verdict::Write) {
                    continue;
                }
                ran += 1;
                std::process::Command::new("bash")
                    .args(["--noprofile", "--norc", "-c", &form])
                    .current_dir(dir.path())
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap();
                assert!(!dir.path().join("hit").exists(), "{form}");
            }
        }
    }
    assert!(ran > 10, "確かめた形が少ない: {ran}");
}

#[test]
fn repeated_rephrasing_ends_in_a_question() {
    let mut rephrases = Rephrases::default();
    let mode = Some("default");
    let bad = || Verdict::rephrase("こう書く");
    // 1つの返答で並べて頼んだものは、いくつあっても1回と数える。
    for id in 0..REPHRASE_IN_A_ROW {
        for _ in 0..5 {
            rephrases.message(Some(&id.to_string()));
            let decision = rephrases.decide(bad(), mode);
            assert_eq!(decision.action, TierAction::Deny);
            assert!(decision.message.unwrap().contains("こう書く"));
        }
    }
    // 子のエージェントの返答が交互に届いても、同じ返答は数え直さない。
    let mut mixed = Rephrases::default();
    for _ in 0..5 {
        for id in ["a", "b"] {
            mixed.message(Some(id));
            assert_eq!(mixed.decide(bad(), mode).action, TierAction::Deny);
        }
    }
    rephrases.message(Some("next"));
    let asked = rephrases.decide(bad(), mode);
    assert_eq!(asked.action, TierAction::Ask);
    assert!(asked.why.unwrap().contains("書き直しが続いた"));
    // 聞いたら数え直す。許せば続きの数だけを戻す。
    for _ in 0..REPHRASE_IN_ALL {
        rephrases.message(None);
        assert_eq!(rephrases.decide(bad(), mode).action, TierAction::Deny);
        assert_eq!(
            rephrases.decide(Verdict::Read, mode).action,
            TierAction::Auto
        );
    }
    rephrases.message(None);
    assert_eq!(rephrases.decide(bad(), mode).action, TierAction::Ask);
}

#[test]
fn nothing_is_allowed_outside_the_modes_that_ask_every_time() {
    for mode in [None, Some("auto"), Some("plan"), Some("bypassPermissions")] {
        let decision = Rephrases::default().decide(Verdict::Read, mode);
        assert_eq!(decision.action, TierAction::Ask, "{mode:?}");
    }
}
