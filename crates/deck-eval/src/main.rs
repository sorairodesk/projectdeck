//! `deck-eval`：ゴールデンタスクを回して前回と比べ、合格の線を判定する（#217・#489）。
//! 使い方は `docs/evals.md`。

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use deck_eval::axes::render_axes;
use deck_eval::gates::{Gates, evaluate, render_gates};
use deck_eval::record::{RunRecord, compare, latest_in, render_comparison, render_run};
use deck_eval::run::{Claude, RunOptions, Variant, run_suite};
use deck_eval::task::load_suite;

const USAGE: &str = "\
使い方:
  deck-eval run [--fake | --claude PROGRAM] [--trials N] [--label 見出し]
                [--model M] [--effort E] [--permission-mode P]
                [--harness-dir COMMIT_DIR --harness NAME]
                [--tasks DIR] [--only a,b] [--out DIR]
                [--compare FILE | --no-compare] [--gates FILE] [--keep] [--strict]
  deck-eval compare BEFORE.json AFTER.json [--gates FILE] [--strict]

  run は課題（既定 evals/golden）を回し、結果を OUT/results/<fake|claude>/ に置いて、同じ所の
  ひとつ前の結果と比べ、合格の線（既定は課題の集まりの隣の gates.json、なければ既定値）を判定する。
  試行ごとの出来事の記録は OUT/results/<fake|claude>/traces/ に置く。
  --strict は悪化か不合格が1件でもあれば終了コード 2 にする。";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("compare") => compare_files(&args[1..]),
        Some("fake-claude") => {
            let Some(solution) = args.get(1) else {
                eprintln!("deck-eval fake-claude: solution.sh の道のりがない");
                return ExitCode::FAILURE;
            };
            let code = deck_eval::fake::main(Path::new(solution));
            return ExitCode::from(u8::try_from(code).unwrap_or(1));
        }
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("deck-eval: {message}");
            ExitCode::FAILURE
        }
    }
}

fn usage(message: &str) -> String {
    format!("{message}\n\n{USAGE}")
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    let mut fake = false;
    let mut program: Option<PathBuf> = None;
    let mut trials = 1u32;
    let mut label = "run".to_string();
    let mut variant = Variant::default();
    let mut harness_dir: Option<PathBuf> = None;
    let mut harness_name: Option<String> = None;
    let mut tasks_dir = PathBuf::from("evals/golden");
    let mut only = Vec::new();
    let mut out = PathBuf::from("target/deck-eval");
    let mut compare_with: Option<PathBuf> = None;
    let mut no_compare = false;
    let mut keep = false;
    let mut strict = false;
    let mut gates_path: Option<PathBuf> = None;

    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = || {
            rest.next()
                .cloned()
                .ok_or_else(|| usage(&format!("{arg} の値がない")))
        };
        match arg.as_str() {
            "--fake" => fake = true,
            "--keep" => keep = true,
            "--strict" => strict = true,
            "--no-compare" => no_compare = true,
            "--claude" => program = Some(PathBuf::from(value()?)),
            "--trials" => {
                trials = value()?
                    .parse()
                    .ok()
                    .filter(|n| (1..=20).contains(n))
                    .ok_or_else(|| usage("--trials は 1〜20"))?;
            }
            "--label" => label = value()?,
            "--model" => variant.model = Some(value()?),
            "--effort" => {
                let text = value()?;
                variant.effort = Some(
                    serde_json::from_value(serde_json::Value::String(text.clone()))
                        .map_err(|_| usage(&format!("知らない推論の強さ {text}")))?,
                );
            }
            "--permission-mode" => variant.permission_mode = Some(value()?),
            "--harness-dir" => harness_dir = Some(PathBuf::from(value()?)),
            "--harness" => harness_name = Some(value()?),
            "--tasks" => tasks_dir = PathBuf::from(value()?),
            "--only" => {
                only = value()?
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "--out" => out = PathBuf::from(value()?),
            "--compare" => compare_with = Some(PathBuf::from(value()?)),
            "--gates" => gates_path = Some(PathBuf::from(value()?)),
            other => return Err(usage(&format!("知らない指定 {other}"))),
        }
    }
    // 指定がなければ、課題の集まりの隣の gates.json（なければ既定値）。
    let gates_path = gates_path.unwrap_or_else(|| {
        tasks_dir
            .parent()
            .map_or_else(|| PathBuf::from("gates.json"), |dir| dir.join("gates.json"))
    });
    let gates = Gates::load_or_default(&gates_path)?;
    if fake && program.is_some() {
        return Err(usage("--fake と --claude は一緒に使えない"));
    }
    variant.harness = match (harness_dir, harness_name) {
        (Some(dir), Some(name)) => Some(deck_service::load_harness(&dir, &name)?),
        (None, None) => None,
        _ => return Err(usage("--harness-dir と --harness は一緒に指定する")),
    };
    let claude = if fake {
        let exe = std::env::current_exe()
            .map_err(|error| format!("自分の道のりが分からない: {error}"))?;
        Claude::Fake { exe }
    } else {
        Claude::Program(program.unwrap_or_else(|| PathBuf::from("claude")))
    };
    let kind = if fake { "fake" } else { "claude" };

    let tasks = load_suite(&tasks_dir, &only)?;
    let results = out.join("results").join(kind);
    let options = RunOptions {
        label,
        claude,
        variant,
        trials,
        work_root: out.join("work"),
        keep,
        results_dir: Some(results.clone()),
    };
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let record = run_suite(&tasks, &options, started, |line| eprintln!("{line}"))?;
    let saved = record.save(&results)?;

    let mut report = render_run(&record);
    report.push('\n');
    report.push_str(&render_axes(&record));
    let previous = if no_compare {
        None
    } else {
        compare_with.or_else(|| latest_in(&results, Some(&saved)))
    };
    let mut worse = 0;
    let before = previous.map(|path| RunRecord::load(&path)).transpose()?;
    if let Some(before) = &before {
        let comparison = compare(before, &record);
        worse = comparison.worse();
        report.push('\n');
        report.push_str(&render_comparison(before, &record, &comparison));
    } else if !no_compare {
        report.push_str("\n前回の結果がないので、今回を次の比べの基準にする。\n");
    }
    let gate_report = evaluate(&gates, before.as_ref(), &record);
    worse += gate_report.failed();
    report.push('\n');
    report.push_str(&render_gates(&gate_report));
    let report_path = saved.with_extension("md");
    std::fs::write(&report_path, &report)
        .map_err(|error| format!("{} に書けない: {error}", report_path.display()))?;
    println!("{report}");
    eprintln!("結果: {}", saved.display());
    Ok(if strict && worse > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

fn compare_files(args: &[String]) -> Result<ExitCode, String> {
    let mut files = Vec::new();
    let mut strict = false;
    let mut gates = Gates::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--strict" => strict = true,
            "--gates" => {
                let path = rest.next().ok_or_else(|| usage("--gates の値がない"))?;
                gates = Gates::load_or_default(Path::new(path))?;
            }
            other if other.starts_with("--") => {
                return Err(usage(&format!("知らない指定 {other}")));
            }
            other => files.push(PathBuf::from(other)),
        }
    }
    let [before, after] = files.as_slice() else {
        return Err(usage("compare には結果のファイルを2つ渡す"));
    };
    let before = RunRecord::load(before)?;
    let after = RunRecord::load(after)?;
    let comparison = compare(&before, &after);
    let gate_report = evaluate(&gates, Some(&before), &after);
    println!(
        "{}\n{}",
        render_comparison(&before, &after, &comparison),
        render_gates(&gate_report)
    );
    Ok(if strict && comparison.worse() + gate_report.failed() > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}
