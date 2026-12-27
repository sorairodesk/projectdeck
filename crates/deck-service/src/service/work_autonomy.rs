//! 作業セッションを許可待ちで止めずに進める設定（#810、docs/work-autonomy.md）。
//!
//! 設定の隣の `work-autonomy.json` で入れた企画の作業セッションだけに、[`deck_agent::WorkAutonomy`] を
//! 渡す。既定は切で、ファイルがなければ今までと同じ起動になる。画面・API・bot からは変えられない。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use deck_agent::{LaunchSpec, Sandbox, WorkAutonomy};
use deck_api::*;
use serde::Deserialize;

use super::{Service, lock, project_of};
use crate::FileConfig;

/// 企画ごとの設定を書くファイル。設定のファイルと同じフォルダに置く。
///
/// [`crate::CLAUDE_ACCOUNTS_FILE`] と同じく設定の欄にしないのは、前の版が設定の知らない欄を受け付けない
/// ため。別のファイルなら、書いたままでも前の版に戻せる（前の版は読まず、今までの許可の規則で動かす）。
///
/// 中身は `{"projects": {"projectdeck": {"enabled": true, "commands": ["python3 scripts/check.py"]}}}`。
pub const WORK_AUTONOMY_FILE: &str = "work-autonomy.json";

/// [`WORK_AUTONOMY_FILE`] の中身。
#[derive(Debug, Default, Deserialize)]
struct AutonomyFile {
    #[serde(default)]
    projects: BTreeMap<String, AutonomyEntry>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

/// `projects` の1つ。
#[derive(Debug, Deserialize)]
struct AutonomyEntry {
    enabled: bool,
    /// 聞かずに動かしてよいコマンド（書いたとおりの1つのコマンド）。
    #[serde(default)]
    commands: Vec<String>,
    /// Draft PR を出してよい merge 先。省くとマージキューの設定の `base`。
    #[serde(default)]
    pr_base: Option<String>,
    /// ビルドと試験を OS の囲いの中で動かす（#840）。中身は [`SandboxEntry`]。書き間違いで決まりの全部を
    /// 切にしないよう、分けて読む。
    #[serde(default)]
    sandbox: Option<serde_json::Value>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

/// `sandbox` の中身。`{}` でもよい。
#[derive(Debug, Deserialize)]
struct SandboxEntry {
    /// 書けるフォルダ（作業フォルダからの道のり）。
    #[serde(default = "build_folder")]
    write: Vec<String>,
    /// 足して見せるもの（絶対の道のりか、`~/` から）。読むだけ。
    #[serde(default)]
    read: Vec<String>,
    /// 囲いの外で動かすコマンド（書いたとおりの1つのコマンド）。
    #[serde(default)]
    outside: Vec<String>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

fn build_folder() -> Vec<String> {
    vec!["target".into()]
}

/// `sandbox` を読む。知らない欄の名前も返す。
fn read_sandbox(value: serde_json::Value) -> Result<(Sandbox, Vec<String>), String> {
    let entry: SandboxEntry = serde_json::from_value(value).map_err(|error| error.to_string())?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let read: Vec<PathBuf> = entry
        .read
        .iter()
        .map(|path| match (path.strip_prefix("~/"), &home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => path.into(),
        })
        .collect();
    let sandbox = Sandbox::new(&entry.write, &read, &entry.outside)?;
    Ok((sandbox, entry.unknown.into_keys().collect()))
}

/// 読んで確かめた設定。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkAutonomySettings {
    projects: BTreeMap<ProjectId, WorkAutonomy>,
    /// 読み飛ばした欄の名前（起動のときに知らせる）。
    pub ignored: Vec<String>,
    /// `sandbox` の書き間違い。その企画は、囲いに入れるはずのコマンドを毎回聞く。
    pub sandbox_errors: Vec<String>,
}

impl WorkAutonomySettings {
    /// 入れた企画（ID の順）。
    pub fn projects(&self) -> impl Iterator<Item = &ProjectId> {
        self.projects.keys()
    }

    /// 企画の決まり。入れていなければ `None`。
    pub fn of(&self, project: &ProjectId) -> Option<&WorkAutonomy> {
        self.projects.get(project)
    }

    /// 囲いを使う企画で、囲いを1つ作ってみる（企画の ID の順）。作れなければ、わけを返す。その企画は、
    /// 囲いに入れるはずのコマンドを毎回聞く。
    pub fn try_sandboxes(&mut self) -> Vec<(ProjectId, Option<String>)> {
        self.projects
            .iter_mut()
            .filter(|(_, autonomy)| autonomy.has_sandbox())
            .map(|(id, autonomy)| (id.clone(), autonomy.try_sandbox().map(String::from)))
            .collect()
    }

    /// 中身を読んで確かめる。
    ///
    /// - `bases`：企画の ID（設定にあるものすべて）→ マージキューの merge 先
    /// - `hidden`：囲いの中に見せない場所（Deck の保存先など）
    ///
    /// 設定にない企画、使えないコマンド、公開のブランチへの PR は誤りにする。
    pub fn read(
        text: &str,
        bases: &BTreeMap<String, BTreeSet<String>>,
        hidden: &[PathBuf],
    ) -> Result<Self, String> {
        let file: AutonomyFile = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let mut ignored: Vec<String> = file.unknown.into_keys().collect();
        let mut sandbox_errors = Vec::new();
        let mut projects = BTreeMap::new();
        for (project, entry) in file.projects {
            let Some(known) = bases.get(&project) else {
                return Err(format!(
                    "projects の企画 {project} は設定の projects にない"
                ));
            };
            ignored.extend(
                entry
                    .unknown
                    .into_keys()
                    .map(|key| format!("projects.{project}.{key}")),
            );
            // merge 先がリポジトリごとに違うときは決められないので、PR は聞く（`pr_base` で決められる）。
            let queue = known.first().filter(|_| known.len() == 1).cloned();
            let base = match entry.pr_base {
                Some(base) => Some(base),
                // マージキューが main に向いている企画では、PR はいつも聞く。
                None => queue.filter(|base| WorkAutonomy::new(Some(base)).is_ok()),
            };
            let mut autonomy = WorkAutonomy::new(base.as_deref())
                .and_then(|autonomy| autonomy.with_commands(&entry.commands))
                .map_err(|error| format!("企画 {project}: {error}"))?
                .with_read_dirs(dependency_sources());
            if let Some(value) = entry.sandbox {
                let sandbox = match read_sandbox(value) {
                    Ok((sandbox, unknown)) => {
                        ignored.extend(
                            unknown
                                .iter()
                                .map(|key| format!("projects.{project}.sandbox.{key}")),
                        );
                        sandbox.with_hidden(hidden.iter().cloned())
                    }
                    Err(error) => {
                        sandbox_errors.push(format!("企画 {project} の sandbox：{error}"));
                        Sandbox::unusable("設定（sandbox）に誤りがある")
                    }
                };
                autonomy = autonomy.with_sandbox(sandbox);
            }
            if entry.enabled {
                projects.insert(ProjectId(project), autonomy);
            }
        }
        Ok(Self {
            projects,
            ignored,
            sandbox_errors,
        })
    }
}

/// 作業フォルダの外でも読んでよい、依存のソース（crates.io から取ったもの）。
fn dependency_sources() -> Option<PathBuf> {
    let cargo = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cargo")))?;
    Some(cargo.join("registry/src"))
}

/// 設定のファイル（`config_path`）の隣の [`WORK_AUTONOMY_FILE`] を読む。ファイルがなければ空（切）。
pub fn load_work_autonomy(
    config_path: &Path,
    config: &FileConfig,
) -> Result<WorkAutonomySettings, String> {
    let path = config_path
        .parent()
        .unwrap_or(Path::new(""))
        .join(WORK_AUTONOMY_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorkAutonomySettings::default());
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut bases: BTreeMap<String, BTreeSet<String>> = config
        .projects
        .iter()
        .map(|project| (project.id.0.clone(), BTreeSet::new()))
        .collect();
    for queue in config.queue_repos() {
        bases.entry(queue.project.0).or_default().insert(queue.base);
    }
    // 設定のファイルの隣には、トークンなどがある。
    let mut hidden = vec![config.service().data_dir];
    let beside = config_path.ancestors().nth(1);
    hidden.extend(beside.and_then(|dir| dir.canonicalize().ok()));
    WorkAutonomySettings::read(&text, &bases, &hidden)
        .map_err(|error| format!("{}: {error}", path.display()))
}

impl Service {
    /// 企画ごとの設定。起動のときに1度だけ渡す。渡さなければ、どの企画も今までどおり。
    pub fn enable_work_autonomy(&self, settings: WorkAutonomySettings) -> Result<(), String> {
        self.work_autonomy
            .set(settings)
            .map_err(|_| "作業セッションの許可の設定はもう決めてある".to_string())
    }

    /// 作業セッションの起動の設定に、企画の決まりを重ねる。新しい起動・fork・起こし直しで、ほかの設定を
    /// 重ねたあとに呼ぶ。
    ///
    /// Deck が用意した worktree（push してよいブランチの記録があるもの）でだけ使う。手元の clone には、
    /// 利用者の作業が残っていることがあり、上書きすると戻せない。
    pub(super) fn apply_work_autonomy(
        &self,
        spec: &mut LaunchSpec,
        targets: &[BindingTarget],
    ) -> Result<(), ApiError> {
        let Some(settings) = self.work_autonomy.get() else {
            return Ok(());
        };
        if spec.role != SessionRole::Work || spec.remote.is_some() || settings.projects.is_empty() {
            return Ok(());
        }
        let project = {
            let state = lock(&self.inner).store.state()?;
            targets
                .first()
                .and_then(|target| project_of(target, &state.tracks))
                .cloned()
        };
        let Some(autonomy) = project.as_ref().and_then(|project| settings.of(project)) else {
            return Ok(());
        };
        if spec.push_branch.is_none() {
            eprintln!(
                "deck-service: {} は Deck が用意した作業フォルダでないので、今までの許可の規則で動かす",
                spec.cwd.display()
            );
            return Ok(());
        }
        spec.system_prompt_texts
            .push(deck_agent::autonomy_guide(autonomy));
        let (name, value) = deck_agent::KEEP_CWD_ENV;
        spec.env.push((name.into(), value.into()));
        let tools = self.screen_tools_of(spec);
        spec.autonomy = Some(autonomy.clone().with_deck_tools(tools));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bases(list: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
        list.iter()
            .map(|(project, bases)| {
                let bases = bases.iter().map(|base| base.to_string()).collect();
                (project.to_string(), bases)
            })
            .collect()
    }

    fn read(text: &str) -> Result<WorkAutonomySettings, String> {
        let bases = bases(&[
            ("p", &["develop"]),
            ("two", &["develop", "next"]),
            ("main", &["main"]),
            ("none", &[]),
        ]);
        WorkAutonomySettings::read(text, &bases, &["/data".into()])
    }

    fn base_of(settings: &WorkAutonomySettings, project: &str) -> Option<String> {
        let autonomy = settings.of(&ProjectId(project.into())).unwrap();
        autonomy.pr_base.clone()
    }

    #[test]
    fn projects_are_off_until_enabled() {
        assert_eq!(read("{}").unwrap(), WorkAutonomySettings::default());
        let off = read(r#"{"projects": {"p": {"enabled": false}}}"#).unwrap();
        assert_eq!(off.projects().count(), 0);
        let on = read(
            r#"{"projects": {"p": {"enabled": true, "commands": ["python3 x.py"], "note": 1},
                             "two": {"enabled": true}, "main": {"enabled": true},
                             "none": {"enabled": true, "pr_base": "dev"}},
                "later": 1}"#,
        )
        .unwrap();
        assert_eq!(on.projects().count(), 4);
        assert_eq!(on.ignored, ["later", "projects.p.note"]);
        assert_eq!(base_of(&on, "p").as_deref(), Some("develop"));
        assert_eq!(base_of(&on, "two"), None);
        assert_eq!(base_of(&on, "main"), None);
        assert_eq!(base_of(&on, "none").as_deref(), Some("dev"));
    }

    #[test]
    fn what_cannot_be_honoured_is_refused() {
        for text in [
            // 設定にない企画。
            r#"{"projects": {"q": {"enabled": true}}}"#,
            // 入れるかどうかを書いていない。
            r#"{"projects": {"p": {}}}"#,
            // 公開のブランチへの PR。
            r#"{"projects": {"p": {"enabled": true, "pr_base": "main"}}}"#,
            // 1つのコマンドでない。切っていても確かめる。
            r#"{"projects": {"p": {"enabled": true, "commands": ["a && b"]}}}"#,
            r#"{"projects": {"p": {"enabled": false, "commands": ["$(x)"]}}}"#,
            r#"{"projects": ["p"]}"#,
            "[]",
        ] {
            assert!(read(text).is_err(), "{text}");
        }
    }

    /// `sandbox` の書き間違いは、その企画の囲いだけを使えなくする。決まりの全部を切にはしない（切にすると、
    /// ビルドと試験が、Deck に聞かずに囲いなしで動く）。
    #[test]
    fn a_wrong_sandbox_breaks_only_itself() {
        let read_one = |sandbox: &str| {
            read(&format!(
                r#"{{"projects": {{"p": {{"enabled": true, "sandbox": {sandbox}}}, "two": {{"enabled": true}}}}}}"#
            ))
            .unwrap()
        };
        let p = ProjectId("p".into());
        for good in [
            "{}",
            r#"{"write": ["target", "web/dist"], "read": ["~/.nvm", "/opt/x"], "outside": ["just fmt"]}"#,
        ] {
            let settings = read_one(good);
            assert_eq!(settings.sandbox_errors, Vec::<String>::new());
            assert!(settings.of(&p).unwrap().has_sandbox());
            assert!(!settings.of(&ProjectId("two".into())).unwrap().has_sandbox());
        }
        let settings = read_one(r#"{"later": 1}"#);
        assert_eq!(settings.ignored, ["projects.p.sandbox.later"]);
        for bad in [
            "true",
            r#"{"write": "target"}"#,
            r#"{"write": ["../x"]}"#,
            r#"{"write": ["node_modules"]}"#,
            r#"{"read": ["x"]}"#,
            r#"{"outside": ["a && b"]}"#,
        ] {
            let mut settings = read_one(bad);
            assert_eq!(settings.sandbox_errors.len(), 1, "{bad}");
            assert_eq!(settings.projects().count(), 2);
            let tried = settings.try_sandboxes();
            assert!(
                matches!(tried.as_slice(), [(id, Some(_))] if *id == p),
                "{bad}：{tried:?}"
            );
        }
        // 省けば切。
        assert!(!read_one("null").of(&p).unwrap().has_sandbox());
    }

    #[test]
    fn the_file_is_not_a_config_field() {
        let error = FileConfig::parse(r#"{"work_autonomy": {}}"#).unwrap_err();
        assert!(error.contains("work_autonomy"), "{error}");
    }
}
