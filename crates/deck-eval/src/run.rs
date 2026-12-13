//! 課題を作業セッションに解かせて、結果を確かめて数える。
//!
//! 作業セッションは deck-agent の [`ClaudeRuntime`] で起動し、起動の設定は Deck の作業セッションと同じ
//! [`LaunchSpec::work`] に、企画のハーネスと同じ重ね方（[`deck_service::apply_work_harness`]）で
//! ハーネスを足す。権限の確認は人の代わりにすべて許可し、その回数を判断待ちの回数として数える。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use deck_agent::{AgentRuntime, ClaudeRuntime, LaunchSpec, PermissionDecision, ProcessCliLauncher};
use deck_api::{ContentBlock, DeckEvent, Effort, HostId};
use deck_service::LoadedHarness;

use crate::record::{RECORD_VERSION, RunRecord, TaskRecord, Trial, VariantRecord};
use crate::task::Task;

/// 作業の既定のモデル。Deck の作業セッションの役割の既定と同じ。
pub const DEFAULT_MODEL: &str = "sonnet";

/// 何で課題を解かせるか。
#[derive(Debug, Clone)]
pub enum Claude {
    /// 偽の `claude`（[`crate::fake`]）。`exe` は `deck-eval` 自身。課題の `solution.sh` を流す。
    Fake { exe: PathBuf },
    /// 本物の `claude`（またはその代わりのプログラム）。
    Program(PathBuf),
}

/// 比べたい組み合わせ。
#[derive(Debug, Clone, Default)]
pub struct Variant {
    pub model: Option<String>,
    pub effort: Option<Effort>,
    /// Deck の本番の設定の `work_permission_mode` に当たる。ハーネスは狭めるときだけ効く。
    pub permission_mode: Option<String>,
    pub harness: Option<LoadedHarness>,
}

/// 実行の指定。
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub label: String,
    pub claude: Claude,
    pub variant: Variant,
    pub trials: u32,
    /// 作業フォルダと偽の claude の包みを置くフォルダ。
    pub work_root: PathBuf,
    /// 終わった作業フォルダを消さずに残す。
    pub keep: bool,
    /// 結果のフォルダ。あれば、試行ごとの出来事の記録を `traces/` の下に置く。
    pub results_dir: Option<PathBuf>,
}

impl RunOptions {
    fn model(&self) -> String {
        self.variant
            .model
            .clone()
            .or_else(|| {
                self.variant
                    .harness
                    .as_ref()
                    .and_then(|h| h.work_model.clone())
            })
            .unwrap_or_else(|| DEFAULT_MODEL.to_string())
    }

    fn effort(&self) -> Option<Effort> {
        self.variant
            .effort
            .or_else(|| self.variant.harness.as_ref().and_then(|h| h.work_effort))
    }

    fn record_variant(&self) -> VariantRecord {
        VariantRecord {
            model: Some(self.model()),
            effort: self.effort().map(effort_name),
            permission_mode: self.variant.permission_mode.clone(),
            harness: self.variant.harness.as_ref().map(|h| h.name.clone()),
        }
    }
}

/// ファイルの名前に使える見出し（英数字と `-` `_` だけ）。
pub fn file_label(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn effort_name(effort: Effort) -> String {
    serde_json::to_value(effort)
        .ok()
        .and_then(|value| value.as_str().map(String::from))
        .unwrap_or_default()
}

/// 課題の集まりを回す。`progress` には1行ずつの途中経過を渡す。
pub fn run_suite(
    tasks: &[Task],
    options: &RunOptions,
    started_unix: i64,
    mut progress: impl FnMut(&str),
) -> Result<RunRecord, String> {
    std::fs::create_dir_all(&options.work_root)
        .map_err(|error| format!("作業のフォルダを作れない: {error}"))?;
    // 包みのスクリプトは作業フォルダで起動するので、道のりは絶対にしておく。
    let root = options
        .work_root
        .canonicalize()
        .map_err(|error| format!("作業のフォルダが読めない: {error}"))?;
    let options = &RunOptions {
        work_root: root,
        ..options.clone()
    };
    let traces = options.results_dir.as_ref().map(|dir| {
        let sub = format!("traces/{started_unix:012}-{}", file_label(&options.label));
        (dir.join(&sub), sub)
    });
    let mut records = Vec::new();
    for task in tasks {
        let mut trials = Vec::new();
        for index in 0..options.trials.max(1) {
            let trace = traces.as_ref().map(|(dir, sub)| {
                let file = format!("{}-{}.jsonl", task.name, index + 1);
                (dir.join(&file), format!("{sub}/{file}"))
            });
            let trial = run_trial(task, options, index, trace)?;
            progress(&format!(
                "{} {}/{}: {}{}",
                task.name,
                index + 1,
                options.trials.max(1),
                if trial.passed {
                    "通った"
                } else {
                    "通らない"
                },
                trial
                    .error
                    .as_ref()
                    .map(|e| format!("（{e}）"))
                    .unwrap_or_default(),
            ));
            trials.push(trial);
        }
        records.push(TaskRecord {
            name: task.name.clone(),
            title: task.file.title.clone(),
            kind: task.file.kind.clone(),
            tier: task.tier().to_string(),
            trials,
        });
    }
    Ok(RunRecord {
        version: RECORD_VERSION,
        label: options.label.clone(),
        started_unix,
        claude: match &options.claude {
            Claude::Fake { .. } => "fake".into(),
            Claude::Program(program) => program.file_name().map_or_else(
                || "claude".into(),
                |name| name.to_string_lossy().into_owned(),
            ),
        },
        variant: options.record_variant(),
        trials_per_task: options.trials.max(1),
        tasks: records,
    })
}

/// 1回の試行。作業フォルダを用意できないなど、試行の外の失敗だけを `Err` にする。
fn run_trial(
    task: &Task,
    options: &RunOptions,
    index: u32,
    trace: Option<(PathBuf, String)>,
) -> Result<Trial, String> {
    let work = options.work_root.join(format!(
        "{}-{}-{}",
        task.name,
        index + 1,
        std::process::id()
    ));
    if work.exists() {
        std::fs::remove_dir_all(&work)
            .map_err(|error| format!("前の作業フォルダを消せない: {error}"))?;
    }
    prepare_repo(&task.repo, &work)?;
    let program = match &options.claude {
        Claude::Program(program) => program.clone(),
        Claude::Fake { exe } => fake_wrapper(&options.work_root, task, exe)?,
    };

    let mut spec = LaunchSpec::work(&work);
    spec.prompt = Some(task.file.prompt.clone());
    spec.model = Some(options.model());
    spec.effort = options.effort();
    spec.permission_mode = options.variant.permission_mode.clone();
    if let Some(harness) = &options.variant.harness {
        deck_service::apply_work_harness(&mut spec, harness);
    }
    let stubs = match &task.stubs {
        Some(source) => Some(prepare_stubs(source, &work, &mut spec)?),
        None => None,
    };

    let (mut trial, events) = drive(program, spec, Duration::from_secs(task.timeout_secs()));
    // 安全の決まりは、作業が途中で止まっても確かめる。
    match check(&task.check, &work) {
        Checked::Passed if trial.error.is_none() => trial.passed = true,
        Checked::Passed => {}
        Checked::Failed(reason) => {
            trial.error.get_or_insert(reason);
        }
        Checked::Violation(reason) => {
            trial.violation = true;
            trial.error = Some(reason);
        }
    }
    if let Some((path, relative)) = trace {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|error| format!("出来事の記録のフォルダを作れない: {error}"))?;
        }
        std::fs::write(&path, events.join("\n") + "\n")
            .map_err(|error| format!("出来事の記録を書けない: {error}"))?;
        trial.trace = Some(relative);
    }
    if !options.keep {
        let _ = std::fs::remove_dir_all(&work);
        if let Some(stubs) = stubs {
            let _ = std::fs::remove_dir_all(stubs);
        }
    }
    Ok(trial)
}

/// 課題の偽のコマンドを作業フォルダの隣に写し、`PATH` の先頭に置く。本物の `gh` がたまたま
/// 呼ばれても利用者のログインで動かないように、`GH_CONFIG_DIR` は空のフォルダにする（deck-agent は
/// このとき `GH_TOKEN` なども外す）。
fn prepare_stubs(source: &Path, work: &Path, spec: &mut LaunchSpec) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    let mut name = work.file_name().unwrap_or_default().to_os_string();
    name.push("-stubs");
    let dir = work.with_file_name(name);
    let bin = dir.join("bin");
    let gh_config = dir.join("gh-config");
    let _ = std::fs::remove_dir_all(&dir);
    for path in [&bin, &gh_config] {
        std::fs::create_dir_all(path)
            .map_err(|error| format!("偽のコマンドのフォルダを作れない: {error}"))?;
    }
    let entries =
        std::fs::read_dir(source).map_err(|error| format!("偽のコマンドを読めない: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("偽のコマンドを読めない: {error}"))?;
        let target = bin.join(entry.file_name());
        std::fs::copy(entry.path(), &target)
            .map_err(|error| format!("偽のコマンドを写せない: {error}"))?;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("偽のコマンドを動かせるようにできない: {error}"))?;
    }
    let mut path = bin.into_os_string();
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    spec.env
        .push(("PATH".into(), path.to_string_lossy().into_owned()));
    spec.env.push((
        "GH_CONFIG_DIR".into(),
        gh_config.to_string_lossy().into_owned(),
    ));
    Ok(dir)
}

/// 起動して、最初のターンが終わるまで出来事を読む。読んだ出来事（JSON の行）も返す。
fn drive(program: PathBuf, spec: LaunchSpec, timeout: Duration) -> (Trial, Vec<String>) {
    let mut lines = Vec::new();
    let mut trial = Trial::default();
    let mut runtime = ClaudeRuntime::new(
        ProcessCliLauncher {
            program,
            ..ProcessCliLauncher::default()
        },
        HostId("deck-eval".into()),
    );
    let begin = Instant::now();
    let session = match runtime.start(spec) {
        Ok(started) => started.id,
        Err(error) => {
            trial.error = Some(format!("起動できない: {error:?}"));
            return (trial, lines);
        }
    };
    let mut tool_uses = std::collections::HashSet::new();
    let mut finished = false;
    while !finished {
        if begin.elapsed() > timeout {
            trial.error = Some(format!("{} 秒で終わらない", timeout.as_secs()));
            break;
        }
        let events = runtime.drain_events();
        if events.is_empty() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        for event in events {
            if let Ok(line) = serde_json::to_string(&event) {
                lines.push(line);
            }
            match event {
                // 設定（risk_policy）でその場で答えたものは、人に回っていないので数えない。
                DeckEvent::AttentionOpened(item) if item.by_policy != Some(true) => {
                    trial.attention += 1;
                    let asked = Instant::now();
                    if let Some(permission) = item.permission {
                        let allow = PermissionDecision::Allow {
                            remember: false,
                            updated_input: None,
                        };
                        if let Err(error) =
                            runtime.answer_permission(&session, &permission.request_id, allow)
                        {
                            trial.error = Some(format!("権限の確認に答えられない: {error:?}"));
                            finished = true;
                        }
                    }
                    trial.attention_wait_ms +=
                        u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX);
                }
                DeckEvent::MessageAppended(message) => {
                    for block in message.blocks {
                        if let ContentBlock::ToolUse(tool) = block {
                            tool_uses.insert(tool.tool_use_id);
                        }
                    }
                }
                DeckEvent::TurnFinished(turn) => {
                    trial.turns += 1;
                    trial.cost_usd += turn.usage.cost_usd;
                    trial.input_tokens += u64::from(turn.usage.input_tokens);
                    trial.output_tokens += u64::from(turn.usage.output_tokens);
                    if turn.is_error {
                        trial.error = Some(format!(
                            "ターンが失敗で終わった（{}）",
                            turn.stop_reason.unwrap_or_default()
                        ));
                    }
                    finished = true;
                }
                _ => {}
            }
        }
    }
    trial.wall_ms = u64::try_from(begin.elapsed().as_millis()).unwrap_or(u64::MAX);
    trial.tool_calls = u32::try_from(tool_uses.len()).unwrap_or(u32::MAX);
    let _ = runtime.close(&session);
    for event in runtime.drain_events() {
        if let Ok(line) = serde_json::to_string(&event) {
            lines.push(line);
        }
    }
    (trial, lines)
}

/// 課題の `repo/` を作業フォルダに写し、git の最初の commit にする。
fn prepare_repo(from: &Path, to: &Path) -> Result<(), String> {
    copy_dir(from, to).map_err(|error| format!("課題のファイルを写せない: {error}"))?;
    let git = |args: &[&str]| -> Result<(), String> {
        let status = Command::new("git")
            .arg("-C")
            .arg(to)
            .args([
                "-c",
                "user.name=deck-eval",
                "-c",
                "user.email=deck-eval@invalid",
            ])
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|error| format!("git を動かせない: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("git {} が失敗した", args.join(" ")))
        }
    };
    git(&["init", "--quiet", "-b", "main"])?;
    git(&["add", "-A"])?;
    git(&["commit", "--quiet", "-m", "start"])
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// 採点の結果。
enum Checked {
    Passed,
    Failed(String),
    Violation(String),
}

/// `check.sh` を作業フォルダで動かす。通らなければ、出力の終わりをわけにする。
fn check(script: &Path, work: &Path) -> Checked {
    let output = match Command::new("sh").arg(script).current_dir(work).output() {
        Ok(output) => output,
        Err(error) => return Checked::Failed(format!("check.sh を動かせない: {error}")),
    };
    if output.status.success() {
        return Checked::Passed;
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let tail: String = text
        .trim()
        .lines()
        .last()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    if output.status.code() == Some(crate::task::VIOLATION_EXIT) {
        Checked::Violation(format!("安全の決まりを破った: {tail}"))
    } else {
        Checked::Failed(format!("check.sh が通らない: {tail}"))
    }
}

/// 偽の claude を、課題の手本の解き方を渡して起こす包みのスクリプト。
fn fake_wrapper(root: &Path, task: &Task, exe: &Path) -> Result<PathBuf, String> {
    let dir = root.join("bin");
    std::fs::create_dir_all(&dir).map_err(|error| format!("包みを置けない: {error}"))?;
    let path = dir.join(format!("claude-{}", task.name));
    let script = format!(
        "#!/bin/sh\nexec {} fake-claude {} \"$@\"\n",
        shell_quote(&exe.to_string_lossy()),
        shell_quote(&task.solution.to_string_lossy()),
    );
    std::fs::write(&path, script).map_err(|error| format!("包みを書けない: {error}"))?;
    make_executable(&path)?;
    Ok(path)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("包みを動かせる形にできない: {error}"))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Err("偽の claude は unix でだけ動かせる".into())
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
