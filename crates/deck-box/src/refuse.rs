//! 箱を組む前の断り。見せてはいけないものと、形のおかしいもの。

use std::ffi::OsStr;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Component, Path, PathBuf};

use crate::{BoxSpec, Entry, Hidden};

/// 箱を組めないわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// 断ったもの（場所か、環境変数の名前）。
    pub what: PathBuf,
    pub why: &'static str,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}：{}", self.what.display(), self.why)
    }
}

impl std::error::Error for Refusal {}

/// 中も含めて見せない場所。鍵の口（D-Bus・systemd・Docker）、カーネルと、ほかのプロセスの様子。
const NEVER: [&str; 5] = ["/run", "/sys", "/proc", "/dev", "/var"];
/// 箱が自分で作る場所。上に重ねさせない。
const OWN: [&str; 3] = ["/proc", "/dev", "/sys"];
/// そのものは見せない場所。
const ROOTS: [&str; 3] = ["/home", "/root", "/tmp"];

fn no(what: impl AsRef<OsStr>, why: &'static str) -> Refusal {
    Refusal {
        what: what.as_ref().into(),
        why,
    }
}

pub(crate) fn check(spec: &BoxSpec) -> Result<(), Refusal> {
    plain(&spec.bwrap)?;
    plain(&spec.cwd)?;
    for hidden in &spec.hidden {
        let (Hidden::Root(path) | Hidden::Tree(path)) = hidden;
        plain(path)?;
    }
    let mut seen: Vec<&Path> = Vec::new();
    for (inside, entry) in &spec.entries {
        plain(inside)?;
        if inside == Path::new("/") || OWN.iter().any(|own| inside.starts_with(own)) {
            return Err(no(inside, "箱が自分で作る場所なので、重ねられない"));
        }
        if seen.contains(&inside.as_path()) {
            return Err(no(inside, "同じ場所に2つ見せようとしている"));
        }
        seen.push(inside);
        match entry {
            Entry::Show { host, write } => shown(spec, host, *write)?,
            Entry::Empty { max_bytes: 0 } => return Err(no(inside, "大きさの上限が 0")),
            Entry::Empty { .. } | Entry::Link { .. } => {}
        }
    }
    for (name, value) in &spec.env {
        let bad = |byte: &u8| *byte == b'=' || *byte == 0;
        if name.is_empty() || name.as_bytes().iter().any(bad) || value.as_bytes().contains(&0) {
            return Err(no(name, "環境変数の名前か値に、使えない文字がある"));
        }
    }
    Ok(())
}

/// 絶対の道のりで、`.`・`..` も、余分な `/` もないか。書いたとおりの場所が、確かめた場所になるように。
fn plain(path: &Path) -> Result<(), Refusal> {
    let bytes = path.as_os_str().as_bytes();
    let rebuilt: PathBuf = path.components().collect();
    if !path.is_absolute()
        || bytes.contains(&0)
        || path.components().any(|part| part == Component::ParentDir)
        || rebuilt.as_os_str() != path.as_os_str()
    {
        return Err(no(
            path,
            "絶対の道のりで、`.`・`..`・余分な `/` を使わずに書く",
        ));
    }
    Ok(())
}

/// PC の `host` を見せてよいか。
fn shown(spec: &BoxSpec, host: &Path, write: bool) -> Result<(), Refusal> {
    plain(host)?;
    const HIDDEN: &str = "見せてはいけない場所";
    // `path` そのものか、それを含むフォルダか。
    let covers = |path: &Path| path.starts_with(host);
    if NEVER.iter().any(|path| host.starts_with(path) || covers(Path::new(path)))
        || ROOTS.iter().any(|path| covers(Path::new(path)))
        // だれかのホームそのもの。
        || host.parent() == Some(Path::new("/home"))
    {
        return Err(no(host, HIDDEN));
    }
    for hidden in &spec.hidden {
        let refused = match hidden {
            Hidden::Root(path) => covers(path),
            Hidden::Tree(path) => covers(path) || host.starts_with(path),
        };
        if refused {
            return Err(no(host, HIDDEN));
        }
    }
    if write
        && ["/usr", "/etc", "/boot"]
            .iter()
            .any(|path| host.starts_with(path))
    {
        return Err(no(host, "PC の仕組みの場所は、読むだけでしか見せない"));
    }
    let Ok(meta) = host.symlink_metadata() else {
        return Err(no(host, "ない場所か、調べられない場所"));
    };
    let kind = meta.file_type();
    if !kind.is_dir() && !kind.is_file() || kind.is_socket() || kind.is_fifo() {
        return Err(no(host, "ふつうのファイルでもフォルダでもない"));
    }
    // 途中のリンクも含めて、書いた道のりが実際の場所か。
    if host.canonicalize().ok().as_deref() != Some(host) {
        return Err(no(host, "リンクを通る道のり。実際の場所を書く"));
    }
    Ok(())
}
