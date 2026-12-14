//! 実績の台帳（#247 の①）。Track が決着したとき、その Track で動いた作業セッションごとに1行を
//! `<data_dir>/run-outcomes.jsonl` に足す。どの種類の仕事を、どの実行役が、いくらで、どれだけかけて、
//! どう終えたかを数えるための元の記録で、集計（③の実績表）と振り分けの提案（④）はこの行から作る。
//!
//! - 区切りは Track の決着。作業セッションは Idle のまま残ることが多く、セッションの終わりでは
//!   区切れないため。決着は、看板の出来事（`TrackUpdated`）を配るときに見る（[`Service::publish`]）。
//!   取得の見直し・手の移動・dot・GitHub Projects からの取り込みの、どの道で Done になっても拾える。
//!   - Done の列に入った：決着。
//!   - Done に入らずにしまわれた：決着（取りやめ）。
//!   - 決着した Track が Done から出た（しまわれていない）：戻し（`"type": "reopened"`）。集計では、
//!     その前の決着の「採用」を「差し戻し」として数える。また Done に入れば、もう一度決着を書く。
//! - 行（`"type": "run"`）は、Track の作業セッション（役割が `work` で、Track に直接か、つないだ
//!   Issue の作業に紐づいたもの。カードのセッションと同じ）ごとに1行。作業セッションのない Track は
//!   書かない（人の手の Track と Idea を数えない）。Done に入らずにしまう道は、今は Idea の見送り
//!   くらいで、作業セッションはまず付かない。
//! - 結果（`outcome`）：
//!   - `failed`：セッションがエラーで終わっていた（`Failed`）。
//!   - `adopted`：Done に入り、つないだ PR（自動でも手でも）が1つ以上 merge 済みか、PR を1つも
//!     つないでいない（調べものなど、利用者か dot が Done にしたもの）。
//!   - `abandoned`：それ以外。PR を merge せずに（閉じたか開いたまま）Done に入ったか、Done に入らずに
//!     しまわれた。
//!   - 判断の材料に、Track 全体の結果（`track_outcome`）と、つないだ・merge した・close した PR の数も
//!     残す。
//! - 種類（`kind`）は Track のタグ `kind:<種類>`（dot が `create_track` の `kind` で付ける、②）か、
//!   つないだ Issue のラベル `kind:<種類>`。implement・research・review・optimize・docs の5つ
//!   （deck-eval の語）のどれかで、なければ `unknown`。題や本文から推し量らない。
//! - 実行役は、最後の起動の記録（#225 の②、`session_launches`）の実行役・モデル・effort・権限の
//!   モード・設定のハッシュ。起動の記録がない古いセッションは、セッションのモデルと effort だけ。
//!   ハーネスは、起動に使った AI の構成（`agent_config_uses`）の名前ごとの最後の commit。モデルを
//!   決めた層（`model_source`。起動の要求・Track・企画・fork の元・ハーネス・役割の既定、#613）は、
//!   最後の起動の記録から。層を残す前に起動した記録は持たない。最後の起動の時刻（`launched_at`）
//!   も残し、行から Track の起動の記録を辿れるようにする。実行役の CLI の版（`harness_version`、
//!   #225 の③）は、セッションの記録の版で、最後の実行の版（CLI が `init` で知らせたもの。知らせる
//!   前に終わったら `--version` で読んだもの）。起動の記録を残さない続き（待機中のセッションの使い
//!   直し）のあとは、`launched_at` の起動より後の実行の版になることがある。
//! - 費用・ターン数・時間は、そのセッションのターンの終わり（`TurnFinished`）の、セッションの初めからの
//!   累計。同じ Track がもう一度決着したら、同じ（Track, セッション）の新しい行が前の行に代わる
//!   （集計は新しい方だけを使う）。2つ以上の Track に紐づくセッションは、どの Track の行にも全額が
//!   入るので、紐づいている Track の数（`tracks_bound`）を残す。所要時間（`active_ms`）は、ターンの
//!   長さの合計から、権限の確認で人を待った長さ（トレースの `waited_ms`。並んだツールの待ちの重なりは
//!   1回だけ数える）を引いたもの。トレースは古いものから消すので、待った長さは残っている分だけになる。
//! - 過去の決着はさかのぼって書かない（起動の記録がなく、実行役が分からないため）。台帳を入れた
//!   最初の起動で、そのとき Done にある Track を決着済みの一覧（`"type": "kept"`）に書く。ファイルが
//!   あるのに読めないときは、さかのぼって書かないように台帳を止める（ログに出す）。
//! - 集計（③の実績表）は [`tally`]：種類 × 実行役ごとの採用・差し戻し・取りやめ・失敗の件数と、
//!   費用・所要時間の中央値。
//! - 書き方は `review-findings.jsonl` と同じ（`v` の欄、4 MiB を超えたら新しい方の半分を残す）。
//!   古い行を捨てても決着した Track を取りこぼさないように、捨てたときは決着している Track の一覧
//!   （`"type": "kept"`）を先頭に書く。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::*;
use deck_store::{DeckStore, StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::costs::micro_usd;
use super::tracks::track_session_ids;
use super::{Service, lock};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const RUN_OUTCOMES_FILE: &str = "run-outcomes.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// ファイルの大きさの上限（バイト）。超えたら新しい方から半分を残す。
const MAX_BYTES: u64 = 4 << 20;

/// 種類のタグとラベルの頭。
const KIND_TAG: &str = "kind:";

/// 仕事の種類（#247 の②）。deck-eval の `kind` の語にそろえる。
pub(crate) const TASK_KINDS: [&str; 5] = ["implement", "research", "review", "optimize", "docs"];

/// 種類のタグ（`kind:<種類>`）。
pub(crate) fn kind_tag(kind: &str) -> Tag {
    Tag(format!("{KIND_TAG}{kind}"))
}

/// タグが種類のタグ（大文字小文字・前後の空白は問わず `kind:` で始まる）なら、その中身（前後の
/// 空白は除く。大文字小文字はそのまま）。
pub(crate) fn tag_kind(tag: &Tag) -> Option<&str> {
    let trimmed = tag.0.trim();
    let prefix = trimmed.get(..KIND_TAG.len())?;
    prefix
        .eq_ignore_ascii_case(KIND_TAG)
        .then(|| trimmed[KIND_TAG.len()..].trim())
}

/// 種類の値が決まった5つのどれかなら、その名前（大文字小文字は問わない）。
pub(crate) fn known_kind(value: &str) -> Option<&'static str> {
    let value = value.trim();
    TASK_KINDS
        .iter()
        .copied()
        .find(|kind| kind.eq_ignore_ascii_case(value))
}

/// 種類が分からないときの値。
const UNKNOWN_KIND: &str = "unknown";

/// 作業の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunOutcome {
    /// 採用（merge した PR がある、または PR なしで Done になった）。
    Adopted,
    /// 取りやめ（PR を merge せずに Done、または Done に入らずにしまった）。
    Abandoned,
    /// 失敗（セッションがエラーで終わった）。
    Failed,
}

/// 起動に使った AI の構成（ハーネス）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HarnessUse {
    pub name: String,
    pub commit: String,
}

/// 1つのセッションの実績。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RunRecord {
    pub session: SessionId,
    pub kind: String,
    pub outcome: RunOutcome,
    /// Track 全体の結果（セッションの失敗を見ない）。
    pub track_outcome: RunOutcome,
    /// つないだ PR の数（自動でも手でも）。
    #[serde(default)]
    pub linked_prs: u32,
    /// つないだ PR のうち merge 済みの数。
    #[serde(default)]
    pub merged_prs: u32,
    /// つないだ PR のうち merge されずに閉じた数。
    #[serde(default)]
    pub closed_prs: u32,
    /// このセッションが紐づいている（しまっていない）Track の数。2つ以上なら、費用はどの Track の
    /// 行にも全額が入っている。
    #[serde(default)]
    pub tracks_bound: u32,
    /// 実行役の名前（起動の記録がなければ省く）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_hash: Option<String>,
    /// モデルを決めた層（最後の起動の記録から。層を残す前の記録は持たない）。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deck_api::known_model_source"
    )]
    pub model_source: Option<ModelSource>,
    /// 起動の記録の数（設定を変えて起こし直した回数 + 1）。
    #[serde(default)]
    pub launches: u32,
    /// 最後の起動の時刻（最後の起動の記録の `at`）。Track の起動の記録（`session_launches`）を、この
    /// セッションとこの時刻で辿る（#225 の③）。起動の記録がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_at: Option<Timestamp>,
    /// 実行役の CLI の版（#225 の③）。セッションの最後の実行の版で、CLI が `init` で知らせたもの、
    /// 知らせる前に終わったときは `--version` で読んだもの。`launched_at` の起動の版とは限らない
    /// （起動の記録を残さない続きがあるため）。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harness: Vec<HarnessUse>,
    /// 費用（100万分の1ドル）。
    #[serde(default)]
    pub cost_micro_usd: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_tokens: i64,
    #[serde(default)]
    pub turns: u32,
    /// エラーで終わったターンの数。
    #[serde(default)]
    pub error_turns: u32,
    /// ターンの長さの合計（ミリ秒）。
    #[serde(default)]
    pub turn_ms: u64,
    /// 権限の確認で人を待った長さ（ミリ秒、残っているトレースの分）。
    #[serde(default)]
    pub waited_ms: u64,
    /// 人を待った長さを除いた所要時間（ミリ秒）。
    #[serde(default)]
    pub active_ms: u64,
}

/// 記録の1行。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum OutcomeLine {
    /// 決着した Track の、作業セッション1つぶん。
    Run {
        v: u32,
        at: Timestamp,
        project: ProjectId,
        track: TrackId,
        #[serde(flatten)]
        run: Box<RunRecord>,
    },
    /// 決着した Track が Done から出た。
    Reopened {
        v: u32,
        at: Timestamp,
        project: ProjectId,
        track: TrackId,
    },
    /// 古い行を捨てたときに、決着している Track の一覧を残す。
    Kept {
        v: u32,
        at: Timestamp,
        settled: Vec<TrackId>,
        /// 切り詰めの前に差し戻しになっていた（Track, セッション）。捨てた行の差し戻しを、実績表で
        /// 採用と数えないように残す。前の版は読み飛ばす。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reverted: Vec<RevertedRun>,
    },
}

/// 差し戻しになった（Track, セッション）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct RevertedRun {
    pub track: TrackId,
    pub session: SessionId,
}

/// 決着した Track の覚えと、記録のファイル。
#[derive(Debug, Default)]
pub(crate) struct RunOutcomes {
    /// `None` なら残さない。
    file: Option<PathBuf>,
    /// 今、決着している Track（ファイルの行から覚え直せるもの）。
    settled: HashSet<TrackId>,
    /// 作業セッションがなく行を書かずに決着した Track。メモリだけに持つ（Done のまま書き換えるたびに
    /// 決着を調べ直さないため）。再起動のあとは、最初の更新で1回だけ調べ直す。
    quiet: HashSet<TrackId>,
}

impl RunOutcomes {
    /// 残したファイルを読み、決着している Track を覚え直す。読めない行は飛ばす。
    ///
    /// ファイルがまだなければ（台帳を入れた最初の起動）、今 Done にある Track を決着済みとして一覧
    /// （`kept`）を書く。過去の決着をさかのぼって書かず、あとで Done の Track を書き換えたときにも
    /// 決着として数えないように。ほかの理由で読めなければ、さかのぼって書かないように台帳を止める。
    pub(crate) fn open(file: PathBuf, state: &StoredState, now: Timestamp) -> Self {
        let mut memory = Self {
            file: Some(file.clone()),
            ..Self::default()
        };
        match std::fs::read(&file) {
            Ok(bytes) => memory.replay(&String::from_utf8_lossy(&bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut settled: Vec<TrackId> = state
                    .tracks
                    .iter()
                    .filter(|t| t.column == Column::Done)
                    .map(|t| t.id.clone())
                    .collect();
                settled.sort_by(|a, b| a.0.cmp(&b.0));
                let kept = OutcomeLine::Kept {
                    v: VERSION,
                    at: now,
                    settled,
                    reverted: Vec::new(),
                };
                if let Err(error) = memory.write(std::slice::from_ref(&kept), now, None) {
                    eprintln!(
                        "deck-service: 実績の台帳（{RUN_OUTCOMES_FILE}）を書けなかった: {error}"
                    );
                }
            }
            Err(error) => {
                eprintln!(
                    "deck-service: 実績の台帳（{RUN_OUTCOMES_FILE}）を読めないので、記録しない: {error}"
                );
                memory.file = None;
            }
        }
        memory
    }

    fn replay(&mut self, text: &str) {
        self.settled.clear();
        for line in text.lines() {
            if let Ok(line) = serde_json::from_str::<OutcomeLine>(line) {
                self.apply(&line);
            }
        }
    }

    fn apply(&mut self, line: &OutcomeLine) {
        match line {
            OutcomeLine::Run { track, .. } => {
                self.settled.insert(track.clone());
            }
            OutcomeLine::Reopened { track, .. } => {
                self.settled.remove(track);
            }
            OutcomeLine::Kept { settled, .. } => {
                self.settled = settled.iter().cloned().collect();
            }
        }
    }

    fn is_settled(&self, track: &TrackId) -> bool {
        self.settled.contains(track) || self.quiet.contains(track)
    }

    /// ファイルに足してから、行を覚えに当てる。`known` があれば、切り詰めるときに今ある Track の
    /// 決着だけを一覧に残す。
    fn write(
        &mut self,
        lines: &[OutcomeLine],
        now: Timestamp,
        known: Option<&HashSet<&TrackId>>,
    ) -> std::io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let mut text = String::new();
        for line in lines {
            text.push_str(&serde_json::to_string(line).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        if let Some(file) = &self.file {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut out = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .append(true)
                .open(file)?;
            // 前に書きかけで止まって最後の行に改行がなければ、足す行がつながらないように改行を置く。
            if !ends_with_newline(&mut out)? {
                text.insert(0, '\n');
            }
            out.write_all(text.as_bytes())?;
        }
        for line in lines {
            self.apply(line);
        }
        let Some(file) = &self.file else {
            return Ok(());
        };
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.trim(now, known)?;
        }
        Ok(())
    }

    /// 新しい方から [`MAX_BYTES`] の半分までを残し、先頭に決着している Track の一覧を置いて書き直す。
    fn trim(&mut self, now: Timestamp, known: Option<&HashSet<&TrackId>>) -> std::io::Result<()> {
        let Some(file) = self.file.clone() else {
            return Ok(());
        };
        let bytes = std::fs::read(&file)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut settled: Vec<TrackId> = self
            .settled
            .iter()
            .filter(|id| known.is_none_or(|known| known.contains(id)))
            .cloned()
            .collect();
        settled.sort_by(|a, b| a.0.cmp(&b.0));
        let mut reverted: Vec<RevertedRun> = Ledger::read(&text)
            .reverted()
            .into_iter()
            .filter(|run| known.is_none_or(|known| known.contains(&run.track)))
            .collect();
        reverted.sort_by(|a, b| (&a.track.0, &a.session.0).cmp(&(&b.track.0, &b.session.0)));
        let kept_line = OutcomeLine::Kept {
            v: VERSION,
            at: now,
            settled,
            reverted,
        };
        let head = serde_json::to_string(&kept_line).map_err(std::io::Error::other)?;
        let mut kept: Vec<&str> = Vec::new();
        let mut size = head.len() as u64 + 1;
        for line in text.lines().rev() {
            size += line.len() as u64 + 1;
            if size > MAX_BYTES / 2 {
                break;
            }
            kept.push(line);
        }
        kept.push(&head);
        kept.reverse();
        let mut body = kept.join("\n");
        body.push('\n');
        let tmp = file.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, &file)?;
        self.replay(&body);
        Ok(())
    }
}

/// ファイルが空か、改行で終わっているか。
fn ends_with_newline(file: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::Start(len - 1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] == b'\n')
}

/// Track がどうなったか（決着か、戻しか、どちらでもないか）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Settled,
    Reopened,
}

fn change(track: &Track, settled: bool) -> Option<Change> {
    let done = track.column == Column::Done;
    let archived = track.archived_at.is_some();
    match settled {
        false if done || archived => Some(Change::Settled),
        true if !done && !archived => Some(Change::Reopened),
        _ => None,
    }
}

/// Track の種類。Track のタグ `kind:<種類>` が先で、なければつないだ Issue のラベル `kind:<種類>`
/// （つないだ順）。決まった5つ（[`TASK_KINDS`]）のどれでもなければ数えず、なければ `unknown`。
fn kind_of(track: &Track, state: &StoredState) -> String {
    let known = |tags: &[Tag]| -> Option<String> {
        tags.iter()
            .filter_map(tag_kind)
            .find_map(known_kind)
            .map(str::to_owned)
    };
    if let Some(kind) = known(&track.tags) {
        return kind;
    }
    for link in &track.links {
        let TrackItem::Issue(item) = &link.item else {
            continue;
        };
        let work = state
            .works
            .iter()
            .find(|w| &GitHubItem::new(w.work.repo.clone(), w.work.issue) == item);
        if let Some(kind) = work.and_then(|w| known(&w.tags)) {
            return kind;
        }
    }
    UNKNOWN_KIND.to_owned()
}

/// つないだ PR の数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PrCounts {
    linked: u32,
    merged: u32,
    closed: u32,
}

/// つないだ PR（自動でも手でも）の数と、merge 済みと merge されずに閉じた数。状態の分からない PR は
/// つないだ数にだけ入る。
fn pr_counts(track: &Track, prs: &HashMap<GitHubItem, PrState>) -> PrCounts {
    let mut counts = PrCounts::default();
    for link in &track.links {
        let TrackItem::Pr(item) = &link.item else {
            continue;
        };
        counts.linked += 1;
        match prs.get(item) {
            Some(PrState::Merged) => counts.merged += 1,
            Some(PrState::Closed) => counts.closed += 1,
            _ => {}
        }
    }
    counts
}

fn pr_states(state: &StoredState) -> HashMap<GitHubItem, PrState> {
    state
        .works
        .iter()
        .filter_map(|work| {
            let pr = work.pr.as_ref()?;
            let item = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
            Some((item, pr.state))
        })
        .collect()
}

/// Track 全体の結果。Done に入り、merge 済みの PR があるか PR をつないでいなければ採用。
fn track_outcome(track: &Track, prs: PrCounts) -> RunOutcome {
    if track.column == Column::Done && (prs.merged > 0 || prs.linked == 0) {
        RunOutcome::Adopted
    } else {
        RunOutcome::Abandoned
    }
}

/// Track の作業セッション（Track に直接、またはつないだ Issue の作業に紐づいたもの）。
fn work_sessions<'a>(track: &Track, state: &'a StoredState) -> Vec<&'a AgentSession> {
    let bound = track_session_ids(track, &state.bindings);
    let mut sessions: Vec<&AgentSession> = state
        .sessions
        .iter()
        .filter(|s| bound.contains(&s.id) && s.role == Some(SessionRole::Work))
        .collect();
    sessions.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    sessions
}

/// ターンの足し合わせ。
#[derive(Default)]
struct Turns {
    cost_micro_usd: i64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    turns: u32,
    error_turns: u32,
    turn_ms: u64,
}

/// セッションごとの、ターンの終わりの合計。まとめて1回だけ読む。`floor` より前のターンは読まない。
fn turn_totals(
    store: &dyn DeckStore,
    sessions: &HashSet<&SessionId>,
    floor: Timestamp,
    now: Timestamp,
) -> Result<HashMap<SessionId, Turns>, StoreError> {
    let mut totals: HashMap<SessionId, Turns> = HashMap::new();
    if sessions.is_empty() {
        return Ok(totals);
    }
    // 時計が少し戻っても最近のターンを落とさないよう、終わりは1日先にする。
    let until = Timestamp::from_unix_secs(now.unix_secs().saturating_add(86_400)).unwrap_or(now);
    for (_, turn) in store.finished_turns(floor, until)? {
        if !sessions.contains(&turn.session) {
            continue;
        }
        let sum = totals.entry(turn.session.clone()).or_default();
        sum.cost_micro_usd += micro_usd(turn.usage.cost_usd);
        sum.input_tokens += i64::from(turn.usage.input_tokens);
        sum.output_tokens += i64::from(turn.usage.output_tokens);
        sum.cache_read_tokens += i64::from(turn.usage.cache_read_tokens);
        sum.turns = sum.turns.saturating_add(1);
        if turn.is_error {
            sum.error_turns = sum.error_turns.saturating_add(1);
        }
        sum.turn_ms += u64::from(turn.duration_ms);
    }
    Ok(totals)
}

/// 権限の確認で人を待った長さ（残っているトレースの分）。並んだツールの待ちが重なった分は1回だけ
/// 数える。
fn waited_ms(store: &dyn DeckStore, session: &SessionId) -> Result<u64, StoreError> {
    let mut spans: Vec<(i64, i64)> = store
        .session_spans(session, None, u32::MAX)?
        .iter()
        .filter_map(|span| {
            let waited = i64::from(span.waited_ms?);
            (waited > 0).then_some((span.started_ms, span.started_ms.saturating_add(waited)))
        })
        .collect();
    spans.sort_unstable();
    let mut total: i64 = 0;
    let mut current: Option<(i64, i64)> = None;
    for (start, end) in spans {
        current = match current {
            Some((s, e)) if start <= e => Some((s, e.max(end))),
            Some((s, e)) => {
                total += e - s;
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    if let Some((s, e)) = current {
        total += e - s;
    }
    Ok(u64::try_from(total).unwrap_or(0))
}

/// 名前ごとの、最後に使った commit。
fn harness_of(uses: Vec<AgentConfigUse>) -> Vec<HarnessUse> {
    let mut last: BTreeMap<String, String> = BTreeMap::new();
    for used in uses {
        last.insert(used.name, used.commit);
    }
    last.into_iter()
        .map(|(name, commit)| HarnessUse { name, commit })
        .collect()
}

/// セッションごとの、紐づいている（しまっていない）Track の数。
fn tracks_bound(state: &StoredState, sessions: &HashSet<&SessionId>) -> HashMap<SessionId, u32> {
    let mut counts: HashMap<SessionId, u32> = HashMap::new();
    for track in &state.tracks {
        for id in track_session_ids(track, &state.bindings) {
            if sessions.contains(id) {
                *counts.entry(id.clone()).or_default() += 1;
            }
        }
    }
    counts
}

/// 決着した Track の行。
fn settle_lines(
    store: &dyn DeckStore,
    state: &StoredState,
    tracks: &[&Track],
    now: Timestamp,
) -> Result<Vec<OutcomeLine>, StoreError> {
    let per_track: Vec<(&Track, Vec<&AgentSession>)> = tracks
        .iter()
        .map(|track| (*track, work_sessions(track, state)))
        .filter(|(_, sessions)| !sessions.is_empty())
        .collect();
    let all: HashSet<&SessionId> = per_track
        .iter()
        .flat_map(|(_, sessions)| sessions.iter().map(|s| &s.id))
        .collect();
    if all.is_empty() {
        return Ok(Vec::new());
    }
    // 読む範囲の始まり：Track とセッションのいちばん早い時刻の1日前（時刻のずれを見込む）。
    let earliest = per_track
        .iter()
        .flat_map(|(track, sessions)| {
            std::iter::once(Some(track.created_at)).chain(sessions.iter().map(|s| s.started_at))
        })
        .flatten()
        .min()
        .unwrap_or(now);
    let floor = Timestamp::from_unix_secs(earliest.unix_secs().saturating_sub(86_400).max(0))
        .unwrap_or(earliest);
    let mut totals = turn_totals(store, &all, floor, now)?;
    let bound = tracks_bound(state, &all);
    let prs = pr_states(state);
    let mut lines = Vec::new();
    for (track, sessions) in per_track {
        let kind = kind_of(track, state);
        let counts = pr_counts(track, &prs);
        let outcome = track_outcome(track, counts);
        for session in sessions {
            let stamps = store.launch_stamps(&session.id).unwrap_or_default();
            let last = stamps.last();
            let turns = totals.remove(&session.id).unwrap_or_default();
            let waited = waited_ms(store, &session.id).unwrap_or(0);
            let run = RunRecord {
                session: session.id.clone(),
                kind: kind.clone(),
                outcome: match session.state {
                    SessionState::Failed => RunOutcome::Failed,
                    _ => outcome,
                },
                track_outcome: outcome,
                linked_prs: counts.linked,
                merged_prs: counts.merged,
                closed_prs: counts.closed,
                tracks_bound: bound.get(&session.id).copied().unwrap_or(1),
                executor: last.map(|s| s.executor.clone()),
                model: last.map_or_else(|| session.model.clone(), |s| s.model.clone()),
                effort: last.map_or(session.effort, |s| s.effort),
                permission_mode: last.map_or_else(
                    || session.permission_mode.clone(),
                    |s| s.permission_mode.clone(),
                ),
                settings_hash: last.map(|s| s.settings_hash.clone()),
                model_source: last.and_then(|s| s.model_source),
                launches: u32::try_from(stamps.len()).unwrap_or(u32::MAX),
                launched_at: last.map(|s| s.at),
                harness_version: session.cli_version.clone(),
                harness: harness_of(store.agent_config_uses(&session.id).unwrap_or_default()),
                cost_micro_usd: turns.cost_micro_usd,
                input_tokens: turns.input_tokens,
                output_tokens: turns.output_tokens,
                cache_read_tokens: turns.cache_read_tokens,
                turns: turns.turns,
                error_turns: turns.error_turns,
                turn_ms: turns.turn_ms,
                waited_ms: waited,
                active_ms: turns.turn_ms.saturating_sub(waited),
            };
            lines.push(OutcomeLine::Run {
                v: VERSION,
                at: now,
                project: track.project.clone(),
                track: track.id.clone(),
                run: Box::new(run),
            });
        }
    }
    Ok(lines)
}

impl Service {
    /// 配る出来事のうち、Track の決着と戻しを台帳に書く（[`Service::publish`] から）。`tracks` は
    /// 出来事の順。書けなくても、配ることは止めない。
    pub(super) fn record_run_outcomes(
        &self,
        store: &dyn DeckStore,
        state: &StoredState,
        tracks: &[&Track],
    ) {
        if tracks.is_empty() {
            return;
        }
        let mut ledger = lock(&self.run_outcomes);
        // 同じ Track の出来事が続いても、1つずつ前の結果を見て決める。
        let mut now_settled: HashMap<&TrackId, bool> = HashMap::new();
        let mut settled: Vec<&Track> = Vec::new();
        let mut reopened: Vec<&Track> = Vec::new();
        for track in tracks {
            let before = *now_settled
                .entry(&track.id)
                .or_insert_with(|| ledger.is_settled(&track.id));
            match change(track, before) {
                Some(Change::Settled) => {
                    reopened.retain(|t| t.id != track.id);
                    settled.push(track);
                    now_settled.insert(&track.id, true);
                }
                Some(Change::Reopened) => {
                    settled.retain(|t| t.id != track.id);
                    reopened.push(track);
                    now_settled.insert(&track.id, false);
                }
                None => {}
            }
        }
        if settled.is_empty() && reopened.is_empty() {
            return;
        }
        let now = self.clock.now();
        let mut lines = Vec::new();
        for track in &reopened {
            if ledger.quiet.remove(&track.id) {
                continue;
            }
            if ledger.settled.contains(&track.id) {
                lines.push(OutcomeLine::Reopened {
                    v: VERSION,
                    at: now,
                    project: track.project.clone(),
                    track: track.id.clone(),
                });
            }
        }
        let written = settle_lines(store, state, &settled, now)
            .map_err(|e| e.to_string())
            .and_then(|runs| {
                let with_lines: HashSet<TrackId> = runs
                    .iter()
                    .filter_map(|line| match line {
                        OutcomeLine::Run { track, .. } => Some(track.clone()),
                        _ => None,
                    })
                    .collect();
                lines.extend(runs);
                let known: HashSet<&TrackId> = state.tracks.iter().map(|t| &t.id).collect();
                ledger
                    .write(&lines, now, Some(&known))
                    .map_err(|e| e.to_string())?;
                Ok(with_lines)
            });
        match written {
            Ok(with_lines) => {
                for track in &settled {
                    if !with_lines.contains(&track.id) {
                        ledger.quiet.insert(track.id.clone());
                    }
                }
            }
            Err(error) => {
                eprintln!("deck-service: 実績の台帳（{RUN_OUTCOMES_FILE}）を書けなかった: {error}");
            }
        }
    }
}

/// 実績表で「件数が少ない」とみなす件数（これより少ない行は薄く出し、振り分けの根拠にしない）。
pub const THIN_RUNS: u32 = 5;

/// 実績表の1行（種類 × 実行役）。割合は件数から出す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunTally {
    /// 仕事の種類（5つのどれかか `unknown`）。
    pub kind: String,
    /// 実行役の名前（起動の記録がない古いセッションは `None`）。
    pub executor: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    /// 数えた（Track, セッション）の数。
    pub runs: u32,
    /// 採用（一度も差し戻されずに採用のまま）。
    pub adopted: u32,
    /// 差し戻し（採用で決着したあとに Done から戻された。あとでもう一度採用されても、こちらで数える）。
    pub reverted: u32,
    /// 取りやめ。
    pub abandoned: u32,
    /// 失敗（セッションがエラーで終わった）。
    pub failed: u32,
    /// 費用（100万分の1ドル）の中央値。
    pub median_cost_micro_usd: i64,
    /// 人を待った長さを除いた所要時間（ミリ秒）の中央値。
    pub median_active_ms: u64,
    /// 件数が [`THIN_RUNS`] より少ない。
    pub thin: bool,
}

/// 実績表の絞り込み。
#[derive(Debug, Clone, Default)]
pub struct TallyFilter {
    /// この企画の Track だけ。
    pub project: Option<ProjectId>,
    /// 最後の決着がこの時刻以後（含む）のものだけ。
    pub since: Option<Timestamp>,
    /// 最後の決着がこの時刻より前（含まない）のものだけ。
    pub until: Option<Timestamp>,
}

/// 実績表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunTallyReport {
    /// 台帳に記録しているか。読めないファイルがあって記録を止めているときは `false`（行が空でも、
    /// 「まだ実績がない」とは限らない）。
    pub recording: bool,
    pub rows: Vec<RunTally>,
}

/// 台帳を読み直した（Track, セッション）ごとの最後の決着。
#[derive(Default)]
struct Ledger {
    order: Vec<(TrackId, SessionId)>,
    entries: HashMap<(TrackId, SessionId), LedgerEntry>,
    /// Track ごとの、行のあるセッション（戻しを当てるための索引）。
    sessions: HashMap<TrackId, Vec<SessionId>>,
    /// 切り詰めの一覧から引き継いだ差し戻しで、まだ行を読んでいないもの。
    carried: HashSet<(TrackId, SessionId)>,
}

struct LedgerEntry {
    at: Timestamp,
    project: ProjectId,
    run: RunRecord,
    reverted: bool,
}

impl Ledger {
    /// 行の順（書いた順）に読む。読めない行（書きかけを含む）は飛ばす。
    fn read(text: &str) -> Self {
        let mut ledger = Self::default();
        for line in text.lines() {
            let Ok(line) = serde_json::from_str::<OutcomeLine>(line) else {
                continue;
            };
            match line {
                OutcomeLine::Run {
                    at,
                    project,
                    track,
                    run,
                    ..
                } => {
                    let key = (track, run.session.clone());
                    match ledger.entries.get_mut(&key) {
                        Some(entry) => {
                            entry.at = at;
                            entry.project = project;
                            entry.run = *run;
                        }
                        None => {
                            let reverted = ledger.carried.remove(&key);
                            ledger
                                .sessions
                                .entry(key.0.clone())
                                .or_default()
                                .push(key.1.clone());
                            ledger.order.push(key.clone());
                            ledger.entries.insert(
                                key,
                                LedgerEntry {
                                    at,
                                    project,
                                    run: *run,
                                    reverted,
                                },
                            );
                        }
                    }
                }
                OutcomeLine::Reopened { track, .. } => {
                    for session in ledger.sessions.get(&track).into_iter().flatten() {
                        let key = (track.clone(), session.clone());
                        if let Some(entry) = ledger.entries.get_mut(&key)
                            && entry.run.outcome == RunOutcome::Adopted
                        {
                            entry.reverted = true;
                        }
                    }
                }
                OutcomeLine::Kept { reverted, .. } => {
                    for run in reverted {
                        let key = (run.track, run.session);
                        match ledger.entries.get_mut(&key) {
                            Some(entry) => entry.reverted = true,
                            None => {
                                ledger.carried.insert(key);
                            }
                        }
                    }
                }
            }
        }
        ledger
    }

    /// 差し戻しになった組（行を読んでいない引き継ぎの分も）。
    fn reverted(&self) -> Vec<RevertedRun> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.reverted)
            .map(|(key, _)| key)
            .chain(self.carried.iter())
            .map(|(track, session)| RevertedRun {
                track: track.clone(),
                session: session.clone(),
            })
            .collect()
    }
}

/// 台帳の中身から、種類 × 実行役ごとの実績表を作る（#247 の③）。読めない行は飛ばす。
///
/// - 数える単位は（Track, セッション）。同じ組がもう一度決着したら、新しい行で数える。
/// - 採用で決着したあとに Track が Done から戻されたら、その組は「差し戻し」。あとでもう一度採用されても
///   差し戻しのまま数える（1回で受け入れられたかを見るため）。新しい決着が取りやめか失敗なら、そちらで
///   数える。切り詰めで捨てた行の差し戻しは、一覧（`kept`）の `reverted` から引き継ぐ。
/// - 中央値は、結果を問わずその行の組すべての費用と所要時間。2つ以上の Track に紐づくセッションは、
///   それぞれの Track の行に全額が入っているので、その値で数える。
/// - 並びは種類の名前順、同じ種類の中は件数の多い順。
pub(crate) fn tally(text: &str, filter: &TallyFilter) -> Vec<RunTally> {
    let ledger = Ledger::read(text);
    type Group = (String, Option<String>, Option<String>, Option<Effort>);
    let mut groups: Vec<(Group, Vec<&LedgerEntry>)> = Vec::new();
    for key in &ledger.order {
        let entry = &ledger.entries[key];
        if filter.project.as_ref().is_some_and(|p| *p != entry.project)
            || filter.since.is_some_and(|since| entry.at < since)
            || filter.until.is_some_and(|until| entry.at >= until)
        {
            continue;
        }
        let run = &entry.run;
        let group = (
            run.kind.clone(),
            run.executor.clone(),
            run.model.clone(),
            run.effort,
        );
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, members)) => members.push(entry),
            None => groups.push((group, vec![entry])),
        }
    }

    let mut rows: Vec<RunTally> = groups
        .into_iter()
        .map(|((kind, executor, model, effort), members)| {
            let mut row = RunTally {
                kind,
                executor,
                model,
                effort,
                runs: 0,
                adopted: 0,
                reverted: 0,
                abandoned: 0,
                failed: 0,
                median_cost_micro_usd: median(members.iter().map(|e| e.run.cost_micro_usd)),
                median_active_ms: median(members.iter().map(|e| e.run.active_ms)),
                thin: false,
            };
            for entry in &members {
                row.runs += 1;
                match entry.run.outcome {
                    RunOutcome::Failed => row.failed += 1,
                    RunOutcome::Abandoned => row.abandoned += 1,
                    RunOutcome::Adopted if entry.reverted => row.reverted += 1,
                    RunOutcome::Adopted => row.adopted += 1,
                }
            }
            row.thin = row.runs < THIN_RUNS;
            row
        })
        .collect();
    rows.sort_by(|a, b| a.kind.cmp(&b.kind).then(b.runs.cmp(&a.runs)));
    rows
}

/// 中央値（数が偶数なら真ん中の2つの平均を切り捨て）。空なら 0。
fn median<T>(values: impl Iterator<Item = T>) -> T
where
    T: Copy
        + Ord
        + Default
        + std::ops::Add<Output = T>
        + std::ops::Sub<Output = T>
        + std::ops::Div<Output = T>
        + From<u8>,
{
    let mut values: Vec<T> = values.collect();
    if values.is_empty() {
        return T::default();
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        let (low, high) = (values[mid - 1], values[mid]);
        low + (high - low) / T::from(2)
    }
}

impl Service {
    /// 実績の台帳から、種類 × 実行役ごとの実績表を作る（#247 の③）。GET の口と CLI はこれを使う。
    /// ファイルを同期で読んで数える（4 MiB まで）ので、非同期の口からは `spawn_blocking` で呼ぶ。
    pub fn run_outcome_tally(&self, filter: &TallyFilter) -> std::io::Result<RunTallyReport> {
        // ファイルの場所だけ借りる。読むあいだは台帳を止めない（足す行は書きかけなら読み飛ばし、
        // 切り詰めは置き換えで書くので、読むのは前か後のどちらかの中身になる）。
        let Some(file) = lock(&self.run_outcomes).file.clone() else {
            return Ok(RunTallyReport {
                recording: false,
                rows: Vec::new(),
            });
        };
        let rows = match std::fs::read(&file) {
            Ok(bytes) => tally(&String::from_utf8_lossy(&bytes), filter),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok(RunTallyReport {
            recording: true,
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn run_line(track: &str) -> OutcomeLine {
        OutcomeLine::Run {
            v: VERSION,
            at: stamp(1),
            project: ProjectId("p".into()),
            track: TrackId(track.into()),
            run: Box::new(RunRecord {
                session: SessionId("s".into()),
                kind: UNKNOWN_KIND.into(),
                outcome: RunOutcome::Adopted,
                track_outcome: RunOutcome::Adopted,
                linked_prs: 1,
                merged_prs: 1,
                closed_prs: 0,
                tracks_bound: 1,
                executor: Some("claude_code".into()),
                model: Some("opus".into()),
                effort: None,
                permission_mode: None,
                settings_hash: Some("0123".into()),
                model_source: Some(ModelSource::Track),
                launches: 1,
                launched_at: Some(stamp(1)),
                harness_version: Some("2.1.40".into()),
                harness: vec![],
                cost_micro_usd: 10,
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 1,
                turns: 1,
                error_turns: 0,
                turn_ms: 5,
                waited_ms: 0,
                active_ms: 5,
            }),
        }
    }

    #[test]
    fn the_tally_counts_by_kind_and_executor_with_reverts_and_medians() {
        // 種類・セッション・結果・費用・時間・時刻を変えた行。
        let run = |track: &str, session: &str, kind: &str, model: &str, outcome, cost, at| {
            let OutcomeLine::Run {
                v,
                project,
                mut run,
                ..
            } = run_line(track)
            else {
                unreachable!()
            };
            run.session = SessionId(session.into());
            run.kind = kind.into();
            run.model = Some(model.into());
            run.outcome = outcome;
            run.cost_micro_usd = cost;
            run.active_ms = cost as u64 * 10;
            serde_json::to_string(&OutcomeLine::Run {
                v,
                at: stamp(at),
                project,
                track: TrackId(track.into()),
                run,
            })
            .unwrap()
        };
        let reopen = |track: &str, at| {
            serde_json::to_string(&OutcomeLine::Reopened {
                v: VERSION,
                at: stamp(at),
                project: ProjectId("p".into()),
                track: TrackId(track.into()),
            })
            .unwrap()
        };
        use RunOutcome::*;
        let text = [
            run("t1", "a", "implement", "opus", Adopted, 100, 10),
            run("t2", "b", "implement", "opus", Abandoned, 300, 11),
            run("t3", "c", "implement", "opus", Failed, 200, 12),
            // 採用のあとに戻され、もう一度採用されても差し戻し。
            run("t4", "d", "implement", "opus", Adopted, 400, 13),
            reopen("t4", 14),
            run("t4", "d", "implement", "opus", Adopted, 500, 15),
            // 戻されたあとの決着が取りやめなら取りやめ。
            run("t5", "e", "implement", "opus", Adopted, 50, 16),
            reopen("t5", 17),
            run("t5", "e", "implement", "opus", Abandoned, 60, 18),
            // 戻されたが決着し直していない。
            run("t6", "f", "implement", "opus", Adopted, 70, 19),
            reopen("t6", 20),
            // 別の実行役と別の種類。読めない行は飛ばす。
            run("t7", "g", "implement", "sonnet", Adopted, 10, 21),
            "{not json".into(),
            run("t8", "h", "docs", "opus", Adopted, 5, 22),
        ]
        .join("\n");

        let rows = tally(&text, &TallyFilter::default());
        let shape: Vec<_> = rows
            .iter()
            .map(|r| (r.kind.as_str(), r.model.as_deref(), r.runs, r.thin))
            .collect();
        assert_eq!(
            shape,
            [
                ("docs", Some("opus"), 1, true),
                ("implement", Some("opus"), 6, false),
                ("implement", Some("sonnet"), 1, true),
            ]
        );
        let opus = &rows[1];
        assert_eq!(
            (opus.adopted, opus.reverted, opus.abandoned, opus.failed),
            (1, 2, 2, 1)
        );
        // 費用は 100・300・200・500・60・70 → 並べて 60・70・100・200・300・500 の真ん中の2つ。
        assert_eq!(opus.median_cost_micro_usd, 150);
        assert_eq!(opus.median_active_ms, 1500);
        assert_eq!(rows[0].median_cost_micro_usd, 5);

        // 時刻は最後の決着で見る。since は含み、until は含まない（t4 の最後の決着は 15、t7 は 21）。
        let window = TallyFilter {
            since: Some(stamp(15)),
            until: Some(stamp(21)),
            ..TallyFilter::default()
        };
        let counts: Vec<_> = tally(&text, &window)
            .iter()
            .map(|r| (r.kind.clone(), r.model.clone(), r.runs))
            .collect();
        assert_eq!(
            counts,
            [("implement".to_string(), Some("opus".to_string()), 3)]
        );
        let other = TallyFilter {
            project: Some(ProjectId("q".into())),
            ..TallyFilter::default()
        };
        assert!(tally(&text, &other).is_empty());
        assert!(tally("", &TallyFilter::default()).is_empty());
    }

    #[test]
    fn the_tally_splits_projects_and_executors_and_keeps_reverts_across_a_trim() {
        let line = |track: &str, session: &str, project: &str, executor: Option<&str>| {
            let OutcomeLine::Run { v, at, mut run, .. } = run_line(track) else {
                unreachable!()
            };
            run.session = SessionId(session.into());
            run.executor = executor.map(str::to_owned);
            serde_json::to_string(&OutcomeLine::Run {
                v,
                at,
                project: ProjectId(project.into()),
                track: TrackId(track.into()),
                run,
            })
            .unwrap()
        };
        let reopen = |track: &str| {
            serde_json::to_string(&OutcomeLine::Reopened {
                v: VERSION,
                at: stamp(2),
                project: ProjectId("p".into()),
                track: TrackId(track.into()),
            })
            .unwrap()
        };
        let text = [
            // 2つのセッションの Track を戻すと、どちらも差し戻し。
            line("t1", "a", "p", Some("claude_code")),
            line("t1", "b", "p", Some("claude_code")),
            reopen("t1"),
            // 実行役の分からない古い行は別の行にまとまる。別の企画の行もある。
            line("t2", "c", "p", None),
            line("t3", "d", "q", Some("claude_code")),
            // 書きかけで止まった最後の行は飛ばす。
            r#"{"type":"run","v":1,"#.to_string(),
        ]
        .join("\n");
        let only_p = TallyFilter {
            project: Some(ProjectId("p".into())),
            ..TallyFilter::default()
        };
        let rows = tally(&text, &only_p);
        let shape: Vec<_> = rows
            .iter()
            .map(|r| (r.executor.as_deref(), r.runs, r.adopted, r.reverted))
            .collect();
        assert_eq!(shape, [(Some("claude_code"), 2, 0, 2), (None, 1, 1, 0)]);
        assert_eq!(tally(&text, &TallyFilter::default())[0].runs, 3);

        // 切り詰めで戻しの前の行を捨てても、一覧の reverted から差し戻しを引き継ぐ。
        let mut reverted = Ledger::read(&text).reverted();
        reverted.sort_by(|a, b| a.session.0.cmp(&b.session.0));
        assert_eq!(
            reverted
                .iter()
                .map(|r| r.session.0.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        let kept = serde_json::to_string(&OutcomeLine::Kept {
            v: VERSION,
            at: stamp(3),
            settled: vec![TrackId("t1".into())],
            reverted,
        })
        .unwrap();
        let after_trim = [kept, line("t1", "a", "p", Some("claude_code"))].join("\n");
        let rows = tally(&after_trim, &TallyFilter::default());
        assert_eq!((rows[0].runs, rows[0].adopted, rows[0].reverted), (1, 0, 1));
        // 読んでいない引き継ぎの分も、次の切り詰めに残る。
        assert_eq!(Ledger::read(&after_trim).reverted().len(), 2);
    }

    #[test]
    fn a_run_line_is_flat_and_reads_back() {
        let line = run_line("t1");
        let text = serde_json::to_string(&line).unwrap();
        assert!(text.starts_with(r#"{"type":"run","v":1,"#), "{text}");
        assert!(text.contains(r#""session":"s""#), "{text}");
        assert!(text.contains(r#""outcome":"adopted""#), "{text}");
        assert_eq!(serde_json::from_str::<OutcomeLine>(&text).unwrap(), line);
        // 後の版が足した、この版の知らない層でも、行ごと捨てずに層だけ持たない扱いで読む（#613）。
        let later = text.replace(r#""model_source":"track""#, r#""model_source":"later""#);
        assert_ne!(later, text);
        let OutcomeLine::Run { run, .. } = serde_json::from_str::<OutcomeLine>(&later).unwrap()
        else {
            panic!("{later}");
        };
        assert_eq!(run.model_source, None);
        // 最後の起動の時刻と CLI の版を残す前の行も読める（#225 の③）。
        let mut older: serde_json::Value = serde_json::from_str(&text).unwrap();
        let fields = older.as_object_mut().unwrap();
        assert!(fields.remove("launched_at").is_some());
        assert_eq!(fields.remove("harness_version"), Some("2.1.40".into()));
        let OutcomeLine::Run { run, .. } = serde_json::from_value::<OutcomeLine>(older).unwrap()
        else {
            panic!("{text}");
        };
        assert_eq!((run.launched_at, run.harness_version), (None, None));
    }

    #[test]
    fn the_settled_tracks_survive_a_reopen_a_restart_and_a_trim() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RUN_OUTCOMES_FILE);
        let mut ledger = RunOutcomes::open(file.clone(), &StoredState::default(), stamp(1));
        ledger
            .write(&[run_line("t1"), run_line("t2")], stamp(2), None)
            .unwrap();
        ledger
            .write(
                &[OutcomeLine::Reopened {
                    v: VERSION,
                    at: stamp(3),
                    project: ProjectId("p".into()),
                    track: TrackId("t2".into()),
                }],
                stamp(3),
                None,
            )
            .unwrap();
        let reopened = RunOutcomes::open(file.clone(), &StoredState::default(), stamp(1));
        assert!(reopened.settled.contains(&TrackId("t1".into())));
        assert!(!reopened.settled.contains(&TrackId("t2".into())));

        // 上限を超えるまで書くと、古い行は捨てても t1 が決着しているのは覚えている。
        let mut ledger = reopened;
        let filler: Vec<OutcomeLine> = (0..12_000).map(|i| run_line(&format!("f{i}"))).collect();
        for chunk in filler.chunks(500) {
            ledger.write(chunk, stamp(4), None).unwrap();
        }
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.len() as u64 <= MAX_BYTES);
        assert!(text.starts_with(r#"{"type":"kept""#), "先頭は一覧");
        assert!(!text.contains(r#""track":"t1""#), "t1 の行は捨てた");
        let restarted = RunOutcomes::open(file, &StoredState::default(), stamp(1));
        assert!(restarted.settled.contains(&TrackId("t1".into())));
        assert!(!restarted.settled.contains(&TrackId("t2".into())));
        assert!(restarted.settled.contains(&TrackId("f11999".into())));
    }

    #[test]
    fn a_line_cut_short_does_not_swallow_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RUN_OUTCOMES_FILE);
        std::fs::write(&file, "{\"type\":\"run\",\"v\":1,\"tr").unwrap();
        let mut ledger = RunOutcomes::open(file.clone(), &StoredState::default(), stamp(1));
        ledger.write(&[run_line("t1")], stamp(2), None).unwrap();
        let restarted = RunOutcomes::open(file, &StoredState::default(), stamp(3));
        assert!(restarted.settled.contains(&TrackId("t1".into())));
    }

    #[test]
    fn a_track_settles_on_done_or_archive_and_reopens_out_of_done() {
        let mut track = Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "t".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: stamp(1),
            updated_at: stamp(1),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        assert_eq!(change(&track, false), None);
        track.column = Column::Done;
        assert_eq!(change(&track, false), Some(Change::Settled));
        assert_eq!(change(&track, true), None);
        track.column = Column::Todo;
        assert_eq!(change(&track, true), Some(Change::Reopened));
        track.archived_at = Some(stamp(2));
        assert_eq!(change(&track, false), Some(Change::Settled));
        assert_eq!(change(&track, true), None);
        let prs = |linked, merged, closed| PrCounts {
            linked,
            merged,
            closed,
        };
        assert_eq!(track_outcome(&track, prs(1, 1, 0)), RunOutcome::Abandoned);

        track.archived_at = None;
        track.column = Column::Done;
        assert_eq!(track_outcome(&track, prs(0, 0, 0)), RunOutcome::Adopted);
        assert_eq!(track_outcome(&track, prs(1, 0, 1)), RunOutcome::Abandoned);
        assert_eq!(
            track_outcome(&track, prs(1, 0, 0)),
            RunOutcome::Abandoned,
            "開いたまま"
        );
        assert_eq!(track_outcome(&track, prs(2, 1, 1)), RunOutcome::Adopted);

        let state = StoredState::default();
        assert_eq!(kind_of(&track, &state), UNKNOWN_KIND);
        track.tags = vec![
            Tag("area:x".into()),
            Tag("kind: ".into()),
            Tag("kind:other".into()),
            Tag("kind:research".into()),
        ];
        assert_eq!(kind_of(&track, &state), "research");
        track.tags = vec![Tag(" Kind: Review ".into())];
        assert_eq!(kind_of(&track, &state), "review", "表記の違いは問わない");

        // Track にタグがなければ、つないだ Issue のラベルを読む。Track のタグが先。
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        let state = StoredState {
            works: vec![WorkSummary {
                work: WorkRef {
                    project: ProjectId("p".into()),
                    repo: repo.clone(),
                    issue: IssueNumber(5),
                },
                title: "t".into(),
                column: Column::Todo,
                priority: None,
                tags: vec![Tag("kind:docs".into())],
                pr: None,
                updated_at: None,
                outside_author: None,
                triage: None,
            }],
            ..StoredState::default()
        };
        track.tags = Vec::new();
        assert_eq!(kind_of(&track, &state), UNKNOWN_KIND, "つないでいない");
        track.links = vec![TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo, IssueNumber(5))),
            origin: LinkOrigin::Manual,
        }];
        assert_eq!(kind_of(&track, &state), "docs");
        track.tags = vec![Tag("kind:implement".into())];
        assert_eq!(kind_of(&track, &state), "implement");
    }
}
