//! テスト用の一時フォルダ。依存を足さないために、自分で作って消す。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "deck-agent-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 一時フォルダで偽る cgroupfs と /proc（#773）。
pub(crate) struct FakeCgroup {
    pub dir: TempDir,
    /// 子を入れたあとに `/proc/<pid>/cgroup` へ書く道のりを、入れた場所と違うものにする。
    pub stray: std::sync::atomic::AtomicBool,
    /// `rmdir` を断る。
    pub sticky: std::sync::atomic::AtomicBool,
    /// 子を入れても `populated 0` のままにする（子を本当に動かす試験で、終わりが見えるようにする）。
    pub empties: std::sync::atomic::AtomicBool,
}

pub(crate) const FAKE_UNIT: &str = r"/user.slice/app-deck\x2dservice.slice/deck.service";

impl FakeCgroup {
    /// ユニット [`FAKE_UNIT`] の中で動く、使える条件のそろった環境。
    pub fn new() -> std::sync::Arc<Self> {
        let fake = Self {
            dir: TempDir::new(),
            stray: false.into(),
            sticky: false.into(),
            empties: false.into(),
        };
        let (cgroup, proc) = (fake.cgroup(), fake.proc());
        let unit = fake.at(FAKE_UNIT);
        fs::create_dir_all(&unit).unwrap();
        fs::write(unit.join("cgroup.controllers"), "memory pids\n").unwrap();
        fs::write(unit.join("cgroup.subtree_control"), "").unwrap();
        fs::write(cgroup.join("cgroup.controllers"), "cpu memory\n").unwrap();
        fs::write(
            unit.join("cgroup.procs"),
            format!("1\n{}\n", std::process::id()),
        )
        .unwrap();
        fs::create_dir_all(proc.join("self/ns")).unwrap();
        fs::create_dir_all(proc.join("sys/kernel/random")).unwrap();
        fs::write(proc.join("self/cgroup"), format!("0::{FAKE_UNIT}\n")).unwrap();
        fs::write(proc.join("self/stat"), fake_stat(std::process::id(), 777)).unwrap();
        for name in ["cgroup", "pid"] {
            std::os::unix::fs::symlink(format!("{name}:[1]"), proc.join("self/ns").join(name))
                .unwrap();
        }
        fs::write(proc.join("sys/kernel/random/boot_id"), "boot-1\n").unwrap();
        fs::write(proc.join("sys/kernel/hostname"), "host-1\n").unwrap();
        std::sync::Arc::new(fake)
    }

    pub fn cgroup(&self) -> PathBuf {
        self.dir.path().join("cgroup")
    }

    pub fn proc(&self) -> PathBuf {
        self.dir.path().join("proc")
    }

    /// cgroup の道のりに当たるフォルダ。
    pub fn at(&self, path: &str) -> PathBuf {
        self.cgroup().join(path.trim_start_matches('/'))
    }

    pub fn paths(self: &std::sync::Arc<Self>) -> crate::ExecPaths {
        crate::ExecPaths {
            cgroup: self.cgroup(),
            proc: self.proc(),
            kernel: Some(self.clone()),
        }
    }

    /// 本体を、ユニットの1段下へ移した形にする。
    pub fn move_below_unit(&self) {
        let below = format!("{FAKE_UNIT}/deck");
        fs::create_dir(self.at(&below)).unwrap();
        fs::write(
            self.at(&below).join("cgroup.procs"),
            format!("{}\n", std::process::id()),
        )
        .unwrap();
        fs::write(self.at(FAKE_UNIT).join("cgroup.procs"), "").unwrap();
        fs::write(self.proc().join("self/cgroup"), format!("0::{below}\n")).unwrap();
    }

    /// 使えると確かめた状態。
    pub fn ready(self: &std::sync::Arc<Self>) -> crate::ExecCgroup {
        let exec = crate::ExecCgroup::detect_in(true, self.paths());
        assert_eq!(exec.reason(), None);
        exec
    }

    pub fn set_events(&self, path: &str, text: &str) {
        fs::write(self.at(path).join("cgroup.events"), text).unwrap();
    }
}

/// `/proc/<pid>/stat` の1行。
pub(crate) fn fake_stat(pid: u32, started: u64) -> String {
    format!("{pid} (de ck) x) S 1 {pid} {pid} 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {started} 0 0\n")
}

impl crate::FakeKernel for FakeCgroup {
    fn created(&self, dir: &Path) {
        for (name, text) in [
            ("cgroup.procs", ""),
            ("cgroup.kill", ""),
            ("cgroup.events", "populated 0\nfrozen 0\n"),
            ("cgroup.controllers", "memory pids\n"),
            ("cgroup.subtree_control", ""),
        ] {
            fs::write(dir.join(name), text).unwrap();
        }
        // kernel は、親がコントローラーを有効にしている cgroup にだけ、上限のファイルを作る。
        let parent = dir.parent().unwrap().join("cgroup.subtree_control");
        if fs::read_to_string(parent).is_ok_and(|enabled| enabled.contains("+memory")) {
            for name in ["memory.max", "pids.max"] {
                fs::write(dir.join(name), "").unwrap();
            }
        }
    }

    fn placed(&self, dir: &Path, pid: u32) {
        let path = dir.strip_prefix(self.cgroup()).unwrap().to_str().unwrap();
        let shown = if self.stray.load(Ordering::SeqCst) {
            FAKE_UNIT.to_string()
        } else {
            format!("/{path}")
        };
        let populated = u8::from(!self.empties.load(Ordering::SeqCst));
        let events = format!("populated {populated}\nfrozen 0\n");
        fs::write(dir.join("cgroup.events"), events).unwrap();
        let proc = self.proc().join(pid.to_string());
        fs::create_dir_all(&proc).unwrap();
        for at in [proc, self.proc().join("self")] {
            fs::write(at.join("cgroup"), format!("0::{shown}\n")).unwrap();
        }
    }

    fn removing(&self, dir: &Path) -> std::io::Result<()> {
        if self.sticky.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::ResourceBusy.into());
        }
        for name in [
            "cgroup.procs",
            "cgroup.kill",
            "cgroup.events",
            "cgroup.controllers",
            "cgroup.subtree_control",
            "memory.max",
            "pids.max",
        ] {
            let _ = fs::remove_file(dir.join(name));
        }
        Ok(())
    }
}
