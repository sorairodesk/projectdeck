//! 公開の場所に出す前の検査。見つけたら伏せずに断る（伏字の混じった報告は読めず、伏せ残しにも気づき
//! にくい）。
//!
//! 見るのは、Deck が名前を知っているものと、決まった形だけ：
//!
//! - 秘密と個人情報の形（[`crate::redact`]）、鍵や会話の ID の頭、`password=…`、鍵のような長い英数字の列
//! - ほかの企画の名前・ID・リポジトリ・GitHub の持ち主、作業・Track・セッションの題
//! - 設定にある PC の名前、フォルダの道のり、Slack のチャンネル、通知の宛先、除く名前（[`PrivateWords`]）
//! - フォルダの道のり、IP アドレス、内の PC の名前、Deck のリポジトリ以外の URL と `owner/name#12`、
//!   セッションの ID
//! - 見えない文字（承認する人が気づけない）
//! - `@名前`（人に通知が飛ぶ）と HTML のコメント（Deck の印と紛れる）
//!
//! ほかの企画の名前が「検索」「Report」のようなふつうの言葉なら、断ると Deck の不具合も書けないので、
//! 断らずに承認の問いで示す（[`Screen::doubtful`]）。
//!
//! 似た字形の文字に替えた名前や、`https://` も `/` も付かないドメインの名前は当てない。会話の中身を言い換えたものや、Deck の知らない人の名前は見つけられない。最後の守りは、承認で利用者が
//! 全文を見ること。

use std::collections::BTreeSet;
use std::path::Path;

use deck_api::{BindingTarget, ProjectId, RepoRef};
use deck_store::StoredState;

use super::super::dot_writes::same_repo;
use super::DeckReports;

/// この長さより短い名前は、ふつうの言葉と区別できないので見ない（英数字だけの名前、そのほか）。
const MIN_ASCII: usize = 3;
const MIN_OTHER: usize = 2;
/// 区切りを抜いて比べる（`Hidden Tool` と `hidden-tool`）のは、この長さから。
const MIN_COMPACT: usize = 6;
/// 企画の名前を区切った1つを、それだけで名前とみなす長さ（英数字だけの語、そのほか）。
const MIN_PART_ASCII: usize = 5;
const MIN_PART_OTHER: usize = 4;
/// 題をそのまま引き写したとみなす長さ（英数字だけの題、そのほか）。
const MIN_TITLE_ASCII: usize = 14;
const MIN_TITLE_OTHER: usize = 8;
/// 英字と数字の混じった、これより長い列は鍵とみなす（コミットの40桁の16進は除く）。
const MIN_KEY: usize = 32;

/// ほかの企画や端末の名前がこれと同じでも、名前とはみなさない（Deck の不具合を書くのに要る言葉と、製品の名前）。
const PLAIN_WORDS: [&str; 46] = [
    "agent",
    "android",
    "api",
    "app",
    "apps",
    "bot",
    "chrome",
    "claude",
    "cli",
    "client",
    "dashboard",
    "deck",
    "demo",
    "docs",
    "duet",
    "example",
    "firefox",
    "github",
    "home",
    "idea",
    "imac",
    "ios",
    "ipad",
    "iphone",
    "issue",
    "linux",
    "mac",
    "macbook",
    "macos",
    "main",
    "mcp",
    "notes",
    "pixel",
    "project",
    "safari",
    "server",
    "slack",
    "test",
    "tests",
    "track",
    "ubuntu",
    "vault",
    "web",
    "windows",
    "work",
    "worktree",
];

/// 端末の名前が、この語と型の番号だけでできていれば（`MacBook Air`・`iPhone 15 Pro`）、製品の名前で、手元の
/// PC の名前とはみなさない。
const DEVICE_WORDS: [&str; 48] = [
    "air",
    "android",
    "apple",
    "aquos",
    "chromebook",
    "desktop",
    "galaxy",
    "google",
    "imac",
    "ios",
    "ipad",
    "iphone",
    "laptop",
    "linux",
    "mac",
    "macbook",
    "macos",
    "max",
    "mini",
    "neo",
    "notebook",
    "notepc",
    "pc",
    "phone",
    "pi",
    "pixel",
    "plus",
    "pro",
    "raspberry",
    "raspberrypi",
    "se",
    "smartphone",
    "studio",
    "surface",
    "tablet",
    "thinkpad",
    "ubuntu",
    "ultra",
    "watch",
    "windows",
    "wsl",
    "xperia",
    "スマホ",
    "スマートフォン",
    "タブレット",
    "デスクトップ",
    "ノートpc",
    "パソコン",
];

/// 企画や端末の名前がこれと同じなら、断らずに、承認の問いで利用者に示す（ふつうの言葉として出ることが多い）。
const DOUBTFUL_WORDS: [&str; 64] = [
    "alert",
    "alerts",
    "archive",
    "article",
    "blog",
    "board",
    "books",
    "build",
    "calendar",
    "chat",
    "data",
    "design",
    "desktop",
    "dev",
    "editor",
    "game",
    "games",
    "general",
    "image",
    "images",
    "library",
    "log",
    "logs",
    "memo",
    "mobile",
    "model",
    "models",
    "news",
    "note",
    "notification",
    "notifications",
    "office",
    "plan",
    "plans",
    "portal",
    "queue",
    "random",
    "release",
    "report",
    "reports",
    "research",
    "review",
    "schedule",
    "search",
    "session",
    "sessions",
    "settings",
    "status",
    "study",
    "task",
    "tasks",
    "terminal",
    "thread",
    "tools",
    "voice",
    "wiki",
    "お知らせ",
    "エディタ",
    "カレンダー",
    "スケジュール",
    "ターミナル",
    "ダッシュボード",
    "チャット",
    "開発環境",
];
/// 企画の名前が英数字だけでなく、この文字数までなら、同じくふつうの言葉かもしれない（「作業」「検索」）。
const DOUBTFUL_OTHER: usize = 3;
/// ふつうの言葉と重なりうる名前の種類。人の名前や `exclude_names` は、短くても断る。
const DOUBTFUL_KINDS: [&str; 5] = [PROJECT, PROJECT_ID, REPO, CHANNEL, HOST];

/// 「Max」という名前と同じつづりの、プログラムの語。前後の英数字と `-_.` まで含めてちょうどこれなら、名前とは
/// みなさない（`max-pc` や `max.local` は名前のまま）。
const MAX: &str = "max";
const MAX_IN_CODE: [&str; 11] = [
    "math.max",
    "max-age",
    "max-block-size",
    "max-content",
    "max-height",
    "max-inline-size",
    "max-tokens",
    "max-turns",
    "max-width",
    "max_tokens",
    "max_turns",
];

const PROJECT: &str = "企画の名前";
const PROJECT_ID: &str = "企画の ID";
const REPO: &str = "リポジトリの名前";
const CHANNEL: &str = "Slack のチャンネル";
const HOST: &str = "PC の名前";
const FOLDER: &str = "フォルダの道のり";

/// 頭がこれで始まれば、手元のフォルダの道のり（1段でも）。
const PATH_HEADS: [&str; 16] = [
    "/home/",
    "/users/",
    "/root/",
    "/mnt/",
    "/media/",
    "/var/",
    "/etc/",
    "/tmp/",
    "/opt/",
    "/srv/",
    "/private/",
    "/volumes/",
    "~/",
    "$home",
    "${home}",
    "%userprofile%",
];
/// ホームの下のフォルダ。続きに `/` か `.` があれば道のり。
const HOME_FOLDERS: [&str; 3] = ["documents/", "downloads/", "desktop/"];
/// `/` で始まり2段以上ある並びのうち、1段目がこれなら画面か API の道のり。
const ROUTE_HEADS: [&str; 6] = ["v1", "v2", "v3", "web", "mcp", "mcp-duet"];

/// 鍵や会話の ID の頭。続きに数字を含む10文字以上があれば当てる（[`crate::redact`] の表より広く、ここだけで
/// 使う。伏字に使うと、ふつうの文まで伏せるため）。
const TOKEN_HEADS: [&str; 17] = [
    "sk-", "sk_", "pk_", "rk_", "xapp-", "xox", "aiza", "glpat-", "npm_", "hf_", "ya29.",
    "session_", "cse_", "cmsg_", "toolu_", "pda_", "bearer ",
];
const TOKEN_MIN: usize = 10;
/// `名前=値`・`名前: 値` の形の秘密の名前。
const SECRET_NAMES: [&str; 11] = [
    "access_key",
    "api-key",
    "api_key",
    "apikey",
    "passwd",
    "password",
    "secret",
    "secret_access_key",
    "token",
    "パスワード",
    "合言葉",
];
const SECRET_MIN: usize = 6;
/// `token: 200000` のようなトークンの数とみなす、桁数の上限と、終わりの 0 の数。きりのよくない数は、6桁の
/// 確認の番号などと見分けられない。
const COUNT_MAX: usize = 9;
const COUNT_ZEROS: &str = "000";

/// `https://` を付けない URL とみなす、名前の終わり。
const DOMAIN_ENDS: [&str; 31] = [
    "ai", "app", "be", "cloud", "cn", "co", "com", "de", "dev", "edu", "eu", "fr", "gg", "gov",
    "in", "info", "io", "jp", "kr", "ly", "me", "net", "org", "page", "site", "so", "tech", "tv",
    "uk", "us", "xyz",
];

/// 分けて書いた濁点・半濁点（macOS のファイル名の形）を、1文字にまとめる。
fn voiced(base: char, mark: char) -> Option<char> {
    let ok = match mark {
        '\u{3099}' => match base {
            'う' => return Some('ゔ'),
            'ウ' => return Some('ヴ'),
            _ => "かきくけこさしすせそたちつてとはひふへほカキクケコサシスセソタチツテトハヒフヘホ",
        },
        '\u{309a}' => "はひふへほハヒフヘホ",
        _ => return None,
    };
    let step = if mark == '\u{3099}' { 1 } else { 2 };
    ok.contains(base)
        .then(|| char::from_u32(base as u32 + step))
        .flatten()
}

/// 全角の英数記号を半角にし、分けて書いた濁点をまとめ、小文字にする。
fn folded(text: &str) -> String {
    let mut composed = String::with_capacity(text.len());
    for c in text.chars() {
        match composed.chars().next_back().and_then(|b| voiced(b, c)) {
            Some(one) => {
                composed.pop();
                composed.push(one);
            }
            None => composed.push(c),
        }
    }
    composed
        .chars()
        .map(|c| match c {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '\u{3000}' => ' ',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// [`folded`] から、文字と数字だけを残したもの。
pub(super) fn compact(text: &str) -> String {
    folded(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// 製品の名前のあとにだけ付く語。人が付けた名前（`max`・`neo`）とも読めるので、これだけや、これで始まる名前は
/// 製品とみなさない。
const MODEL_WORDS: [&str; 18] = [
    "air", "flip", "fold", "fe", "max", "mini", "neo", "pi", "plus", "pro", "se", "studio",
    "ultra", "x", "xl", "xr", "xs", "z",
];

/// [`MODEL_WORDS`] のうち、人の名前や愛称とも読める語。
const NAME_LIKE_WORDS: [&str; 2] = ["max", "neo"];
/// 製品の名前や型の語にくっついた番号の長さは、ここまで。
const MAX_NUMBER: usize = 4;
/// 名前の中の数字が合わせてこれだけあれば、型の番号（`15`・`s24`）ではなく、手元で付けた番号かもしれない。
const DOUBTFUL_DIGITS: usize = 3;

fn words(folded: &str) -> impl Iterator<Item = &str> {
    runs(folded, char::is_alphanumeric)
}

/// くっついた番号（[`MAX_NUMBER`] 桁まで）を除いた語。番号がそれより長ければ、そのまま返す。
fn without_number(word: &str) -> &str {
    let name = word.trim_end_matches(|c: char| c.is_ascii_digit());
    if word.len() - name.len() <= MAX_NUMBER {
        name
    } else {
        word
    }
}

/// [`is_product`] の名前のうち、手元で付けた名前とも読めるもの（`macbook-max`・`desktop-1234`）。断らずに、
/// 承認の問いで示す。
fn is_doubtful_product(folded: &str) -> bool {
    folded.chars().filter(|c| c.is_ascii_digit()).count() >= DOUBTFUL_DIGITS
        || words(folded).any(|word| NAME_LIKE_WORDS.contains(&without_number(word)))
}

/// 製品の名前で始まり、型の語と型の番号（`15`・`16e`・`s24`・`m3`）だけが続く、端末の名前か。
fn is_product(folded: &str) -> bool {
    let mut words = words(folded);
    let product = |word: &str| {
        let name = without_number(word);
        DEVICE_WORDS.contains(&name) && !MODEL_WORDS.contains(&name)
    };
    let model = |word: &str| {
        let name = without_number(word);
        let number = word.len() <= 4
            && word.is_ascii()
            && word.contains(|c: char| c.is_ascii_digit())
            && word.chars().filter(|c| c.is_ascii_alphabetic()).count() <= 1;
        number || MODEL_WORDS.contains(&name)
    };
    words.next().is_some_and(product) && words.all(|word| product(word) || model(word))
}

/// 公開の場所に書かない言葉1つ。
#[derive(Debug, Clone)]
struct Word {
    kind: &'static str,
    /// 断りに出す、元の書き方。
    shown: String,
    folded: String,
    compact: String,
    /// ふつうの言葉かもしれない。断らずに、承認の問いで示す。
    doubtful: bool,
    /// 作業や Track の題。あとから同じものができやすいので、頼まれたときと、利用者が直したときだけ見る。
    title: bool,
}

/// 公開の場所に書かない言葉。
#[derive(Debug, Clone, Default)]
pub(super) struct PrivateWords(Vec<Word>);

impl PrivateWords {
    pub(super) fn from_config(config: &crate::FileConfig) -> Self {
        let mut words = Self::default();
        let hosts = std::iter::once(&config.host_id)
            .chain(&config.host_names)
            .chain(config.devices.iter().flat_map(|d| [&d.id, &d.name]))
            .chain(config.devices.iter().filter_map(|d| d.ssh.as_ref()));
        for host in hosts {
            words.name(HOST, host);
        }
        // `ssh` の `利用者@ホスト` は、分けたそれぞれでも見る。
        for ssh in config.devices.iter().filter_map(|d| d.ssh.as_deref()) {
            let (user, host) = ssh.split_once('@').unwrap_or(("", ssh));
            words.name("利用者の名前", user);
            words.name(HOST, host.split(':').next().unwrap_or_default());
        }
        let folders = [&config.data_dir, &config.worktree_root]
            .into_iter()
            .chain(config.repos.values())
            .chain(&config.exclude_dirs)
            .chain(config.devices.iter().flat_map(|d| d.repos.values()))
            .chain(
                config
                    .devices
                    .iter()
                    .filter_map(|d| d.worktree_root.as_ref()),
            );
        for folder in folders {
            words.folder(folder);
        }
        for name in &config.exclude_names {
            words.name("除く名前", name);
        }
        for owner in config.github_accounts.keys() {
            words.name("GitHub の持ち主", owner);
        }
        for login in config
            .tailscale_identity
            .iter()
            .flat_map(|t| &t.allowed_logins)
        {
            words.name("利用者の名前", login);
            words.name("利用者の名前", login.split('@').next().unwrap_or_default());
        }
        for channel in config.slack.iter().flat_map(|s| &s.channels) {
            words.name(CHANNEL, &channel.id);
            words.name(CHANNEL, channel.name.as_deref().unwrap_or(""));
        }
        // ntfy.sh の宛先は、知っていればだれでも読める。
        if let Some(ntfy) = &config.ntfy {
            words.name("通知の宛先", &ntfy.topic);
        }
        words
    }

    /// 名前。短すぎるものと、Deck の説明に要る言葉は入れない。
    fn name(&mut self, kind: &'static str, name: &str) {
        let name = name.trim();
        let (folded, compact) = (folded(name), compact(name));
        let min = if compact.is_ascii() {
            MIN_ASCII
        } else {
            MIN_OTHER
        };
        let product = kind == HOST && is_product(&folded);
        if compact.chars().count() < min
            || PLAIN_WORDS.contains(&compact.as_str())
            || (product && !is_doubtful_product(&folded))
        {
            return;
        }
        let ordinary = product
            || DOUBTFUL_WORDS.contains(&compact.as_str())
            || (kind == PROJECT
                && !compact.is_ascii()
                && compact.chars().count() <= DOUBTFUL_OTHER);
        self.0.push(Word {
            kind,
            shown: name.to_owned(),
            folded,
            compact,
            doubtful: ordinary && DOUBTFUL_KINDS.contains(&kind),
            title: false,
        });
    }

    /// 作業や Track の題。まるごと引き写したときだけ当てるので、短い題は入れない。
    fn title(&mut self, kind: &'static str, title: &str) {
        let compact = compact(title);
        let min = match compact.is_ascii() {
            true => MIN_TITLE_ASCII,
            false => MIN_TITLE_OTHER,
        };
        if compact.chars().count() >= min {
            self.0.push(Word {
                kind,
                shown: title.trim().to_owned(),
                folded: folded(title.trim()),
                compact,
                doubtful: false,
                title: true,
            });
        }
    }

    fn folder(&mut self, folder: &Path) {
        if folder.components().count() > 2 {
            self.name(FOLDER, &folder.display().to_string());
        }
    }
}

impl Word {
    fn is_in(&self, folded: &str, compact: &str) -> bool {
        if !self.compact.is_ascii() {
            return compact.contains(&self.compact);
        }
        // 英数字の名前は、別の単語の一部（`star` と `start`）を当てないよう、切れ目を見る。長い名前は、
        // 区切りを変えた書き方も当てる。
        let whole = !self.folded.is_empty()
            && folded.match_indices(&self.folded).any(|(at, found)| {
                let edge = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric());
                edge(folded[..at].chars().next_back())
                    && edge(folded[at + found.len()..].chars().next())
                    && !(self.folded == MAX && is_code(folded, at))
            });
        whole || (self.compact.len() >= MIN_COMPACT && compact.contains(&self.compact))
    }
}

/// `at` を含む英数字と `-_.` の並びが、[`MAX_IN_CODE`] のどれかか（`--max-turns` と、文の終わりの `.` も）。
fn is_code(folded: &str, at: usize) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let start = at - tail(&folded[..at], part).len();
    let run = head(&folded[start..], part);
    MAX_IN_CODE.contains(&run.trim_start_matches('-').trim_end_matches('.'))
}

/// 検査1回分。言葉は、設定のものに、今の Deck にあるほかの企画のものを足す。
pub(super) struct Screen {
    words: Vec<Word>,
    /// `<owner>/<name>`（小文字）。この URL と参照だけは書いてよい。
    own: String,
}

impl Screen {
    /// `boilerplate` は、本文に Deck が足す決まり文句。それと同じ言葉（企画の名前の「環境」など）で断ると、
    /// どう書き直しても出せないので、断らずに示すだけにする。
    pub(super) fn new(reports: &DeckReports, state: &StoredState, boilerplate: &str) -> Self {
        let mut words = reports.words.clone();
        let ours = |project: &ProjectId| project == &reports.project;
        let repo_words = |words: &mut PrivateWords, repo: &RepoRef| {
            if !same_repo(repo, &reports.repo) {
                words.name("GitHub の持ち主", &repo.owner);
                words.name(REPO, &repo.name);
            }
        };
        for project in state.projects.iter().filter(|p| !ours(&p.id)) {
            words.name(PROJECT, &project.name);
            // 「名前（説明）」のような企画の名前は、名前だけを書いても当てる。
            for part in project
                .name
                .split(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_'))
            {
                let min = if part.is_ascii() {
                    MIN_PART_ASCII
                } else {
                    MIN_PART_OTHER
                };
                if part.chars().count() >= min {
                    words.name(PROJECT, part);
                }
            }
            words.name(PROJECT_ID, &project.id.0);
            for repo in &project.repos {
                repo_words(&mut words, repo);
            }
        }
        for work in state.works.iter().filter(|w| !ours(&w.work.project)) {
            repo_words(&mut words, &work.work.repo);
            words.title("ほかの企画の作業の題", &work.title);
        }
        for track in state.tracks.iter().filter(|t| !ours(&t.project)) {
            words.title("ほかの企画の Track の題", &track.title);
        }
        for session in &state.sessions {
            let deck_only = {
                let mut bound = state
                    .bindings
                    .iter()
                    .filter(|b| b.session == session.id)
                    .map(|b| project_of(&b.target, state))
                    .peekable();
                bound.peek().is_some() && bound.all(|p| p.is_some_and(ours))
            };
            if let (false, Some(name)) = (deck_only, &session.name) {
                words.title("ほかの企画のセッションの名前", name);
            }
        }
        // Deck 自身の名前（一部だけ同じものは除かない）と、Deck の企画にもある題は、ほかの企画と同じでも書いてよい。
        let own_names: Vec<String> = state
            .projects
            .iter()
            .filter(|p| ours(&p.id))
            .flat_map(|p| [compact(&p.name), compact(&p.id.0)])
            .chain([compact(&reports.repo.owner), compact(&reports.repo.name)])
            .collect();
        let own_titles: BTreeSet<String> = state
            .works
            .iter()
            .filter(|w| ours(&w.work.project))
            .map(|w| compact(&w.title))
            .chain(
                state
                    .tracks
                    .iter()
                    .filter(|t| ours(&t.project))
                    .map(|t| compact(&t.title)),
            )
            .collect();
        words.0.retain(|word| {
            !own_names.contains(&word.compact) && !own_titles.contains(&word.compact)
        });
        let (plain, joined) = (folded(boilerplate), compact(boilerplate));
        for word in &mut words.0 {
            word.doubtful |= word.is_in(&plain, &joined);
        }
        Self {
            words: words.0,
            own: format!("{}/{}", reports.repo.owner, reports.repo.name).to_lowercase(),
        }
    }

    /// 書いてある言葉（種類と、その言葉）。Deck のリポジトリの名前は、その一部がほかの名前と同じでも数えない。
    fn found(&self, text: &str, wanted: impl Fn(&Word) -> bool) -> BTreeSet<String> {
        let mut folded = folded(text);
        let mut from = 0;
        while let Some(at) = folded[from..].find(&self.own).map(|at| at + from) {
            let end = at + self.own.len();
            let more = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
            if folded[end..].starts_with(more) {
                from = end;
            } else {
                folded.replace_range(at..end, " ");
                from = at + 1;
            }
        }
        let compact = compact(&folded);
        self.words
            .iter()
            .filter(|word| wanted(word) && word.is_in(&folded, &compact))
            // 道のりをそのまま返すと、画面に出す前に理由ごと落とされる（手元の道のりは画面に出さない）。
            .map(|word| match word.kind {
                FOLDER => FOLDER.to_owned(),
                kind => format!("{kind}「{}」", word.shown),
            })
            .collect()
    }

    /// ほかの企画などの名前かもしれない、ふつうの言葉。断らずに、承認の問いで利用者に示す。
    pub(super) fn doubtful(&self, text: &str) -> BTreeSet<String> {
        self.found(text, |word| word.doubtful && !word.title)
    }

    /// ほかの企画の作業・Track・セッションの題の引き写し。
    pub(super) fn titles(&self, text: &str) -> BTreeSet<String> {
        self.found(text, |word| word.title && !word.doubtful)
    }

    /// 書いてはいけないもの（種類と、秘密でなければその言葉）。同じものは1つにまとめる。題は
    /// [`Self::titles`] で別に見る。
    pub(super) fn hits(&self, text: &str) -> Vec<String> {
        let mut hits: Vec<String> = Vec::new();
        if let Some((_, found)) = crate::redact::redact(text) {
            hits.extend(found.kinds().map(|(kind, _)| kind.to_owned()));
        }
        hits.extend(self.found(text, |word| !word.doubtful && !word.title));
        let folded = folded(text);
        let shapes = [
            (has_invisible(text), "見えない文字"),
            (has_key(text), "鍵のような長い英数字"),
            (has_secret(&folded), "鍵の形（鍵・合言葉・会話の ID）"),
            (has_folder(&folded), FOLDER),
            (self.has_url(&folded), "Deck のリポジトリ以外の URL"),
            (
                self.has_reference(&folded),
                "Deck のほかのリポジトリへの参照",
            ),
            (has_address(&folded), "IP アドレスか内の PC の名前"),
            (has_uuid(&folded), "セッションなどの ID"),
            (
                has_mention(text),
                "@名前（コードなら ` で囲む。人の名前は書かない）",
            ),
            (folded.contains("<!--"), "HTML のコメント"),
        ];
        hits.extend(
            shapes
                .into_iter()
                .filter(|(found, _)| *found)
                .map(|(_, what)| what.to_owned()),
        );
        let mut seen = BTreeSet::new();
        hits.retain(|hit| seen.insert(hit.clone()));
        hits
    }

    /// `github.com/<owner>/<name>` の続きなら、Deck のリポジトリ。
    fn is_own(&self, address: &str) -> bool {
        address
            .strip_prefix("github.com/")
            .and_then(|rest| rest.strip_prefix(&self.own))
            .is_some_and(|rest| {
                !rest.chars().next().is_some_and(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | ':')
                })
            })
    }

    fn has_url(&self, folded: &str) -> bool {
        let scheme = folded.match_indices("://").any(|(at, _)| {
            let start = folded[..at]
                .rfind(|c: char| !c.is_ascii_alphanumeric())
                .map_or(0, |before| {
                    before + folded[before..].chars().next().map_or(1, char::len_utf8)
                });
            !folded[start..]
                .strip_prefix("https://")
                .is_some_and(|rest| self.is_own(rest))
        });
        // `https://` を付けない書き方。
        scheme
            || runs(folded, |c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@')
            })
            .filter(|run| !run.contains("://"))
            .any(|run| {
                let host = |text: &str| {
                    let host = text.rsplit('@').next().unwrap_or_default();
                    let host = host.split(':').next().unwrap_or_default();
                    host.split_once('.')
                        .is_some_and(|(first, _)| !first.is_empty())
                        && host
                            .rsplit('.')
                            .next()
                            .is_some_and(|end| DOMAIN_ENDS.contains(&end))
                };
                match run.strip_prefix("//") {
                    Some(rest) => rest
                        .split('/')
                        .next()
                        .is_some_and(|host| host.contains('.')),
                    None => run
                        .split_once('/')
                        .is_some_and(|(first, _)| host(first) && !self.is_own(run)),
                }
            })
    }

    /// `owner/name#12`。GitHub が相手の Issue に参照の跡を残す。
    fn has_reference(&self, folded: &str) -> bool {
        folded.match_indices('#').any(|(at, _)| {
            let number = folded[at + 1..].starts_with(|c: char| c.is_ascii_digit());
            let before = tail(&folded[..at], |c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
            });
            let file = [".md", ".rs", ".html"]
                .iter()
                .any(|end| before.ends_with(end));
            let repo = before.split_once('/').is_some_and(|(owner, name)| {
                !owner.is_empty() && !name.is_empty() && !name.contains('/')
            });
            number && repo && !file && before != self.own
        })
    }
}

/// `keep` の文字が続くところ。
fn runs(text: &str, keep: impl Fn(char) -> bool) -> impl Iterator<Item = &str> {
    text.split(move |c: char| !keep(c))
        .filter(|run| !run.is_empty())
}

/// `text` の頭から `keep` の文字が続くところ。
fn head(text: &str, keep: impl Fn(char) -> bool) -> &str {
    &text[..text.find(|c: char| !keep(c)).unwrap_or(text.len())]
}

/// `text` の終わりまで `keep` の文字が続くところ。
fn tail(text: &str, keep: impl Fn(char) -> bool) -> &str {
    text.rfind(|c: char| !keep(c)).map_or(text, |at| {
        &text[at + text[at..].chars().next().map_or(1, char::len_utf8)..]
    })
}

fn project_of<'a>(target: &'a BindingTarget, state: &'a StoredState) -> Option<&'a ProjectId> {
    match target {
        BindingTarget::Project(project) => Some(project),
        BindingTarget::Work(work) => Some(&work.project),
        BindingTarget::Track(id) => state
            .tracks
            .iter()
            .find(|t| &t.id == id)
            .map(|t| &t.project),
    }
}

fn has_key(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| {
        let commit = run.len() == 40 && run.chars().all(|c| c.is_ascii_hexdigit());
        run.len() >= MIN_KEY
            && !commit
            && run.contains(|c: char| c.is_ascii_digit())
            && run.contains(|c: char| c.is_ascii_alphabetic())
    })
}

/// 決まった頭の鍵・会話の ID と、`password=…` の形。
fn has_secret(folded: &str) -> bool {
    let token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let starts = |at: usize| !folded[..at].chars().next_back().is_some_and(token);
    let known = TOKEN_HEADS.iter().any(|prefix| {
        folded.match_indices(prefix).any(|(at, _)| {
            let rest = head(&folded[at + prefix.len()..], token);
            starts(at) && rest.len() >= TOKEN_MIN && rest.contains(|c: char| c.is_ascii_digit())
        })
    });
    let named = SECRET_NAMES.iter().any(|name| {
        folded.match_indices(name).any(|(at, _)| {
            let rest = folded[at + name.len()..].trim_start_matches(['"', '\'', ' ']);
            let Some(sign) = rest.chars().next().filter(|c| matches!(c, '=' | ':')) else {
                return false;
            };
            let value = rest[1..].trim_start_matches(['"', '\'', ' ']);
            let token = name.ends_with("token");
            let value = head(value, |c| {
                c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`')
            });
            // `token: missing` のような説明は当てない。
            value.len() >= SECRET_MIN
                && !(token && is_count(value))
                && (sign == '=' || value.contains(|c: char| c.is_ascii_digit()))
        })
    });
    known || named
}

fn is_count(value: &str) -> bool {
    value.chars().all(|c| c.is_ascii_digit())
        && value.len() <= COUNT_MAX
        && !value.starts_with('0')
        && value.ends_with(COUNT_ZEROS)
}

/// 承認する人に見えないまま公開される文字（幅のない文字、向きを変える文字、タグの文字）。絵文字の
/// 見た目を選ぶ U+FE0F は除く。
fn has_invisible(text: &str) -> bool {
    let mut before = ' ';
    text.chars().any(|c| {
        let last = std::mem::replace(&mut before, c);
        // 家族などの絵文字は、U+200D でつないで1つにする。
        if c == '\u{200d}' && matches!(last as u32, 0x2600..=0x27bf | 0xfe0f | 0x1f000..=0x1faff) {
            return false;
        }
        matches!(
            c as u32,
            0xad | 0x34f
                | 0x61c
                | 0x115f..=0x1160
                | 0x17b4..=0x17b5
                | 0x180b..=0x180e
                | 0x200b..=0x200f
                | 0x202a..=0x202e
                | 0x2028..=0x2029
                | 0x2060..=0x206f
                | 0x2800
                | 0x3164
                | 0xfe00..=0xfe0e
                | 0xfeff
                | 0xffa0
                | 0xfff9..=0xfffb
                | 0xe0000..=0xe0fff
        )
    })
}

fn has_folder(folded: &str) -> bool {
    // 段の名前に使わない文字。
    let name = |c: char| {
        !c.is_whitespace()
            && !matches!(
                c,
                '/' | '`'
                    | '"'
                    | '\''
                    | '「'
                    | '」'
                    | '、'
                    | '。'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '|'
                    | ','
            )
    };
    let before = |at: usize| folded[..at].chars().next_back();
    let unix = PATH_HEADS.iter().any(|prefix| {
        folded.match_indices(prefix).any(|(at, _)| {
            // `/v2/users/` や `/web/#/home/` は画面と API の道のり。
            !before(at).is_some_and(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '#' | '.' | '-' | '_' | '}')
            })
        })
    });
    // 知らない頭でも、`/` で始まり2段以上続けば道のり。語の続き（`看板/一覧/Track`）と、
    // 相対の道のり（`./a/b`）は除く。
    let rooted = folded.match_indices('/').any(|(at, _)| {
        let starts = !before(at).is_some_and(|c| {
            (c.is_alphanumeric() && !('ぁ'..='ん').contains(&c))
                || matches!(c, '/' | '#' | '.' | '-' | '_' | '}' | '>' | ']' | ')' | '*')
        });
        let first = head(&folded[at + 1..], name);
        let second = folded[at + 1 + first.len()..]
            .strip_prefix('/')
            .map_or("", |rest| head(rest, name));
        starts
            && !first.is_empty()
            && !second.is_empty()
            && !ROUTE_HEADS.contains(&first)
            && !is_choices(tail(&folded[..at], name), &folded[at + 1..], name)
    });
    let home = HOME_FOLDERS.iter().any(|prefix| {
        folded.match_indices(prefix).any(|(at, _)| {
            let rest = head(&folded[at + prefix.len()..], |c| c == '/' || name(c));
            !before(at)
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_'))
                && rest.contains(['/', '.'])
        })
    });
    let drive = [":\\", ":/"].iter().any(|mark| {
        folded.match_indices(mark).any(|(at, _)| {
            let mut back = folded[..at].chars().rev();
            back.next().is_some_and(|c| c.is_ascii_alphabetic())
                && !back.next().is_some_and(|c| c.is_ascii_alphanumeric())
        })
    });
    // `\\host\share`。
    let share = folded.match_indices("\\\\").any(|(at, _)| {
        let rest = &folded[at + 2..];
        let host = head(rest, |c| {
            c.is_alphanumeric() || matches!(c, '-' | '_' | '.')
        });
        !host.is_empty() && rest[host.len()..].starts_with('\\')
    });
    unix || rooted || home || drive || share
}

/// 選択肢の並びとみなす長さ（文の続きも含めた文字数）。長い文を、`/` ごとに終わりまで読み直さない。
const MAX_CHOICES: usize = 200;

/// 「許可する/断る/あとで」のような、日本語の選択肢の並びか。`before` は最初の `/` の前の語、`after` はあとの
/// 続きで、`name` は段の名前に使う文字。動詞などの形が、最初と、続きの最後でない段にあるものだけ。
/// 「保存先は/…」のように助詞のあとに続くものと、英数字で始まる段や拡張子のあるものは、道のりのまま。
fn is_choices(before: &str, after: &str, name: impl Fn(char) -> bool) -> bool {
    let verb = |word: &str| {
        word.ends_with([
            'う', 'く', 'ぐ', 'す', 'つ', 'ぬ', 'ぶ', 'む', 'る', 'い', 'え', 'た', 'ん',
        ]) || word.ends_with("あとで")
    };
    let ascii = |c: char| c.is_ascii_alphanumeric();
    if !verb(before) {
        return false;
    }
    let near = after
        .char_indices()
        .nth(MAX_CHOICES)
        .map_or(after, |(end, _)| &after[..end]);
    let rest = head(near, |c| c == '/' || name(c));
    if rest.len() == near.len() && near.len() < after.len() {
        return false;
    }
    let Some((choices, last)) = rest.rsplit_once('/') else {
        return false;
    };
    // 最後の1つには、文の続きがつながる（「あとでのボタンがMacで」）ので、頭とつなぎの記号だけを見る。
    let file = last
        .match_indices(['.', '-', '_'])
        .any(|(at, _)| last[at + 1..].starts_with(ascii));
    choices.split('/').any(verb) && !choices.contains(ascii) && !last.starts_with(ascii) && !file
}

/// IP アドレス（自分を指す 127.0.0.1・::1 と 0.0.0.0 は除く）、`.local`・`.ts.net` の名前。
fn has_address(folded: &str) -> bool {
    let v4 = folded
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .map(|run| run.trim_matches('.'))
        .any(|run| {
            run.parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| !ip.is_loopback() && !ip.is_unspecified())
        });
    // `std::fs` のような名前は読めないか、数字がない。
    let v6 = runs(folded, |c| {
        c.is_ascii_alphanumeric() || matches!(c, ':' | '.')
    })
    .any(|run| {
        run.trim_end_matches('.')
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| !ip.is_loopback() && !ip.is_unspecified())
            && run.contains(|c: char| c.is_ascii_digit())
    });
    let host = |suffix: &str, files: &[&str]| {
        folded.match_indices(suffix).any(|(at, _)| {
            let rest = &folded[at + suffix.len()..];
            let file = files.contains(&head(rest.strip_prefix('.').unwrap_or_default(), |c| {
                c.is_ascii_alphanumeric()
            }));
            folded[..at].ends_with(|c: char| c.is_ascii_alphanumeric())
                && !file
                && !rest.starts_with(|c: char| c.is_ascii_alphanumeric())
        })
    };
    v4 || v6
        || folded.contains("fd7a:115c:")
        // `settings.local.json` はファイルの名前。
        || host(".local", &["json", "toml", "yaml", "yml", "md", "sh"])
        || host(".ts.net", &[])
        || host(".internal", &[])
}

fn has_uuid(folded: &str) -> bool {
    folded
        .split(|c: char| !c.is_ascii_hexdigit() && c != '-')
        .any(|run| {
            let parts: Vec<usize> = run.split('-').map(str::len).collect();
            parts.windows(5).any(|w| w == [8, 4, 4, 4, 12])
        })
}

/// コードの囲み（同じ行で閉じた `` ` ``）の外の `@名前`。GitHub が人に知らせる。
fn has_mention(text: &str) -> bool {
    // 全角の空白だけの行は、GitHub では空の行ではなく、全角の `` ` `` は囲みを作らない。
    let folded = folded(&text.replace(['\u{3000}', '\u{ff40}'], "、"));
    // `` \` `` は、囲みの外では囲みを始めない。どちらの読み方でも見る。
    mentions(&folded) || mentions(&folded.replace("\\`", ""))
}

/// 囲みは段落の中なら行をまたげるので、どの `` ` `` が組になるかは、上の行と、箇条書きなどの切れ目で変わる。
/// 上の行に閉じていない `` ` `` が残っていたら、どこが囲みか決められないとみなして、囲みの中も見る。
fn mentions(text: &str) -> bool {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut open = false;
    text.lines().any(|line| {
        if ends_paragraph(line) {
            open = false;
        }
        let (outside, unclosed) = outside_code(line);
        let found = has_name(&outside) || (open && has_name(line));
        open |= unclosed && !is_fence(line);
        found
    })
}

/// 前の行からの段落が、この行で必ず切れるか（空の行と、`` ``` `` だけの囲みの行）。
fn ends_paragraph(line: &str) -> bool {
    line.trim_matches([' ', '\t']).is_empty() || is_fence(line)
}

/// `` ``` `` で始まる、コードの囲みの初めか終わりの行。
fn is_fence(line: &str) -> bool {
    let text = line.trim_start_matches(' ');
    let ticks = head(text, |c| c == '`').len();
    line.len() - text.len() <= 3 && ticks >= 3 && !text[ticks..].contains('`')
}

fn has_name(text: &str) -> bool {
    text.match_indices('@').any(|(at, _)| {
        !text[..at].ends_with(|c: char| c.is_ascii_alphanumeric())
            && text[at + 1..].starts_with(|c: char| c.is_ascii_alphanumeric())
    })
}

/// 1行のうち囲みの外と、閉じていない `` ` `` が残ったか。
fn outside_code(line: &str) -> (String, bool) {
    let mut rest = line;
    let mut outside = String::new();
    let mut unclosed = false;
    // 囲みは、同じ数の `` ` `` で閉じる。閉じていなければ、囲みではない。
    while let Some(at) = rest.find('`') {
        let ticks = head(&rest[at..], |c| c == '`');
        let after = &rest[at + ticks.len()..];
        let mut from = 0;
        let mut close = None;
        while let Some(next) = after[from..].find('`').map(|next| next + from) {
            let found = head(&after[next..], |c| c == '`').len();
            if found == ticks.len() {
                close = Some(next + found);
                break;
            }
            from = next + found;
        }
        outside.push_str(&rest[..at]);
        outside.push('`');
        unclosed |= close.is_none();
        rest = &after[close.unwrap_or(0)..];
    }
    outside.push_str(rest);
    (outside, unclosed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端末 1 台（`name`）だけを知っている検査。
    fn screen(name: &str) -> Screen {
        let mut words = PrivateWords::default();
        words.name(HOST, name);
        Screen {
            words: words.0,
            own: "o/r".into(),
        }
    }

    fn assert_hits(screen: &Screen, text: &str, why: &str) {
        let hits = screen.hits(text);
        assert!(hits.iter().any(|hit| hit.contains(why)), "{text}: {hits:?}");
    }

    fn assert_passes(screen: &Screen, text: &str) {
        assert_eq!(screen.hits(text), Vec::<String>::new(), "{text}");
    }

    #[test]
    fn code_words_spelled_like_a_device_name_are_not_the_device() {
        let screen = screen("Max");
        for text in [
            "`max-width: 40rem` の幅で崩れる",
            "max-width。max-height.",
            "Math.max(a, b) の結果が違う",
            "`--max-turns 3` と max_tokens が効かない",
        ] {
            assert_passes(&screen, text);
        }
        for text in [
            "Max で崩れる",
            "max-pc で崩れる",
            "max.local で崩れる",
            "Max（手元）で崩れる",
            "max-width-pc で崩れる",
            "max-width.example で崩れる",
            "pc-max-width で崩れる",
            "max-width の幅は、Max で崩れる",
        ] {
            assert_hits(&screen, text, "PC の名前「Max」");
        }
        assert_hits(
            &self::screen("width"),
            "max-width で崩れる",
            "PC の名前「width」",
        );
    }

    #[test]
    fn a_row_of_choices_is_not_a_folder() {
        let screen = screen("");
        for text in [
            "「許可する/断る/あとで」が押せない",
            "許可する/断る/あとでのボタンがMacで押せない",
            "あとで/許可する/断る の順に並ぶ",
            "はい/いいえ/あとで",
            "開く/編集/消す/閉じる が効かない",
        ] {
            assert_passes(&screen, text);
        }
        for text in [
            "保存先は/data2/lab/plan が出る",
            "保存先は/資料/計画 が出る",
            "保存先は/古い資料/計画 が出る",
            "開く/data2/lab/plan が出る",
            "開く/資料/lab/plan が出る",
            "開く/資料/計画.txt が出る",
            "保存した/資料/計画 が出る",
            "という/資料/計画 に置いた",
            "新しい/古い/計画_v2 が出る",
            "開く/home/資料/計画 が出る",
            "/資料/計画 が出る",
        ] {
            assert_hits(&screen, text, FOLDER);
        }
        assert_hits(&screen, &"る/".repeat(MAX_CHOICES), FOLDER);
    }

    #[test]
    fn a_product_name_that_may_be_a_persons_choice_is_shown_to_the_user() {
        for name in [
            "macbook-max",
            "MacBook Neo2",
            "desktop-1234",
            "desktop1234",
            "pc-12-34",
        ] {
            let (screen, text) = (screen(name), format!("{name} で崩れる"));
            assert_passes(&screen, &text);
            let shown = BTreeSet::from([format!("{HOST}「{name}」")]);
            assert_eq!(screen.doubtful(&text), shown, "{name}");
        }
        for name in ["iPhone 15 Pro", "Galaxy S24", "Mac mini"] {
            let (screen, text) = (screen(name), format!("{name} で崩れる"));
            assert_passes(&screen, &text);
            assert!(screen.doubtful(&text).is_empty(), "{name}");
        }
        for name in ["desktop12345", "macbook-pro12345", "desktop-12345"] {
            assert_hits(&screen(name), &format!("{name} で崩れる"), HOST);
        }
    }

    #[test]
    fn only_local_can_be_a_part_of_a_file_name() {
        let screen = screen("");
        for text in [
            "deck.tail1234.ts.net.sh につながらない",
            "box.ts.net.md につながらない",
            "db.internal.json につながらない",
            "box.local につながらない",
        ] {
            assert_hits(&screen, text, "IP アドレスか内の PC の名前");
        }
        assert_passes(&screen, "`settings.local.json` が読めない");
    }

    #[test]
    fn a_number_that_is_not_a_round_count_is_a_secret() {
        let screen = screen("");
        for text in [
            "token: 123456",
            "token=48210973",
            "token: 000000",
            "token: 12345678901234000",
        ] {
            assert_hits(&screen, text, "鍵の形");
        }
        for text in ["token: 200000", "token: 1000000", "token: 1234"] {
            assert_passes(&screen, text);
        }
    }

    #[test]
    fn a_name_beside_code_that_spans_lines_is_a_mention() {
        let screen = screen("");
        for text in [
            "`a\nb` @someone `c`",
            "`a\r\nb` @someone `c`",
            "- x ` y\n- `a\nb` @someone `c`\n- d",
            "``a\nb`` @someone ``c``",
            "`a\n\u{3000}\nb` @someone `c`",
            "`a\n\u{a0}\nb` @someone `c`",
            "｀@someone｀",
            "`a\n\nb\n`c\nd` @someone `e`",
        ] {
            assert_hits(&screen, text, "@名前");
        }
        for text in [
            "`a` と `@media`\n`@media` の幅",
            "x ` y\n\n`@media` の幅",
            "```\nx\n```\n`@media` の幅",
            "```css\nx\n\ny\n```\n`@media` の幅",
        ] {
            assert_passes(&screen, text);
        }
    }
}
