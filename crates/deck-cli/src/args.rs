//! コマンドの引数の読み方の共通部分。

use std::path::PathBuf;

use crate::CliError;

/// 引数を前から読み、`--名前 値` の組を並んだ順に `apply` へ渡す。`apply` が偽を返した指定は
/// 知らない指定として断る。`allow_file` が真なら、`--` で始まらない引数を1つだけファイルとして
/// 受け取って返す。偽なら、そうした引数も指定の名前として読む。
pub(crate) fn split(
    args: &[String],
    allow_file: bool,
    usage: &impl Fn(&str) -> CliError,
    mut apply: impl FnMut(&str, String) -> bool,
) -> Result<Option<PathBuf>, CliError> {
    let mut file = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if allow_file && !arg.starts_with("--") {
            if file.replace(PathBuf::from(arg)).is_some() {
                return Err(usage("ファイルは1つにする"));
            }
            continue;
        }
        let value = rest
            .next()
            .ok_or_else(|| usage(&format!("{arg} の値がない")))?
            .clone();
        if !apply(arg, value) {
            return Err(usage(&format!("知らない指定 {arg}")));
        }
    }
    Ok(file)
}
