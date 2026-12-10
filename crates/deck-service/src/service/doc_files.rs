//! 書類の置き場所（`<data_dir>/docs`）のファイルを、symlink をたどらずにハンドルで開いて読み書きする。
//! Vault（`vault.rs`）とクラウドの MCP（`cloud.rs`）が使う。
//!
//! パスの決まり（外へ出ない、隠しファイルを通らない など）は呼ぶ側が先に確かめる。ここでは置き場所から
//! 要素ごとに `openat` と `O_NOFOLLOW` で開いていき、開いたフォルダのハンドルの上で、今の中身の読み出し、
//! 一時ファイルの作成（`O_CREAT | O_EXCL | O_NOFOLLOW`）、`linkat`、`renameat` をする。確かめたあとに SMB
//! などで途中を symlink へ差し替えられても、置き場所の外を読み書きしない。
//!
//! 最後のファイルは待たずに開き、普通のファイルと確かめてから読むので、FIFO やソケットを置かれても止まらない。

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use deck_api::{ApiError, ApiErrorKind};

use super::{api_error, internal, invalid, not_found};

#[cfg_attr(not(unix), allow(dead_code))]
fn forbidden(message: impl Into<String>) -> ApiError {
    api_error(ApiErrorKind::Forbidden, message)
}

/// `/` 区切りのパスを、途中のフォルダと最後の名前に分ける。
pub(crate) fn split_path(relative: &str) -> (Vec<&str>, &str) {
    let mut folders: Vec<&str> = relative.split('/').collect();
    let name = folders.pop().unwrap_or_default();
    (folders, name)
}

/// `base` の下の `relative`（`/` 区切りで、確かめ済みのパス）を読むために開く。途中のフォルダも最後の
/// ファイルも symlink なら断り、普通のファイルでなければ断る。`shown` は断るときに見せるパス。
pub(crate) fn open_beneath(
    base: &Path,
    relative: &str,
    shown: &str,
) -> Result<(File, fs::Metadata), ApiError> {
    let (folders, name) = split_path(relative);
    open_dir_beneath(base, &folders, shown, false)?.open_file(name)
}

/// 上書きする前の中身を `<root>/.history/<企画>/<パス>@<秒>-<版>` に残す。`.history` の中も symlink を
/// たどらずに開く。同じ名前（同じ秒の同じ中身）がもうあれば、残してあるものとする。
pub(crate) fn keep_history(
    root: &Path,
    project: &str,
    path: &str,
    bytes: &[u8],
    version: &str,
    secs: i64,
) -> Result<(), ApiError> {
    let (folders, name) = split_path(path);
    let mut parts = vec![".history", project];
    parts.extend(folders);
    let dir = open_dir_beneath(root, &parts, path, true)?;
    match dir.create_file(&format!("{name}@{secs}-{version}"), bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(internal(error)),
    }
}

/// 開いた書類のフォルダ。読み書きはこのハンドルからの相対で行う。
pub(crate) struct DocDir {
    #[cfg(unix)]
    fd: rustix::fd::OwnedFd,
    #[cfg(not(unix))]
    path: std::path::PathBuf,
    /// 断るときに見せるパス。
    shown: String,
}

impl DocDir {
    /// フォルダの中の `name` を、今の中身を読むために開く。なければ `not_found`。
    #[cfg(unix)]
    pub(crate) fn open_file(&self, name: &str) -> Result<(File, fs::Metadata), ApiError> {
        use rustix::fs::{Mode, OFlags, fcntl_setfl, openat};
        use rustix::io::Errno;

        // FIFO などを開いて止まらないように待たずに開き、普通のファイルと確かめてから戻す。端末を開いても
        // 制御端末にしない。
        let flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        let shown = &self.shown;
        let fd = openat(&self.fd, name, flags, Mode::empty()).map_err(|error| match error {
            // ソケットは開けず ENXIO になる。普通のファイルでないものと同じに断る。
            Errno::NXIO => invalid(format!("{shown} はファイルではない")),
            error => refused(&self.fd, name, true, error, shown),
        })?;
        let file = File::from(fd);
        let meta = checked_meta(&file, shown)?;
        fcntl_setfl(&file, OFlags::empty()).map_err(|error| internal(io::Error::from(error)))?;
        Ok((file, meta))
    }

    #[cfg(not(unix))]
    pub(crate) fn open_file(&self, name: &str) -> Result<(File, fs::Metadata), ApiError> {
        let file = match File::open(self.path.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(not_found(format!("書類 {}", self.shown)));
            }
            Err(error) => return Err(internal(error)),
        };
        let meta = checked_meta(&file, &self.shown)?;
        Ok((file, meta))
    }

    /// フォルダの中の `name` の今の中身。なければ `None`。
    pub(crate) fn read(&self, name: &str) -> Result<Option<Vec<u8>>, ApiError> {
        let mut file = match self.open_file(name) {
            Ok((file, _)) => file,
            Err(error) if error.kind == ApiErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(internal)?;
        Ok(Some(bytes))
    }

    /// 書き込む前の一時のファイル `name` を作って `bytes` を書く。前に残った一時のファイルは消してから、
    /// 新しく作る（すでにあるものや symlink の先には書かない）。
    pub(crate) fn write_tmp(&self, name: &str, bytes: &[u8]) -> Result<(), ApiError> {
        let _ = self.remove(name);
        if let Err(error) = self.create_file(name, bytes) {
            let _ = self.remove(name);
            return Err(internal(error));
        }
        Ok(())
    }

    /// 新しいファイル `name` を作って `bytes` を書く。すでにあれば（symlink でも）`AlreadyExists`。
    #[cfg(unix)]
    fn create_file(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        use rustix::fs::{Mode, OFlags, openat};

        let flags = OFlags::WRONLY
            | OFlags::CREATE
            | OFlags::EXCL
            | OFlags::NOFOLLOW
            | OFlags::NOCTTY
            | OFlags::CLOEXEC;
        let mode = Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH;
        let fd = openat(&self.fd, name, flags, mode)?;
        File::from(fd).write_all(bytes)
    }

    #[cfg(not(unix))]
    fn create_file(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))?
            .write_all(bytes)
    }

    /// `from` を `to` へハードリンクする。`to` があれば失敗するので（`AlreadyExists`）、他で同時に作られた
    /// ファイルを上書きしない。
    #[cfg(unix)]
    pub(crate) fn link_new(&self, from: &str, to: &str) -> io::Result<()> {
        rustix::fs::linkat(&self.fd, from, &self.fd, to, rustix::fs::AtFlags::empty())
            .map_err(io::Error::from)
    }

    #[cfg(not(unix))]
    pub(crate) fn link_new(&self, from: &str, to: &str) -> io::Result<()> {
        fs::hard_link(self.path.join(from), self.path.join(to))
    }

    /// `from` を `to` へ置き換える（一度に入れ替わる）。
    #[cfg(unix)]
    pub(crate) fn replace(&self, from: &str, to: &str) -> io::Result<()> {
        rustix::fs::renameat(&self.fd, from, &self.fd, to).map_err(io::Error::from)
    }

    #[cfg(not(unix))]
    pub(crate) fn replace(&self, from: &str, to: &str) -> io::Result<()> {
        fs::rename(self.path.join(from), self.path.join(to))
    }

    /// `name` を消す（symlink なら、たどらずにそれ自体を消す）。
    #[cfg(unix)]
    pub(crate) fn remove(&self, name: &str) -> io::Result<()> {
        rustix::fs::unlinkat(&self.fd, name, rustix::fs::AtFlags::empty()).map_err(io::Error::from)
    }

    #[cfg(not(unix))]
    pub(crate) fn remove(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }
}

/// 開いたものがフォルダや普通のファイルでないものなら断る。
fn checked_meta(file: &File, shown: &str) -> Result<fs::Metadata, ApiError> {
    let meta = file.metadata().map_err(internal)?;
    if meta.is_dir() {
        return Err(invalid(format!("{shown} はフォルダ")));
    }
    if !meta.is_file() {
        return Err(invalid(format!("{shown} はファイルではない")));
    }
    Ok(meta)
}

/// `base` の下の `folders` を、`base` から要素ごとに `O_NOFOLLOW` で開く。開いたハンドルの上で次を開くので、
/// 確かめたあとに途中を差し替えられても、たどる先は変わらない。`base` も途中も symlink なら断る。`create`
/// なら、ないフォルダを作る（`base` も）。なければ `not_found`。
#[cfg(unix)]
pub(crate) fn open_dir_beneath(
    base: &Path,
    folders: &[&str],
    shown: &str,
    create: bool,
) -> Result<DocDir, ApiError> {
    use rustix::fs::{CWD, Mode, mkdirat, openat};
    use rustix::io::Errno;

    if create {
        fs::create_dir_all(base).map_err(internal)?;
    }
    let mut fd = match openat(CWD, base, DIR_FLAGS, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Err(not_found(format!("書類 {shown}"))),
        Err(Errno::LOOP | Errno::NOTDIR) => {
            return Err(forbidden(format!(
                "書類の置き場所 {} が symlink なので使えない",
                base.display()
            )));
        }
        Err(error) => return Err(internal(io::Error::from(error))),
    };
    for part in folders {
        let opened = match openat(&fd, *part, DIR_FLAGS, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                match mkdirat(&fd, *part, Mode::RWXU | Mode::RWXG | Mode::RWXO) {
                    // 同時に作られていても、作ったものとして開き直す（symlink なら開くときに断る）。
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(internal(io::Error::from(error))),
                }
                openat(&fd, *part, DIR_FLAGS, Mode::empty())
            }
            opened => opened,
        };
        fd = opened.map_err(|error| refused(&fd, part, false, error, shown))?;
    }
    Ok(DocDir {
        fd,
        shown: shown.to_string(),
    })
}

/// Unix のほかでは symlink を作る人を考えないので、確かめた場所をそのまま使う。
#[cfg(not(unix))]
pub(crate) fn open_dir_beneath(
    base: &Path,
    folders: &[&str],
    shown: &str,
    create: bool,
) -> Result<DocDir, ApiError> {
    let mut path = base.to_path_buf();
    path.extend(folders);
    if create {
        fs::create_dir_all(&path).map_err(internal)?;
    } else if !path.is_dir() {
        return Err(not_found(format!("書類 {shown}")));
    }
    Ok(DocDir {
        path,
        shown: shown.to_string(),
    })
}

#[cfg(unix)]
const DIR_FLAGS: rustix::fs::OFlags = rustix::fs::OFlags::RDONLY
    .union(rustix::fs::OFlags::DIRECTORY)
    .union(rustix::fs::OFlags::NOFOLLOW)
    .union(rustix::fs::OFlags::CLOEXEC);

/// 開けなかった理由を、symlink・フォルダでない途中・ないものに分ける。
#[cfg(unix)]
fn refused(
    parent: &rustix::fd::OwnedFd,
    name: &str,
    last: bool,
    error: rustix::io::Errno,
    shown: &str,
) -> ApiError {
    use rustix::fs::{AtFlags, FileType, statat};
    use rustix::io::Errno;

    if error == Errno::NOENT {
        return not_found(format!("書類 {shown}"));
    }
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
            forbidden(format!("{shown} は symlink を通るので使えない"))
        }
        Ok(_) if !last && error == Errno::NOTDIR => {
            invalid(format!("{shown} の途中がフォルダではない"))
        }
        _ => internal(io::Error::from(error)),
    }
}
