//! #773：本物の deck-service を、委任された一時のユニットで動かし、bot の停止を終わりまで通す。
//!
//! ```sh
//! cargo test -p deck-service --test real_cgroup -- --ignored --test-threads=1
//! # 本体をユニットの1段下で動かす形（systemd 254 以上）
//! DECK_TEST_DELEGATE_SUBGROUP=deck cargo test -p deck-service --test real_cgroup -- --ignored --test-threads=1
//! ```
//!
//! 利用者単位の systemd（`systemd-run --user`）と cgroup v2 が要るので、普段は飛ばす。ユニットは `deck-test-…` の
//! 名前で試験が自分で起こし、自分で終わらせる。`claude` と `gh` は偽物で、認証も通信も使わない。

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const TOKEN: &str = "deck-test-token-0123456789abcdef0123456789abcdef";

/// 発言ごとに1ターンを終える `claude`。`LEAVE` を含む発言では、`setsid` した子孫を残す。`QUIT` なら自分も終わる。
const CLAUDE: &str = r#"#!/usr/bin/env -S python3 -I
import json, os, subprocess, sys
if "--version" in sys.argv:
    print("2.0.0 (Claude Code)"); sys.exit()
if "--input-format" not in sys.argv:  # 会話でない呼び出し（外のセッションの一覧など）
    print("[]"); sys.exit()
here = os.path.dirname(os.path.abspath(__file__))
with open(here + "/launches", "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\n")
def say(value):
    print(json.dumps(value), flush=True)
for line in sys.stdin:
    message = json.loads(line)
    if message.get("type") == "control_request":
        say({"type": "control_response", "response": {
            "subtype": "success", "request_id": message["request_id"], "response": {}}})
    if message.get("type") != "user":
        continue
    with open(here + "/said", "a") as log:
        log.write(json.dumps(message["message"]["content"], ensure_ascii=False) + "\n")
    if "LEAVE" in line:
        subprocess.Popen(["sleep", "600"], start_new_session=True, stdin=subprocess.DEVNULL,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    say({"type": "result", "subtype": "success", "is_error": False})
    say({"type": "system", "subtype": "session_state_changed", "state": "idle"})
    if "QUIT" in line:
        sys.exit()
"#;

struct Deck {
    dir: tempfile::TempDir,
    port: u16,
    unit: String,
    requests: u32,
}

impl Deck {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        let at = |name: &str| dir.path().join(name);
        for name in ["bin", "data", "home", "worktrees"] {
            fs::create_dir(at(name)).unwrap();
        }
        for (name, body) in [("claude", CLAUDE), ("gh", "#!/bin/sh\nexit 1\n")] {
            let path = at("bin").join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(at("token"), TOKEN).unwrap();
        let config = json!({
            "bind": [format!("127.0.0.1:{port}")],
            "data_dir": at("data"),
            "host_id": "test",
            "worktree_root": at("worktrees"),
            "api_token_file": at("token"),
            "projects": [],
        });
        fs::write(at("config.json"), config.to_string()).unwrap();
        for private in ["token", "config.json", "data"] {
            let mode = if private == "data" { 0o700 } else { 0o600 };
            fs::set_permissions(at(private), fs::Permissions::from_mode(mode)).unwrap();
        }
        Self {
            dir,
            port,
            unit: String::new(),
            requests: 0,
        }
    }

    /// 新しいユニットで起こす。名前の逆斜線は、ユニットの名前の決まりの書き方（`\x2d` は `-`）。
    fn start(&mut self, name: &str, ready: bool, properties: &[&str]) {
        self.end();
        self.unit = format!("deck\\x2dtest-{}-{name}.service", std::process::id());
        let at = |name: &str| self.dir.path().join(name).display().to_string();
        let mut command = Command::new("systemd-run");
        command.args(["--user", "--quiet", "--collect", "--unit", &self.unit]);
        for property in ["KillMode=mixed", "TimeoutStopSec=20", "RuntimeMaxSec=600"]
            .iter()
            .chain(properties)
        {
            command.args(["-p", property]);
        }
        if ready {
            command.args(["-p", "Delegate=yes", "-E", "DECK_EXEC_CGROUP=1"]);
            let below = std::env::var("DECK_TEST_DELEGATE_SUBGROUP");
            if let Some(name) = below.ok().filter(|name| !name.is_empty()) {
                command.args(["-p", &format!("DelegateSubgroup={name}")]);
            }
        }
        let done = command
            .args(["-E", &format!("PATH={}:/usr/bin:/bin", at("bin"))])
            .args(["-E", &format!("HOME={}", at("home"))])
            .arg(env!("CARGO_BIN_EXE_deck-service"))
            .arg(at("config.json"))
            .status()
            .unwrap();
        assert!(done.success(), "一時のユニットを起こせない");
        self.wait_ready();
    }

    fn wait_ready(&self) {
        until("Service が答えない", 40, || {
            self.call("GET", "/v2/state", None).is_ok()
        });
    }

    fn systemctl(&self, args: &[&str]) {
        let done = Command::new("systemctl")
            .arg("--user")
            .args(args)
            .arg(&self.unit)
            .status()
            .unwrap();
        assert!(done.success(), "systemctl {args:?}");
    }

    /// 同じユニットのまま再起動する。`crash` なら、本体だけを落としてから起こす。
    fn restart(&self, crash: bool) {
        if crash {
            self.systemctl(&["kill", "--kill-whom=main", "--signal=KILL"]);
            until("本体が落ちない", 20, || {
                self.call("GET", "/v2/state", None).is_err()
            });
        }
        self.systemctl(&["restart"]);
        self.wait_ready();
    }

    fn end(&mut self) {
        if self.unit.is_empty() {
            return;
        }
        for args in [&["stop"][..], &["reset-failed"]] {
            let _ = Command::new("systemctl")
                .arg("--user")
                .args(args)
                .arg(&self.unit)
                .stderr(std::process::Stdio::null())
                .status();
        }
        assert!(self.unit_cgroup().is_none(), "ユニットの cgroup が残った");
        self.unit.clear();
    }

    /// 動いているユニットの cgroup のフォルダ。
    fn unit_cgroup(&self) -> Option<PathBuf> {
        let shown = Command::new("systemctl")
            .args(["--user", "show", "-p", "ControlGroup", "--value"])
            .arg(&self.unit)
            .output()
            .unwrap();
        let path = String::from_utf8(shown.stdout).unwrap();
        let dir = Path::new("/sys/fs/cgroup").join(path.trim().trim_start_matches('/'));
        (!path.trim().is_empty() && dir.is_dir()).then_some(dir)
    }

    /// 実行の cgroup（`deck-exec-…/e-…`）。
    fn cells(&self) -> Vec<PathBuf> {
        let list = |dir: &Path, prefix: &str| -> Vec<PathBuf> {
            fs::read_dir(dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
                .map(|e| e.path())
                .collect()
        };
        list(
            &self.unit_cgroup().expect("ユニットが動いていない"),
            "deck-exec-",
        )
        .iter()
        .flat_map(|root| list(root, "e-"))
        .collect()
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut command = Command::new("curl");
        command
            .args(["-sS", "--fail-with-body", "-m", "20", "-X", method])
            .args(["-H", &format!("Authorization: Bearer {TOKEN}")])
            .args(["-H", "Content-Type: application/json"]);
        if let Some(body) = body {
            command.args(["-d", &body.to_string()]);
        }
        let output = command
            .arg(format!("http://127.0.0.1:{}{path}", self.port))
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        if !output.status.success() {
            return Err(text);
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// 企画をまたぐ dot に話しかけ、ターンが始まるのを待つ。
    fn say(&mut self, text: &str) {
        self.requests += 1;
        let body = json!({ "text": text, "idempotency_key": format!("say-{}", self.requests) });
        self.call("POST", "/v2/coordinators/global/messages", Some(&body))
            .unwrap();
        until("発言が渡らない", 30, || {
            self.lines("said").iter().any(|l| l.contains(text))
        });
    }

    fn lines(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("bin").join(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn status(&self) -> Value {
        self.call("GET", "/v2/bot-control", None).unwrap()
    }

    fn command(&mut self, op: &str, extra: Value) {
        self.requests += 1;
        let mut body = json!({
            "op": op,
            "request_id": format!("r-{}", self.requests),
            "expected_revision": self.status()["revision"],
        });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.call("POST", "/v2/bot-control", Some(&body)).unwrap();
    }

    fn pause(&mut self) {
        self.command("pause", json!({ "handoff_mode": "none" }));
    }

    fn wait_paused(&self, secs: u64) {
        until("停止済みにならない", secs, || {
            self.status()["phase"] == "paused"
        });
    }

    /// 停止済みを妨げている理由のコードを待つ。
    fn wait_held_by(&self, code: &str) {
        until(code, 30, || {
            let status = self.status();
            assert_ne!(status["phase"], "paused", "{status}");
            let left = status["unresolved"].as_array().cloned().unwrap_or_default();
            left.iter().any(|item| item["code"] == code)
        });
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.unit.is_empty() {
            let _ = Command::new("journalctl")
                .args(["--user", "--no-pager", "-n", "40", "-u", &self.unit])
                .status();
        }
        // 残した子孫も含めて、自分のユニットの全員を終わらせる。
        if let Some(dir) = (!self.unit.is_empty())
            .then(|| self.unit_cgroup())
            .flatten()
        {
            let _ = fs::write(dir.join("cgroup.kill"), "1");
        }
        if !std::thread::panicking() {
            self.end();
        } else if !self.unit.is_empty() {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", &self.unit])
                .status();
        }
    }
}

fn until(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// dot を1回動かす → 停止 → 待機のあと終わる → 停止済み → 再起動しても停止済みのまま → 再開 → 同じ会話の続き。
/// 離れた子孫（`setsid`）も、待機を終えるときに一緒に終わる。ユニットの名前には逆斜線が入っている。
#[test]
#[ignore = "利用者単位の systemd と cgroup v2 が要る"]
fn a_pause_is_carried_through_to_the_resume() {
    let mut deck = Deck::new();
    deck.start("a", true, &[]);
    assert!(deck.unit.contains('\\'));
    deck.say("一つ目 LEAVE");
    assert_eq!(deck.cells().len(), 1);
    deck.pause();
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(deck.status()["phase"], "pausing", "待機が60秒に満たない");
    deck.wait_paused(120);
    until("実行の cgroup が残った", 10, || {
        deck.cells().is_empty()
    });
    assert_eq!(deck.lines("launches").len(), 1);

    deck.restart(false);
    assert_eq!(deck.status()["phase"], "paused");
    deck.command("resume", json!({ "confirm": true }));
    assert_eq!(deck.status()["phase"], "running");
    deck.say("二つ目");
    let launches = deck.lines("launches");
    assert_eq!(launches.len(), 2);
    assert!(launches[1].contains("--resume"), "{}", launches[1]);
    // 前の起動は、実行の親が空だと確かめられる。
    deck.pause();
    deck.wait_paused(120);
    let prior = &deck.status()["prior_boots"];
    assert_eq!((&prior["ended"], &prior["unknown"]), (&json!(1), &json!(0)));
}

/// 直接の子が自分で終わり、離れた子孫だけが残っていても、停止の途中に終えて停止済みになる。
#[test]
#[ignore = "利用者単位の systemd と cgroup v2 が要る"]
fn descendants_left_by_a_run_that_ended_by_itself_do_not_hold_the_pause() {
    let mut deck = Deck::new();
    deck.start("e", true, &[]);
    deck.say("一つ目 LEAVE QUIT");
    std::thread::sleep(Duration::from_secs(3));
    let [cell] = <[PathBuf; 1]>::try_from(deck.cells()).unwrap();
    let left = fs::read_to_string(cell.join("cgroup.procs")).unwrap();
    assert_eq!(left.lines().count(), 1, "残っているのは子孫だけ");
    deck.pause();
    deck.wait_paused(120);
    until("実行の cgroup が残った", 10, || {
        deck.cells().is_empty()
    });
}

/// 同じユニットのまま Service だけが落ちて、実行の子孫が残る。`ready` なら残っていると分かり、いなくなれば停止済みに
/// なる。`off` は残っているとも終わったとも言えず、停止済みにならない。
#[test]
#[ignore = "利用者単位の systemd と cgroup v2 が要る"]
fn a_crash_in_the_same_unit_is_judged_by_the_execution_cgroup() {
    let mut deck = Deck::new();
    // 本体が落ちても、残りの全員を systemd に終わらせない。
    deck.start("b", true, &["KillMode=process"]);
    deck.say("一つ目 LEAVE");
    let [cell] = <[PathBuf; 1]>::try_from(deck.cells()).unwrap();
    deck.restart(true);
    deck.pause();
    deck.wait_held_by("bot_pause_prior_boot_alive");
    fs::write(cell.join("cgroup.kill"), "1").unwrap();
    deck.wait_paused(60);
    assert_eq!(deck.status()["prior_boots"]["ended"], 1);
    deck.command("resume", json!({ "confirm": true }));

    // 2行のないユニット。前の Service（違うユニット）は、実行を起こしていない。
    deck.start("c", false, &[]);
    deck.say("二つ目");
    deck.restart(false);
    deck.pause();
    deck.wait_held_by("bot_pause_prior_boot_unverified");
    // 違うユニットからは、前のユニットの cgroup がなくなったことで確かめられる。
    deck.start("d", true, &[]);
    deck.wait_paused(60);
}
