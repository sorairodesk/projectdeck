//! この crate のテストで使う、決めた応答を返す [`CommandRunner`]。

use std::collections::HashMap;
use std::sync::Mutex;

use crate::{CommandOutput, CommandRunner, SourceError};

/// コマンドの行（`program arg…`）ごとに応答を決める。決めていない行は失敗にする。
#[derive(Default)]
pub(crate) struct FakeRunner {
    responses: HashMap<String, Result<CommandOutput, SourceError>>,
    pub calls: Mutex<Vec<String>>,
}

impl FakeRunner {
    pub fn respond(mut self, line: &str, response: Result<CommandOutput, SourceError>) -> Self {
        self.responses.insert(line.to_string(), response);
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
        let line = format!("{program} {}", args.join(" "));
        self.calls.lock().unwrap().push(line.clone());
        self.responses
            .get(&line)
            .cloned()
            .unwrap_or_else(|| panic!("応答を決めていないコマンド: {line}"))
    }
}
