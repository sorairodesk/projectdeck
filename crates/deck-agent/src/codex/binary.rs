//! Codex の実行ファイルの検査（#90 設計 v2.9l 10.1）。
//!
//! Codex は Deck と同じ利用者で動く。その利用者が書ける場所に実行ファイルがあると、Codex が次の起動の自分を
//! 差し替えられるので、道のりのどこか1つでも書けるなら断る。管理者による差し替えは防がない。

#![cfg(unix)]

use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{Access, AtFlags, OFlags};
use sha2::{Digest, Sha256};

use super::launch_inputs::KnownVersion;

/// たどるリンクの数の上限（Linux の道のりの解決と同じ）。
const MAX_LINKS: usize = 40;

/// 検査を通った実行ファイル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBinary {
    pub path: PathBuf,
    /// 中身のハッシュで決めた版。`--version` は動かさない。
    pub version: &'static str,
    pub sha256: String,
    pub identity: BinaryIdentity,
}

/// 中身を読み直さずに、同じファイルかを見るための値。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinaryIdentity {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    /// 秒とナノ秒。
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

impl From<&Metadata> for BinaryIdentity {
    fn from(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

impl VerifiedBinary {
    /// 起こす直前に、調べたときのファイルのままかを見る。読めないときも「違う」。
    pub fn is_unchanged(&self) -> bool {
        fs::metadata(&self.path).is_ok_and(|meta| BinaryIdentity::from(&meta) == self.identity)
    }
}

/// 実行ファイルを断る理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryRefusal {
    NotAbsolute,
    /// この道のり（実行ファイル、上のフォルダ、途中のリンク）を、自分が書けるか、書けるようにできる。
    Writable(PathBuf),
    /// ない場合と、調べられない場合。
    Unreadable(PathBuf),
    TooManyLinks,
    /// 通常のファイルでない。
    NotRegular,
    /// スクリプトなど、本体の実行ファイルでないもの。
    NotNative,
    /// 読んでいる間に変わった。
    Changed,
    /// 中身のハッシュが、版の表にない。
    UnknownVersion,
}

/// 実行ファイルを調べ、中身のハッシュから版を決める。全部を読むので、ロックの中では呼ばない。
pub fn inspect_binary(
    path: &Path,
    known: &[KnownVersion],
) -> Result<VerifiedBinary, BinaryRefusal> {
    inspect_with(path, known, &writable_by_me)
}

type Writable<'a> = &'a dyn Fn(&Path, &Metadata) -> io::Result<bool>;

fn inspect_with(
    path: &Path,
    known: &[KnownVersion],
    writable: Writable<'_>,
) -> Result<VerifiedBinary, BinaryRefusal> {
    use BinaryRefusal as R;
    let real = walk(path, writable)?;
    let unreadable = |_| R::Unreadable(real.clone());
    let (mut file, before) = open_regular(&real)
        .map_err(unreadable)?
        .ok_or(R::NotRegular)?;
    // `#!` のない文も `execvp` はシェルに渡すので、スクリプトを除くのでなく、ELF だけを通す。
    let mut magic = [0; 4];
    match file.read_exact(&mut magic) {
        Ok(()) if magic == *b"\x7fELF" => {}
        Err(error) if error.kind() != ErrorKind::UnexpectedEof => return Err(unreadable(error)),
        _ => return Err(R::NotNative),
    }
    file.rewind().map_err(unreadable)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(unreadable)?;
    let sha256 = hex(&hasher.finalize());
    let after = file.metadata().map_err(unreadable)?;
    let identity = BinaryIdentity::from(&before);
    if BinaryIdentity::from(&after) != identity {
        return Err(R::Changed);
    }
    let version = known
        .iter()
        .find(|row| row.sha256 == sha256)
        .ok_or(R::UnknownVersion)?
        .version;
    Ok(VerifiedBinary {
        path: path.to_path_buf(),
        version,
        sha256,
        identity,
    })
}

/// 道のりを1段ずつたどり、通った全部のフォルダ・リンクと最後のファイルを調べて、リンクを解いた道のりを返す。
fn walk(path: &Path, writable: Writable<'_>) -> Result<PathBuf, BinaryRefusal> {
    use BinaryRefusal as R;
    if !path.is_absolute() {
        return Err(R::NotAbsolute);
    }
    let check = |at: &Path| {
        let meta = fs::symlink_metadata(at).map_err(|_| R::Unreadable(at.to_path_buf()))?;
        match writable(at, &meta) {
            Ok(false) => Ok(meta),
            Ok(true) => Err(R::Writable(at.to_path_buf())),
            Err(_) => Err(R::Unreadable(at.to_path_buf())),
        }
    };
    let split = |path: &Path| -> Vec<OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let mut rest = split(path);
    let mut at = PathBuf::new();
    let mut links = 0;
    while let Some(name) = rest.pop() {
        if name == "." {
            continue;
        }
        if name == ".." {
            at.pop();
            continue;
        }
        // 先頭の `/`（絶対パスのリンクの先も）では、`join` が一番上に戻る。
        let next = at.join(&name);
        if !check(&next)?.is_symlink() {
            at = next;
            continue;
        }
        links += 1;
        if links > MAX_LINKS {
            return Err(R::TooManyLinks);
        }
        rest.extend(split(
            &fs::read_link(&next).map_err(|_| R::Unreadable(next))?,
        ));
    }
    Ok(at)
}

/// 動かしている利用者。
struct Me {
    uid: u32,
    groups: Vec<u32>,
}

/// 書けるか、書けるようにできるか。持ち主は `chmod` で、root は何でも書ける。
fn may_write(me: &Me, owner: u32, group: u32, mode: u32) -> bool {
    me.uid == 0
        || me.uid == owner
        || mode & 0o002 != 0
        || (mode & 0o020 != 0 && me.groups.contains(&group))
}

/// 権限の表を越えて、書けるか書けるようにできる特権（`CAP_CHOWN`・`CAP_DAC_OVERRIDE`・`CAP_FOWNER`・
/// `CAP_SETGID`・`CAP_SETUID`）。ほかは見ない（ふつうの構成でも付くものがある。`CAP_SYS_ADMIN` で上から
/// mount できることなど、管理者がサービスに強い特権を足したときの抜け道は残る）。
const OVERRIDES: u64 = 1 | 1 << 1 | 1 << 3 | 1 << 6 | 1 << 7;

/// `/proc/<pid>/status` に、上の特権のどれかがあるか。効いていなくても、持っていれば効かせられる。
fn has_override(status: &str) -> io::Result<bool> {
    let held = status
        .lines()
        .find_map(|line| line.strip_prefix("CapPrm:"))
        .and_then(|held| u64::from_str_radix(held.trim(), 16).ok())
        .ok_or(ErrorKind::InvalidData)?;
    Ok(held & OVERRIDES != 0)
}

fn writable_by_me(path: &Path, meta: &Metadata) -> io::Result<bool> {
    // Linux のほかでは特権を見ない（ACL を調べられないので、どのみち断る）。
    let status = match cfg!(target_os = "linux") {
        true => fs::read_to_string("/proc/thread-self/status")?,
        false => "CapPrm: 0".to_string(),
    };
    writable_with(&status, path, meta)
}

/// `status` は、動かしている自分の `/proc/<pid>/status`。所属するグループは、プロセスに付いているものだけを見る
/// （`sg` などで後から入れるものは見えない）。
fn writable_with(status: &str, path: &Path, meta: &Metadata) -> io::Result<bool> {
    if has_override(status)? {
        return Ok(true);
    }
    let mut groups: Vec<u32> = rustix::process::getgroups()?
        .into_iter()
        .map(|gid| gid.as_raw())
        .collect();
    groups.push(rustix::process::getegid().as_raw());
    let me = Me {
        uid: rustix::process::geteuid().as_raw(),
        groups,
    };
    writable(&me, path, meta)
}

fn writable(me: &Me, path: &Path, meta: &Metadata) -> io::Result<bool> {
    // リンクの権限はいつも 777 で、意味がない。置き換えられるかは、置いてあるフォルダの側で見る。
    if meta.is_symlink() {
        return Ok(may_write(me, meta.uid(), meta.gid(), 0));
    }
    if may_write(me, meta.uid(), meta.gid(), meta.mode()) || has_acl(path)? {
        return Ok(true);
    }
    // 権限の表に出ないものは、カーネルに聞く。`EACCESS` でないと、実際の利用者の権限で答えて、特権を数えない。
    use rustix::io::Errno;
    match rustix::fs::accessat(rustix::fs::CWD, path, Access::WRITE_OK, AtFlags::EACCESS) {
        Ok(()) => Ok(true),
        Err(Errno::ACCESS | Errno::PERM | Errno::ROFS) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// ACL が付いているか。中身は読まず、付いているだけで書けるものとして扱う。
#[cfg(target_os = "linux")]
fn has_acl(path: &Path) -> io::Result<bool> {
    use rustix::io::Errno;
    match rustix::fs::lgetxattr_query(path, "system.posix_acl_access") {
        Ok(_) => Ok(true),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Linux のほかでは ACL を確かめる口がないので、断る（Codex は cgroup のある Linux でだけ動かす）。
#[cfg(not(target_os = "linux"))]
fn has_acl(_path: &Path) -> io::Result<bool> {
    Ok(true)
}

/// 通常のファイルだけを、リンクをたどらず、FIFO で止まらずに開く。通常のファイルでなければ `None`。
pub(super) fn open_regular(path: &Path) -> io::Result<Option<(File, Metadata)>> {
    // デバイスは開くだけで動くことがあるので、開く前にも種類を見る。
    if !fs::symlink_metadata(path)?.is_file() {
        return Ok(None);
    }
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    Ok(meta.is_file().then_some((file, meta)))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use super::*;
    use crate::testing::TempDir;

    const ELF: &[u8] = b"\x7fELF fake binary";

    fn known(sha256: &str) -> Vec<KnownVersion> {
        vec![KnownVersion {
            version: "9.9.9",
            sha256: sha256.to_string().leak(),
            codex_home: &[],
            settings: &[],
            ignored: &[],
            approvals: super::super::Approvals::Asked,
        }]
    }

    pub(in crate::codex) fn mkfifo(path: &Path) {
        assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
    }

    /// root は権限を無視するので、root で動いているときは、同じ試験を一般の利用者で起こし直す。
    pub(in crate::codex) fn as_plain_user(test: &str, body: impl FnOnce()) {
        if !rustix::process::geteuid().is_root() {
            return body();
        }
        use std::os::unix::process::CommandExt;
        // 試験の実行ファイルの置き場所をその利用者が通れなくても、自分自身のリンクからは起こせる。
        let output = Command::new("/proc/self/exe")
            .args(["--exact", test])
            .current_dir("/")
            .uid(65534)
            .gid(65534)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{text}"
        );
    }

    /// `bin/codex` → `../lib/current/codex`、`lib/current` → 絶対パスの `lib/v1`。
    fn linked(dir: &TempDir) -> (PathBuf, PathBuf) {
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("lib/v1")).unwrap();
        fs::write(root.join("lib/v1/codex"), ELF).unwrap();
        symlink(root.join("lib/v1"), root.join("lib/current")).unwrap();
        symlink("../lib/current/codex", root.join("bin/codex")).unwrap();
        (root.join("bin/codex"), root)
    }

    #[test]
    fn writable_means_owner_root_group_or_other() {
        let me = |uid, groups: &[u32]| Me {
            uid,
            groups: groups.to_vec(),
        };
        let user = me(1000, &[1000, 27]);
        for (who, owner, group, mode, expected) in [
            (&user, 0, 0, 0o755, false),
            (&user, 0, 0, 0o1777, true),
            (&user, 0, 27, 0o775, true),
            (&user, 0, 50, 0o775, false),
            (&user, 0, 27, 0o755, false),
            // 持ち主は、今は書けなくても `chmod` できる。
            (&user, 1000, 0, 0o555, true),
            (&me(0, &[0]), 5, 5, 0o555, true),
        ] {
            assert_eq!(
                may_write(who, owner, group, mode),
                expected,
                "{owner}:{group} {mode:o}"
            );
        }
    }

    #[test]
    fn privileges_that_override_the_permissions_count() {
        let status =
            |held: &str| has_override(&format!("Name:\tdeck\nCapPrm:\t{held}\nCapEff:\t0\n"));
        for (held, expected) in [
            ("0000000000000000", false),
            // `CAP_NET_BIND_SERVICE`。
            ("0000000000000400", false),
            ("0000000000000001", true),
            ("0000000000000002", true),
            ("0000000000000008", true),
            ("0000000000000040", true),
            ("0000000000000080", true),
        ] {
            assert_eq!(status(held).unwrap(), expected, "{held}");
        }
        assert!(status("").is_err());
        assert!(has_override("Name:\tdeck\n").is_err());
    }

    /// リンクの権限（いつも 777）では断らず、持ち主が自分なら断る。
    #[test]
    fn a_link_counts_only_by_its_owner() {
        let dir = TempDir::new();
        let link = dir.path().join("link");
        symlink("/usr/bin/env", &link).unwrap();
        let meta = fs::symlink_metadata(&link).unwrap();
        for (uid, expected) in [(meta.uid(), true), (u32::MAX - 1, false)] {
            let me = Me {
                uid,
                groups: Vec::new(),
            };
            assert_eq!(writable(&me, &link, &meta).unwrap(), expected);
        }
    }

    #[test]
    fn every_step_of_the_path_is_checked_through_links() {
        let dir = TempDir::new();
        let (path, root) = linked(&dir);
        let known = known(&hex(&Sha256::digest(ELF)));
        let seen = RefCell::new(BTreeSet::new());
        let found = inspect_with(&path, &known, &|at, _| {
            seen.borrow_mut().insert(at.to_path_buf());
            Ok(false)
        })
        .unwrap();
        assert_eq!(found.version, "9.9.9");
        assert_eq!(found.path, path);

        let mut expected: BTreeSet<_> = root.ancestors().map(Path::to_path_buf).collect();
        for name in [
            "bin",
            "bin/codex",
            "lib",
            "lib/current",
            "lib/v1",
            "lib/v1/codex",
        ] {
            expected.insert(root.join(name));
        }
        assert_eq!(*seen.borrow(), expected);
        for bad in expected {
            assert_eq!(
                inspect_with(&path, &known, &|at, _| Ok(at == bad)),
                Err(BinaryRefusal::Writable(bad.clone()))
            );
            assert_eq!(
                inspect_with(&path, &known, &|at, _| match at == bad {
                    true => Err(ErrorKind::PermissionDenied.into()),
                    false => Ok(false),
                }),
                Err(BinaryRefusal::Unreadable(bad))
            );
        }
    }

    #[test]
    fn scripts_special_files_and_unknown_contents_are_refused() {
        let dir = TempDir::new();
        let root = dir.path().canonicalize().unwrap();
        let known = known(&hex(&Sha256::digest(ELF)));
        let inspect = |path: &Path| inspect_with(path, &known, &|_, _| Ok(false)).unwrap_err();
        for text in [&b"#!/bin/sh\n"[..], b"echo hi\n", b"", b"\x7fEL"] {
            fs::write(root.join("script"), text).unwrap();
            assert_eq!(inspect(&root.join("script")), BinaryRefusal::NotNative);
        }
        fs::write(root.join("other"), b"\x7fELF other").unwrap();
        assert_eq!(inspect(&root.join("other")), BinaryRefusal::UnknownVersion);
        mkfifo(&root.join("fifo"));
        assert_eq!(inspect(&root.join("fifo")), BinaryRefusal::NotRegular);
        assert_eq!(inspect(&root), BinaryRefusal::NotRegular);
        let missing = root.join("missing");
        assert_eq!(
            inspect(&missing),
            BinaryRefusal::Unreadable(missing.clone())
        );
        assert_eq!(inspect(Path::new("codex")), BinaryRefusal::NotAbsolute);
        symlink("loop", root.join("loop")).unwrap();
        assert_eq!(inspect(&root.join("loop")), BinaryRefusal::TooManyLinks);
    }

    #[test]
    fn replaced_binary_is_noticed() {
        let dir = TempDir::new();
        let (path, root) = linked(&dir);
        let known = known(&hex(&Sha256::digest(ELF)));
        let inspect = || inspect_with(&path, &known, &|_, _| Ok(false)).unwrap();
        let found = inspect();
        assert!(found.is_unchanged());
        // 中身と大きさが同じでも、別のファイルなら調べ直す。
        fs::write(root.join("new"), ELF).unwrap();
        fs::rename(root.join("new"), root.join("lib/v1/codex")).unwrap();
        assert!(!found.is_unchanged());

        // 同じファイルに書いて、大きさと更新時刻を元に戻しても、ctime は戻せない。
        let found = inspect();
        let real = root.join("lib/v1/codex");
        let before = fs::metadata(&real).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&real, b"\x7fELF FAKE binary").unwrap();
        File::options()
            .write(true)
            .open(&real)
            .unwrap()
            .set_modified(before)
            .unwrap();
        assert_eq!(fs::metadata(&real).unwrap().modified().unwrap(), before);
        assert!(!found.is_unchanged());

        fs::write(&real, ELF).unwrap();
        let found = inspect();
        fs::remove_file(root.join("lib/v1/codex")).unwrap();
        assert!(!found.is_unchanged());
    }

    #[test]
    fn no_binary_passes_while_the_table_is_empty_or_the_place_is_ours() {
        assert!(super::super::launch_inputs::KNOWN_VERSIONS.is_empty());
        let dir = TempDir::new();
        let (path, _) = linked(&dir);
        let known = known(&hex(&Sha256::digest(ELF)));
        // root でも一般の利用者でも、同じ答えになる。
        assert!(matches!(
            inspect_binary(&path, &known),
            Err(BinaryRefusal::Writable(_))
        ));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn system_binary_passes_for_a_plain_user() {
        // OS の囲い（#840）の中では、利用者が1人だけで、`/` もその人の持ち物に見える。
        if std::env::var_os("DECK_SANDBOX").is_some() {
            return;
        }
        as_plain_user(
            "codex::binary::tests::system_binary_passes_for_a_plain_user",
            || {
                let path = Path::new("/usr/bin/env");
                assert_eq!(
                    inspect_binary(path, &[]),
                    Err(BinaryRefusal::UnknownVersion)
                );
                let sha256 = hex(&Sha256::digest(fs::read(path).unwrap()));
                let found = inspect_binary(path, &known(&sha256)).unwrap();
                assert_eq!(found.sha256, sha256);
                assert!(found.is_unchanged());
            },
        );
    }

    /// 特権があれば、権限の表では書けない場所も断る。
    #[test]
    #[cfg(target_os = "linux")]
    fn a_held_privilege_makes_a_system_file_writable() {
        as_plain_user(
            "codex::binary::tests::a_held_privilege_makes_a_system_file_writable",
            || {
                let path = Path::new("/usr/bin/env");
                let meta = fs::symlink_metadata(path).unwrap();
                let ask = |held: &str| writable_with(&format!("CapPrm:\t{held}\n"), path, &meta);
                assert!(!ask("0").unwrap());
                assert!(ask("40").unwrap());
                assert!(!writable_by_me(path, &meta).unwrap());
            },
        );
    }

    /// カーネルには、実際の利用者でなく、効いている利用者の権限で答えさせる。
    #[test]
    #[cfg(target_os = "linux")]
    fn the_kernel_answers_with_the_effective_privileges() {
        const TEST: &str = "codex::binary::tests::the_kernel_answers_with_the_effective_privileges";
        const AGAIN: &str = "DECK_TEST_REAL_UID";
        if std::env::var_os(AGAIN).is_none() {
            // 2つの利用者を分けて起こすには、root と `setpriv` が要る。
            if !rustix::process::geteuid().is_root() {
                return;
            }
            let me = format!("/proc/{}/exe", std::process::id());
            let output = Command::new("setpriv")
                .args(["--ruid=65534", &me, "--exact", TEST])
                .env(AGAIN, "1")
                .output();
            let Ok(output) = output else { return };
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(text.contains("1 passed"), "{output:?}");
            return;
        }
        assert!(rustix::process::geteuid().is_root() && !rustix::process::getuid().is_root());
        let path = Path::new("/usr/bin/env");
        let other = Me {
            uid: u32::MAX - 1,
            groups: Vec::new(),
        };
        assert!(writable(&other, path, &fs::symlink_metadata(path).unwrap()).unwrap());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn acl_and_the_answer_of_the_kernel_count_as_writable() {
        as_plain_user(
            "codex::binary::tests::acl_and_the_answer_of_the_kernel_count_as_writable",
            || {
                let dir = TempDir::new();
                let path = dir.path().join("file");
                fs::write(&path, "").unwrap();
                // 自分のファイルを、別の利用者として見る（持ち主と権限の表だけでは「書けない」になる）。
                let other = Me {
                    uid: u32::MAX - 1,
                    groups: Vec::new(),
                };
                let ask = |mode| {
                    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
                    writable(&other, &path, &fs::symlink_metadata(&path).unwrap()).unwrap()
                };
                assert!(ask(0o644));
                assert!(!ask(0o444));

                // 版2。持ち主 r、名指しの利用者 r、グループ r、上限 r、ほか r。
                let me = rustix::process::geteuid().as_raw();
                let mut acl = 2u32.to_le_bytes().to_vec();
                for (tag, id) in [
                    (1u16, u32::MAX),
                    (2, me),
                    (4, u32::MAX),
                    (16, u32::MAX),
                    (32, u32::MAX),
                ] {
                    acl.extend(tag.to_le_bytes());
                    acl.extend(4u16.to_le_bytes());
                    acl.extend(id.to_le_bytes());
                }
                let flags = rustix::fs::XattrFlags::empty();
                match rustix::fs::setxattr(&path, "system.posix_acl_access", &acl, flags) {
                    // ACL のない置き場所では、付いた形を作れない。
                    Err(rustix::io::Errno::OPNOTSUPP) => {}
                    set => {
                        set.unwrap();
                        assert!(ask(0o444));
                    }
                }
            },
        );
    }
}
