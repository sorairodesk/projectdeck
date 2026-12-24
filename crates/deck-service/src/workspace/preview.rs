//! 作っているアプリの dev server（プレビュー。#102 の1段目）。
//!
//! リポジトリの `.deck/hooks.json` の `preview` に書いた1つのコマンドを、作業用の worktree の中で
//! `sh -c` で動かす（[`super::hooks`]。ほかの時機と同じく、承認した中身だけを動かす）。
//!
//! - ポート：worktree のポートの帯（[`super::slots`]）の最初のポートを `PORT` で渡す（`DECK_PORT` と同じ
//!   値。帯のほかのポートは `DECK_PORT` + 1 から）。始める前にそのポートがもう開いていたら断る。
//! - 1つの worktree（Track）に1つまで。動いているうちにもう一度始めても、2つ目は起こさず今のものを返す。
//! - ポートが開くまで待つ（[`Limits::start`]。開かなければ止める）。開いたら [`State::Ready`]。
//! - 決めた時間（[`Limits::idle`]）だれも触らなければ（[`touch`] がなければ）止める。
//! - 止めるときは、プロセスのまとまり（process group）ごと TERM を送り、待っても終わらなければ KILL。
//!   コマンドが自分で終わったときも、残った孫を止める。
//! - worktree を外す前（[`super::Workspaces`] の片付け）には必ず止める。
//! - 出力は Deck のデータのフォルダの [`LOG_DIR`] に、帯の DB 名のファイルで残す（前の回の分は `.old`）。
//!   データのフォルダがなければ worktree の git のフォルダの [`FALLBACK_LOG`]。
//! - 動かしているプロセスのまとまりの番号を worktree の git のフォルダの [`PID_FILE`] に書く。Deck が
//!   止まって登録が消えても、次に始めるときと止めるときに、そのまとまりのプロセスが worktree の中を
//!   作業フォルダにしていると `/proc` で確かめてから止める。
//!
//! 限り：自分でまとまりから抜ける（`setsid` で新しいセッションを作るなど、デーモンになる）dev server は
//! 止められない。そのプロセスが worktree の中を作業フォルダにしていれば、片付けはその worktree を外さない
//! （[`super::Shell::in_use`]）。
//!
//! Track の ID で呼ぶ api は `service/preview.rs`、Deck を通して見る入口は `preview_proxy.rs`、
//! 画面は deck-web の `view/preview.rs`。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::process::{Pid, Signal, getpgrp, kill_process_group};

use super::hooks::{self, Event};
use super::slots;

/// 動かしている dev server のプロセスのまとまりの番号とポート（worktree の git のフォルダ）。
pub const PID_FILE: &str = "deck-preview.pid";
/// 出力を残す、Deck のデータのフォルダの中の場所。
pub const LOG_DIR: &str = "previews";
/// データのフォルダがないときの出力（worktree の git のフォルダ）。
pub const FALLBACK_LOG: &str = "deck-preview.log";
/// だれも触らなければ止めるまでの時間。
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// ポートが開くまで待つ時間（依存の取り込みやビルドを含む dev server もあるので長め）。
pub const START_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// TERM のあと、KILL を送るまで待つ時間。
const STOP_GRACE: Duration = Duration::from_secs(5);
/// KILL のあと、プロセスが消えるまで待つ時間。
const KILL_GRACE: Duration = Duration::from_secs(2);
/// 見張りの間隔。
const TICK: Duration = Duration::from_millis(100);
/// ポートを確かめるときの接続の待ち時間。
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

/// 待つ時間。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// だれも触らなければ止めるまでの時間。
    pub idle: Duration,
    /// ポートが開くまで待つ時間。
    pub start: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            idle: IDLE_TIMEOUT,
            start: START_TIMEOUT,
        }
    }
}

/// プレビューの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// 起動して、ポートが開くのを待っている。
    Starting,
    /// ポートが開いた。
    Ready,
    /// 終わった。
    Ended(End),
}

/// プレビューが終わったわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// 止めた（[`stop`]。worktree を外す前も）。
    Stopped,
    /// だれも触らなかったので止めた。
    Idle,
    /// ポートが開かなかったので止めた。
    StartTimeout,
    /// コマンドが自分で終わった（終了コード。シグナルで終わったら `None`）。
    Exited(Option<i32>),
    /// 見張れなくなったので止めた。
    Error(String),
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            End::Stopped => write!(f, "止めた"),
            End::Idle => write!(f, "だれも触らなかったので止めた"),
            End::StartTimeout => write!(f, "ポートが開かなかったので止めた"),
            End::Exited(Some(code)) => write!(f, "終了コード {code} で終わった"),
            End::Exited(None) => write!(f, "シグナルで終わった"),
            End::Error(reason) => write!(f, "見張れないので止めた: {reason}"),
        }
    }
}

/// プレビューの今の様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// dev server に渡したポート。
    pub port: u16,
    pub state: State,
    /// 始めた時刻。
    pub started: Instant,
    /// 出力を残しているファイル。
    #[cfg_attr(not(test), allow(dead_code))]
    pub log: PathBuf,
}

/// `.deck/hooks.json` の今の中身で、プレビューを始めてよいか（[`readiness`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    /// `preview` が書いてない（ファイルがない場合も）。
    Missing,
    /// ファイルを読めない（わけ）。
    Unreadable(String),
    /// 今の中身の承認がまだ。
    Unapproved,
    Approved,
}

struct Preview {
    port: u16,
    /// プロセスのまとまりの番号（`sh` のプロセスの番号と同じ）。
    pgid: u32,
    log: PathBuf,
    /// 実体のパス（登録の鍵）。
    worktree: PathBuf,
    git_dir: PathBuf,
    limits: Limits,
    started: Instant,
    child: Mutex<Child>,
    state: Mutex<State>,
    touched: Mutex<Instant>,
    /// 止め始めたら立てる（止めるのは1回だけ）。
    ending: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Preview {
    fn state(&self) -> State {
        lock(&self.state).clone()
    }

    fn is_live(&self) -> bool {
        !self.ending.load(Ordering::SeqCst) && !matches!(self.state(), State::Ended(_))
    }

    fn status(&self) -> Status {
        Status {
            port: self.port,
            state: self.state(),
            started: self.started,
            log: self.log.clone(),
        }
    }

    fn touch(&self) {
        *lock(&self.touched) = Instant::now();
    }

    fn note(&self, text: &str) {
        note(&self.log, text);
    }

    /// まとまりごと止めて、状態を `why` で終わらせる。もう止め始めていたら、止まるのを待つだけにする
    /// （`false`。待たずに返すと、KILL を送る前に Deck が抜けて dev server が残りうる）。
    fn end(&self, why: End) -> bool {
        if self.ending.swap(true, Ordering::SeqCst) {
            let deadline = Instant::now() + STOP_GRACE + KILL_GRACE + Duration::from_secs(1);
            while !matches!(self.state(), State::Ended(_)) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            return false;
        }
        signal_group(self.pgid, Signal::TERM);
        let deadline = Instant::now() + STOP_GRACE;
        {
            let mut child = lock(&self.child);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(50))
                    }
                    _ => {
                        signal_group(self.pgid, Signal::KILL);
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        // sh が終わっても、まとまりに残った孫（npm が起こした node など）を止める。
        signal_group(self.pgid, Signal::KILL);
        wait_gone(self.pgid, &self.worktree, Some(self.port));
        remove_pid_file(&self.git_dir, self.pgid);
        self.note(&format!("終わり：{why}"));
        *lock(&self.state) = State::Ended(why);
        true
    }
}

fn registry() -> MutexGuard<'static, HashMap<PathBuf, Arc<Preview>>> {
    static PREVIEWS: OnceLock<Mutex<HashMap<PathBuf, Arc<Preview>>>> = OnceLock::new();
    lock(PREVIEWS.get_or_init(Default::default))
}

/// 登録の鍵（実体のパス。worktree の置き場所がシンボリックリンクを含んでも1つにまとまる）。
fn key_of(worktree: &Path) -> PathBuf {
    fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf())
}

/// 動いていれば、触ったことにして今の様子を返す。
fn running(key: &Path, previews: &HashMap<PathBuf, Arc<Preview>>) -> Option<Status> {
    let preview = previews.get(key).filter(|preview| preview.is_live())?;
    preview.touch();
    Some(preview.status())
}

/// worktree `worktree` で、承認された `preview` のコマンドを動かし始める。もう動いていれば、新しく起こさず
/// 今のものを返す（触ったことにする）。`data_dir` は Deck のデータのフォルダ（出力を残す。`None` なら
/// worktree の git のフォルダ）。ポートが開くのは待たない（[`status`] で見る）。
pub fn start(worktree: &Path, data_dir: Option<&Path>, limits: Limits) -> Result<Status, String> {
    let key =
        fs::canonicalize(worktree).map_err(|error| format!("{}: {error}", worktree.display()))?;
    if let Some(status) = running(&key, &registry()) {
        return Ok(status);
    }
    let declared = hooks::declared(&key)?.ok_or(".deck/hooks.json がない")?;
    let command = declared
        .hooks
        .preview
        .clone()
        .ok_or(".deck/hooks.json に preview がない")?;
    if !hooks::is_approved(&key, &declared.digest) {
        return Err(".deck/hooks.json の今の中身がまだ承認されていない".into());
    }
    let slot = slots::slot_of(&key).ok_or("worktree のポートの帯がない")?;
    let git_dir = deck_agent::git_dir(&key).ok_or("worktree の git のフォルダが分からない")?;
    // 前の Deck が残したもの（Deck が止まって登録が消えた）と、止めている途中のものを先に止める。長くて
    // 数秒かかるので、鍵は外しておく（ほかの worktree の様子を読む要求を待たせない）。
    let stale = stale_group(&key, &git_dir, &registry());
    if let Some(pgid) = stale {
        stop_group(&key, &git_dir, pgid);
    }
    let taken = port_open(slot.port);
    let mut previews = registry();
    // 鍵を外しているあいだに、別の要求が始めていれば、それを返す（ポートもそれが開いている）。
    if let Some(status) = running(&key, &previews) {
        return Ok(status);
    }
    if taken {
        return Err(
            "worktree に渡したポートはもう使われている（ほかのプロセスが開いている）".into(),
        );
    }
    let log = log_path(data_dir, &git_dir, &slot.db_name);
    let log_file = open_new_log(&log)?;
    let _ = writeln!(
        &log_file,
        "[deck {} preview] $ {command}（PORT={}）",
        now(),
        slot.port
    );
    let (Ok(stdout), Ok(stderr)) = (log_file.try_clone(), log_file.try_clone()) else {
        return Err("出力のファイルを開けない".into());
    };
    let mut env = hooks::hook_env(&key, Event::Preview);
    env.push(("PORT".into(), slot.port.to_string()));
    let child = Command::new("sh")
        .arg("-c")
        .arg(&command)
        .current_dir(&key)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        // 止めるとき、子と孫をまとめて止めるため。
        .process_group(0)
        .spawn()
        .map_err(|error| format!("sh を起動できない: {error}"))?;
    let pgid = child.id();
    if let Err(error) = fs::write(git_dir.join(PID_FILE), format!("{pgid} {}\n", slot.port)) {
        eprintln!(
            "deck-service: {} にプレビューの番号を書けない: {error}",
            git_dir.display()
        );
    }
    let now = Instant::now();
    let preview = Arc::new(Preview {
        port: slot.port,
        pgid,
        log,
        worktree: key.clone(),
        git_dir,
        limits,
        started: now,
        child: Mutex::new(child),
        state: Mutex::new(State::Starting),
        touched: Mutex::new(now),
        ending: AtomicBool::new(false),
    });
    let watched = Arc::clone(&preview);
    if let Err(error) = thread::Builder::new()
        .name("deck-preview".into())
        .spawn(move || watch(&watched))
    {
        preview.end(End::Error(error.to_string()));
        return Err(format!("見張りを始められない: {error}"));
    }
    previews.insert(key, Arc::clone(&preview));
    Ok(preview.status())
}

/// worktree `worktree` のプレビューを止める（動いていなければ何もしない）。前の Deck が残したもの
/// （[`PID_FILE`]）も止める。止めたものがあれば `true`。終わるまで待つ。
pub fn stop(worktree: &Path) -> bool {
    let key = key_of(worktree);
    let mut stopped = end_registered(&key);
    if let Some(git_dir) = deck_agent::git_dir(&key) {
        // 鍵を取って決めてから、鍵を外して止める（止めるのを待つあいだ、ほかの worktree を待たせない）。
        let stale = stale_group(&key, &git_dir, &registry());
        if let Some(pgid) = stale {
            stopped |= stop_group(&key, &git_dir, pgid);
        }
    }
    stopped
}

/// このプロセスが始めた、`worktree` のプレビューだけを止める（終わるまで待つ）。Deck を止めるときに使う。
/// [`stop`] と違って [`PID_FILE`] は見ない：同じ worktree で次の版の Deck が始めたものを止めないため。
pub fn stop_started(worktree: &Path) -> bool {
    end_registered(&key_of(worktree))
}

/// 登録したプレビューを止めて（終わるまで待つ）、登録から外す。止め終わるまで外さないので、同時に止める
/// ほかの呼び手も、止まるまで待てる。
fn end_registered(key: &Path) -> bool {
    let Some(preview) = registry().get(key).cloned() else {
        return false;
    };
    let stopped = preview.end(End::Stopped);
    let mut previews = registry();
    // 待っているあいだに始め直したものは外さない。
    if previews
        .get(key)
        .is_some_and(|now| Arc::ptr_eq(now, &preview))
    {
        previews.remove(key);
    }
    stopped
}

/// worktree `worktree` の `.deck/hooks.json` の今の中身で、プレビューを始めてよいか。[`start`] も始める前に
/// 同じことを確かめる。
pub fn readiness(worktree: &Path) -> Readiness {
    match hooks::declared(worktree) {
        Err(error) => Readiness::Unreadable(error),
        Ok(Some(declared)) if declared.hooks.preview.is_some() => {
            if hooks::is_approved(worktree, &declared.digest) {
                Readiness::Approved
            } else {
                Readiness::Unapproved
            }
        }
        Ok(_) => Readiness::Missing,
    }
}

/// worktree `worktree` のプレビューの出力のファイル（まだないこともある）。止まったあとも、Deck を起こし
/// 直したあとも同じ場所。帯がなければ `None`。
pub fn log_file(worktree: &Path, data_dir: Option<&Path>) -> Option<PathBuf> {
    let git_dir = deck_agent::git_dir(worktree)?;
    let slot = slots::slot_of(worktree)?;
    Some(log_path(data_dir, &git_dir, &slot.db_name))
}

/// worktree `worktree` のプレビューの様子（このあいだに始めたものがなければ `None`）。
pub fn status(worktree: &Path) -> Option<Status> {
    registry()
        .get(&key_of(worktree))
        .map(|preview| preview.status())
}

/// だれかが見たことにする（止めるまでの時間を延ばす）。動いていれば `true`。
pub fn touch(worktree: &Path) -> bool {
    let previews = registry();
    match previews.get(&key_of(worktree)) {
        Some(preview) if preview.is_live() => {
            preview.touch();
            true
        }
        _ => false,
    }
}

fn watch(preview: &Preview) {
    loop {
        thread::sleep(TICK);
        if preview.ending.load(Ordering::SeqCst) {
            return;
        }
        let exited = lock(&preview.child).try_wait();
        match exited {
            Ok(Some(status)) => {
                preview.end(End::Exited(status.code()));
                return;
            }
            Ok(None) => {}
            Err(error) => {
                preview.end(End::Error(error.to_string()));
                return;
            }
        }
        // 片付けと行き違いに始めると、worktree が外れたあとに残る。だれも止められなくなるので止める。
        if !preview.git_dir.exists() || !preview.worktree.is_dir() {
            preview.end(End::Error("worktree がなくなった".into()));
            return;
        }
        if preview.state() == State::Starting {
            if port_open(preview.port) {
                let mut state = lock(&preview.state);
                if *state == State::Starting {
                    *state = State::Ready;
                    drop(state);
                    // 時間切れは、開いてから数える。
                    preview.touch();
                    preview.note(&format!("ポート {} が開いた", preview.port));
                }
            } else if preview.started.elapsed() >= preview.limits.start {
                preview.end(End::StartTimeout);
                return;
            }
        }
        if lock(&preview.touched).elapsed() >= preview.limits.idle {
            preview.end(End::Idle);
            return;
        }
    }
}

/// `port` で、この PC のだれかが待ち受けているか（IPv4 と IPv6 のどちらか）。
fn port_open(port: u16) -> bool {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
    .iter()
    .any(|addr| TcpStream::connect_timeout(addr, PROBE_TIMEOUT).is_ok())
}

fn signal_group(pgid: u32, signal: Signal) {
    // 0 や 1、Deck 自身のまとまりには送らない。
    let Some(pid) = i32::try_from(pgid).ok().and_then(Pid::from_raw) else {
        return;
    };
    if pgid <= 1 || pid == getpgrp() {
        return;
    }
    let _ = kill_process_group(pid, signal);
}

fn log_path(data_dir: Option<&Path>, git_dir: &Path, db_name: &str) -> PathBuf {
    match data_dir {
        Some(dir) => dir.join(LOG_DIR).join(format!("{db_name}.log")),
        None => git_dir.join(FALLBACK_LOG),
    }
}

/// 前の回の出力を `.old` に回して、新しく開く。
fn open_new_log(log: &Path) -> Result<File, String> {
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    if log.exists() {
        let mut old = log.as_os_str().to_owned();
        old.push(".old");
        let _ = fs::rename(log, PathBuf::from(old));
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|error| format!("{}: {error}", log.display()))
}

fn note(log: &Path, text: &str) {
    if let Ok(mut file) = OpenOptions::new().append(true).open(log) {
        let _ = writeln!(file, "[deck {} preview] {text}", now());
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// [`PID_FILE`] のまとまりの番号が `pgid` のときだけ消す（新しく始めたものの記録は消さない）。
fn remove_pid_file(git_dir: &Path, pgid: u32) {
    let file = git_dir.join(PID_FILE);
    if read_pid_file(&file).is_some_and(|(recorded, _)| recorded == pgid) {
        let _ = fs::remove_file(file);
    }
}

/// [`PID_FILE`] のまとまりの番号とポート。
fn read_pid_file(file: &Path) -> Option<(u32, Option<u16>)> {
    let text = fs::read_to_string(file).ok()?;
    let mut parts = text.split_whitespace();
    let pgid = parts.next()?.parse().ok()?;
    Some((pgid, parts.next().and_then(|port| port.parse().ok())))
}

/// 前の Deck が残した（Deck が止まって登録が消えた）[`PID_FILE`] のまとまりの番号。このあいだに始めて
/// 動いているもの（`previews` にあるもの）なら `None`。記録が読めなければ消して `None`。
fn stale_group(
    worktree: &Path,
    git_dir: &Path,
    previews: &HashMap<PathBuf, Arc<Preview>>,
) -> Option<u32> {
    let file = git_dir.join(PID_FILE);
    if !file.exists() {
        return None;
    }
    let Some((pgid, _)) = read_pid_file(&file) else {
        let _ = fs::remove_file(&file);
        return None;
    };
    let live = previews
        .get(worktree)
        .is_some_and(|preview| preview.pgid == pgid && preview.is_live());
    (!live).then_some(pgid)
}

/// 前の Deck が残したまとまり `pgid` を止めて、記録を消す。まとまりのプロセスが worktree の中を作業
/// フォルダにしていると確かめられたときだけ止める（番号が使い回されて別のプロセスになっていたら
/// 止めない）。止めたら `true`。
fn stop_group(worktree: &Path, git_dir: &Path, pgid: u32) -> bool {
    let mut stopped = false;
    let port = read_pid_file(&git_dir.join(PID_FILE)).and_then(|(_, port)| port);
    if group_inside(pgid, worktree) {
        signal_group(pgid, Signal::TERM);
        let deadline = Instant::now() + STOP_GRACE;
        while group_inside(pgid, worktree) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        signal_group(pgid, Signal::KILL);
        wait_gone(pgid, worktree, port);
        stopped = true;
    }
    remove_pid_file(git_dir, pgid);
    stopped
}

/// KILL を送ったまとまりが消えて、使っていたポートが閉じるまで待つ（長くて [`KILL_GRACE`]）。先に戻ると、
/// 始め直すときに、ポートがほかのプロセスに使われていると見えて断る。作業フォルダを変えたプロセスは
/// まとまりから見つけられないので、ポートでも確かめる。
fn wait_gone(pgid: u32, worktree: &Path, port: Option<u16>) {
    let deadline = Instant::now() + KILL_GRACE;
    while (group_inside(pgid, worktree) || port.is_some_and(port_open)) && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(20));
    }
}

/// まとまり `pgid` のプロセスのどれかが、`worktree`（実体のパス）の中を作業フォルダにしているか
/// （`/proc` を読む）。読めなければ `false`（止めない側に倒す）。
fn group_inside(pgid: u32, worktree: &Path) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            return false;
        };
        process_group_of(pid) == Some(pgid)
            && fs::read_link(entry.path().join("cwd")).is_ok_and(|cwd| cwd.starts_with(worktree))
    })
}

/// `/proc/<pid>/stat` の5つ目（プロセスのまとまりの番号）。名前に空白や括弧があってもよいように、
/// 最後の `)` の後ろから数える。
fn process_group_of(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    // 状態・親・まとまり。
    rest.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU16;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// 帯の最初のポートで、今だれも使っていないもの（試験ごとに別の帯）。同時に走る別の試験のプロセスとも
    /// 重ならないように、帯ごとのファイルの鍵を、プロセスが終わるまで持つ（`tests/api/preview.rs` も同じ）。
    pub(crate) fn free_port() -> u16 {
        static NEXT: AtomicU16 = AtomicU16::new(0);
        let locks = std::env::temp_dir().join("deck-preview-test-ports");
        fs::create_dir_all(&locks).unwrap();
        let start = (std::process::id() % 1000) as u16;
        loop {
            let index = (start + NEXT.fetch_add(1, Ordering::SeqCst)) % slots::SLOT_COUNT;
            let port = slots::PORT_BASE + index * slots::PORTS_PER_SLOT;
            let held = File::create(locks.join(port.to_string())).unwrap();
            if held.try_lock().is_ok()
                && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
                && !port_open(port)
            {
                std::mem::forget(held);
                return port;
            }
        }
    }

    /// worktree の帯を `port` にする（片付けの試験からも使う）。
    pub(crate) fn set_slot(worktree: &Path, port: u16) {
        let git_dir = deck_agent::git_dir(worktree).unwrap();
        fs::write(
            git_dir.join(slots::SLOT_FILE),
            format!("port={port}\ndb=deck_preview_{port}\n"),
        )
        .unwrap();
    }

    /// `.deck/hooks.json` を書いて承認する。
    pub(crate) fn approve_preview(worktree: &Path, json: &str) {
        fs::create_dir_all(worktree.join(".deck")).unwrap();
        fs::write(worktree.join(hooks::HOOKS_FILE), json).unwrap();
        let declared = hooks::declared(worktree).unwrap().unwrap();
        hooks::approve(worktree, &declared.digest).unwrap();
    }

    /// `python3 -m http.server` の偽の dev server。`$PORT` で待ち受ける。
    pub(crate) const FAKE_SERVER: &str =
        r#"{"preview": "exec python3 -m http.server \"$PORT\" --bind 127.0.0.1"}"#;

    pub(crate) fn wait_until(what: impl Fn() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if what() {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// clone と、その worktree を1つ作り、帯を空いているポートにする。
    pub(crate) fn worktree(dir: &Path) -> (PathBuf, u16) {
        let repo = dir.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "develop"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let path = dir.join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "feature/a",
                path.to_str().unwrap(),
            ],
        );
        let port = free_port();
        set_slot(&path, port);
        (fs::canonicalize(path).unwrap(), port)
    }

    fn state(worktree: &Path) -> Option<State> {
        status(worktree).map(|status| status.state)
    }

    fn pid_file(worktree: &Path) -> PathBuf {
        deck_agent::git_dir(worktree).unwrap().join(PID_FILE)
    }

    /// worktree の中を作業フォルダにしているプロセスがあるか。
    fn anything_inside(worktree: &Path) -> bool {
        fs::read_dir("/proc").unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.parse::<u32>().is_ok())
                && fs::read_link(entry.path().join("cwd"))
                    .is_ok_and(|cwd| cwd.starts_with(worktree))
        })
    }

    /// 承認した dev server を worktree の中で起こし、ポートが開くまで待つ。もう一度始めても2つ目は起こさ
    /// ない。止めると、孫まで止まり、ポートが閉じ、記録が消える。出力はデータのフォルダに残る。
    #[test]
    fn starts_once_waits_for_the_port_and_stops_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (path, port) = worktree(dir.path());
        // 孫（裏の sleep）も、同じまとまりで worktree の中にいる。
        approve_preview(
            &path,
            r#"{"preview": "sleep 600 & printf '%s %s' \"$PORT\" \"$DECK_HOOK_EVENT\" > ../env.txt; exec python3 -m http.server \"$PORT\" --bind 127.0.0.1"}"#,
        );
        let first = start(&path, Some(data.path()), Limits::default()).unwrap();
        assert_eq!(first.port, port);
        assert_eq!(first.state, State::Starting);
        assert_eq!(
            first.log,
            data.path()
                .join(LOG_DIR)
                .join(format!("deck_preview_{port}.log"))
        );
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        assert!(port_open(port));
        assert_eq!(
            fs::read_to_string(dir.path().join("env.txt")).unwrap(),
            format!("{port} preview")
        );
        let recorded = read_pid_file(&pid_file(&path)).unwrap();
        assert_eq!(recorded.1, Some(port));
        // 2つ目は起こさない（同じまとまりのまま）。
        let again = start(&path, Some(data.path()), Limits::default()).unwrap();
        assert_eq!(again.state, State::Ready);
        assert_eq!(read_pid_file(&pid_file(&path)), Some(recorded));

        assert!(stop(&path));
        assert!(!anything_inside(&path), "孫まで止まる");
        assert!(!port_open(port));
        assert!(!pid_file(&path).exists());
        assert_eq!(status(&path), None);
        assert!(!stop(&path), "もう止まっている");
        let log = fs::read_to_string(&first.log).unwrap();
        assert!(log.contains("http.server"), "{log}");
        assert!(log.contains(&format!("ポート {port} が開いた")), "{log}");
        assert!(log.contains("終わり：止めた"), "{log}");

        // 始め直すと、前の出力は .old に回る。
        start(&path, Some(data.path()), Limits::default()).unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        assert!(stop(&path));
        let mut old = first.log.clone().into_os_string();
        old.push(".old");
        assert!(
            fs::read_to_string(PathBuf::from(old))
                .unwrap()
                .contains("止めた")
        );
    }

    /// 承認していない中身、preview がない中身、帯がない worktree、もう開いているポートでは始めない。
    #[test]
    fn refuses_unapproved_missing_or_taken() {
        let dir = tempfile::tempdir().unwrap();
        let (path, port) = worktree(dir.path());
        assert!(
            start(&path, None, Limits::default()).is_err(),
            "フックがない"
        );

        approve_preview(&path, r#"{"setup": ["true"]}"#);
        let error = start(&path, None, Limits::default()).unwrap_err();
        assert!(error.contains("preview がない"), "{error}");

        approve_preview(&path, FAKE_SERVER);
        // 承認したあとに書き換えた中身は動かさない。
        fs::write(
            path.join(hooks::HOOKS_FILE),
            FAKE_SERVER.replace("exec", "exec "),
        )
        .unwrap();
        let error = start(&path, None, Limits::default()).unwrap_err();
        assert!(error.contains("承認されていない"), "{error}");

        approve_preview(&path, FAKE_SERVER);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let error = start(&path, None, Limits::default()).unwrap_err();
        assert!(error.contains("使われている"), "{error}");
        drop(listener);

        fs::remove_file(deck_agent::git_dir(&path).unwrap().join(slots::SLOT_FILE)).unwrap();
        let error = start(&path, None, Limits::default()).unwrap_err();
        assert!(error.contains("ポートの帯がない"), "{error}");
        assert!(!anything_inside(&path));
    }

    /// だれも触らなければ止める（触れば延びる）。ポートが開かなければ止める。自分で終わったら、
    /// 終了コードを残して、また始められる。
    #[test]
    fn idle_start_timeout_and_exit_end_it() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = worktree(dir.path());
        approve_preview(&path, FAKE_SERVER);
        let short = Limits {
            idle: Duration::from_millis(1500),
            start: Duration::from_secs(20),
        };
        start(&path, None, short).unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            assert!(touch(&path), "触っているあいだは止めない");
            thread::sleep(Duration::from_millis(200));
        }
        assert!(wait_until(|| state(&path) == Some(State::Ended(End::Idle))));
        assert!(!touch(&path));
        assert!(wait_until(|| !anything_inside(&path)));
        let log =
            fs::read_to_string(deck_agent::git_dir(&path).unwrap().join(FALLBACK_LOG)).unwrap();
        assert!(log.contains("だれも触らなかった"), "{log}");

        approve_preview(&path, r#"{"preview": "exec sleep 600"}"#);
        start(
            &path,
            None,
            Limits {
                idle: IDLE_TIMEOUT,
                start: Duration::from_millis(500),
            },
        )
        .unwrap();
        assert!(wait_until(
            || state(&path) == Some(State::Ended(End::StartTimeout))
        ));
        assert!(wait_until(|| !anything_inside(&path)));

        approve_preview(&path, r#"{"preview": "exit 3"}"#);
        start(&path, None, Limits::default()).unwrap();
        assert!(wait_until(
            || state(&path) == Some(State::Ended(End::Exited(Some(3))))
        ));
        assert!(!pid_file(&path).exists());
        // 終わったものは、もう一度始められる。
        approve_preview(&path, FAKE_SERVER);
        start(&path, None, Limits::default()).unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        assert!(stop(&path));
    }

    /// 前の Deck が残したまとまり（登録にないもの）は、worktree の中にいると確かめてから止める。番号が
    /// 別のプロセスのものなら止めない。
    #[test]
    fn group_left_by_an_earlier_deck_is_stopped_only_inside_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = worktree(dir.path());
        let spawn = |cwd: &Path| {
            Command::new("sh")
                .args(["-c", "sleep 600 & exec sleep 600"])
                .current_dir(cwd)
                .process_group(0)
                .spawn()
                .unwrap()
        };
        let mut left = spawn(&path);
        fs::write(pid_file(&path), format!("{} 1\n", left.id())).unwrap();
        assert!(anything_inside(&path));
        assert!(stop(&path));
        let _ = left.wait();
        assert!(wait_until(|| !anything_inside(&path)), "孫も止まる");
        assert!(!pid_file(&path).exists());

        // worktree の外のプロセスの番号なら止めない（記録だけ消す）。
        let mut outside = spawn(dir.path());
        fs::write(pid_file(&path), format!("{} 1\n", outside.id())).unwrap();
        assert!(!stop(&path));
        assert!(outside.try_wait().unwrap().is_none(), "止めない");
        assert!(!pid_file(&path).exists());
        signal_group(outside.id(), Signal::KILL);
        let _ = outside.wait();

        // 前の Deck のものが残っていても、始めるときに止めてから起こす。
        let mut left = spawn(&path);
        fs::write(pid_file(&path), format!("{} 1\n", left.id())).unwrap();
        approve_preview(&path, FAKE_SERVER);
        start(&path, None, Limits::default()).unwrap();
        let _ = left.wait();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        assert_ne!(
            read_pid_file(&pid_file(&path)).map(|(pgid, _)| pgid),
            Some(left.id())
        );
        assert!(stop(&path));
        assert!(wait_until(|| !anything_inside(&path)));
    }

    #[test]
    fn process_group_is_read_after_the_name() {
        assert_eq!(
            process_group_of(std::process::id()),
            Some(getpgrp().as_raw_nonzero().get() as u32)
        );
    }

    /// 動いている間に worktree が外れたら、残さずに止める。
    #[test]
    fn stops_when_the_worktree_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (path, port) = worktree(dir.path());
        approve_preview(&path, FAKE_SERVER);
        start(&path, None, Limits::default()).unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        git(
            &dir.path().join("repo"),
            &["worktree", "remove", "--force", path.to_str().unwrap()],
        );
        let gone = |path: &Path| matches!(state(path), Some(State::Ended(End::Error(_))));
        assert!(wait_until(|| gone(&path)));
        assert!(!port_open(port));

        // git を通さずにフォルダだけを消したとき。
        let other = tempfile::tempdir().unwrap();
        let (path, port) = worktree(other.path());
        approve_preview(&path, FAKE_SERVER);
        start(&path, None, Limits::default()).unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        fs::remove_dir_all(&path).unwrap();
        assert!(wait_until(|| gone(&path)));
        assert!(!port_open(port));
    }

    /// 起こしたコマンドが先に終わり、TERM で終わらない孫が残る形でも、止めてすぐ始め直せる。
    #[test]
    fn it_can_be_started_again_right_after_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (path, port) = worktree(dir.path());
        approve_preview(
            &path,
            r#"{"preview": "python3 -c 'import signal,sys,http.server as h; signal.signal(signal.SIGTERM, signal.SIG_IGN); x=bytearray(200000000); h.HTTPServer((\"127.0.0.1\", int(sys.argv[1])), h.SimpleHTTPRequestHandler).serve_forever()' \"$PORT\"; true"}"#,
        );
        for _ in 0..3 {
            start(&path, None, Limits::default()).unwrap();
            assert!(wait_until(|| state(&path) == Some(State::Ready)));
            assert!(stop(&path));
            assert!(!port_open(port) && !anything_inside(&path));
        }
    }

    /// Deck を止めるときの停止は、このプロセスが始めたものだけ。次の版の Deck が同じ worktree で始めた
    /// もの（記録だけがあるもの）は止めない。
    #[test]
    fn stop_started_leaves_what_another_deck_started() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = worktree(dir.path());
        approve_preview(&path, FAKE_SERVER);
        let mut other = Command::new("sleep")
            .arg("600")
            .current_dir(&path)
            .process_group(0)
            .spawn()
            .unwrap();
        fs::write(pid_file(&path), format!("{} 1\n", other.id())).unwrap();
        assert!(!stop_started(&path));
        assert!(other.try_wait().unwrap().is_none(), "まだ動いている");
        // 利用者が止めるときは、残ったものも止める。
        assert!(stop(&path));
        other.wait().unwrap();
    }

    /// TERM で終わらない dev server を時間切れで止めている途中に Deck が止まっても、止まるまで待つ。そのあいだに
    /// 始め直す要求が来ても、ほかの worktree の様子はすぐ読める。
    #[test]
    fn a_slow_stop_is_waited_for_and_does_not_block_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let (path, port) = worktree(dir.path());
        approve_preview(
            &path,
            r#"{"preview": "exec python3 -c 'import signal,sys,http.server as h; signal.signal(signal.SIGTERM, signal.SIG_IGN); h.HTTPServer((\"127.0.0.1\", int(sys.argv[1])), h.SimpleHTTPRequestHandler).serve_forever()' \"$PORT\""}"#,
        );
        start(&path, None, Limits::default()).unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        // 時間切れで止め始める（TERM では終わらない）。
        let first = Arc::clone(registry().get(&path).unwrap());
        thread::spawn(move || first.end(End::Idle));
        assert!(wait_until(|| !is_live_now(&path)));
        assert!(port_open(port), "まだ動いている");
        let again = thread::spawn({
            let path = path.clone();
            move || start(&path, None, Limits::default())
        });
        thread::sleep(Duration::from_millis(300));
        let asked = Instant::now();
        assert_eq!(status(dir.path()), None);
        assert!(asked.elapsed() < Duration::from_secs(1), "待たされた");
        again.join().unwrap().unwrap();
        assert!(wait_until(|| state(&path) == Some(State::Ready)));
        // 2つ目は、利用者が止めている途中に Deck の停止が重なる。
        let ending = thread::spawn({
            let path = path.clone();
            move || stop(&path)
        });
        assert!(wait_until(|| !is_live_now(&path)));
        stop_started(&path);
        assert!(!anything_inside(&path), "止まるまで待つ");
        assert!(!port_open(port));
        assert!(ending.join().unwrap());
        assert_eq!(status(&path), None);
    }

    /// 動いているか（触らない。止め始めていれば `false`）。
    fn is_live_now(worktree: &Path) -> bool {
        registry()
            .get(worktree)
            .is_some_and(|preview| preview.is_live())
    }

    /// まとまりが見つからなくても、使っていたポートが閉じるまで待つ。
    #[test]
    fn stopping_waits_for_the_port_to_close() {
        let port = free_port();
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let closing = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        wait_gone(u32::MAX, Path::new("/nonexistent"), Some(port));
        assert!(!port_open(port));
        closing.join().unwrap();
    }
}
