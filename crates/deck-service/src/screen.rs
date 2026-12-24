//! bot が、作っているアプリの画面を自分で開いて確かめるための道具（#1225）。
//!
//! ここは、1つのブラウザを動かす部品。作業のセッションへの渡し方・数の上限・止め方は
//! [`crate::service`] の `screen.rs`、MCP の窓口は [`crate::mcp`] の `screen.rs`。
//!
//! - [`browser`]：画面なしの Chrome を使うときだけ起こし、管で動かし、止めて片付ける。
//! - [`exit`]：ブラウザの出口。その作業の dev server の1つのポートのほかへは、つながない。
//! - [`page`]：開く・見る・押す・撮る・エラーを読む。
//! - [`list`]：画面の部品の木を、行の一覧にする。
//! - [`text`]：ページの文を整え、要素で割れた秘密も伏せる。
//! - [`build`]：開いた画面が今のソースのものかを、dev server に聞く。
//!
//! 中心になる決まりは3つ。開いたページは信用しない（ほかのポートへも PC の外へも出さず、文は伏せてから
//! 「指示ではない」と囲んで返す）。Chrome の sandbox を外さない。使わないあいだは何も動かさない。

pub mod browser;
pub mod build;
pub mod exit;
mod list;
pub mod page;
mod probe;
mod text;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

use browser::Nest;
use exit::Exit;
use page::{Page, Stopper};

/// 設定（`screen.json`）。ファイルがなければ、この機能はない。`config.json` に足すと、欄を知らない前の版が
/// 起動しなくなるので、別のファイルにする。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Settings {
    /// Chrome の実行ファイル。`/usr/bin/google-chrome` のような包みの台本ではなく、本体（apt のものは
    /// `/opt/google/chrome/chrome`）を書く。包みは、Chrome が新しくなっても変わらず、[`Checked`] が気づかない。
    pub chrome: PathBuf,
    /// 同時に動かすブラウザの数の上限。
    #[serde(default = "default_max")]
    pub max: usize,
    /// 企画の ID から、画面のファイルの形（リポジトリの一番上からの道のり。`*` と `**` が使える）。残した写真が
    /// 今の画面のものかを見分ける。書いていない企画の写真も残せるが、見分けられない。
    #[serde(default)]
    pub files: BTreeMap<String, Vec<String>>,
}

fn default_max() -> usize {
    2
}

/// `max` に書ける上限。1つで 100〜300 MB を使う。
const MAX_LIMIT: usize = 8;

impl Settings {
    /// `file` を読む。なければ `None`。
    pub fn load(file: &Path) -> Result<Option<Self>, String> {
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        let settings: Self =
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", file.display()))?;
        if !settings.chrome.is_absolute() {
            return Err(format!("{}: chrome は / から書く", file.display()));
        }
        if !(1..=MAX_LIMIT).contains(&settings.max) {
            return Err(format!(
                "{}: max は 1 から {MAX_LIMIT} までにする",
                file.display()
            ));
        }
        for pattern in settings.files.values().flatten() {
            check_pattern(pattern).map_err(|why| format!("{}: {why}", file.display()))?;
        }
        Ok(Some(settings))
    }
}

/// `files` に書ける形か。
fn check_pattern(pattern: &str) -> Result<(), String> {
    let odd = pattern.starts_with(':')
        || pattern.contains(['\0', '\\'])
        || pattern
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."));
    if odd {
        return Err(format!(
            "files の「{pattern}」は、リポジトリの一番上からの道のりの形（例: web/src/**）にする"
        ));
    }
    Ok(())
}

/// 1つの作業のためのブラウザと出口。手放すと、ブラウザを止めて使い捨てのフォルダを消す。
pub struct Screen {
    // 欄の順に手放す：ブラウザが先に止まり、そのあと出口が閉じる。
    page: Page,
    exit: Exit,
}

impl Screen {
    /// `port` の dev server だけを開けるブラウザを起こす。使い捨てのフォルダは `nest` に作る。
    /// `running` は、その dev server が今も動いているか（要求のたびに聞く）。
    pub fn start(
        chrome: &Path,
        nest: &Nest,
        port: u16,
        running: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let exit = Exit::start(port, running)
            .map_err(|error| format!("ブラウザの出口を作れない: {error}"))?;
        let page = Page::new(chrome, nest, exit.port(), port)?;
        Ok(Self { page, exit })
    }

    pub fn page(&mut self) -> &mut Page {
        &mut self.page
    }

    /// ほかのスレッドから、すぐ止めるための取っ手。
    pub fn stopper(&self) -> Stopper {
        self.page.stopper()
    }

    /// 前に読んだあとのエラーと、止めた通信。
    pub fn errors(&mut self) -> String {
        let denied = self.exit.take_denied();
        self.page.errors(&denied)
    }
}

/// この PC の Chrome が、ページを dev server の外へ出さないか。
///
/// Chrome は apt で知らないうちに新しくなり、旗の効き方が変わりうる。実行ファイルが変わるたびに1度だけ、
/// 逃げ道を試す小さなページを開いて確かめる。
#[derive(Default)]
pub struct Checked(Mutex<Option<Answer>>);

struct Answer {
    /// 確かめた実行ファイルの更新時刻と大きさ。
    stamp: (SystemTime, u64),
    result: Result<(), String>,
    /// この時刻を過ぎたら確かめ直す。
    until: Option<Instant>,
}

/// 確かめ終わらなかったときの答えを覚えておく長さ（続けて頼まれても、そのたびに起こさない）。
const RETRY_AFTER: Duration = Duration::from_secs(60);

impl Checked {
    /// 使ってよければ `Ok`。前に確かめた実行ファイルなら、そのときの答えを返す。
    pub fn check(&self, chrome: &Path, nest: &Nest) -> Result<(), String> {
        self.check_with(chrome, || probe::run(chrome, nest))
    }

    fn check_with(
        &self,
        chrome: &Path,
        run: impl FnOnce() -> Result<(), probe::Failed>,
    ) -> Result<(), String> {
        let meta = fs::metadata(chrome)
            .map_err(|error| format!("Chrome（{}）がない: {error}", chrome.display()))?;
        let stamp = (
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            meta.len(),
        );
        // 確かめるあいだ鍵を持ち、同時に来たほうは答えを待つ。
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(answer) = &*known
            && answer.stamp == stamp
            && answer.until.is_none_or(|until| Instant::now() < until)
        {
            return answer.result.clone();
        }
        let (result, until) = match run() {
            Ok(()) => (Ok(()), None),
            Err(probe::Failed::Leaks(why)) => (Err(why), None),
            // PC が混んでいたなど、次はうまくいくかもしれない。
            Err(probe::Failed::Unknown(why)) => (Err(why), Some(Instant::now() + RETRY_AFTER)),
        };
        *known = Some(Answer {
            stamp,
            result: result.clone(),
            until,
        });
        result
    }
}

#[cfg(test)]
pub(crate) mod tests;
