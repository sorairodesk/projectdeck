//! フォルダを、中身ごと消す。写しの中は Codex が自由に作れるので、どれだけ深い木でも、開いておく口の数と、
//! 呼び直しの深さが増えないようにする（標準の `remove_dir_all` は、段ごとに口を開いたまま自分を呼び直す）。

use std::ffi::CStr;
use std::io;
use std::path::Path;

use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, RawMode};
use rustix::fs::{openat, renameat, statat, unlinkat};
use rustix::io::Errno;
use rustix::path::Arg;

const FOLDER: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// `path` を中身ごと消す。リンクはたどらない。なければ何もしない。途中で失敗したら、もう一度呼べば続きから消す。
///
/// 直下のフォルダを1つずつ、その中のフォルダを `path` の直下へ移してから消す。1回りごとに1段浅くなる。
pub(super) fn remove_tree(path: &Path) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("消すフォルダの場所ではない"));
    };
    let parent = openat(CWD, parent, OFlags::RDONLY | FOLDER, Mode::empty())?;
    let top = match open_folder(&parent, name) {
        Err(Errno::NOENT) => return Ok(()),
        opened => opened?,
    };
    // 移した先の名前。
    let mut number = 0_u64;
    loop {
        let mut empty = true;
        for entry in Dir::read_from(&top)? {
            let entry = entry?;
            let name = entry.file_name();
            if is_dots(name) {
                continue;
            }
            empty = false;
            if !is_folder(&top, name, entry.file_type())? {
                unlinkat(&top, name, AtFlags::empty())?;
                continue;
            }
            let moved = lift(&open_folder(&top, name)?, &top, &mut number)?;
            match unlinkat(&top, name, AtFlags::REMOVEDIR) {
                // 消しながら読んだので、一覧に出なかったものがあるかもしれない。次の回りで見る。
                Err(Errno::NOTEMPTY | Errno::EXIST) if moved => {}
                removed => removed?,
            }
        }
        if empty {
            break;
        }
    }
    Ok(unlinkat(&parent, name, AtFlags::REMOVEDIR)?)
}

/// `folder` の中のファイルを消し、フォルダは `top` の直下へ移す。何かあったら真。
fn lift(folder: &OwnedFd, top: &OwnedFd, number: &mut u64) -> io::Result<bool> {
    let mut any = false;
    for entry in Dir::read_from(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_dots(name) {
            continue;
        }
        any = true;
        if !is_folder(folder, name, entry.file_type())? {
            unlinkat(folder, name, AtFlags::empty())?;
            continue;
        }
        // 書けないフォルダは、移すこともできない。
        unlock(folder, name)?;
        loop {
            *number += 1;
            match renameat(folder, name, top, format!("{number}")) {
                // その名前は、もうある。
                Err(Errno::NOTEMPTY | Errno::EXIST | Errno::NOTDIR) => {}
                renamed => break renamed?,
            }
        }
    }
    Ok(any)
}

fn is_dots(name: &CStr) -> bool {
    matches!(name.to_bytes(), b"." | b"..")
}

fn is_folder(dir: &OwnedFd, name: &CStr, listed: FileType) -> io::Result<bool> {
    let kind = match listed {
        FileType::Unknown => {
            FileType::from_raw_mode(statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode)
        }
        known => known,
    };
    Ok(kind == FileType::Directory)
}

/// `dir` の中のフォルダを、消せるようにしてから開く。
fn open_folder(dir: &OwnedFd, name: impl Arg + Copy) -> rustix::io::Result<OwnedFd> {
    unlock(dir, name)?;
    openat(dir, name, OFlags::RDONLY | FOLDER, Mode::empty())
}

/// 中で動いたものが、書けないフォルダを残すことがある（パッケージの控えなど）。自分のものだけを直す。
fn unlock(dir: &OwnedFd, name: impl Arg + Copy) -> rustix::io::Result<()> {
    let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let open = Mode::from_raw_mode(stat.st_mode as RawMode).contains(Mode::RWXU);
    let own = stat.st_uid == rustix::process::geteuid().as_raw();
    match FileType::from_raw_mode(stat.st_mode) == FileType::Directory && own && !open {
        true => allow(dir, name),
        false => Ok(()),
    }
}

/// Linux の `fchmodat` は、リンクをたどらない指定ができない。開いた口を通して直す。
#[cfg(target_os = "linux")]
fn allow(dir: &OwnedFd, name: impl Arg) -> rustix::io::Result<()> {
    use std::os::fd::AsRawFd;
    let folder = openat(dir, name, OFlags::PATH | FOLDER, Mode::empty())?;
    let place = format!("/proc/self/fd/{}", folder.as_raw_fd());
    rustix::fs::chmod(place, Mode::RWXU)
}

#[cfg(not(target_os = "linux"))]
fn allow(dir: &OwnedFd, name: impl Arg) -> rustix::io::Result<()> {
    rustix::fs::chmodat(dir, name, Mode::RWXU, AtFlags::SYMLINK_NOFOLLOW)
}
