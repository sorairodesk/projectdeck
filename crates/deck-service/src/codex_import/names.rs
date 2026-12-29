//! 名前で分ける表。大文字小文字は区別しない。
//!
//! 「あとで動く」は、名前を1つずつ挙げると、綴りの違い（`.yml` と `.yaml`）や新しい道具で抜ける。形で決まるものは
//! 広く当て、[`FILES`] には、形では分からないものだけを書く。

use std::collections::HashMap;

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

/// 台本や本番の設定を置くフォルダ。中のものは全部。
const FOLDERS: &[&str] = &["ci", "deploy", "script", "scripts"];

const FILES: &[&str] = &[
    // エージェントへの指示
    "agents.md",
    "agents.override.md",
    "claude.md",
    "claude.local.md",
    "gemini.md",
    "opencode.json",
    // ビルドと試験の台本と、台本を呼ぶ設定
    "build.rs",
    "cmakelists.txt",
    "composer.json",
    "configure",
    "conftest.py",
    "deno.json",
    "gradlew",
    "gruntfile.js",
    "gulpfile.js",
    "mvnw",
    "noxfile.py",
    "package.json",
    "package.swift",
    "pom.xml",
    "setup.cfg",
    "setup.py",
    "tox.ini",
    "turbo.json",
    "brewfile",
    "fastfile",
    "gemfile",
    "gnumakefile",
    "justfile",
    "podfile",
    "procfile",
    "rakefile",
    "taskfile",
    "tiltfile",
    "vagrantfile",
    // 依存の先
    "go.mod",
    "go.sum",
    "go.work",
    "npm-shrinkwrap.json",
    "package.resolved",
];

const STARTS: &[&str] = &[
    "containerfile",
    "dockerfile",
    "jenkinsfile",
    "makefile",
    "requirements-",
    "rust-toolchain",
    "tsconfig",
];

const ENDS: &[&str] = &[
    // 道具と CI の設定。`docker-compose.yaml`・`lefthook.yml`・`Cargo.toml` など
    ".toml",
    ".yaml",
    ".yml",
    // 台本。実行の印がなくても `sh x.sh` で動く
    ".bash",
    ".bat",
    ".cmd",
    ".command",
    ".fish",
    ".ps1",
    ".sh",
    ".zsh",
    // ビルド
    ".bazel",
    ".bzl",
    ".cmake",
    ".dockerfile",
    ".gemspec",
    ".gradle",
    ".gradle.kts",
    ".mk",
    ".nix",
    ".podspec",
    ".tf",
    // IDE のプロジェクト。ビルドのときに動くコマンドを書ける
    ".pbxproj",
    ".xcconfig",
    ".csproj",
    ".vcxproj",
    ".props",
    ".targets",
    // 裏で動かす決まり
    ".service",
    ".timer",
    // 依存の先
    "-lock.json",
    ".lock",
    ".lockb",
    "requirements.txt",
];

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

/// あとで動くか、道具やエージェントの動きを変えるもの。
pub(super) fn runs_later(path: &str) -> bool {
    let mut names: Vec<String> = path.split('/').map(folded).collect();
    // `.` で始まる名前は、ほとんどが道具の設定（`.github/`・`.envrc`・`.gitignore`）。
    if names.iter().any(|name| name.starts_with('.')) {
        return true;
    }
    let file = names.pop().unwrap_or_default();
    FILES.contains(&file.as_str())
        || STARTS.iter().any(|start| file.starts_with(start))
        || ENDS.iter().any(|end| file.ends_with(end))
        // `vite.config.ts` など。
        || file.contains(".config.")
        || names.iter().any(|name| FOLDERS.contains(&name.as_str()))
}

/// 大文字小文字だけが違う名前を探す木。深い道のりが続いても量が膨らまないように、道のりの全部は持たない。
#[derive(Default)]
pub(super) struct Twins {
    /// （親の番号、比べる形の名前）→ 見た名前。
    seen: HashMap<(usize, String), Name>,
}

struct Name {
    number: usize,
    first: String,
    /// 違う綴りもあった。
    twin: bool,
}

impl Twins {
    pub(super) fn add(&mut self, path: &str) {
        let mut parent = 0;
        for name in path.split('/') {
            let number = self.seen.len() + 1;
            let seen = self.seen.entry((parent, folded(name)));
            let seen = seen.or_insert_with(|| Name {
                number,
                first: name.into(),
                twin: false,
            });
            seen.twin |= seen.first != name;
            parent = seen.number;
        }
    }

    /// `path` か、その途中のフォルダに、大文字小文字だけが違う相手がいるか。
    pub(super) fn has(&self, path: &str) -> bool {
        let mut parent = 0;
        path.split('/').any(|name| {
            let Some(seen) = self.seen.get(&(parent, folded(name))) else {
                return false;
            };
            parent = seen.number;
            seen.twin
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_runs_later_is_found_by_its_shape() {
        for path in [
            "crates/web/build.sh",
            "deploy/prod/entry.json",
            "apps/apple/project.yml",
            "apps/apple/scripts/install",
            "docker-compose.yaml",
            "docker-compose.override.yml",
            "compose.override.yaml",
            "Taskfile.yaml",
            "lefthook.yaml",
            "mise.local.toml",
            ".mise/tasks/x",
            "settings.gradle.kts",
            "gradlew",
            "gradlew.bat",
            "Dockerfile.dev",
            "rules.mk",
            "vite.config.ts",
            "tsconfig.build.json",
            ".gemini/settings.json",
            ".claude-plugin/plugin.json",
            ".windsurf/rules",
            "opencode.json",
            ".forgejo/workflows/x",
            "bitbucket-pipelines.yml",
            ".woodpecker.yml",
            "Cargo.lock",
            "sub/package-lock.json",
            "pnpm-lock.yaml",
            "requirements-dev.txt",
            "App.xcodeproj/project.pbxproj",
            "Config/Release.xcconfig",
            "src/App.csproj",
            "src/App.vcxproj",
            "Directory.Build.props",
            "Directory.Build.targets",
        ] {
            assert!(runs_later(path), "{path}");
        }
    }

    /// 普通の企画の差分が、全部目立ってしまわない。
    #[test]
    fn ordinary_sources_are_not_marked() {
        for path in [
            "crates/web/src/build.rs.md",
            "src/main.rs",
            "src/bin/tool.rs",
            "src/ci.rs",
            "src/deploy.rs",
            "src/hooks/useScript.ts",
            "src/lock.rs",
            "src/config.ts",
            "src/compose.rs",
            "app/page.tsx",
            "app/style.css",
            "index.html",
            "locales/ja.json",
            "migrations/001.sql",
            "tests/api/main.rs",
            "docs/requirements.md",
            "README.md",
        ] {
            assert!(!runs_later(path), "{path}");
        }
    }
}
