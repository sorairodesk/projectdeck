//! フォルダの木を、`git` に頼らずにたどる。`git` の一覧は、中に `.git` を持つフォルダの中身を1行にまとめて隠す。

use std::collections::HashSet;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, Dir, FileType, readlinkat, statat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::IgnoreRules;
use crate::workspace::hooks::hex;
use crate::worktree_diff::{Opened, Root};

/// 道のりの長さの上限（バイト）。深く掘った木で、覚える量が膨らまないように。
pub(super) const MAX_PATH_BYTES: usize = 4096;

/// たどる量の上限。
#[derive(Debug, Clone)]
pub struct Limits {
    /// ファイルとフォルダの数。無視されるものは、フォルダごと1つと数える。
    pub entries: usize,
    /// 読むファイルの大きさの合計。
    pub bytes: u64,
    /// 覚える道のりと、リンクの指す先の、長さの合計（バイト）。
    pub names: usize,
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 100_000,
            bytes: 4 * 1024 * 1024 * 1024,
            names: 32 * 1024 * 1024,
            time: Duration::from_secs(60),
        }
    }
}

/// 全部は見られなかったわけ。途中までの結果は返さない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotSeen {
    TooMany,
    /// 名前（かリンクの指す先）の長さの合計が、上限を超えた。
    NamesTooLong,
    TooBig,
    TooSlow,
    TooDeep,
    Failed(String),
}

impl fmt::Display for NotSeen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooMany => "ファイルが多すぎて、全部を見られなかった",
            Self::NamesTooLong => "ファイルの名前が長すぎて、全部を見られなかった",
            Self::TooBig => "ファイルが大きすぎて、全部を見られなかった",
            Self::TooSlow => "時間内に、全部を見られなかった",
            Self::TooDeep => "フォルダが深すぎて、全部を見られなかった",
            Self::Failed(why) => return write!(f, "フォルダを見られなかった: {why}"),
        })
    }
}

/// 見つけたもの1つ。フォルダは、[`Kind::Ignored`] などで中を見なかったものだけが入る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// 一番上からの道のり。[`Kind::BadName`] だけは、読める形に置き換えたもの。
    pub path: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    File {
        /// 持ち主が実行できるか。
        exec: bool,
        bytes: u64,
        sha256: String,
    },
    Link {
        /// 指す先（UTF-8 でない所は置き換えた、見せるためのもの）。
        target: String,
        /// 指す先そのもののハッシュ。比べるのはこちら。
        sha256: String,
    },
    Socket,
    Fifo,
    Device,
    /// 一番上のもののほかの `.git`（大文字小文字は問わない）。中は見ない。
    Git,
    /// UTF-8 でない名前。フォルダなら、中は見ない。
    BadName,
    /// 開けないか、見ている間に替わった。フォルダなら、中は見ていない。
    Unreadable,
    /// 控えの時の `.gitignore` で無視されるもの。フォルダなら、中は見ない。
    Ignored {
        folder: bool,
    },
}

/// 読んだ中身を、少しずつ受け取る（道のり、中身）。
pub type Tee<'a> = &'a mut dyn FnMut(&str, &[u8]) -> io::Result<()>;

/// `top` の中を、リンクをたどらずに全部見て、道のりの順に返す。一番上の `.git` フォルダだけは飛ばす。`ignores` を
/// 渡すと、無視されるものは中を読まず、名前だけを返す。ハッシュを取ったのと同じ中身を `tee` にも渡すので、写し取る
/// ために読み直さなくてよい。
pub fn walk(
    top: &Path,
    limits: &Limits,
    ignores: Option<&IgnoreRules>,
    tee: Tee<'_>,
) -> Result<Vec<Found>, NotSeen> {
    let root = Root::at(top).map_err(|error| NotSeen::Failed(error.to_string()))?;
    let mut reader = Reader::new(root, limits);
    let mut found = Vec::new();
    // 無視されるかを `git` にまとめて聞けるように、浅い方から1段ずつ見る。
    let mut level = vec![String::new()];
    while !level.is_empty() {
        let mut listed = Vec::new();
        for folder in std::mem::take(&mut level) {
            if let Err(error) = reader.list(&folder, &mut listed, &mut found)? {
                if folder.is_empty() {
                    return Err(NotSeen::Failed(error.to_string()));
                }
                found.push(Found {
                    path: folder,
                    kind: Kind::Unreadable,
                });
            }
        }
        let ignored = match ignores {
            Some(rules) => rules.ignored(&listed, reader.until)?,
            None => HashSet::new(),
        };
        for Listed { path, folder } in listed {
            let kind = if ignored.contains(&path) {
                Kind::Ignored { folder }
            } else if folder {
                level.push(path);
                continue;
            } else {
                // 見ている間にフォルダへ替わった。
                reader.at(&path, tee)?.unwrap_or(Kind::Unreadable)
            };
            found.push(Found { path, kind });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// [`ignored_in`] の結果。
pub(super) struct IgnoredIn {
    /// 道のりと、フォルダか。
    pub found: Vec<(String, bool)>,
    /// 途中で当たった上限。
    pub stopped: Option<NotSeen>,
}

/// `top` の中の無視されるものを返す。ファイルの中身は読まないので、大きさの上限はない。
/// 残りの上限に当たったら、そこまでに見つけたものと、当たったわけを返す。
pub(super) fn ignored_in(
    top: &Path,
    limits: &Limits,
    rules: &IgnoreRules,
) -> Result<IgnoredIn, NotSeen> {
    let root = Root::at(top).map_err(|error| NotSeen::Failed(error.to_string()))?;
    let mut reader = Reader::new(root, limits);
    let mut found = Vec::new();
    let mut level = vec![String::new()];
    let mut stopped = None;
    while stopped.is_none() && !level.is_empty() {
        let mut listed = Vec::new();
        for folder in std::mem::take(&mut level) {
            match reader.list(&folder, &mut listed, &mut Vec::new()) {
                Ok(Ok(())) => {}
                Ok(Err(error)) if folder.is_empty() => {
                    return Err(NotSeen::Failed(error.to_string()));
                }
                // 開けないフォルダの中は、消さない。
                Ok(Err(_)) => {}
                Err(why) => {
                    stopped = Some(why);
                    break;
                }
            }
        }
        // 途中で止まった段も、名前ごとに決まるので、挙げた分は聞ける。
        let ignored = match rules.ignored(&listed, reader.until) {
            Ok(ignored) => ignored,
            Err(NotSeen::TooSlow) => {
                stopped = Some(NotSeen::TooSlow);
                break;
            }
            Err(error) => return Err(error),
        };
        for Listed { path, folder } in listed {
            if ignored.contains(&path) {
                found.push((path, folder));
            } else if folder {
                level.push(path);
            }
        }
    }
    Ok(IgnoredIn { found, stopped })
}

/// 一覧にあった名前1つ。まだ中は見ていない。
pub(super) struct Listed {
    pub path: String,
    pub folder: bool,
}

fn is_dir(dir: &OwnedFd, name: &str) -> bool {
    statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory)
}

/// 上限を数えながら読む。
pub(crate) struct Reader {
    root: Root,
    limits: Limits,
    until: Instant,
    entries: usize,
    bytes: u64,
    names: usize,
}

impl Reader {
    pub(crate) fn new(root: Root, limits: &Limits) -> Self {
        Self {
            root,
            limits: limits.clone(),
            until: Instant::now() + limits.time,
            entries: 0,
            bytes: 0,
            names: 0,
        }
    }

    /// `folder` の直下の名前を `listed` に足す。名前だけで種類が決まるものは `found` に足す。内側の `Err` は、
    /// このフォルダを開けないか、途中で読めなくなったもの。
    fn list(
        &mut self,
        folder: &str,
        listed: &mut Vec<Listed>,
        found: &mut Vec<Found>,
    ) -> Result<io::Result<()>, NotSeen> {
        self.in_time()?;
        let parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
        let opened = self.root.folder(&parts);
        let (entries, dir) = match opened.and_then(|dir| Ok((Dir::read_from(&dir)?, dir))) {
            Ok(opened) => opened,
            Err(error) => return Ok(Err(error)),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return Ok(Err(error.into())),
            };
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            self.count()?;
            let join = |name: &str| match folder.is_empty() {
                true => name.to_string(),
                false => format!("{folder}/{name}"),
            };
            let Ok(name) = std::str::from_utf8(name) else {
                let path = join(&String::from_utf8_lossy(name));
                self.hold(path.len())?;
                found.push(Found {
                    path,
                    kind: Kind::BadName,
                });
                continue;
            };
            let path = join(name);
            self.hold(path.len())?;
            if path.len() > MAX_PATH_BYTES {
                return Err(NotSeen::TooDeep);
            }
            let is_folder = is_dir(&dir, name);
            if !name.eq_ignore_ascii_case(".git") {
                listed.push(Listed {
                    path,
                    folder: is_folder,
                });
            } else if path != ".git" || !is_folder {
                // 無視の決まりに当たっても出す。
                found.push(Found {
                    path,
                    kind: Kind::Git,
                });
            }
        }
        Ok(Ok(()))
    }

    /// 一番上からの道のり1つを見る。フォルダなら `None`。
    pub(crate) fn at(&mut self, path: &str, tee: Tee<'_>) -> Result<Option<Kind>, NotSeen> {
        self.in_time()?;
        let mut folders: Vec<&str> = path.split('/').collect();
        let name = folders.pop().unwrap_or_default();
        match self.root.folder(&folders) {
            Ok(dir) => self.look(&dir, name, path, tee),
            Err(_) => Ok(Some(Kind::Unreadable)),
        }
    }

    /// [`Reader::at`] と同じ。なければ `None`、フォルダなら [`Kind::Unreadable`]。
    pub(crate) fn present(&mut self, path: &str) -> Result<Option<Kind>, NotSeen> {
        let mut folders: Vec<&str> = path.split('/').collect();
        let name = folders.pop().unwrap_or_default();
        let missing = match self.root.folder(&folders) {
            Ok(dir) => matches!(
                statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW),
                Err(Errno::NOENT)
            ),
            // 途中がリンクかファイルなら、ここには入らない。
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
        if missing {
            return Ok(None);
        }
        Ok(Some(
            self.at(path, &mut |_, _| Ok(()))?
                .unwrap_or(Kind::Unreadable),
        ))
    }

    fn count(&mut self) -> Result<(), NotSeen> {
        self.entries += 1;
        if self.entries > self.limits.entries {
            return Err(NotSeen::TooMany);
        }
        self.in_time()
    }

    /// 覚える長さを数える。
    fn hold(&mut self, bytes: usize) -> Result<(), NotSeen> {
        self.names += bytes;
        match self.names > self.limits.names {
            true => Err(NotSeen::NamesTooLong),
            false => Ok(()),
        }
    }

    fn in_time(&self) -> Result<(), NotSeen> {
        match Instant::now() < self.until {
            true => Ok(()),
            false => Err(NotSeen::TooSlow),
        }
    }

    /// `dir` の中の `name`（一番上からは `path`）を見る。開くと動くもの（デバイスなど）は、種類だけを見る。
    fn look(
        &mut self,
        dir: &OwnedFd,
        name: &str,
        path: &str,
        tee: Tee<'_>,
    ) -> Result<Option<Kind>, NotSeen> {
        let Ok(stat) = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
            return Ok(Some(Kind::Unreadable));
        };
        Ok(Some(match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => return Ok(None),
            FileType::RegularFile => self.read(path, tee)?,
            FileType::Symlink => match readlinkat(dir.as_fd(), name, Vec::new()) {
                Ok(target) => {
                    self.hold(target.as_bytes().len())?;
                    Kind::Link {
                        target: target.to_string_lossy().into(),
                        sha256: hex(&Sha256::digest(target.as_bytes())),
                    }
                }
                Err(_) => Kind::Unreadable,
            },
            FileType::Socket => Kind::Socket,
            FileType::Fifo => Kind::Fifo,
            FileType::CharacterDevice | FileType::BlockDevice => Kind::Device,
            _ => Kind::Unreadable,
        }))
    }

    fn read(&mut self, path: &str, tee: Tee<'_>) -> Result<Kind, NotSeen> {
        let Opened::File(mut file, len) = self.root.look(path) else {
            return Ok(Kind::Unreadable);
        };
        let left = self.limits.bytes.saturating_sub(self.bytes);
        // 中身のない大きなファイルを、上限まで読んでから断らないように、先に大きさで見る。
        if len > left {
            return Err(NotSeen::TooBig);
        }
        let Ok(meta) = file.metadata() else {
            return Ok(Kind::Unreadable);
        };
        let mut hasher = Sha256::new();
        let mut chunk = vec![0; 64 * 1024];
        let mut bytes = 0;
        loop {
            self.in_time()?;
            let read = match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Ok(Kind::Unreadable),
            };
            bytes += read as u64;
            if bytes > left {
                return Err(NotSeen::TooBig);
            }
            hasher.update(&chunk[..read]);
            tee(path, &chunk[..read]).map_err(|error| NotSeen::Failed(error.to_string()))?;
        }
        self.bytes += bytes;
        Ok(Kind::File {
            exec: meta.mode() & 0o100 != 0,
            bytes,
            sha256: hex(&hasher.finalize()),
        })
    }
}
