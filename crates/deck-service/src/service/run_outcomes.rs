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
//! - 行（`"type": "run"`）は、Track に紐づいた作業セッション（役割が `work`）ごとに1行。作業
//!   セッションのない Track は書かない（人の手の Track と Idea を数えない）。
//! - 結果（`outcome`）：
//!   - `failed`：セッションがエラーで終わっていた（`Failed`）。
//!   - `adopted`：Done に入り、つないだ PR が1つ以上 merge 済みか、PR をつないでいない（調べものなど、
//!     利用者か dot が Done にしたもの）。
//!   - `abandoned`：つないだ PR がみな merge されずに閉じたまま Done に入ったか、Done に入らずに
//!     しまわれた。
//!   - 判断の材料に、Track 全体の結果（`track_outcome`）と、merge・close した PR の数も残す。
//! - 種類（`kind`）は Track のタグ `kind:<種類>`（②で付ける）。なければ `unknown`。言葉から推し量らない。
//! - 実行役は、最後の起動の記録（#225 の②、`session_launches`）の実行役・モデル・effort・権限の
//!   モード・設定のハッシュ。起動の記録がない古いセッションは、セッションのモデルと effort だけ。
//!   ハーネスは、起動に使った AI の構成（`agent_config_uses`）の名前ごとの最後の commit。モデルを
//!   決めた層（起動の要求・Track・企画・ハーネス・役割の既定）は、まだどこにも残していないので書かない。
//! - 費用・ターン数・時間は、そのセッションのターンの終わり（`TurnFinished`）を足したもの。所要時間
//!   （`active_ms`）は、ターンの長さの合計から、権限の確認で人を待った長さ（トレースの `waited_ms`）を
//!   引いたもの。トレースは古いものから消すので、待った長さは残っている分だけになる。
//! - 過去の決着はさかのぼって書かない（起動の記録がなく、実行役が分からないため）。台帳を入れた
//!   最初の起動で、そのとき Done にある Track を決着済みの一覧（`"type": "kept"`）に書く。
//! - 書き方は `review-findings.jsonl` と同じ（`v` の欄、4 MiB を超えたら新しい方の半分を残す）。
//!   古い行を捨てても決着した Track を取りこぼさないように、捨てたときは決着している Track の一覧
//!   （`"type": "kept"`）を先頭に書く。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::*;
use deck_store::{DeckStore, StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::{Service, lock};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const RUN_OUTCOMES_FILE: &str = "run-outcomes.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// ファイルの大きさの上限（バイト）。超えたら新しい方から半分を残す。
const MAX_BYTES: u64 = 4 << 20;

/// 種類のタグの頭。
const KIND_TAG: &str = "kind:";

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
    /// つないだ PR のうち merge 済みの数。
    #[serde(default)]
    pub merged_prs: u32,
    /// つないだ PR のうち merge されずに閉じた数。
    #[serde(default)]
    pub closed_prs: u32,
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
    /// 起動の記録の数（設定を変えて起こし直した回数 + 1）。
    #[serde(default)]
    pub launches: u32,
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
    },
}

/// 決着した Track の覚えと、記録のファイル。
#[derive(Debug, Default)]
pub(crate) struct RunOutcomes {
    /// `None` なら残さない。
    file: Option<PathBuf>,
    /// 今、決着している Track。
    settled: HashSet<TrackId>,
}

impl RunOutcomes {
    /// 残したファイルを読み、決着している Track を覚え直す。読めない行は飛ばす。
    ///
    /// ファイルがまだなければ（台帳を入れた最初の起動）、今 Done にある Track を決着済みとして一覧
    /// （`kept`）を書く。過去の決着をさかのぼって書かず、あとで Done の Track を書き換えたときにも
    /// 決着として数えないように。
    pub(crate) fn open(file: PathBuf, state: &StoredState, now: Timestamp) -> Self {
        let mut memory = Self {
            file: Some(file.clone()),
            ..Self::default()
        };
        match std::fs::read_to_string(&file) {
            Ok(text) => memory.replay(&text),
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
                };
                if let Err(error) = memory.write(std::slice::from_ref(&kept), now) {
                    eprintln!(
                        "deck-service: 実績の台帳（{RUN_OUTCOMES_FILE}）を書けなかった: {error}"
                    );
                }
            }
            Err(_) => {}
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

    /// 行を覚えに当ててからファイルに足す。
    fn write(&mut self, lines: &[OutcomeLine], now: Timestamp) -> std::io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let mut text = String::new();
        for line in lines {
            self.apply(line);
            text.push_str(&serde_json::to_string(line).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        out.write_all(text.as_bytes())?;
        drop(out);
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.trim(now)?;
        }
        Ok(())
    }

    /// 新しい方から [`MAX_BYTES`] の半分までを残し、先頭に決着している Track の一覧を置いて書き直す。
    fn trim(&mut self, now: Timestamp) -> std::io::Result<()> {
        let Some(file) = self.file.clone() else {
            return Ok(());
        };
        let text = std::fs::read_to_string(&file)?;
        let mut settled: Vec<TrackId> = self.settled.iter().cloned().collect();
        settled.sort_by(|a, b| a.0.cmp(&b.0));
        let kept_line = OutcomeLine::Kept {
            v: VERSION,
            at: now,
            settled,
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

/// Track の種類（タグ `kind:<種類>`）。なければ `unknown`。
fn kind_of(track: &Track) -> String {
    track
        .tags
        .iter()
        .find_map(|tag| tag.0.strip_prefix(KIND_TAG))
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
        .unwrap_or(UNKNOWN_KIND)
        .to_owned()
}

/// つないだ PR の merge 済みと、merge されずに閉じた数。
fn pr_counts(track: &Track, state: &StoredState) -> (u32, u32) {
    let prs: HashMap<GitHubItem, PrState> = state
        .works
        .iter()
        .filter_map(|work| {
            let pr = work.pr.as_ref()?;
            let item = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
            Some((item, pr.state))
        })
        .collect();
    let mut merged = 0;
    let mut closed = 0;
    for link in &track.links {
        let TrackItem::Pr(item) = &link.item else {
            continue;
        };
        match prs.get(item) {
            Some(PrState::Merged) => merged += 1,
            Some(PrState::Closed) => closed += 1,
            _ => {}
        }
    }
    (merged, closed)
}

/// Track 全体の結果。
fn track_outcome(track: &Track, merged: u32, closed: u32) -> RunOutcome {
    if track.column != Column::Done {
        return RunOutcome::Abandoned;
    }
    if merged > 0 || closed == 0 {
        RunOutcome::Adopted
    } else {
        RunOutcome::Abandoned
    }
}

/// Track に紐づいた作業セッション。
fn work_sessions<'a>(track: &TrackId, state: &'a StoredState) -> Vec<&'a AgentSession> {
    let bound: HashSet<&SessionId> = state
        .bindings
        .iter()
        .filter(|b| matches!(&b.target, BindingTarget::Track(id) if id == track))
        .map(|b| &b.session)
        .collect();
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

/// ドルを 100万分の1ドルの整数に直す。負の値や数でない値（壊れた記録）は 0 にする。
fn micro_usd(cost_usd: f64) -> i64 {
    if cost_usd.is_finite() && cost_usd > 0.0 {
        (cost_usd * 1_000_000.0).round() as i64
    } else {
        0
    }
}

/// セッションごとの、ターンの終わりの合計。
fn turn_totals(
    store: &dyn DeckStore,
    sessions: &[&AgentSession],
    now: Timestamp,
) -> Result<HashMap<SessionId, Turns>, StoreError> {
    let mut totals: HashMap<SessionId, Turns> = sessions
        .iter()
        .map(|s| (s.id.clone(), Turns::default()))
        .collect();
    if totals.is_empty() {
        return Ok(totals);
    }
    // 始まりの分からないセッションがあれば、全部の期間を読む。
    let since = sessions
        .iter()
        .map(|s| s.started_at)
        .collect::<Option<Vec<_>>>()
        .and_then(|starts| starts.into_iter().min())
        .map_or(Timestamp::from_unix_secs(0), |at| {
            // 始まりの記録とターンの記録の時刻のずれを見込んで、1日さかのぼる。
            Timestamp::from_unix_secs(at.unix_secs().saturating_sub(86_400).max(0))
        })
        .unwrap_or(now);
    let until = Timestamp::from_unix_secs(now.unix_secs().saturating_add(1)).unwrap_or(now);
    for (_, turn) in store.finished_turns(since, until)? {
        let Some(sum) = totals.get_mut(&turn.session) else {
            continue;
        };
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

/// 権限の確認で人を待った長さ（残っているトレースの分）。
fn waited_ms(store: &dyn DeckStore, session: &SessionId) -> Result<u64, StoreError> {
    Ok(store
        .session_spans(session, None, u32::MAX)?
        .iter()
        .filter_map(|span| span.waited_ms)
        .map(u64::from)
        .sum())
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

/// 決着した Track の行。
fn settle_lines(
    store: &dyn DeckStore,
    state: &StoredState,
    track: &Track,
    now: Timestamp,
) -> Result<Vec<OutcomeLine>, StoreError> {
    let sessions = work_sessions(&track.id, state);
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let kind = kind_of(track);
    let (merged, closed) = pr_counts(track, state);
    let outcome = track_outcome(track, merged, closed);
    let mut totals = turn_totals(store, &sessions, now)?;
    let mut lines = Vec::new();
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
            merged_prs: merged,
            closed_prs: closed,
            executor: last.map(|s| s.executor.clone()),
            model: last.map_or_else(|| session.model.clone(), |s| s.model.clone()),
            effort: last.map_or(session.effort, |s| s.effort),
            permission_mode: last.map_or_else(
                || session.permission_mode.clone(),
                |s| s.permission_mode.clone(),
            ),
            settings_hash: last.map(|s| s.settings_hash.clone()),
            launches: u32::try_from(stamps.len()).unwrap_or(u32::MAX),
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
    Ok(lines)
}

impl Service {
    /// 配る出来事のうち、Track の決着と戻しを台帳に書く（[`Service::publish`] から）。
    /// 書けなくても、配ることは止めない。
    pub(super) fn record_run_outcomes(&self, store: &dyn DeckStore, tracks: &[&Track]) {
        if tracks.is_empty() {
            return;
        }
        let mut ledger = lock(&self.run_outcomes);
        let changes: Vec<(&Track, Change)> = tracks
            .iter()
            .filter_map(|track| {
                change(track, ledger.settled.contains(&track.id)).map(|c| (*track, c))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        let now = self.clock.now();
        let result = (|| -> Result<Vec<OutcomeLine>, StoreError> {
            let state = store.state()?;
            let mut lines = Vec::new();
            for (track, change) in changes {
                match change {
                    Change::Settled => lines.extend(settle_lines(store, &state, track, now)?),
                    Change::Reopened => lines.push(OutcomeLine::Reopened {
                        v: VERSION,
                        at: now,
                        project: track.project.clone(),
                        track: track.id.clone(),
                    }),
                }
            }
            Ok(lines)
        })();
        let written = match result {
            Ok(lines) => ledger.write(&lines, now).map_err(|e| e.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = written {
            eprintln!("deck-service: 実績の台帳（{RUN_OUTCOMES_FILE}）を書けなかった: {error}");
        }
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
                merged_prs: 1,
                closed_prs: 0,
                executor: Some("claude_code".into()),
                model: Some("opus".into()),
                effort: None,
                permission_mode: None,
                settings_hash: Some("0123".into()),
                launches: 1,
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
    fn a_run_line_is_flat_and_reads_back() {
        let line = run_line("t1");
        let text = serde_json::to_string(&line).unwrap();
        assert!(text.starts_with(r#"{"type":"run","v":1,"#), "{text}");
        assert!(text.contains(r#""session":"s""#), "{text}");
        assert!(text.contains(r#""outcome":"adopted""#), "{text}");
        assert_eq!(serde_json::from_str::<OutcomeLine>(&text).unwrap(), line);
    }

    #[test]
    fn the_settled_tracks_survive_a_reopen_a_restart_and_a_trim() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RUN_OUTCOMES_FILE);
        let mut ledger = RunOutcomes::open(file.clone(), &StoredState::default(), stamp(1));
        ledger
            .write(&[run_line("t1"), run_line("t2")], stamp(2))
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
            )
            .unwrap();
        let reopened = RunOutcomes::open(file.clone(), &StoredState::default(), stamp(1));
        assert!(reopened.settled.contains(&TrackId("t1".into())));
        assert!(!reopened.settled.contains(&TrackId("t2".into())));

        // 上限を超えるまで書くと、古い行は捨てても t1 が決着しているのは覚えている。
        let mut ledger = reopened;
        let filler: Vec<OutcomeLine> = (0..12_000).map(|i| run_line(&format!("f{i}"))).collect();
        for chunk in filler.chunks(500) {
            ledger.write(chunk, stamp(4)).unwrap();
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
        assert_eq!(track_outcome(&track, 1, 0), RunOutcome::Abandoned);

        track.archived_at = None;
        track.column = Column::Done;
        assert_eq!(track_outcome(&track, 0, 0), RunOutcome::Adopted);
        assert_eq!(track_outcome(&track, 0, 1), RunOutcome::Abandoned);
        assert_eq!(track_outcome(&track, 1, 1), RunOutcome::Adopted);

        assert_eq!(kind_of(&track), UNKNOWN_KIND);
        track.tags = vec![Tag("area:x".into()), Tag("kind:research".into())];
        assert_eq!(kind_of(&track), "research");
    }
}
