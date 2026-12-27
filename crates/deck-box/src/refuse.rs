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
/// そのものは見せない場所。中のものは、名前を挙げれば見せてよい。
const ROOTS: [&str; 6] = ["/home", "/root", "/tmp", "/etc", "/mnt", "/media"];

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
            Entry::Show { host, write } => shown(spec, inside, host, *write)?,
            Entry::Empty { max_bytes: 0 } => return Err(no(inside, "大きさの上限が 0")),
            Entry::Empty { .. } | Entry::Link { .. } => {}
        }
        placed(spec, inside, entry)?;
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

/// `inside` に重ねられるか。見せたフォルダの中なら、PC の側にも同じ種類のものがあるか。
///
/// `bwrap` は、重ねる場所がないと自分で作る。見せたフォルダの中では PC の側にでき、途中が（前の箱の中で
/// 置かれた）リンクなら、たどった先にできる。
fn placed(spec: &BoxSpec, inside: &Path, entry: &Entry) -> Result<(), Refusal> {
    let host = match spec.above(inside) {
        None | Some((_, Entry::Empty { .. })) => return Ok(()),
        Some((_, Entry::Link { .. })) => return Err(no(inside, "リンクの下には重ねられない")),
        Some((top, Entry::Show { host, .. })) => {
            host.join(inside.strip_prefix(top).unwrap_or(inside))
        }
    };
    let is_dir = match entry {
        Entry::Show { host, .. } => host.is_dir(),
        Entry::Empty { .. } => true,
        Entry::Link { .. } => return Err(no(inside, "見せたフォルダの中に、リンクは作れない")),
    };
    if host.canonicalize().ok().as_deref() != Some(&host) || host.is_dir() != is_dir {
        let why = "重ねる場所が、見せたフォルダの中にない（か、リンクか、種類が違う）";
        return Err(no(inside, why));
    }
    Ok(())
}

/// PC の `host` を、箱の `inside` に見せてよいか。
fn shown(spec: &BoxSpec, inside: &Path, host: &Path, write: bool) -> Result<(), Refusal> {
    plain(host)?;
    // だれかのホームそのもの。
    let home = Path::new("/home");
    let is_home = host
        .parent()
        .is_some_and(|dir| dir == home || dir == real(home));
    let root = |path: &&str| covers(host, Path::new(path));
    let tree = |path: &&str| touches(host, Path::new(path));
    let hidden = spec.hidden.iter().any(|hidden| match hidden {
        Hidden::Root(path) => covers(host, path),
        Hidden::Tree(path) => touches(host, path),
    });
    if is_home || hidden || ROOTS.iter().any(root) || NEVER.iter().any(tree) {
        return Err(no(host, "見せてはいけない場所"));
    }
    // 同じものを、別の名前で書けるようにも見せていると、読むだけにならない。
    let writable_elsewhere = |(place, entry): &(PathBuf, Entry)| match entry {
        Entry::Show {
            host: top,
            write: true,
        } => host
            .strip_prefix(top)
            .is_ok_and(|rest| place.join(rest) != inside),
        _ => false,
    };
    if !write && spec.entries.iter().any(writable_elsewhere) {
        return Err(no(
            host,
            "読むだけの場所が、別の名前で書けるようになっている",
        ));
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

/// `host` が、`path` そのものか、それを含むフォルダか。`path` は、書いたままと、リンクをたどった先の
/// 両方で見る（`~/.ssh` やホームがリンクの PC がある）。
fn covers(host: &Path, path: &Path) -> bool {
    path.starts_with(host) || real(path).starts_with(host)
}

/// `host` が、`path` を含むか、`path` の中か。
fn touches(host: &Path, path: &Path) -> bool {
    covers(host, path) || host.starts_with(path) || host.starts_with(real(path))
}

/// リンクをたどった先。まだない場所は、今ある所までたどる。
fn real(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|top| {
            let rest = path.strip_prefix(top).ok()?;
            Some(top.canonicalize().ok()?.join(rest))
        })
        .unwrap_or_else(|| path.into())
}
