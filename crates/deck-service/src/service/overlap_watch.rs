//! 並列の作業が merge でぶつかりそうなことを、作業の途中で見つける（#248）。
//!
//! 区画のロック（`lane_lock.rs`）は、同じ区画を触る作業を同時に1つにする。区画は Track に書く見込み
//! なので、区画の違う作業が同じファイルを変えることは防げない（共有の `mod.rs` や、別の区画の型を直すなど）。
//! そのぶつかりは、先の PR が入ったあとに、もう一方の PR が追いつけなくなって初めて分かっていた。
//!
//! ここでは [`EVERY_SECS`] 秒おきに、作業中と Preview の列の Track の、この PC の worktree を比べる。
//!
//! - 比べる作業：しまっていない、クラウドで動かさない Track に紐づいた、Deck が持つ作業用のセッションで、
//!   終わっていないもの（変更の画面が読める worktree だけ。別の端末のものは見ない）。
//! - 比べ方（`worktree_overlap.rs`）：worktree の今の状態（まだコミットしていない変更を含む）を、利用者の
//!   索引に触らずにコミットにし、同じリポジトリの2つの今の状態を `git merge-tree` で merge してみる。
//!   ぶつかるファイルのうち、両方の作業が起点から変えたものだけを数える（片方が起点を取り込んだことで
//!   入った、ほかの人の変更とのぶつかりは数えない）。同じファイルを変えていても、git がそのまま
//!   合わせられるものは知らせない（知らせが多すぎると読まれなくなるため）。
//! - 先と後：Deck が、作業のセッションを始めた時刻（なければ Track を作った時刻）で決める。Track の作業を
//!   途中で別の会話に替えても入れ替わらないよう、終わったものも含めて、その Track の一番早いものを使う。
//!   一度見つけた組の先後は覚えておき、dot への知らせと利用者の判断待ちで同じにする（#788）。
//! - 知らせる会話：1つの worktree に会話が2つ以上あれば、動いているもの、許可や回答を待っているもの、
//!   手を止めているもの、前の実行のもの（`Unknown`）の順に、その中では新しいものを選ぶ。許可や回答を待ったまま
//!   放った会話は、そのあとに動いて手を止めている会話より後にする（[`current_first`]、#787・#892）。
//!   次の見張りまでに会話を替えていることがあるので、「dot に分けさせる」と答えたときに選び直す。
//! - 知らせ方：ぶつかる組を見つけたら、1つの dot（組の先の Track の企画の。いなければもう一方の企画の）に
//!   先後を添えて1回知らせ、後の作業に伝えてもらう。[`REPORT_SECS`] 秒たってもぶつかったままなら、
//!   組ごとの判断待ち（`overlap-pair:<先の Track>:<後の Track>:<開いた時刻>`）で、利用者にどうするかを
//!   選んでもらう。dot のいない組はすぐに聞く。選択肢は次の3つ（dot がいなければ2つ目を出さない）。
//!   - 後から始めた方を、先の Track が終わるまで待たせる（推す）：後の Track の前の Track に先の Track を
//!     足して自動で始める印を付け、作業中なら Todo に戻す。後の作業のセッションには、今の変更をコミットして
//!     push し、そこで止まるよう知らせる（強制では止めない）。先の Track が終われば、`track_order.rs` の
//!     自動の開始が続きを始める。
//!   - dot に Track を分けさせる：dot に組とファイルを知らせ、区画を見直す案を出してもらう。
//!   - このままにする：何もしない。
//!
//!   答えた（閉じた）組は、同じ組で開き直さない。答える前に組が解ければ失効させる。前の版の企画ごとの
//!   判断待ち（`overlap:<企画>:<時刻>`。知らせるだけ）は、見つけたら失効させる。
//! - 読めなかった作業（git が失敗した、チェックポイントを戻している、作業フォルダが分からない、数の上限で
//!   比べなかった）の組は、ぶつかりがなくなったとは見なさず、覚えをそのまま残す。両方を読めて、
//!   ぶつからないと分かった組だけを忘れる。
//! - 覚え（見つけた組と、判断待ちに出した組）は dot の記憶のフォルダの `overlap_watch.json` に残し、
//!   サービスを起こし直しても同じ組を知らせ直さず、聞き直さない。
//! - 書くオブジェクト（今の状態のコミットと merge の結果）は、1回の見張りの間だけの使い捨ての場所に置き、
//!   元のリポジトリの `.git` には積まない。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{QueueTarget, StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::bot_send::BotSent;
use super::codex_messages::is_codex_drain_refusal;
use super::diff::session_repos;
use super::dot_workers::WORKER_NOTICE;
use super::executor_guard::{cannot_resume, is_leaving};
use super::moved::{MovedMemo, MovedRound};
use super::quoted::quoted;
use super::{Service, is_ended, lock, tracks};
use crate::coordinator::coordinator_id;
use crate::worktree_overlap::{self, Look, Scratch};

/// 比べる間隔（秒）。
pub(crate) const EVERY_SECS: i64 = 15 * 60;
/// dot に知らせてから、利用者に知らせるまで（秒）。
pub(crate) const REPORT_SECS: i64 = 60 * 60;
/// 1回に比べる作業の数の上限（組の数は、この2乗に比例する）。
const MAX_WORKERS: usize = 24;
/// 知らせに並べるファイルの数。
const MAX_FILES: usize = 5;
/// 前の版の、企画ごとの判断待ちの ID の頭（`overlap:<企画>:<時刻>`）。見つけたら失効させる。
pub(crate) const OVERLAP_PREFIX: &str = "overlap:";
/// 組ごとの判断待ちの ID の頭（`overlap-pair:<先の Track>:<後の Track>:<開いた時刻>`）。
pub(crate) const PAIR_PREFIX: &str = "overlap-pair:";
/// 選択肢：後の Track を待たせる（推す）。
pub(crate) const HOLD_OPTION: &str = "後から始めた方を、先の Track が終わるまで待たせる";
/// 選択肢：dot に Track を分けさせる（dot がいるときだけ）。
pub(crate) const SPLIT_OPTION: &str = "dot に Track を分けさせる";
/// 選択肢：何もしない。
pub(crate) const LEAVE_OPTION: &str = "このままにする（merge のときに直す）";
/// 待たせたあとで元に戻す方法。
const HOLD_HOW: &str = "待たせた Track の前の Track の指定を外し、作業中に戻せば元どおり。止める前にコミットして push した変更は残る";
/// 待たせる作業のセッションへの知らせの頭。
pub(crate) const SESSION_NOTICE: &str = "［Deck からのぶつかりの知らせ］";

/// 見張りの覚え。見張りだけが取る。
#[derive(Debug, Default)]
pub(crate) struct OverlapWatch {
    /// 覚えのファイル（`overlap_watch.json`）。空なら保存しない。
    path: Option<PathBuf>,
    file: WatchFile,
    last: Option<Timestamp>,
    /// この PC の git が古くて比べられないことを、記録に1回だけ書いた。
    warned: bool,
    /// 待ちのまま放った会話を見分けるための、会話が最後に動いた時刻の覚え。
    moved: MovedMemo,
}

/// 覚えのファイルの中身。サービスを起こし直しても、同じ組を dot に知らせ直さず、利用者が閉じた
/// 判断待ちを開き直さないため、dot の記憶のフォルダの `overlap_watch.json` に残す（Deck の保存の形は
/// 変えない）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WatchFile {
    version: u32,
    /// 見つけた組（[`Clash::key`]）。
    #[serde(default)]
    told: BTreeMap<String, Told>,
    /// 組ごとの判断待ちに出した組（答えたものも、同じ組で聞き直さないために残す）。
    #[serde(default)]
    asked: BTreeMap<String, Asked>,
    /// 「待たせる」を選ばれたのに、できなかった組。次の回に、理由を添えて聞き直す。
    #[serde(default)]
    failed: BTreeMap<String, Failed>,
    /// 待たせた Track ごとの、止まるように頼んだ会話。続きを Codex に渡すのは、この中のものだけ（#2178）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    held: BTreeMap<TrackId, BTreeSet<SessionId>>,
}

/// 組ごとの判断待ちに出した組。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Asked {
    /// 判断待ちの ID。
    pub id: AttentionId,
    pub earlier: Side,
    pub later: Side,
    pub files: BTreeSet<String>,
    /// 「dot に分けさせる」を知らせる dot の企画（選択肢に出したときだけ）。
    #[serde(default)]
    pub dot: Option<ProjectId>,
    /// 判断待ちが閉じた（答えた、閉じた）。同じ組では聞き直さない。
    #[serde(default)]
    pub closed: bool,
}

/// 「待たせる」ができなかった組。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Failed {
    /// 答えた判断待ち（聞き直す判断待ちの `replaces`）。
    pub id: AttentionId,
    pub reason: String,
}

/// 見つけた組。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    /// 最初に見つけた時刻（dot に知らせたなら、その時刻）。
    at: Timestamp,
    tracks: [TrackId; 2],
    projects: BTreeSet<ProjectId>,
    /// dot に知らせたか。
    #[serde(default)]
    dot: bool,
    /// 最初に見つけたときに先とした Track。あとの知らせと判断待ちも、この順にする。この欄を足す前の版の
    /// 覚えにはないので、次に見つけたときに埋める（もう聞いてあればその順、なければ今の順）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first: Option<TrackId>,
}

impl OverlapWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `overlap_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("overlap_watch.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => WatchFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            ..Self::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = WatchFile {
            version: 1,
            ..self.file.clone()
        };
        let result = serde_json::to_string_pretty(&file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    /// 前の見張りから [`EVERY_SECS`] 秒たったか。たっていれば、今を見張った時刻にする。
    fn due(&mut self, now: Timestamp) -> bool {
        if self.last.is_some_and(|at| at.secs_until(now) < EVERY_SECS) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// 比べる作業（1つの worktree）。
#[derive(Debug, Clone)]
struct Worker {
    project: ProjectId,
    track: TrackId,
    title: String,
    session: SessionId,
    /// Track の作業を始めた時刻（[`work_started`]）。
    started: Timestamp,
    dir: PathBuf,
    bases: Vec<String>,
}

/// 組の片方。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Side {
    pub project: ProjectId,
    pub track: TrackId,
    pub title: String,
    pub session: SessionId,
    /// 作業を始めた時刻（[`Worker::started`]）。
    pub started: Timestamp,
}

/// merge でぶつかりそうな2つの Track。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Clash {
    /// 組の名前（Track の ID を並べたもの）。
    pub key: String,
    /// 先に始めた方、後から始めた方の順。
    pub sides: [Side; 2],
    pub files: BTreeSet<String>,
}

impl Clash {
    fn projects(&self) -> BTreeSet<ProjectId> {
        self.sides.iter().map(|side| side.project.clone()).collect()
    }

    fn files_text(&self) -> String {
        files_text(&self.files)
    }

    fn dot_text(&self) -> String {
        let [a, b] = &self.sides;
        format!(
            "{WORKER_NOTICE}Track「{}」（{}、作業セッション ID {}）と Track「{}」（{}、作業セッション ID {}）の作業は同じところを変えていて、このままでは片方が merge されたあと、もう片方の PR がぶつかります（{}）。先に始めたのは「{}」（{}）で、作業を始めた時刻は {}、もう一方は {} です。この順で先に始めた方を先に終えるので、後から始めた「{}」の作業セッション（{}）に、先の PR が入ってから起点を取り込んで直すよう send_to_session で伝えてください。担当を分け直せるなら、それでもかまいません。順番を変えた方がよいと考えたときだけ、自分では変えずに、理由を付けて ask_user で利用者に聞いてください（Deck の判断待ちは順番を変えると決まったあとも元の順で出るので、そのときは「{LEAVE_OPTION}」を選ぶよう、その質問に書いてください）。それ以外は、ぶつかったままなら1時間ほどで Deck が同じ順で利用者に組ごとの判断待ちを出すので、ask_user で重ねて聞かないでください。",
            quoted(&a.title),
            a.track.0,
            a.session.0,
            quoted(&b.title),
            b.track.0,
            b.session.0,
            self.files_text(),
            quoted(&a.title),
            a.track.0,
            a.started,
            b.started,
            quoted(&b.title),
            b.session.0
        )
    }
}

/// ぶつかるファイルを [`MAX_FILES`] 個まで並べる。
fn files_text(files: &BTreeSet<String>) -> String {
    let shown: Vec<&str> = files.iter().take(MAX_FILES).map(String::as_str).collect();
    let rest = files.len().saturating_sub(MAX_FILES);
    let mut text = shown.join("、");
    if rest > 0 {
        text.push_str(&format!(" ほか {rest} ファイル"));
    }
    text
}

/// 比べた結果。
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub clashes: Vec<Clash>,
    /// 今の状態を読めなかった（か、比べなかった）作業の Track。
    pub unread: BTreeSet<TrackId>,
    /// merge を試せなかった組。
    pub untried: BTreeSet<String>,
    /// 見張った（作業中と Preview の列の）Track。比べなかったものも含む。
    pub watched: BTreeSet<TrackId>,
}

/// 新しく聞く組。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PairAsk {
    /// 組の名前（[`Clash::key`]）。
    pub key: String,
    pub earlier: Side,
    pub later: Side,
    pub files: BTreeSet<String>,
    /// 「dot に分けさせる」を知らせる dot の企画（いなければ、その選択肢を出さない）。
    pub dot: Option<ProjectId>,
    /// 前に「待たせる」を選ばれて、できなかったなら、その判断待ちと理由。
    pub failed: Option<Failed>,
}

/// 見張り1回で決めたこと。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// dot に送る知らせ（企画、文）。
    pub dot_notices: Vec<(ProjectId, String)>,
    /// 新しく出す、組ごとの判断待ち。
    pub ask: Vec<PairAsk>,
    /// 答える前に組が解けたので、失効させる判断待ち。
    pub close: Vec<AttentionId>,
}

impl OverlapWatch {
    /// 見つけたぶつかりから、知らせることを決める。`open` は、まだ開いている組ごとの判断待ち（見張りの
    /// 初めに読んだ状態で）。
    pub(crate) fn plan(
        &mut self,
        found: &Found,
        now: Timestamp,
        has_dot: &dyn Fn(&ProjectId) -> bool,
        open: &BTreeSet<AttentionId>,
    ) -> Plan {
        let mut plan = Plan::default();
        // 閉じた判断待ちの組は、答えたものとして聞き直さない（答えの受け口が先に覚えていなくても）。
        for asked in self.file.asked.values_mut() {
            if !asked.closed && !open.contains(&asked.id) {
                asked.closed = true;
            }
        }
        // 覚えのない開いた判断待ち（覚えを保存できなかった、開いた直後に落ちた）は、今ぶつかっている
        // 組のものなら覚え直し、重ねて聞かない。どの組のものでもなければ、あとで失効させる。
        let mut orphans: Vec<(String, AttentionId)> = Vec::new();
        for id in open {
            if self.file.asked.values().any(|asked| &asked.id == id) {
                continue;
            }
            // 状態を読んだあとに答えて、「待たせる」などができなかった判断待ち。もう閉じているので引き取らず、下で
            // 聞き直す（#892）。
            if self.file.failed.values().any(|failed| &failed.id == id) {
                continue;
            }
            let Some((earlier, later)) = pair_tracks(id) else {
                continue;
            };
            let key = clash_key(&earlier, &later);
            let clash = found.clashes.iter().find(|clash| clash.key == key);
            match clash {
                Some(clash) if !self.file.asked.contains_key(&key) => {
                    let [first, second] = clash.sides.clone();
                    let (earlier, later) = if first.track == earlier {
                        (first, second)
                    } else {
                        (second, first)
                    };
                    let dot = clash
                        .sides
                        .iter()
                        .map(|side| &side.project)
                        .find(|project| has_dot(project))
                        .cloned();
                    self.file.asked.insert(
                        key,
                        Asked {
                            id: id.clone(),
                            earlier,
                            later,
                            files: clash.files.clone(),
                            dot,
                            closed: false,
                        },
                    );
                }
                _ => orphans.push((key, id.clone())),
            }
        }
        for clash in &found.clashes {
            let mut clash = clash.clone();
            let projects = clash.projects();
            let told = self
                .file
                .told
                .entry(clash.key.clone())
                .or_insert_with(|| Told {
                    at: now,
                    tracks: [clash.sides[0].track.clone(), clash.sides[1].track.clone()],
                    projects: projects.clone(),
                    dot: false,
                    first: None,
                });
            told.projects = projects;
            // 前に知らせた順のままにする（#788）。順をまだ覚えていなければ（新しい組と、前の版の覚え）、
            // もう聞いてあればその順、なければ今の順で埋める。
            let asked = self.file.asked.get_mut(&clash.key);
            let first = told.first.get_or_insert_with(|| match &asked {
                Some(asked) => asked.earlier.track.clone(),
                None => clash.sides[0].track.clone(),
            });
            if *first == clash.sides[1].track {
                clash.sides.reverse();
            }
            // 答えを待つあいだに会話を替えたら、答えのあとの知らせも今の会話の ID にする（#787）。
            if let Some(asked) = asked.filter(|asked| !asked.closed) {
                for side in [&mut asked.earlier, &mut asked.later] {
                    if let Some(now) = clash.sides.iter().find(|now| now.track == side.track) {
                        side.session = now.session.clone();
                    }
                }
            }
            // 答えた組がまたぶつかっても、dot には知らせ直さない。
            if self
                .file
                .asked
                .get(&clash.key)
                .is_some_and(|asked| asked.closed)
            {
                told.dot = true;
            }
            // 知らせる dot は1つ（組の先の Track の企画の。いなければもう一方の企画の）。
            let dot = clash
                .sides
                .iter()
                .map(|side| &side.project)
                .find(|project| has_dot(project))
                .cloned();
            if !told.dot
                && let Some(dot) = &dot
            {
                told.dot = true;
                told.at = now;
                plan.dot_notices.push((dot.clone(), clash.dot_text()));
            }
            // dot のいない組は、すぐに聞く。
            let due = !told.dot || told.at.secs_until(now) >= REPORT_SECS;
            if !due || self.file.asked.contains_key(&clash.key) {
                continue;
            }
            let [earlier, later] = clash.sides.clone();
            plan.ask.push(PairAsk {
                key: clash.key.clone(),
                earlier,
                later,
                files: clash.files.clone(),
                dot,
                failed: self.file.failed.get(&clash.key).cloned(),
            });
        }
        // 読めずに分からない組は忘れない。
        let clashing: HashSet<&str> = found.clashes.iter().map(|c| c.key.as_str()).collect();
        self.file.told.retain(|key, told| {
            clashing.contains(key.as_str())
                || found.untried.contains(key)
                || told.tracks.iter().any(|t| found.unread.contains(t))
        });
        let told = &self.file.told;
        self.file.failed.retain(|key, _| told.contains_key(key));
        // 答える前に解けた組の判断待ちは失効させる。答えた組は、どちらかの Track を見張らなくなるまで
        // 覚え、同じ組では聞き直さない（解けてまたぶつかっても）。
        self.file.asked.retain(|key, asked| {
            if told.contains_key(key) {
                return true;
            }
            if !asked.closed {
                plan.close.push(asked.id.clone());
                return false;
            }
            [&asked.earlier.track, &asked.later.track]
                .iter()
                .all(|track| found.watched.contains(*track))
        });
        // 覚えのない判断待ちは、組が同じでも別の判断待ちを覚えているか、組がもうぶつかっていなければ
        // 失効させる（読めずに分からない組のものは残す）。
        for (key, id) in orphans {
            let other = self
                .file
                .asked
                .get(&key)
                .is_some_and(|asked| asked.id != id);
            if other || !told.contains_key(&key) {
                plan.close.push(id);
            }
        }
        self.save();
        plan
    }

    /// 判断待ちに出した組を覚える。判断待ちを開く前に覚え、開けなければ [`Self::forget_asked`] で
    /// 忘れる（開いたのに覚えていない判断待ちを作らないため）。
    fn mark_asked(&mut self, key: &str, asked: Asked) {
        self.file.asked.insert(key.to_owned(), asked);
        self.save();
    }

    /// `track` を待たせるときに、止まるように頼んだ会話を覚える。`waits` でなくなった Track の分は忘れる。
    pub(super) fn mark_held(
        &mut self,
        track: &TrackId,
        sessions: BTreeSet<SessionId>,
        waits: impl Fn(&TrackId) -> bool,
    ) {
        self.file.held.retain(|id, _| waits(id));
        self.file.held.insert(track.clone(), sessions);
        self.save();
    }

    /// 開けなかった判断待ちの組を忘れる。
    fn forget_asked(&mut self, key: &str, id: &AttentionId) {
        if self
            .file
            .asked
            .get(key)
            .is_some_and(|asked| &asked.id == id)
        {
            self.file.asked.remove(key);
            self.save();
        }
    }

    /// 判断待ちを開けた組の、前に「待たせる」ができなかった覚えを消す。
    fn opened(&mut self, key: &str) {
        if self.file.failed.remove(key).is_some() {
            self.save();
        }
    }

    /// 答えた判断待ちの組を、閉じたものとして覚えて返す。組ごとの判断待ちでなければ `None`。
    fn answered(&mut self, id: &AttentionId) -> Option<(String, Asked)> {
        let (key, asked) = self
            .file
            .asked
            .iter_mut()
            .find(|(_, asked)| &asked.id == id)?;
        asked.closed = true;
        let found = (key.clone(), asked.clone());
        self.save();
        Some(found)
    }

    /// 選んだ対処ができなかった組を忘れ、次の回に理由を添えて聞き直す。
    fn hold_failed(&mut self, key: &str, id: &AttentionId, reason: String) {
        self.file.asked.remove(key);
        self.file.failed.insert(
            key.to_owned(),
            Failed {
                id: id.clone(),
                reason,
            },
        );
        self.save();
    }
}

/// 比べる作業の Track の列。
fn watched(track: &Track) -> bool {
    track.archived_at.is_none() && matches!(track.column, Column::InProgress | Column::Preview)
}

/// Track に紐づいた作業の会話（終わったものも含む）。
fn track_work_sessions<'a>(
    track: &Track,
    state: &StoredState,
    sessions: &HashMap<&SessionId, &'a AgentSession>,
) -> Vec<&'a AgentSession> {
    tracks::track_session_ids(track, &state.bindings)
        .into_iter()
        .filter_map(|id| sessions.get(id).copied())
        .filter(|session| session.role == Some(SessionRole::Work))
        .collect()
}

/// Track の作業を始めた時刻：その Track の作業の会話（終わったものも含む）のうち、一番早いもの。会話を
/// 途中で替えても変わらない（#788）。会話の始まりが分からなければ、Track を作った時刻とする。
fn work_started(track: &Track, sessions: &[&AgentSession]) -> Timestamp {
    sessions
        .iter()
        .map(|session| session.started_at.unwrap_or(track.created_at))
        .min()
        .unwrap_or(track.created_at)
}

/// 会話と作業フォルダを、同じフォルダの中で今の作業をしている会話が先に来るように並べる：動いているもの、
/// 許可・回答・起こす順番を待っているもの、手を止めているもの、前の実行のもの（`Unknown`）の順に、その中では
/// 新しく始めたものを先に（同じなら ID の順）。いつも同じ会話を選ぶ（#787）。
///
/// 許可や回答を待ったまま放った古い会話は、状態だけでは今の会話と見分けられない。同じフォルダで手を止めている
/// 会話のうち先頭のものが、そのあとに動いていれば、待っている方を手を止めているものの後に回す（#892）。`moved` は
/// 最後に動いた時刻で、読むのが重いので、この比べ方が要るときだけ呼ぶ。分からなければ状態の順のままにする。
fn current_first(
    here: &mut [(&AgentSession, PathBuf)],
    moved: &mut dyn FnMut(&SessionId) -> Option<Timestamp>,
) {
    const RESTING: u8 = 2;
    let rank = |s: &AgentSession| match s.state {
        SessionState::Working => 4,
        SessionState::Unknown => 0,
        state if super::send_queue::session_busy(state) => 3,
        _ => RESTING,
    };
    let mut left: HashSet<SessionId> = HashSet::new();
    for (waiting, dir) in here.iter() {
        if !matches!(
            waiting.state,
            SessionState::WaitingPermission | SessionState::WaitingInput
        ) {
            continue;
        }
        let resting = here
            .iter()
            .filter(|(s, at)| at == dir && rank(s) == RESTING)
            .map(|(s, _)| *s)
            .max_by_key(|s| (s.started_at, &s.id.0));
        // もう終わる Codex には伝えられないので、代わりにしない。
        let Some(resting) = resting.filter(|s| !is_leaving(s)) else {
            continue;
        };
        if let (Some(before), Some(after)) = (moved(&waiting.id), moved(&resting.id))
            && before < after
        {
            left.insert(waiting.id.clone());
        }
    }
    let rank = |s: &AgentSession| match left.contains(&s.id) {
        true => RESTING - 1,
        false => rank(s),
    };
    here.sort_by(|(a, _), (b, _)| {
        (rank(b), b.started_at, &b.id.0).cmp(&(rank(a), a.started_at, &a.id.0))
    });
}

/// 組の名前。
fn clash_key(a: &TrackId, b: &TrackId) -> String {
    let (a, b) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    format!("{}|{}", a.0, b.0)
}

/// 2つの今の状態を merge してみて、ぶつかるファイルを返す（試せなければ `None`）。
type TryMerge<'a> = dyn Fn(&Look, &Look) -> Option<BTreeSet<String>> + 'a;

/// 作業どうしを比べて、ぶつかる組を見つける。`look` と `merge` は `worktree_overlap` の `look` と
/// `conflicts`（試験では差し替える）。
fn find_clashes(
    workers: &[Worker],
    look: &dyn Fn(&Worker) -> Option<Look>,
    merge: &TryMerge<'_>,
) -> Found {
    let mut found = Found::default();
    let mut looks: Vec<(&Worker, Look)> = Vec::new();
    for worker in workers {
        match look(worker) {
            Some(seen) => looks.push((worker, seen)),
            None => {
                found.unread.insert(worker.track.clone());
            }
        }
    }
    let mut clashes: BTreeMap<String, Clash> = BTreeMap::new();
    for (i, (a, a_look)) in looks.iter().enumerate() {
        for (b, b_look) in &looks[i + 1..] {
            if a.track == b.track || a.dir == b.dir || a_look.common_dir != b_look.common_dir {
                continue;
            }
            let both: BTreeSet<&String> = a_look.changed.intersection(&b_look.changed).collect();
            if both.is_empty() {
                continue;
            }
            let key = clash_key(&a.track, &b.track);
            let Some(conflicting) = merge(a_look, b_look) else {
                found.untried.insert(key);
                continue;
            };
            let files: BTreeSet<String> = conflicting
                .into_iter()
                .filter(|file| both.contains(file))
                .collect();
            if files.is_empty() {
                continue;
            }
            let entry = clashes.entry(key.clone()).or_insert_with(|| {
                let side = |w: &Worker| Side {
                    project: w.project.clone(),
                    track: w.track.clone(),
                    title: w.title.clone(),
                    session: w.session.clone(),
                    started: w.started,
                };
                let mut sides = [side(a), side(b)];
                // 先に始めた方を前に（同じ時刻なら Track の ID の順）。
                sides.sort_by(|x, y| (x.started, &x.track.0).cmp(&(y.started, &y.track.0)));
                Clash {
                    key,
                    sides,
                    files: BTreeSet::new(),
                }
            });
            entry.files.extend(files);
        }
    }
    found.clashes = clashes.into_values().collect();
    found
}

/// 組ごとの判断待ちか。
pub(crate) fn is_pair_ask(id: &AttentionId) -> bool {
    id.0.starts_with(PAIR_PREFIX)
}

/// 組ごとの判断待ちの ID から、先の Track と後の Track を読む。
pub(crate) fn pair_tracks(id: &AttentionId) -> Option<(TrackId, TrackId)> {
    let rest = id.0.strip_prefix(PAIR_PREFIX)?;
    let mut parts = rest.split(':');
    let earlier = parts.next().filter(|part| !part.is_empty())?;
    let later = parts.next().filter(|part| !part.is_empty())?;
    parts.next()?;
    Some((TrackId(earlier.into()), TrackId(later.into())))
}

/// 組ごとの判断待ち。
fn pair_item(ask: &PairAsk, now: Timestamp) -> AttentionItem {
    let PairAsk {
        earlier,
        later,
        files,
        dot,
        failed,
        ..
    } = ask;
    let mut options = vec![HOLD_OPTION.to_owned()];
    if dot.is_some() {
        options.push(SPLIT_OPTION.to_owned());
    }
    options.push(LEAVE_OPTION.to_owned());
    let mut premise = format!(
        "先に始めた Track「{}」（{}）と、後から始めた Track「{}」（{}）が、同じファイル {} 個を変えていて、\
         git がそのままでは合わせられない：{}。",
        earlier.title,
        earlier.track.0,
        later.title,
        later.track.0,
        files.len(),
        files_text(files)
    );
    if let Some(failed) = failed {
        premise.push_str(&format!(
            "前に選んだ対処が、できなかった（{}）。",
            failed.reason
        ));
    }
    AttentionItem {
        id: AttentionId(format!(
            "{PAIR_PREFIX}{}:{}:{:x}",
            earlier.track.0,
            later.track.0,
            now.unix_secs()
        )),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "Track「{}」と Track「{}」の作業が、merge でぶつかりそうです（{}）。先に始めたのは「{}」です。\
             後から始めた「{}」を、先の Track が終わるまで待たせると、作業は変更をコミットして push してから\
             止まり、先の Track が終われば Deck が続きを始めます。",
            earlier.title,
            later.title,
            files_text(files),
            earlier.title,
            later.title
        ),
        // 前に「待たせる」ができなかった組は、そのままにすることを推す。
        recommended: Some(if failed.is_some() {
            u32::try_from(options.len() - 1).unwrap_or(0)
        } else {
            0
        }),
        options,
        multi_select: false,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        // 期限なしで待ち、答える前に組が解ければ Deck が失効させる。
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: Some(premise),
        replaces: failed.as_ref().map(|failed| failed.id.clone()),
        resolution: None,
        risk: Some(RiskTier::ReversibleWrite),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: Some(HOLD_HOW.into()),
            until: None,
        }),
        display: None,
        suggestion: None,
    }
}

/// 選んだ選択肢の文。
fn chosen(item: &AttentionItem) -> Option<&str> {
    match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => choice
            .indexes
            .first()
            .and_then(|index| item.options.get(usize::try_from(*index).ok()?))
            .map(String::as_str),
        _ => None,
    }
}

/// [`resume_prompt`] にだけある言葉。
pub(super) const RESUME_MARK: &str =
    "ぶつかりそうだったので、先の Track が終わるまで止めていました。止める前に push した変更を";

/// Track に書いてある自動の開始の指示が、待たせた作業の続きか。
pub(super) fn is_resume_prompt(prompt: &str) -> bool {
    prompt.contains(RESUME_MARK)
}

/// 待たせた Track を、先の Track が終わったあとに続けるときの指示。
fn resume_prompt(asked: &Asked) -> String {
    format!(
        "Track「{}」と同じファイル（{}）を変えていて{RESUME_MARK}土台に、ぶつかるファイルを取り込んだ最新に合わせて直してから、\
         Track「{}」の作業を続けてください。",
        quoted(&asked.earlier.title),
        files_text(&asked.files),
        quoted(&asked.later.title)
    )
}

/// 待たせる作業のセッションへの知らせ。
fn stop_text(asked: &Asked) -> String {
    format!(
        "{SESSION_NOTICE}この作業（Track「{}」）は、先に始めた Track「{}」と同じファイル（{}）を変えていて、\
         merge でぶつかりそうです。利用者が、先の Track が終わるまでこちらを待たせると決めました。\
         今の変更をコミットして push し、そこで止まってください（新しい変更は始めないでください）。\
         先の Track が終われば、Deck が自動で続きを始めます。",
        quoted(&asked.later.title),
        quoted(&asked.earlier.title),
        files_text(&asked.files)
    )
}

/// dot に Track を分けさせる知らせ。
fn split_text(asked: &Asked) -> String {
    let Asked { earlier, later, .. } = asked;
    format!(
        "{WORKER_NOTICE}Track「{}」（{}、作業セッション ID {}）と Track「{}」（{}、作業セッション ID {}）は\
         同じファイル（{}）を変えていて、merge でぶつかりそうです（先に始めたのは「{}」）。利用者が、\
         bot に Track の分け方を見直してもらうと決めました。区画を見直して Track を分けるか、片方に寄せる\
         案を作り、ask_user で利用者に出してください。Idea を Todo に上げたり、Track を採用したりは\
         しないでください。",
        quoted(&earlier.title),
        earlier.track.0,
        earlier.session.0,
        quoted(&later.title),
        later.track.0,
        later.session.0,
        files_text(&asked.files),
        quoted(&earlier.title)
    )
}

impl Service {
    /// 並列の作業のぶつかりを見張る。定期の処理から呼び、[`EVERY_SECS`] 秒より詰めない。
    pub fn watch_overlaps(&self) -> Result<(), StoreError> {
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        if self.draining() || self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.clock.now();
        if !lock(&self.overlap_watch).due(now) {
            return Ok(());
        }
        if !worktree_overlap::supported() {
            let mut watch = lock(&self.overlap_watch);
            if !watch.warned {
                watch.warned = true;
                eprintln!(
                    "deck-service: この PC の git は 2.40 より古いので、並列の作業のぶつかりを見張らない"
                );
            }
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let (workers, skipped, watching) = self.overlap_workers(&state);
        let mut found = if workers.len() < 2 {
            Found::default()
        } else {
            match Scratch::new() {
                Ok(scratch) => {
                    let look = |worker: &Worker| match worktree_overlap::look(
                        &worker.dir,
                        &worker.bases,
                        &scratch,
                    ) {
                        Ok(seen) => Some(seen),
                        Err(error) => {
                            eprintln!(
                                "deck-service: ぶつかりの見張り: {} の今の状態を読めない: {error}",
                                worker.dir.display()
                            );
                            None
                        }
                    };
                    let merge = |a: &Look, b: &Look| {
                        worktree_overlap::conflicts(&scratch, &a.common_dir, &a.commit, &b.commit)
                            .map_err(|error| {
                                eprintln!(
                                    "deck-service: ぶつかりの見張り: merge を試せない: {error}"
                                );
                            })
                            .ok()
                    };
                    find_clashes(&workers, &look, &merge)
                }
                Err(error) => {
                    eprintln!("deck-service: ぶつかりの見張り: {error}");
                    Found {
                        unread: workers.iter().map(|w| w.track.clone()).collect(),
                        ..Found::default()
                    }
                }
            }
        };
        found.watched = watching;
        found.unread.extend(skipped);
        let dots: HashSet<_> = lock(&self.dots).keys().cloned().collect();
        let has_dot = |project: &ProjectId| dots.contains(&coordinator_id(project));
        let open: BTreeSet<AttentionId> = state
            .open_attention
            .iter()
            .filter(|a| is_pair_ask(&a.id))
            .map(|a| a.id.clone())
            .collect();
        let plan = lock(&self.overlap_watch).plan(&found, now, &has_dot, &open);
        if !plan.dot_notices.is_empty() {
            let mut runtime = lock(&self.runtime);
            for (project, text) in &plan.dot_notices {
                eprintln!("deck-service: ぶつかりの見張り: {project} の dot にぶつかりを知らせる");
                let repos = self.repos_of_project(project);
                self.queue_dot_result(
                    runtime.as_mut(),
                    &coordinator_id(project),
                    repos,
                    text.clone(),
                );
            }
        }
        self.report_overlaps(&state, &plan, now);
        Ok(())
    }

    /// 比べる作業と、比べなかった作業の Track（チェックポイントを戻している、続きを送れない Codex、数の上限を超えた）。
    /// 変更を読む場所が設定されていなければ、ない。
    /// 見張る Track（作業中と Preview の列の、クラウドで動かさないもの）も返す。比べる作業のない Track
    /// （作業のセッションを閉じた、終わった、企画を外したなど）も、ぶつかりがなくなったとは見なさず、比べなかった
    /// Track に入れる。
    fn overlap_workers(
        &self,
        state: &StoredState,
    ) -> (Vec<Worker>, BTreeSet<TrackId>, BTreeSet<TrackId>) {
        let mut skipped = BTreeSet::new();
        let mut watching = BTreeSet::new();
        let Some(places) = self.diff_places.get() else {
            return (Vec::new(), skipped, watching);
        };
        let mut workers = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let sessions: HashMap<&SessionId, &AgentSession> =
            state.sessions.iter().map(|s| (&s.id, s)).collect();
        let removed = self.unused_projects(state);
        let mut moved = lock(&self.overlap_watch).moved.round();
        for track in state.tracks.iter().filter(|t| watched(t)) {
            if self.cloud_thread(&track.id).is_some() {
                continue;
            }
            watching.insert(track.id.clone());
            // 使っていない企画（外したものなど）の作業は比べず、知らせたことと答えを、足し直すときまで覚えておく（#419）。
            if removed.contains(&track.project) {
                skipped.insert(track.id.clone());
                continue;
            }
            let before = workers.len();
            let mine = track_work_sessions(track, state, &sessions);
            let started = work_started(track, &mine);
            let (here, unread) = self.place_sessions(mine, &mut moved);
            // 読めない作業は、ぶつかりがなくなったとは見なさない。
            if unread {
                skipped.insert(track.id.clone());
            }
            for (session, dir) in here {
                let id = &session.id;
                if seen.contains(&dir) {
                    continue;
                }
                // 伝える相手がいないので組に入れない。変更は残っているので、ぶつかりがなくなったとは見なさない。
                if cannot_resume(session) {
                    skipped.insert(track.id.clone());
                    continue;
                }
                seen.insert(dir.clone());
                workers.push(Worker {
                    project: track.project.clone(),
                    track: track.id.clone(),
                    title: track.title.clone(),
                    session: id.clone(),
                    started,
                    dir,
                    bases: self.diff_bases_for(&session_repos(state, id), places),
                });
            }
            if workers.len() == before {
                skipped.insert(track.id.clone());
            }
        }
        moved.finish(&mut lock(&self.overlap_watch).moved);
        if workers.len() > MAX_WORKERS {
            eprintln!(
                "deck-service: ぶつかりの見張り: 作業が {} あるので、先の {MAX_WORKERS} だけを比べる",
                workers.len()
            );
            skipped.extend(workers.drain(MAX_WORKERS..).map(|w| w.track));
        }
        (workers, skipped, watching)
    }

    /// Track の作業の会話のうち、知らせられるもの（Deck が持つ、終わっていないもの）を作業フォルダと組にし、今の作業を
    /// しているものが先に来るように並べる（[`current_first`]）。作業フォルダを読めない（チェックポイントを戻して
    /// いるなど）会話があれば、除いて `true` を返す。`inner` を取るので、持ったまま呼ばない。
    fn place_sessions<'a>(
        &self,
        mine: Vec<&'a AgentSession>,
        moved: &mut MovedRound,
    ) -> (Vec<(&'a AgentSession, PathBuf)>, bool) {
        let mut unread = false;
        let mut here = Vec::new();
        for session in mine {
            if !matches!(session.ownership, Ownership::Owned(_)) || is_ended(session.state) {
                continue;
            }
            let dir = self
                .ensure_not_restoring(&session.id)
                .and_then(|()| self.work_dir(&session.id, "ぶつかりを確かめられる"));
            match dir {
                Ok((dir, _)) => here.push((session, dir)),
                Err(_) => unread = true,
            }
        }
        current_first(&mut here, &mut |id| {
            moved.get(lock(&self.inner).store.as_ref(), id)
        });
        (here, unread)
    }

    /// 組の会話を、今の作業をしているものに選び直す（#892）。見張りは [`EVERY_SECS`] 秒おきなので、答えるまでに
    /// 会話を替えていることがある。前と同じ worktree の会話から選び、前の会話がもう使えず、その worktree に会話が
    /// なければ、同じ Track の別の worktree のものにする。どれもなければ変えない。
    fn retake_sessions(&self, asked: &mut Asked) {
        let state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!(
                    "deck-service: ぶつかりの見張り: 今の会話を選び直せない（前に選んだものを知らせる）: {error}"
                );
                return;
            }
        };
        let sessions: HashMap<&SessionId, &AgentSession> =
            state.sessions.iter().map(|s| (&s.id, s)).collect();
        let mut moved = MovedMemo::default().round();
        for side in [&mut asked.earlier, &mut asked.later] {
            let Some(track) = state.tracks.iter().find(|t| t.id == side.track) else {
                continue;
            };
            let mine = track_work_sessions(track, &state, &sessions);
            let (mut here, _) = self.place_sessions(mine, &mut moved);
            here.retain(|(session, _)| !cannot_resume(session));
            let before = self.work_dir(&side.session, "ぶつかりを確かめられる").ok();
            let same = here
                .iter()
                .find(|(_, dir)| before.as_ref().is_some_and(|(before, _)| before == dir));
            let gone = sessions
                .get(&side.session)
                .is_none_or(|s| is_ended(s.state) || cannot_resume(s));
            if let Some((session, _)) = same.or(here.first().filter(|_| gone)) {
                side.session = session.id.clone();
            }
        }
    }

    /// 長く続くぶつかりを組ごとの判断待ちで聞き、答える前に解けた組の判断待ちを失効させる。
    fn report_overlaps(&self, state: &StoredState, plan: &Plan, now: Timestamp) {
        // 前の版の、企画ごとの判断待ち（知らせるだけ）は、組ごとの判断待ちに替えたので失効させる。
        for open in state
            .open_attention
            .iter()
            .filter(|a| a.id.0.starts_with(OVERLAP_PREFIX))
        {
            self.close_stall(&open.id, now);
        }
        for id in &plan.close {
            eprintln!("deck-service: ぶつかりの見張り: 組のぶつかりが解けたので {id} を失効させる");
            self.close_stall(id, now);
        }
        for ask in &plan.ask {
            self.open_pair(ask, now);
        }
    }

    /// 組ごとの判断待ちを出す。開く前に覚え、開けなければ忘れて、次の回に出し直す。
    fn open_pair(&self, ask: &PairAsk, now: Timestamp) {
        let item = pair_item(ask, now);
        let id = item.id.clone();
        lock(&self.overlap_watch).mark_asked(
            &ask.key,
            Asked {
                id: id.clone(),
                earlier: ask.earlier.clone(),
                later: ask.later.clone(),
                files: ask.files.clone(),
                dot: ask.dot.clone(),
                closed: false,
            },
        );
        let opened = {
            let mut inner = lock(&self.inner);
            // 頭で確かめてからここまでの間に停止していれば、開かずに次の回へ残す（#773）。
            if !self.bot_running() {
                drop(inner);
                lock(&self.overlap_watch).forget_asked(&ask.key, &id);
                return;
            }
            self.record(&mut inner, now, DeckEvent::AttentionOpened(item))
        };
        match opened {
            Ok(()) => {
                eprintln!(
                    "deck-service: ぶつかりの見張り: 「{}」と「{}」のぶつかりを聞いた（{id}）",
                    ask.earlier.title, ask.later.title
                );
                lock(&self.overlap_watch).opened(&ask.key);
            }
            Err(error) => {
                eprintln!(
                    "deck-service: ぶつかりの判断待ちを開けない（次の回に開き直す）: {error}"
                );
                lock(&self.overlap_watch).forget_asked(&ask.key, &id);
            }
        }
    }

    /// 組ごとの判断待ちの答えを行う（同じ要求の繰り返しでは呼ばない）。`runtime` のロックを持ったまま
    /// 呼ぶ。閉じただけ、「このままにする」なら何もしない（同じ組では聞き直さない）。
    pub(super) fn deliver_overlap_answer(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) {
        let Some((key, mut asked)) = lock(&self.overlap_watch).answered(&item.id) else {
            return;
        };
        match chosen(item) {
            Some(HOLD_OPTION) => {
                if let Err(error) = self.hold_later(runtime, &asked) {
                    eprintln!(
                        "deck-service: ぶつかりの見張り: 「{}」を待たせられない（次の回に聞き直す）: {}",
                        asked.later.title, error.message
                    );
                    lock(&self.overlap_watch).hold_failed(&key, &item.id, error.message);
                }
            }
            Some(SPLIT_OPTION) => {
                self.retake_sessions(&mut asked);
                if let Err(reason) = self.tell_dot_to_split(runtime, &asked) {
                    lock(&self.overlap_watch).hold_failed(&key, &item.id, reason);
                }
            }
            _ => {}
        }
    }

    /// 後の Track を先の Track のあとに回し、後の作業のセッションに、コミットして push して止まるよう
    /// 知らせる。知らせられなくても、待たせたままにする（記録に書く）。
    fn hold_later(&self, runtime: &mut dyn AgentRuntime, asked: &Asked) -> Result<(), ApiError> {
        let key = IdempotencyKey(format!("overlap-hold-{}", asked.id.0));
        let state = lock(&self.inner).store.state()?;
        // 先の Track がもう終わっていれば、待たせる意味がない。
        if state
            .tracks
            .iter()
            .find(|track| track.id == asked.earlier.track)
            .is_some_and(|track| super::track_order::is_done(track, &state.works))
        {
            eprintln!(
                "deck-service: ぶつかりの見張り: 「{}」はもう終わったので、「{}」を待たせない",
                asked.earlier.title, asked.later.title
            );
            return Ok(());
        }
        self.hold_track_after(
            &asked.later.track,
            &asked.earlier.track,
            &resume_prompt(asked),
            &key,
        )?;
        eprintln!(
            "deck-service: ぶつかりの見張り: 「{}」を「{}」が終わるまで待たせる",
            asked.later.title, asked.earlier.title
        );
        // 使っていない企画（外したものなど）の作業は、もう Deck からは進めないので、順番だけを変える（#419）。
        let later = state.tracks.iter().find(|t| t.id == asked.later.track);
        if later.is_some_and(|track| !self.is_project_in_use(&track.project)) {
            return Ok(());
        }
        // 後の Track の、今動いている作業のセッションすべてに知らせる（見つけたときのセッションが
        // 閉じて、別のセッションで続けていることもある）。
        let mut sessions: BTreeSet<SessionId> = BTreeSet::new();
        if let Some(track) = later {
            sessions.extend(
                tracks::track_session_ids(track, &state.bindings)
                    .into_iter()
                    .cloned(),
            );
        }
        sessions.insert(asked.later.session.clone());
        let waits = |id: &TrackId| {
            let auto = state.tracks.iter().find(|track| &track.id == id);
            auto.and_then(|track| track.auto_start.as_ref())
                .is_some_and(|auto| auto.started.is_none())
        };
        lock(&self.overlap_watch).mark_held(&asked.later.track, sessions.clone(), waits);
        let text = stop_text(asked);
        for session in sessions {
            if let Err(error) = self.tell_session(runtime, &session, &text) {
                eprintln!(
                    "deck-service: ぶつかりの見張り: {session} に止まるよう知らせられない: {}",
                    error.message
                );
            }
        }
        Ok(())
    }

    /// `track` を待たせたときに、止まるように頼んだ会話。
    pub(super) fn held_by_overlap(&self, track: &TrackId) -> BTreeSet<SessionId> {
        let watch = lock(&self.overlap_watch);
        watch.file.held.get(track).cloned().unwrap_or_default()
    }

    /// 作業のセッションに Deck から知らせる。ターンの途中なら順番待ちにため、ターンが終わってから渡す
    /// （強制では止めない）。もう動いていない（終わった、前の実行のものになった）セッションには送らない：
    /// 止めるものがなく、続きは先の Track が終わってから Deck が始める。
    fn tell_session(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
    ) -> Result<(), ApiError> {
        // 届いている出来事を先に取り込み、今の状態で決める。
        self.pump_locked(runtime);
        let session = self.owned_session(id)?;
        if session.role != Some(SessionRole::Work)
            || is_ended(session.state)
            || session.state == SessionState::Unknown
        {
            return Ok(());
        }
        // もう終わる Codex には伝えない。止めるものがなくなる。
        if let Err(refused) = self.ensure_codex_listens(&session)
            && !is_codex_drain_refusal(&refused.message)
        {
            return Err(refused);
        }
        // チェックポイントへ戻している間と、bot の停止中・リポジトリの保護中は、ためるだけにする（渡すときに確かめ
        // 直す）。答えを受けて1度だけ知らせるので、ここで捨てると、待たせたことがセッションに伝わらない。Codex では、
        // 版の切り替えの準備中も同じ（切り替えを見送れば、会話は続く）。
        if self.ensure_not_restoring(id).is_ok() {
            match self.bot_send_to_session(runtime, id, text, &[]) {
                Ok(BotSent::Sent(_) | BotSent::Queued(_)) => return Ok(()),
                // 届いたか分からないものは、送り直さない。
                Ok(sent @ BotSent::Unconfirmed) => return sent.accepted(true).map(|_| ()),
                Err(error) if error.kind == ApiErrorKind::Internal => return Err(error),
                Ok(BotSent::Held) => {}
                Err(error) => eprintln!(
                    "deck-service: ぶつかりの見張り: {id} にすぐ渡せないので、順番待ちにためる: {}",
                    error.message
                ),
            }
        }
        self.put_bot_message(QueueTarget::Session(id.clone()), Vec::new(), text)?;
        Ok(())
    }

    /// 組を dot に知らせ、Track の分け方を見直してもらう。dot がいなければ、その理由を返す（次の回に
    /// 聞き直す）。
    fn tell_dot_to_split(
        &self,
        runtime: &mut dyn AgentRuntime,
        asked: &Asked,
    ) -> Result<(), String> {
        let Some(project) = &asked.dot else {
            return Err("知らせる dot がいない".into());
        };
        let id = coordinator_id(project);
        if !lock(&self.dots).contains_key(&id) {
            eprintln!(
                "deck-service: ぶつかりの見張り: {project} の dot がいないので、分け方の見直しを頼めない"
            );
            return Err("知らせる dot がいない".into());
        }
        let repos = self.repos_of_project(project);
        self.queue_dot_answer(runtime, &id, repos, split_text(asked));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quoted::TRICKY;

    const T: i64 = 1_796_117_400;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn p(name: &str) -> ProjectId {
        ProjectId(name.into())
    }

    fn worker(track: &str, dir: &str) -> Worker {
        Worker {
            project: p("p"),
            track: TrackId(track.into()),
            title: format!("題 {track}"),
            session: SessionId(format!("s-{track}")),
            // 名前の後ろの Track ほど先に始めた。
            started: at(-(track.as_bytes()[0] as i64)),
            dir: PathBuf::from(dir),
            bases: Vec::new(),
        }
    }

    fn looked(common: &str, commit: &str, files: &[&str]) -> Look {
        Look {
            common_dir: PathBuf::from(common),
            commit: commit.into(),
            changed: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn side(project: &str, track: &str) -> Side {
        Side {
            project: p(project),
            track: TrackId(track.into()),
            title: track.into(),
            session: SessionId(format!("s-{track}")),
            started: at(0),
        }
    }

    fn clash(a: &str, b: &str, project: &str) -> Clash {
        Clash {
            key: clash_key(&TrackId(a.into()), &TrackId(b.into())),
            sides: [side(project, a), side(project, b)],
            files: BTreeSet::from(["x.rs".to_string()]),
        }
    }

    fn found(clashes: Vec<Clash>) -> Found {
        Found {
            clashes,
            ..Found::default()
        }
    }

    #[test]
    fn only_files_both_changed_and_git_cannot_merge_make_a_clash() {
        let workers = vec![
            worker("a", "/w/a"),
            worker("b", "/w/b"),
            worker("c", "/w/c"),
            worker("d", "/w/d"),
            // 同じ Track の2つ目の worktree とは比べない。
            worker("a", "/w/a2"),
            // 読めない作業。
            worker("e", "/w/e"),
        ];
        let look = |w: &Worker| {
            Some(match w.dir.to_str().unwrap() {
                "/w/a" => looked("/r", "1", &["x.rs", "y.rs", "base.rs"]),
                "/w/a2" => looked("/r", "5", &["x.rs"]),
                "/w/b" => looked("/r", "2", &["x.rs", "y.rs"]),
                // 別のリポジトリとは比べない。
                "/w/c" => looked("/other", "3", &["x.rs"]),
                "/w/e" => return None,
                // 重なるファイルがなければ merge を試さない。
                _ => looked("/r", "4", &["z.rs"]),
            })
        };
        let tried = std::cell::RefCell::new(Vec::new());
        let merge = |a: &Look, b: &Look| {
            tried
                .borrow_mut()
                .push(format!("{}-{}", a.commit, b.commit));
            // base.rs は片方しか変えていない（起点を取り込んだことで入ったぶつかり）。y.rs は git が合わせる。
            Some(BTreeSet::from(["x.rs".to_string(), "base.rs".to_string()]))
        };
        let found = find_clashes(&workers, &look, &merge);
        // a と b、a2 と b は同じ組（a|b）にまとめる。
        assert_eq!(found.clashes.len(), 1, "{found:?}");
        let clash = &found.clashes[0];
        assert_eq!(clash.key, "a|b");
        assert_eq!(clash.files, BTreeSet::from(["x.rs".to_string()]));
        // 先に始めた b が前。
        assert_eq!(clash.sides[0].track.0, "b");
        assert_eq!(*tried.borrow(), vec!["1-2", "2-5"]);
        assert_eq!(found.unread, BTreeSet::from([TrackId("e".into())]));
        let text = clash.dot_text();
        assert!(
            text.contains("Track「題 a」（a、作業セッション ID s-a）"),
            "{text}"
        );
        assert!(text.contains("send_to_session"), "{text}");

        // merge を試せなかった組は、分からない組として返す。
        let found = find_clashes(&workers[..2], &look, &|_: &Look, _: &Look| None);
        assert!(found.clashes.is_empty());
        assert_eq!(found.untried, BTreeSet::from(["a|b".to_string()]));
    }

    fn watching(found: Found, tracks: &[&str]) -> Found {
        Found {
            watched: tracks.iter().map(|t| TrackId((*t).into())).collect(),
            ..found
        }
    }

    fn opened(watch: &mut OverlapWatch, ask: &PairAsk, id: &str) {
        watch.mark_asked(
            &ask.key,
            Asked {
                id: AttentionId(id.into()),
                earlier: ask.earlier.clone(),
                later: ask.later.clone(),
                files: ask.files.clone(),
                dot: ask.dot.clone(),
                closed: false,
            },
        );
        watch.opened(&ask.key);
    }

    /// 覚えている判断待ちがみな開いたままで見張る。
    fn plan_open(
        watch: &mut OverlapWatch,
        found: &Found,
        now: Timestamp,
        has_dot: &dyn Fn(&ProjectId) -> bool,
    ) -> Plan {
        let open: BTreeSet<AttentionId> = watch
            .file
            .asked
            .values()
            .filter(|asked| !asked.closed)
            .map(|asked| asked.id.clone())
            .collect();
        watch.plan(found, now, has_dot, &open)
    }

    /// 判断待ちがみな閉じたあとで見張る。
    fn plan_closed(
        watch: &mut OverlapWatch,
        found: &Found,
        now: Timestamp,
        has_dot: &dyn Fn(&ProjectId) -> bool,
    ) -> Plan {
        watch.plan(found, now, has_dot, &BTreeSet::new())
    }

    /// 調べているあいだに停止したら、組の判断待ちを開かず、聞いたとも覚えない（#773）。
    #[test]
    fn a_pause_while_looking_opens_no_pair_and_forgets_it() {
        let h = super::super::board_sync::tests::harness();
        let clash = clash("a", "b", "p");
        let [earlier, later] = clash.sides;
        let ask = PairAsk {
            key: clash.key,
            earlier,
            later,
            files: clash.files,
            dot: None,
            failed: None,
        };
        let open = || {
            let state = lock(&h.service.inner).store.state().unwrap();
            state.open_attention.len()
        };
        h.service.bot_test_pause_now();
        h.service.open_pair(&ask, at(0));
        assert_eq!(open(), 0);
        assert!(lock(&h.service.overlap_watch).file.asked.is_empty());
        assert_eq!(h.service.bot_drive().unwrap(), BotPhase::Paused);
        h.service.bot_test_command(BotOperation::Resume);
        h.service.open_pair(&ask, at(60));
        assert_eq!(open(), 1);
    }

    #[test]
    fn a_clash_is_told_to_the_dot_once_and_asked_per_pair_after_an_hour() {
        let mut watch = OverlapWatch::default();
        let one = found(vec![clash("a", "b", "p")]);
        let has_dot = |_: &ProjectId| true;

        let plan = plan_open(&mut watch, &one, at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert!(plan.dot_notices[0].1.contains("x.rs"));
        assert!(plan.ask.is_empty() && plan.close.is_empty());

        let plan = plan_open(&mut watch, &one, at(REPORT_SECS - 1), &has_dot);
        assert!(plan.dot_notices.is_empty() && plan.ask.is_empty());

        let plan = plan_open(&mut watch, &one, at(REPORT_SECS), &has_dot);
        assert!(plan.dot_notices.is_empty());
        assert_eq!(plan.ask.len(), 1);
        let ask = &plan.ask[0];
        assert_eq!(
            (ask.earlier.track.0.as_str(), ask.later.track.0.as_str()),
            ("a", "b")
        );
        assert_eq!(ask.dot, Some(p("p")));
        assert_eq!(ask.failed, None);
        opened(&mut watch, ask, "overlap-pair:a:b:1");

        // 開いているあいだは聞き直さない。新しい組は、その組だけを聞く。
        let two = found(vec![clash("a", "b", "p"), clash("c", "d", "p")]);
        let plan = plan_open(&mut watch, &two, at(REPORT_SECS + 900), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert!(plan.ask.is_empty());
        let plan = plan_open(&mut watch, &two, at(2 * REPORT_SECS + 900), &has_dot);
        assert_eq!(plan.ask.len(), 1);
        assert_eq!(plan.ask[0].key, "c|d");
        opened(&mut watch, &plan.ask[0], "overlap-pair:c:d:2");

        // 答える前に a|b が解ければ、その判断待ちだけを失効させる。
        let plan = plan_open(
            &mut watch,
            &found(vec![clash("c", "d", "p")]),
            at(2 * REPORT_SECS + 1800),
            &has_dot,
        );
        assert_eq!(plan.close, vec![AttentionId("overlap-pair:a:b:1".into())]);
        assert!(plan.ask.is_empty());
        // また起きれば、dot に知らせ直す。
        let plan = plan_open(&mut watch, &two, at(2 * REPORT_SECS + 2700), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert!(plan.ask.is_empty() && plan.close.is_empty());
    }

    #[test]
    fn an_answered_pair_is_not_asked_again() {
        let mut watch = OverlapWatch::default();
        let one = watching(found(vec![clash("a", "b", "p")]), &["a", "b"]);
        let no_dot = |_: &ProjectId| false;
        let plan = plan_open(&mut watch, &one, at(0), &no_dot);
        assert_eq!(plan.ask.len(), 1);
        opened(&mut watch, &plan.ask[0], "overlap-pair:a:b:1");
        // 利用者が答えた（閉じた）。答えの受け口より見張りが先に気づいても、聞き直さない。
        let plan = plan_closed(&mut watch, &one, at(900), &no_dot);
        assert!(plan.ask.is_empty() && plan.close.is_empty());
        assert!(
            watch
                .answered(&AttentionId("overlap-pair:a:b:1".into()))
                .is_some()
        );
        assert!(
            watch
                .answered(&AttentionId("overlap-pair:x:y:1".into()))
                .is_none()
        );
        // 解けても、両方を見張るあいだは覚えておき、またぶつかっても聞き直さない。
        let none = watching(Found::default(), &["a", "b"]);
        let plan = plan_closed(&mut watch, &none, at(1800), &no_dot);
        assert!(plan.close.is_empty());
        let plan = plan_closed(&mut watch, &one, at(2700), &no_dot);
        assert!(plan.ask.is_empty());
        // どちらかを見張らなくなれば忘れる（作業を待たせて Todo に戻したなど）。
        let plan = plan_closed(
            &mut watch,
            &watching(Found::default(), &["a"]),
            at(3600),
            &no_dot,
        );
        assert!(plan.close.is_empty());
        let plan = plan_closed(&mut watch, &one, at(4500), &no_dot);
        assert_eq!(plan.ask.len(), 1);
    }

    #[test]
    fn a_hold_that_failed_is_asked_again_with_its_reason() {
        let mut watch = OverlapWatch::default();
        let one = found(vec![clash("a", "b", "p")]);
        let no_dot = |_: &ProjectId| false;
        let plan = plan_open(&mut watch, &one, at(0), &no_dot);
        opened(&mut watch, &plan.ask[0], "overlap-pair:a:b:1");
        let (key, _) = watch
            .answered(&AttentionId("overlap-pair:a:b:1".into()))
            .unwrap();
        watch.hold_failed(
            &key,
            &AttentionId("overlap-pair:a:b:1".into()),
            "輪になる".into(),
        );
        let plan = plan_closed(&mut watch, &one, at(900), &no_dot);
        assert_eq!(plan.ask.len(), 1);
        let failed = plan.ask[0].failed.clone().unwrap();
        assert_eq!(failed.reason, "輪になる");
        let item = pair_item(&plan.ask[0], at(900));
        assert_eq!(
            item.replaces,
            Some(AttentionId("overlap-pair:a:b:1".into()))
        );
        assert!(item.premise.unwrap().contains("輪になる"));
        // できなかった組では、そのままにすることを推す（選択肢はみな残す）。
        assert_eq!(item.options, vec![HOLD_OPTION, LEAVE_OPTION]);
        assert_eq!(item.recommended, Some(1));
        // 出し直したら、できなかった理由は忘れる。
        opened(&mut watch, &plan.ask[0], "overlap-pair:a:b:2");
        assert!(watch.file.failed.is_empty());
    }

    /// 見張りが状態を読んだあとに「待たせる」と答え、それができなかった。読んだ状態ではまだ開いているが、もう
    /// 答えた判断待ちなので引き取らず、その回に理由を添えて聞き直す（#892 の6）。
    #[test]
    fn a_hold_that_failed_while_looking_is_not_taken_as_open() {
        let mut watch = OverlapWatch::default();
        let one = found(vec![clash("a", "b", "p")]);
        let no_dot = |_: &ProjectId| false;
        let plan = plan_open(&mut watch, &one, at(0), &no_dot);
        let id = AttentionId("overlap-pair:a:b:1".into());
        opened(&mut watch, &plan.ask[0], &id.0);
        let (key, _) = watch.answered(&id).unwrap();
        watch.hold_failed(&key, &id, "輪になる".into());

        let plan = watch.plan(&one, at(900), &no_dot, &BTreeSet::from([id.clone()]));
        assert!(plan.close.is_empty(), "{plan:?}");
        assert_eq!(plan.ask.len(), 1, "{plan:?}");
        assert_eq!(plan.ask[0].failed.as_ref().unwrap().id, id);
        // ほかの判断待ちが開いていれば、今までどおり引き取って重ねない。
        let other = AttentionId("overlap-pair:a:b:2".into());
        let plan = watch.plan(&one, at(1800), &no_dot, &BTreeSet::from([other.clone()]));
        assert!(plan.ask.is_empty() && plan.close.is_empty(), "{plan:?}");
        assert_eq!(watch.file.asked[&key].id, other);
    }

    #[test]
    fn a_pair_that_could_not_be_read_is_not_forgotten() {
        for has_dot in [true, false] {
            let mut watch = OverlapWatch::default();
            let dot = move |_: &ProjectId| has_dot;
            let plan = plan_open(&mut watch, &found(vec![clash("a", "b", "p")]), at(0), &dot);
            assert_eq!(plan.ask.len(), usize::from(!has_dot));
            let plan = plan_open(
                &mut watch,
                &found(vec![clash("a", "b", "p")]),
                at(REPORT_SECS),
                &dot,
            );
            let ask = plan.ask.first().unwrap_or_else(|| panic!("{has_dot}"));
            opened(&mut watch, ask, "overlap-pair:a:b:1");

            // b が読めなかった回は、ぶつかりが残っているものとして扱う。
            let unread = Found {
                unread: BTreeSet::from([TrackId("b".into())]),
                ..Found::default()
            };
            let plan = plan_open(&mut watch, &unread, at(REPORT_SECS + 900), &dot);
            assert!(plan.close.is_empty() && plan.ask.is_empty());
            let untried = Found {
                untried: BTreeSet::from(["a|b".to_string()]),
                ..Found::default()
            };
            let plan = plan_open(&mut watch, &untried, at(REPORT_SECS + 1800), &dot);
            assert!(plan.close.is_empty() && plan.ask.is_empty());
            // 知らせ直さず、聞き直さない。
            let plan = plan_open(
                &mut watch,
                &found(vec![clash("a", "b", "p")]),
                at(REPORT_SECS + 2700),
                &dot,
            );
            assert!(plan.dot_notices.is_empty() && plan.ask.is_empty());

            // 両方を読めて、ぶつからなければ忘れ、判断待ちを失効させる。
            let plan = plan_open(&mut watch, &Found::default(), at(REPORT_SECS + 3600), &dot);
            assert_eq!(plan.close.len(), 1);
        }
    }

    #[test]
    fn the_memory_is_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let has_dot = |_: &ProjectId| true;
        let one = found(vec![clash("a", "b", "p")]);
        let mut watch = OverlapWatch::open(dir.path());
        assert_eq!(
            plan_open(&mut watch, &one, at(0), &has_dot)
                .dot_notices
                .len(),
            1
        );
        let plan = plan_open(&mut watch, &one, at(REPORT_SECS), &has_dot);
        opened(&mut watch, &plan.ask[0], "overlap-pair:a:b:1");

        let mut again = OverlapWatch::open(dir.path());
        let plan = plan_open(&mut again, &one, at(REPORT_SECS + 900), &has_dot);
        assert!(plan.dot_notices.is_empty() && plan.ask.is_empty());
        assert!(
            again
                .answered(&AttentionId("overlap-pair:a:b:1".into()))
                .is_some()
        );
        let mut third = OverlapWatch::open(dir.path());
        let plan = plan_closed(&mut third, &one, at(REPORT_SECS + 1800), &has_dot);
        assert!(plan.ask.is_empty());

        // 前の版の覚え（企画ごとに並べた組）も読める。
        let old = dir.path().join("old");
        fs::create_dir_all(&old).unwrap();
        fs::write(
            old.join("overlap_watch.json"),
            r#"{"version":1,"told":{"a|b":{"at":"2026-12-01T00:00:00Z","tracks":["a","b"],"projects":["p"],"dot":true,"line":"「a」と「b」：x.rs"}},"reported":{"p":["a|b"]}}"#,
        )
        .unwrap();
        let mut old = OverlapWatch::open(&old);
        assert_eq!(old.file.told.len(), 1, "{:?}", old.file);
        let plan = plan_open(&mut old, &one, at(0), &has_dot);
        assert!(plan.dot_notices.is_empty());
        assert_eq!(plan.ask.len(), 1);
    }

    #[test]
    fn one_dot_is_told_and_a_pair_without_a_dot_is_asked_at_once() {
        let mut watch = OverlapWatch::default();
        let mut mixed = clash("a", "b", "p");
        mixed.sides[1].project = p("q");
        let has_dot = |project: &ProjectId| project.0 == "p";
        let plan = plan_open(&mut watch, &found(vec![mixed.clone()]), at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert_eq!(plan.dot_notices[0].0, p("p"));
        assert!(plan.ask.is_empty());

        // 両方の企画に dot がいても、知らせるのは1つだけ。
        let mut watch = OverlapWatch::default();
        let plan = plan_open(
            &mut watch,
            &found(vec![mixed.clone()]),
            at(0),
            &|_: &ProjectId| true,
        );
        assert_eq!(plan.dot_notices.len(), 1);

        // どちらにも dot がいなければすぐに聞き、dot に分けさせる選択肢は出さない。
        let mut watch = OverlapWatch::default();
        let plan = plan_open(&mut watch, &found(vec![mixed]), at(0), &|_: &ProjectId| {
            false
        });
        assert!(plan.dot_notices.is_empty());
        let item = pair_item(&plan.ask[0], at(0));
        assert_eq!(item.options, vec![HOLD_OPTION, LEAVE_OPTION]);
    }

    #[test]
    fn an_open_decision_the_memory_lost_is_adopted_or_superseded() {
        assert_eq!(
            pair_tracks(&AttentionId("overlap-pair:a:b:1f".into())),
            Some((TrackId("a".into()), TrackId("b".into())))
        );
        assert_eq!(pair_tracks(&AttentionId("overlap-pair:a:b".into())), None);
        assert_eq!(pair_tracks(&AttentionId("overlap:p:1".into())), None);

        let mut watch = OverlapWatch::default();
        let mut one = clash("a", "b", "p");
        one.sides[0].started = at(-60);
        let no_dot = |_: &ProjectId| false;
        // 覚えを保存できずに開いた判断待ちが残っていれば、聞き直さず覚え直す。
        let lost = AttentionId("overlap-pair:a:b:1".into());
        let plan = watch.plan(
            &found(vec![one.clone()]),
            at(0),
            &no_dot,
            &BTreeSet::from([lost.clone()]),
        );
        assert!(plan.ask.is_empty() && plan.close.is_empty(), "{plan:?}");
        let asked = &watch.file.asked[&one.key];
        assert_eq!(asked.id, lost);
        assert_eq!(asked.earlier.track.0, "a");
        assert_eq!(asked.later.track.0, "b");
        // 引き取った判断待ちの先後が今の順と逆なら、dot への知らせもその順にする。
        let mut other = OverlapWatch::default();
        let plan = other.plan(
            &found(vec![one.clone()]),
            at(0),
            &|_: &ProjectId| true,
            &BTreeSet::from([AttentionId("overlap-pair:b:a:1".into())]),
        );
        let text = &plan.dot_notices[0].1;
        assert!(text.contains("先に始めたのは「b」"), "{text}");
        // 同じ組で別の判断待ちを覚えていれば、覚えのない方は失効させる（重ねない）。
        let twin = AttentionId("overlap-pair:b:a:2".into());
        let plan = watch.plan(
            &found(vec![one.clone()]),
            at(900),
            &no_dot,
            &BTreeSet::from([lost.clone(), twin.clone()]),
        );
        assert_eq!(plan.close, vec![twin]);
        // もうぶつかっていない組の、覚えのない判断待ちも失効させる。
        let mut other = OverlapWatch::default();
        let gone = AttentionId("overlap-pair:c:d:3".into());
        let plan = other.plan(
            &Found::default(),
            at(0),
            &no_dot,
            &BTreeSet::from([gone.clone()]),
        );
        assert_eq!(plan.close, vec![gone.clone()]);
        // 読めずに分からない組のものは、残す。
        let mut unread = OverlapWatch::default();
        unread.file.told.insert(
            clash_key(&TrackId("c".into()), &TrackId("d".into())),
            Told {
                at: at(0),
                tracks: [TrackId("c".into()), TrackId("d".into())],
                projects: BTreeSet::new(),
                dot: true,
                first: None,
            },
        );
        let blind = Found {
            unread: BTreeSet::from([TrackId("c".into())]),
            ..Found::default()
        };
        let plan = unread.plan(&blind, at(0), &no_dot, &BTreeSet::from([gone]));
        assert!(plan.close.is_empty());
    }

    #[test]
    fn a_pair_already_answered_is_not_told_to_the_dot_again() {
        let mut watch = OverlapWatch::default();
        let one = found(vec![clash("a", "b", "p")]);
        let has_dot = |_: &ProjectId| true;
        let plan = plan_open(&mut watch, &one, at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        let plan = plan_open(&mut watch, &one, at(REPORT_SECS), &has_dot);
        opened(&mut watch, &plan.ask[0], "overlap-pair:a:b:1");
        watch.answered(&AttentionId("overlap-pair:a:b:1".into()));
        // 解けて、またぶつかっても、dot には知らせ直さず、聞き直しもしない。
        let both = watching(Found::default(), &["a", "b"]);
        assert_eq!(
            plan_closed(&mut watch, &both, at(REPORT_SECS + 900), &has_dot),
            Plan::default()
        );
        let again = watching(found(vec![clash("a", "b", "p")]), &["a", "b"]);
        assert_eq!(
            plan_closed(&mut watch, &again, at(REPORT_SECS + 1800), &has_dot),
            Plan::default()
        );
    }

    /// Track の作業の会話。`started` は `at` に渡す値。
    fn talk(id: &str, state: SessionState, started: Option<i64>) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("ubuntu".into()),
            cwd: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: started.map(at),
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }
    }

    /// [`current_first`] で並べた ID。`dir` は作業フォルダ、`moved` は最後に動いた時刻。
    fn order_in(
        talks: &[AgentSession],
        dir: &dyn Fn(&str) -> &'static str,
        moved: &dyn Fn(&str) -> Option<i64>,
    ) -> Vec<String> {
        let mut here: Vec<(&AgentSession, PathBuf)> =
            talks.iter().map(|s| (s, dir(&s.id.0).into())).collect();
        current_first(&mut here, &mut |id| moved(&id.0).map(at));
        here.iter().map(|(s, _)| s.id.0.clone()).collect()
    }

    /// 許可か回答を待ったまま放った会話は、同じフォルダでそのあとに動いた、手を止めている会話より後にする（#892）。
    #[test]
    fn a_session_left_waiting_comes_after_the_one_that_moved_later() {
        use SessionState::{Idle, Interrupted, Queued, Unknown, WaitingInput, WaitingPermission};
        let same = |_: &str| "/w";
        let later = |id: &str| Some(if id == "new" { 30 } else { 20 });
        for waiting in [WaitingPermission, WaitingInput] {
            let talks = [
                talk("left", waiting, Some(0)),
                talk("new", Idle, Some(10)),
                talk("before", Unknown, Some(25)),
            ];
            assert_eq!(order_in(&talks, &same, &later), ["new", "left", "before"]);
            // あとに動いたのが待っている方（再開した会話）か、同じ時刻か、片方の時刻が分からなければ、待っている方を先に。
            let kept = ["left", "new", "before"];
            let resumed = |id: &str| Some(if id == "left" { 40 } else { 30 });
            assert_eq!(order_in(&talks, &same, &resumed), kept);
            assert_eq!(order_in(&talks, &same, &|_| Some(30)), kept);
            let unknown = |id: &str| (id == "new").then_some(30);
            assert_eq!(order_in(&talks, &same, &unknown), kept);
            // 別のフォルダの会話とは比べない。
            let apart = |id: &str| if id == "new" { "/x" } else { "/w" };
            assert_eq!(order_in(&talks, &apart, &later), kept);
        }
        // 起こす順番を待っている会話は、放ったものではない。
        let queued = [talk("left", Queued, Some(0)), talk("new", Idle, Some(10))];
        assert_eq!(order_in(&queued, &same, &later), ["left", "new"]);
        // 手を止めている会話どうしは、動いた時刻では入れ替えない。
        let idle = [talk("left", Idle, Some(20)), talk("new", Idle, Some(10))];
        assert_eq!(order_in(&idle, &same, &later), ["left", "new"]);
        // もう終わる Codex は、代わりにしない（#2146）。
        let mut codex = talk("new", Interrupted, Some(10));
        let left = talk("left", WaitingPermission, Some(0));
        let order = |codex: &AgentSession| order_in(&[left.clone(), codex.clone()], &same, &later);
        assert_eq!(order(&codex), ["new", "left"]);
        codex.provider = Provider::Codex;
        assert_eq!(order(&codex), ["left", "new"]);
    }

    #[test]
    fn the_session_doing_the_work_is_always_chosen_first() {
        // 動いた時刻が分からなければ、状態の順で決める。
        let order = |talks: &[AgentSession]| order_in(talks, &|_| "/w", &|_| None);
        use SessionState::{Idle, Interrupted, Unknown, WaitingInput, WaitingPermission, Working};
        // 手を止めている会話どうしなら新しいものを先に。前の実行のものは、新しくても後に。
        let mut talks = vec![
            talk("old", Interrupted, Some(0)),
            talk("new", Idle, Some(20)),
            talk("mid", Idle, Some(10)),
            talk("none", Idle, None),
            talk("before", Unknown, Some(30)),
        ];
        assert_eq!(order(&talks), ["new", "mid", "old", "none", "before"]);
        talks.reverse();
        assert_eq!(order(&talks), ["new", "mid", "old", "none", "before"]);
        // 古い会話を再開してターンの途中なら（許可や回答を待っていても）、そちらを先に。
        for state in [Working, WaitingPermission, WaitingInput] {
            talks[4].state = state;
            assert_eq!(order(&talks), ["old", "new", "mid", "none", "before"]);
        }
        // 動いている会話は、許可待ちで止まった新しい会話より先に。
        let stuck = [
            talk("left", WaitingPermission, Some(10)),
            talk("moving", Working, Some(0)),
        ];
        assert_eq!(order(&stuck), ["moving", "left"]);
        // 同じ時刻なら、いつも同じ順。
        let same = [talk("b", Idle, Some(0)), talk("a", Idle, Some(0))];
        assert_eq!(order(&same), order(&[same[1].clone(), same[0].clone()]));
    }

    #[test]
    fn the_order_told_to_the_dot_is_kept_for_the_decision() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = OverlapWatch::open(dir.path());
        let has_dot = |_: &ProjectId| true;
        let first = found(vec![clash("a", "b", "p")]);
        let plan = plan_open(&mut watch, &first, at(0), &has_dot);
        let text = &plan.dot_notices[0].1;
        assert!(text.contains("先に始めたのは「a」（a）"), "{text}");
        assert!(
            text.contains("後から始めた「b」の作業セッション（s-b）"),
            "{text}"
        );
        assert!(text.contains(&format!("時刻は {}", at(0))), "{text}");
        // あとから b の古い会話がつながって、b の始まりの方が早くなっても、起こし直しても、順は変えない。
        let mut turned = clash("a", "b", "p");
        turned.sides[1].started = at(-60);
        turned.sides.reverse();
        let mut watch = OverlapWatch::open(dir.path());
        let plan = plan_open(
            &mut watch,
            &found(vec![turned.clone()]),
            at(REPORT_SECS),
            &has_dot,
        );
        assert_eq!(plan.ask[0].earlier.track.0, "a");
        assert_eq!(plan.ask[0].later.track.0, "b");
        // 前の版の覚えには順がないので、今の順で聞く。
        let mut watch = OverlapWatch::open(dir.path());
        for told in watch.file.told.values_mut() {
            told.first = None;
        }
        let turned = found(vec![turned]);
        let plan = plan_open(&mut watch, &turned, at(REPORT_SECS), &has_dot);
        assert_eq!(plan.ask[0].earlier.track.0, "b");
        // 一度聞いた順は、そのあと始まりの時刻が変わっても、聞き直すときに変えない。
        let plan = plan_open(&mut watch, &first, at(REPORT_SECS + 1), &has_dot);
        assert_eq!(plan.ask[0].earlier.track.0, "b");
        // もう判断待ちを出していれば、その順で埋める。
        opened(&mut watch, &plan.ask[0], "overlap-pair:b:a:1");
        for told in watch.file.told.values_mut() {
            told.first = None;
        }
        plan_open(&mut watch, &first, at(REPORT_SECS + 2), &has_dot);
        let told = watch.file.told.values().next().unwrap();
        assert_eq!(told.first, Some(TrackId("b".into())));
    }

    #[test]
    fn an_open_decision_follows_the_session_that_took_over() {
        let mut watch = OverlapWatch::default();
        let no_dot = |_: &ProjectId| false;
        let plan = plan_open(
            &mut watch,
            &found(vec![clash("a", "b", "p")]),
            at(0),
            &no_dot,
        );
        let id = AttentionId("overlap-pair:a:b:1".into());
        opened(&mut watch, &plan.ask[0], &id.0);
        let mut swapped = clash("a", "b", "p");
        swapped.sides[1].session = SessionId("s-new".into());
        plan_open(&mut watch, &found(vec![swapped]), at(900), &no_dot);
        let (_, asked) = watch.answered(&id).unwrap();
        assert_eq!(asked.later.session.0, "s-new");
        assert_eq!(asked.earlier.session.0, "s-a");
        assert!(split_text(&asked).contains("s-new"));
    }

    #[test]
    fn a_pair_decision_names_the_earlier_track_and_recommends_holding() {
        let mut watch = OverlapWatch::default();
        let mut one = clash("t1", "t2", "p");
        one.files = (0..8).map(|n| format!("f{n}.rs")).collect();
        let plan = plan_open(&mut watch, &found(vec![one]), at(0), &|_: &ProjectId| false);
        let mut ask = plan.ask[0].clone();
        ask.dot = Some(p("p"));
        let item = pair_item(&ask, at(0));
        assert_eq!(item.id.0, format!("overlap-pair:t1:t2:{:x}", T));
        assert!(!item.id.0.contains('/'));
        assert!(is_pair_ask(&item.id));
        assert!(!is_pair_ask(&AttentionId("overlap:p:1".into())));
        assert!(!item.id.0.starts_with(OVERLAP_PREFIX));
        assert_eq!(item.kind, AttentionKind::Decision);
        assert_eq!(item.options, vec![HOLD_OPTION, SPLIT_OPTION, LEAVE_OPTION]);
        assert_eq!(item.recommended, Some(0));
        assert_eq!(item.risk, Some(RiskTier::ReversibleWrite));
        assert!(item.reversal.is_some() && item.deadline.is_none());
        let premise = item.premise.clone().unwrap();
        assert!(
            premise.contains("先に始めた Track「t1」（t1）"),
            "{premise}"
        );
        assert!(
            premise.contains("8 個")
                && premise.contains("f0.rs、f1.rs、f2.rs、f3.rs、f4.rs ほか 3 ファイル"),
            "{premise}"
        );

        let mut answered = item.clone();
        answered.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: None,
        }));
        assert_eq!(chosen(&answered), Some(SPLIT_OPTION));
        answered.answer = None;
        assert_eq!(chosen(&answered), None);

        let asked = Asked {
            id: item.id.clone(),
            earlier: ask.earlier.clone(),
            later: ask.later.clone(),
            files: ask.files.clone(),
            dot: ask.dot.clone(),
            closed: true,
        };
        let stop = stop_text(&asked);
        assert!(stop.starts_with(SESSION_NOTICE) && stop.contains("コミットして push"));
        assert!(split_text(&asked).starts_with(WORKER_NOTICE));
        let resume = resume_prompt(&asked);
        assert!(resume.contains("Track「t2」の作業を続けて") && is_resume_prompt(&resume));
    }

    /// 題の中のかっこと改行では、囲みを閉じられない（#1659）。画面に出す判断待ちの文は、題のまま。
    #[test]
    fn titles_cannot_break_out_of_the_notices() {
        let (tricky, shown) = TRICKY;
        let mut one = clash("t1", "t2", "p");
        for side in &mut one.sides {
            side.title = tricky.into();
        }
        let mut watch = OverlapWatch::default();
        let plan = plan_open(
            &mut watch,
            &found(vec![one.clone()]),
            at(0),
            &|_: &ProjectId| false,
        );
        let ask = &plan.ask[0];
        let item = pair_item(ask, at(0));
        assert!(item.ask.contains(tricky), "{}", item.ask);
        let asked = Asked {
            id: item.id,
            earlier: ask.earlier.clone(),
            later: ask.later.clone(),
            files: ask.files.clone(),
            dot: None,
            closed: true,
        };
        for (text, count) in [
            (one.dot_text(), 4),
            (resume_prompt(&asked), 2),
            (stop_text(&asked), 2),
            (split_text(&asked), 3),
        ] {
            assert_eq!(
                text.matches(&format!("「{shown}」")).count(),
                count,
                "{text}"
            );
            assert!(!text.contains("A」") && !text.contains("「B"), "{text}");
        }
    }

    #[test]
    fn only_wip_and_preview_tracks_are_watched() {
        let mut track = Track {
            id: TrackId("t".into()),
            project: p("p"),
            title: "t".into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        assert!(!watched(&track));
        track.column = Column::InProgress;
        assert!(watched(&track));
        track.column = Column::Preview;
        assert!(watched(&track));
        track.archived_at = Some(at(0));
        assert!(!watched(&track));
    }
}
