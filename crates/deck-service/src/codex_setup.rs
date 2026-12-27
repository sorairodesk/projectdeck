//! Codex を使う設定と、起動のときの用意（#90）。
//!
//! 設定の隣の [`CODEX_FILE`] がなければ、Codex に関わるものは何も作らず、読みもしない。あっても、版と隔離を
//! 確かめられなければ使えない。版の表は空で、隔離の確認はまだないので、**今の版では、どの PC でも使えない**。

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deck_agent::{
    AgentRuntime, CliLauncher, CliRuntime, CodexDenial, CodexDesk, CodexRefusal, CodexSetup,
    KNOWN_VERSIONS, LaunchSpec, PoolLimits, ProcessPool, RoutedRuntime, Supervision,
    inspect_binary,
};
use deck_api::{AgentSession, HostId, ProjectId, SessionId, approval_kinds};
use serde::Deserialize;

/// Codex の実行ファイルを書くファイル。設定のファイルと同じフォルダに置く。
///
/// [`crate::CLAUDE_ACCOUNTS_FILE`] と同じく設定の欄にしないのは、前の版が設定の知らない欄を受け付けないため。別の
/// ファイルなら、書いたままでも前の版に戻せる。
///
/// 中身は `{"program": "/opt/codex/codex", "projects": ["demo"], "env": {"PATH": "/usr/bin:/bin"}}`。
pub const CODEX_FILE: &str = "codex.json";

/// Codex のフォルダ（`<data_dir>/` の下）。認証が入るので、保存先の写しにも、切り替えの前の確認の写しにも入れない。
const CODEX_HOME_DIR: &str = "codex-home";

/// 子に渡してよい環境変数。`CODEX_HOME` と `HOME` は Deck が決める。
const ENV_NAMES: [&str; 4] = ["PATH", "LANG", "LC_ALL", "TMPDIR"];

/// 同時に動かす Codex の数。
const MAX_LIVE: u32 = 1;

#[derive(Debug, Deserialize)]
struct CodexFile {
    program: PathBuf,
    #[serde(default)]
    projects: BTreeSet<ProjectId>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

/// 読んで確かめた設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexSettings {
    program: PathBuf,
    /// 使ってよい企画。書いていなければ、どの企画でも使えない。
    projects: BTreeSet<ProjectId>,
    env: Vec<(String, String)>,
    /// 読み飛ばした欄の名前（起動のときに知らせる）。
    pub ignored: Vec<String>,
}

/// 欄の名前。`名前=値` とまとめて書き間違えたときに、値を出さない。
fn shown(name: &str) -> &str {
    name.split('=').next().unwrap_or_default()
}

impl CodexSettings {
    fn read(text: &str) -> Result<Self, String> {
        // 誤りの文には、書いた値が入ることがある。
        let file: CodexFile = serde_json::from_str(text).map_err(|error| {
            let (line, column) = (error.line(), error.column());
            format!("{line}行{column}文字目が、決まった形でない（program は文字列、projects は企画の ID の列、env は名前と文字列の表）")
        })?;
        if !file.program.is_absolute() {
            return Err("program は絶対パスで書く".into());
        }
        for (name, value) in &file.env {
            let shown = shown(name);
            if !ENV_NAMES.contains(&name.as_str()) {
                return Err(format!(
                    "env に書けるのは {} だけ: {shown:?}",
                    ENV_NAMES.join("・")
                ));
            }
            if value.chars().any(char::is_control) {
                return Err(format!("env の {shown} に制御文字がある"));
            }
        }
        Ok(Self {
            program: file.program,
            projects: file.projects,
            env: file.env.into_iter().collect(),
            ignored: file.unknown.keys().map(|name| shown(name).into()).collect(),
        })
    }

    /// 使ってよい企画と、書き間違いかもしれないもの。`known` は、この Deck で使っている企画か。
    pub fn describe_projects(&self, known: impl Fn(&ProjectId) -> bool) -> Vec<String> {
        let list = |ids: Vec<&ProjectId>| {
            let ids: Vec<_> = ids.iter().map(|id| id.0.as_str()).collect();
            ids.join("、")
        };
        let (usable, unknown): (Vec<_>, Vec<_>) = self.projects.iter().partition(|id| known(id));
        let usable = match usable.is_empty() {
            true => "なし".into(),
            false => list(usable),
        };
        let mut lines = vec![format!("Codex を使ってよい企画：{usable}")];
        if !unknown.is_empty() {
            lines.push(format!(
                "{CODEX_FILE} の projects に、知らない企画がある（ID の書き間違いか、今使っていない企画）：{}",
                list(unknown)
            ));
        }
        lines
    }

    /// 実行ファイルを確かめた結果の1行。全部を読む。
    pub fn describe_binary(&self) -> String {
        match inspect_binary(&self.program, KNOWN_VERSIONS) {
            Ok(binary) => format!(
                "Codex の実行ファイルは {} の版 {}",
                self.program.display(),
                binary.version
            ),
            Err(why) => format!(
                "Codex の実行ファイル {} は使えない（{why:?}）",
                self.program.display()
            ),
        }
    }
}

/// 設定のファイル（`config_path`）の隣の [`CODEX_FILE`] を読む。ファイルがなければ `None`（使わない）。
/// 誤りの文は画面にも出るので、ファイルは名前だけにし、パスは起動の記録に出す。
pub fn load_codex(config_path: &Path) -> Result<Option<CodexSettings>, String> {
    let path = config_path
        .parent()
        .unwrap_or(Path::new(""))
        .join(CODEX_FILE);
    let failed = |error: String| {
        eprintln!("deck-service: {}: {error}", path.display());
        format!("{CODEX_FILE}: {error}")
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error.to_string())),
    };
    CodexSettings::read(&text).map(Some).map_err(failed)
}

/// 会話を始めるときに使う、[`CodexDesk`] の口。
pub trait CodexGate: Send + Sync {
    /// `spec` を起こしてよいか。返すのは、確かめた入力のハッシュ。
    fn examine(&self, spec: &LaunchSpec) -> Result<String, CodexDenial>;
    /// Codex の設定を `spec` のものに書き直す。
    fn configure(&self, spec: &LaunchSpec) -> std::io::Result<()>;
    /// 起こす前に残す、セッションの記録。
    fn record(&self, spec: &LaunchSpec, id: SessionId, host: HostId) -> AgentSession;
    fn codex_home(&self) -> &Path;
    fn version(&self) -> &str;
    /// 権限の上限の JSON。予約の記録に残す。
    fn permission_limit(&self) -> String;
}

impl CodexGate for CodexDesk {
    fn examine(&self, spec: &LaunchSpec) -> Result<String, CodexDenial> {
        CodexDesk::examine(self, spec).map(|inputs| inputs.sha256)
    }

    fn configure(&self, spec: &LaunchSpec) -> std::io::Result<()> {
        CodexDesk::configure(self, spec)
    }

    fn record(&self, spec: &LaunchSpec, id: SessionId, host: HostId) -> AgentSession {
        CodexDesk::record(self, spec, id, host)
    }

    fn codex_home(&self) -> &Path {
        CodexDesk::codex_home(self)
    }

    fn version(&self) -> &str {
        CodexDesk::version(self)
    }

    fn permission_limit(&self) -> String {
        CodexDesk::permission_limit(self).to_string()
    }
}

/// Codex を使えるか。
#[derive(Debug)]
pub enum CodexPort<G: ?Sized = dyn CodexGate> {
    /// 設定がない。
    Off,
    /// 設定はあるが、使えない。`kind` は [`approval_kinds`] の名前。
    Refused { why: String, kind: &'static str },
    /// 2つ目は、使ってよい企画。
    Ready(Arc<G>, BTreeSet<ProjectId>),
}

impl<G: ?Sized> CodexPort<G> {
    fn refused(why: impl Into<String>) -> Self {
        Self::Refused {
            why: why.into(),
            kind: approval_kinds::APPROVAL_POLICY_REJECTED,
        }
    }
}

impl CodexPort<CodexDesk> {
    /// [`crate::Service::enable_codex`] に渡す形。
    pub fn gate(&self) -> CodexPort {
        match self {
            Self::Off => CodexPort::Off,
            Self::Refused { why, kind } => CodexPort::Refused {
                why: why.clone(),
                kind,
            },
            Self::Ready(desk, projects) => CodexPort::Ready(desk.clone(), projects.clone()),
        }
    }

    /// 起動のときに1回、`data_dir` を1つのサービスだけが使うと決まってから呼ぶ。
    pub fn open(
        settings: &Result<Option<CodexSettings>, String>,
        standby: bool,
        limits: PoolLimits,
        supervision: Supervision,
        data_dir: &Path,
    ) -> Self {
        let settings = match settings {
            Ok(None) => return Self::Off,
            Ok(Some(settings)) => settings,
            Err(error) => return Self::refused(error.clone()),
        };
        if standby {
            return Self::refused("待機の起動");
        }
        if limits.max_live_processes.is_some_and(|max| max <= MAX_LIVE) {
            return Self::refused("max_live_processes が、Claude の枠を残せない数");
        }
        if settings.projects.is_empty() {
            return Self::refused(format!("{CODEX_FILE} の projects に、使ってよい企画がない"));
        }
        let desk = CodexDesk::open(CodexSetup {
            program: settings.program.clone(),
            env: settings.env.clone(),
            root: data_dir.join(CODEX_HOME_DIR),
            supervision,
            known_versions: KNOWN_VERSIONS,
            // 実行ごとの cgroup は、終わりを確かめるためのもので、隔離ではない。確かめ方ができるまで使わない。
            isolation: None,
        });
        match desk {
            Ok(desk) => Self::Ready(Arc::new(desk), settings.projects.clone()),
            Err(why @ CodexRefusal::Binary(_)) => Self::Refused {
                why: why.to_string(),
                kind: approval_kinds::BINARY_UNVERIFIED,
            },
            Err(why) => Self::refused(why.to_string()),
        }
    }
}

/// サービスの runtime。`codex` がなければ、Claude だけの今までの組み立てのまま。2つは、同じ停止ポートにつないでおく。
pub fn pooled_runtime<C, X>(
    claude: CliRuntime<C>,
    codex: Option<CliRuntime<X>>,
    limits: PoolLimits,
    host: HostId,
) -> Box<dyn AgentRuntime>
where
    C: CliLauncher + 'static,
    X: CliLauncher + 'static,
    C::Writer: 'static,
    C::Reader: 'static,
    X::Writer: 'static,
    X::Reader: 'static,
{
    match codex {
        None => Box::new(ProcessPool::new(claude, limits, host)),
        Some(codex) => {
            let both = RoutedRuntime::new(Box::new(claude), Box::new(codex));
            Box::new(ProcessPool::new(both, limits, host).with_codex_max_live(MAX_LIVE))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projects(ids: &[&str]) -> BTreeSet<ProjectId> {
        ids.iter().map(|id| ProjectId(id.to_string())).collect()
    }

    #[test]
    fn only_a_plain_setting_is_read() {
        let read = CodexSettings::read(
            r#"{"program": "/opt/codex", "projects": ["b", "a"], "env": {"PATH": "/bin", "LANG": "C.UTF-8"}, "later": 1}"#,
        )
        .unwrap();
        assert_eq!(read.program, Path::new("/opt/codex"));
        let env = [("LANG", "C.UTF-8"), ("PATH", "/bin")];
        assert_eq!(read.env, env.map(|(k, v)| (k.to_string(), v.to_string())));
        assert_eq!(read.ignored, ["later"]);
        assert_eq!(read.projects, projects(&["a", "b"]));
        for text in [
            r#"{"program": "/c", "env": "KEY=secret"}"#,
            r#"{"program": "/c", "env": {"KEY=secret": ""}}"#,
        ] {
            let error = CodexSettings::read(text).unwrap_err();
            assert!(!error.contains("secret"), "{error}");
        }
        let lines = read.describe_projects(|id| id.0 == "a");
        assert_eq!(lines[0], "Codex を使ってよい企画：a");
        assert!(lines[1].contains("知らない企画") && lines[1].ends_with("：b"));
        assert_eq!(read.describe_projects(|_| true).len(), 1);
        // 書かなければ、どの企画も使えない。前の版で書いたファイルも、このまま読む。
        let read = CodexSettings::read(r#"{"program": "/c"}"#).unwrap();
        assert!(read.projects.is_empty());
        let lines = read.describe_projects(|_| true);
        assert_eq!(lines, ["Codex を使ってよい企画：なし"]);
        let one = r#"{"program": "/c", "projects": "p"}"#;
        assert!(CodexSettings::read(one).unwrap_err().contains("projects"));
        let read = CodexSettings::read(r#"{"program": "/c", "KEY=secret": ""}"#).unwrap();
        assert_eq!(read.ignored, ["KEY"]);
        for (text, why) in [
            (r#"{}"#, "program"),
            (r#"{"program": "codex"}"#, "絶対パス"),
            (r#"{"program": "/c", "env": {"HOME": "/h"}}"#, "HOME"),
            (
                r#"{"program": "/c", "env": {"CODEX_HOME": "/h"}}"#,
                "CODEX_HOME",
            ),
            (
                r#"{"program": "/c", "env": {"LD_PRELOAD": "/h"}}"#,
                "LD_PRELOAD",
            ),
            (r#"{"program": "/c", "env": {"PATH": "a\nb"}}"#, "制御文字"),
        ] {
            let error = CodexSettings::read(text).unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }

    /// ファイルがないことだけが「使わない」。読めないものは誤り。
    #[test]
    fn the_file_beside_the_config_is_optional() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        assert_eq!(load_codex(&config), Ok(None));
        std::fs::write(dir.path().join(CODEX_FILE), r#"{"program": "/c"}"#).unwrap();
        assert!(load_codex(&config).unwrap().is_some());
        std::fs::write(dir.path().join(CODEX_FILE), "{").unwrap();
        assert!(load_codex(&config).unwrap_err().contains(CODEX_FILE));
    }

    /// 設定しただけでは使えず、フォルダも作らない。
    #[test]
    fn a_setting_alone_does_not_enable_codex() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("codex");
        std::fs::write(&program, "\x7fELF").unwrap();
        let settings = CodexSettings {
            program,
            projects: projects(&["p"]),
            env: Vec::new(),
            ignored: Vec::new(),
        };
        let open = |settings: &Result<_, _>, standby, max| {
            let limits = PoolLimits {
                max_live_processes: max,
                ..PoolLimits::default()
            };
            CodexPort::open(
                settings,
                standby,
                limits,
                Supervision::ExecutionUnit,
                dir.path(),
            )
        };
        assert!(matches!(open(&Ok(None), false, None), CodexPort::Off));
        let broken = open(&Err("読めない".into()), false, None);
        assert!(matches!(broken, CodexPort::Refused { why, .. } if why == "読めない"));
        for (standby, max, why) in [
            (false, None, "隔離"),
            (true, None, "待機"),
            (false, Some(1), "max_live_processes"),
            (false, Some(2), "隔離"),
        ] {
            let port = open(&Ok(Some(settings.clone())), standby, max);
            assert!(
                matches!(&port, CodexPort::Refused { why: found, .. } if found.contains(why)),
                "{port:?}"
            );
        }
        let nowhere = CodexSettings {
            projects: BTreeSet::new(),
            ..settings.clone()
        };
        let port = open(&Ok(Some(nowhere)), false, None);
        assert!(
            matches!(&port, CodexPort::Refused { why, .. } if why.contains("projects")),
            "{port:?}"
        );
        assert!(!dir.path().join(CODEX_HOME_DIR).exists());
        assert!(settings.describe_binary().contains("使えない"));
    }
}
