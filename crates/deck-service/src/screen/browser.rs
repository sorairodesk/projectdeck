//! 画面なしの Chrome を1つ起こし、CDP（Chrome DevTools Protocol）を管で話す。
//!
//! - `--remote-debugging-pipe` で動かし、操作用のポートを開けない。ほかのプロセスからも、開いたページからも
//!   操作できない。fd 3 と 4 は `sh` の付け替えで渡す（unsafe が要らない）。
//! - Deck が KILL されても、管が切れると Chrome は自分で終わる。
//! - sandbox は外さない（ページから PC を守っているのはこれ）。起こせなければ、使えないと返す。
//! - 大きすぎる返事と読めない知らせは、その1つだけを捨てる（ページの書いたもので、ブラウザを止めない）。
//! - 使い捨てのフォルダ（0700）を `HOME` とプロフィールにし、終わったら消す。

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process};
use serde_json::{Value, json};

/// 1つの呼び出しの返事を待つ長さ。
pub const CALL_WAIT: Duration = Duration::from_secs(20);
/// 閉じるように言ってから、KILL を送るまで待つ長さ。
const CLOSE_WAIT: Duration = Duration::from_secs(3);
/// KILL のあと、使い捨てのフォルダを消せるまで待つ長さ。
const CLEAN_WAIT: Duration = Duration::from_secs(3);
/// 1つの返事の大きさの上限（読み解くと、この 10 倍ほどのメモリを使う）。写真は 6 MB に収まる。
const MESSAGE_MAX: usize = 16 * 1024 * 1024;
/// 起こせなかったときに見せる、Chrome の言い分の長さ。
const COMPLAINT_CHARS: usize = 400;

/// Chrome に付ける旗。通信を出口（[`super::exit`]）だけにするものは、どれも欠かさない：
///
/// - `--proxy-bypass-list=<-loopback>`：ないと、loopback への通信が出口を通らない。
/// - WebRTC の2つ：UDP は出口を通らないので、出さない。`headless_shell` で効くのは `force-` の付くほう。
/// - `--host-resolver-rules`・`--disable-quic`：名前を引きに行かず、UDP の HTTP を使わない。
///
/// `--disable-popup-blocking` は、別の窓からの逃げ道も確かめられるように付ける（開いた窓は、こちらで閉じる）。
pub(super) const FLAGS: [&str; 24] = [
    "--headless",
    "--remote-debugging-pipe",
    "--proxy-bypass-list=<-loopback>",
    "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
    "--webrtc-ip-handling-policy=disable_non_proxied_udp",
    "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1",
    "--disable-quic",
    "--disable-extensions",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-domain-reliability",
    "--disable-sync",
    "--disable-breakpad",
    "--disable-crash-reporter",
    "--disable-dev-shm-usage",
    "--disable-gpu",
    "--disable-popup-blocking",
    "--disk-cache-size=33554432",
    "--hide-scrollbars",
    "--mute-audio",
    "--no-default-browser-check",
    "--no-first-run",
    "--no-service-autorun",
    "--password-store=basic",
];

/// ブラウザからの知らせ（返事でないもの）を受ける。返した命令は、返事を待たずに送る。管を読むスレッドで
/// 呼ぶので、待つことをしない。
pub type OnEvent = Box<dyn Fn(&Value) -> Vec<Order> + Send>;

/// 返事を待たずに送る命令：タブ（なければブラウザ）・名前・引数。
pub type Order = (Option<String>, &'static str, Value);

/// 使い捨てのフォルダの置き場所と、そこで動いているブラウザ（起こしている途中のものも）。
pub struct Nest {
    dir: PathBuf,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    /// もう起こさない。
    closed: bool,
    browsers: Vec<Weak<Browser>>,
}

impl Nest {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            held: Mutex::default(),
        }
    }

    /// 動いているものを全部すぐ止め、これからは起こさない（Deck を止めるとき）。Chrome の返事を待っている
    /// 呼び出しは、すぐ失敗して終わる。
    pub fn close(&self) {
        let browsers = {
            let mut held = lock(&self.held);
            held.closed = true;
            std::mem::take(&mut held.browsers)
        };
        for browser in browsers.iter().filter_map(Weak::upgrade) {
            browser.kill();
        }
    }

    fn add(&self, browser: &Arc<Browser>) -> Result<(), String> {
        let mut held = lock(&self.held);
        if held.closed {
            return Err("Deck を止めている途中なので、ブラウザは起こさない".into());
        }
        held.browsers.retain(|one| one.strong_count() > 0);
        held.browsers.push(Arc::downgrade(browser));
        Ok(())
    }
}

/// 動いているブラウザ。手放すと止めて、使い捨てのフォルダを消す。
pub struct Browser {
    child: Mutex<Child>,
    /// プロセスのまとまりの番号。
    group: u32,
    pipe: Arc<Pipe>,
    dir: PathBuf,
}

/// Chrome へ書く側と、返事を待っている呼び出し。
struct Pipe {
    input: Mutex<ChildStdin>,
    /// 切れたら `None`。
    waiting: Mutex<Option<HashMap<u64, Sender<Value>>>>,
    next: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pipe {
    fn send(&self, id: u64, order: &Order) -> io::Result<()> {
        let (session, method, params) = order;
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        lock(&self.input).write_all(&bytes)
    }

    fn next(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }
}

impl Browser {
    /// `chrome` を起こす。通信は `127.0.0.1:<proxy>` だけを通す。使い捨てのフォルダは `nest` に作る。
    pub fn launch(
        chrome: &Path,
        nest: &Nest,
        proxy: u16,
        on_event: OnEvent,
    ) -> Result<Arc<Self>, String> {
        let flags = FLAGS.map(String::from).into_iter();
        Self::launch_with(
            chrome,
            nest,
            flags.chain([format!("--proxy-server=http://127.0.0.1:{proxy}")]),
            on_event,
        )
    }

    /// 旗を渡して起こす（試験で、絞りを外したときと比べるため）。
    pub(super) fn launch_with(
        chrome: &Path,
        nest: &Nest,
        flags: impl Iterator<Item = String>,
        on_event: OnEvent,
    ) -> Result<Arc<Self>, String> {
        let dir = new_dir(&nest.dir).map_err(|error| format!("{}: {error}", nest.dir.display()))?;
        let started = spawn(chrome, &dir, flags);
        let (mut child, input, output) = match started {
            Ok(started) => started,
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(format!("Chrome を起こせない: {error}"));
            }
        };
        let pipe = Arc::new(Pipe {
            input: Mutex::new(input),
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicU64::new(1),
        });
        let reading = Arc::clone(&pipe);
        let spawned = thread::Builder::new()
            .name("deck-screen-cdp".into())
            .spawn(move || read(output, &reading, &on_event));
        let group = child.id();
        if let Err(error) = spawned {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("Chrome を読むスレッドを起こせない: {error}"));
        }
        let browser = Arc::new(Self {
            child: Mutex::new(child),
            group,
            pipe,
            dir,
        });
        // 返事を待つ前に加える（返事をしない Chrome も、[`Nest::close`] ですぐ止まるように）。
        nest.add(&browser).inspect_err(|_| browser.kill())?;
        match browser.call(None, "Browser.getVersion", json!({})) {
            Ok(_) => Ok(browser),
            Err(_) => Err(browser.complaint()),
        }
    }

    fn stderr(&self) -> String {
        let text = fs::read(self.dir.join(STDERR)).unwrap_or_default();
        String::from_utf8_lossy(&text).into_owned()
    }

    /// 起こせなかったわけ。
    fn complaint(&self) -> String {
        if self.stderr().contains("No usable sandbox") {
            return "この PC では Chrome を sandbox 付きで起こせないので、使えない".into();
        }
        format!("Chrome を起こせない: {}", self.said())
    }

    /// Chrome が標準エラーに書いた最後の行。
    pub(super) fn said(&self) -> String {
        let text = self.stderr();
        let last = text.lines().rev().find(|line| !line.trim().is_empty());
        let last = crate::redact::redacted(last.unwrap_or("何も言っていない"));
        last.chars().take(COMPLAINT_CHARS).collect()
    }

    /// `method` を呼び、返事を待つ。`session` はタブ（なければブラウザ）。返事が来なければ、ブラウザごと止める。
    pub fn call(
        &self,
        session: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> Result<Value, String> {
        self.call_within(session, method, params, CALL_WAIT)?
            .ok_or_else(|| {
                self.kill();
                format!("{method}: ブラウザが返事をしないので、止めた")
            })
    }

    /// `method` を呼び、返事を `wait` まで待つ。来なければ `None`（ブラウザはそのまま）。
    pub fn call_within(
        &self,
        session: Option<&str>,
        method: &'static str,
        params: Value,
        wait: Duration,
    ) -> Result<Option<Value>, String> {
        let gone = || format!("{method}: ブラウザが止まっている");
        let id = self.pipe.next();
        let (to, from) = channel();
        lock(&self.pipe.waiting)
            .as_mut()
            .ok_or_else(gone)?
            .insert(id, to);
        let order = (session.map(str::to_owned), method, params);
        self.pipe.send(id, &order).map_err(|_| gone())?;
        match from.recv_timeout(wait) {
            Ok(mut answer) => match answer.get("error") {
                Some(error) => Err(format!(
                    "{method}: {}",
                    error["message"].as_str().unwrap_or("失敗した")
                )),
                None => Ok(Some(answer["result"].take())),
            },
            Err(RecvTimeoutError::Timeout) => {
                if let Some(waiting) = lock(&self.pipe.waiting).as_mut() {
                    waiting.remove(&id);
                }
                Ok(None)
            }
            Err(RecvTimeoutError::Disconnected) => Err(gone()),
        }
    }

    /// まだ話せるか。
    pub fn is_alive(&self) -> bool {
        lock(&self.pipe.waiting).is_some()
    }

    #[cfg(test)]
    pub fn group(&self) -> u32 {
        self.group
    }

    /// すぐ止める。
    pub fn kill(&self) {
        // 番号が使い回されないように、まだ回収していないあいだだけ送る。
        let mut child = lock(&self.child);
        if let Some(group) = i32::try_from(self.group).ok().and_then(Pid::from_raw)
            && self.group > 1
        {
            let _ = kill_process_group(group, Signal::KILL);
        }
        let _ = child.kill();
        *lock(&self.pipe.waiting) = None;
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if self.is_alive() {
            let id = self.pipe.next();
            let _ = self.pipe.send(id, &(None, "Browser.close", json!({})));
            let until = Instant::now() + CLOSE_WAIT;
            // 管が切れたら終わっている（回収は下でするので、番号はまだ使い回されない）。
            while self.is_alive() && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
        }
        self.kill();
        let _ = lock(&self.child).wait();
        remove_socket(&self.dir);
        let until = Instant::now() + CLEAN_WAIT;
        // 親を失った孫が書き終わるまで、少しのあいだ消せないことがある。
        while fs::remove_dir_all(&self.dir).is_err() && self.dir.exists() && Instant::now() < until
        {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Chrome の標準エラーの置き場所（使い捨てのフォルダの中）。
const STDERR: &str = "stderr.log";

fn spawn(
    chrome: &Path,
    dir: &Path,
    flags: impl Iterator<Item = String>,
) -> io::Result<(Child, ChildStdin, ChildStdout)> {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "exec \"$0\" \"$@\" 3<&0 4>&1 </dev/null >/dev/null"])
        .arg(chrome)
        .args(flags)
        .arg(format!("--user-data-dir={}", dir.join(PROFILE).display()))
        .arg("about:blank")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("LANG", "ja_JP.UTF-8")
        .current_dir(dir)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(File::create(dir.join(STDERR))?);
    if let Some(zone) = std::env::var_os("TZ") {
        command.env("TZ", zone);
    }
    let mut child = command.spawn()?;
    match (child.stdin.take(), child.stdout.take()) {
        (Some(input), Some(output)) => Ok((child, input, output)),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            Err(io::Error::other("管がない"))
        }
    }
}

/// 切れるまで読み、返事を待っている呼び出しに渡す。
fn read(output: ChildStdout, pipe: &Pipe, on_event: &OnEvent) {
    let mut reader = BufReader::with_capacity(256 * 1024, output);
    let failed = |id: Option<u64>, why: &str| json!({"id": id, "error": {"message": why}});
    loop {
        let mut bytes = Vec::new();
        let value = match read_message(&mut reader, &mut bytes, MESSAGE_MAX) {
            Ok(Got::Whole) => parse(&mut bytes)
                .unwrap_or_else(|| failed(id_of(&bytes), "ブラウザの返事を読めない")),
            Ok(Got::TooBig) => failed(id_of(&bytes), "ページが大きすぎて読めない"),
            Ok(Got::End) | Err(_) => break,
        };
        drop(bytes);
        if let Some(id) = value["id"].as_u64() {
            let to = lock(&pipe.waiting).as_mut().and_then(|all| all.remove(&id));
            if let Some(to) = to {
                let _ = to.send(value);
            }
            continue;
        }
        for order in on_event(&value) {
            let _ = pipe.send(pipe.next(), &order);
        }
    }
    // 待っている呼び出しを、すぐ終わらせる。読むのをやめると管が切れ、Chrome も終わる。
    *lock(&pipe.waiting) = None;
}

#[derive(Debug, PartialEq, Eq)]
enum Got {
    Whole,
    /// `max` より大きいので、残りは読み捨てた。
    TooBig,
    End,
}

/// NUL までの1つを `out` に読む（`max` まで）。
fn read_message(reader: &mut impl BufRead, out: &mut Vec<u8>, max: usize) -> io::Result<Got> {
    let mut too_big = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(Got::End);
        }
        let end = chunk.iter().position(|byte| *byte == 0);
        let len = end.unwrap_or(chunk.len());
        let kept = len.min(max - out.len());
        out.extend_from_slice(&chunk[..kept]);
        too_big |= kept < len;
        reader.consume(len + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(if too_big { Got::TooBig } else { Got::Whole });
        }
    }
}

/// 読めなかった返事の番号（Chrome は頭に書く）。
fn id_of(bytes: &[u8]) -> Option<u64> {
    let rest = bytes.strip_prefix(br#"{"id":"#)?;
    let len = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    std::str::from_utf8(&rest[..len]).ok()?.parse().ok()
}

/// Chrome は、ページの文の片割れのサロゲート（絵文字を途中で切ったもの）を `\ud83d` のまま書く。JSON としては
/// 読めないので、そのときだけ U+FFFD に替えて読み直す。
fn parse(bytes: &mut [u8]) -> Option<Value> {
    if let Ok(value) = serde_json::from_slice(bytes) {
        return Some(value);
    }
    let unit = |bytes: &[u8], at: usize| {
        let hex = bytes.get(at..at + 6)?.strip_prefix(br"\u")?;
        u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    };
    let mut at = 0;
    while at < bytes.len() {
        at += match unit(bytes, at) {
            _ if bytes[at] != b'\\' => 1,
            None => 2,
            Some(0xD800..=0xDBFF) if matches!(unit(bytes, at + 6), Some(0xDC00..=0xDFFF)) => 12,
            Some(0xD800..=0xDFFF) => {
                bytes[at + 2..at + 6].copy_from_slice(b"fffd");
                6
            }
            Some(_) => 6,
        };
    }
    serde_json::from_slice(bytes).ok()
}

/// プロフィールの置き場所（使い捨てのフォルダの中）。
const PROFILE: &str = "profile";

/// Chrome は、二重に起こさないためのソケットを `/tmp` の自分のフォルダに置き、プロフィールからそこへリンクする。
/// KILL されると残るので、消す。
fn remove_socket(dir: &Path) {
    let Ok(socket) = fs::read_link(dir.join(PROFILE).join("SingletonSocket")) else {
        return;
    };
    let Some(own) = socket.parent() else { return };
    let name = own.file_name().and_then(|name| name.to_str()).unwrap_or("");
    // リンクの先は Chrome が書いたものなので、Chrome のフォルダに見えるときだけ消す。
    if own.parent() == Some(Path::new("/tmp"))
        && ["com.google.", "org.chromium."]
            .iter()
            .any(|head| name.starts_with(head))
    {
        let _ = fs::remove_dir_all(own);
    }
}

/// 使い捨てのフォルダを作る。名前の頭は Deck のプロセスの番号（[`remove_leftovers`]）。
fn new_dir(dirs: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dirs)?;
    // tempfile は 0700 で作る。
    let dir = tempfile::Builder::new()
        .prefix(&format!("{}-", std::process::id()))
        .rand_bytes(16)
        .tempdir_in(dirs)?;
    Ok(dir.keep())
}

/// 前の Deck が落ちて残した、使い捨てのフォルダを消す。版の切り替えで並んで動いている Deck のものは残す。
/// 番号が使い回されて別のプロセスがいるあいだは残り、そのプロセスが終わったあとの回に消える。
pub fn remove_leftovers(dirs: &Path) {
    for entry in fs::read_dir(dirs).into_iter().flatten().flatten() {
        if owner_is_gone(&entry.file_name()) {
            remove_socket(&entry.path());
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// `<プロセスの番号>-…` という名前のものを作ったプロセスが、もういないか。
pub fn owner_is_gone(name: &OsStr) -> bool {
    let owner = name
        .to_str()
        .and_then(|name| name.split_once('-'))
        .and_then(|(pid, _)| pid.parse::<u32>().ok());
    owner.is_some_and(|pid| pid != std::process::id() && is_gone(pid))
}

fn is_gone(pid: u32) -> bool {
    let pid = i32::try_from(pid).ok().and_then(Pid::from_raw);
    pid.is_none_or(|pid| test_kill_process(pid) == Err(Errno::SRCH))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_an_emoji_is_read() {
        for (sent, want) in [
            (r#"{"a":"\ud83d"}"#, "\u{fffd}"),
            (r#"{"a":"\ud83d\ude00\udc00x"}"#, "😀\u{fffd}x"),
            (r#"{"a":"\ud83d\\ude00"}"#, "\u{fffd}\\ude00"),
            (r#"{"a":"\\ud83d"}"#, "\\ud83d"),
        ] {
            let value = parse(&mut sent.as_bytes().to_vec()).unwrap();
            assert_eq!(value["a"], want, "{sent}");
        }
        assert_eq!(parse(&mut br#"{"a":\ud83"#.to_vec()), None);
        assert_eq!(parse(&mut b"\\".to_vec()), None);
    }

    /// 大きすぎる1つだけを捨てて、次から読める。
    #[test]
    fn a_big_message_is_skipped() {
        let sent = b"{\"id\":12,\"result\":1}\0{}\0last";
        let mut reader = BufReader::with_capacity(3, &sent[..]);
        let mut next = |max| {
            let mut out = Vec::new();
            let got = read_message(&mut reader, &mut out, max).unwrap();
            (got, out)
        };
        let (got, bytes) = next(10);
        assert_eq!((got, id_of(&bytes)), (Got::TooBig, Some(12)));
        assert_eq!(next(2), (Got::Whole, b"{}".to_vec()));
        assert_eq!(next(10).0, Got::End);
        assert_eq!(id_of(b"{\"method\":1}"), None);
    }
}
