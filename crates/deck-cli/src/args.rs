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

/// 値を取らない指定（`--json` など）を引数から抜き出す。`--名前 値` の値の位置にある同じ文字列は
/// 値のまま残す（`--text --json` の `--json` は答えの文）。残りの引数と、指定があったかを返す。
pub(crate) fn take_flag(args: &[String], flag: &str) -> (Vec<String>, bool) {
    let (rest, [found]) = take_flags(args, [flag]);
    (rest, found)
}

/// 値を取らない指定をまとめて抜き出す。1つずつ [`take_flag`] で抜くと、まだ抜いていない指定
/// （`--all --json` の `--all`）を値を取る指定と見て、その次の指定を値として残してしまうので、
/// 値を取らない指定が2つ以上あるコマンドはこちらを使う。
pub(crate) fn take_flags<const N: usize>(
    args: &[String],
    flags: [&str; N],
) -> (Vec<String>, [bool; N]) {
    let mut rest = Vec::with_capacity(args.len());
    let mut found = [false; N];
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(i) = flags.iter().position(|flag| arg == flag) {
            found[i] = true;
            continue;
        }
        rest.push(arg.clone());
        if arg.starts_with("--")
            && let Some(value) = iter.next()
        {
            rest.push(value.clone());
        }
    }
    (rest, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn flag_is_taken_but_a_value_that_looks_like_it_stays() {
        let (rest, found) = take_flag(&strings(&["--json", "--id", "a"]), "--json");
        assert!(found);
        assert_eq!(rest, strings(&["--id", "a"]));
        let (rest, found) = take_flag(&strings(&["--text", "--json"]), "--json");
        assert!(!found);
        assert_eq!(rest, strings(&["--text", "--json"]));
        let (rest, found) = take_flag(&strings(&["--id", "a", "--json"]), "--json");
        assert!(found);
        assert_eq!(rest, strings(&["--id", "a"]));
    }

    #[test]
    fn flags_are_taken_together_in_any_order() {
        let (rest, [json, all]) = take_flags(
            &strings(&["--all", "--json", "--id", "a"]),
            ["--json", "--all"],
        );
        assert!(json && all);
        assert_eq!(rest, strings(&["--id", "a"]));
        let (rest, [json, all]) = take_flags(
            &strings(&["--text", "--all", "--json"]),
            ["--json", "--all"],
        );
        assert!(json && !all);
        assert_eq!(rest, strings(&["--text", "--all"]));
    }
}
