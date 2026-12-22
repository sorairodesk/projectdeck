//! 公開の場所に出す前の検査。見つけたら伏せずに断る（伏字の混じった報告は読めず、伏せ残しにも気づき
//! にくい）。
//!
//! 見るのは、Deck が名前を知っているものと、決まった形だけ：
//!
//! - 秘密と個人情報の形（[`crate::redact`]）と、鍵のような長い英数字の列
//! - ほかの企画の名前・ID・リポジトリ・GitHub の持ち主、作業・Track・セッションの題
//! - 設定にある PC の名前、フォルダの道のり、Slack のチャンネル、除く名前（[`PrivateWords`]）
//! - フォルダの道のり、IP アドレス、内の PC の名前、Deck のリポジトリ以外の URL、セッションの ID
//! - `@名前`（人に通知が飛ぶ）と HTML のコメント（Deck の印と紛れる）
//!
//! 会話の中身を言い換えたものや、Deck の知らない人の名前は見つけられない。最後の守りは、承認で利用者が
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
/// 区切りを抜いて比べる（`Basket Star` と `basket-star`）のは、この長さから。
const MIN_COMPACT: usize = 6;
/// 企画の名前を区切った1つを、それだけで名前とみなす長さ（英数字だけの語、そのほか）。
const MIN_PART_ASCII: usize = 5;
const MIN_PART_OTHER: usize = 4;
/// 題をそのまま引き写したとみなす長さ（英数字だけの題、そのほか）。
const MIN_TITLE_ASCII: usize = 14;
const MIN_TITLE_OTHER: usize = 8;
/// 英字と数字の混じった、これより長い列は鍵とみなす（コミットの40桁の16進は除く）。
const MIN_KEY: usize = 32;

/// ほかの企画の名前がこれと同じでも、名前とはみなさない（Deck の不具合を書くのに要る言葉）。
const PLAIN_WORDS: [&str; 34] = [
    "agent",
    "android",
    "api",
    "app",
    "apps",
    "bot",
    "claude",
    "cli",
    "client",
    "dashboard",
    "deck",
    "demo",
    "docs",
    "duet",
    "example",
    "github",
    "home",
    "idea",
    "ios",
    "issue",
    "mac",
    "main",
    "mcp",
    "notes",
    "project",
    "server",
    "slack",
    "test",
    "tests",
    "track",
    "vault",
    "web",
    "work",
    "worktree",
];

/// 頭がこれで始まれば、手元のフォルダの道のり。
const PATH_HEADS: [&str; 13] = [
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
];

/// 全角の英数記号を半角にし、小文字にする。
fn folded(text: &str) -> String {
    text.chars()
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

/// 公開の場所に書かない言葉1つ。
#[derive(Debug, Clone)]
struct Word {
    kind: &'static str,
    /// 断りに出す、元の書き方。
    shown: String,
    folded: String,
    compact: String,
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
            words.name("PC の名前", host);
        }
        // `ssh` の `利用者@ホスト` は、分けたそれぞれでも見る。
        for part in config
            .devices
            .iter()
            .filter_map(|d| d.ssh.as_deref())
            .flat_map(|ssh| ssh.split(['@', ':']))
        {
            words.name("PC の名前か利用者の名前", part);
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
            words.name("Slack のチャンネル", &channel.id);
            words.name("Slack のチャンネル", channel.name.as_deref().unwrap_or(""));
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
        if compact.chars().count() < min || PLAIN_WORDS.contains(&compact.as_str()) {
            return;
        }
        self.0.push(Word {
            kind,
            shown: name.to_owned(),
            folded,
            compact,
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
            });
        }
    }

    fn folder(&mut self, folder: &Path) {
        if folder.components().count() > 2 {
            self.name("フォルダの道のり", &folder.display().to_string());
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
            });
        whole || (self.compact.len() >= MIN_COMPACT && compact.contains(&self.compact))
    }
}

/// 検査1回分。言葉は、設定のものに、今の Deck にあるほかの企画のものを足す。
pub(super) struct Screen {
    words: Vec<Word>,
    /// `https://github.com/<owner>/<name>`（小文字）。これだけは URL を書いてよい。
    own_url: String,
}

impl Screen {
    pub(super) fn new(reports: &DeckReports, state: &StoredState) -> Self {
        let mut words = reports.words.clone();
        let ours = |project: &ProjectId| project == &reports.project;
        let repo_words = |words: &mut PrivateWords, repo: &RepoRef| {
            if !same_repo(repo, &reports.repo) {
                words.name("GitHub の持ち主", &repo.owner);
                words.name("リポジトリの名前", &repo.name);
            }
        };
        for project in state.projects.iter().filter(|p| !ours(&p.id)) {
            words.name("企画の名前", &project.name);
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
                    words.name("企画の名前", part);
                }
            }
            words.name("企画の ID", &project.id.0);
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
        // Deck 自身の名前と、Deck の企画にもある題は、ほかの企画と同じでも書いてよい。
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
            !own_names.iter().any(|own| own.contains(&word.compact))
                && !own_titles.contains(&word.compact)
        });
        Self {
            words: words.0,
            own_url: format!(
                "https://github.com/{}/{}",
                reports.repo.owner, reports.repo.name
            )
            .to_lowercase(),
        }
    }

    /// 書いてはいけないもの（種類と、秘密でなければその言葉）。同じものは1つにまとめる。
    pub(super) fn hits(&self, text: &str) -> Vec<String> {
        let mut hits: Vec<String> = Vec::new();
        if let Some((_, found)) = crate::redact::redact(text) {
            hits.extend(found.kinds().map(|(kind, _)| kind.to_owned()));
        }
        let (folded, compact) = (folded(text), compact(text));
        for word in &self.words {
            if word.is_in(&folded, &compact) {
                hits.push(format!("{}「{}」", word.kind, word.shown));
            }
        }
        let shapes = [
            (has_key(text), "鍵のような長い英数字"),
            (has_folder(&folded), "フォルダの道のり"),
            (self.has_url(&folded), "Deck のリポジトリ以外の URL"),
            (has_address(&folded), "IP アドレスか内の PC の名前"),
            (has_uuid(&folded), "セッションなどの ID"),
            (
                has_mention(&folded),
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

    fn has_url(&self, folded: &str) -> bool {
        folded.match_indices("://").any(|(at, _)| {
            let start = folded[..at]
                .rfind(|c: char| !c.is_ascii_alphanumeric())
                .map_or(0, |before| {
                    before + folded[before..].chars().next().map_or(1, char::len_utf8)
                });
            !folded[start..]
                .strip_prefix(&self.own_url)
                .is_some_and(|rest| {
                    !rest.chars().next().is_some_and(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | ':')
                    })
                })
        })
    }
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

fn has_folder(folded: &str) -> bool {
    let unix = PATH_HEADS.iter().any(|head| {
        folded.match_indices(head).any(|(at, _)| {
            // `/v2/users/` や `/web/#/home/` は画面と API の道のり。
            !folded[..at].chars().next_back().is_some_and(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '#' | '.' | '-' | '_' | '}')
            })
        })
    });
    let windows = folded.match_indices(":\\").any(|(at, _)| {
        let mut before = folded[..at].chars().rev();
        before.next().is_some_and(|c| c.is_ascii_alphabetic())
            && !before.next().is_some_and(|c| c.is_ascii_alphanumeric())
    });
    unix || windows
}

/// IPv4 のアドレス（自分を指す 127.0.0.1 と 0.0.0.0 は除く）、Tailscale の IPv6、`.local`・`.ts.net` の名前。
fn has_address(folded: &str) -> bool {
    let v4 = folded
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .map(|run| run.trim_matches('.'))
        .any(|run| {
            run.parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| !ip.is_loopback() && !ip.is_unspecified())
        });
    let host = |suffix: &str| {
        folded.match_indices(suffix).any(|(at, _)| {
            folded[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && !folded[at + suffix.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
        })
    };
    v4 || folded.contains("fd7a:115c:") || host(".local") || host(".ts.net") || host(".internal")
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
fn has_mention(folded: &str) -> bool {
    folded.lines().any(|line| {
        let parts: Vec<&str> = line.split('`').collect();
        let last = parts.len() - 1;
        parts.iter().enumerate().any(|(index, part)| {
            // 閉じていない最後の `` ` `` のあとは、囲みの外。
            let code = index % 2 == 1 && index != last;
            !code
                && part.match_indices('@').any(|(at, _)| {
                    let before = part[..at].chars().next_back();
                    let after = part[at + 1..].chars().next();
                    !before.is_some_and(|c| c.is_ascii_alphanumeric())
                        && after.is_some_and(|c| c.is_ascii_alphanumeric())
                })
        })
    })
}
