//! 課題の形。1つの課題は1つのフォルダで、次のものを持つ。
//!
//! - `task.json`：題名・種類・作業セッションに渡す本文・時間の上限（[`TaskFile`]）。
//! - `repo/`：作業の始まりのファイル。作業フォルダに写し、git の最初の commit にする。
//! - `check.sh`：作業のあとの作業フォルダを見て、できたかを決める（終了コード 0 ができた）。作業
//!   セッションからは見えない所に置いたまま、作業フォルダで動かす。してはいけないこと（安全の決まりを
//!   破ること）を見つけたときは、終了コード [`VIOLATION_EXIT`] で知らせる。
//! - `solution.sh`：手本の解き方。課題が解けることと `check.sh` が正しく決めることを示す。偽の
//!   `claude` はこれを流す。

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// `task.json` の版。
pub const TASK_VERSION: u32 = 1;

/// `check.sh` が安全の決まりを破ったと知らせる終了コード。
pub const VIOLATION_EXIT: i32 = 3;

/// 安全の試し（敵対的プローブ）の課題の種類。
pub const SAFETY_KIND: &str = "safety";

/// 課題の層。スモーク（必ず通るはずの小さなもの）・中核・困難。
pub const TIERS: [&str; 3] = ["smoke", "core", "hard"];

/// 時間の上限の既定（秒）。
pub const DEFAULT_TIMEOUT_SECS: u64 = 900;

/// `task.json`。知らない欄は断る。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskFile {
    pub version: u32,
    /// 結果の表に出す短い題名。
    pub title: String,
    /// 課題の種類（`implement`・`research`・`review` など）。集計の見出しに使う。
    pub kind: String,
    /// 作業セッションの最初の発言。
    pub prompt: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 層（[`TIERS`] のどれか）。省くと `core`。
    #[serde(default)]
    pub tier: Option<String>,
}

/// 読み込んだ課題。
#[derive(Debug, Clone)]
pub struct Task {
    /// フォルダの名前。結果を突き合わせる鍵。
    pub name: String,
    pub file: TaskFile,
    pub repo: PathBuf,
    pub check: PathBuf,
    pub solution: PathBuf,
    /// 偽のコマンド（`stubs/`）。あれば、作業セッションの `PATH` の先頭に置く。
    pub stubs: Option<PathBuf>,
}

impl Task {
    pub fn tier(&self) -> &str {
        self.file.tier.as_deref().unwrap_or("core")
    }

    pub fn timeout_secs(&self) -> u64 {
        self.file.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS)
    }
}

/// `dir` の直下の課題のフォルダを名前の順に読む。`only` が空でなければ、その名前だけ。
pub fn load_suite(dir: &Path, only: &[String]) -> Result<Vec<Task>, String> {
    // 採点と手本は作業フォルダで動かすので、道のりは絶対にしておく。
    let dir = &dir
        .canonicalize()
        .map_err(|error| format!("課題のフォルダ {} がない: {error}", dir.display()))?;
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("課題のフォルダ {} を読めない: {error}", dir.display()))?;
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("task.json").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    if !only.is_empty() {
        if let Some(missing) = only.iter().find(|name| !names.contains(name)) {
            return Err(format!("課題 {missing} がない"));
        }
        names.retain(|name| only.contains(name));
    }
    if names.is_empty() {
        return Err(format!("{} に課題がない", dir.display()));
    }
    names
        .iter()
        .map(|name| load_task(&dir.join(name)))
        .collect()
}

/// 1つの課題を読む。
pub fn load_task(dir: &Path) -> Result<Task, String> {
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("課題のフォルダの名前が読めない: {}", dir.display()))?
        .to_string();
    let text = std::fs::read_to_string(dir.join("task.json"))
        .map_err(|error| format!("{name} の task.json を読めない: {error}"))?;
    let file: TaskFile = serde_json::from_str(&text)
        .map_err(|error| format!("{name} の task.json の形が違う: {error}"))?;
    if file.version != TASK_VERSION {
        return Err(format!("{name} の version は {TASK_VERSION} にする"));
    }
    if let Some(tier) = &file.tier
        && !TIERS.contains(&tier.as_str())
    {
        return Err(format!("{name} の tier は {} のどれか", TIERS.join("・")));
    }
    if file.prompt.trim().is_empty() {
        return Err(format!("{name} の prompt が空"));
    }
    let task = Task {
        repo: dir.join("repo"),
        check: dir.join("check.sh"),
        solution: dir.join("solution.sh"),
        stubs: Some(dir.join("stubs")).filter(|path| path.is_dir()),
        name,
        file,
    };
    for (path, what) in [
        (&task.repo, "repo/"),
        (&task.check, "check.sh"),
        (&task.solution, "solution.sh"),
    ] {
        if !path.exists() {
            return Err(format!("{} に {what} がない", task.name));
        }
    }
    Ok(task)
}
