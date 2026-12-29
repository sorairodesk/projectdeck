//! サービスが Codex を起こすための口（#90 設計 v2.9l 7.1・10章）。検査と、`config.toml` の書き直しを、ここだけに置く。

#![cfg(unix)]

use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deck_api::{AgentSession, HostId, SessionId};

use super::{
    BinaryRefusal, CodexAppServerExecutor, CodexProfile, HostIsolationCheck, InputDirs, InputLayer,
    InputRefusal, InputRefusalReason, KnownVersion, LaunchInputs, REQUIRED_CAPABILITIES,
    inspect_binary, render_config,
};
use crate::{
    Executor, LaunchKind, LaunchPreparationError, LaunchPreparationRequest, LaunchSpec, Supervision,
};

/// 管理者が置く設定の場所。
const ETC_CODEX: &str = "/etc/codex";

/// [`CodexDesk::open`] に渡すもの。
#[derive(Debug, Clone)]
pub struct CodexSetup {
    pub program: PathBuf,
    /// `CODEX_HOME` と `HOME` のほかに渡す環境変数。
    pub env: Vec<(String, String)>,
    /// Codex のフォルダを置く、Deck だけが使う場所。この上のフォルダは、もうあること。
    pub root: PathBuf,
    pub supervision: Supervision,
    /// 使ってよい版（[`super::KNOWN_VERSIONS`]）。
    pub known_versions: &'static [KnownVersion],
    /// ホストの隔離の確認。なければ断る。
    pub isolation: Option<Arc<dyn HostIsolationCheck>>,
}

/// Codex を使えない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexRefusal {
    Isolation,
    Supervision,
    Binary(BinaryRefusal),
    /// このフォルダを、本人だけが使えるフォルダとして用意できない。
    Folder(PathBuf),
    /// 道のりを、権限の型に字のとおりに書けない。
    FolderName,
}

/// 画面にも出すので、パスは入れない（起動の記録に出す）。
impl fmt::Display for CodexRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Isolation => f.write_str("この PC の隔離を、まだ確かめていない"),
            Self::Supervision => f.write_str("実行ごとの cgroup で動かせない"),
            Self::Binary(why) => {
                let why = format!("{why:?}");
                let name = why.split('(').next().unwrap_or_default();
                write!(f, "実行ファイルを確かめられない（{name}）")
            }
            Self::Folder(_) => {
                f.write_str("Codex 用のフォルダを、本人だけが使えるフォルダとして用意できない")
            }
            Self::FolderName => f.write_str(
                "Codex 用のフォルダの道のりに、使えない文字がある（* ? [ ] { } ! \\ か、UTF-8 でない字。data_dir を変えると使える）",
            ),
        }
    }
}

/// 起こす前の検査で断った理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexDenial {
    pub why: LaunchPreparationError,
    /// 断った入力の置き場所と名前。
    pub inputs: Vec<InputRefusal>,
}

/// [`CodexDenial`] の文に名前を出す、断った入力の数。
const SHOWN_INPUTS: usize = 5;

impl fmt::Display for CodexDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.why.as_str())?;
        if self.why == LaunchPreparationError::BinaryUnverified {
            f.write_str(
                "（実行ファイルが、Deck の起動のときから変わった。Deck を起動し直すと確かめ直す）",
            )?;
        }
        for input in self.inputs.iter().take(SHOWN_INPUTS) {
            let layer = match input.layer {
                InputLayer::CodexHome => "CODEX_HOME",
                InputLayer::Home => "HOME",
                InputLayer::Project => "作業フォルダ",
                InputLayer::MainWorktree => "作業フォルダの clone",
                InputLayer::EtcCodex => ETC_CODEX,
            };
            let why = match input.reason {
                InputRefusalReason::NotAllowed => "置いてよいと分かっていない",
                InputRefusalReason::Symlink => "リンク",
                InputRefusalReason::WrongKind => "ファイルかフォルダでない",
                InputRefusalReason::Unreadable => "ないか、読めない",
                InputRefusalReason::TooLarge => "数か大きさが上限を超えた",
                InputRefusalReason::Mismatch => "中身が決めたものと違う",
            };
            write!(f, "、{layer} の {:?}（{why}）", input.name)?;
        }
        match self.inputs.len().saturating_sub(SHOWN_INPUTS) {
            0 => Ok(()),
            rest => write!(f, "、ほか {rest} 件"),
        }
    }
}

/// 起こしてよいと分かった Codex。
#[derive(Debug, Clone)]
pub struct CodexDesk {
    executor: CodexAppServerExecutor,
    supervision: Supervision,
    dirs: InputDirs,
    known: &'static KnownVersion,
    /// 書きかけの `config.toml`。`CODEX_HOME` の外に置くので、途中で落ちて残っても、次の検査に当たらない。
    draft: PathBuf,
}

impl CodexDesk {
    /// 実行ファイルを全部読むので、サービスの起動のときに1回だけ呼ぶ。断るときは、フォルダを作らない。
    pub fn open(setup: CodexSetup) -> Result<Self, CodexRefusal> {
        let Some(isolation) = setup.isolation else {
            return Err(CodexRefusal::Isolation);
        };
        if setup.supervision != Supervision::ExecutionUnit {
            return Err(CodexRefusal::Supervision);
        }
        let binary = inspect_binary(&setup.program, setup.known_versions).map_err(|why| {
            eprintln!("deck-agent: {}: {why:?}", setup.program.display());
            CodexRefusal::Binary(why)
        })?;
        let profile = CodexProfile {
            known_versions: setup.known_versions,
            binary: Some(binary),
            env: setup.env,
            // 版の表に足すのは、その版でこの全部を確かめた後だけ。
            verified_capabilities: REQUIRED_CAPABILITIES.map(String::from).to_vec(),
            host_isolation: Some(isolation),
            ..CodexProfile::default()
        };
        Self::with_profile(profile, &setup.root, setup.supervision)
    }

    /// 検査を済ませたプロファイルから作る。[`Self::open`] のほかでは、試験だけが使う。
    #[doc(hidden)]
    pub fn with_profile(
        mut profile: CodexProfile,
        root: &Path,
        supervision: Supervision,
    ) -> Result<Self, CodexRefusal> {
        let known = profile.known();
        let known = known.ok_or(CodexRefusal::Binary(BinaryRefusal::UnknownVersion))?;
        let dirs = InputDirs {
            codex_home: root.join("default"),
            home: root.join("default-home"),
            etc_codex: ETC_CODEX.into(),
            etc_codex_sha256: None,
        };
        if known.profile().is_some() && dirs.private().is_none() {
            eprintln!("deck-agent: {}: 使えない文字がある", root.display());
            return Err(CodexRefusal::FolderName);
        }
        for dir in [root, &dirs.codex_home, &dirs.home] {
            private_dir(dir).map_err(|error| {
                eprintln!("deck-agent: {}: {error}", dir.display());
                CodexRefusal::Folder(dir.to_path_buf())
            })?;
        }
        profile.dirs = Some(dirs.clone());
        profile.approval_policy = known.approval_policy();
        Ok(Self {
            executor: CodexAppServerExecutor::new(profile),
            supervision,
            dirs,
            known,
            draft: root.join("config.toml.tmp"),
        })
    }

    pub fn executor(&self) -> CodexAppServerExecutor {
        self.executor.clone()
    }

    pub fn codex_home(&self) -> &Path {
        &self.dirs.codex_home
    }

    pub fn version(&self) -> &'static str {
        self.known.version
    }

    /// 起こした Codex の権限の上限（[`KnownVersion::permission_limit`]）。
    pub fn permission_limit(&self) -> serde_json::Value {
        self.known.permission_limit()
    }

    /// `spec` を起こしてよいか。`config.toml` は [`Self::configure`] で書くので、違っていても断らない。起こすときに、
    /// もう一度全部を見る。
    pub fn examine(&self, spec: &LaunchSpec) -> Result<LaunchInputs, CodexDenial> {
        let inputs = self.executor.inspect_launch(spec);
        let refusals = inputs.iter().flat_map(|inputs| inputs.refusals.clone());
        let refusals: Vec<_> = refusals.collect();
        let binary = self.executor.profile.binary.as_ref();
        let admitted = match binary.is_some_and(|binary| binary.is_unchanged()) {
            false => Err(LaunchPreparationError::BinaryUnverified),
            true => self.executor.admit(&LaunchPreparationRequest {
                spec,
                kind: LaunchKind::Start,
                supervision: self.supervision,
                inputs,
                resume: None,
            }),
        };
        let admitted = admitted.and_then(|prepared| {
            let inputs = prepared.inputs;
            inputs.ok_or(LaunchPreparationError::ApprovalPolicyRejected)
        });
        admitted.map_err(|why| CodexDenial {
            why,
            inputs: match why {
                LaunchPreparationError::ApprovalPolicyRejected => refusals,
                _ => Vec::new(),
            },
        })
    }

    /// `config.toml` を `spec` のものに書き直す。同時に動かす Codex は1つなので、前の会話の分は残さない。
    pub fn configure(&self, spec: &LaunchSpec) -> io::Result<()> {
        let cwd = spec.run_dir().to_str().ok_or(ErrorKind::InvalidInput)?;
        let config = render_config(self.known, &self.dirs, &[cwd]);
        let config = config.ok_or(ErrorKind::InvalidInput)?;
        match fs::remove_file(&self.draft) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.draft)?;
        file.write_all(config.as_bytes())?;
        file.sync_all()?;
        fs::rename(&self.draft, self.dirs.codex_home.join("config.toml"))
    }

    /// 起こす前に残す、セッションの記録。
    pub fn record(&self, spec: &LaunchSpec, id: SessionId, host: HostId) -> AgentSession {
        self.executor.session(spec, id, host, 0).snapshot()
    }
}

/// 本人だけが使えるフォルダにする。もうあるものの権限は直さず、違えば断る。
pub fn private_dir(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let meta = fs::symlink_metadata(dir)?;
    let mine = meta.uid() == rustix::process::getuid().as_raw();
    if meta.is_dir() && mine && meta.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(io::Error::new(
        ErrorKind::PermissionDenied,
        "リンクか、ほかの人も使えるフォルダ",
    ))
}

#[cfg(test)]
mod tests {
    use super::super::Approvals;
    use super::*;
    use crate::testing::TempDir;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Debug)]
    struct Isolated;

    impl HostIsolationCheck for Isolated {
        fn verified(&self, _cwd: &Path) -> bool {
            true
        }
    }

    static KNOWN: [KnownVersion; 1] = [KnownVersion {
        version: "0.177.4",
        sha256: "x",
        codex_home: &[],
        settings: &[],
        ignored: &[],
        approvals: Approvals::Asked,
    }];

    fn known_profile(program: &Path) -> CodexProfile {
        CodexProfile {
            known_versions: &KNOWN,
            binary: Some(super::super::VerifiedBinary {
                path: program.to_path_buf(),
                version: KNOWN[0].version,
                sha256: KNOWN[0].sha256.into(),
                identity: (&fs::metadata(program).unwrap()).into(),
            }),
            ..CodexProfile::default()
        }
    }

    /// 足りないものごとの理由で断り、断るときは何も作らない。
    #[test]
    fn a_refusal_leaves_nothing_behind() {
        let dir = TempDir::new();
        let program = dir.path().join("codex");
        fs::write(&program, "#!/bin/sh\n").unwrap();
        let setup = CodexSetup {
            program,
            env: Vec::new(),
            root: dir.path().join("codex-home"),
            supervision: Supervision::ExecutionUnit,
            known_versions: crate::KNOWN_VERSIONS,
            isolation: Some(Arc::new(Isolated)),
        };
        let refused = |setup: CodexSetup| {
            let why = CodexDesk::open(setup.clone()).unwrap_err();
            assert!(!setup.root.exists(), "{why}");
            why
        };
        let binary = refused(setup.clone());
        assert!(matches!(binary, CodexRefusal::Binary(_)), "{binary:?}");
        let process_wide = CodexSetup {
            supervision: Supervision::ProcessWide,
            ..setup.clone()
        };
        assert_eq!(refused(process_wide), CodexRefusal::Supervision);
        let unisolated = CodexSetup {
            isolation: None,
            ..setup
        };
        assert_eq!(refused(unisolated), CodexRefusal::Isolation);
    }

    /// フォルダは本人だけのものにする。もうあるものがそうでなければ、直さずに断る。
    #[test]
    fn the_folders_are_private() {
        let dir = TempDir::new();
        let program = dir.path().join("codex");
        fs::write(&program, "").unwrap();
        let root = dir.path().join("codex-home");
        let open = || {
            CodexDesk::with_profile(known_profile(&program), &root, Supervision::ExecutionUnit)
                .map(|_| ())
        };
        open().unwrap();
        let folders = [&root, &root.join("default"), &root.join("default-home")];
        for folder in folders {
            assert_eq!(fs::metadata(folder).unwrap().mode() & 0o777, 0o700);
        }
        open().unwrap();
        for folder in folders {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o750)).unwrap();
            assert_eq!(open(), Err(CodexRefusal::Folder(folder.clone())));
            assert_eq!(fs::metadata(folder).unwrap().mode() & 0o777, 0o750);
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let home = root.join("default-home");
        fs::rename(&home, dir.path().join("other")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("other"), &home).unwrap();
        assert_eq!(open(), Err(CodexRefusal::Folder(home)));
    }
}
