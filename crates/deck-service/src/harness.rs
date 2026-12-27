//! 企画ごとに選ぶハーネスの定義（#296、docs/harness.md）。
//!
//! ハーネスは AI の構成の別リポジトリ（[`crate::agent_config`]、#291）の `harnesses/<名前>/harness.json`
//! に置く。組み込みの芯（役割ごとのツールの上限・deny の決まり・自分のブランチだけの push・リスクの
//! 段階・出力形式の契約）は Rust に残し、ハーネスは芯の後ろに足すもの（指示の追記・開始の本文の雛形・
//! プラグイン）と、芯が許す範囲の値（モデル・推論の強さ・権限のモード）だけを持つ。
//!
//! 形は [`HarnessFile`]（JSON Schema は `schema/harness.json`）。読むときは、書いたファイルとフォルダが
//! commit のフォルダの中にあり、大きすぎず、プラグインがコマンドを動かす口（hooks・MCP・LSP）を
//! 持たないことまで確かめる。deckctl の agent-sync は同じ確かめ（`deck-service --harness-check`）に
//! 通らない commit に切り替えない。

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::service::quoted::quoted;

/// `deck-service --features` に出す、この版がハーネスを読めることの印。
pub const HARNESS_FEATURE: &str = "harness-v1";

/// 別リポジトリの中の、ハーネスを置くフォルダ。
pub const HARNESS_DIR: &str = "harnesses";

/// ハーネスのフォルダの中の定義のファイル。
pub const HARNESS_FILE: &str = "harness.json";

/// 読める定義の版。
pub const HARNESS_VERSION: u32 = 1;

/// 定義のファイルと、指示の追記・開始の本文のファイル1つの大きさの上限（バイト）。
pub const MAX_HARNESS_FILE_BYTES: u64 = 64 * 1024;

/// ハーネスの名前の長さの上限。
const MAX_NAME_LEN: usize = 64;

/// 作業セッションに渡すプラグインの数の上限。
const MAX_PLUGINS: usize = 16;

/// 説明の長さの上限（文字）。
const MAX_DESCRIPTION_CHARS: usize = 500;

/// ハーネスが選べる、作業用のセッションの権限のモード。芯の安全を弱めないため、権限の確認をすべて省く
/// `bypassPermissions` は選べない（本番の設定の `work_permission_mode` だけが選べる）。
pub const HARNESS_PERMISSION_MODES: [&str; 3] = ["auto", "default", "acceptEdits"];

/// `harness.json` の形。知らない欄は断る（古い版が新しい欄を黙って無視しないように）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "ProjectDeck のハーネス（harnesses/<名前>/harness.json）")]
pub struct HarnessFile {
    /// 定義の版。今は 1。
    pub version: u32,
    /// 画面に出す短い説明。
    #[serde(default)]
    pub description: Option<String>,
    /// 作業用のセッション。
    #[serde(default)]
    pub work: Option<WorkHarness>,
    /// マージキューの前の独立レビュー。
    #[serde(default)]
    pub review: Option<RoleHarness>,
    /// 企画の統括 bot。
    #[serde(default)]
    pub coordinator: Option<RoleHarness>,
}

/// 指示の追記だけを持つ役割。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleHarness {
    /// 芯の指示の後ろに足す文のファイル（ハーネスのフォルダからの相対の道のりで、`.md`）。置き換えはしない。
    #[serde(default)]
    pub append: Option<String>,
}

/// 作業用のセッションのハーネス。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkHarness {
    /// 芯の指示の後ろ（システムプロンプトの末尾）に足す文のファイル（ハーネスのフォルダからの相対の
    /// 道のりで、`.md`）。
    #[serde(default)]
    pub append: Option<String>,
    /// Track の作業を始めるときの本文の雛形のファイル（`.md`）。`{issue}` と `{title}` を置き換える。
    /// Deck の進め方（Draft のまま出すなど）は、この本文の後ろに Deck が足す。
    #[serde(default)]
    pub start: Option<String>,
    /// `--plugin-dir` で渡すプラグインのフォルダ（リポジトリの直下からの相対の道のり）。hooks・MCP・LSP を
    /// 持つものは断る。
    #[serde(default)]
    pub plugins: Vec<String>,
    /// 既定のモデル（`claude --model` の値）。企画やセッションの設定があればそちらが先。
    #[serde(default)]
    pub model: Option<String>,
    /// 既定の推論の強さ。
    #[serde(default)]
    pub effort: Option<deck_api::Effort>,
    /// 権限のモード（[`HARNESS_PERMISSION_MODES`] のどれか）。
    #[serde(default)]
    pub permission_mode: Option<String>,
}

/// 読んで確かめたハーネス。パスは commit のフォルダの中の実際のパス。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedHarness {
    pub name: String,
    pub description: Option<String>,
    pub work_append: Option<PathBuf>,
    /// 開始の本文の雛形（中身）。
    pub work_start: Option<String>,
    pub work_plugins: Vec<PathBuf>,
    pub work_model: Option<String>,
    pub work_effort: Option<deck_api::Effort>,
    pub work_permission_mode: Option<String>,
    pub review_append: Option<PathBuf>,
    pub coordinator_append: Option<PathBuf>,
}

impl LoadedHarness {
    /// 開始の本文。雛形がなければ `None`（Deck の組み込みの本文を使う）。
    /// 題は、雛形が「」で囲んでも閉じない形で入れる。
    pub fn start_body(&self, issue: &str, title: &str) -> Option<String> {
        let title = quoted(title);
        self.work_start.as_ref().map(|template| {
            template
                .replace("{issue}", issue)
                .replace("{title}", &title)
        })
    }
}

/// ハーネスの名前。英数字と `.` `_` `-`、先頭は英数字、64文字まで。
pub fn harness_name_ok(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// リポジトリかハーネスのフォルダの中の相対の道のり。`/` で区切った各部分が英数字と `.` `_` `-` だけで、
/// `.` `..` と先頭の `.` `-` を含まない。
fn relative_ok(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
}

/// `root` の中の `relative` を実際のパスに解き、`inside` の外を指さないことを確かめる。
fn inside(inside: &Path, root: &Path, relative: &str, what: &str) -> Result<PathBuf, String> {
    if !relative_ok(relative) {
        return Err(format!("{what} の道のりの形が違う: {relative:?}"));
    }
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| format!("{what} がない: {relative}"))?;
    if !path.starts_with(inside) {
        return Err(format!("{what} が commit のフォルダの外を指す: {relative}"));
    }
    Ok(path)
}

/// 大きすぎない `.md` の普通のファイル。
fn text_file(
    commit_dir: &Path,
    root: &Path,
    relative: &str,
    what: &str,
) -> Result<PathBuf, String> {
    if !relative.ends_with(".md") {
        return Err(format!("{what} は .md のファイルにする: {relative:?}"));
    }
    let path = inside(commit_dir, root, relative, what)?;
    let meta = std::fs::metadata(&path).map_err(|_| format!("{what} がない: {relative}"))?;
    if !meta.is_file() {
        return Err(format!("{what} がファイルでない: {relative}"));
    }
    if meta.len() > MAX_HARNESS_FILE_BYTES {
        return Err(format!(
            "{what} が大きすぎる（{MAX_HARNESS_FILE_BYTES} バイトまで）: {relative}"
        ));
    }
    Ok(path)
}

/// プラグインがコマンドを動かす口（hooks・MCP・LSP）を持つか。最初は断る（#296）。
fn plugin_runs_commands(dir: &Path) -> Result<bool, String> {
    if ["hooks", ".mcp.json", ".lsp.json"]
        .iter()
        .any(|name| dir.join(name).symlink_metadata().is_ok())
    {
        return Ok(true);
    }
    let manifest = dir.join(".claude-plugin").join("plugin.json");
    let Ok(text) = std::fs::read_to_string(&manifest) else {
        return Ok(false);
    };
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| format!("プラグインの plugin.json を読めない: {}", dir.display()))?;
    Ok(["hooks", "mcpServers", "lspServers"]
        .iter()
        .any(|key| value.get(key).is_some()))
}

/// `commit_dir` の `harnesses/<name>/harness.json` を読み、書いたものがすべてそろっていて芯の範囲に
/// 収まることを確かめる。
pub fn load_harness(commit_dir: &Path, name: &str) -> Result<LoadedHarness, String> {
    if !harness_name_ok(name) {
        return Err(format!("ハーネスの名前の形が違う: {name:?}"));
    }
    let commit_dir = commit_dir
        .canonicalize()
        .map_err(|_| "commit のフォルダがない".to_string())?;
    let root = inside(
        &commit_dir,
        &commit_dir,
        &format!("{HARNESS_DIR}/{name}"),
        "ハーネスのフォルダ",
    )?;
    if !root.is_dir() {
        return Err(format!("ハーネスのフォルダがない: {name}"));
    }
    let file = root.join(HARNESS_FILE);
    let meta =
        std::fs::symlink_metadata(&file).map_err(|_| format!("{name} の {HARNESS_FILE} がない"))?;
    if !meta.is_file() || meta.len() > MAX_HARNESS_FILE_BYTES {
        return Err(format!(
            "{name} の {HARNESS_FILE} が普通のファイルでないか大きすぎる"
        ));
    }
    let text = std::fs::read_to_string(&file)
        .map_err(|_| format!("{name} の {HARNESS_FILE} を読めない"))?;
    let parsed: HarnessFile = serde_json::from_str(&text)
        .map_err(|error| format!("{name} の {HARNESS_FILE} の形が違う: {error}"))?;
    if parsed.version != HARNESS_VERSION {
        return Err(format!(
            "{name} の version は {HARNESS_VERSION} にする（この版が読めるのは {HARNESS_VERSION} だけ）"
        ));
    }
    if let Some(description) = &parsed.description
        && (description.chars().count() > MAX_DESCRIPTION_CHARS
            || description.chars().any(|c| c.is_control() && c != '\n'))
    {
        return Err(format!(
            "{name} の description は制御文字のない {MAX_DESCRIPTION_CHARS} 文字までにする"
        ));
    }
    let append = |role: Option<&String>, what: &str| {
        role.map(|relative| text_file(&commit_dir, &root, relative, what))
            .transpose()
    };
    let mut loaded = LoadedHarness {
        name: name.to_string(),
        description: parsed.description.clone(),
        ..Default::default()
    };
    if let Some(work) = &parsed.work {
        loaded.work_append = append(work.append.as_ref(), "work.append")?;
        if let Some(start) = &work.start {
            let path = text_file(&commit_dir, &root, start, "work.start")?;
            loaded.work_start = Some(
                std::fs::read_to_string(&path)
                    .map_err(|_| format!("work.start を読めない: {start}"))?,
            );
        }
        if work.plugins.len() > MAX_PLUGINS {
            return Err(format!("work.plugins は {MAX_PLUGINS} 個までにする"));
        }
        for plugin in &work.plugins {
            let dir = inside(&commit_dir, &commit_dir, plugin, "work.plugins のフォルダ")?;
            if !dir.is_dir() {
                return Err(format!("work.plugins のフォルダがない: {plugin}"));
            }
            if plugin_runs_commands(&dir)? {
                return Err(format!(
                    "work.plugins の {plugin} は hooks・MCP・LSP を持つので使えない（コマンドを動かす口を増やさない）"
                ));
            }
            loaded.work_plugins.push(dir);
        }
        if let Some(model) = &work.model {
            crate::check_model(model).map_err(|error| format!("work.model: {error}"))?;
        }
        if let Some(mode) = &work.permission_mode
            && !HARNESS_PERMISSION_MODES.contains(&mode.as_str())
        {
            return Err(format!(
                "work.permission_mode は {} のどれかにする: {mode:?}",
                HARNESS_PERMISSION_MODES.join("・")
            ));
        }
        loaded.work_model = work.model.clone();
        loaded.work_effort = work.effort;
        loaded.work_permission_mode = work.permission_mode.clone();
    }
    loaded.review_append = append(
        parsed.review.as_ref().and_then(|r| r.append.as_ref()),
        "review.append",
    )?;
    loaded.coordinator_append = append(
        parsed.coordinator.as_ref().and_then(|r| r.append.as_ref()),
        "coordinator.append",
    )?;
    Ok(loaded)
}

/// `commit_dir` の `harnesses/` の下のハーネスをすべて確かめ、名前を返す（名前の順）。フォルダが
/// なければ空。1つでも通らなければ、その理由を返す。
pub fn check_harnesses(commit_dir: &Path) -> Result<Vec<String>, String> {
    let dir = commit_dir.join(HARNESS_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(format!("{HARNESS_DIR} を読めない")),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| format!("{HARNESS_DIR} を読めない"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("{HARNESS_DIR} の下の名前が UTF-8 でない"))?;
        if !harness_name_ok(&name) {
            return Err(format!("{HARNESS_DIR} の下の名前の形が違う: {name:?}"));
        }
        names.push(name);
    }
    names.sort();
    for name in &names {
        load_harness(commit_dir, name)?;
    }
    Ok(names)
}

/// `schema/harness.json` に置く JSON Schema。
pub fn harness_schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(HarnessFile)).expect("schema は JSON にできる")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quoted::TRICKY;

    /// `<dir>/harnesses/<name>/` に `harness.json` と、書いた名前のファイルを置く。
    fn write(dir: &Path, name: &str, json: &str, files: &[(&str, &str)]) {
        let root = dir.join(HARNESS_DIR).join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(HARNESS_FILE), json).unwrap();
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    fn plugin(dir: &Path, path: &str, manifest: &str) -> PathBuf {
        let plugin = dir.join(path);
        std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
        std::fs::write(plugin.join(".claude-plugin/plugin.json"), manifest).unwrap();
        plugin
    }

    const FULL: &str = r#"{
        "version": 1,
        "description": "ハッカソン用",
        "work": {"append": "work.md", "start": "start.md", "plugins": ["plugins/hack"],
                 "model": "sonnet", "effort": "high", "permission_mode": "acceptEdits"},
        "review": {"append": "review.md"},
        "coordinator": {"append": "bot.md"}
    }"#;

    #[test]
    fn a_full_harness_loads_with_real_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let hack = plugin(&dir, "plugins/hack", r#"{"name": "hack"}"#);
        write(
            &dir,
            "hackathon",
            FULL,
            &[
                ("work.md", "追記"),
                ("start.md", "{issue}（{title}）を作る"),
                ("review.md", "決まり"),
                ("bot.md", "bot"),
            ],
        );
        let loaded = load_harness(&dir, "hackathon").unwrap();
        let root = dir.join("harnesses/hackathon");
        assert_eq!(loaded.work_append, Some(root.join("work.md")));
        assert_eq!(loaded.work_plugins, [hack]);
        assert_eq!(loaded.work_model.as_deref(), Some("sonnet"));
        assert_eq!(loaded.work_effort, Some(deck_api::Effort::High));
        assert_eq!(loaded.review_append, Some(root.join("review.md")));
        assert_eq!(loaded.coordinator_append, Some(root.join("bot.md")));
        assert_eq!(
            loaded.start_body("#7", "通知").as_deref(),
            Some("#7（通知）を作る")
        );
        let (tricky, shown) = TRICKY;
        let body = loaded.start_body("#7", tricky).unwrap();
        assert_eq!(body, format!("#7（{shown}）を作る"));
        assert_eq!(check_harnesses(&dir).unwrap(), ["hackathon"]);

        let minimal = tmp.path().join("minimal");
        write(&minimal, "plain", r#"{"version": 1}"#, &[]);
        let loaded = load_harness(&minimal, "plain").unwrap();
        assert_eq!(loaded.start_body("#1", "x"), None);
        assert!(loaded.work_plugins.is_empty());
    }

    #[test]
    fn harnesses_that_weaken_or_reach_outside_are_refused() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            (r#"{"version": 2}"#, &[]),
            (r#"{"version": 1, "tools": ["Bash"]}"#, &[]),
            (
                r#"{"version": 1, "work": {"allowed_tools": ["Bash"]}}"#,
                &[],
            ),
            (
                r#"{"version": 1, "work": {"permission_mode": "bypassPermissions"}}"#,
                &[],
            ),
            (r#"{"version": 1, "work": {"model": "-x"}}"#, &[]),
            (r#"{"version": 1, "work": {"append": "missing.md"}}"#, &[]),
            (
                r#"{"version": 1, "work": {"append": "work.txt"}}"#,
                &[("work.txt", "x")],
            ),
            (r#"{"version": 1, "work": {"append": "../x.md"}}"#, &[]),
            (r#"{"version": 1, "work": {"plugins": ["/abs"]}}"#, &[]),
            (
                r#"{"version": 1, "work": {"plugins": ["plugins/none"]}}"#,
                &[],
            ),
            (
                r#"{"version": 1, "work": {"plugins": ["plugins/hooked"]}}"#,
                &[],
            ),
            (
                r#"{"version": 1, "work": {"plugins": ["plugins/mcp"]}}"#,
                &[],
            ),
            (
                r#"{"version": 1, "work": {"plugins": ["plugins/mcpfile"]}}"#,
                &[],
            ),
            (
                r#"{"version": 1, "review": {"append": "r.md", "replace": true}}"#,
                &[],
            ),
            (r#"{"version": 1, "description": "a\u0007b"}"#, &[]),
        ];
        for (json, files) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().canonicalize().unwrap();
            let hooked = plugin(&dir, "plugins/hooked", r#"{"name": "h"}"#);
            std::fs::create_dir_all(hooked.join("hooks")).unwrap();
            plugin(&dir, "plugins/mcp", r#"{"name": "m", "mcpServers": {}}"#);
            let mcpfile = plugin(&dir, "plugins/mcpfile", r#"{"name": "f"}"#);
            std::fs::write(mcpfile.join(".mcp.json"), "{}").unwrap();
            write(&dir, "h", json, files);
            assert!(load_harness(&dir, "h").is_err(), "{json}");
            assert!(check_harnesses(&dir).is_err(), "{json}");
        }
    }

    #[test]
    fn links_out_of_the_commit_and_large_files_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("commit");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = tmp.path().join("outside.md");
        std::fs::write(&outside, "x").unwrap();
        write(
            &dir,
            "h",
            r#"{"version": 1, "work": {"append": "work.md"}}"#,
            &[],
        );
        std::os::unix::fs::symlink(&outside, dir.join("harnesses/h/work.md")).unwrap();
        assert!(load_harness(&dir, "h").is_err());

        let big = "x".repeat(MAX_HARNESS_FILE_BYTES as usize + 1);
        let dir = tmp.path().join("big");
        write(
            &dir,
            "h",
            r#"{"version": 1, "work": {"append": "work.md"}}"#,
            &[("work.md", &big)],
        );
        assert!(load_harness(&dir, "h").is_err());

        // 名前の形が違うフォルダがあれば、確かめに通さない。
        let dir = tmp.path().join("names");
        std::fs::create_dir_all(dir.join("harnesses/.hidden")).unwrap();
        assert!(check_harnesses(&dir).is_err());
        assert!(load_harness(&dir, "../x").is_err());
        // harnesses/ がなければ、確かめることはない。
        assert_eq!(
            check_harnesses(&tmp.path().join("none")).unwrap(),
            Vec::<String>::new()
        );
    }

    /// `schema/harness.json` は Rust の形から作る。`DECK_HARNESS_BLESS=1` で書き直す。
    #[test]
    fn the_checked_in_schema_matches_the_rust_shape() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/harness.json");
        let schema = serde_json::to_string_pretty(&harness_schema()).unwrap() + "\n";
        if std::env::var_os("DECK_HARNESS_BLESS").is_some() {
            std::fs::write(&path, &schema).unwrap();
        }
        let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            checked_in, schema,
            "schema/harness.json が古い。DECK_HARNESS_BLESS=1 cargo test -p deck-service --lib harness で作り直す"
        );
    }
}
