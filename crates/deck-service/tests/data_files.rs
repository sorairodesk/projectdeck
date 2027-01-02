//! deck-service が `<data_dir>` の直下に作る名前が、写しの一覧（`deck_store::DATA_FILES`）か写さない一覧
//! （`deck_store::NOT_COPIED`）のどちらかに入っているかを確かめる（#631）。
//!
//! 新しいデータの置き場所を足して一覧に足し忘れると、バックアップで「知らない名前」になり、写されない。
//! ここでは `src/` の中の `data_dir.join(…)` を拾い、引数が文字列ならその名前、定数ならその定数の値を
//! 名前として、どちらかの一覧にあるかを見る。読み解けない引数は落として、人が確かめるようにする。
//!
//! `data_dir` の下の別のファイルの横に置くもの（`with_file_name`）は拾えないので、使っている場所の数を
//! 決めておき、増えたら落とす（足した人が、data_dir の直下かどうかを確かめて [`BESIDE`] に足す）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 別のファイルの横（`with_file_name`）に置く、data_dir の直下の名前。
const BESIDE: &[(&str, &str)] = &[
    // `cloud.json` の横の窓口の状態。
    ("service/cloud.rs", "gateway.json"),
    // 同じく `cloud.json` の横の、窓口の出来事の控え（#646）。
    ("service/cloud.rs", "gateway-events.json"),
    // 同じく `cloud.json` の横の、窓口から読んでよい企画（#646）。
    ("service/cloud.rs", "gateway-reads.json"),
    // 同じく `cloud.json` の横の、窓口から届いた判断待ちの答え（#791）。
    ("service/cloud.rs", "gateway-answers.json"),
    // `claude-account-choices.json` の横の、アカウントの枠切れの記録（#683）。
    ("service/claude_account.rs", "claude-account-limits.json"),
    // `notifications.json` の横の、判断待ちの最初の知らせの覚え（#1850）。
    ("devices/notifications.rs", "attention-pushes.json"),
    // `measurement-contracts.json` の横の、候補ごとの計測の結果（#205）。
    ("service/measurement.rs", "measurement-results.jsonl"),
    // `review-findings.jsonl` の横の、独立レビューの費用の記録（#2832）。
    ("service/merge_queue/review_costs.rs", "review-costs.jsonl"),
];

/// `with_file_name` を使っているファイルと回数。どれも確かめ済み。
/// - `config.rs`・`gh_gate.rs`・`otel.rs`：設定ファイルの横（data_dir ではない）。
/// - `devices/notifications.rs`：`notifications.json` の横の `attention-pushes.json`（[`BESIDE`]）。
/// - `service/cloud.rs`：`cloud.json` の横の `gateway.json`・`gateway-events.json`・`gateway-reads.json`・
///   `gateway-answers.json`（[`BESIDE`]）。
/// - `service/claude_account.rs`：`claude-account-choices.json` の横の `claude-account-limits.json`（[`BESIDE`]）。
/// - `service/dot_workers.rs`：`coordinators/` の中（写す `coordinators` に含まれる）。
/// - `service/measurement.rs`：`measurement-contracts.json` の横の `measurement-results.jsonl`（[`BESIDE`]）。
/// - `service/merge_queue/review_costs.rs`：`review-findings.jsonl` の横の `review-costs.jsonl`（[`BESIDE`]）。
const WITH_FILE_NAME: &[(&str, usize)] = &[
    ("config.rs", 1),
    ("devices/notifications.rs", 1),
    ("gh_gate.rs", 1),
    ("otel.rs", 1),
    ("service/claude_account.rs", 1),
    ("service/cloud.rs", 4),
    ("service/dot_workers.rs", 1),
    ("service/measurement.rs", 1),
    ("service/merge_queue/review_costs.rs", 1),
];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `const NAME: &str = "値";` を拾う（同じ名前が別の値で2回あれば、どちらも残して後で落とす）。
fn constants(text: &str, out: &mut BTreeMap<String, Vec<String>>) {
    for line in text.lines() {
        let Some(rest) = line.trim_start().split("const ").nth(1) else {
            continue;
        };
        let Some((name, value)) = rest.split_once(": &str = \"") else {
            continue;
        };
        let Some((value, _)) = value.split_once('"') else {
            continue;
        };
        let values = out.entry(name.trim().to_string()).or_default();
        if !values.iter().any(|v| v == value) {
            values.push(value.to_string());
        }
    }
}

/// `data_dir.join(` の後ろの引数（対の `)` まで）を返す。
fn join_arguments(text: &str) -> Vec<String> {
    const NEEDLE: &str = "data_dir.join(";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(NEEDLE) {
        rest = &rest[at + NEEDLE.len()..];
        let mut depth = 1;
        let mut end = 0;
        for (i, c) in rest.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                end = i;
                break;
            }
        }
        out.push(rest[..end].trim().trim_end_matches(',').trim().to_string());
    }
    out
}

/// テストのためだけのコード（`#[cfg(test)]` の下と `tests.rs`）は見ない。
fn without_tests(path: &Path, text: &str) -> Option<String> {
    if path.file_name().is_some_and(|n| n == "tests.rs")
        || path.components().any(|c| c.as_os_str() == "tests")
    {
        return None;
    }
    Some(match text.find("#[cfg(test)]") {
        Some(at) => text[..at].to_string(),
        None => text.to_string(),
    })
}

#[test]
fn every_name_under_data_dir_is_either_copied_or_left_out_on_purpose() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    files.sort();

    let mut consts = BTreeMap::new();
    let mut texts = Vec::new();
    for path in &files {
        let text = fs::read_to_string(path).unwrap();
        constants(&text, &mut consts);
        let relative = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if let Some(text) = without_tests(path, &text) {
            texts.push((relative, text));
        }
    }

    let known = |name: &str| {
        deck_store::DATA_FILES.contains(&name) || deck_store::NOT_COPIED.contains(&name)
    };
    let mut problems = Vec::new();
    let mut seen = 0;
    for (file, text) in &texts {
        for argument in join_arguments(text) {
            seen += 1;
            let name = if let Some(literal) = argument.strip_prefix('"') {
                vec![literal.trim_end_matches('"').to_string()]
            } else {
                let ident = argument.rsplit("::").next().unwrap_or(&argument);
                match consts.get(ident) {
                    Some(values) if values.len() == 1 => values.clone(),
                    _ => {
                        problems.push(format!(
                            "{file}: data_dir.join({argument}) の名前を読み解けない（文字列か `const 名前: &str` にする）"
                        ));
                        continue;
                    }
                }
            };
            for name in name {
                // 下の階層（"a/b"）は、いちばん上の名前で見る。
                let top = name.split('/').next().unwrap_or(&name);
                if !known(top) {
                    problems.push(format!(
                        "{file}: data_dir の `{top}` が deck-store の DATA_FILES にも NOT_COPIED にもない"
                    ));
                }
            }
        }
        let count = text.matches("with_file_name(").count();
        let expected = WITH_FILE_NAME
            .iter()
            .find(|(f, _)| f == file)
            .map_or(0, |(_, n)| *n);
        if count != expected {
            problems.push(format!(
                "{file}: with_file_name が {count} 回（確かめ済みは {expected} 回）。data_dir の直下に置くなら BESIDE と deck-store の一覧に足す"
            ));
        }
    }
    for (file, name) in BESIDE {
        if !known(name) {
            problems.push(format!(
                "{file}: data_dir の `{name}` が deck-store の DATA_FILES にも NOT_COPIED にもない"
            ));
        }
    }
    assert!(
        seen > 20,
        "data_dir.join を {seen} 個しか拾えていない（拾い方が壊れている）"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
