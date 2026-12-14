//! 作業用の worktree ごとのポートと DB 名（#94）。
//!
//! 並列で作業する worktree が、開発用のサーバのポートや DB の名前でぶつからないように、worktree を
//! 用意したときに、ブランチ名からポートの帯と DB 名を決めて、worktree の git のフォルダ
//! （`.git/worktrees/<名前>`）の [`SLOT_FILE`] に書き残す。作業用のセッションには、[`Slot::env`] の
//! 環境変数（`DECK_PORT` など）で渡す。
//!
//! - **ポート:** `10000`〜`19999` を 10 ずつの帯（1000 帯）に分け、1つの worktree に1つの帯を渡す。
//!   `DECK_PORT` は帯の最初のポートで、`DECK_PORT`〜`DECK_PORT + 9` を使ってよい。帯は
//!   `<owner>/<リポジトリ名>:<ブランチ>` の FNV-1a（64 ビット）から決める。同じ PC のほかの worktree
//!   （設定にある clone すべての worktree）が記録した帯とぶつかれば、次の帯へずらす。
//! - **DB 名:** ブランチ名を英小文字・数字・`_` にして、同じ鍵の短いハッシュ（4 文字）を後ろに付ける。
//!   48 文字まで（PostgreSQL の識別子の上限 63 文字の内側）。数字で始まらない。
//!
//! 一度書いた記録は、worktree を外すまで変えない（ブランチを変えても、動いているサーバのポートを
//! 動かさない）。記録の前に作った worktree には、次に使うときに書く。記録はサービスの PC の
//! worktree だけに書く（別の端末の worktree のポートは、その端末のほかの worktree を見られないので
//! 決めない）。
//!
//! 似た仕組み：Worktrunk のテンプレートの `hash_port`（ブランチ名のハッシュから `10000`〜`19999`）と
//! `sanitize_db`（英小文字・数字・`_`、48 文字まで、3 文字のハッシュを付ける）、Conductor の
//! `CONDUCTOR_PORT`（作業場所ごとに 10 個のポート）。Worktrunk は Rust の `DefaultHasher` を使うので、
//! Rust の版が変わると値が変わりうる。ここでは版で変わらない FNV-1a を使い、ぶつかりを記録で避ける。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// ポートと DB 名を書き残す、worktree の git のフォルダの中のファイル。
pub const SLOT_FILE: &str = "deck-slot";

/// 渡すポートの最初。
pub const PORT_BASE: u16 = 10_000;
/// 1つの worktree に渡すポートの数。
pub const PORTS_PER_SLOT: u16 = 10;
/// 帯の数（`10000`〜`19999`）。
pub const SLOT_COUNT: u16 = 1_000;
/// DB 名の長さの上限。
pub const DB_NAME_MAX: usize = 48;

/// 作業用のセッションに渡す環境変数の名前。
pub const ENV_PORT: &str = "DECK_PORT";
pub const ENV_PORT_COUNT: &str = "DECK_PORT_COUNT";
pub const ENV_DB_NAME: &str = "DECK_DB_NAME";

/// 1つの worktree のポートの帯と DB 名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// 帯の最初のポート。`port`〜`port + PORTS_PER_SLOT - 1` を使ってよい。
    pub port: u16,
    pub db_name: String,
    /// コミットの前後のフックの shim のフォルダ（[`super::hooks::sync_commit_shims`]。worktree の git の
    /// フォルダの中）。Deck のコマンドを動かす shim があるときだけ。作業用のセッションの、この worktree
    /// の git の `core.hooksPath` をここへ向ける。
    pub hooks_path: Option<PathBuf>,
}

impl Slot {
    /// 作業用のセッションに足す環境変数。`hooks_path` があれば、この worktree の git の `core.hooksPath`
    /// をそこへ向ける `GIT_CONFIG_*`（[`hooks_path_env`]）も足す（サービスの環境に `GIT_CONFIG_COUNT`
    /// があれば、その続きの番号にする）。
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            (ENV_PORT.into(), self.port.to_string()),
            (ENV_PORT_COUNT.into(), PORTS_PER_SLOT.to_string()),
            (ENV_DB_NAME.into(), self.db_name.clone()),
        ];
        if let Some(env_add) = self.hooks_path.as_deref().and_then(|shims| {
            let git_dir = shims.parent()?;
            let include = git_dir.join(super::hooks::INCLUDE_FILE);
            let count = std::env::var("GIT_CONFIG_COUNT").ok();
            Some(hooks_path_env(
                git_dir.to_str()?,
                include.to_str()?,
                count.as_deref(),
            ))
        }) {
            env.extend(env_add);
        }
        env
    }

    fn to_file(&self) -> String {
        format!("port={}\ndb={}\n", self.port, self.db_name)
    }

    /// [`Slot::to_file`] の形を読む。範囲の外のポートや、使えない DB 名は読まない。
    fn parse(text: &str) -> Option<Slot> {
        let mut port = None;
        let mut db_name = None;
        for line in text.lines() {
            match line.split_once('=') {
                Some(("port", value)) => port = value.trim().parse::<u16>().ok(),
                Some(("db", value)) => db_name = Some(value.trim().to_string()),
                _ => {}
            }
        }
        let port = port.filter(|port| slot_index(*port).is_some())?;
        let db_name = db_name.filter(|name| is_db_name(name))?;
        Some(Slot {
            port,
            db_name,
            hooks_path: None,
        })
    }
}

/// git のフォルダが `git_dir` のときだけ、設定ファイル `include`（`core.hooksPath` を書いたもの）を読ませる
/// `GIT_CONFIG_*`（`includeIf.gitdir:`）。ほかのリポジトリの git には効かない。`count` は今の
/// `GIT_CONFIG_COUNT`（ほかの設定が渡っていれば、その続きの番号に足す。数でなければ 0 から）。
pub fn hooks_path_env(git_dir: &str, include: &str, count: Option<&str>) -> Vec<(String, String)> {
    let n: usize = count.and_then(|c| c.trim().parse().ok()).unwrap_or(0);
    // `gitdir:` の値はグロブなので、パスの中の記号はそのまま合わせる。
    let mut pattern = String::with_capacity(git_dir.len());
    for c in git_dir.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    vec![
        ("GIT_CONFIG_COUNT".into(), (n + 1).to_string()),
        (
            format!("GIT_CONFIG_KEY_{n}"),
            format!("includeIf.gitdir:{pattern}.path"),
        ),
        (format!("GIT_CONFIG_VALUE_{n}"), include.into()),
    ]
}

/// 鍵 `<owner>/<リポジトリ名>:<ブランチ>`。owner とリポジトリ名は大文字と小文字を区別しない。
pub fn slot_key(owner: &str, repo: &str, branch: &str) -> String {
    format!(
        "{}/{}:{branch}",
        owner.to_ascii_lowercase(),
        repo.to_ascii_lowercase()
    )
}

/// FNV-1a（64 ビット）。Rust の版やプラットフォームで変わらない。
fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn port_of_index(index: u16) -> u16 {
    PORT_BASE + index * PORTS_PER_SLOT
}

/// ポート `port` が帯の最初のポートなら、その帯の番号。
fn slot_index(port: u16) -> Option<u16> {
    let offset = port.checked_sub(PORT_BASE)?;
    (offset % PORTS_PER_SLOT == 0 && offset / PORTS_PER_SLOT < SLOT_COUNT)
        .then_some(offset / PORTS_PER_SLOT)
}

/// 鍵 `key` の帯。`taken`（ほかの worktree が使っている帯の最初のポート）とぶつかれば、次の帯へ
/// ずらす（最後の帯の次は最初の帯）。すべて使われていれば `None`。
pub fn pick_port(key: &str, taken: &BTreeSet<u16>) -> Option<u16> {
    let first = (fnv1a(key) % u64::from(SLOT_COUNT)) as u16;
    (0..SLOT_COUNT)
        .map(|step| port_of_index((first + step) % SLOT_COUNT))
        .find(|port| !taken.contains(port))
}

/// 鍵 `key`（ブランチは `branch`）の DB 名。英小文字・数字・`_` だけで、数字で始まらず、
/// [`DB_NAME_MAX`] 文字まで。ブランチ名を直した部分の後ろに、鍵の FNV-1a から作った 4 文字を付ける
/// （直すと同じになるブランチや、ほかのリポジトリの同じ名前のブランチと分けるため）。
pub fn db_name(key: &str, branch: &str) -> String {
    let mut base = String::with_capacity(branch.len());
    for c in branch.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('_') {
            base.push('_');
        }
    }
    if base.is_empty() || base.starts_with(|c: char| c.is_ascii_digit()) {
        base.insert_str(0, "deck_");
    }
    let suffix = short_hash(key);
    base.truncate(DB_NAME_MAX - suffix.len() - 1);
    let base = base.trim_end_matches('_');
    format!("{base}_{suffix}")
}

fn short_hash(key: &str) -> String {
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut hash = fnv1a(key);
    (0..4)
        .map(|_| {
            let c = CHARS[(hash % 36) as usize] as char;
            hash /= 36;
            c
        })
        .collect()
}

fn is_db_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= DB_NAME_MAX
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// worktree の作業フォルダ `cwd` に書き残した帯と DB 名。記録がないか、読めないときは `None`。
/// コミットのフックの shim があれば、その向け先も入れる。
pub fn slot_of(cwd: &Path) -> Option<Slot> {
    let git_dir = deck_agent::git_dir(cwd)?;
    let mut slot = Slot::parse(&fs::read_to_string(git_dir.join(SLOT_FILE)).ok()?)?;
    slot.hooks_path = super::hooks::active_shim_dir(&git_dir);
    Some(slot)
}

/// `path`（clone か、その worktree。サービスの PC のパス）の共通の git のフォルダ。worktree の git の
/// フォルダなら、共通の git のフォルダは `commondir` に書いてある。
pub(super) fn common_git_dir(path: &Path) -> Option<PathBuf> {
    let git_dir = deck_agent::git_dir(path)?;
    Some(match fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => {
            let dir = PathBuf::from(text.trim());
            if dir.is_absolute() {
                dir
            } else {
                git_dir.join(dir)
            }
        }
        Err(_) => git_dir,
    })
}

/// clone `repo` の worktree の git のフォルダが並ぶ場所（`<共通の git のフォルダ>/worktrees`）。
fn worktrees_dir(repo: &Path) -> Option<PathBuf> {
    Some(common_git_dir(repo)?.join("worktrees"))
}

/// clone `repos` の worktree が記録した帯の最初のポート。`except`（今決めている worktree の git の
/// フォルダ）は数えない。
fn taken_ports<'a>(repos: impl Iterator<Item = &'a Path>, except: &Path) -> BTreeSet<u16> {
    let except = fs::canonicalize(except).unwrap_or_else(|_| except.to_path_buf());
    let mut taken = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for dir in repos.filter_map(worktrees_dir) {
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == except {
                continue;
            }
            let slot = fs::read_to_string(path.join(SLOT_FILE))
                .ok()
                .and_then(|text| Slot::parse(&text));
            if let Some(slot) = slot {
                taken.insert(slot.port);
            }
        }
    }
    taken
}

/// サービスの PC の worktree `path`（clone は `repos`、鍵は [`slot_key`]）に帯と DB 名を記録する。
/// すでに記録があれば、そのまま返す。書けないとき、帯が残っていないときは `None`（作業フォルダは
/// 使う。セッションには環境変数を足さない）。
pub fn ensure_slot<'a>(
    path: &Path,
    key: &str,
    branch: &str,
    repos: impl Iterator<Item = &'a Path>,
) -> Option<Slot> {
    let git_dir = deck_agent::git_dir(path)?;
    let file = git_dir.join(SLOT_FILE);
    if let Some(slot) = fs::read_to_string(&file)
        .ok()
        .and_then(|text| Slot::parse(&text))
    {
        return Some(slot);
    }
    let taken = taken_ports(repos, &git_dir);
    let Some(port) = pick_port(key, &taken) else {
        eprintln!("deck-service: {key} に渡すポートの帯が残っていない");
        return None;
    };
    let slot = Slot {
        port,
        db_name: db_name(key, branch),
        hooks_path: None,
    };
    if let Err(error) = fs::write(&file, slot.to_file()) {
        eprintln!(
            "deck-service: {} にポートと DB 名を記録できない: {error}",
            file.display()
        );
        return None;
    }
    Some(slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT_FIXED: u16 = 16_300;

    #[test]
    fn fnv1a_matches_the_published_values() {
        // FNV の公式の試験の値（版で変わらないことの確かめ）。
        assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a("foobar"), 0x85944171f73967e8);
    }

    #[test]
    fn port_is_stable_and_in_range() {
        let key = slot_key("SoraIroDesk", "ProjectDeck", "feature/port-slots");
        assert_eq!(key, "sorairodesk/projectdeck:feature/port-slots");
        let port = pick_port(&key, &BTreeSet::new()).unwrap();
        assert!((10_000..20_000).contains(&port));
        assert_eq!(port % PORTS_PER_SLOT, 0);
        // 固定の値（ハッシュを変えると、記録のない worktree の値が変わるので気づけるように）。
        assert_eq!(port, PORT_FIXED);
    }

    #[test]
    fn pick_port_moves_past_taken_slots_and_wraps() {
        let key = "o/r:feature/a";
        let first = pick_port(key, &BTreeSet::new()).unwrap();
        let taken: BTreeSet<u16> = [first].into();
        let next = pick_port(key, &taken).unwrap();
        let expected = if first == 19_990 { 10_000 } else { first + 10 };
        assert_eq!(next, expected);

        let all: BTreeSet<u16> = (0..SLOT_COUNT).map(port_of_index).collect();
        assert_eq!(pick_port(key, &all), None);
    }

    #[test]
    fn db_names_are_safe_identifiers() {
        let key = slot_key("o", "r", "feature/Port-Slots");
        let name = db_name(&key, "feature/Port-Slots");
        assert!(name.starts_with("feature_port_slots_"), "{name}");
        assert!(is_db_name(&name), "{name}");

        // 数字で始まるブランチ、記号だけのブランチ。
        assert!(db_name("o/r:1-fix", "1-fix").starts_with("deck_1_fix_"));
        assert!(db_name("o/r:///", "///").starts_with("deck_"));
        assert!(is_db_name(&db_name("o/r:///", "///")));

        // 長いブランチは切る。
        let long = "a".repeat(200);
        let name = db_name(&format!("o/r:{long}"), &long);
        assert_eq!(name.len(), DB_NAME_MAX);
        assert!(is_db_name(&name));

        // 直すと同じになるブランチも、ほかのリポジトリの同じブランチも、名前が分かれる。
        assert_ne!(db_name("o/r:a-b", "a-b"), db_name("o/r:a_b", "a_b"));
        assert_ne!(db_name("o/r:a", "a"), db_name("o/s:a", "a"));
    }

    #[test]
    fn slot_file_round_trips_and_rejects_bad_values() {
        let slot = Slot {
            port: 12_340,
            db_name: "feature_a_x1y2".into(),
            hooks_path: None,
        };
        assert_eq!(Slot::parse(&slot.to_file()), Some(slot.clone()));
        assert_eq!(Slot::parse("port=12345\ndb=a\n"), None, "帯の途中");
        assert_eq!(Slot::parse("port=20000\ndb=a\n"), None, "範囲の外");
        assert_eq!(
            Slot::parse("port=12340\ndb=A;drop\n"),
            None,
            "使えない DB 名"
        );
        assert_eq!(
            slot.env(),
            vec![
                ("DECK_PORT".to_string(), "12340".to_string()),
                ("DECK_PORT_COUNT".to_string(), "10".to_string()),
                ("DECK_DB_NAME".to_string(), "feature_a_x1y2".to_string()),
            ]
        );
    }

    #[test]
    fn hooks_path_env_continues_the_numbering() {
        assert_eq!(
            hooks_path_env("/g/wt", "/g/wt/inc", None),
            vec![
                ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
                (
                    "GIT_CONFIG_KEY_0".to_string(),
                    "includeIf.gitdir:/g/wt.path".to_string()
                ),
                ("GIT_CONFIG_VALUE_0".to_string(), "/g/wt/inc".to_string()),
            ]
        );
        let env = hooks_path_env("/g/w*t[1]", "/i", Some("2"));
        assert_eq!(env[0], ("GIT_CONFIG_COUNT".into(), "3".into()));
        assert_eq!(
            env[1],
            (
                "GIT_CONFIG_KEY_2".into(),
                r"includeIf.gitdir:/g/w\*t\[1].path".into()
            )
        );
        assert_eq!(env[2].0, "GIT_CONFIG_VALUE_2");
        assert_eq!(
            hooks_path_env("/g", "/i", Some("x"))[1].0,
            "GIT_CONFIG_KEY_0"
        );
    }
}
