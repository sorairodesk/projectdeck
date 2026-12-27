//! 名前で分ける表。大文字小文字は区別しない。

use crate::hidden::is_hidden;

/// どの深さでも取り込まない名前。フォルダなら、その中も。
const RESERVED: &[&str] = &[
    ".claude",
    ".mcp.json",
    ".codex",
    ".agents",
    ".deck",
    ".git",
    ".gitmodules",
];

/// 中のものが全部、あとで動くか、道具の動きを変えるフォルダ。
const FOLDERS: &[&str] = &[
    ".github",
    ".gitlab",
    ".circleci",
    ".buildkite",
    ".cargo",
    ".githooks",
    ".husky",
    ".vscode",
    ".idea",
    ".zed",
    ".devcontainer",
    ".cursor",
];

/// あとで動くか、道具やエージェントの動きを変えるファイル。
const FILES: &[&str] = &[
    // エージェントへの指示
    "agents.md",
    "agents.override.md",
    "claude.md",
    "claude.local.md",
    "gemini.md",
    ".cursorrules",
    // git
    ".gitattributes",
    ".gitignore",
    // CI
    ".gitlab-ci.yml",
    ".travis.yml",
    "azure-pipelines.yml",
    "jenkinsfile",
    // ビルドの台本と、台本を呼ぶ設定
    "build.rs",
    "cargo.toml",
    "package.json",
    "package.swift",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "conftest.py",
    "makefile",
    "gnumakefile",
    "cmakelists.txt",
    "justfile",
    "taskfile.yml",
    "rakefile",
    "gemfile",
    "dockerfile",
    "containerfile",
    "docker-compose.yml",
    "compose.yaml",
    "compose.yml",
    "build.gradle",
    "build.gradle.kts",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnpmfile.cjs",
    // フォルダに入っただけで動くもの、フックの設定
    ".envrc",
    "mise.toml",
    ".mise.toml",
    "lefthook.yml",
    ".lefthook.yml",
    ".pre-commit-config.yaml",
];

const STARTS: &[&str] = &["rust-toolchain"];

/// 名前1つを、比べる形にする。大文字小文字を区別しないディスクで同じ名前になるものを、同じにする。見えない文字は、
/// 比べるときに飛ばすディスクがある。
fn folded(name: &str) -> String {
    let shown = name.chars().filter(|c| !is_hidden(*c));
    shown.collect::<String>().to_uppercase().to_lowercase()
}

pub(super) fn is_reserved(path: &str) -> bool {
    path.split('/')
        .any(|name| RESERVED.contains(&folded(name).as_str()))
}

pub(super) fn runs_later(path: &str) -> bool {
    let mut names: Vec<String> = path.split('/').map(folded).collect();
    let file = names.pop().unwrap_or_default();
    FILES.contains(&file.as_str())
        || STARTS.iter().any(|start| file.starts_with(start))
        || names.iter().any(|name| FOLDERS.contains(&name.as_str()))
}
