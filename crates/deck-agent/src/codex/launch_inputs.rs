//! Codex が従う設定の、起動の前の検査（#90 設計 v2.9l 10.2）。
//!
//! どこか1つの層に確認なしの許可があると、判断待ちが出ないままコマンドが動く。置いてよいと分かっているもの
//! のほかは断り、調べられないものも「ない」とは扱わない。

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::binary::{hex, open_regular};
use crate::ApprovalPolicy;

/// `CODEX_HOME` と `/etc/codex` の、それぞれの上限。起動のロックの中でも読むので、長くならないようにする。
const MAX_ITEMS: usize = 1000;
const MAX_BYTES: u64 = 1024 * 1024;

/// git の印のファイル（`.git`・`commondir`）の上限。中身は道のり1つ。
const MAX_GIT_BYTES: u64 = 8 * 1024;

/// `HOME` と企画に、あれば断る名前。
pub const FORBIDDEN: [&str; 2] = [".codex", ".agents"];

/// 層そのもの（フォルダの一番上）を指す名前。
const ROOT: &str = ".";

/// 固定して確かめた版。版ごとに、実行ファイルの中身と、置いてよいもの、決める値を持つ。
#[derive(Debug, Clone, Copy)]
pub struct KnownVersion {
    pub version: &'static str,
    /// 実行ファイルの SHA-256（小文字の16進）。
    pub sha256: &'static str,
    /// `CODEX_HOME` の一番上に置いてよい名前。
    pub codex_home: &'static [(&'static str, HomeItem)],
    /// `config.toml` に全部書く値。書かない項目には、下の層の値が入る。
    pub settings: &'static [(&'static str, Setting)],
    /// 値を比べなくてよい項目。
    pub ignored: &'static [&'static str],
    pub approvals: Approvals,
}

/// コマンドの権限の決め方。
#[derive(Debug, Clone, Copy)]
pub enum Approvals {
    /// 確認を使い、`thread/start` で sandbox を渡す。試験の仮の版だけで、[`KNOWN_VERSIONS`] には置かない。
    Asked,
    /// 確認を使わず（`never`）、権限の型だけで縛る。
    Never(PermissionProfile),
}

/// 権限の型の書き方と、効いているかの見方。項目の名前と形は、版の行を足すときに実物で確かめて埋める。
#[derive(Debug, Clone, Copy)]
pub struct PermissionProfile {
    /// 使う型を選ぶ項目と、型の名前。
    pub select: (&'static str, &'static str),
    /// 広げる元の型。
    pub extends: (&'static str, &'static str),
    /// コマンドの通信を切る項目と値。
    pub network: (&'static str, Setting),
    /// 道のりごとの表と、読み書きとも断る値。`CODEX_HOME` と `HOME` を書く。
    pub deny: (&'static str, Setting),
    /// thread の応答で、効いている型が分かる場所（JSON Pointer）と値。空なら、確かめられないので使えない。
    pub active: &'static [(&'static str, Setting)],
}

impl PermissionProfile {
    /// `config.toml` に書く項目。道のりは、項目の名前とは別に返す。
    pub(super) fn settings<'a>(
        &self,
        private: [&'a str; 2],
    ) -> Vec<(&'static str, Option<&'a str>, Setting)> {
        let text = |(key, value)| (key, None, Setting::Text(value));
        let mut all = vec![
            text(("approval_policy", "never")),
            text(self.select),
            text(self.extends),
            (self.network.0, None, self.network.1),
        ];
        all.extend(private.map(|dir| (self.deny.0, Some(dir), self.deny.1)));
        all
    }
}

impl KnownVersion {
    pub(super) fn profile(&self) -> Option<&PermissionProfile> {
        match &self.approvals {
            Approvals::Asked => None,
            Approvals::Never(profile) => Some(profile),
        }
    }

    pub(super) fn approval_policy(&self) -> ApprovalPolicy {
        match self.approvals {
            Approvals::Asked => ApprovalPolicy::OnRequest,
            Approvals::Never(_) => ApprovalPolicy::Never,
        }
    }

    /// 起こした Codex の権限の上限。予約の記録に残す。
    pub fn permission_limit(&self) -> Value {
        match self.profile() {
            None => json!({ "approval_policy": "on-request", "sandbox": "read-only" }),
            Some(profile) => json!({
                "approval_policy": "never",
                "permissions": {
                    "extends": profile.extends.1,
                    "network": false,
                    "deny": ["CODEX_HOME", "HOME"],
                },
            }),
        }
    }
}

/// 使ってよい版。固定した版での確認（段3）が済むまで空で、どの実行ファイルも通らない。足すのは、その版で
/// [`super::REQUIRED_CAPABILITIES`] の全部を確かめた後だけ。
pub const KNOWN_VERSIONS: &[KnownVersion] = &[];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeItem {
    /// 設定。フォルダなら中も全部、中身を比べる。
    Settings,
    /// 認証と、Codex が作る履歴・記録。動くたびに変わるので、中を読まない。
    Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Bool(bool),
    Text(&'static str),
    EmptyArray,
    EmptyTable,
}

impl Setting {
    pub(super) fn json(self) -> Value {
        match self {
            Self::Bool(value) => json!(value),
            Self::Text(text) => json!(text),
            Self::EmptyArray => json!([]),
            Self::EmptyTable => json!({}),
        }
    }

    fn toml(self) -> String {
        match self {
            Self::Bool(value) => value.to_string(),
            Self::Text(text) => quote(text),
            Self::EmptyArray => "[]".to_string(),
            Self::EmptyTable => "{}".to_string(),
        }
    }
}

/// 調べる場所。
#[derive(Debug, Clone)]
pub struct InputDirs {
    pub codex_home: PathBuf,
    pub home: PathBuf,
    pub etc_codex: PathBuf,
    /// `/etc/codex` に期待する中身のハッシュ（`digest` で、この層だけを数えたもの）。
    pub etc_codex_sha256: Option<String>,
}

impl InputDirs {
    /// コマンドに見せないフォルダ（`CODEX_HOME` と `HOME`）。UTF-8 で書けないか、模様と読まれ得る文字があれば `None`。
    ///
    /// 権限の型の道のりには模様（`**/*.env`）も書ける。字のとおりに読むかは実物で確かめていないので、使わない。
    pub(super) fn private(&self) -> Option<[&str; 2]> {
        let dirs = [self.codex_home.to_str()?, self.home.to_str()?];
        let odd = ['*', '?', '[', ']', '{', '}', '!', '\\'];
        (!dirs.iter().any(|dir| dir.contains(odd))).then_some(dirs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InputLayer {
    CodexHome,
    Home,
    /// git の一番上から作業フォルダまで。
    Project,
    /// リンクした worktree の、本体の作業フォルダの同じ位置。
    MainWorktree,
    EtcCodex,
}

/// 層と、その層の一番上からの名前。
pub type InputName = (InputLayer, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputContent {
    Dir,
    /// 中身の SHA-256。
    File(String),
    /// [`HomeItem::Record`]。
    Record,
}

/// 断る理由。中身もハッシュも入れない。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct InputRefusal {
    pub layer: InputLayer,
    pub name: String,
    pub reason: InputRefusalReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InputRefusalReason {
    /// 置いてよいと分かっていない。
    NotAllowed,
    Symlink,
    /// 期待した種類（通常のファイルかフォルダ）でない。
    WrongKind,
    /// あるはずのものがない場合と、調べられない場合。
    Unreadable,
    /// 項目の数か、中身の合計が上限を超えた。
    TooLarge,
    /// 期待するハッシュと違う。
    Mismatch,
}

/// 検査の結果。`refusals` が空のときだけ起こしてよい。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchInputs {
    pub entries: BTreeMap<InputName, InputContent>,
    pub refusals: BTreeSet<InputRefusal>,
    /// 全体のハッシュ。[`InputContent::Record`] は、有無も含めない。断ったときは途中までの値で、使わない。
    pub sha256: String,
}

impl LaunchInputs {
    /// `CODEX_HOME` の `config.toml` の中身が `config` と同じか。
    pub fn has_config(&self, config: &str) -> bool {
        let found = (InputLayer::CodexHome, "config.toml".to_string());
        let sha256 = hex(&Sha256::digest(config));
        self.entries.get(&found) == Some(&InputContent::File(sha256))
    }

    /// 前の結果と違う層と名前。Codex が動くと増える [`InputContent::Record`] は比べない。
    ///
    /// 両方で同じように断られているものは出ないので、[`Self::refusals`] は別に見る。
    pub fn changed_from(&self, before: &Self) -> BTreeSet<InputName> {
        let settled = |inputs: &Self, name| {
            let content = inputs.entries.get(name)?;
            (*content != InputContent::Record).then(|| content.clone())
        };
        let names = self.entries.keys().chain(before.entries.keys());
        let entries = names.filter(|name| settled(self, name) != settled(before, name));
        let refusals = self.refusals.symmetric_difference(&before.refusals);
        entries
            .cloned()
            .chain(refusals.map(|refusal| (refusal.layer, refusal.name.clone())))
            .collect()
    }
}

/// 起動の入力を全部調べる。`cwd` は作業フォルダ。
pub fn inspect_launch_inputs(known: &KnownVersion, dirs: &InputDirs, cwd: &Path) -> LaunchInputs {
    let mut scan = Scan::default();
    let layers = [
        (
            InputLayer::CodexHome,
            scan.tree(InputLayer::CodexHome, &dirs.codex_home, Some(known)),
        ),
        (InputLayer::Home, scan.home(&dirs.home)),
        (InputLayer::Project, scan.project(cwd)),
        (InputLayer::EtcCodex, scan.etc_codex(dirs)),
    ];
    for (layer, result) in layers {
        if let Err((name, reason)) = result {
            scan.refuse(layer, name, reason);
        }
    }
    let Scan { entries, refusals } = scan;
    let sha256 = digest(&entries, None);
    LaunchInputs {
        entries,
        refusals,
        sha256,
    }
}

/// `config.toml` の中身。`cwds` は、UTF-8 で書ける絶対パスの作業フォルダ。権限の型に `dirs` を書けなければ
/// `None`。
///
/// 作業フォルダの順番と重なりで中身が変わらないようにする（同じ表が2つあると、TOML として読めない）。
pub fn render_config(known: &KnownVersion, dirs: &InputDirs, cwds: &[&str]) -> Option<String> {
    let mut out = String::new();
    for (key, setting) in known.settings {
        out += &format!("{key} = {}\n", setting.toml());
    }
    if let Some(profile) = known.profile() {
        for (key, dir, setting) in profile.settings(dirs.private()?) {
            let dir = dir.map(|dir| format!(".{}", quote(dir)));
            out += &format!("{key}{} = {}\n", dir.unwrap_or_default(), setting.toml());
        }
    }
    for cwd in cwds.iter().collect::<BTreeSet<_>>() {
        out += &format!("\n[projects.{}]\ntrust_level = \"untrusted\"\n", quote(cwd));
    }
    Some(out)
}

/// TOML の基本文字列。
fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => out += &format!("\\u{:04X}", u32::from(c)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 層の途中でやめる理由。
type Stop = (String, InputRefusalReason);

#[derive(Default)]
struct Scan {
    entries: BTreeMap<InputName, InputContent>,
    refusals: BTreeSet<InputRefusal>,
}

impl Scan {
    fn refuse(&mut self, layer: InputLayer, name: String, reason: InputRefusalReason) {
        self.refusals.insert(InputRefusal {
            layer,
            name,
            reason,
        });
    }

    /// フォルダの中を全部調べる。`known` があれば、一番上の名前を [`KnownVersion::codex_home`] に限る。
    fn tree(
        &mut self,
        layer: InputLayer,
        root: &Path,
        known: Option<&KnownVersion>,
    ) -> Result<(), Stop> {
        use InputRefusalReason as R;
        require_dir(root)?;
        let (mut items, mut bytes) = (MAX_ITEMS, MAX_BYTES);
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            let unreadable = |_| (or_root(&dir), R::Unreadable);
            for item in fs::read_dir(root.join(&dir)).map_err(unreadable)? {
                let item = item.map_err(unreadable)?;
                items = items.checked_sub(1).ok_or((ROOT.into(), R::TooLarge))?;
                let file_name = item.file_name();
                let name = match dir.as_str() {
                    "" => file_name.to_string_lossy().into_owned(),
                    dir => format!("{dir}/{}", file_name.to_string_lossy()),
                };
                let kind = match known.filter(|_| dir.is_empty()) {
                    None => Some(HomeItem::Settings),
                    Some(known) => {
                        let mut allowed = known.codex_home.iter();
                        allowed
                            .find(|(allowed, _)| *allowed == file_name)
                            .map(|(_, kind)| *kind)
                    }
                };
                // UTF-8 でない名前は、別の名前と見分けられない形になるので、置いてよいものにしない。
                let Some(kind) = kind.filter(|_| file_name.to_str().is_some()) else {
                    self.refuse(layer, name, R::NotAllowed);
                    continue;
                };
                let content = match item.file_type() {
                    Err(_) => Err(R::Unreadable),
                    Ok(kind) if kind.is_symlink() => Err(R::Symlink),
                    Ok(kind) if !kind.is_file() && !kind.is_dir() => Err(R::WrongKind),
                    Ok(_) if kind == HomeItem::Record => Ok(InputContent::Record),
                    Ok(kind) if kind.is_dir() => {
                        dirs.push(name.clone());
                        Ok(InputContent::Dir)
                    }
                    Ok(_) => read_limited(&item.path(), bytes).map(|text| {
                        bytes -= text.len() as u64;
                        InputContent::File(hex(&Sha256::digest(&text)))
                    }),
                };
                match content {
                    Ok(content) => {
                        self.entries.insert((layer, name), content);
                    }
                    // 続けると、残りのファイルも1つずつ上限まで読んでしまう。
                    Err(R::TooLarge) => return Err((name, R::TooLarge)),
                    Err(reason) => self.refuse(layer, name, reason),
                }
            }
        }
        Ok(())
    }

    fn home(&mut self, home: &Path) -> Result<(), Stop> {
        // 一覧では縛らない。git の設定などを、管理者が置く。
        require_dir(home)?;
        self.forbidden(InputLayer::Home, home, Path::new(""));
        Ok(())
    }

    /// `/etc/codex` は、フォルダがないか、期待するハッシュと同じときだけ通す。
    fn etc_codex(&mut self, dirs: &InputDirs) -> Result<(), Stop> {
        const LAYER: InputLayer = InputLayer::EtcCodex;
        if is_absent(&fs::symlink_metadata(&dirs.etc_codex)) {
            return Ok(());
        }
        self.tree(LAYER, &dirs.etc_codex, None)?;
        self.entries
            .insert((LAYER, ROOT.to_string()), InputContent::Dir);
        if dirs.etc_codex_sha256 != Some(digest(&self.entries, Some(LAYER))) {
            return Err((ROOT.into(), InputRefusalReason::Mismatch));
        }
        Ok(())
    }

    fn project(&mut self, cwd: &Path) -> Result<(), Stop> {
        let unreadable = |_| (ROOT.to_string(), InputRefusalReason::Unreadable);
        // `..` は、リンクを解いてから戻るか、文字の上で消すかで、別のフォルダを指す。
        if !cwd.is_absolute() || cwd.components().any(|part| part == Component::ParentDir) {
            return Err((ROOT.into(), InputRefusalReason::WrongKind));
        }
        let real = fs::canonicalize(cwd).map_err(unreadable)?;
        require_dir(&real)?;
        // Codex が、渡した道のりとリンクを解いた道のりのどちらで上へたどるかは分からないので、両方を見る。
        for start in BTreeSet::from([cwd, &real]) {
            let (top, main) = git_top(start)?;
            let inside = start.strip_prefix(top).unwrap_or(Path::new(""));
            for dir in inside.ancestors() {
                self.forbidden(InputLayer::Project, top, dir);
                if let Some(main) = &main {
                    self.forbidden(InputLayer::MainWorktree, main, dir);
                }
            }
        }
        Ok(())
    }

    /// `root` の下の `dir` に、置いてはいけない名前がないかを見る。
    fn forbidden(&mut self, layer: InputLayer, root: &Path, dir: &Path) {
        for name in FORBIDDEN {
            let found = fs::symlink_metadata(root.join(dir).join(name));
            if is_absent(&found) {
                continue;
            }
            let reason = match found {
                Ok(_) => InputRefusalReason::NotAllowed,
                Err(_) => InputRefusalReason::Unreadable,
            };
            let name = dir.join(name).to_string_lossy().into_owned();
            self.refuse(layer, name, reason);
        }
    }
}

fn or_root(name: &str) -> String {
    if name.is_empty() { ROOT } else { name }.to_string()
}

/// ないと言い切れるか。権限がないなど、ほかの失敗は「ない」にしない。
fn is_absent(found: &io::Result<fs::Metadata>) -> bool {
    matches!(found, Err(error)
        if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory))
}

fn require_dir(path: &Path) -> Result<(), Stop> {
    let reason = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(meta) if meta.is_symlink() => InputRefusalReason::Symlink,
        Ok(_) => InputRefusalReason::WrongKind,
        Err(_) => InputRefusalReason::Unreadable,
    };
    Err((ROOT.into(), reason))
}

/// `limit` を超えると分かった所で、読むのをやめる。
fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, InputRefusalReason> {
    use InputRefusalReason as R;
    let (file, _) = open_regular(path)
        .map_err(|_| R::Unreadable)?
        .ok_or(R::WrongKind)?;
    let mut text = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut text)
        .map_err(|_| R::Unreadable)?;
    if text.len() as u64 > limit {
        return Err(R::TooLarge);
    }
    Ok(text)
}

/// `start` から上へたどった、git の一番上と、リンクした worktree なら本体の作業フォルダ。
/// `.git` がなければ、`/` までの全部を企画として見る。
fn git_top(start: &Path) -> Result<(&Path, Option<PathBuf>), Stop> {
    let stop = |reason| (".git".to_string(), reason);
    let unreadable = |_| stop(InputRefusalReason::Unreadable);
    let mut top = start;
    for dir in start.ancestors() {
        top = dir;
        let dot_git = dir.join(".git");
        let found = fs::symlink_metadata(&dot_git);
        if is_absent(&found) {
            continue;
        }
        let git_dir = if found.map_err(unreadable)?.is_dir() {
            dot_git
        } else {
            let text = read_limited(&dot_git, MAX_GIT_BYTES).map_err(stop)?;
            let target = text
                .strip_prefix(b"gitdir: ")
                .ok_or(stop(InputRefusalReason::Unreadable))?;
            dir.join(line(target))
        };
        // 中身のない `.git` では、git はさらに上へたどる。一番上が決まらないので断る。
        fs::metadata(git_dir.join("HEAD")).map_err(unreadable)?;
        let pointer = git_dir.join("commondir");
        if is_absent(&fs::symlink_metadata(&pointer)) {
            // リンクした worktree の印があるのに本体を指すものがなければ、壊れている。
            if !is_absent(&fs::symlink_metadata(git_dir.join("gitdir"))) {
                return Err(stop(InputRefusalReason::Unreadable));
            }
            return Ok((dir, None));
        }
        let common = read_limited(&pointer, MAX_GIT_BYTES).map_err(stop)?;
        let common = fs::canonicalize(git_dir.join(line(&common))).map_err(unreadable)?;
        // 本体が bare や submodule だと、作業フォルダの場所がここからは分からない。git のフォルダを離して置いた
        // もの（`--separate-git-dir`）は、git と同じく、そのフォルダの親を本体とみなす。
        return match common.parent() {
            Some(main) if common.ends_with(".git") => Ok((dir, Some(main.to_path_buf()))),
            _ => Err(stop(InputRefusalReason::WrongKind)),
        };
    }
    Ok((top, None))
}

/// 末尾の改行を除いた道のり。
fn line(text: &[u8]) -> &Path {
    let end = text.iter().rposition(|b| !matches!(b, b'\n' | b'\r'));
    Path::new(OsStr::from_bytes(&text[..end.map_or(0, |end| end + 1)]))
}

/// [`InputContent::Record`] を除いたハッシュ。`only` があれば、その層だけ。
fn digest(entries: &BTreeMap<InputName, InputContent>, only: Option<InputLayer>) -> String {
    let mut hasher = Sha256::new();
    let mut field = |text: &str| {
        hasher.update((text.len() as u64).to_le_bytes());
        hasher.update(text);
    };
    for ((layer, name), content) in entries {
        let (kind, content) = match content {
            InputContent::Record => continue,
            InputContent::Dir => ("dir", ""),
            InputContent::File(sha256) => ("file", sha256.as_str()),
        };
        if only.is_some_and(|only| only != *layer) {
            continue;
        }
        let layer = match layer {
            InputLayer::CodexHome => "codex_home",
            InputLayer::Home => "home",
            InputLayer::Project => "project",
            InputLayer::MainWorktree => "main_worktree",
            InputLayer::EtcCodex => "etc_codex",
        };
        for text in [layer, name, kind, content] {
            field(text);
        }
    }
    hex(&hasher.finalize())
}

#[cfg(test)]
pub(super) mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use InputLayer as L;
    use InputRefusalReason as R;

    use super::super::binary::tests::{as_plain_user, mkfifo};
    use super::*;
    use crate::testing::TempDir;

    /// 仮の版。名前と値は、固定した版で確かめたものではない。
    pub(in super::super) const KNOWN: KnownVersion = KnownVersion {
        version: "9.9.9",
        sha256: "",
        codex_home: &[
            ("config.toml", HomeItem::Settings),
            ("managed", HomeItem::Settings),
            ("auth.json", HomeItem::Record),
            ("history.jsonl", HomeItem::Record),
            ("sessions", HomeItem::Record),
        ],
        settings: &[
            ("approval_policy", Setting::Text("on-request")),
            ("features.hooks", Setting::Bool(false)),
            ("notify", Setting::EmptyArray),
            ("mcp_servers", Setting::EmptyTable),
        ],
        ignored: &["features.unified_exec"],
        approvals: Approvals::Asked,
    };

    /// 確認を使わない、仮の版。
    pub(in super::super) const NEVER: KnownVersion = KnownVersion {
        settings: &[("features.hooks", Setting::Bool(false))],
        approvals: Approvals::Never(PermissionProfile {
            select: ("default_permissions", "deck"),
            extends: ("permissions.deck.extends", ":workspace"),
            network: ("permissions.deck.network.enabled", Setting::Bool(false)),
            deny: ("permissions.deck.filesystem", Setting::Text("deny")),
            active: &[("/activePermissionProfile/id", Setting::Text("deck"))],
        }),
        ..KNOWN
    };

    /// 起こしてよい形の一式。作業フォルダは `repo/a/b`。
    struct Setup {
        root: PathBuf,
        dirs: InputDirs,
        cwd: PathBuf,
        _dir: TempDir,
    }

    impl Setup {
        fn new() -> Self {
            let dir = TempDir::new();
            let root = dir.path().canonicalize().unwrap();
            let setup = Self {
                dirs: InputDirs {
                    codex_home: root.join("codex-home"),
                    home: root.join("home"),
                    etc_codex: root.join("etc/codex"),
                    etc_codex_sha256: None,
                },
                cwd: root.join("repo/a/b"),
                root,
                _dir: dir,
            };
            setup.put("repo/.git/HEAD", "ref: refs/heads/main\n");
            setup.put("repo/a/b/main.rs", "");
            setup.put("codex-home/config.toml", "secret = 1\n");
            setup.put("codex-home/auth.json", "token");
            setup.put("codex-home/sessions/2026/one.jsonl", "talk");
            setup.put("home/.gitconfig", "[user]\n");
            setup.put("home/.cache/thing", "");
            setup.put("etc/hosts", "");
            setup
        }

        /// 上のフォルダも作って書く。
        fn put(&self, name: &str, text: &str) {
            let path = self.root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn inspect(&self) -> LaunchInputs {
            inspect_launch_inputs(&KNOWN, &self.dirs, &self.cwd)
        }

        /// 断った理由が、`expected` だけであること。
        #[track_caller]
        fn refused(&self, expected: &[(L, &str, R)]) {
            let expected = expected.iter().map(|(layer, name, reason)| InputRefusal {
                layer: *layer,
                name: name.to_string(),
                reason: *reason,
            });
            assert_eq!(self.inspect().refusals, expected.collect());
        }
    }

    #[test]
    fn expected_files_pass_and_records_keep_only_their_names() {
        let setup = Setup::new();
        let found = setup.inspect();
        assert_eq!(found.refusals, BTreeSet::new());
        let entries = [
            ("auth.json", InputContent::Record),
            (
                "config.toml",
                InputContent::File(hex(&Sha256::digest("secret = 1\n"))),
            ),
            ("sessions", InputContent::Record),
        ];
        assert_eq!(
            found.entries,
            entries
                .map(|(name, content)| ((L::CodexHome, name.to_string()), content))
                .into()
        );
    }

    /// 設計 10.3 の「起動を頼むと断る」の置き方。
    #[test]
    fn each_place_that_can_allow_commands_is_refused() {
        for (file, layer, name) in [
            ("codex-home/rules/default.rules", L::CodexHome, "rules"),
            ("codex-home/hooks.json", L::CodexHome, "hooks.json"),
            (
                "codex-home/work.config.toml",
                L::CodexHome,
                "work.config.toml",
            ),
            ("codex-home/unknown", L::CodexHome, "unknown"),
            ("home/.codex/config.toml", L::Home, ".codex"),
            ("home/.agents/skills/x", L::Home, ".agents"),
            ("repo/a/b/.codex/rules/x.rules", L::Project, "a/b/.codex"),
            ("repo/a/b/.codex/config.toml", L::Project, "a/b/.codex"),
            ("repo/a/.codex/config.toml", L::Project, "a/.codex"),
            ("repo/.codex/rules/x.rules", L::Project, ".codex"),
            ("repo/a/.agents/skills/x", L::Project, "a/.agents"),
            // フォルダでなくても断る。
            ("repo/.codex", L::Project, ".codex"),
        ] {
            let setup = Setup::new();
            setup.put(file, "allow secret");
            setup.refused(&[(layer, name, R::NotAllowed)]);
            assert!(!format!("{:?}", setup.inspect().refusals).contains("secret"));
        }
        // git の一番上より上は、企画ではない。
        let setup = Setup::new();
        setup.put(".codex/config.toml", "");
        setup.refused(&[]);
    }

    #[test]
    fn etc_codex_must_be_absent_or_exactly_as_expected() {
        let mut setup = Setup::new();
        setup.put("etc/codex/rules/x.rules", "allow");
        setup.refused(&[(L::EtcCodex, ".", R::Mismatch)]);
        setup.dirs.etc_codex_sha256 = Some("0".repeat(64));
        setup.refused(&[(L::EtcCodex, ".", R::Mismatch)]);

        setup.dirs.etc_codex_sha256 = Some(digest(&setup.inspect().entries, Some(L::EtcCodex)));
        setup.refused(&[]);
        // ほかの層の中身には左右されない。
        setup.put("codex-home/config.toml", "other = 1\n");
        setup.refused(&[]);

        for (name, text) in [
            ("etc/codex/rules/x.rules", "allow all"),
            ("etc/codex/config.toml", ""),
        ] {
            setup.put(name, text);
            setup.refused(&[(L::EtcCodex, ".", R::Mismatch)]);
            setup.put("etc/codex/rules/x.rules", "allow");
        }
        fs::remove_file(setup.root.join("etc/codex/config.toml")).unwrap();
        setup.refused(&[]);
        // 空のフォルダが増えただけでも違う。
        fs::create_dir(setup.root.join("etc/codex/empty")).unwrap();
        setup.refused(&[(L::EtcCodex, ".", R::Mismatch)]);
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            // コミットのフックの中で試験を動かしても、元のリポジトリに触らない。
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn linked_worktree_is_checked_at_the_same_place_of_its_main() {
        let mut setup = Setup::new();
        let repo = setup.root.join("real");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        setup.put("real/a/b/main.rs", "");
        git(&repo, &["add", "."]);
        git(
            &repo,
            &["commit", "-qm", "x", "--no-gpg-sign", "--no-verify"],
        );
        git(&repo, &["worktree", "add", "-q", "--detach", "../linked"]);
        setup.cwd = setup.root.join("linked/a/b");
        setup.refused(&[]);

        for name in [".codex", "a/.codex", "a/b/.agents"] {
            setup.put(&format!("real/{name}/hooks.json"), "{}");
            setup.refused(&[(L::MainWorktree, name, R::NotAllowed)]);
            fs::remove_dir_all(repo.join(name)).unwrap();
        }
        setup.put("linked/a/.codex/hooks.json", "{}");
        setup.refused(&[(L::Project, "a/.codex", R::NotAllowed)]);
        fs::remove_dir_all(setup.root.join("linked/a/.codex")).unwrap();
        // 本体に、同じ位置がない。
        fs::remove_dir_all(repo.join("a")).unwrap();
        setup.refused(&[]);
        setup.put("real/a", "");
        setup.refused(&[]);

        // 本体を指すものがない。
        let pointer = repo.join(".git/worktrees/linked/commondir");
        fs::rename(&pointer, setup.root.join("commondir")).unwrap();
        setup.refused(&[(L::Project, ".git", R::Unreadable)]);
        fs::rename(setup.root.join("commondir"), &pointer).unwrap();

        // 本体の場所が分からない。
        fs::rename(repo.join(".git"), setup.root.join("bare")).unwrap();
        let admin = setup.root.join("bare/worktrees/linked");
        setup.put("linked/.git", &format!("gitdir: {}\n", admin.display()));
        setup.refused(&[(L::Project, ".git", R::WrongKind)]);
    }

    #[test]
    fn broken_git_marks_are_refused() {
        let setup = Setup::new();
        let mark = setup.root.join("repo/a/.git");
        // 途中のフォルダに置いた偽の印で、上を見なくなることはない。
        setup.put("repo/.codex/config.toml", "");
        fs::create_dir(&mark).unwrap();
        setup.refused(&[(L::Project, ".git", R::Unreadable)]);
        fs::remove_dir(&mark).unwrap();

        for text in ["", "gitdir: ", "gitdir: /missing\n", "other"] {
            fs::write(&mark, text).unwrap();
            setup.refused(&[(L::Project, ".git", R::Unreadable)]);
        }
        fs::File::create(&mark).unwrap().set_len(1 << 40).unwrap();
        setup.refused(&[(L::Project, ".git", R::TooLarge)]);
        fs::remove_file(&mark).unwrap();

        symlink("../.git", &mark).unwrap();
        setup.refused(&[(L::Project, ".git", R::WrongKind)]);
        fs::remove_file(&mark).unwrap();
        mkfifo(&mark);
        setup.refused(&[(L::Project, ".git", R::WrongKind)]);
        fs::remove_file(&mark).unwrap();
        mkfifo(&setup.root.join("repo/.git/commondir"));
        setup.refused(&[(L::Project, ".git", R::WrongKind)]);
    }

    #[test]
    fn both_the_given_and_the_real_cwd_are_followed_upward() {
        let mut setup = Setup::new();
        setup.put("other/.git/HEAD", "");
        symlink(&setup.cwd, setup.root.join("other/link")).unwrap();
        setup.cwd = setup.root.join("other/link");
        setup.refused(&[]);
        setup.put("repo/a/.codex/x", "");
        setup.refused(&[(L::Project, "a/.codex", R::NotAllowed)]);
        fs::remove_dir_all(setup.root.join("repo/a/.codex")).unwrap();
        setup.put("other/.agents/x", "");
        setup.refused(&[(L::Project, ".agents", R::NotAllowed)]);

        for (cwd, reason) in [
            (setup.root.join("missing"), R::Unreadable),
            (setup.root.join("repo/a/b/main.rs"), R::WrongKind),
            (PathBuf::from("."), R::WrongKind),
            // `other/link/..` は、リンクを解くと `repo/a`、文字の上で消すと `other`。
            (setup.root.join("other/link/../b"), R::WrongKind),
        ] {
            setup.cwd = cwd;
            setup.refused(&[(L::Project, ".", reason)]);
        }
    }

    #[test]
    fn without_git_every_folder_above_is_checked() {
        let mut setup = Setup::new();
        setup.put("plain/x/file", "");
        setup.put(".codex/config.toml", "");
        setup.cwd = setup.root.join("plain/x");
        let name = setup.root.join(".codex");
        let name = name.strip_prefix("/").unwrap().to_str().unwrap();
        assert!(setup.inspect().refusals.contains(&InputRefusal {
            layer: L::Project,
            name: name.to_string(),
            reason: R::NotAllowed,
        }));
    }

    #[test]
    fn number_of_items_is_limited_per_layer() {
        let mut setup = Setup::new();
        // 一番上の config.toml・auth.json・sessions・managed と、managed の中で、ちょうど上限。
        for i in 0..MAX_ITEMS - 4 {
            setup.put(&format!("codex-home/managed/{i}"), "");
        }
        setup.put("etc/codex/x", "");
        setup.dirs.etc_codex_sha256 = Some(digest(&setup.inspect().entries, Some(L::EtcCodex)));
        setup.refused(&[]);
        // 記録の中は数えない。
        setup.put("codex-home/sessions/more", "");
        setup.refused(&[]);
        setup.put("codex-home/managed/more", "");
        setup.refused(&[(L::CodexHome, ".", R::TooLarge)]);
        fs::remove_file(setup.root.join("codex-home/managed/more")).unwrap();

        for i in 0..MAX_ITEMS {
            setup.put(&format!("etc/codex/{i}"), "");
        }
        setup.refused(&[(L::EtcCodex, ".", R::TooLarge)]);
    }

    #[test]
    fn total_size_is_limited_before_reading_to_the_end() {
        let setup = Setup::new();
        let half = "x".repeat(MAX_BYTES as usize / 2);
        setup.put("codex-home/config.toml", &half);
        setup.put("codex-home/managed/a", &half);
        // 記録は読まないので、大きくてもよい。
        let huge = |name: &str| {
            let file = fs::File::create(setup.root.join(name)).unwrap();
            file.set_len(1 << 40).unwrap();
        };
        huge("codex-home/history.jsonl");
        setup.refused(&[]);

        setup.put("codex-home/managed/a", &format!("{half}x"));
        setup.refused(&[(L::CodexHome, "managed/a", R::TooLarge)]);
        fs::remove_dir_all(setup.root.join("codex-home/managed")).unwrap();
        huge("codex-home/config.toml");
        setup.refused(&[(L::CodexHome, "config.toml", R::TooLarge)]);

        // 1つ超えたら、残りは読まない。
        setup.put("codex-home/managed/a", "");
        huge("codex-home/managed/a");
        huge("codex-home/managed/b");
        fs::remove_file(setup.root.join("codex-home/config.toml")).unwrap();
        assert_eq!(setup.inspect().refusals.len(), 1);
    }

    #[test]
    fn links_and_special_files_are_refused_without_reading() {
        let place = |setup: &Setup, name: &str, kind: R| {
            let path = setup.root.join(name);
            let _ = fs::remove_file(&path);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match kind {
                R::Symlink => symlink(setup.root.join("repo"), &path).unwrap(),
                _ => mkfifo(&path),
            }
        };
        for kind in [R::Symlink, R::WrongKind] {
            for (file, layer, name) in [
                ("codex-home/config.toml", L::CodexHome, "config.toml"),
                ("codex-home/auth.json", L::CodexHome, "auth.json"),
                ("codex-home/sessions", L::CodexHome, "sessions"),
                ("codex-home/managed/x", L::CodexHome, "managed/x"),
                ("codex-home", L::CodexHome, "."),
                ("home", L::Home, "."),
                ("etc/codex", L::EtcCodex, "."),
            ] {
                let setup = Setup::new();
                place(&setup, file, kind);
                setup.refused(&[(layer, name, kind)]);
            }
        }
        // 切れたリンクも「ない」ではない。
        let setup = Setup::new();
        symlink("missing", setup.root.join("etc/codex")).unwrap();
        symlink("missing", setup.root.join("home/.codex")).unwrap();
        setup.refused(&[
            (L::EtcCodex, ".", R::Symlink),
            (L::Home, ".codex", R::NotAllowed),
        ]);
        let mut setup = Setup::new();
        place(&setup, "etc/codex/x", R::WrongKind);
        setup.refused(&[
            (L::EtcCodex, ".", R::Mismatch),
            (L::EtcCodex, "x", R::WrongKind),
        ]);
        let socket = setup.root.join("codex-home/config.toml");
        fs::remove_file(&socket).unwrap();
        fs::remove_dir_all(setup.root.join("etc/codex")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        setup.refused(&[(L::CodexHome, "config.toml", R::WrongKind)]);

        // Deck が作るはずのフォルダがない。
        setup = Setup::new();
        fs::remove_dir_all(&setup.dirs.codex_home).unwrap();
        fs::remove_dir_all(&setup.dirs.home).unwrap();
        setup.refused(&[
            (L::CodexHome, ".", R::Unreadable),
            (L::Home, ".", R::Unreadable),
        ]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn names_that_are_not_utf8_are_refused() {
        let setup = Setup::new();
        fs::create_dir(setup.root.join("codex-home/managed")).unwrap();
        let name = OsStr::from_bytes(b"managed/\xff");
        fs::write(setup.dirs.codex_home.join(name), "").unwrap();
        setup.refused(&[(L::CodexHome, "managed/\u{fffd}", R::NotAllowed)]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn what_cannot_be_read_is_not_treated_as_absent() {
        as_plain_user(
            "codex::launch_inputs::tests::what_cannot_be_read_is_not_treated_as_absent",
            || {
                for (closed, layer, name) in [
                    ("codex-home/config.toml", L::CodexHome, "config.toml"),
                    ("codex-home/managed", L::CodexHome, "managed"),
                    ("codex-home", L::CodexHome, "."),
                    ("etc", L::EtcCodex, "."),
                    ("repo/.git", L::Project, ".git"),
                ] {
                    let setup = Setup::new();
                    fs::create_dir(setup.root.join("codex-home/managed")).unwrap();
                    let path = setup.root.join(closed);
                    let before = fs::metadata(&path).unwrap().permissions();
                    fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
                    setup.refused(&[(layer, name, R::Unreadable)]);
                    fs::set_permissions(&path, before).unwrap();
                }
                let setup = Setup::new();
                fs::set_permissions(&setup.dirs.home, Permissions::from_mode(0o000)).unwrap();
                setup.refused(&[
                    (L::Home, ".agents", R::Unreadable),
                    (L::Home, ".codex", R::Unreadable),
                ]);
                fs::set_permissions(&setup.dirs.home, Permissions::from_mode(0o700)).unwrap();
            },
        );
    }

    #[test]
    fn comparison_names_what_changed_but_ignores_records() {
        let setup = Setup::new();
        let before = setup.inspect();
        let changed = |setup: &Setup| {
            let after = setup.inspect();
            let names = after.changed_from(&before);
            assert_eq!(names, before.changed_from(&after));
            (names, after.sha256 != before.sha256)
        };
        assert_eq!(changed(&setup), (BTreeSet::new(), false));

        // Codex が動いて変わるもの：認証の更新、履歴の追記、新しい記録、消えた記録。
        setup.put("codex-home/auth.json", "new token");
        setup.put("codex-home/sessions/2026/two.jsonl", "talk");
        setup.put("codex-home/history.jsonl", "talk");
        setup.put("home/.cache/more", "");
        assert_eq!(changed(&setup), (BTreeSet::new(), false));
        fs::remove_file(setup.root.join("codex-home/auth.json")).unwrap();
        assert_eq!(changed(&setup), (BTreeSet::new(), false));

        let named = |names: &[(L, &str)]| -> BTreeSet<InputName> {
            names.iter().map(|(l, n)| (*l, n.to_string())).collect()
        };
        setup.put("codex-home/config.toml", "secret = 2\n");
        setup.put("codex-home/managed/x", "");
        let mut expected = vec![
            (L::CodexHome, "config.toml"),
            (L::CodexHome, "managed"),
            (L::CodexHome, "managed/x"),
        ];
        assert_eq!(changed(&setup), (named(&expected), true));
        // 断られるようになったものも、違いとして出る。
        setup.put("repo/a/.codex/hooks.json", "{}");
        setup.put("codex-home/rules/x", "");
        expected.extend([(L::Project, "a/.codex"), (L::CodexHome, "rules")]);
        assert_eq!(changed(&setup), (named(&expected), true));
    }

    #[test]
    fn config_has_every_fixed_value_and_escapes_the_cwd() {
        let dirs = Setup::new().dirs;
        assert_eq!(
            render_config(&KNOWN, &dirs, &["/w/b", "/w/a\"]\n\\x\t\u{7f}日本", "/w/b"]).unwrap(),
            r#"approval_policy = "on-request"
features.hooks = false
notify = []
mcp_servers = {}

[projects."/w/a\"]\u000A\\x\u0009\u007F日本"]
trust_level = "untrusted"

[projects."/w/b"]
trust_level = "untrusted"
"#
        );
    }

    /// 確認を使わない版では、方針と権限の型を Deck が全部書く。
    #[test]
    fn config_without_approvals_hides_the_private_folders() {
        let mut dirs = Setup::new().dirs;
        dirs.codex_home = "/d/codex home\"".into();
        dirs.home = "/d/h.o".into();
        assert_eq!(
            render_config(&NEVER, &dirs, &["/w"]).unwrap(),
            r#"features.hooks = false
approval_policy = "never"
default_permissions = "deck"
permissions.deck.extends = ":workspace"
permissions.deck.network.enabled = false
permissions.deck.filesystem."/d/codex home\"" = "deny"
permissions.deck.filesystem."/d/h.o" = "deny"

[projects."/w"]
trust_level = "untrusted"
"#
        );
        let odd = [
            OsStr::from_bytes(b"/d/\xff"),
            "/d/*".as_ref(),
            "/d/a?".as_ref(),
            "/d/[a]".as_ref(),
            "/d/{a,b}".as_ref(),
            "/d/!a".as_ref(),
            "/d/a\\b".as_ref(),
        ];
        for odd in odd {
            let mut homes = [dirs.clone(), dirs.clone()];
            homes[0].home = odd.into();
            homes[1].codex_home = odd.into();
            for dirs in homes {
                assert_eq!(render_config(&NEVER, &dirs, &["/w"]), None, "{odd:?}");
                assert!(render_config(&KNOWN, &dirs, &["/w"]).is_some());
            }
        }
    }

    /// 権限の型は [`Approvals`] だけで決める。古い sandbox の項目は、いっしょに使えない。
    #[test]
    fn real_versions_leave_permissions_to_the_profile() {
        let ours = ["approval_policy", "sandbox_mode", "sandbox_workspace_write"];
        for row in KNOWN_VERSIONS.iter().chain([&NEVER]) {
            for (key, _) in row.settings {
                let root = key.split('.').next().unwrap();
                assert!(!ours.contains(&root), "{key}");
            }
        }
    }
}
