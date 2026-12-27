//! どの箱にも要る、PC の土台（`/usr` など）と、`bwrap` の置き場所。

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{BoxSpec, Entry};

/// `bwrap` の置き場所。`PATH` からは探さない。
const BWRAP: &str = "/usr/bin/bwrap";

/// `/usr` の外にあることがある、プログラムと部品の置き場所。今の配布版では、どれも `/usr` の中へのリンク。
const LINKED: [&str; 5] = ["/bin", "/sbin", "/lib", "/lib32", "/lib64"];

/// `/etc` のうち見せるもの。利用者の名前、名前引きの順、部品の一覧、証明書、時刻だけ。`resolv.conf`・
/// `hosts`・鍵は見せない。
const ETC: [&str; 7] = [
    "alternatives",
    "group",
    "ld.so.cache",
    "localtime",
    "nsswitch.conf",
    "passwd",
    "ssl/certs",
];

/// [`BoxSpec::probe`] で、箱の中に作ってみる箱。
const INNER: &[&str] = &[
    BWRAP,
    "--unshare-all",
    "--unshare-user",
    "--ro-bind",
    "/",
    "/",
    "--proc",
    "/proc",
    "--dev",
    "/dev",
    "/usr/bin/true",
];

/// [`BoxSpec::probe`] で待つ時間の上限。
const PROBE_WAIT: Duration = Duration::from_secs(10);

/// 使ってよい `bwrap`。管理者の持ち物で、ほかの人が書けないものだけ。なければ、わけを返す。
pub fn find_bwrap() -> Result<PathBuf, String> {
    let path = Path::new(BWRAP);
    if !cfg!(target_os = "linux") {
        return Err("この PC（Linux でない）では、箱を作れない".into());
    }
    let meta = path
        .symlink_metadata()
        .map_err(|_| format!("{BWRAP} がない（bubblewrap が入っていない）"))?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(format!("{BWRAP} が、管理者だけが書けるファイルでない"));
    }
    Ok(path.into())
}

impl BoxSpec {
    /// PC の土台を読むだけで見せる：`/usr`、`/bin` などの印、`/etc` の決めたものだけ。ないものは飛ばす。
    pub fn system(mut self) -> Self {
        self = self.read("/usr");
        for path in LINKED {
            let path = Path::new(path);
            match path.read_link() {
                Ok(target) => self.entries.push((path.into(), Entry::Link { target })),
                Err(_) if path.is_dir() => self = self.read(path),
                Err(_) => {}
            }
        }
        for name in ETC {
            let path = Path::new("/etc").join(name);
            // `/etc/localtime` などは `/usr` の中へのリンク。先のファイルを、元の名前で見せる。
            if let Ok(real) = path.canonicalize()
                && (real.starts_with("/usr") || real.starts_with("/etc"))
            {
                self = self.read_at(real, path);
            }
        }
        self
    }

    /// この箱が本当に作れるかを、中で `true` を1回動かして確かめる。だめなら、わけを返す。
    ///
    /// 使うときと同じ引数で試す。別の箱で試すと、使えない引数に気づけない。[`Self::nested`] なら、中で
    /// もう1つ箱を作るところまで試す。
    pub fn probe(&self) -> Result<(), String> {
        let prefix = self.prefix().map_err(|refusal| refusal.to_string())?;
        let (program, args) = prefix.split_first().ok_or("引数がない")?;
        let mut child = Command::new(program)
            .args(args)
            .args(if self.nested {
                INNER
            } else {
                &["/usr/bin/true"]
            })
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("{}: {error}", program.display()))?;
        let limit = Instant::now() + PROBE_WAIT;
        let status = loop {
            match child.try_wait().map_err(|error| error.to_string())? {
                Some(status) => break status,
                None if Instant::now() > limit => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("箱の試しが時間切れになった".into());
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        if status.success() {
            return Ok(());
        }
        let mut said = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut said);
        }
        let said = said.lines().next().unwrap_or_default();
        Err(format!("箱を作れない（{status}）：{said}"))
    }
}
