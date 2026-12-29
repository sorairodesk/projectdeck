//! 実行ごとの cgroup v2（#773）。停止の証拠を、その実行の子孫だけで作るための置き場所。
//!
//! ```text
//! <サービスのユニットの cgroup>/                      … Deck の本体は、ここの直下か1段下（`DelegateSubgroup=`）
//!     deck-exec-<乱数>/                              … Service の起動1回につき1つ（実行の親）
//!         e-<通し番号>/                              … 実行1回につき1つ
//! ```
//!
//! 停止の証拠に使うのは `cgroup.procs`・`cgroup.events`・`cgroup.kill` だけ。委任されているかはファイルの権限
//! からは分からないので、ユニットが [`ENABLE_ENV`] で許したときだけ使う。
//!
//! コントローラー（`memory`・`pids`）を有効にするのは、Codex の実行に上限を付けるときだけ
//! （[`ExecCgroup::codex_limits`]）。本体が直にいる cgroup の下では有効にできないので、本体が1段下にいることが
//! 要る。Claude の実行に上限は付けない。
//!
//! 言えるのは「観測した時点で、割り当てた cgroup とその配下に生きたプロセスがいない」ことまで。同じ利用者の
//! 権限で別の cgroup へ移ったもの、systemd・docker・cron などの常駐に頼んで起こしたもの、ssh の先で起こした
//! ものは対象に入らない。

use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// ユニットが、自分の cgroup の下を使ってよいと示す環境変数。子の環境には渡さない。
pub const ENABLE_ENV: &str = "DECK_EXEC_CGROUP";

/// 実行の親の名前の前半。
const ROOT_PREFIX: &str = "deck-exec-";

/// Codex の実行1回が使えるメモリ（4 GiB）。超えると、kernel がその実行の中のプロセスを止める。
const CODEX_MEMORY_MAX: u64 = 4 << 30;

/// Codex の実行1回が持てるプロセスとスレッドの数。
const CODEX_PIDS_MAX: u64 = 1024;

/// 上限に使うコントローラー。
const LIMIT_CONTROLLERS: [&str; 2] = ["memory", "pids"];

/// 片付け（ゾンビの回収と `rmdir`）をやり直す長さ。過ぎたらログに出してやめ、次の Service の起動に任せる。
const SWEEP_LIMIT: Duration = Duration::from_secs(600);

/// 観測の途中で消えたときに、始めから見直す回数。
const TREE_RETRIES: usize = 5;

/// 試験で、cgroupfs のカーネルの側の動きを偽る口。
pub trait FakeKernel: Send + Sync {
    /// cgroup を作った（中の `cgroup.*` を用意する）。
    fn created(&self, dir: &Path);
    /// `cgroup.procs` に pid を書いた（`/proc/<pid>/cgroup` を用意する）。
    fn placed(&self, dir: &Path, pid: u32);
    /// cgroup を消す直前。`Err` なら消せない。
    fn removing(&self, dir: &Path) -> std::io::Result<()>;
}

/// `/sys/fs/cgroup` と `/proc` の場所。
#[derive(Clone)]
pub struct ExecPaths {
    pub cgroup: PathBuf,
    pub proc: PathBuf,
    /// 試験用の偽のカーネル。あるときは、ファイルシステムの種類を確かめない。
    pub kernel: Option<Arc<dyn FakeKernel>>,
}

impl Default for ExecPaths {
    fn default() -> Self {
        Self {
            cgroup: "/sys/fs/cgroup".into(),
            proc: "/proc".into(),
            kernel: None,
        }
    }
}

impl fmt::Debug for ExecPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecPaths")
            .field("cgroup", &self.cgroup)
            .field("proc", &self.proc)
            .finish_non_exhaustive()
    }
}

impl ExecPaths {
    fn dir(&self, path: &str) -> PathBuf {
        self.cgroup.join(path.trim_start_matches('/'))
    }

    #[cfg(target_os = "linux")]
    fn is_cgroup2(&self) -> bool {
        const CGROUP2_SUPER_MAGIC: u32 = 0x6367_7270;
        self.kernel.is_some()
            || rustix::fs::statfs(&self.cgroup)
                .is_ok_and(|stat| stat.f_type as u32 == CGROUP2_SUPER_MAGIC)
    }

    #[cfg(not(target_os = "linux"))]
    fn is_cgroup2(&self) -> bool {
        self.kernel.is_some()
    }

    fn make(&self, path: &str) -> std::io::Result<()> {
        let dir = self.dir(path);
        fs::create_dir(&dir)?;
        if let Some(kernel) = &self.kernel {
            kernel.created(&dir);
        }
        Ok(())
    }

    /// 深いほうから消す。もうなければ済み。
    fn remove_tree(&self, dir: &Path) -> std::io::Result<()> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                self.remove_tree(&entry.path())?;
            }
        }
        if let Some(kernel) = &self.kernel {
            kernel.removing(dir)?;
        }
        match fs::remove_dir(dir) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn text(&self, file: &str) -> Option<String> {
        let text = fs::read_to_string(self.proc.join(file)).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    fn namespace(&self, name: &str) -> Option<String> {
        let link = fs::read_link(self.proc.join("self/ns").join(name)).ok()?;
        Some(link.to_str()?.to_string())
    }

    /// cgroup のファイルに書く。kernel が用意していないファイルは作らない。
    fn write(&self, path: &str, file: &str, value: &str) -> std::io::Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(self.dir(path).join(file))?
            .write_all(value.as_bytes())
    }

    /// `path` の直下の cgroup で、[`LIMIT_CONTROLLERS`] を使えるようにする。
    fn enable_controllers(&self, path: &str) -> Result<(), String> {
        let available = fs::read_to_string(self.dir(path).join("cgroup.controllers"))
            .map_err(|error| format!("cgroup.controllers を読めない（{}）", error.kind()))?;
        if let Some(missing) = LIMIT_CONTROLLERS
            .iter()
            .find(|name| !available.split_whitespace().any(|have| have == **name))
        {
            return Err(format!("{missing} のコントローラーが委任されていない"));
        }
        let enable = LIMIT_CONTROLLERS.map(|name| format!("+{name}")).join(" ");
        self.write(path, "cgroup.subtree_control", &enable)
            .map_err(|error| format!("コントローラーを有効にできない（{}）", error.kind()))
    }

    /// `/proc/<pid>/cgroup` の v2 の道のり。
    fn cgroup_of(&self, pid: &str) -> Option<String> {
        let text = fs::read_to_string(self.proc.join(pid).join("cgroup")).ok()?;
        text.lines()
            .find_map(|line| line.strip_prefix("0::"))
            .map(str::to_string)
    }
}

/// 自分の cgroup の道のりから、サービスのユニットの道のりを求める。ユニットの直下ならそのまま、1段下
/// （`DelegateSubgroup=`）なら親。どちらでもなければ、そのまま返す。
fn unit_of(own: &str) -> &str {
    let Some((parent, name)) = own.rsplit_once('/') else {
        return own;
    };
    // systemd が作る単位と、実行の親は、本体を移した先ではない。
    let another_unit = [".service", ".scope", ".slice"]
        .iter()
        .any(|suffix| name.ends_with(suffix));
    // `user@….service` の下は利用者の systemd が配る場所で、手で作った cgroup も Deck のユニットの中ではない。
    let user_manager = parent
        .rsplit_once('/')
        .is_some_and(|(_, last)| last.starts_with("user@"));
    if parent.ends_with(".service")
        && !user_manager
        && !another_unit
        && !name.starts_with(ROOT_PREFIX)
    {
        parent
    } else {
        own
    }
}

/// `/proc/<pid>/stat` の開始時刻（起動からの刻み）。comm に空白や括弧が入りうるので、最後の `)` の後ろを読む。
fn start_time(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

/// `cgroup.events` の `populated`。それ以外の中身は「分からない」。
fn populated(events: &str) -> Option<bool> {
    let mut found = events
        .lines()
        .filter_map(|line| line.strip_prefix("populated "));
    let value = match found.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    found.next().is_none().then_some(value)
}

/// 使い方。1つの Service の中では変わらない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    /// 使わない（変数がない、Linux でない）。
    Off,
    /// 使う指定はあるが、使えることを確かめられなかった。
    Broken,
    /// 実行ごとの cgroup に入れてから動かす。
    Ready,
}

impl ExecMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecMode::Off => "off",
            ExecMode::Broken => "broken",
            ExecMode::Ready => "ready",
        }
    }
}

/// Service 自身のプロセス。再起動したあとに、この Service が終わったかを確かめるのに使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceProcess {
    pub pid: u32,
    pub start_time: u64,
    pub cgroup_namespace: String,
    pub pid_namespace: String,
}

/// 実行ごとの cgroup を使えるかを、起動時に1度だけ確かめた結果。
#[derive(Debug, Clone)]
pub struct ExecCgroup {
    mode: ExecMode,
    reason: Option<String>,
    unit_cgroup: Option<String>,
    process: Option<ServiceProcess>,
    root: Option<Arc<ExecRoot>>,
}

impl ExecCgroup {
    /// この PC と環境変数から決める。
    pub fn detect() -> Self {
        let enabled = std::env::var_os(ENABLE_ENV).is_some_and(|value| value == "1");
        Self::detect_in(enabled, ExecPaths::default())
    }

    /// 実行を起こさない起動（待機の起動など）で、確かめずに使わないと決める。
    pub fn off(reason: &str) -> Self {
        let paths = ExecPaths::default();
        Self {
            mode: ExecMode::Off,
            reason: Some(reason.to_string()),
            unit_cgroup: paths.cgroup_of("self").map(|own| unit_of(&own).to_string()),
            process: service_process(&paths),
            root: None,
        }
    }

    /// 場所と指定を決めて確かめる。
    pub fn detect_in(enabled: bool, paths: ExecPaths) -> Self {
        let own = paths.cgroup_of("self");
        let mut found = Self {
            mode: ExecMode::Off,
            reason: None,
            unit_cgroup: own.as_deref().map(|own| unit_of(own).to_string()),
            process: service_process(&paths),
            root: None,
        };
        if !cfg!(target_os = "linux") {
            found.reason = Some("Linux でない".into());
        } else if !enabled {
            found.reason = Some(format!("{ENABLE_ENV}=1 が設定されていない"));
        } else {
            match found.open(&paths, own.as_deref()) {
                Ok(root) => {
                    found.mode = ExecMode::Ready;
                    found.root = Some(Arc::new(root));
                }
                Err(reason) => {
                    eprintln!("deck-agent: 実行ごとの cgroup を使えない: {reason}");
                    found.mode = ExecMode::Broken;
                    found.reason = Some(reason);
                }
            }
        }
        found
    }

    fn open(&self, paths: &ExecPaths, own: Option<&str>) -> Result<ExecRoot, String> {
        if !paths.is_cgroup2() || !paths.cgroup.join("cgroup.controllers").is_file() {
            return Err("cgroup が v2 だけの構成でない".into());
        }
        let own = own.ok_or("自分の cgroup の道のりを読めない")?;
        let unit = unit_of(own).to_string();
        if !unit.ends_with(".service") {
            return Err("自分の cgroup がサービスのユニットでない".into());
        }
        let process = self
            .process
            .as_ref()
            .ok_or("自分の開始時刻か名前空間の番号を読めない")?;
        let members = fs::read_to_string(paths.dir(own).join("cgroup.procs"))
            .map_err(|error| format!("自分の cgroup.procs を読めない（{}）", error.kind()))?;
        if !members
            .lines()
            .any(|line| line.trim() == process.pid.to_string())
        {
            return Err("自分の cgroup に自分がいない".into());
        }
        for (file, what) in [
            ("sys/kernel/random/boot_id", "boot_id"),
            ("sys/kernel/hostname", "ホスト名"),
        ] {
            if paths.text(file).is_none() {
                return Err(format!("{what} を読めない"));
            }
        }
        // 前の Service の片付け残し。空だと分かったものだけを消す。
        sweep_leftovers(paths, &unit);
        let id = crate::runtime::new_uuid().map_err(|error| error.to_string())?;
        let path = format!("{unit}/{ROOT_PREFIX}{}", &id[..8]);
        paths
            .make(&path)
            .map_err(|error| format!("実行の親の cgroup を作れない（{}）", error.kind()))?;
        let dir = paths.dir(&path);
        if let Some(missing) = ["cgroup.kill", "cgroup.events"]
            .into_iter()
            .find(|file| !dir.join(file).is_file())
        {
            let _ = paths.remove_tree(&dir);
            return Err(format!("{missing} がない（kernel が古い）"));
        }
        Ok(ExecRoot {
            paths: paths.clone(),
            path,
            below_unit: own != unit,
            limits: OnceLock::new(),
            next: AtomicU64::new(1),
            pending: Mutex::new(Vec::new()),
        })
    }

    pub fn mode(&self) -> ExecMode {
        self.mode
    }

    /// `Off`・`Broken` の理由。
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// Codex の実行に上限（`memory.max`・`pids.max`）を付けられるか。最初に呼んだときにコントローラーを有効に
    /// するので、Codex を使う構成でだけ呼ぶ。`Err` の PC では、Codex の隔離を確認できたと扱わない。
    pub fn codex_limits(&self) -> Result<(), String> {
        let root = self.root.as_ref();
        root.ok_or("実行ごとの cgroup を使っていない")?.limits()
    }

    /// Service のユニットの cgroup の道のり（読めたとき）。本体が1段下にいても、ユニットのほうを返す。
    pub fn unit_cgroup(&self) -> Option<&str> {
        self.unit_cgroup.as_deref()
    }

    /// 実行の親の道のり（`Ready` のとき）。
    pub fn exec_root(&self) -> Option<&str> {
        self.root.as_ref().map(|root| root.path.as_str())
    }

    pub fn process(&self) -> Option<&ServiceProcess> {
        self.process.as_ref()
    }

    pub(crate) fn root(&self) -> Option<&Arc<ExecRoot>> {
        self.root.as_ref()
    }
}

fn service_process(paths: &ExecPaths) -> Option<ServiceProcess> {
    Some(ServiceProcess {
        pid: std::process::id(),
        start_time: start_time(&paths.text("self/stat")?)?,
        cgroup_namespace: paths.namespace("cgroup")?,
        pid_namespace: paths.namespace("pid")?,
    })
}

/// 同じユニットに残っている、前の Service の実行の親を消す。
fn sweep_leftovers(paths: &ExecPaths, unit: &str) {
    let Ok(entries) = fs::read_dir(paths.dir(unit)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| name.starts_with(ROOT_PREFIX)) else {
            continue;
        };
        if observe_tree(paths, &format!("{unit}/{name}")) == TreeState::Empty
            && let Err(error) = paths.remove_tree(&entry.path())
        {
            eprintln!("deck-agent: 前の実行の cgroup {name} を消せない: {error}");
        }
    }
}

/// 実行の親。
#[derive(Debug)]
pub(crate) struct ExecRoot {
    paths: ExecPaths,
    path: String,
    /// Deck の本体が、ユニットの1段下にいる。
    below_unit: bool,
    /// コントローラーを有効にした結果。
    limits: OnceLock<Result<(), String>>,
    next: AtomicU64,
    /// 空と確かめたが、まだ消せていない実行。
    pending: Mutex<Vec<Leftover>>,
}

#[derive(Debug)]
struct Leftover {
    path: String,
    since: Instant,
}

impl ExecRoot {
    /// 実行1回分の cgroup を作る。
    pub(crate) fn cell(self: &Arc<Self>) -> Result<ExecCell, String> {
        self.sweep();
        let path = format!(
            "{}/e-{}",
            self.path,
            self.next.fetch_add(1, Ordering::Relaxed)
        );
        self.paths
            .make(&path)
            .map_err(|error| format!("実行の cgroup を作れない（{}）", error.kind()))?;
        Ok(ExecCell {
            root: Arc::clone(self),
            path,
            placed: false,
            empty: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        })
    }

    fn limits(&self) -> Result<(), String> {
        self.limits.get_or_init(|| self.enable_limits()).clone()
    }

    fn enable_limits(&self) -> Result<(), String> {
        if !self.below_unit {
            return Err("Deck の本体がユニットの直下にいる（DelegateSubgroup= が要る）".into());
        }
        // ユニット、実行の親の順に有効にすると、実行の cgroup に上限のファイルができる。
        let (unit, _) = self.path.rsplit_once('/').ok_or("実行の親の道のりが違う")?;
        self.paths.enable_controllers(unit)?;
        self.paths.enable_controllers(&self.path)
    }

    /// 上限を付けた、Codex の実行1回分の cgroup。付けられなければ作らない。
    pub(crate) fn codex_cell(self: &Arc<Self>) -> Result<ExecCell, String> {
        // 有効にしてから作る。
        self.limits()?;
        let cell = self.cell()?;
        for (file, value) in [
            ("memory.max", CODEX_MEMORY_MAX),
            ("pids.max", CODEX_PIDS_MAX),
        ] {
            if let Err(error) = self.paths.write(&cell.path, file, &value.to_string()) {
                cell.finish();
                return Err(format!("{file} を書けない（{}）", error.kind()));
            }
        }
        Ok(cell)
    }

    /// 停止したシェルが、自分の道のりを確かめるために読むファイル。
    pub(crate) fn self_cgroup(&self) -> PathBuf {
        self.paths.proc.join("self/cgroup")
    }

    fn finish(&self, path: &str) {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Leftover {
                path: path.to_string(),
                since: Instant::now(),
            });
        self.sweep();
    }

    /// 片付け待ちをやり直す。失敗しても停止の証拠は変わらない。
    fn sweep(&self) {
        self.sweep_within(SWEEP_LIMIT);
    }

    fn sweep_within(&self, limit: Duration) {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        pending.retain(|left| {
            let zombies = crate::process::reap_zombies_in(&self.paths.proc, &left.path);
            let removed = self.paths.remove_tree(&self.paths.dir(&left.path));
            if zombies == 0 && removed.is_ok() {
                return false;
            }
            if left.since.elapsed() < limit {
                return true;
            }
            eprintln!(
                "deck-agent: 終わった実行の cgroup {} の片付けをやめる（回収できないゾンビ {zombies} 件、{}）",
                left.path,
                match removed {
                    Ok(()) => "cgroup は消した".to_string(),
                    Err(error) => format!("cgroup を消せない: {error}"),
                }
            );
            false
        });
    }

    #[cfg(test)]
    pub(crate) fn self_path(&self) -> &str {
        &self.path
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.pending.lock().unwrap().len()
    }
}

/// 実行1回分の cgroup。
#[derive(Debug)]
pub(crate) struct ExecCell {
    root: Arc<ExecRoot>,
    path: String,
    /// 直接の子を入れて、道のりの一致まで確かめた。
    placed: bool,
    /// 入れたあとに、一度でも空と確かめた。名前は使い回さず、Deck が後から入れることもないので覚えてよい。
    empty: AtomicBool,
    finished: AtomicBool,
}

impl ExecCell {
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn placed(&self) -> bool {
        self.placed
    }

    /// 停止した子を入れ、入ったことを `/proc/<pid>/cgroup` で確かめる。
    pub(crate) fn place(&mut self, pid: u32) -> Result<(), String> {
        let paths = &self.root.paths;
        let dir = paths.dir(&self.path);
        fs::OpenOptions::new()
            .write(true)
            .open(dir.join("cgroup.procs"))
            .and_then(|mut file| file.write_all(pid.to_string().as_bytes()))
            .map_err(|error| format!("子を実行の cgroup に入れられない（{error}）"))?;
        if let Some(kernel) = &paths.kernel {
            kernel.placed(&dir, pid);
        }
        match paths.cgroup_of(&pid.to_string()) {
            Some(path) if path == self.path => {
                self.placed = true;
                Ok(())
            }
            Some(_) => Err("子が実行の cgroup に入っていない".into()),
            None => Err("子の cgroup を確かめられない".into()),
        }
    }

    /// 中と配下に生きたプロセスがいないか。読めない・解析できなければ `None`。
    pub(crate) fn is_empty(&self) -> Option<bool> {
        if self.empty.load(Ordering::SeqCst) {
            return Some(true);
        }
        let events =
            fs::read_to_string(self.root.paths.dir(&self.path).join("cgroup.events")).ok()?;
        let empty = !populated(&events)?;
        // 入れる前の空は、この実行が終わったことを示さない。
        if empty && self.placed {
            self.empty.store(true, Ordering::SeqCst);
        }
        Some(empty)
    }

    /// 中と配下の全員に SIGKILL を送る。
    pub(crate) fn kill(&self) -> std::io::Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .open(self.root.paths.dir(&self.path).join("cgroup.kill"))?
            .write_all(b"1")
    }

    /// 空で、直接の子も回収したあとに呼ぶ。片付けは1度だけ頼み、残れば次の起動・終了のときにやり直す。
    pub(crate) fn finish(&self) {
        if !self.finished.swap(true, Ordering::SeqCst) {
            self.root.finish(&self.path);
        }
    }
}

/// 前の Service のプロセスの今。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Ended,
    Alive,
    /// 読めない。生きているのと同じに扱う。
    Unreadable,
}

/// 前の Service の cgroup の今。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeState {
    /// ない。cgroup は中に生きたプロセスがある間は消せないので、空だったことを示す。
    Gone,
    Empty,
    Populated,
    /// 読めない。残っているのと同じに扱う。
    Unreadable,
}

/// `pid` が、開始時刻の一致する同じプロセスのまま動いているか。
pub fn observe_process(paths: &ExecPaths, pid: u32, started: u64) -> ProcessState {
    match fs::read_to_string(paths.proc.join(pid.to_string()).join("stat")) {
        Err(error) if error.kind() == ErrorKind::NotFound => ProcessState::Ended,
        Err(_) => ProcessState::Unreadable,
        Ok(stat) => match start_time(&stat) {
            Some(now) if now != started => ProcessState::Ended,
            Some(_) => ProcessState::Alive,
            None => ProcessState::Unreadable,
        },
    }
}

/// cgroup の道のりに、生きたプロセスがいるか。「ない」と言うのは、cgroup2 の下を1段ずつ開き、ある段が
/// 見つからず、その親は一覧まで読めたときだけ（権限の不足や I/O の失敗は「ない」にしない）。
pub fn observe_tree(paths: &ExecPaths, path: &str) -> TreeState {
    let names: Option<Vec<&str>> = Path::new(path)
        .components()
        .filter(|component| *component != Component::RootDir)
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let Some(names) = names.filter(|names| !names.is_empty() && path.starts_with('/')) else {
        return TreeState::Unreadable;
    };
    if !paths.is_cgroup2() {
        return TreeState::Unreadable;
    }
    'again: for _ in 0..TREE_RETRIES {
        let mut dir = paths.cgroup.clone();
        for name in &names {
            let listed = fs::read_dir(&dir)
                .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>().map(drop));
            match listed {
                Ok(()) => {}
                Err(error) if vanished(&error) => continue 'again,
                Err(_) => return TreeState::Unreadable,
            }
            dir.push(name);
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return TreeState::Unreadable,
                Err(error) if error.kind() == ErrorKind::NotFound => return TreeState::Gone,
                Err(_) => return TreeState::Unreadable,
            }
        }
        return match fs::read_to_string(dir.join("cgroup.events")) {
            Ok(events) => match populated(&events) {
                Some(false) => TreeState::Empty,
                Some(true) => TreeState::Populated,
                None => TreeState::Unreadable,
            },
            Err(error) if vanished(&error) => continue 'again,
            Err(_) => TreeState::Unreadable,
        };
    }
    TreeState::Unreadable
}

/// 見ている間に消えた（ENOENT・ENODEV）。
fn vanished(error: &std::io::Error) -> bool {
    const ENODEV: i32 = 19;
    error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(ENODEV)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testing::{FAKE_UNIT, FakeCgroup, fake_stat};

    #[test]
    fn it_is_used_only_when_the_unit_allows_it_and_every_condition_holds() {
        let fake = FakeCgroup::new();
        let off = ExecCgroup::detect_in(false, fake.paths());
        assert_eq!(off.mode(), ExecMode::Off);
        assert!(off.reason().is_some() && off.exec_root().is_none());
        // 使わなくても、前の起動の確認に使う道のりとプロセスは記録できる。
        assert_eq!(off.unit_cgroup(), Some(FAKE_UNIT));
        assert_eq!(off.process().unwrap().start_time, 777);

        let ready = fake.ready();
        assert_eq!(ready.mode(), ExecMode::Ready);
        let root = ready.exec_root().unwrap();
        assert!(
            root.starts_with(&format!("{FAKE_UNIT}/deck-exec-")),
            "{root}"
        );
        assert!(fake.at(root).is_dir());

        type Break = fn(&FakeCgroup);
        let broken: [(&str, Break); 8] = [
            ("v2", |f| {
                fs::remove_file(f.cgroup().join("cgroup.controllers")).unwrap()
            }),
            ("サービスのユニットでない", |f| {
                fs::write(
                    f.proc().join("self/cgroup"),
                    "0::/user.slice/session.scope\n",
                )
                .unwrap()
            }),
            ("道のりを読めない", |f| {
                fs::write(f.proc().join("self/cgroup"), "1:cpu:/x.service\n").unwrap()
            }),
            ("自分がいない", |f| {
                fs::write(f.at(FAKE_UNIT).join("cgroup.procs"), "1\n").unwrap()
            }),
            ("名前空間", |f| {
                fs::remove_file(f.proc().join("self/ns/pid")).unwrap()
            }),
            ("開始時刻", |f| {
                fs::write(f.proc().join("self/stat"), "garbage").unwrap()
            }),
            ("boot_id", |f| {
                fs::remove_file(f.proc().join("sys/kernel/random/boot_id")).unwrap()
            }),
            ("ホスト名", |f| {
                fs::remove_file(f.proc().join("sys/kernel/hostname")).unwrap()
            }),
        ];
        for (what, breaks) in broken {
            let fake = FakeCgroup::new();
            breaks(&fake);
            let exec = ExecCgroup::detect_in(true, fake.paths());
            assert_eq!(exec.mode(), ExecMode::Broken, "{what}");
            assert!(exec.reason().unwrap().contains(what), "{:?}", exec.reason());
            assert!(exec.root().is_none(), "{what}");
        }
    }

    /// `cgroup.kill` のない kernel では使わず、作った親も残さない。
    #[test]
    fn a_kernel_without_cgroup_kill_is_broken_and_leaves_nothing() {
        struct Old(Arc<FakeCgroup>);
        impl FakeKernel for Old {
            fn created(&self, dir: &Path) {
                self.0.created(dir);
                fs::remove_file(dir.join("cgroup.kill")).unwrap();
            }
            fn placed(&self, _: &Path, _: u32) {}
            fn removing(&self, dir: &Path) -> std::io::Result<()> {
                self.0.removing(dir)
            }
        }
        let fake = FakeCgroup::new();
        let paths = ExecPaths {
            kernel: Some(Arc::new(Old(fake.clone()))),
            ..fake.paths()
        };
        let exec = ExecCgroup::detect_in(true, paths);
        assert_eq!(exec.mode(), ExecMode::Broken);
        assert!(exec.reason().unwrap().contains("cgroup.kill"));
        let dirs = fs::read_dir(fake.at(FAKE_UNIT)).unwrap().flatten();
        assert_eq!(dirs.filter(|e| e.path().is_dir()).count(), 0);
    }

    #[test]
    fn the_unit_is_found_from_directly_below_it_and_nowhere_else() {
        for (own, unit) in [
            ("/a.slice/x.service", "/a.slice/x.service"),
            ("/a.slice/x.service/deck", "/a.slice/x.service"),
            ("/user@1.service/init.scope", "/user@1.service/init.scope"),
            ("/user@1.service/app.slice", "/user@1.service/app.slice"),
            ("/user@1.service/deck", "/user@1.service/deck"),
            ("/x.service/deck-exec-1", "/x.service/deck-exec-1"),
            ("/x.service/deck/deeper", "/x.service/deck/deeper"),
        ] {
            assert_eq!(unit_of(own), unit, "{own}");
        }
    }

    /// 本体が1段下でも使え、実行の親はユニットの直下に作る。起動の記録に残すのはユニットの道のり。
    #[test]
    fn a_service_one_level_below_its_unit_uses_the_unit() {
        let fake = FakeCgroup::new();
        fake.move_below_unit();
        let exec = fake.ready();
        assert_eq!(exec.unit_cgroup(), Some(FAKE_UNIT));
        let root = exec.exec_root().unwrap();
        assert!(
            root.starts_with(&format!("{FAKE_UNIT}/deck-exec-")),
            "{root}"
        );
    }

    /// 上限は、本体が1段下で、コントローラーが委任されているときだけ付く。頼まれるまでは何も有効にしない。
    #[test]
    fn codex_limits_need_a_service_below_its_unit_and_both_controllers() {
        let enabled = |fake: &FakeCgroup, path: &str| {
            fs::read_to_string(fake.at(path).join("cgroup.subtree_control")).unwrap()
        };
        let direct = FakeCgroup::new();
        let exec = direct.ready();
        assert!(exec.codex_limits().unwrap_err().contains("直下"));
        assert_eq!(enabled(&direct, FAKE_UNIT), "");

        let without = FakeCgroup::new();
        without.move_below_unit();
        fs::write(without.at(FAKE_UNIT).join("cgroup.controllers"), "pids\n").unwrap();
        let exec = without.ready();
        assert!(exec.codex_limits().unwrap_err().contains("memory"));
        assert_eq!(enabled(&without, FAKE_UNIT), "");

        let below = FakeCgroup::new();
        below.move_below_unit();
        let exec = below.ready();
        let root = exec.exec_root().unwrap().to_string();
        let claude = exec.root().unwrap().cell().unwrap();
        assert_eq!(enabled(&below, FAKE_UNIT), "");
        assert_eq!(exec.codex_limits(), Ok(()));
        for path in [FAKE_UNIT, root.as_str()] {
            assert_eq!(enabled(&below, path), "+memory +pids");
        }
        let codex = exec.root().unwrap().codex_cell().unwrap();
        let read = |cell: &ExecCell, file: &str| {
            fs::read_to_string(below.at(cell.path()).join(file)).unwrap_or_default()
        };
        assert_eq!(read(&codex, "memory.max"), "4294967296");
        assert_eq!(read(&codex, "pids.max"), "1024");
        assert_eq!(read(&claude, "memory.max"), "");
    }

    /// 本物の kernel で、上限が書けて効いている値になる。委任されたユニットの中でだけ動く。ユニットの直下なら
    /// 付けられず、1段下（`-p DelegateSubgroup=deck`）なら付く。1段下で回すときは
    /// `-E DECK_TEST_DELEGATE_SUBGROUP=deck` も足す。指定と実際の形が違えば落ちる。
    #[test]
    #[ignore = "委任されたユニットの中で動かす（tests/stop_real_cgroup.rs の先頭の手順）"]
    fn real_cgroup_codex_limits() {
        let exec = ExecCgroup::detect();
        assert_eq!(exec.mode(), ExecMode::Ready, "{:?}", exec.reason());
        let paths = ExecPaths::default();
        let own = paths.cgroup_of("self").unwrap();
        let below = std::env::var_os("DECK_TEST_DELEGATE_SUBGROUP").is_some_and(|v| !v.is_empty());
        assert_eq!(exec.unit_cgroup() != Some(own.as_str()), below, "{own}");
        if !below {
            assert!(exec.codex_limits().is_err());
            return;
        }
        assert_eq!(exec.codex_limits(), Ok(()));
        let cell = exec.root().unwrap().codex_cell().unwrap();
        let read = |file: &str| fs::read_to_string(paths.dir(cell.path()).join(file)).unwrap();
        assert_eq!(read("memory.max").trim(), "4294967296");
        assert_eq!(read("pids.max").trim(), "1024");
        cell.finish();
    }

    #[test]
    fn populated_is_decided_only_from_a_well_formed_line() {
        for (text, expected) in [
            ("populated 0\nfrozen 0\n", Some(false)),
            ("frozen 0\npopulated 1\n", Some(true)),
            ("populated 2\n", None),
            ("populated\n", None),
            ("populated 0\npopulated 1\n", None),
            ("", None),
        ] {
            assert_eq!(populated(text), expected, "{text:?}");
        }
    }

    /// 空は `populated 0` だけ。壊れた中身・読めない・ないは「確かめられない」。入れる前の空は覚えない。
    #[test]
    fn a_cell_is_empty_only_when_the_kernel_says_so() {
        let fake = FakeCgroup::new();
        let exec = fake.ready();
        let mut cell = exec.root().unwrap().cell().unwrap();
        assert_eq!(cell.is_empty(), Some(true));
        cell.place(4321).unwrap();
        assert_eq!(cell.is_empty(), Some(false));
        let path = cell.path().to_string();
        fake.set_events(&path, "garbage\n");
        assert_eq!(cell.is_empty(), None);
        let events = fake.at(&path).join("cgroup.events");
        fs::remove_file(&events).unwrap();
        assert_eq!(cell.is_empty(), None);
        fake.set_events(&path, "populated 0\n");
        assert_eq!(cell.is_empty(), Some(true));
        // 一度空と確かめたら、cgroup を消したあとも空のまま。
        fs::remove_file(&events).unwrap();
        assert_eq!(cell.is_empty(), Some(true));
    }

    /// 消せない間は待ち列に残り、空の判定は変わらない。次の起動で片付く。上限を過ぎたらやめる。
    #[test]
    fn a_cell_that_cannot_be_removed_is_retried_and_changes_no_evidence() {
        let fake = FakeCgroup::new();
        let exec = fake.ready();
        let root = exec.root().unwrap();
        let mut cell = root.cell().unwrap();
        cell.place(4321).unwrap();
        fake.set_events(cell.path(), "populated 0\n");
        assert_eq!(cell.is_empty(), Some(true));
        fake.sticky.store(true, Ordering::SeqCst);
        cell.finish();
        assert_eq!((cell.is_empty(), root.waiting()), (Some(true), 1));
        assert!(fake.at(cell.path()).is_dir());
        fake.sticky.store(false, Ordering::SeqCst);
        let next = root.cell().unwrap();
        assert_eq!(root.waiting(), 0);
        assert!(!fake.at(cell.path()).exists());
        fake.sticky.store(true, Ordering::SeqCst);
        next.finish();
        root.sweep_within(Duration::ZERO);
        assert_eq!(root.waiting(), 0);
        assert!(fake.at(next.path()).is_dir());
    }

    /// 前の Service の残りは、空のものだけを起動時に消す。
    #[test]
    fn leftovers_of_an_earlier_service_are_removed_only_when_empty() {
        let fake = FakeCgroup::new();
        for (name, events) in [
            ("deck-exec-a", "populated 0\n"),
            ("deck-exec-b", "populated 1\n"),
        ] {
            let path = format!("{FAKE_UNIT}/{name}");
            fake.paths().make(&path).unwrap();
            fake.paths().make(&format!("{path}/e-1")).unwrap();
            fake.set_events(&path, events);
        }
        fake.ready();
        assert!(!fake.at(&format!("{FAKE_UNIT}/deck-exec-a")).exists());
        assert!(fake.at(&format!("{FAKE_UNIT}/deck-exec-b/e-1")).is_dir());
    }

    /// 「ない」と言うのは、親まで一覧できて、その段だけが見つからないときだけ。
    #[test]
    fn a_tree_is_gone_only_when_its_parent_can_be_listed() {
        let fake = FakeCgroup::new();
        let paths = fake.paths();
        let root = fake.ready().exec_root().unwrap().to_string();
        assert_eq!(observe_tree(&paths, &root), TreeState::Empty);
        fake.set_events(&root, "populated 1\n");
        assert_eq!(observe_tree(&paths, &root), TreeState::Populated);
        fake.set_events(&root, "?\n");
        assert_eq!(observe_tree(&paths, &root), TreeState::Unreadable);
        fs::remove_file(fake.at(&root).join("cgroup.events")).unwrap();
        assert_eq!(observe_tree(&paths, &root), TreeState::Unreadable);
        for gone in [format!("{FAKE_UNIT}/none"), "/no.slice/a/b".to_string()] {
            assert_eq!(observe_tree(&paths, &gone), TreeState::Gone);
        }
        for odd in ["", "/", "a.service", "/../a", "/user.slice/../x"] {
            assert_eq!(observe_tree(&paths, odd), TreeState::Unreadable, "{odd:?}");
        }
        // 親を読む権限がなければ、下がないとも言わない（root では権限が効かないので飛ばす）。
        let unit = fake.at(FAKE_UNIT);
        fs::set_permissions(&unit, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&unit).is_err() {
            assert_eq!(
                observe_tree(&paths, &format!("{FAKE_UNIT}/none")),
                TreeState::Unreadable
            );
        }
        fs::set_permissions(&unit, fs::Permissions::from_mode(0o755)).unwrap();
        // cgroup2 でない場所は、何も言えない。
        let plain = ExecPaths {
            kernel: None,
            ..paths
        };
        assert_eq!(observe_tree(&plain, "/no.slice"), TreeState::Unreadable);
    }

    #[test]
    fn a_process_has_ended_when_it_is_missing_or_its_pid_was_reused() {
        let fake = FakeCgroup::new();
        let paths = fake.paths();
        assert_eq!(observe_process(&paths, 55, 777), ProcessState::Ended);
        let dir = fake.proc().join("55");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stat"), fake_stat(55, 777)).unwrap();
        assert_eq!(observe_process(&paths, 55, 777), ProcessState::Alive);
        assert_eq!(observe_process(&paths, 55, 778), ProcessState::Ended);
        fs::write(dir.join("stat"), "55 (x").unwrap();
        assert_eq!(observe_process(&paths, 55, 777), ProcessState::Unreadable);
    }
}
