//! 書類の置き場所（`<data_dir>/docs`）のファイルを、symlink をたどらずにハンドルで開いて読み書きする。
//! Vault（`vault.rs`）とクラウドの MCP（`cloud.rs`）が使う。
//!
//! パスの決まり（外へ出ない、隠しファイルを通らない など）は呼ぶ側が先に確かめる。ここでは置き場所から
//! 要素ごとに `openat` と `O_NOFOLLOW` で開いていき、開いたフォルダのハンドルの上で、今の中身の読み出し、
//! 一時ファイルの作成（`O_CREAT | O_EXCL | O_NOFOLLOW`）、`linkat`、`renameat` をする。確かめたあとに SMB
//! などで途中を symlink へ差し替えられても、置き場所の外を読み書きしない。
//!
//! 一時ファイルの名前は書き込みごとに変える（[`DocDir::write_tmp`]）。Deck の中の書き込み（Vault の保存と
//! クラウドの書き込み）は Vault のロックで1つずつにするが、SMB の他の端末の書き込みとは調停できないので、
//! 同時に書いても互いの一時ファイルを消したり上書きしたりしない。
//!
//! 最後のファイルは待たずに開き、普通のファイルと確かめてから読むので、FIFO やソケットを置かれても止まらない。

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
/// たどらずに開く。同じ名前（同じ秒の同じ中身）の普通のファイルが同じ大きさでもうあれば、残してあるもの
/// とする。同じ名前でも symlink やフォルダ、大きさの違うファイルなら断る。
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
    let kept = format!("{name}@{secs}-{version}");
    match dir.create_file(&kept, bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            match dir.regular_len(&kept).map_err(internal)? {
                Some(len) if len == bytes.len() as u64 => Ok(()),
                _ => Err(internal(format!(
                    "{path} の前の中身を残す場所 {kept} に、別のものがある"
                ))),
            }
        }
        Err(error) => Err(internal(error)),
    }
}

/// 一時ファイルの名前を作り直す回数（同じ名前のものがすでにあったとき）。
const TMP_ATTEMPTS: usize = 8;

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

    /// フォルダの中の `name` の今の中身。なければ `None`。`limit` バイトより大きければ断る（書き込みの
    /// ロックを持って読むので、大きなファイルを置かれても長く止めない）。
    pub(crate) fn read(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>, ApiError> {
        let (file, meta) = match self.open_file(name) {
            Ok(opened) => opened,
            Err(error) if error.kind == ApiErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let too_large = || invalid(format!("{} は {limit} バイトより大きい", self.shown));
        if meta.len() > limit {
            return Err(too_large());
        }
        // 開いたあとに伸びても、上限の次の1バイトまでしか読まない。
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(internal)?;
        if bytes.len() as u64 > limit {
            return Err(too_large());
        }
        Ok(Some(bytes))
    }

    /// 書き込む前の一時のファイルを `name` と同じフォルダに作って `bytes` を書き、その名前を返す。
    ///
    /// 名前は `.` で始め（一覧と SMB に出さない）、プロセスの番号・プロセスの中の通し番号・時刻を入れて
    /// 書き込みごとに変える。前に残ったものを消さずに `O_EXCL` で新しく作るので、同時に書く他の書き込みの
    /// 一時ファイルを消したり上書きしたりしない。同じ名前のもの（フォルダや symlink を置かれても）があれば、
    /// 別の名前で作り直す。作ったあとに書けなければ、作ったファイルを消す。
    pub(crate) fn write_tmp(&self, name: &str, bytes: &[u8]) -> Result<String, ApiError> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let mut taken = None;
        for _ in 0..TMP_ATTEMPTS {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let tmp = format!(".{name}.{}-{sequence}-{nanos}.tmp", std::process::id());
            match self.create_file(&tmp, bytes) {
                Ok(()) => return Ok(tmp),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = Some(error),
                Err(error) => return Err(internal(error)),
            }
        }
        Err(internal(taken.unwrap_or_else(|| {
            io::Error::from(io::ErrorKind::AlreadyExists)
        })))
    }

    /// 新しいファイル `name` を作って `bytes` を書く。すでにあれば（symlink でも）`AlreadyExists`。書く途中で
    /// 失敗したら、作ったファイルを消す（書きかけを残さない）。
    #[cfg(unix)]
    fn create_file(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        if let Err(error) = self.create(name, false)?.write_all(bytes) {
            let _ = self.remove(name);
            return Err(error);
        }
        Ok(())
    }

    /// 新しいファイル `name` を作り、`from` の中身を同期まで済ませて書く。`exec` なら実行の印を付ける。すでにあれば
    /// （symlink でも）`AlreadyExists`。書く途中で失敗したら、作ったファイルを消す。
    #[cfg(unix)]
    pub(crate) fn create_from(
        &self,
        name: &str,
        from: &mut dyn Read,
        exec: bool,
    ) -> io::Result<()> {
        let mut file = self.create(name, exec)?;
        let written = io::copy(from, &mut file).and_then(|_| file.sync_all());
        if written.is_err() {
            let _ = self.remove(name);
        }
        written
    }

    #[cfg(unix)]
    fn create(&self, name: &str, exec: bool) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};

        let flags = OFlags::WRONLY
            | OFlags::CREATE
            | OFlags::EXCL
            | OFlags::NOFOLLOW
            | OFlags::NOCTTY
            | OFlags::CLOEXEC;
        let mut mode = Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH;
        if exec {
            mode |= Mode::XUSR | Mode::XGRP | Mode::XOTH;
        }
        Ok(File::from(openat(&self.fd, name, flags, mode)?))
    }

    /// 中の名前の付け替えと消したことを、ディスクまで書く。
    #[cfg(unix)]
    pub(crate) fn sync(&self) -> io::Result<()> {
        rustix::fs::fsync(&self.fd).map_err(io::Error::from)
    }

    /// 空のフォルダ `name` を消す。
    #[cfg(unix)]
    pub(crate) fn remove_folder(&self, name: &str) -> io::Result<()> {
        rustix::fs::unlinkat(&self.fd, name, rustix::fs::AtFlags::REMOVEDIR)
            .map_err(io::Error::from)
    }

    #[cfg(not(unix))]
    fn create_file(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))?;
        if let Err(error) = file.write_all(bytes) {
            drop(file);
            let _ = self.remove(name);
            return Err(error);
        }
        Ok(())
    }

    /// `name` があるか（symlink はたどらず、それ自体があればある）。
    #[cfg(unix)]
    pub(crate) fn exists(&self, name: &str) -> io::Result<bool> {
        use rustix::fs::{AtFlags, statat};
        use rustix::io::Errno;

        match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(io::Error::from(error)),
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn exists(&self, name: &str) -> io::Result<bool> {
        match fs::symlink_metadata(self.path.join(name)) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// `name` が普通のファイルなら、その大きさ。symlink はたどらず、普通のファイルでなければ `None`。
    #[cfg(unix)]
    fn regular_len(&self, name: &str) -> io::Result<Option<u64>> {
        use rustix::fs::{AtFlags, FileType, statat};

        let stat = statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let regular = FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile;
        Ok(regular.then_some(stat.st_size as u64))
    }

    #[cfg(not(unix))]
    fn regular_len(&self, name: &str) -> io::Result<Option<u64>> {
        let meta = fs::symlink_metadata(self.path.join(name))?;
        Ok(meta.is_file().then(|| meta.len()))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn temp_files_get_a_new_name_for_each_write() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        let opened = open_dir_beneath(&docs, &["p"], "a.md", true).unwrap();
        // 前の決まった名前にフォルダを置かれても、書ける。
        fs::create_dir_all(docs.join("p/.a.md.vault-tmp")).unwrap();
        let mut names: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|n| {
                    let opened = &opened;
                    scope.spawn(move || opened.write_tmp("a.md", format!("{n}").as_bytes()))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap().unwrap())
                .collect()
        });
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 16, "同時に書いても名前が重ならない");
        assert!(names.iter().all(|name| name.starts_with(".a.md.")));
        for name in &names {
            opened.remove(name).unwrap();
        }
        assert_eq!(names_in(&docs.join("p")), [".a.md.vault-tmp"]);
    }

    #[test]
    fn reads_stop_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        let opened = open_dir_beneath(&docs, &["p"], "a.md", true).unwrap();
        fs::write(docs.join("p/a.md"), "12345").unwrap();
        assert_eq!(opened.read("a.md", 5).unwrap(), Some(b"12345".to_vec()));
        assert_eq!(
            opened.read("a.md", 4).unwrap_err().kind,
            ApiErrorKind::Invalid
        );
        assert_eq!(opened.read("none.md", 4).unwrap(), None);
    }

    #[test]
    fn history_with_the_same_name_must_be_the_same_size_file() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        keep_history(&docs, "p", "n/a.md", b"old", "v1", 7).unwrap();
        // 同じ秒の同じ中身の再送は、残してあるものとする。
        keep_history(&docs, "p", "n/a.md", b"old", "v1", 7).unwrap();
        let kept = docs.join(".history/p/n");
        assert_eq!(fs::read(kept.join("a.md@7-v1")).unwrap(), b"old");
        // 同じ名前でも大きさが違うファイルや、フォルダなら断る。
        fs::write(kept.join("a.md@8-v1"), "x").unwrap();
        assert!(keep_history(&docs, "p", "n/a.md", b"old", "v1", 8).is_err());
        fs::create_dir_all(kept.join("a.md@9-v1")).unwrap();
        assert!(keep_history(&docs, "p", "n/a.md", b"old", "v1", 9).is_err());
        #[cfg(unix)]
        {
            fs::write(dir.path().join("outside"), "old").unwrap();
            std::os::unix::fs::symlink(dir.path().join("outside"), kept.join("a.md@10-v1"))
                .unwrap();
            assert!(keep_history(&docs, "p", "n/a.md", b"old", "v1", 10).is_err());
        }
    }
}
