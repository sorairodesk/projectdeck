//! この crate のテストで使う、決めた応答を返す [`CommandRunner`]。

use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::Mutex;

use crate::{CommandOutput, CommandRunner, GH_CONFIG_DIR, SourceError};

/// コマンドの行（`program arg…`）ごとに応答を決める。決めていない行は失敗にする。
#[derive(Default)]
pub(crate) struct FakeRunner {
    responses: HashMap<String, Result<CommandOutput, SourceError>>,
    /// `GH_CONFIG_DIR`（`CLAUDE_CONFIG_DIR`）ごとの応答。決めてあれば `responses` より先に使う。
    responses_in: HashMap<(String, Option<String>), Result<CommandOutput, SourceError>>,
    pub calls: Mutex<Vec<String>>,
    /// 呼び出しごとに渡された `GH_CONFIG_DIR` か `CLAUDE_CONFIG_DIR`（`calls` と同じ順）。渡されなければ `None`。
    pub dirs: Mutex<Vec<Option<String>>>,
}

impl FakeRunner {
    pub fn respond(mut self, line: &str, response: Result<CommandOutput, SourceError>) -> Self {
        self.responses.insert(line.to_string(), response);
        self
    }

    /// `GH_CONFIG_DIR` が `dir`（`None` は渡さない）の呼び出しだけの応答。
    pub fn respond_in(
        mut self,
        line: &str,
        dir: Option<&str>,
        response: Result<CommandOutput, SourceError>,
    ) -> Self {
        self.responses_in
            .insert((line.to_string(), dir.map(str::to_string)), response);
        self
    }

    pub fn ok(self, line: &str, stdout: &str) -> Self {
        self.respond(
            line,
            Ok(CommandOutput {
                code: Some(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
            }),
        )
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        self.run_env(program, args, &[])
    }

    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<CommandOutput, SourceError> {
        let line = format!("{program} {}", args.join(" "));
        let dir = env
            .iter()
            .find(|(key, _)| *key == GH_CONFIG_DIR || *key == crate::claude::CLAUDE_CONFIG_DIR)
            .map(|(_, value)| value.to_string_lossy().into_owned());
        // 2つの記録を同じ順にするため、両方のロックを取ってから足す。
        let mut calls = self.calls.lock().unwrap();
        let mut dirs = self.dirs.lock().unwrap();
        calls.push(line.clone());
        dirs.push(dir.clone());
        drop((calls, dirs));
        let key = (line, dir);
        self.responses_in
            .get(&key)
            .or_else(|| self.responses.get(&key.0))
            .cloned()
            .unwrap_or_else(|| panic!("応答を決めていないコマンド: {}", key.0))
    }
}

/// `Box<dyn CommandRunner>` を受け取る型に渡したあとも、呼び出しの記録を読めるようにする。
impl CommandRunner for std::sync::Arc<FakeRunner> {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        (**self).run(program, args)
    }

    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<CommandOutput, SourceError> {
        (**self).run_env(program, args, env)
    }
}
