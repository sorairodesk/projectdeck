use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// 捨てると消える、リンクを通らない一時フォルダ。
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "deck-box-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn sub(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn plain() -> BoxSpec {
    BoxSpec::new("/usr/bin/bwrap", "/", Ends::WithParent)
}

fn words(spec: &BoxSpec) -> Vec<String> {
    let args = spec.prefix().unwrap();
    args.into_iter()
        .map(|arg| arg.into_string().unwrap())
        .collect()
}

fn refused(spec: BoxSpec) -> String {
    spec.prefix().unwrap_err().to_string()
}

/// `args` の中で、`run` が続けて並ぶ所。
fn at(args: &[String], run: &[&str]) -> usize {
    args.windows(run.len())
        .position(|window| window == run)
        .unwrap_or_else(|| panic!("{run:?} がない：{args:?}"))
}

#[test]
fn everything_is_cut_off_whatever_is_asked() {
    let other = BoxSpec::new("/usr/bin/bwrap", "/", Ends::WithProgram).nested();
    for spec in [plain(), other] {
        let args = words(&spec);
        assert_eq!(args[..3], ["/usr/bin/env", "-i", "/usr/bin/bwrap"]);
        for flag in [
            "--unshare-all",
            "--unshare-user",
            "--new-session",
            "--clearenv",
        ] {
            assert!(args.iter().any(|arg| arg == flag), "{flag}");
        }
        at(&args, &["--cap-drop", "ALL"]);
        assert!(!args.iter().any(|arg| arg.starts_with("--share")));
        // 根と `/dev` を書けなくするのは、全部を重ねた後。
        let end = args.len() - 5;
        assert_eq!(
            args[end..],
            ["--remount-ro", "/dev", "--remount-ro", "/", "--"]
        );
    }
}

#[test]
fn the_choices_are_as_asked() {
    let has = |args: &[String], flag: &str| args.iter().any(|arg| arg == flag);
    let args = words(&plain());
    assert!(has(&args, "--disable-userns") && has(&args, "--die-with-parent"));
    assert!(!has(&args, "--as-pid-1"));
    let args = words(&BoxSpec::new("/usr/bin/bwrap", "/", Ends::WithProgram).nested());
    assert!(!has(&args, "--disable-userns") && !has(&args, "--die-with-parent"));
    assert!(has(&args, "--as-pid-1"));
}

#[test]
fn a_folder_comes_before_what_is_inside_it() {
    let dir = Dir::new();
    let tree = dir.sub("tree");
    let target = dir.sub("tree/target");
    let kept = dir.sub("tree/target/kept");
    let [t, w, k] = [&tree, &target, &kept].map(|path| path.to_str().unwrap());
    // 渡した順は逆。
    let args = words(&plain().read(&kept).write(&target).read(&tree));
    let order = [
        at(&args, &["--ro-bind", t, t]),
        at(&args, &["--bind", w, w]),
        at(&args, &["--ro-bind", k, k]),
    ];
    assert!(order.is_sorted(), "{args:?}");
    // 名前の並びの上では間に入る、となりのフォルダ（`tree-2` は `tree/…` より前の文字）でも同じ。
    let beside = dir.sub("tree-2");
    let args = words(&plain().read(&target).read(&beside).read(&tree));
    assert!(at(&args, &["--ro-bind", t, t]) < at(&args, &["--ro-bind", w, w]));
}

#[test]
fn folders_in_between_are_fixed_in_place() {
    let dir = Dir::new();
    let top = dir.sub("top");
    let kept = dir.sub("top/a/b/kept");
    let args = words(&plain().read(&kept).write(&top));
    let place = |path: PathBuf| path.to_str().unwrap().to_string();
    let [a, b] = ["a", "a/b"].map(|name| place(top.join(name)));
    let kept = place(kept);
    let order = [
        at(&args, &["--bind", &a, &a]),
        at(&args, &["--bind", &b, &b]),
        at(&args, &["--ro-bind", &kept, &kept]),
    ];
    assert!(order.is_sorted(), "{args:?}");
    // 読むだけのフォルダの中では、動かせないので要らない。
    let args = words(&plain().read(&top).write(&kept));
    assert!(!args.contains(&a), "{args:?}");
}

#[test]
fn nothing_is_made_on_the_outside() {
    let dir = Dir::new();
    let top = dir.sub("top");
    let real = dir.sub("top/real");
    let tool = dir.sub("tool");
    let file = dir.0.join("file");
    std::fs::write(&file, "").unwrap();
    symlink(&tool, top.join("link")).unwrap();
    for shown in [plain().write(&top), plain().read(&top)] {
        for name in ["none", "link", "link/made"] {
            let at = top.join(name);
            for spec in [
                shown.clone().empty(&at, 1),
                shown.clone().read_at(&tool, &at),
            ] {
                assert!(refused(spec).contains("重ねる場所"), "{name}");
            }
        }
        assert!(refused(shown.clone().read_at(&file, &real)).contains("種類"));
        assert!(shown.clone().empty(&real, 1).prefix().is_ok());
        assert!(shown.read_at(&tool, &real).prefix().is_ok());
    }
    // 箱だけのフォルダの中なら、作られるのも箱の中。
    let inside = plain().empty("/work", 1).read_at(&tool, "/work/a/tool");
    assert!(inside.prefix().is_ok());
    assert!(refused(plain().system().read_at(&file, "/bin/x")).contains("リンクの下"));
}

#[test]
fn a_read_only_place_is_not_writable_by_another_name() {
    let dir = Dir::new();
    let top = dir.sub("top");
    let kept = dir.sub("top/kept");
    let spec = plain().write_at(&top, "/work").read(&kept);
    assert!(refused(spec).contains("別の名前"));
    let spec = plain().write_at(&top, "/work").read_at(&kept, "/work/kept");
    assert!(spec.prefix().is_ok());
}

#[test]
fn an_empty_folder_and_the_environment_are_written_as_asked() {
    let spec = plain().empty("/tmp", 1024).env("A", "1 = 2").env("A", "後");
    let args = words(&spec);
    at(&args, &["--size", "1024", "--tmpfs", "/tmp"]);
    let first = at(&args, &["--setenv", "A", "1 = 2"]);
    assert!(at(&args, &["--clearenv"]) < first);
    assert!(first < at(&args, &["--setenv", "A", "後"]));
}

#[test]
fn a_different_place_inside_is_kept() {
    let dir = Dir::new();
    let real = dir.sub("real");
    let args = words(&plain().read_at(&real, "/opt/tool"));
    at(&args, &["--ro-bind", real.to_str().unwrap(), "/opt/tool"]);
}

#[test]
fn what_must_not_be_shown_is_refused() {
    for path in [
        "/",
        "/run",
        "/run/user/1000",
        "/var",
        "/var/lib/docker",
        "/sys",
        "/proc/1",
        "/dev/null",
        "/tmp",
        "/home",
        "/home/someone",
        "/root",
        "/etc",
        "/mnt",
        "/media",
    ] {
        for spec in [plain().read(path), plain().read_at(path, "/opt/x")] {
            let said = refused(spec);
            let own = said.contains("箱が自分で作る");
            assert!(own || said.contains("見せてはいけない"), "{path}：{said}");
        }
    }
    assert!(refused(plain().write("/usr")).contains("読むだけ"));
}

#[test]
fn hidden_places_are_refused_as_the_caller_says() {
    let dir = Dir::new();
    let home = dir.sub("home");
    let tree = dir.sub("home/work/tree");
    let keys = dir.sub("home/.ssh");
    let inner = dir.sub("home/.ssh/inner");
    let spec = || plain().hide_root(&home).hide_tree(&keys);
    assert!(spec().read(&tree).prefix().is_ok());
    for path in [&home, &dir.0, &keys, &inner] {
        assert!(refused(spec().read(path)).contains("見せてはいけない"));
    }
    // 隠す場所を、リンクの名前で渡しても同じ。
    let link = dir.0.join("link");
    symlink(&home, &link).unwrap();
    let linked = || plain().hide_root(&link).hide_tree(link.join(".ssh"));
    for path in [&home, &dir.0, &keys, &inner] {
        assert!(refused(linked().read(path)).contains("見せてはいけない"));
    }
    assert!(linked().read(&tree).prefix().is_ok());
    let deep = dir.0.join("link/.config/none");
    let early = plain().hide_tree(&deep).read(home.join(".config"));
    std::fs::create_dir(home.join(".config")).unwrap();
    assert!(refused(early).contains("見せてはいけない"));
    // まだない場所も隠せる。書き方のおかしい場所は、効かないまま通さない。
    assert!(plain().hide_tree("/none/.ssh").prefix().is_ok());
    assert!(refused(plain().hide_tree("none")).contains("絶対の道のり"));
    // 名前の始まりが同じだけの、別のフォルダは断らない。
    let near = dir.sub("home/.ssh-notes");
    assert!(spec().read(&near).prefix().is_ok());
}

#[test]
fn only_real_files_and_folders_are_shown() {
    let dir = Dir::new();
    let real = dir.sub("real/inner");
    let link = dir.0.join("link");
    symlink(dir.0.join("real"), &link).unwrap();
    assert!(refused(plain().read(&link)).contains("ふつうのファイル"));
    assert!(refused(plain().read(link.join("inner"))).contains("リンクを通る"));
    assert!(plain().read(&real).prefix().is_ok());
    let socket = dir.0.join("socket");
    let _listener = UnixListener::bind(&socket).unwrap();
    assert!(refused(plain().read(&socket)).contains("ふつうのファイル"));
    assert!(refused(plain().read(dir.0.join("none"))).contains("ない場所"));
}

#[test]
fn odd_paths_and_names_are_refused() {
    let dir = Dir::new();
    let text = dir.0.to_str().unwrap();
    for path in [
        "a".to_string(),
        format!("{text}/../x"),
        format!("{text}/."),
        format!("{text}/"),
        format!("/{text}"),
    ] {
        assert!(plain().read_at(&dir.0, &path).prefix().is_err(), "{path}");
        assert!(plain().read_at(&path, "/opt/x").prefix().is_err(), "{path}");
        assert!(
            BoxSpec::new(&path, "/", Ends::WithParent).prefix().is_err(),
            "{path}"
        );
        let elsewhere = BoxSpec::new("/usr/bin/bwrap", &path, Ends::WithParent);
        assert!(elsewhere.prefix().is_err(), "{path}");
    }
    for inside in ["/", "/proc", "/dev/shm", "/sys/x"] {
        assert!(
            plain().read_at(&dir.0, inside).prefix().is_err(),
            "{inside}"
        );
        assert!(plain().empty(inside, 1).prefix().is_err(), "{inside}");
    }
    assert!(refused(plain().read(&dir.0).empty(&dir.0, 1)).contains("2つ"));
    assert!(plain().empty("/tmp", 0).prefix().is_err());
    for (name, value) in [("", "x"), ("A=B", "x"), ("A\0", "x"), ("A", "x\0")] {
        assert!(plain().env(name, value).prefix().is_err(), "{name:?}");
    }
}

#[test]
fn the_system_part_holds_only_what_is_listed() {
    let args = words(&plain().system());
    at(&args, &["--ro-bind", "/usr", "/usr"]);
    let etc: Vec<&String> = args.iter().filter(|arg| arg.starts_with("/etc")).collect();
    assert!(!etc.is_empty());
    assert!(etc.iter().all(|path| *path != "/etc"));
    for name in ["shadow", "hosts", "resolv.conf"] {
        assert!(!etc.iter().any(|path| path.ends_with(name)), "{name}");
    }
    assert!(!args.contains(&"--bind".into()));
}
