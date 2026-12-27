//! 会話の中の `gh` の名義の関門（#306）。本物の `gh` は、呼ばれた引数を残す偽物にする。

use std::io::Write as _;
use std::process::{Command, Output, Stdio};

use crate::common::*;
use deck_service::GhIdentities;

/// 引数を1つずつ `calls` に残す `gh`。`gh api … user --jq .login` には `login` の中身を返し、ほかは
/// 標準入力をそのまま返して `code` の終了コードで終わる。
const FAKE_GH: &str = r#"#!/bin/sh
here=${0%/*}
{ for arg; do printf '<%s>' "$arg"; done; printf '\036'; } >>"$here/calls"
case "$*" in
  "api user --jq .login" | "api --hostname "*" user --jq .login")
    cat "$here/login" 2>/dev/null
    exit ;;
esac
cat
exit "$(cat "$here/code" 2>/dev/null || echo 0)"
"#;

/// 本物の名義の確認の呼び出し。
const CHECK: &str = "<api><user><--jq><.login>";

struct Gate {
    h: Harness,
    dir: PathBuf,
    env: Vec<(String, String)>,
}

fn identities(text: &str) -> GhIdentities {
    GhIdentities::read(text, &["o", "someone"]).unwrap()
}

fn launched_spec(h: &Harness) -> LaunchSpec {
    h.launched().pop().expect("起動していない")
}

/// 企画 p のリポジトリの owner を `owners` にする（GitHub Projects の owner は `o`）。
fn harness_of(owners: &[&str], text: &str) -> Harness {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.works.lock().unwrap().projects[0].repos = owners
        .iter()
        .map(|owner| RepoRef {
            owner: (*owner).into(),
            name: "r".into(),
        })
        .collect();
    h.service.poll_works().unwrap();
    h.service
        .enable_gh_gate(identities(text), &h.home.path().join("it's gate"))
        .unwrap();
    h
}

impl Gate {
    /// 名義を `text` で決め、作業の会話を1つ始めて、その環境変数で関門を動かせるようにする。
    async fn new(text: &str) -> Self {
        let h = harness_of(&["o"], text);
        let mut work = start_request(SessionRole::Work, "w1");
        work.target = BindingTarget::Work(work_ref(1));
        read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
        h.service.pump_runtime();
        let env = launched_spec(&h).env;
        let dir = h.home.path().join("real");
        std::fs::create_dir(&dir).unwrap();
        // この試験の中で書くと、ほかの試験が作る子プロセスに書き込みの fd が渡り、動かすときに
        // `Text file busy` で落ちることがある。別のプロセスに書かせる。
        let mut write = Command::new("sh")
            .args(["-c", "cat >\"$1/gh\" && chmod 755 \"$1/gh\"", "sh"])
            .arg(&dir)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = write.stdin.take().unwrap();
        input.write_all(FAKE_GH.as_bytes()).unwrap();
        drop(input);
        assert!(write.wait().unwrap().success());
        Self { h, dir, env }
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    fn command(&self, args: &[&str], session: Option<&str>) -> Command {
        let value = |key: &str| &self.env.iter().find(|(k, _)| k == key).unwrap().1;
        let path = value("PATH");
        let gate = path.split(':').next().unwrap();
        let mut command = Command::new("sh");
        command
            .arg(format!("{gate}/gh"))
            .args(args)
            .current_dir(self.h.home.path())
            .env(
                "PATH",
                format!("{gate}:{}:/usr/bin:/bin", self.dir.display()),
            )
            .env("DECK_GH_LOGIN", value("DECK_GH_LOGIN"))
            .env_remove("GH_REPO")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .stdin(Stdio::null());
        if let Some(session) = session {
            command.env("CLAUDE_CODE_SESSION_ID", session);
        }
        command
    }

    fn gh(&self, args: &[&str]) -> Output {
        let session = self.session();
        self.command(args, Some(&session)).output().unwrap()
    }

    fn session(&self) -> String {
        self.h.service.snapshot().unwrap().sessions[0].id.0.clone()
    }

    /// 本物が呼ばれた引数（前に見た分は消す）。
    fn calls(&self) -> Vec<String> {
        let path = self.dir.join("calls");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        text.split_terminator('\u{1e}').map(String::from).collect()
    }

    fn asks(&self) -> Vec<AttentionItem> {
        self.h.service.gh_gate_tick();
        let mut items = self.h.service.snapshot().unwrap().attention;
        items.retain(|item| item.id.0.starts_with("gh-identity:"));
        items
    }
}

#[tokio::test]
async fn a_matching_login_writes_and_a_mismatch_never_reaches_gh() {
    let gate = Gate::new(r#"{"O": "Deck-Bot"}"#).await;
    // 大文字と小文字は区別しない。
    gate.set("login", "deck-bot\n");
    let out = gate.gh(&["pr", "comment", "1", "--body", "x"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(gate.calls(), [CHECK, "<pr><comment><1><--body><x>"]);
    assert!(gate.asks().is_empty());

    // 会話の途中で切り替わったら、次の書き込みから止める。
    gate.set("login", "someone-else\n");
    for _ in 0..2 {
        let out = gate.gh(&["pr", "comment", "1", "-R", "o/r", "--body", "ひみつ token"]);
        assert_eq!(out.status.code(), Some(1));
        let said = String::from_utf8(out.stderr).unwrap();
        for part in [
            "Deck-Bot",
            "someone-else",
            "自分で名義を切り替えず",
            "判断待ち",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }
    assert_eq!(gate.calls(), [CHECK, CHECK]);
    // 残すのはコマンドの種類とリポジトリだけ。
    let blocked = gate.h.home.path().join("it's gate/blocked");
    let notes: Vec<String> = std::fs::read_dir(&blocked)
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(notes.len(), 1);
    assert!(!notes[0].contains("ひみつ") && !notes[0].contains("token"));

    let asks = gate.asks();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].session.as_ref().unwrap().0, gate.session());
    assert_eq!(asks[0].on_timeout, TimeoutDefault::Hold);
    for part in ["Deck-Bot", "someone-else", "gh pr comment", "o/r"] {
        assert!(asks[0].ask.contains(part), "{part}: {}", asks[0].ask);
    }
    assert_eq!(std::fs::read_dir(&blocked).unwrap().count(), 0);

    // 同じ食い違いは、開いている間は1件のまま。別の名義との食い違いは別の1件。
    gate.gh(&["issue", "create"]);
    assert_eq!(gate.asks().len(), 1);
    gate.set("login", "third\n");
    gate.gh(&["issue", "create"]);
    assert_eq!(gate.asks().len(), 2);
}

#[tokio::test]
async fn a_closed_ask_opens_again_only_for_a_later_block() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "other\n");
    gate.gh(&["issue", "create"]);
    let first = gate.asks().remove(0).id;
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    // 閉じる前に止めた記録が、閉じたあとに拾われても出し直さない（偽の時計は止めた時刻より前なので進める）。
    let real_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    gate.gh(&["issue", "create"]);
    gate.h.advance(real_now - T0 + 60);
    answer(&gate.h, &first, dismiss, "a1").await;
    assert!(gate.asks().is_empty());
    // 閉じたあとに止めたものは出す。
    gate.gh(&["issue", "create"]);
    let blocked = gate.h.home.path().join("it's gate/blocked");
    let note = std::fs::read_dir(&blocked)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let text = std::fs::read_to_string(note.path()).unwrap();
    let (_, rest) = text.split_once('\n').unwrap();
    std::fs::write(note.path(), format!("at={}\n{rest}", real_now + 120)).unwrap();
    gate.h.advance(120);
    let again = gate.asks();
    assert_eq!(again.len(), 1);
    assert_ne!(again[0].id, first);
}

#[tokio::test]
async fn an_unreadable_login_stops_and_is_recorded() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    // `gh api user` が失敗する（ログインが切れた・つながらない）。
    let out = gate.gh(&["pr", "merge", "1"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(gate.calls(), [CHECK]);
    let asks = gate.asks();
    assert_eq!(asks.len(), 1);
    assert!(asks[0].ask.contains("読めません"), "{}", asks[0].ask);

    // 記録を残せなくても止め、そのことを伝える。
    std::fs::remove_dir_all(gate.h.home.path().join("it's gate/blocked")).unwrap();
    let out = gate.gh(&["pr", "merge", "1"]);
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("必ず利用者に伝えて"), "{said}");
}

#[tokio::test]
async fn a_session_is_found_by_its_folder_when_the_id_is_missing() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "other\n");
    let mut command = gate.command(&["issue", "create"], None);
    // 見本の作業フォルダ。
    std::fs::create_dir_all("/tmp/ws-work").unwrap();
    assert_eq!(
        command.current_dir("/tmp/ws-work").status().unwrap().code(),
        Some(1)
    );
    gate.command(&["issue", "create"], None).status().unwrap();
    // Deck の知らない ID（会話の中で起こした claude など）も、フォルダで探す。
    let mut command = gate.command(&["issue", "create"], Some("unknown"));
    command.current_dir("/tmp/ws-work").status().unwrap();
    let mut found: Vec<Option<String>> = gate
        .asks()
        .into_iter()
        .map(|item| item.session.map(|id| id.0))
        .collect();
    found.sort();
    // ほかのフォルダのものは、会話を付けずに出す。
    let own = Some(gate.session());
    assert_eq!(found, [None, own.clone(), own]);
}

#[tokio::test]
async fn reads_pass_without_a_check_and_the_rest_is_checked() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "other\n");
    let query = "query=query { viewer { login } }";
    let mutation = "query=mutation { addStar(input: {}) { clientMutationId } }";
    let reads: &[&[&str]] = &[
        &[],
        &["--version"],
        &["pr"],
        &["pr", "--help"],
        &["pr", "create", "--help"],
        &["pr", "view", "1", "--json", "body"],
        &["pr", "list", "--search", "create"],
        &["pr", "checks", "1", "--watch"],
        &["issue", "view", "1", "-R", "o/r"],
        &["run", "view", "1", "--log-failed"],
        &["search", "issues", "x"],
        &["auth", "status"],
        // git の認証の helper。止めると git fetch も止まる。
        &["auth", "git-credential", "get"],
        &["api", "repos/o/r/issues"],
        &["api", "repos/o/r/issues", "--paginate", "--jq", ".[].title"],
        &["api", "-i", "-H", "Accept: x", "repos/o/r"],
        &["api", "-X", "GET", "search/issues", "-f", "q=x"],
        &["api", "-XGET", "search/issues", "-fq=x"],
        &["api", "--method=GET", "search/issues", "--raw-field=q=x"],
        &["api", "graphql", "-f", query],
        &["api", "graphql", "--raw-field", query, "-F", "n=@file"],
    ];
    for args in reads {
        let out = gate.gh(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let sent: String = args.iter().map(|arg| format!("<{arg}>")).collect();
        assert_eq!(gate.calls(), [sent], "{args:?}");
    }
    let writes: &[&[&str]] = &[
        &["pr", "create", "--draft"],
        &["pr", "merge", "1"],
        &["pr", "review", "1", "--approve"],
        &["pr", "-R", "o/r", "view", "1"],
        &["issue", "close", "1"],
        &["repo", "delete", "o/r"],
        &["release", "create", "v1"],
        &["workflow", "run", "x"],
        &["run", "rerun", "1"],
        &["secret", "set", "X"],
        &["auth", "switch"],
        &["my-alias"],
        // 空の引数は、本物の gh が読み飛ばす。
        &["", "pr", "create"],
        &["pr", "create", "--title", "--help"],
        &["my-alias", "view"],
        &["api", "repos/o/r/issues", "-f", "title=x"],
        &["api", "repos/o/r/issues", "-ftitle=x"],
        &["api", "repos/o/r/issues", "-F=title=x"],
        &["api", "repos/o/r/issues", "--field=title=x"],
        &["api", "repos/o/r/issues", "--input", "-"],
        &["api", "repos/o/r/issues", "--input=x.json", "-X", "GET"],
        &["api", "-X", "DELETE", "repos/o/r"],
        &["api", "-XPATCH", "repos/o/r"],
        &["api", "-X=PUT", "repos/o/r"],
        &["api", "--method", "POST", "repos/o/r"],
        // 後の指定が勝つ。
        &["api", "-X", "GET", "-X", "POST", "repos/o/r"],
        &["api", "-iXPOST", "repos/o/r"],
        &["api", "--new-flag", "repos/o/r"],
        &["api", "repos/o/r", "-X"],
        &["api", "graphql", "-f", mutation],
        &["api", "graphql", "-f", query, "-f", mutation],
        &["api", "graphql", "-F", "query=@q.graphql"],
        &["api", "graphql", "--input", "q.json"],
        &["api", "graphql"],
    ];
    for args in writes {
        let out = gate.gh(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(gate.calls(), [CHECK], "{args:?}");
    }
    // 名義は、書く先のホストで読む。
    gate.gh(&["api", "--hostname", "ghe.example", "-X", "POST", "x"]);
    assert_eq!(
        gate.calls(),
        ["<api><--hostname><ghe.example><user><--jq><.login>"]
    );
}

#[tokio::test]
async fn arguments_input_and_exit_codes_pass_through_unchanged() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "bot\n");
    gate.set("code", "4");
    let odd = [
        "",
        " a  b ",
        "1行目\n2行目\n",
        "*",
        "$(x) `y` \"z\" 'w' \\n",
        "--",
        "-R",
    ];
    for head in [["issue", "create"], ["issue", "view"]] {
        let args: Vec<&str> = head.into_iter().chain(odd).collect();
        let mut child = gate
            .command(&args, Some("s"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let body = "標準入力\n\n末尾の改行なし";
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), body);
        assert_eq!(out.status.code(), Some(4));
        let sent: String = args.iter().map(|arg| format!("<{arg}>")).collect();
        assert_eq!(gate.calls().pop(), Some(sent));
    }
}

#[tokio::test]
async fn recorded_repos_never_carry_a_credential() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "other\n");
    let repo = gate.h.home.path().join("clone");
    let git = |args: &[&str]| {
        let status = Command::new("git").arg("-C").arg(&repo).args(args).status();
        assert!(status.unwrap().success());
    };
    std::fs::create_dir(&repo).unwrap();
    git(&["init", "-q"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://user:ghp_secret@github.com/o/from-origin.git",
    ]);
    let noted = |args: &[&str]| {
        let mut command = gate.command(args, Some("s"));
        command.current_dir(&repo).status().unwrap();
        let blocked = gate.h.home.path().join("it's gate/blocked");
        let note = std::fs::read_dir(blocked).unwrap().next().unwrap().unwrap();
        let text = std::fs::read_to_string(note.path()).unwrap();
        assert!(!text.contains("ghp_secret"), "{text}");
        let line = |name: &str| {
            let line = text.lines().find_map(|line| line.strip_prefix(name));
            line.unwrap().to_string()
        };
        (line("kind="), line("repo="))
    };
    let pair = |kind: &str, repo: &str| (kind.to_string(), repo.to_string());
    assert_eq!(noted(&["pr", "create"]), pair("pr create", "o/from-origin"));
    assert_eq!(
        noted(&[
            "pr",
            "create",
            "--repo=https://x:ghp_secret@github.com/o/url"
        ]),
        pair("pr create", "o/url")
    );
    assert_eq!(
        noted(&["api", "-X", "PATCH", "/repos/o/api/issues/1"]),
        pair("api PATCH", "o/api")
    );
    assert_eq!(
        noted(&["api", "graphql", "-f", "query=mutation { x }"]),
        pair("api POST", "")
    );
    assert_eq!(noted(&["repo", "delete", "o/x"]), pair("repo delete", ""));
    // URL で指したものは、そのリポジトリ。
    assert_eq!(
        noted(&["pr", "comment", "https://github.com/x/y/pull/1", "-b", "z"]),
        pair("pr comment", "x/y")
    );
    assert_eq!(
        noted(&["issue", "close", "https://github.com/x/y/issues/3"]),
        pair("issue close", "x/y")
    );
    assert_eq!(
        noted(&["pr", "merge", "1", "-m", "-R", "x/y"]),
        pair("pr merge", "x/y")
    );
    let same = "https://github.com/x/y/issues/2 と重複";
    assert_eq!(
        noted(&["issue", "close", "3", "-c", same]),
        pair("issue close", "o/from-origin")
    );
    // 名前が `pull` や `issues` のリポジトリ。
    for (url, repo) in [
        ("https://github.com/o1/pull/pull/3", "o1/pull"),
        ("https://github.com/o1/pull/issues/3", "o1/pull"),
        ("https://github.com/o1/issues/issues/3", "o1/issues"),
        ("https://github.com/o1/issues/pull/3/files", "o1/issues"),
        ("https://github.com/issues/x/pull/3", "issues/x"),
    ] {
        assert_eq!(noted(&["pr", "close", url]), pair("pr close", repo));
    }
    // 値を取らない `-c` のあとの語は読み、本文は読まない。
    let review = |rest: &[&str]| noted(&[&["pr", "review", "3", "--comment"], rest].concat());
    let own = || pair("pr review", "o/from-origin");
    assert_eq!(review(&["-b", "-Rghp_secret/x"]), own());
    assert_eq!(review(&["-b", "https://github.com/x/y/pull/9"]), own());
    assert_eq!(review(&["-R", "x/y", "-b", "hi"]), pair("pr review", "x/y"));
    assert_eq!(
        noted(&["issue", "develop", "3", "-c", "-R", "x/y"]),
        pair("issue develop", "x/y")
    );
    for args in [
        ["pr", "merge", "3", "--subject", "-Rghp_secret/x"],
        ["label", "create", "bug", "-d", "-Rghp_secret/x"],
        ["label", "edit", "bug", "--description", "-Rghp_secret/x"],
        [
            "issue",
            "close",
            "3",
            "-c",
            "https://github.com/x/y/issues/2",
        ],
        [
            "issue",
            "close",
            "3",
            "--duplicate-of",
            "https://github.com/x/y/issues/2",
        ],
        ["release", "edit", "v1", "--notes-file", "-Rghp_secret/x"],
        // 知らない旗の値でも、空白のある文は読まない。
        ["pr", "review", "3", "-cb", "-Rghp_secret/x を見て"],
    ] {
        let kind = args[..2].join(" ");
        assert_eq!(noted(&args), pair(&kind, "o/from-origin"), "{args:?}");
    }
    // origin を見ないコマンドでは、空のまま。
    for args in [
        ["repo", "create", "-c", "-d", "-Rghp_secret/x"],
        ["repo", "edit", "o/x", "-d", "-Rghp_secret/x"],
        ["gist", "create", "a.txt", "-d", "-Rghp_secret/x"],
        ["gist", "create", "a.txt", "--desc", "-Rghp_secret/x"],
        ["project", "edit", "1", "-d", "-Rghp_secret/x"],
    ] {
        assert_eq!(noted(&args), pair(&args[..2].join(" "), ""), "{args:?}");
    }
    // `-d` が値を取らないコマンドでは、次の語を読む。
    assert_eq!(
        noted(&["pr", "create", "-d", "-R", "x/y"]),
        pair("pr create", "x/y")
    );
    assert_eq!(
        noted(&["pr", "merge", "3", "-m", "-d", "-R", "x/y"]),
        pair("pr merge", "x/y")
    );
    // 本文の中の `-R` は、リポジトリとして読まない。
    let body = "-Rghp_secret/x";
    assert_eq!(
        noted(&["pr", "create", "--body", body, "-R", "o/r"]),
        pair("pr create", "o/r")
    );
    assert_eq!(noted(&["ghp_secret", "ghp_secret"]), pair("other", ""));
}

#[tokio::test]
async fn projects_without_an_identity_are_launched_as_before() {
    let hash = |h: &Harness| {
        let mut spec = launched_spec(h);
        spec.session_id = None;
        deck_agent::launch_stamp("claude-code", &spec, at(T0)).settings_hash
    };
    let plain = harness_full(MemoryStore::default(), None, true, None, devices());
    plain.service.poll_works().unwrap();
    plain.start(SessionRole::Chat, "c1").await;
    let before = hash(&plain);

    // 名義はほかの owner のものだけ。
    let h = harness_of(&["o"], r#"{"someone": "bot"}"#);
    h.start(SessionRole::Chat, "c1").await;
    assert!(launched_spec(&h).env.is_empty());
    assert_eq!(hash(&h), before);

    // 名義を1つも決めていなければ、関門も置かない。
    let h = harness_of(&["o"], "{}");
    h.start(SessionRole::Chat, "c1").await;
    assert!(launched_spec(&h).env.is_empty());
    assert!(!h.home.path().join("it's gate").exists());
}

#[tokio::test]
async fn work_chat_and_dot_sessions_get_the_gate_but_other_devices_do_not() {
    let h = harness_of(&["o", "someone"], r#"{"o": "bot"}"#);
    let login = |h: &Harness| {
        let env = launched_spec(h).env;
        env.into_iter()
            .find_map(|(key, value)| (key == "DECK_GH_LOGIN").then_some(value))
    };
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(login(&h).as_deref(), Some("bot"));
    h.say("/v2/coordinators/global/messages", "見て", "d1")
        .await;
    assert_eq!(login(&h).as_deref(), Some("bot"));

    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert!(launched_spec(&h).env.is_empty());

    // リポジトリの分からない企画でも、GitHub Projects の owner の名義で確かめる。
    let h = harness_of(&[], r#"{"o": "bot"}"#);
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(login(&h).as_deref(), Some("bot"));

    // 企画の owner ごとに名義が違えば、どれで書くか決められないので、空の名義を渡して止める。
    let h = harness_of(&["o", "someone"], r#"{"o": "bot", "someone": "me"}"#);
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(login(&h).as_deref(), Some(""));
}

#[tokio::test]
async fn an_undecidable_login_stops_without_asking_github() {
    let mut gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "bot\n");
    for (key, value) in &mut gate.env {
        if key == "DECK_GH_LOGIN" {
            value.clear();
        }
    }
    assert_eq!(gate.gh(&["issue", "create"]).status.code(), Some(1));
    assert!(gate.calls().is_empty());
    assert!(gate.asks()[0].ask.contains("決められません"));
}

#[tokio::test]
async fn a_nested_gate_is_skipped_when_looking_for_the_real_gh() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    let other = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "bot\n");
    let first = |gate: &Gate| gate.env[0].1.split(':').next().unwrap().to_string();
    let path = format!(
        "{}:{}:relative::{}:/usr/bin:/bin",
        first(&other),
        first(&gate),
        gate.dir.display()
    );
    let mut command = gate.command(&["issue", "create"], Some("s"));
    assert!(command.env("PATH", path).status().unwrap().success());
    assert_eq!(gate.calls(), [CHECK, "<issue><create>"]);

    // 会話の PATH で `gh` と打てば、関門が先に見つかる。
    let env = gate.env.iter().map(|(key, value)| (key, value));
    let which = Command::new("sh")
        .args(["-c", "command -v gh"])
        .envs(env)
        .output();
    assert_eq!(
        String::from_utf8(which.unwrap().stdout).unwrap().trim(),
        format!("{}/gh", first(&gate))
    );
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(format!("{}/gh", first(&gate)))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o700);
}

#[tokio::test]
async fn forked_and_resumed_sessions_keep_the_gate() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    let id = SessionId(gate.session());
    gate.h.fork(&id, "f1").await;
    assert_eq!(launched_spec(&gate.h).env, gate.env);

    let folder = tempfile::tempdir().unwrap();
    let mut kept = session(&id.0, SessionState::Idle);
    kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    kept.role = Some(SessionRole::Work);
    kept.cwd = Some(folder.path().display().to_string());
    gate.h.emit(vec![DeckEvent::SessionUpdated(kept)]);
    gate.h.service.shutdown();
    let path = format!("/v2/sessions/{id}/messages");
    read::<SendOutcome>(gate.h.post(&path, &say("続き", "r1")).await).await;
    let spec = launched_spec(&gate.h);
    assert_eq!(spec.start, StartFrom::Resume(id));
    assert_eq!(spec.env, gate.env);
}

#[tokio::test]
async fn a_record_left_half_read_or_with_an_odd_folder_is_still_asked() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "other\n");
    let blocked = gate.h.home.path().join("it's gate/blocked");
    // 読んでいる途中で Deck が止まった形で、フォルダの名前が UTF-8 でないもの。
    let mut text =
        b"at=1\nsession=\ncwd=/tmp/\xff\nexpected=bot\nactual=other\nkind=api POST\nrepo=\n"
            .to_vec();
    std::fs::write(blocked.join(".reading-1-2"), &text).unwrap();
    // 形の違う記録は捨て、書いている途中のものには触らない。
    text.drain(..3);
    std::fs::write(blocked.join("3-4"), &text).unwrap();
    std::fs::write(blocked.join(".5-6.99"), "at=1").unwrap();
    assert_eq!(gate.asks().len(), 1);
    let left: Vec<_> = std::fs::read_dir(&blocked)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, [".5-6.99"]);

    // 切り替えのドレインの間は残し、次の版に任せる。
    let drain = serde_json::json!({ "secs": 60 });
    gate.gh(&["issue", "create"]);
    let response = gate.h.post(deck_service::DRAIN_PATH, &drain).await;
    assert!(response.status().is_success(), "{response:?}");
    assert_eq!(gate.asks().len(), 1);
    assert_eq!(std::fs::read_dir(&blocked).unwrap().count(), 2);
}

#[test]
fn a_broken_identity_file_is_refused_by_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    std::fs::write(&config, include_str!("../../../../config.example.json")).unwrap();
    std::fs::write(
        dir.path().join(deck_service::GH_IDENTITIES_FILE),
        r#"{"unknown-owner": "bot"}"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_deck-service"))
        .arg("--check")
        .arg(&config)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("unknown-owner"), "{said}");
}

#[tokio::test]
async fn sessions_of_an_archived_track_keep_the_gate() {
    let h = harness_of(&["o"], r#"{"o": "bot"}"#);
    let create = new_track("作業", vec![], "t1");
    let mut track: Track = read(h.post("/v2/tracks", &create).await).await;
    let mut request = start_request(SessionRole::Chat, "c1");
    request.target = BindingTarget::Track(track.id.clone());
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let before = launched_spec(&h).env;
    assert!(!before.is_empty());
    h.service.pump_runtime();

    track.archived_at = Some(at(T0));
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    h.advance(60);
    h.fork(&started.session.id, "f1").await;
    assert_eq!(launched_spec(&h).env, before);
}

#[tokio::test]
async fn a_login_that_cannot_be_compared_is_not_a_match() {
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    gate.set("login", "other\n");
    // `tr` も `cat` もない PATH。偽物は sh だけで動く形にする。
    let sh = ["/bin/sh", "/usr/bin/sh"]
        .into_iter()
        .find(|path| std::path::Path::new(path).exists())
        .unwrap();
    let fake = "#!/bin/sh\n[ \"$1\" = api ] && echo other && exit\necho written\n";
    let bare = gate.h.home.path().join("bare");
    let write = Command::new(sh)
        .args([
            "-c",
            "mkdir \"$1\" && printf %s \"$2\" >\"$1/gh\" && chmod 755 \"$1/gh\"",
            "sh",
        ])
        .arg(&bare)
        .arg(fake)
        .status();
    assert!(write.unwrap().success());
    let folder = gate.env[0].1.split(':').next().unwrap().to_string();
    let out = Command::new(sh)
        .arg(format!("{folder}/gh"))
        .args(["pr", "merge", "1"])
        .env("PATH", format!("{folder}:{}", bare.display()))
        .env("DECK_GH_LOGIN", "bot")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

/// 戻せる操作を聞かずに進める決まり（#810）と一緒に使っても、許可の決まり方は関門なしと同じ。許された
/// `gh` は、名義が違えば関門で止まる。
#[tokio::test]
async fn work_autonomy_judges_gh_the_same_behind_the_gate() {
    use deck_agent::{Verdict, Worktree};

    let folder = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(folder.path())
            .args(args)
            .status();
        assert!(status.unwrap().success());
    };
    git(&["init", "-q", "-b", "feature/x"]);
    git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
    // Deck が用意した worktree に見えるようにする。
    std::fs::write(folder.path().join(".git/deck-push-branch"), "feature/x\n").unwrap();

    // 会話の中と同じく、起こし直した作業の会話の設定で比べる。
    let gate = Gate::new(r#"{"o": "bot"}"#).await;
    let plain = harness_of(&["o"], "{}");
    let mut specs = Vec::new();
    for h in [&gate.h, &plain] {
        let bases = [("p".to_string(), ["develop".to_string()].into())].into();
        let settings = deck_service::WorkAutonomySettings::read(
            r#"{"projects": {"p": {"enabled": true}}}"#,
            &bases,
            &[],
        );
        h.service.enable_work_autonomy(settings.unwrap()).unwrap();
        let id = SessionId("kept".into());
        let mut kept = session(&id.0, SessionState::Unknown);
        kept.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        kept.role = Some(SessionRole::Work);
        kept.cwd = Some(folder.path().display().to_string());
        h.emit(vec![
            DeckEvent::SessionUpdated(kept),
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Project(ProjectId("p".into())),
                session: id.clone(),
            }),
        ]);
        let path = format!("/v2/sessions/{id}/messages");
        read::<SendOutcome>(h.post(&path, &say("続き", "r1")).await).await;
        specs.push(launched_spec(h));
    }
    let [gated, plain] = &specs[..] else {
        unreachable!()
    };
    // 違うのは足した環境変数だけで、許可の決まりも、実行役に渡す引数も同じ。
    let mut env = gated.env.clone();
    env.retain(|(key, _)| key != "PATH" && key != "DECK_GH_LOGIN");
    assert_eq!(gated.env.len(), env.len() + 2);
    assert_eq!(env, plain.env);
    assert!(gated.autonomy.is_some());
    assert_eq!(gated.autonomy, plain.autonomy);
    assert_eq!(
        deck_agent::claude_args(gated).unwrap(),
        deck_agent::claude_args(plain).unwrap()
    );

    let judge = |spec: &LaunchSpec, command: &str| {
        let tree = Worktree::launched(spec.cwd.clone(), spec.push_branch.as_deref());
        let input = serde_json::json!({ "command": command });
        let autonomy = spec.autonomy.as_ref().unwrap();
        autonomy.judge("Bash", &input, None, Some(&tree))
    };
    let create = "gh pr create --draft --base develop --title x --body y";
    for (command, expected) in [
        ("gh pr view --json number,url", Some(Verdict::Read)),
        (create, Some(Verdict::Write)),
        ("gh pr edit --body y", Some(Verdict::Write)),
        // 聞くもの。
        ("gh pr merge 1 --squash", None),
        ("gh issue comment 1 --body y", None),
        ("gh api repos/o/r/issues -f title=x", None),
    ] {
        let verdict = judge(gated, command);
        assert_eq!(verdict, judge(plain, command), "{command}");
        match expected {
            Some(expected) => assert_eq!(verdict, expected, "{command}"),
            None => assert!(matches!(verdict, Verdict::Ask(_)), "{command}: {verdict:?}"),
        }
    }

    gate.set("login", "other\n");
    let args: Vec<&str> = create.split(' ').skip(1).collect();
    // この決まりでは、`gh` の送り先を変える変数が空で渡る。
    let mut command = gate.command(&args, Some("kept"));
    command.env("GH_REPO", "").env("GH_HOST", "");
    assert_eq!(
        command.current_dir(folder.path()).status().unwrap().code(),
        Some(1)
    );
    assert_eq!(gate.calls(), [CHECK]);
    assert!(gate.asks()[0].ask.contains("リポジトリ: o/r"));
    assert!(
        gate.gh(&["pr", "view", "--json", "number,url"])
            .status
            .success()
    );
}
