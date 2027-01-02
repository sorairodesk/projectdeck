//! Idea の一括の判定（#163 の続き、[`deck_api::idea_judgment_paths`]）。
//!
//! 企画の Idea の列を AI にまとめて読ませ、Todo に上げるかの勧めを1件に1つ残す。勧めだけで、列・ラベル・
//! Issue は変えない。採用・見送り・保留は、利用者が今までの操作で決める。
//!
//! - **始める：** 頼まれたときだけ（[`Service::start_idea_judgment`]）。裏のスレッドで進み、同時に1つだけ。
//! - **材料：** Issue の本文・Deck の名義のコメント・マージ済みの PR を先にまとめて読み（AI には調べさせない）、
//!   題と合わせた指紋が前の判定と同じ Idea は読ませない。保留中の Idea と、Issue のない Idea は対象に
//!   しない。
//! - **判定役：** [`deck_agent::IdeaJudge`]。[`BATCH`] 件ずつ順に渡し、1回ごとに保存する。1回の失敗では次の
//!   回へ進み（読めない答えを返す Idea が1件あっても、後ろの Idea を止めない）、続けて2回失敗したら止める
//!   （利用の枠が切れたときに、残りも続けて失敗させない）。もう一度始めると残りだけを読む。
//! - **置き場：** `<data_dir>/idea-judgments.json`。使い捨ての `claude` はターンの記録を残さないので、使った
//!   費用もここに残し、費用の台帳（[`super::costs`]）が足して数える。
//! - **要相談への答え：** 利用者の答えを、問いを添えて Issue のコメントに書く。1つの問いに1回だけで、利用者の
//!   見ていた問いが今の問いと違えば書かない。コメントが増えると指紋が変わるので、次の判定は答えを読んだものに
//!   なる。判定の途中で届いた答えは、その答えを読まずに付いた判定では消さない。
//! - **AI の文：** 公開のコメントに載り得る（問い、選んだ選択肢、見送りの理由の下書き）ので、受けたときに
//!   人への呼びかけとリンクの形を崩す（[`plain`]）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use deck_agent::{IdeaJudge, IdeaToJudge};
use deck_api::{
    AnswerIdeaRequest, ApiError, Column, GitHubItem, IDEA_ANSWER_MAX_CHARS, IdeaAnswer,
    IdeaJudgment, IdeaJudgmentList, IdeaJudgmentRow, IdeaJudgmentRun, IdeaVerdict, ProjectId,
    StartIdeaJudgmentRequest, Timestamp, Track, TrackId, TrackItem, Usage, idea_judgment_paths,
};
use deck_sources::{IdeaMaterial, IdeaMaterialSource};
use deck_store::StoredState;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::costs::micro_usd;
use super::{Service, conflict, internal, invalid, lock, not_found, upstream};

/// 保存するファイルの名前（データのフォルダの中）。
pub(super) const IDEA_JUDGMENTS_FILE: &str = "idea-judgments.json";

const FILE_VERSION: u32 = 1;
/// 1回に渡す Idea の数。
const BATCH: usize = 15;
/// AI に渡す本文・コメント1つの長さの上限（文字数）と、コメントの数の上限（新しい方から）。
const BODY_CHARS: usize = 2000;
const COMMENT_CHARS: usize = 600;
/// 要相談への答えのコメントの頭と、AI に渡す長さの上限（文字数）。答えの後ろに書いた条件を落とさないよう、
/// 問いと答えの全部が入る長さにする。
const ANSWER_HEAD: &str = "要相談への答え（利用者が Deck で記入）";
const ANSWER_CHARS: usize = IDEA_ANSWER_MAX_CHARS + 600;
/// 新しい方から [`COMMENTS`] 件の外にあっても渡す、要相談への答えの数の上限。
const ANSWERS: usize = 3;
const COMMENTS: usize = 5;
/// 重なりを見るために渡す、ほかの Idea と作業の題の数の上限。
const OTHERS: usize = 300;
/// 残しておく費用の記録の数。超えたら古い方から消す。
const COSTS_KEPT: usize = 5000;

/// 判定役と材料の取得元。設定しなければ、判定は使えない。
pub struct IdeaJudging {
    pub judge: Arc<dyn IdeaJudge>,
    pub materials: Arc<dyn IdeaMaterialSource>,
}

/// 残した判定1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    track: TrackId,
    judgment: IdeaJudgment,
    /// 判定したときの題と材料の指紋。
    fingerprint: String,
    /// コメントを除いた指紋。コメントが見えなくなったとき（[`IdeaMaterial::crowded`]）に比べる。
    #[serde(default)]
    base: String,
    /// 判定したときの題と、つないだ Issue の更新時刻。画面の「動いた」の印に使う。
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issue_updated_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<IdeaAnswer>,
}

/// 判定役を1回動かした費用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct JudgeCost {
    pub(super) at: Timestamp,
    pub(super) project: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    pub(super) usage: Usage,
}

/// ファイルの形。項目を足すだけなら、前の版が読めるよう版は上げない。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    judgments: Vec<Record>,
    #[serde(default)]
    costs: Vec<JudgeCost>,
}

pub(super) struct IdeaJudgments {
    path: PathBuf,
    kept: File,
    /// 読めなかった理由。あれば書き込みを断る（空で上書きすると、残した判定が消えるため）。
    broken: Option<String>,
    /// 企画ごとの、いちばん新しい1回。
    runs: HashMap<ProjectId, IdeaJudgmentRun>,
}

impl IdeaJudgments {
    pub(super) fn open(path: PathBuf) -> Self {
        let (kept, broken) = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<File>(&text) {
                Ok(file) if file.version <= FILE_VERSION => (file, None),
                Ok(file) => (
                    File::default(),
                    Some(format!("知らない版 {} のファイル", file.version)),
                ),
                Err(error) => (File::default(), Some(error.to_string())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (File::default(), None),
            Err(error) => (File::default(), Some(error.to_string())),
        };
        if let Some(reason) = &broken {
            eprintln!(
                "deck-service: Idea の判定（{}）を読めない: {reason}",
                path.display()
            );
        }
        Self {
            path,
            kept,
            broken,
            runs: HashMap::new(),
        }
    }

    fn writable(&self) -> Result<(), ApiError> {
        match &self.broken {
            Some(reason) => Err(internal(format!(
                "Idea の判定のファイルを読めない: {reason}"
            ))),
            None => Ok(()),
        }
    }

    fn record(&self, track: &TrackId) -> Option<&Record> {
        self.kept.judgments.iter().find(|r| &r.track == track)
    }

    /// 一時ファイルに書いてから置き換える。書けたら覚えも替える。
    fn save(&mut self, mut next: File) -> Result<(), ApiError> {
        self.writable()?;
        next.version = FILE_VERSION;
        let excess = next.costs.len().saturating_sub(COSTS_KEPT);
        next.costs.drain(..excess);
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string(&next)?)?;
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|error| internal(format!("Idea の判定を残せない: {error}")))?;
        self.kept = next;
        Ok(())
    }

    /// `since` 以後・`until` より前の費用。
    pub(super) fn costs(&self, since: Timestamp, until: Timestamp) -> Vec<JudgeCost> {
        self.kept
            .costs
            .iter()
            .filter(|cost| cost.at >= since && cost.at < until)
            .cloned()
            .collect()
    }
}

/// 判定する Idea 1つ。
#[derive(Debug, Clone)]
struct Target {
    track: TrackId,
    title: String,
    /// つないだ最初の Issue と、つないだ Issue の全部（最初のものも入る）。
    issue: GitHubItem,
    issues: Vec<GitHubItem>,
    labels: Vec<String>,
    issue_updated_at: Option<Timestamp>,
    /// 看板の並び。
    sort_key: String,
}

/// Idea の列の、判定のある Idea 1つの今の状態（確度の振り分け `idea_confidence.rs` が読む）。
pub(super) struct IdeaStanding {
    pub(super) track: TrackId,
    pub(super) number: u32,
    pub(super) title: String,
    pub(super) sort_key: String,
    pub(super) verdict: IdeaVerdict,
    pub(super) reason: String,
    pub(super) confidence: Option<u8>,
    /// 判定のあとで題か Issue が動いた。
    pub(super) moved: bool,
    /// 要相談への答えがあり、まだ判定し直していない。
    pub(super) answered: bool,
    pub(super) fingerprint: String,
}

/// 材料がそろった Idea 1つ。
struct Ready {
    target: Target,
    idea: IdeaToJudge,
    fingerprint: String,
    base: String,
    /// 材料を読む前に、もう答えが付いていた。あとから付いた答えと見分ける。
    answered: bool,
}

/// 判定役を1回動かした結果。
struct Judged {
    /// 判定の付いた Idea の数。
    judged: usize,
    /// 回ごと失敗した理由。
    failure: Option<String>,
}

/// 1回の終わりを必ず残す。スレッドが途中で落ちても「進んでいる」のまま残さない（残すと、起動し直すまで
/// 次を始められない）。
struct Running<'a> {
    service: &'a Service,
    project: &'a ProjectId,
    error: Option<String>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let error = self
            .error
            .take()
            .or_else(|| std::thread::panicking().then(|| "判定の途中で処理が落ちた".to_string()));
        let now = self.service.clock.now();
        self.service.update_judge_run(self.project, |run| {
            run.finished_at = Some(now);
            run.error = error;
        });
    }
}

impl Service {
    /// Idea の一括の判定を使えるようにする。1回だけ呼べる。
    pub fn enable_idea_judge(&self, judging: IdeaJudging) -> Result<(), String> {
        self.idea_judging
            .set(judging)
            .map_err(|_| "Idea の判定はもう設定してある".to_string())
    }

    /// 企画の判定の一覧（`GET /v2/idea-judgments`）。
    pub fn idea_judgments(&self, project: &ProjectId) -> Result<IdeaJudgmentList, ApiError> {
        let targets = self.judge_targets(project)?.0;
        let judgments = lock(&self.idea_judgments);
        let rows: Vec<IdeaJudgmentRow> = targets
            .into_iter()
            .map(|target| {
                let record = judgments.record(&target.track);
                IdeaJudgmentRow {
                    moved: record.is_some_and(|r| {
                        r.title != target.title || r.issue_updated_at != target.issue_updated_at
                    }),
                    judgment: record.map(|r| r.judgment.clone()),
                    answer: record.and_then(|r| r.answer.clone()),
                    issue: target.issue,
                    track: target.track,
                    title: target.title,
                }
            })
            .collect();
        let waiting = rows
            .iter()
            .filter(|row| row.judgment.is_none() || row.moved || row.answer.is_some())
            .count();
        Ok(IdeaJudgmentList {
            project: project.clone(),
            rows,
            waiting: count(waiting),
            run: judgments.runs.get(project).cloned(),
        })
    }

    /// 判定のある Idea の今の状態。ほかのロックを持ったまま呼んでよい。
    pub(super) fn idea_standings(&self, state: &StoredState) -> Vec<IdeaStanding> {
        let judgments = lock(&self.idea_judgments);
        state
            .tracks
            .iter()
            .filter(|track| track.column == Column::Idea && track.archived_at.is_none())
            .filter_map(|track| {
                let record = judgments.record(&track.id)?;
                let target = target(track, state)?;
                Some(IdeaStanding {
                    track: target.track,
                    number: target.issue.number().0,
                    moved: record.title != target.title
                        || record.issue_updated_at != target.issue_updated_at,
                    title: target.title,
                    sort_key: target.sort_key,
                    verdict: record.judgment.verdict,
                    reason: record.judgment.reason.clone(),
                    confidence: record.judgment.confidence.filter(|c| *c <= 100),
                    answered: record.answer.is_some(),
                    fingerprint: record.fingerprint.clone(),
                })
            })
            .collect()
    }

    /// 判定を裏で始める（`POST /v2/idea-judgments`）。もう進んでいれば断る。
    pub fn start_idea_judgment(
        self: &Arc<Self>,
        request: &StartIdeaJudgmentRequest,
    ) -> Result<IdeaJudgmentList, ApiError> {
        let project = &request.project;
        if self.idea_judging.get().is_none() {
            return Err(conflict("この Deck では Idea の判定を使えない"));
        }
        self.refuse_while_draining()?;
        let (targets, others) = self.judge_targets(project)?;
        if !targets.is_empty() {
            {
                let mut judgments = lock(&self.idea_judgments);
                judgments.writable()?;
                if judgments.runs.values().any(IdeaJudgmentRun::running) {
                    return Err(conflict("Idea の判定はもう進んでいる。終わるのを待つ"));
                }
                judgments.runs.insert(
                    project.clone(),
                    IdeaJudgmentRun {
                        started_at: self.clock.now(),
                        finished_at: None,
                        total: 0,
                        done: 0,
                        unchanged: 0,
                        cost_micro_usd: 0,
                        uncosted: 0,
                        error: None,
                    },
                );
            }
            let service = self.clone();
            let project = project.clone();
            std::thread::spawn(move || {
                let mut running = Running {
                    service: &service,
                    project: &project,
                    error: None,
                };
                running.error = service.judge_ideas(&project, targets, &others).err();
                // 途中で止まっても、残せた判定は振り分ける。
                service.sort_ideas_by_confidence(&project);
            });
        }
        self.idea_judgments(project)
    }

    /// 要相談に答える（`POST /v2/idea-judgments/answers`）。
    pub fn answer_idea(&self, request: &AnswerIdeaRequest) -> Result<IdeaAnswer, ApiError> {
        let text = request.answer.trim();
        if text.is_empty() {
            return Err(invalid("答えが空"));
        }
        if text.chars().count() > IDEA_ANSWER_MAX_CHARS {
            return Err(invalid(format!(
                "答えは {IDEA_ANSWER_MAX_CHARS} 文字までにする"
            )));
        }
        let print = format!(
            "{} {} {:?} {text}",
            idea_judgment_paths::IDEA_JUDGMENT_ANSWERS,
            request.track.0,
            request.question
        );
        // 保留・見送りと同じ列で1件ずつ書く（二度押しで同じコメントを2つ書かない）。
        let _one_at_a_time = lock(&self.triage);
        let (answer, _) = self.once(&request.idempotency_key, print, || {
            let state = lock(&self.inner).store.state()?;
            let track = super::tracks::stored_track(&state, &request.track)?;
            if track.column != Column::Idea {
                return Err(conflict("もう Idea の列にないので、答えは書かない"));
            }
            let works = super::tracks::WorkIndex::of(&state.works);
            let held = super::tracks::card_idea(track, &works, self.clock.now())
                .is_some_and(|idea| idea.held_until.is_some());
            if held {
                return Err(conflict(
                    "この Idea は保留中なので、答えは書かない（書くと保留が解ける）",
                ));
            }
            let item = linked_issues(track).into_iter().next().ok_or_else(|| {
                invalid("この Idea には Issue がつながっていないので、答えを書けない")
            })?;
            {
                let judgments = lock(&self.idea_judgments);
                let record = judgments.record(&request.track);
                let asked = record
                    .and_then(|record| record.judgment.asked())
                    .ok_or_else(|| conflict("この Idea は要相談ではない"))?;
                if asked != request.question {
                    return Err(conflict(
                        "問いが新しい判定で替わったので、答えは書かない。今の問いを見て選び直す",
                    ));
                }
                if record.is_some_and(|record| record.answer.is_some()) {
                    return Err(conflict(
                        "この問いにはもう答えてある。直すときは Issue に書く",
                    ));
                }
            }
            let comment = answer_comment(&request.question, text);
            let posted = self
                .issues
                .comment(item.repo(), item.number(), &comment)
                .map_err(upstream)?;
            Ok((
                IdeaAnswer {
                    text: text.to_string(),
                    at: posted.at,
                    url: posted.url,
                },
                Vec::new(),
            ))
        })?;
        let mut judgments = lock(&self.idea_judgments);
        let mut next = judgments.kept.clone();
        // 書いている間に問いが替わっていたら、新しい問いには付けない（コメントは残り、次の判定が読む）。
        if let Some(record) = next.judgments.iter_mut().find(|r| {
            r.track == request.track && r.judgment.asked() == Some(request.question.as_str())
        }) {
            record.answer = Some(answer.clone());
            // コメントは書けている。印を残せないだけなら、次の判定が Issue から答えを読む。
            if let Err(error) = judgments.save(next) {
                eprintln!("deck-service: {}", error.message);
            }
        }
        Ok(answer)
    }

    /// 企画の判定の対象（Idea の列のうち、保留中でなく Issue のあるもの。看板の順）と、重なりを見るための作業の題（Idea 以外）。
    fn judge_targets(&self, project: &ProjectId) -> Result<(Vec<Target>, Vec<String>), ApiError> {
        let state = lock(&self.inner).store.state()?;
        if !state.projects.iter().any(|p| &p.id == project) {
            return Err(not_found(format!("企画 {project}")));
        }
        let now = self.clock.now();
        let tracks = || {
            state
                .tracks
                .iter()
                .filter(|t| &t.project == project && t.archived_at.is_none())
        };
        let works = super::tracks::WorkIndex::of(&state.works);
        let mut targets: Vec<Target> = tracks()
            .filter(|track| track.column == Column::Idea)
            .filter(|track| {
                !super::tracks::card_idea(track, &works, now)
                    .is_some_and(|idea| idea.held_until.is_some())
            })
            .filter_map(|track| target(track, &state))
            .collect();
        targets.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
        let others = tracks()
            .filter_map(|track| {
                let column = match track.column {
                    Column::Todo => "Todo",
                    Column::InProgress => "作業中",
                    Column::Preview => "確認待ち",
                    Column::Idea | Column::Done => return None,
                };
                let number = linked_issues(track).first().map(|i| i.number().0);
                Some(format!("{}（{column}）", numbered(number, &track.title)))
            })
            .collect();
        Ok((targets, others))
    }

    /// 裏で進む本体。途中で止まった理由を `Err` で返す（付いた判定は残っている）。
    fn judge_ideas(
        &self,
        project: &ProjectId,
        targets: Vec<Target>,
        others: &[String],
    ) -> Result<(), String> {
        let judging = self.idea_judging.get().ok_or("判定役がない")?;
        // もう付いている答え。Issue に書いたコメントと同じ文で持つ。
        let answered: HashMap<TrackId, String> = lock(&self.idea_judgments)
            .kept
            .judgments
            .iter()
            .filter_map(|r| {
                let answer = r.answer.as_ref()?;
                let asked = r.judgment.asked().unwrap_or_default();
                Some((r.track.clone(), answer_comment(asked, &answer.text)))
            })
            .collect();
        let titles: Vec<(TrackId, String)> = targets
            .iter()
            .map(|t| {
                let number = Some(t.issue.number().0);
                (t.track.clone(), numbered(number, &t.title))
            })
            .collect();
        let materials = self.idea_materials(judging, &targets)?;
        let mut unread = 0;
        let mut ready = Vec::new();
        let mut same = Vec::new();
        for target in targets {
            let read: Vec<&IdeaMaterial> = target
                .issues
                .iter()
                .filter_map(|item| materials.get(item))
                .collect();
            if read.len() < target.issues.len() {
                unread += 1;
                continue;
            }
            let fingerprint = fingerprint(&target.title, &read, true);
            let base = self::fingerprint(&target.title, &read, false);
            // 前に読んだ利用者の答えが範囲の外に押し出されたかもしれないときは、コメントの違いだけでは読み
            // 直さない（答えのない材料で、同じことを聞き直さない）。まだ読んでいない答えがあれば、いつも読み直す。
            let answer = answered.get(&target.track);
            let crowded = read.iter().any(|material| material.crowded);
            let known = answer.is_none()
                && lock(&self.idea_judgments)
                    .record(&target.track)
                    .is_some_and(|r| r.fingerprint == fingerprint || (crowded && r.base == base));
            if known {
                same.push(target);
            } else {
                let idea = to_judge(&target, &read, answer);
                ready.push(Ready {
                    answered: answer.is_some(),
                    target,
                    idea,
                    fingerprint,
                    base,
                });
            }
        }
        self.mark_unchanged(&same).map_err(|e| e.message)?;
        self.update_judge_run(project, |run| {
            run.total = count(ready.len());
            run.unchanged = count(same.len());
        });

        let mut done = 0;
        let mut failure: Option<String> = None;
        let mut failed_last = false;
        for batch in ready.chunks(BATCH) {
            if self.draining() || self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(
                    "版の切り替えの準備に入ったので止めた。切り替えのあとに続きを読める".into(),
                );
            }
            let here: HashSet<&TrackId> = batch.iter().map(|r| &r.target.track).collect();
            let around: Vec<String> = others
                .iter()
                .cloned()
                .chain(
                    titles
                        .iter()
                        .filter(|(track, _)| !here.contains(track))
                        .map(|(_, title)| format!("{title}（Idea）")),
                )
                .take(OTHERS)
                .collect();
            let judged = self.judge_batch(judging, project, batch, &around)?;
            done += judged.judged;
            let failed = judged.failure.is_some();
            failure = judged.failure.or(failure);
            if failed && failed_last {
                break;
            }
            failed_last = failed;
        }
        let mut left = Vec::new();
        if unread > 0 {
            left.push(format!("{unread} 件は Issue を読めなかった"));
        }
        let missed = ready.len() - done;
        if missed > 0 {
            let why = failure.map_or(String::new(), |reason| format!("（{reason}）"));
            left.push(format!("{missed} 件は答えが返らなかった{why}"));
        }
        if left.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{}。もう一度押すと、残りだけを読む",
                left.join("、")
            ))
        }
    }

    /// 1回分を判定して残す。判定役の失敗は [`Judged::failure`] に入れ、残せない失敗だけを `Err` にする。
    fn judge_batch(
        &self,
        judging: &IdeaJudging,
        project: &ProjectId,
        batch: &[Ready],
        others: &[String],
    ) -> Result<Judged, String> {
        let ideas: Vec<IdeaToJudge> = batch
            .iter()
            .enumerate()
            .map(|(n, ready)| IdeaToJudge {
                reference: reference(n),
                ..ready.idea.clone()
            })
            .collect();
        let reply = judging.judge.judge(&ideas, others);
        let at = self.clock.now();
        let mut judged = Vec::new();
        if let Ok(found) = &reply.judged {
            for (n, ready) in batch.iter().enumerate() {
                // 渡していない参照への答えは、ここで捨てる。同じ参照が2つあれば先のもの。
                let Some(answer) = found.iter().find(|j| j.reference == reference(n)) else {
                    continue;
                };
                judged.push(Record {
                    track: ready.target.track.clone(),
                    judgment: IdeaJudgment {
                        verdict: answer.verdict,
                        reason: plain(&answer.reason),
                        question: answer.question.as_deref().map(plain),
                        options: answer.options.iter().map(|o| plain(o)).collect(),
                        at,
                        model: reply.model.clone(),
                        confidence: answer.confidence.filter(|c| *c <= 100),
                    },
                    fingerprint: ready.fingerprint.clone(),
                    base: ready.base.clone(),
                    title: ready.target.title.clone(),
                    issue_updated_at: ready.target.issue_updated_at,
                    answer: None,
                });
            }
        }
        let count_judged = judged.len();
        let cost = reply.usage.map(|usage| JudgeCost {
            at,
            project: project.clone(),
            model: reply.model,
            usage,
        });
        let uncosted = u32::from(cost.is_none());
        let spent = cost.as_ref().map_or(0, |c| micro_usd(c.usage.cost_usd));
        {
            let mut judgments = lock(&self.idea_judgments);
            let mut next = judgments.kept.clone();
            next.costs.extend(cost);
            // 判定を始めたあとに付いた答えは、この判定が読んでいない。前の問いと答えを残し、次に読み直す。
            let late: HashSet<TrackId> = batch
                .iter()
                .filter(|ready| !ready.answered)
                .filter_map(|ready| judgments.record(&ready.target.track))
                .filter(|record| record.answer.is_some())
                .map(|record| record.track.clone())
                .collect();
            judged.retain(|record| !late.contains(&record.track));
            let replaced: HashSet<&TrackId> = judged.iter().map(|r| &r.track).collect();
            next.judgments.retain(|r| !replaced.contains(&r.track));
            next.judgments.extend(judged);
            judgments.save(next).map_err(|error| error.message)?;
        }
        self.update_judge_run(project, |run| {
            run.done = run.done.saturating_add(count(count_judged));
            run.cost_micro_usd = run.cost_micro_usd.saturating_add(spent);
            run.uncosted = run.uncosted.saturating_add(uncosted);
        });
        Ok(Judged {
            judged: count_judged,
            failure: reply.judged.err().map(|error| error.to_string()),
        })
    }

    /// つないだ Issue の材料。リポジトリごとにまとめて読む。
    fn idea_materials(
        &self,
        judging: &IdeaJudging,
        targets: &[Target],
    ) -> Result<HashMap<GitHubItem, IdeaMaterial>, String> {
        let mut wanted: BTreeMap<(&str, &str), Vec<&GitHubItem>> = BTreeMap::new();
        for item in targets.iter().flat_map(|t| &t.issues) {
            let repo = item.repo();
            let items = wanted
                .entry((repo.owner.as_str(), repo.name.as_str()))
                .or_default();
            if !items.contains(&item) {
                items.push(item);
            }
        }
        let mut found = HashMap::new();
        for items in wanted.values() {
            let numbers: Vec<u32> = items.iter().map(|item| item.number().0).collect();
            let mut read = judging
                .materials
                .idea_materials(items[0].repo(), &numbers)
                .map_err(|error| format!("Issue を読めない：{}", error.message()))?;
            for item in items {
                if let Some(material) = read.remove(&item.number().0) {
                    found.insert((*item).clone(), material);
                }
            }
        }
        Ok(found)
    }

    /// 中身が前の判定と同じだった Idea の「動いた」の印を消す。
    fn mark_unchanged(&self, same: &[Target]) -> Result<(), ApiError> {
        let mut judgments = lock(&self.idea_judgments);
        let mut next = judgments.kept.clone();
        let mut changed = false;
        for target in same {
            if let Some(record) = next.judgments.iter_mut().find(|r| r.track == target.track)
                && record.issue_updated_at != target.issue_updated_at
            {
                record.issue_updated_at = target.issue_updated_at;
                changed = true;
            }
        }
        if changed {
            judgments.save(next)
        } else {
            Ok(())
        }
    }

    fn update_judge_run(&self, project: &ProjectId, change: impl FnOnce(&mut IdeaJudgmentRun)) {
        if let Some(run) = lock(&self.idea_judgments).runs.get_mut(project) {
            change(run);
        }
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn reference(n: usize) -> String {
    format!("i{}", n + 1)
}

fn numbered(number: Option<u32>, title: &str) -> String {
    match number {
        Some(number) => format!("#{number} {title}"),
        None => title.to_string(),
    }
}

fn linked_issues(track: &Track) -> Vec<GitHubItem> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

/// 判定の対象の形にする。Issue のない Track は読むものがないので `None`。
fn target(track: &Track, state: &StoredState) -> Option<Target> {
    let issues = linked_issues(track);
    let issue = issues.first()?.clone();
    let works: Vec<_> = state
        .works
        .iter()
        .filter(|w| {
            w.work.project == track.project
                && issues.contains(&GitHubItem::new(w.work.repo.clone(), w.work.issue))
        })
        .collect();
    let mut labels: Vec<String> = Vec::new();
    for tag in works.iter().flat_map(|w| &w.tags) {
        if !labels.contains(&tag.0) {
            labels.push(tag.0.clone());
        }
    }
    let issue_updated_at = works.iter().filter_map(|w| w.updated_at).max();
    Some(Target {
        sort_key: super::tracks::sort_key(
            track,
            false,
            issue_updated_at.map_or(track.updated_at, |at| at.max(track.updated_at)),
        ),
        track: track.id.clone(),
        title: track.title.clone(),
        issue,
        issues,
        labels,
        issue_updated_at,
    })
}

/// 判定していない Idea を、提案に出すときの番号・題・並び。Issue のない Track は `None`。
pub(super) fn idea_heading(track: &Track, state: &StoredState) -> Option<(u32, String, String)> {
    target(track, state).map(|t| (t.issue.number().0, t.title, t.sort_key))
}

/// 題と材料の全部（切る前）の指紋。ラベルは判定に効きにくいので入れない。`comments` が偽なら、コメントも
/// 入れない。
fn fingerprint(title: &str, materials: &[&IdeaMaterial], comments: bool) -> String {
    let parts: Vec<_> = materials
        .iter()
        .map(|m| (&m.body, comments.then_some(&m.comments), &m.merged_prs))
        .collect();
    let text = serde_json::to_string(&(title, parts)).unwrap_or_default();
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 判定役に渡す形にする。コメントは元の順のまま新しい方から [`COMMENTS`] 件で、要相談への答えはその外に
/// あっても新しい [`ANSWERS`] 件まで渡す（答えを忘れて、同じことを聞き直さない）。`answer` は、まだ読んで
/// いない利用者の答え（[`answer_comment`] の文）で、材料に見えなければ（外の人のコメントに押し出された、
/// GitHub からまだ返らない）最後に足す。
fn to_judge(target: &Target, materials: &[&IdeaMaterial], answer: Option<&String>) -> IdeaToJudge {
    let bodies: Vec<&str> = materials.iter().map(|m| m.body.trim()).collect();
    let mut comments: Vec<&String> = materials.iter().flat_map(|m| &m.comments).collect();
    if let Some(answer) = answer {
        // GitHub は改行を CRLF で返すことがある。
        let same = |c: &&String| c.replace("\r\n", "\n").trim() == answer.trim();
        if !comments.iter().any(same) {
            comments.push(answer);
        }
    }
    let is_answer = |comment: &str| comment.starts_with(ANSWER_HEAD);
    let recent = comments.split_off(comments.len().saturating_sub(COMMENTS));
    comments.retain(|c| is_answer(c));
    comments.drain(..comments.len().saturating_sub(ANSWERS));
    comments.extend(recent);
    IdeaToJudge {
        reference: String::new(),
        number: Some(target.issue.number().0),
        title: target.title.clone(),
        labels: target.labels.clone(),
        body: cut(&bodies.join("\n\n"), BODY_CHARS),
        comments: comments
            .iter()
            .map(|c| {
                let max = if is_answer(c) {
                    ANSWER_CHARS
                } else {
                    COMMENT_CHARS
                };
                cut(c.trim(), max)
            })
            .collect(),
        merged_prs: materials
            .iter()
            .flat_map(|m| &m.merged_prs)
            .map(|(number, title)| format!("#{number} {title}"))
            .collect(),
    }
}

/// AI の書いた文を1行にし、公開のコメントに載っても、人への呼びかけ（`@名前`）が通知にならず、文字に隠した
/// リンクや画像（HTML のものも）にならないようにする。
fn plain(text: &str) -> String {
    text.replace('@', "＠")
        .replace('<', "＜")
        .replace(['\n', '\r'], " ")
        .replace("](", "] (")
        .replace("][", "] [")
}

/// 答えのコメント。問いは受けたときに [`plain`] を通してある。
fn answer_comment(question: &str, answer: &str) -> String {
    format!("{ANSWER_HEAD}\n\n> {question}\n\n{answer}")
}

fn cut(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn material(body: &str) -> IdeaMaterial {
        IdeaMaterial {
            body: body.into(),
            ..IdeaMaterial::default()
        }
    }

    #[test]
    fn the_fingerprint_changes_with_the_title_body_comments_and_merged_prs() {
        let print = |title: &str, material: &IdeaMaterial| fingerprint(title, &[material], true);
        let base = material("本文");
        let same = print("題", &base);
        assert_eq!(same, print("題", &base.clone()));
        assert_eq!(same.len(), 64);
        let mut commented = base.clone();
        commented.comments.push("決めた".into());
        let mut merged = base.clone();
        merged.merged_prs.push((3, "直した".into()));
        for other in [
            print("別の題", &base),
            print("題", &material("別の本文")),
            print("題", &commented),
            print("題", &merged),
        ] {
            assert_ne!(same, other);
        }
        // コメントを除いた指紋は、コメントだけの違いでは変わらない。
        let bare = |material: &IdeaMaterial| fingerprint("題", &[material], false);
        assert_eq!(bare(&base), bare(&commented));
        assert_ne!(bare(&base), bare(&merged));
    }

    #[test]
    fn text_from_the_judge_calls_no_one_and_hides_no_link() {
        assert_eq!(
            plain("@someone に\n[聞く](https://example.com)？ ![絵][1] <a href=\"x\">"),
            "＠someone に [聞く] (https://example.com)？ ![絵] [1] ＜a href=\"x\">"
        );
    }

    #[test]
    fn a_broken_file_is_kept_and_nothing_is_written_over_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDEA_JUDGMENTS_FILE);
        for text in ["壊れた", r#"{"version": 99}"#] {
            std::fs::write(&path, text).unwrap();
            let mut judgments = IdeaJudgments::open(path.clone());
            assert!(judgments.save(File::default()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn costs_are_kept_across_restarts_and_read_by_period() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDEA_JUDGMENTS_FILE);
        let at = |secs: i64| Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap();
        let cost = |secs: i64| JudgeCost {
            at: at(secs),
            project: ProjectId("p".into()),
            model: None,
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
                cost_usd: 0.5,
            },
        };
        let mut judgments = IdeaJudgments::open(path.clone());
        let next = File {
            costs: vec![cost(0), cost(10), cost(20)],
            ..File::default()
        };
        judgments.save(next).unwrap();
        let again = IdeaJudgments::open(path);
        assert_eq!(again.costs(at(0), at(20)), [cost(0), cost(10)]);
    }
}
