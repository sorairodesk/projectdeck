//! 擬似端末につないだシェル1つ。起こす、読む、打つ、閉じる。
//!
//! 読むのは裏のタスクで、出力はいつも [`Ring`] に溜まる。画面は [`Terminal::attach`] でつなぎ、
//! [`View::next`] で続きを受け取る。同時につながる画面は1つで、後からつないだ方が取る。
//!
//! 溜める量より速く出力が来たときの扱いは、画面がつながっているかで変わる。
//!
//! - つながっている：画面が受け取るまで、擬似端末を読むのを止める。シェルの側の書き込みが待つので、
//!   途中が抜けることも、メモリが増えることもない。
//! - つながっていない：読み続けて、古いものを捨てる。見ていない間に止まったままにしないため。
//!
//! 閉じ方は [`close_session`] に書く。持ち主の [`Terminal`] が捨てられたときも、同じ閉じ方をする。

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pty_process::{OwnedReadPty, OwnedWritePty};
use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::{
    InputModes, OptionalActions, Winsize, tcgetattr, tcgetpgrp, tcsetattr, tcsetwinsize,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::watch;
use tokio::time::Instant;

use super::ring::{CAPACITY, Replay, Ring};

/// 1回に読む量。
const CHUNK: usize = 16 * 1024;
/// 送ったが、画面がまだ受け取ったと言っていない量の上限。超えたら読むのを止める。
pub const MAX_LAG: u64 = 512 * 1024;
/// シェルが終わったあと、[`MAX_LAG`] に足して読んでよい量。カーネルが持っている残りを読み切るための分。
/// 画面が受け取り自体を止めているときに、古いものを捨てて読む量の上限も同じ。
const LAST_LAG: u64 = 64 * 1024;
/// 古いものを捨てて読むとき、続きがもう来ないとみなすまで。
const LAST_READ: Duration = Duration::from_millis(20);
/// HUP を送ってから KILL を送るまで。
pub const GRACE: Duration = Duration::from_secs(5);
/// KILL を送ってから、残っていてもあきらめるまで。
const GIVE_UP: Duration = Duration::from_secs(2);
/// 閉じる間に、残りを見直す間隔。
const RECHECK: Duration = Duration::from_millis(100);
/// シェルが終わったあと、最後の出力を読み切るのに待つ時間。画面が受け取るのを待ちながら読む分と、古いものを
/// 捨てて読む分の、それぞれの上限。
const LAST_OUTPUT: Duration = Duration::from_millis(500);

/// `setpriv`（util-linux）の置き場所。`PATH` は使わない（利用者の足したフォルダを先に見るため）。
const SETPRIV: [&str; 2] = ["/usr/bin/setpriv", "/bin/setpriv"];

/// 起こすもの。
#[derive(Debug, Clone)]
pub struct Spawn {
    /// ログインシェル（絶対パス）。
    pub shell: PathBuf,
    /// 始めるフォルダ。使ってよい場所かは、呼ぶ側が先に確かめる。
    pub dir: PathBuf,
    /// 渡す環境変数の全部（[`super::env::shell_env`]）。
    pub env: Vec<(OsString, OsString)>,
    pub size: Size,
}

/// 窓の大きさ（文字の数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Size {
    /// 0 や大きすぎる値で、全画面のプログラムが落ちたりメモリを使い切ったりしないようにする。
    fn winsize(self) -> Winsize {
        Winsize {
            ws_row: self.rows.clamp(1, 1000),
            ws_col: self.cols.clamp(1, 1000),
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}

/// 開けないわけ。
#[derive(Debug)]
pub enum OpenError {
    /// `setpriv` がない。権限を上げられない形で起こせないので、開かない。
    NoSetpriv,
    /// シェルが絶対パスでないか、ファイルがない。
    NoShell(PathBuf),
    /// 始めるフォルダがない。
    NoDir(PathBuf),
    /// 擬似端末を作れないか、起こせない。
    Failed(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSetpriv => {
                write!(
                    f,
                    "setpriv がないので、端末を開けない（util-linux を入れる）"
                )
            }
            Self::NoShell(shell) => write!(f, "シェルがない: {}", shell.display()),
            Self::NoDir(dir) => write!(f, "フォルダがない: {}", dir.display()),
            Self::Failed(why) => write!(f, "端末を開けない: {why}"),
        }
    }
}

/// 終わったわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// シェルが自分で終わった（`exit` など）。`false` は、こちらが閉じた。
    pub by_shell: bool,
    /// シェルの終了コード。信号で終わったときは `None`。
    pub code: Option<i32>,
}

/// もう閉じている端末に打った、大きさを変えた。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

/// つながっている画面。
#[derive(Debug, Clone, Copy)]
struct Viewer {
    /// ここまで渡した。
    sent: u64,
    /// ここまで受け取ったと言ってきた。
    acked: u64,
}

#[derive(Debug, Default)]
struct State {
    ring: Ring,
    /// つないだ回数。画面は自分の番号と違えば、ほかの画面に取られたと分かる。
    turn: u64,
    viewer: Option<Viewer>,
    /// シェルが終わり、残りの出力を読み切るところ。
    finishing: bool,
    ended: Option<Ended>,
}

impl State {
    /// もう1回読んでよいか。渡していない分は [`Ring`] に、渡した分は [`MAX_LAG`] に収める。
    ///
    /// シェルが終わったあとは、返事が遅れていても [`LAST_LAG`] だけ先へ読む。待っている間に閉じると、
    /// いちばん見たい終わりの行が消えるため。
    fn has_room(&self) -> bool {
        let max_lag = MAX_LAG + if self.finishing { LAST_LAG } else { 0 };
        self.viewer.is_none_or(|viewer| {
            let end = self.ring.end();
            end - viewer.sent <= (CAPACITY - CHUNK) as u64 && end - viewer.acked < max_lag
        })
    }
}

/// 開いている端末の持ち主。捨てると閉じる。
#[derive(Debug)]
pub struct Terminal {
    state: watch::Sender<State>,
    /// `true` にすると閉じ始める。
    closing: watch::Sender<bool>,
    writer: Arc<tokio::sync::Mutex<Option<OwnedWritePty>>>,
    /// 窓の大きさと前面を扱う口。書き込みが詰まっていても使えるように、`writer` とは別に持つ。
    control: Arc<Mutex<Option<OwnedFd>>>,
    shell: Pid,
}

impl Terminal {
    /// シェルを起こす。tokio の実行環境の中で呼ぶ。
    pub fn open(spawn: &Spawn) -> Result<Self, OpenError> {
        let setpriv = SETPRIV.iter().map(Path::new).find(|path| path.is_file());
        Self::open_with(setpriv, spawn)
    }

    fn open_with(setpriv: Option<&Path>, spawn: &Spawn) -> Result<Self, OpenError> {
        let setpriv = setpriv.ok_or(OpenError::NoSetpriv)?;
        if !spawn.shell.is_absolute() || !spawn.shell.is_file() {
            return Err(OpenError::NoShell(spawn.shell.clone()));
        }
        if !spawn.dir.is_dir() {
            return Err(OpenError::NoDir(spawn.dir.clone()));
        }
        let failed = |error: &dyn std::fmt::Display| OpenError::Failed(error.to_string());
        // 開いてから「子に渡さない」印が付くまでに、ごく短い間がある（部品の作り）。その間に別の子が起きて
        // こちらの側を持って行っても閉じられるように、`close_session` は HUP を自分でも送る。
        let (pty, pts) = pty_process::open().map_err(|e| failed(&e))?;
        tcsetwinsize(&pty, spawn.size.winsize()).map_err(|e| failed(&e))?;
        // 日本語を Backspace で消したとき、カーネルの行の編集が1バイトでなく1文字を消すようにする。
        let mut modes = tcgetattr(&pty).map_err(|e| failed(&e))?;
        modes.input_modes |= InputModes::IUTF8;
        tcsetattr(&pty, OptionalActions::Now, &modes).map_err(|e| failed(&e))?;
        let control = pty.as_fd().try_clone_to_owned().map_err(|e| failed(&e))?;
        let child = pty_process::Command::new(setpriv)
            .args(["--no-new-privs", "--"])
            .arg(&spawn.shell)
            .arg("-l")
            .current_dir(&spawn.dir)
            .env_clear()
            .envs(spawn.env.iter().map(|(name, value)| (name, value)))
            // 閉じ終える前に実行環境ごと止まっても、シェルだけは残さない。
            .kill_on_drop(true)
            .spawn(pts)
            .map_err(|e| failed(&e))?;
        let shell = child
            .id()
            .and_then(|id| Pid::from_raw(id.cast_signed()))
            .ok_or_else(|| OpenError::Failed("シェルの番号が分からない".into()))?;
        let (reader, writer) = pty.into_split();
        let terminal = Self {
            state: watch::Sender::new(State::default()),
            closing: watch::Sender::new(false),
            writer: Arc::new(tokio::sync::Mutex::new(Some(writer))),
            control: Arc::new(Mutex::new(Some(control))),
            shell,
        };
        let unfinished = Unfinished {
            state: terminal.state.clone(),
            closing: terminal.closing.clone(),
        };
        let running = Running {
            reader,
            child,
            shell,
            state: terminal.state.clone(),
            closing: terminal.closing.clone(),
            writer: terminal.writer.clone(),
            control: terminal.control.clone(),
        };
        tokio::spawn(run(unfinished, running));
        Ok(terminal)
    }

    /// 打つ。シェルの側が読まなければ待つ（待っている間に閉じたら [`Closed`]）。
    pub async fn write(&self, typed: &[u8]) -> Result<(), Closed> {
        let mut closing = self.closing.subscribe();
        tokio::select! {
            biased;
            () = asked_to_close(&mut closing) => Err(Closed),
            written = async {
                match self.writer.lock().await.as_mut() {
                    Some(writer) => writer.write_all(typed).await.map_err(|_| Closed),
                    None => Err(Closed),
                }
            } => written,
        }
    }

    /// 窓の大きさを変える。
    pub fn resize(&self, size: Size) -> Result<(), Closed> {
        self.with_control(|fd| tcsetwinsize(fd, size.winsize()).ok())
            .ok_or(Closed)
    }

    /// 前面で動いているのがコマンドか（`true`）、シェルか。
    pub fn running(&self) -> bool {
        self.with_control(|fd| tcgetpgrp(fd).ok())
            .is_some_and(|front| front != self.shell)
    }

    fn with_control<T>(&self, act: impl FnOnce(&OwnedFd) -> Option<T>) -> Option<T> {
        let control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        control.as_ref().and_then(act)
    }

    /// 画面をつなぐ。前の画面は [`Next::Taken`] を受け取る。`after` と `max` は [`Ring::replay`] と同じ。
    pub fn attach(&self, after: Option<u64>, max: usize) -> (Replay, View) {
        let mut first = None;
        self.state.send_modify(|state| {
            let replay = state.ring.replay(after, max);
            state.turn += 1;
            state.viewer = Some(Viewer {
                sent: state.ring.end(),
                acked: replay.start,
            });
            first = Some((replay, state.turn, state.ring.end()));
        });
        let (replay, turn, sent) = first.expect("send_modify はいつも呼ぶ");
        let view = View {
            state: self.state.clone(),
            changed: self.state.subscribe(),
            turn,
            sent,
        };
        (replay, view)
    }

    /// これまでに出たバイト数。
    pub fn output_bytes(&self) -> u64 {
        self.state.borrow().ring.end()
    }

    /// 終わるのを待つ。もう終わっていればすぐ返す。
    pub async fn ended(&self) -> Ended {
        let mut state = self.state.subscribe();
        let state = state.wait_for(|state| state.ended.is_some()).await;
        // 送る側は `self` が持っているので、閉じることはない。
        state
            .ok()
            .and_then(|state| state.ended)
            .expect("終わったあとに呼ばれる")
    }

    /// 閉じ始める。片付くのは [`Self::ended`] で待つ（[`GRACE`] より少し長くかかることがある）。何度
    /// 呼んでもよい。
    pub fn close(&self) {
        self.closing.send_replace(true);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.closing.send_replace(true);
    }
}

/// [`View::next`] が返すもの。
#[derive(PartialEq, Eq)]
pub enum Next {
    /// 続きの出力と、その最初の位置。画面が受け取りを止めている間にシェルが終わったときだけ、前の続きより
    /// 先へ飛ぶことがある。
    Output { start: u64, bytes: Vec<u8> },
    /// ほかの画面がつないだ。
    Taken,
    /// 端末が終わった。溜めてある出力は全部渡し終えている。
    Ended(Ended),
}

/// 出力の中身は出さない（ログに書いても漏れないように）。
impl std::fmt::Debug for Next {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Output { start, bytes } => write!(f, "Output({start}, {} バイト)", bytes.len()),
            Self::Taken => write!(f, "Taken"),
            Self::Ended(ended) => write!(f, "{ended:?}"),
        }
    }
}

/// つないでいる画面。捨てると切れる。
#[derive(Debug)]
pub struct View {
    state: watch::Sender<State>,
    changed: watch::Receiver<State>,
    turn: u64,
    sent: u64,
}

impl View {
    /// 次を待つ。途中でやめても、出力は失われない。
    pub async fn next(&mut self) -> Next {
        loop {
            let (turn, sent) = (self.turn, self.sent);
            let waited = self
                .changed
                .wait_for(|state| {
                    state.turn != turn || state.ring.end() > sent || state.ended.is_some()
                })
                .await
                .map(|_| ());
            debug_assert!(waited.is_ok(), "送る側は self が持っている");
            let mut next = None;
            self.state.send_if_modified(|state| {
                if state.turn != turn {
                    next = Some(Next::Taken);
                } else if state.ring.end() > sent {
                    let Replay { start, bytes, .. } = state.ring.replay(Some(sent), usize::MAX);
                    if let Some(viewer) = &mut state.viewer {
                        viewer.sent = start + bytes.len() as u64;
                    }
                    next = Some(Next::Output { start, bytes });
                    return true;
                } else if let Some(ended) = state.ended {
                    next = Some(Next::Ended(ended));
                }
                false
            });
            if let Some(next) = next {
                if let Next::Output { start, bytes } = &next {
                    self.sent = start + bytes.len() as u64;
                }
                return next;
            }
        }
    }

    /// 画面が `position` の手前まで受け取った。渡していない先の位置や、前より戻る位置は無視する。
    pub fn ack(&self, position: u64) {
        self.state.send_if_modified(|state| {
            if state.turn != self.turn {
                return false;
            }
            match &mut state.viewer {
                Some(viewer) if position > viewer.acked && position <= viewer.sent => {
                    viewer.acked = position;
                    true
                }
                _ => false,
            }
        });
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.state.send_if_modified(|state| {
            let mine = state.turn == self.turn && state.viewer.is_some();
            if mine {
                state.viewer = None;
            }
            mine
        });
    }
}

/// 裏のタスクが持つもの。
struct Running {
    reader: OwnedReadPty,
    child: Child,
    shell: Pid,
    state: watch::Sender<State>,
    closing: watch::Sender<bool>,
    writer: Arc<tokio::sync::Mutex<Option<OwnedWritePty>>>,
    control: Arc<Mutex<Option<OwnedFd>>>,
}

/// 裏のタスクが途中で消えた（実行環境が止まった、panic した）ときに、待っているものを放す。
struct Unfinished {
    state: watch::Sender<State>,
    closing: watch::Sender<bool>,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.closing.send_replace(true);
        self.state.send_if_modified(|state| {
            let unfinished = state.ended.is_none();
            if unfinished {
                state.ended = Some(Ended {
                    by_shell: false,
                    code: None,
                });
            }
            unfinished
        });
    }
}

/// 終わるか、閉じるよう言われるまで読み、片付ける。
///
/// 途中で消えたときは後ろの引数から捨てられるので、シェルを止めてから、待っているものを放す。
async fn run(_unfinished: Unfinished, mut running: Running) {
    let mut buffer = vec![0; CHUNK];
    let mut room = running.state.subscribe();
    let mut closing = running.closing.subscribe();
    let mut exited = None;
    loop {
        tokio::select! {
            () = asked_to_close(&mut closing) => break,
            status = running.child.wait() => {
                exited = Some(status);
                break;
            }
            read = read_when_room(&mut running.reader, &mut room, &mut buffer) => match read {
                Ok(count @ 1..) => push(&running.state, &buffer[..count]),
                // 端末を開いているものがいなくなった（Linux では EIO）。シェルが終わるところか、もう
                // 使えない端末なので、どちらでも閉じる。終了コードは少しだけ待つ。
                _ => {
                    exited = tokio::time::timeout(LAST_OUTPUT, running.child.wait()).await.ok();
                    break;
                }
            },
        }
    }
    let by_shell = !running.closing.send_replace(true);
    if by_shell {
        // 終わる直前の出力（`exit` のあとの文など）は、まだ残っていることがある。残った仕事が書き続けて
        // いても、決めた時間でやめる。
        running.state.send_modify(|state| state.finishing = true);
        let _ = tokio::time::timeout(LAST_OUTPUT, async {
            while let Ok(count @ 1..) =
                read_when_room(&mut running.reader, &mut room, &mut buffer).await
            {
                push(&running.state, &buffer[..count]);
            }
        })
        .await;
        // 画面が受け取り自体を止めていて、渡していない分が溜まりきっていても、終わりの行は残す。代わりに
        // 途中が抜ける（渡す位置が飛ぶ）。残った仕事が少しずつ書き続けていても、決めた時間でやめる
        // （やめるまで片付けに進まないので、閉じられなくなる）。
        let _ = tokio::time::timeout(LAST_OUTPUT, async {
            let mut left = LAST_LAG as usize;
            while left > 0
                && let Ok(Ok(count @ 1..)) =
                    tokio::time::timeout(LAST_READ, running.reader.read(&mut buffer)).await
            {
                push(&running.state, &buffer[..count]);
                left = left.saturating_sub(count);
            }
        })
        .await;
    }
    let state = running.state.clone();
    let code = close_session(running, exited.is_some()).await;
    let code = match exited {
        Some(status) => status.ok().and_then(|status| status.code()),
        None => code,
    };
    state.send_modify(|state| state.ended = Some(Ended { by_shell, code }));
}

/// 閉じるよう言われるまで待つ。
async fn asked_to_close(closing: &mut watch::Receiver<bool>) {
    let _ = closing.wait_for(|closing| *closing).await;
}

fn push(state: &watch::Sender<State>, output: &[u8]) {
    state.send_modify(|state| state.ring.push(output));
}

/// 溜める余裕ができてから読む。
async fn read_when_room(
    reader: &mut OwnedReadPty,
    room: &mut watch::Receiver<State>,
    buffer: &mut [u8],
) -> io::Result<usize> {
    let _ = room.wait_for(State::has_room).await;
    reader.read(buffer).await
}

/// 端末を閉じ、シェルとその仲間を片付ける。シェルの終了コードを返す（`reaped` は、もう受け取った）。
///
/// 1. 擬似端末のこちらの側を全部閉じる。カーネルがシェルと前面のコマンドに HUP を送る。打つ途中のものが
///    口を持ったままでも、2 から先は進める。片付けの間に手放せばそこで閉じ、それより後なら
///    [`Terminal`] を捨てたときに閉じる。
/// 2. 同じセッション番号のものを `/proc` で集めて、HUP を送る。`&` の仕事は別のまとまりになるので、
///    1 だけでは届かないことがある。止めてあるもの（Ctrl+Z）にも届くように、CONT も送る。
/// 3. [`GRACE`] 待って残ったもの（`nohup` など）に、KILL を送る。
///
/// `setsid` で切り離したものは別のセッションになり、止めない。
async fn close_session(running: Running, mut reaped: bool) -> Option<i32> {
    let Running {
        reader,
        mut child,
        shell,
        writer,
        control,
        ..
    } = running;
    drop(reader);
    let release_writer = || {
        if let Ok(mut writer) = writer.try_lock() {
            writer.take();
        }
    };
    release_writer();
    control
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();

    let started = Instant::now();
    signal_session(shell, reaped, &[Signal::HUP, Signal::CONT]).await;
    let mut code = None;
    loop {
        release_writer();
        if !reaped && let Ok(status) = tokio::time::timeout(RECHECK, child.wait()).await {
            reaped = true;
            code = status.ok().and_then(|status| status.code());
        }
        let waited = started.elapsed();
        let signals: &[Signal] = if waited < GRACE { &[] } else { &[Signal::KILL] };
        let left = signal_session(shell, reaped, signals).await;
        if reaped && left == 0 {
            return code;
        }
        if waited > GRACE + GIVE_UP {
            // 止められない入出力で固まっているもの。端末は閉じてあるので、待ち続けない。
            eprintln!("端末を閉じたが、止まらないプロセスが {left} 個ある");
            return code;
        }
        if reaped {
            tokio::time::sleep(RECHECK).await;
        }
    }
}

/// `shell` が始めたセッションの、動いているもの全部に `signals` を順に送る。見つけた数を返す。
async fn signal_session(shell: Pid, reaped: bool, signals: &'static [Signal]) -> usize {
    tokio::task::spawn_blocking(move || {
        let members = session_members(Path::new("/proc"), shell, reaped);
        for pid in &members {
            for signal in signals {
                // 送る前に終わっていれば、することはない。
                let _ = kill_process(*pid, *signal);
            }
        }
        members.len()
    })
    .await
    .unwrap_or(0)
}

/// セッション番号が `shell` のもの（終わって受け取られるのを待っているだけのものは除く）。
///
/// `shell` をもう受け取った（`reaped`）のに同じ番号のプロセスがいれば、番号が使い回されたので、この端末の
/// ものは残っていない（仲間が残っている間、カーネルはその番号を使い回さない）。
fn session_members(proc: &Path, shell: Pid, reaped: bool) -> Vec<Pid> {
    let Ok(entries) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    let members: Vec<Pid> = entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(entry.path().join("stat")).ok()?;
            let session = running_session(&String::from_utf8_lossy(&stat))?;
            (session == shell.as_raw_nonzero().get()).then(|| Pid::from_raw(pid))?
        })
        .collect();
    if reaped && members.contains(&shell) {
        return Vec::new();
    }
    members
}

/// `/proc/<pid>/stat` のセッション番号。終わったもの（`Z`・`X`）は `None`。
///
/// 2番目の欄（名前）は括弧で囲まれ、空白も括弧も入りうるので、最後の `)` の後ろから数える。
fn running_session(stat: &str) -> Option<i32> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // 状態の次は、親、まとまり（pgrp）、セッション。
    fields.nth(2)?.parse().ok()
}

// macOS には `setpriv` も `/proc` もないので、端末は開かない。
#[cfg(all(test, target_os = "linux"))]
mod tests;
