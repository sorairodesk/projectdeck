use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixListener;

use super::*;
use crate::codex_copy::tests::{Place, git, hash, id, names, put};

const LONG: usize = 1_000;

/// 写しを作り終えた作業。
struct Desk {
    place: Place,
    tree: PathBuf,
}

impl Desk {
    /// `fill` で、元の commit の中身を足す（`a.txt` はいつもある）。
    fn new(fill: impl FnOnce(&Path)) -> Self {
        let place = Place::new(fill);
        place.make().unwrap();
        let tree = place.copies.tree(&id("s-1")).unwrap();
        Self { place, tree }
    }

    fn put(&self, path: &str, text: impl AsRef<[u8]>) {
        put(&self.tree, path, text);
    }

    fn look_with(&self, login: Option<&Path>) -> Result<Look, ImportError> {
        let Place {
            copies,
            worktree,
            clone,
            ..
        } = &self.place;
        look(copies, &id("s-1"), worktree, clone, login)
    }

    fn look(&self) -> Look {
        self.look_with(None).unwrap()
    }

    fn write(&self, look: &Look, picked: &[&str]) -> Result<Import, ImportError> {
        let picked = picked.iter().map(|path| path.to_string()).collect();
        let Place {
            copies, worktree, ..
        } = &self.place;
        write(copies, &id("s-1"), worktree, &look.version, &picked)
    }

    fn resume(&self) -> Import {
        resume(&self.place.copies, &id("s-1")).unwrap()
    }

    fn record(&self) -> PathBuf {
        self.place.copies.record(&id("s-1")).unwrap()
    }

    fn worktree(&self, path: &str) -> PathBuf {
        self.place.worktree.join(path)
    }

    /// 作業フォルダの、`git` が見る変更。
    fn status(&self) -> String {
        let args = ["status", "--porcelain", "--untracked-files=all"];
        git(&self.place.worktree, &args)
    }

    /// 書き終えた計画を、「書いている」に戻す。
    fn forget_the_end(&self) {
        let path = self.record().join("plan.json");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("\"done\"", "\"writing\"")).unwrap();
    }
}

fn executable(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn change<'a>(look: &'a Look, path: &str) -> &'a Change {
    let mut changes = look.seen.changes.iter();
    let found = changes.find(|change| change.path == path);
    found.unwrap_or_else(|| panic!("{path:?} がない: {look:?}"))
}

fn sort<'a>(look: &'a Look, path: &str) -> &'a Sort {
    &change(look, path).sort
}

fn refused(stop: Stop) -> Sort {
    Sort::Refused(vec![stop])
}

fn marked(mark: Mark) -> Sort {
    Sort::Marked(vec![mark])
}

/// 秘密の形。この試験のファイルが、自分で検査に掛からないように組み立てる。
fn token(tail: char) -> String {
    format!("{}{}", "ghp_", tail.to_string().repeat(36))
}

#[test]
fn every_change_gets_a_sort() {
    let hooks = r#"{"setup":["bash ./called/prepare --all"]}"#;
    let desk = Desk::new(|clone| {
        put(clone, ".gitignore", "target/\n*.log\n");
        put(clone, ".deck/hooks.json", hooks);
        put(clone, "called/prepare", "true\n");
        put(clone, "gone.txt", "gone\n");
        put(clone, "tool", "true\n");
        put(clone, "same.txt", "x\n");
        put(clone, "folder/x", "x\n");
        put(clone, "file", "x\n");
        put(clone, "bin", b"a\0b");
        symlink("same.txt", clone.join("link")).unwrap();
    });
    let tree = &desk.tree;
    desk.put("a.txt", "2\n");
    desk.put("new/deep.txt", "n\n");
    fs::remove_file(tree.join("gone.txt")).unwrap();
    executable(&tree.join("tool"));
    desk.put("called/prepare", "false\n");
    desk.put("script", "#!/bin/sh\n");
    desk.put("lib.rs", "#![allow(unused)]\n");
    for path in [
        ".github/workflows/x.yml",
        "sub/AGENTS.md",
        "sub/build.rs",
        "rust-toolchain.toml",
        ".Husky/pre-commit",
        ".envrc",
        ".gitattributes",
    ] {
        desk.put(path, "x\n");
    }
    for path in [
        "sub/.claude/settings.json",
        ".MCP.json",
        "sub/.Codex/config.toml",
        ".agent\u{17f}/x",
        ".cla\u{200c}ude/x",
        ".gitmodules",
    ] {
        desk.put(path, "x\n");
    }
    desk.put(".deck/hooks.json", "{}");
    fs::create_dir_all(tree.join("inner/.git")).unwrap();
    desk.put("inner/x.txt", "x\n");
    fs::remove_file(tree.join("link")).unwrap();
    symlink("/etc/passwd", tree.join("new-link")).unwrap();
    // ソケットの道のりの長さには上限がある（macOS は104バイト）ので、短いリンクを通して作る。
    let short = tempfile::tempdir_in("/tmp").unwrap();
    symlink(tree, short.path().join("t")).unwrap();
    let _socket = UnixListener::bind(short.path().join("t/socket")).unwrap();
    fs::remove_dir_all(tree.join("folder")).unwrap();
    desk.put("folder", "x\n");
    fs::remove_file(tree.join("file")).unwrap();
    desk.put("file/x", "x\n");
    desk.put("bin", b"a\0c");
    desk.put("latin.txt", b"caf\xe9\n");
    desk.put("long.txt", "x".repeat(LONG + 1));
    desk.put("just.txt", "あ".repeat(LONG));
    desk.put("big.txt", "x\n".repeat(300_000));
    desk.put("many.txt", "x\n".repeat(2_001));
    desk.put("target/out", "x");
    desk.put("x.log", "x");

    let look = desk.look();
    for path in [
        "a.txt",
        "new/deep.txt",
        "gone.txt",
        "tool",
        "inner/x.txt",
        "just.txt",
        "lib.rs",
    ] {
        assert_eq!(sort(&look, path), &Sort::Plain, "{path}");
        assert!(change(&look, path).lines.is_some(), "{path}");
    }
    for path in [
        ".github/workflows/x.yml",
        "sub/AGENTS.md",
        "sub/build.rs",
        "rust-toolchain.toml",
        ".Husky/pre-commit",
        ".envrc",
        ".gitattributes",
        "called/prepare",
        "script",
    ] {
        assert_eq!(sort(&look, path), &marked(Mark::Runs), "{path}");
    }
    for (path, mark) in [
        ("bin", Mark::Binary),
        ("latin.txt", Mark::NotUtf8),
        ("long.txt", Mark::LongLine),
        ("big.txt", Mark::Big),
        ("many.txt", Mark::Big),
    ] {
        assert_eq!(sort(&look, path), &marked(mark), "{path}");
    }
    for path in [
        "sub/.claude/settings.json",
        ".MCP.json",
        "sub/.Codex/config.toml",
        ".agent\u{17f}/x",
        ".cla\u{200c}ude/x",
        ".gitmodules",
        ".deck/hooks.json",
    ] {
        assert_eq!(sort(&look, path), &refused(Stop::Name), "{path}");
    }
    assert!(matches!(sort(&look, "inner/.git"), Sort::Refused(_)));
    for (path, stop) in [
        ("link", Stop::Link),
        ("new-link", Stop::Link),
        ("socket", Stop::Special),
        ("folder", Stop::Swapped),
        ("folder/x", Stop::Swapped),
        ("file", Stop::Swapped),
        ("file/x", Stop::Swapped),
    ] {
        assert_eq!(sort(&look, path), &refused(stop), "{path}");
    }
    assert!(
        !look
            .seen
            .changes
            .iter()
            .any(|change| change.path == "same.txt")
    );
    assert_eq!(look.seen.ignored, 2);
    assert_eq!(look.seen.unread, Vec::<String>::new());
    let run = change(&look, "tool");
    assert!(matches!(run.before, Some(Kind::File { exec: false, .. })));
    assert!(matches!(run.after, Some(Kind::File { exec: true, .. })));
    assert_eq!(
        change(&look, ".cla\u{200c}ude/x").shown(),
        ".cla\\u{200c}ude/x"
    );

    assert_eq!(
        looked(&desk.place.copies, &id("s-1")).unwrap(),
        Some(look.clone())
    );
    assert_eq!(desk.look(), look);
    // 取り込めないものの中身は、取っておかない。
    assert!(!desk.record().join("after").join(hash("{}")).exists());
    let kept = desk.record().join("after").join(hash("2\n"));
    assert_eq!(fs::metadata(&kept).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(desk.record().join("after")).unwrap().mode() & 0o777,
        0o700
    );
}

/// 名前が UTF-8 でないものは、同じに見える名前の別のものを隠さない。
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_not_utf8_is_listed_beside_its_look_alike() {
    use std::os::unix::ffi::OsStrExt;
    let desk = Desk::new(|_| {});
    let odd = std::ffi::OsStr::from_bytes(b"x\xff");
    fs::write(desk.tree.join(odd), "1").unwrap();
    desk.put("x\u{fffd}", "2");
    let look = desk.look();
    let sorts: Vec<&Sort> = look
        .seen
        .changes
        .iter()
        .map(|change| &change.sort)
        .collect();
    assert_eq!(sorts.len(), 2, "{look:?}");
    assert!(sorts.contains(&&Sort::Plain) && sorts.contains(&&refused(Stop::NotUtf8Name)));
}

#[test]
fn nothing_changed_is_empty() {
    let desk = Desk::new(|_| {});
    let look = desk.look();
    assert!(look.seen.is_empty());
    assert!(matches!(desk.write(&look, &[]), Err(ImportError::Nothing)));
    assert!(matches!(
        desk.write(&look, &["a.txt"]),
        Err(ImportError::NotOffered(_))
    ));
}

/// 読めなかったものを「消した」と言わず、1つでもあれば取り込ませない。
#[test]
fn something_unread_stops_the_whole_import() {
    let file = |path: &str| Found {
        path: path.into(),
        kind: Kind::Socket,
    };
    let unread = |path: &str| Found {
        path: path.into(),
        kind: Kind::Unreadable,
    };
    let base = vec![file("a"), file("b/c"), file("bc")];
    let seen = compare("c".into(), base, vec![unread("a"), unread("b")]);
    let paths: Vec<&str> = seen.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["bc"]);
    assert_eq!(seen.unread, ["a", "b"]);

    let desk = Desk::new(|_| {});
    desk.put("a.txt", "2\n");
    let mut look = desk.look();
    look.seen.unread.push("x".into());
    look.version = look.seen.version().unwrap();
    save(&desk.record().join(LOOK_FILE), &look).unwrap();
    assert!(matches!(
        desk.write(&look, &[]),
        Err(ImportError::Unread(_))
    ));
    assert_eq!(desk.status(), "");
}

#[test]
fn only_new_secrets_are_refused() {
    let begin = format!("{0}BEGIN PRIVATE KEY{0}\n", "-----");
    let key = format!("{begin}old\n{0}END PRIVATE KEY{0}\n", "-----");
    let desk = Desk::new(|clone| {
        put(clone, "had.txt", format!("x {}\ny\n", token('a')));
        put(clone, "moved.txt", format!("{}\n", token('b')));
        put(clone, "key.pem", format!("{key}x\n"));
        put(clone, "open.pem", format!("{begin}x\n"));
        put(clone, "under.pem", format!("{begin}x\n"));
        put(clone, "second.pem", format!("{begin}x\n"));
        put(clone, "drop.txt", format!("{}\n", token('d')));
        put(clone, "swap.txt", format!("{}\n", token('e')));
        put(clone, "twice.txt", format!("{}\n", token('g')));
    });
    desk.put("had.txt", format!("x {}\nz\n", token('a')));
    fs::rename(desk.tree.join("moved.txt"), desk.tree.join("to.txt")).unwrap();
    desk.put("key.pem", format!("{key}y\n"));
    desk.put("open.pem", format!("{begin}y\n"));
    // 終わりの行がない鍵は、文の終わりまでが範囲になる。その下に足したものも数える。
    desk.put("under.pem", format!("{begin}x\n{}\n", token('j')));
    desk.put("second.pem", format!("{begin}x\n{begin}z\n"));
    desk.put("drop.txt", "gone\n");
    desk.put("swap.txt", format!("{}\n", token('f')));
    desk.put("again.txt", format!("{}\n", token('g')));
    desk.put("new.txt", format!("let t = \"{}\";\n", token('h')));
    desk.put("in.bin", format!("\0{}\n", token('i')));
    desk.put(
        "jwt.txt",
        format!("{}.{}.{}\n", "eyJhbGciOiJ", "eyJzdWIiOiI", "abcdefghijk"),
    );
    desk.put("api.txt", format!("{}{}\n", "sk-", "Ab1_".repeat(10)));
    desk.put(
        "style.css",
        ".sk-folding-cube-with-a-very-long-name-and-no-digits {}\n",
    );
    desk.put("mail.txt", "someone@example.com\n");

    let look = desk.look();
    let github = "GitHub のトークン";
    for path in ["had.txt", "to.txt", "drop.txt"] {
        let secret = marked(Mark::Secret(github.into()));
        assert_eq!(sort(&look, path), &secret, "{path}");
    }
    // 移した先は選ばないと取り込まれないので、消すだけの方も知らせる。
    let moved = Sort::Marked(vec![Mark::Secret(github.into()), Mark::Lost]);
    assert_eq!(sort(&look, "moved.txt"), &moved);
    for path in ["key.pem", "open.pem"] {
        assert_eq!(
            sort(&look, path),
            &marked(Mark::Secret("秘密鍵".into())),
            "{path}"
        );
        // 何行にもわたるので、行ごとには伏せられない。
        assert_eq!(change(&look, path).lines, None);
    }
    for (path, kind) in [
        ("swap.txt", github),
        ("again.txt", github),
        ("new.txt", github),
        ("in.bin", github),
        ("under.pem", github),
        ("second.pem", "秘密鍵"),
        ("jwt.txt", "JWT"),
        ("api.txt", "API キー"),
    ] {
        assert_eq!(
            sort(&look, path),
            &refused(Stop::Secret(kind.into())),
            "{path}"
        );
        assert_eq!(change(&look, path).lines, None);
    }
    assert_eq!(sort(&look, "style.css"), &Sort::Plain);
    // 個人情報の形は伏せない。伏せると、見せていないものを書くことになる。
    let mail = change(&look, "mail.txt").lines.as_ref().unwrap();
    assert_eq!(mail.hunks[0].lines[0].text, "someone@example.com");

    let had = change(&look, "had.txt").lines.as_ref().unwrap();
    assert!(had.hunks[0].lines[0].text.contains(github), "{had:?}");
    let saved = fs::read_to_string(desk.record().join("look.json")).unwrap();
    for tail in 'a'..='j' {
        assert!(!saved.contains(&token(tail)), "{tail}");
    }
    // 増えた秘密は、取っておく中身にも残さない。
    for kept in names(&desk.record().join("after")) {
        let kept = fs::read(desk.record().join("after").join(kept)).unwrap();
        let kept = String::from_utf8_lossy(&kept);
        assert!(!kept.contains(&token('h')) && !kept.contains(&token('i')));
    }
}

#[test]
fn the_login_of_that_codex_is_never_imported() {
    let desk = Desk::new(|_| {});
    let home = desk.place.dir.path().join("home");
    let value = "no-known-shape-0123";
    let short = "short-0123456789012";
    assert_eq!((format!("{value}4").len(), short.len()), (20, 19));
    put(
        &home,
        "auth.json",
        format!(r#"{{"tokens":{{"list":["{value}4"],"b":"{short}"}},"n":1}}"#),
    );
    desk.put("a.txt", format!("x={value}4;\n"));
    desk.put("b.bin", format!("\0{value}4"));
    desk.put("c.txt", format!("{short}\n"));
    let login = home.join("auth.json");
    let look = desk.look_with(Some(&login)).unwrap();
    for path in ["a.txt", "b.bin"] {
        assert_eq!(sort(&look, path), &refused(Stop::Login), "{path}");
        assert_eq!(change(&look, path).lines, None);
    }
    assert_eq!(sort(&look, "c.txt"), &Sort::Plain);
    assert!(
        !fs::read_to_string(desk.record().join("look.json"))
            .unwrap()
            .contains(value)
    );
    assert!(!format!("{look:?}").contains(value));

    // 読めなければ、混ざっていないとは言えない。文に中身を出さない。
    fs::write(&login, format!("{{\"a\": \"{value}4\"")).unwrap();
    let broken = desk.look_with(Some(&login)).unwrap_err();
    // 取った中身も残さない。
    assert_eq!(names(&desk.record().join(AFTER_DIR)), Vec::<String>::new());
    assert!(!format!("{broken:?} {broken}").contains(value));
    fs::remove_file(&login).unwrap();
    assert!(desk.look_with(Some(&login)).is_err());
    symlink("/etc/hostname", &login).unwrap();
    assert!(desk.look_with(Some(&login)).is_err());
    // 前に見せたものも、もう使えない。
    assert!(matches!(
        desk.write(&look, &[]),
        Err(ImportError::NotLooked)
    ));
}

/// 名前の中の秘密も取り込まず、記録にも残さない。
#[test]
fn secrets_in_names_are_refused_and_masked() {
    let old = format!("{}.txt", token('a'));
    let desk = Desk::new(|clone| put(clone, &old, "x\n"));
    let home = desk.place.dir.path().join("home");
    let value = "no-known-shape-01234";
    put(
        &home,
        "auth.json",
        format!(r#"{{"a":"{value}","b":"{value}-and-more"}}"#),
    );
    fs::remove_file(desk.tree.join(&old)).unwrap();
    desk.put(&format!("{}/x", token('b')), "x\n");
    desk.put(&format!("in/{value}-and-more.txt"), "x\n");
    symlink(format!("/x/{value}"), desk.tree.join("link")).unwrap();
    desk.put("a.txt", "2\n");
    let look = desk.look_with(Some(&home.join("auth.json"))).unwrap();

    let text = fs::read_to_string(desk.record().join("look.json")).unwrap();
    for secret in [value, "and-more", &token('a'), &token('b')] {
        assert!(!text.contains(secret), "{secret}");
    }
    let secret = Stop::Secret("GitHub のトークン".into());
    let sorts: Vec<&Sort> = look.seen.changes.iter().map(|c| &c.sort).collect();
    for (expected, count) in [
        (Sort::Plain, 1),
        (refused(secret), 2),
        (refused(Stop::Login), 1),
        (Sort::Refused(vec![Stop::Link, Stop::Login]), 1),
    ] {
        let found = sorts.iter().filter(|sort| ***sort == expected).count();
        assert_eq!(found, count, "{expected:?}: {look:?}");
    }
    assert_eq!(desk.write(&look, &[]).unwrap().files, ["a.txt"]);

    let many: Vec<String> = (0..=100).map(|n| format!("{value}-{n}")).collect();
    let many = serde_json::to_string(&many).unwrap();
    put(&home, "auth.json", many);
    assert!(login_values(&home.join("auth.json")).is_err());
}

/// 調べる量と覚える数は、中身しだいで増えない。調べきれなかったものは、目立たせる。
#[test]
fn what_could_not_be_searched_is_marked() {
    let desk = Desk::new(|_| {});
    let filler = "x\n".repeat(secrets::FILE_BYTES as usize / 2);
    desk.put("late.txt", format!("{filler}{}\n", token('a')));
    desk.put("early.txt", format!("{}\n{filler}", token('b')));
    let look = desk.look();
    let marks = Sort::Marked(vec![Mark::Unchecked, Mark::Big]);
    assert_eq!(sort(&look, "late.txt"), &marks);
    let secret = Stop::Secret("GitHub のトークン".into());
    assert_eq!(sort(&look, "early.txt"), &refused(secret));

    let read = |text: &str, quota: &mut Quota| Seen::read(text.as_bytes(), &[], quota).unwrap();
    let mut quota = Quota {
        bytes: 100,
        forms: 2,
    };
    let two = format!("{0}\n{0}\n", token('a'));
    let seen = read(&two, &mut quota);
    assert!(!seen.unchecked && seen.can_mask());
    assert_eq!((quota.bytes, quota.forms), (100 - two.len() as u64, 1));
    let seen = read(&two, &mut quota);
    assert!(seen.unchecked && !seen.can_mask() && seen.forms.is_empty());

    let mut quota = Quota {
        bytes: 1_000,
        forms: 1,
    };
    let seen = read(&format!("{} {}", token('a'), token('b')), &mut quota);
    assert!(seen.unchecked);
    assert_eq!((seen.forms.len(), quota.forms), (1, 0));
}

/// 調べきれなかったものの中の秘密を「なくなった」と数えて、ほかで増えた分と打ち消さない。
#[test]
fn a_secret_that_may_still_be_there_is_not_taken_as_gone() {
    let read = |text: &str| Seen::read(text.as_bytes(), &[], &mut Quota::default()).unwrap();
    let with = || read(&token('a'));
    let sorted = |unchecked: bool| {
        let was = Seen {
            unchecked,
            ..Seen::default()
        };
        let before = HashMap::from([("a".to_string(), with())]);
        let after = HashMap::from([("a".to_string(), was), ("b".to_string(), with())]);
        let file = |path: &str| Found {
            path: path.into(),
            kind: Kind::Socket,
        };
        let mut changes = compare("c".into(), vec![], vec![file("a"), file("b")]).changes;
        for change in &mut changes {
            change.sort = Sort::Plain;
        }
        sort_out(&mut changes, &before, &after, &HashSet::new());
        changes.remove(1).sort
    };
    let secret = "GitHub のトークン";
    assert_eq!(sorted(false), marked(Mark::Secret(secret.into())));
    assert_eq!(sorted(true), refused(Stop::Secret(secret.into())));
}

/// 移した先を取り込めないときに、元が消えるだけにならない。
#[test]
fn a_file_moved_out_of_reach_is_not_just_deleted() {
    let desk = Desk::new(|clone| {
        put(clone, "keep.md", "keep\n");
        put(clone, "gone.md", "gone\n");
    });
    fs::create_dir(desk.tree.join(".claude")).unwrap();
    fs::rename(desk.tree.join("keep.md"), desk.tree.join(".claude/keep.md")).unwrap();
    fs::remove_file(desk.tree.join("gone.md")).unwrap();
    let look = desk.look();
    assert_eq!(sort(&look, "keep.md"), &marked(Mark::Lost));
    assert_eq!(sort(&look, "gone.md"), &Sort::Plain);
}

/// 移した先を選ばないと取り込まれないときも、元が消えるだけにならない。
#[test]
fn a_file_moved_to_a_marked_place_is_not_just_deleted() {
    let desk = Desk::new(|clone| {
        put(clone, "tool.py", "tool\n");
        put(clone, "z.txt", "moved\n");
    });
    fs::create_dir(desk.tree.join("scripts")).unwrap();
    fs::rename(desk.tree.join("tool.py"), desk.tree.join("scripts/tool.py")).unwrap();
    // 移した先が、行の差分の上限で初めて目立つ。
    fs::rename(desk.tree.join("z.txt"), desk.tree.join("zz.txt")).unwrap();
    for n in 0..310 {
        desk.put(&format!("u{n:03}"), "x\n");
    }
    let look = desk.look();
    assert_eq!(sort(&look, "scripts/tool.py"), &marked(Mark::Runs));
    assert_eq!(sort(&look, "tool.py"), &marked(Mark::Lost));
    assert_eq!(sort(&look, "zz.txt"), &marked(Mark::Big));
    let Sort::Marked(marks) = sort(&look, "z.txt") else {
        panic!("z.txt");
    };
    assert!(marks.contains(&Mark::Lost));
}

/// 元の中身だけを調べきれなかったものも、目立たせる。行の差分は作れない。
#[test]
fn what_could_not_be_searched_before_is_marked() {
    // 覚える数を使い切る。
    let many: String = (0..10_000).map(|n| format!("ghp_{n:036}\n")).collect();
    let desk = Desk::new(|clone| {
        put(clone, "assets.txt", &many);
        put(
            clone,
            "src/x.rs",
            format!("// {}\nfn x() {{}}\n", token('a')),
        );
    });
    fs::remove_file(desk.tree.join("assets.txt")).unwrap();
    desk.put("src/x.rs", "fn x() { run() }\n");
    let look = desk.look();
    assert_eq!(sort(&look, "src/x.rs"), &marked(Mark::Unchecked));
    assert!(change(&look, "src/x.rs").lines.is_none());
}

/// 行を見せられないのに目立たないものは、残さない。
#[test]
fn a_change_without_lines_is_never_plain() {
    let file = Found {
        path: "a".into(),
        kind: Kind::Socket,
    };
    let mut changes = compare("c".into(), vec![], vec![file]).changes;
    changes[0].sort = Sort::Plain;
    text::mark_unshown(&mut changes);
    assert_eq!(changes[0].sort, marked(Mark::Big));
}

/// 大文字小文字だけが違う名前が並ぶと、区別しないディスクで片方が消え、次の写しも作れない。
#[test]
fn names_that_differ_only_in_case_are_refused() {
    let desk = Desk::new(|clone| {
        for path in ["README.md", "src/a", "src/b", "Old.md"] {
            put(clone, path, "1\n");
        }
    });
    desk.put("README.md", "2\n");
    desk.put("readme.md", "new\n");
    desk.put("Src/new", "new\n");
    desk.put("src/a", "2\n");
    fs::rename(desk.tree.join("Old.md"), desk.tree.join("old.md")).unwrap();
    desk.put("other.md", "new\n");
    let look = desk.look();
    for path in ["readme.md", "Src/new", "Old.md", "old.md"] {
        assert_eq!(sort(&look, path), &refused(Stop::SameButCase), "{path}");
    }
    for path in ["README.md", "src/a", "other.md"] {
        assert_eq!(sort(&look, path), &Sort::Plain, "{path}");
    }
}

#[test]
fn hidden_characters_do_not_reach_the_messages() {
    let error = failed(Path::new("a\u{202e}b"))(io::Error::other("x"));
    assert_eq!(error.to_string(), "a\\u{202e}b: x");
}

#[test]
fn lines_show_what_would_be_written() {
    let desk = Desk::new(|clone| {
        put(clone, "crlf.txt", "a\r\nb\r\n");
        put(clone, "end.txt", "a\nb");
        put(clone, "same.txt", "x\n");
        // `git` がまとまりの頭に入れる行。
        let far = "x\n".repeat(5);
        put(clone, "far.txt", format!("fn {}\n{far}1\n", token('a')));
    });
    desk.put("crlf.txt", "a\nb\r\n");
    desk.put("end.txt", "a\nb\n");
    desk.put("a.txt", "1\u{202e}\tx\u{1b}[2K\n");
    desk.put(
        "far.txt",
        fs::read_to_string(desk.tree.join("far.txt"))
            .unwrap()
            .replace("\n1\n", "\n2\n"),
    );
    executable(&desk.tree.join("same.txt"));
    desk.put("empty.txt", "");
    desk.put("名前\t.txt", "x\n");

    let look = desk.look();
    let shown = |path: &str| {
        let lines = change(&look, path).lines.clone().unwrap();
        let rows: Vec<(DiffLineKind, String, bool)> = lines
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| (line.kind, line.text.clone(), line.cr))
            .collect();
        (lines, rows)
    };
    use deck_api::DiffLineKind::{self, Added, Context, Removed};
    assert_eq!(
        shown("crlf.txt").1,
        [
            (Removed, "a".into(), true),
            (Added, "a".into(), false),
            (Context, "b".into(), true)
        ]
    );
    let (end, rows) = shown("end.txt");
    assert_eq!((end.open_end_before, end.open_end_after), (true, false));
    assert_eq!(rows.len(), 3);
    assert_eq!((end.additions, end.deletions), (1, 1));
    assert_eq!(shown("a.txt").1[1].1, "1\\u{202e}\tx\\u{1b}[2K");
    assert_eq!(shown("far.txt").0.hunks[0].header, "@@ -4,4 +4,4 @@");
    for path in ["same.txt", "empty.txt"] {
        assert_eq!(shown(path).0, Lines::default());
        assert_eq!(sort(&look, path), &Sort::Plain);
    }
    assert_eq!(shown("名前\t.txt").1, [(Added, "x".into(), false)]);
}

/// 行の全部は見せられない変更は、選んだときだけ取り込む。
#[test]
fn files_past_the_limits_are_marked() {
    let desk = Desk::new(|_| {});
    for n in 0..310 {
        desk.put(&format!("n{n:03}"), "x\n");
    }
    let look = desk.look();
    assert_eq!(sort(&look, "n299"), &Sort::Plain);
    assert_eq!(sort(&look, "n300"), &marked(Mark::Big));
    let desk = Desk::new(|_| {});
    for n in 0..12 {
        desk.put(&format!("n{n:02}"), "x\n".repeat(1_990));
    }
    let look = desk.look();
    assert_eq!(sort(&look, "n09"), &Sort::Plain);
    assert_eq!(sort(&look, "n10"), &marked(Mark::Big));
    assert_eq!(sort(&look, "n11"), &marked(Mark::Big));
}

/// 控えと合わない中身を、「元からあった」とも「見せたもの」とも扱わない。
#[test]
fn contents_that_do_not_match_the_record_are_not_used() {
    let desk = Desk::new(|_| {});
    desk.put("a.txt", "2\n");
    let look = desk.look();
    desk.put("a.txt", "3\n");
    let stash = Stash(desk.record().join(AFTER_DIR));
    assert!(stash.fill(&desk.tree, &look.seen.changes, &[]).is_err());

    let base = desk.record().join("base.json");
    let text = fs::read_to_string(&base).unwrap();
    fs::write(&base, text.replace(&hash("1\n"), &hash("0\n"))).unwrap();
    let error = desk.look_with(None).unwrap_err().to_string();
    assert!(error.contains("元の commit"), "{error}");
    // 調べ終わらなかった中身は、秘密が入っているかもしれないので残さない。
    assert_eq!(names(&desk.record().join(AFTER_DIR)), Vec::<String>::new());
}

fn many_changes() -> Desk {
    let desk = Desk::new(|clone| {
        put(clone, "tool", "true\n");
        put(clone, "dir/sub/gone.txt", "gone\n");
        put(clone, "dir/stay.txt", "x\n");
    });
    desk.put("a.txt", "2\n");
    desk.put("new/deep/run", "n\n");
    executable(&desk.tree.join("new/deep/run"));
    executable(&desk.tree.join("tool"));
    fs::remove_file(desk.tree.join("dir/sub/gone.txt")).unwrap();
    desk.put("Makefile", "all:\n");
    desk.put(".envrc", "x\n");
    desk.put(".claude/x", "y\n");
    desk
}

const WRITTEN: &str = "M a.txt\n D dir/sub/gone.txt\n M tool\n?? .envrc\n?? new/deep/run";

fn assert_written(desk: &Desk) {
    assert_eq!(desk.status(), WRITTEN);
    assert_eq!(fs::read(desk.worktree("a.txt")).unwrap(), b"2\n");
    let mode = |path: &str| fs::metadata(desk.worktree(path)).unwrap().mode() & 0o100;
    assert_eq!((mode("a.txt"), mode(".envrc")), (0, 0));
    assert_eq!((mode("tool"), mode("new/deep/run")), (0o100, 0o100));
    // 空になったフォルダは消し、ほかのものが残るフォルダは消さない。
    assert!(!desk.worktree("dir/sub").exists() && desk.worktree("dir/stay.txt").exists());
}

#[test]
fn what_was_shown_is_written() {
    let desk = many_changes();
    let look = desk.look();
    // 見せた後に写しが変わっても、書くものは変わらない。
    desk.put("a.txt", "evil\n");
    desk.put("late.txt", "x\n");
    let stale = Look {
        version: "0".repeat(64),
        ..look.clone()
    };
    assert!(matches!(desk.write(&stale, &[]), Err(ImportError::Stale)));
    for picked in [".claude/x", "a.txt", "late.txt"] {
        let refused = desk.write(&look, &[picked]);
        assert!(
            matches!(refused, Err(ImportError::NotOffered(_))),
            "{picked}"
        );
    }
    assert_eq!(desk.status(), "");
    assert_eq!(progress(&desk.place.copies, &id("s-1")).unwrap(), None);

    let import = desk.write(&look, &[".envrc"]).unwrap();
    assert_eq!(import.state, State::Done);
    assert_eq!(
        import.files,
        [
            ".envrc",
            "a.txt",
            "dir/sub/gone.txt",
            "new/deep/run",
            "tool"
        ]
    );
    assert_written(&desk);
    assert_eq!(
        progress(&desk.place.copies, &id("s-1")).unwrap(),
        Some(import.clone())
    );
    assert_eq!(unfinished(&desk.place.copies).unwrap().len(), 0);
    assert_eq!(desk.resume(), import);
    assert!(matches!(desk.write(&look, &[]), Err(ImportError::Started)));
    assert!(matches!(desk.look_with(None), Err(ImportError::Started)));
}

/// 変えるものが1つでも控えと違えば、どれも書かない。変えないものが違うのは、かまわない。
#[test]
fn a_worktree_that_changed_is_left_alone() {
    let outside = tempfile::tempdir().unwrap();
    type Edit<'a> = (&'a str, &'a dyn Fn(&Desk));
    let edits: &[Edit<'_>] = &[
        ("a.txt", &|desk| {
            put(&desk.place.worktree, "a.txt", "mine\n")
        }),
        ("a.txt", &|desk| put(&desk.place.worktree, "a.txt", "2\n")),
        ("a.txt", &|desk| executable(&desk.worktree("a.txt"))),
        ("a.txt", &|desk| {
            fs::remove_file(desk.worktree("a.txt")).unwrap()
        }),
        ("a.txt", &|desk| {
            fs::rename(desk.worktree("a.txt"), desk.worktree("b.txt")).unwrap();
            symlink("b.txt", desk.worktree("a.txt")).unwrap();
        }),
        ("dir/sub/gone.txt", &|desk| {
            put(&desk.place.worktree, "dir/sub/gone.txt", "mine\n");
        }),
        ("dir/sub/gone.txt", &|desk| {
            fs::remove_file(desk.worktree("dir/sub/gone.txt")).unwrap();
        }),
        ("new/deep/run", &|desk| {
            put(&desk.place.worktree, "new/deep/run", "n\n")
        }),
        ("new/deep/run", &|desk| {
            put(&desk.place.worktree, "new/deep", "x\n")
        }),
        ("new/deep/run", &|desk| {
            fs::create_dir_all(desk.worktree("new/deep/run")).unwrap();
        }),
        ("new/deep/run", &|desk| {
            symlink(outside.path(), desk.worktree("new")).unwrap();
        }),
        ("new/deep/run", &|desk| {
            symlink("/nowhere", desk.worktree("new")).unwrap();
        }),
    ];
    for (n, (path, edit)) in edits.iter().enumerate() {
        let desk = many_changes();
        let look = desk.look();
        edit(&desk);
        let before = desk.status();
        match desk.write(&look, &[".envrc"]) {
            Err(ImportError::Conflict(paths)) => assert_eq!(paths, [*path], "{n}"),
            other => panic!("{n}: {other:?}"),
        }
        assert_eq!(desk.status(), before, "{n}");
        assert_eq!(names(outside.path()), Vec::<String>::new(), "{n}");
        assert!(!desk.record().join("plan.json").exists(), "{n}");
    }

    let desk = many_changes();
    let look = desk.look();
    put(&desk.place.worktree, "dir/stay.txt", "mine\n");
    put(&desk.place.worktree, "Makefile", "mine\n");
    assert_eq!(desk.write(&look, &[".envrc"]).unwrap().state, State::Done);
    assert_eq!(fs::read(desk.worktree("Makefile")).unwrap(), b"mine\n");
}

/// 取っておいた中身か記録が変わっていたら、1つも書かない。
#[test]
fn contents_that_differ_from_what_was_shown_are_not_written() {
    let desk = many_changes();
    let look = desk.look();
    let kept = desk.record().join("after").join(hash("n\n"));
    for broken in [Some("evil\n"), None] {
        fs::remove_file(&kept).unwrap();
        match broken {
            Some(text) => fs::write(&kept, text).unwrap(),
            None => symlink(desk.record().join("base.json"), &kept).unwrap(),
        }
        let refused = desk.write(&look, &[]);
        assert!(matches!(&refused, Err(ImportError::Broken(path)) if path == "new/deep/run"));
        assert_eq!(desk.status(), "");
        assert!(!desk.worktree("new").exists());
        assert!(!desk.record().join("plan.json").exists());
    }
    let path = desk.record().join("look.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(&hash("2\n"), &hash("3\n"))).unwrap();
    assert!(matches!(
        desk.write(&look, &[]),
        Err(ImportError::Failed(_))
    ));
    fs::write(&path, text.replacen("\"version\":1", "\"version\":2", 1)).unwrap();
    let unknown = desk.write(&look, &[]);
    assert!(matches!(unknown, Err(ImportError::UnknownVersion(2))));
    assert_eq!(desk.status(), "");
}

/// 何個目まで書いて落ちても、続きから書いて同じ結果になる。
#[test]
fn an_import_that_was_cut_short_is_continued() {
    for written in 0..=5 {
        let desk = many_changes();
        let look = desk.look();
        let import = desk.write(&look, &[".envrc"]).unwrap();
        let version = &import.version[..12];
        desk.forget_the_end();
        let worktree = &desk.place.worktree;
        for (n, path) in import.files.iter().enumerate().skip(written) {
            let whole = fs::read(worktree.join(path)).ok();
            if whole.is_some() {
                fs::remove_file(worktree.join(path)).unwrap();
                // 名前を変える前に落ちた。中身は途中かもしれない。
                let folder = worktree.join(path);
                let temp = format!(".deck-import-{version}-{n}.tmp");
                fs::write(folder.parent().unwrap().join(temp), "").unwrap();
            }
            match path.as_str() {
                "a.txt" => put(worktree, path, "1\n"),
                "tool" => put(worktree, path, "true\n"),
                "dir/sub/gone.txt" => put(worktree, path, "gone\n"),
                _ => {}
            }
        }
        let left = unfinished(&desk.place.copies).unwrap();
        let [(session, Ok(found))] = left.as_slice() else {
            panic!("{written}: {left:?}");
        };
        assert_eq!((session, &found.state), (&id("s-1"), &State::Writing));
        assert_eq!(found.worktree, *worktree);
        assert_eq!(desk.resume(), import, "{written}");
        assert_written(&desk);
        assert_eq!(unfinished(&desk.place.copies).unwrap().len(), 0);
    }
}

/// 続ける前に作業フォルダが変わっていたら、何も足さずに止める。直せば続けられる。
#[test]
fn a_continued_import_stops_at_a_file_it_does_not_know() {
    let desk = many_changes();
    let look = desk.look();
    let done = desk.write(&look, &[".envrc"]).unwrap();
    desk.forget_the_end();
    let worktree = &desk.place.worktree;
    put(worktree, "a.txt", "mine\n");
    put(worktree, "tool", "true\n");
    fs::set_permissions(worktree.join("tool"), fs::Permissions::from_mode(0o644)).unwrap();
    let stopped = desk.resume();
    assert_eq!(
        stopped.state,
        State::Stopped(Halt::Changed(vec!["a.txt".into()]))
    );
    assert_eq!(
        progress(&desk.place.copies, &id("s-1")).unwrap(),
        Some(stopped)
    );
    // 利用者に任せたので、次の起動は触らない。
    assert_eq!(unfinished(&desk.place.copies).unwrap().len(), 0);
    assert_eq!(fs::read(worktree.join("a.txt")).unwrap(), b"mine\n");
    assert!(desk.status().lines().all(|line| !line.contains("tool")));

    put(worktree, "a.txt", "1\n");
    assert_eq!(desk.resume(), done);
    assert_written(&desk);
}

/// 続けられなくても、わけを残し、仮のファイルを残さない。
#[test]
fn a_continued_import_that_fails_says_why() {
    let desk = many_changes();
    let look = desk.look();
    desk.write(&look, &[".envrc"]).unwrap();
    desk.forget_the_end();
    put(&desk.place.worktree, "a.txt", "1\n");
    fs::remove_file(desk.worktree("new/deep/run")).unwrap();
    fs::remove_file(desk.record().join("after").join(hash("n\n"))).unwrap();
    let stopped = desk.resume();
    assert!(
        matches!(&stopped.state, State::Stopped(Halt::Failed(why)) if why.contains("new/deep/run"))
    );
    assert_eq!(fs::read(desk.worktree("a.txt")).unwrap(), b"1\n");
    assert!(!desk.status().contains(".tmp"));
}

/// `data_dir` ごと写した別の Deck は、元の作業フォルダに書かない。
#[test]
fn another_decks_plan_is_not_continued() {
    let desk = many_changes();
    let look = desk.look();
    desk.write(&look, &[".envrc"]).unwrap();
    desk.forget_the_end();
    put(&desk.place.worktree, "a.txt", "1\n");
    let other = desk.place.dir.path().join("other");
    fs::rename(desk.place.dir.path().join("data"), &other).unwrap();
    let copies = CodexCopies::new(&desk.place.dir.path().join("作業 %41+#"), &other);
    let resumed = resume(&copies, &id("s-1"));
    assert!(matches!(resumed, Err(ImportError::OtherDeck)));
    let left = unfinished(&copies).unwrap();
    assert!(matches!(left[..], [(_, Err(ImportError::OtherDeck))]));
    assert_eq!(fs::read(desk.worktree("a.txt")).unwrap(), b"1\n");
}
