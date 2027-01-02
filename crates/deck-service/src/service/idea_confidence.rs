//! Idea の確度による振り分け（#203）。企画ごとのしきい値（[`deck_api::IdeaConfidenceSetting`]）と
//! 比べて、確度が届いた Idea には「精査済み」の印（[`CardIdea::vetted`]）を付け、届かない Idea は提案
//! （[`AttentionItem::suggestion`]）を付けた判断待ちにする。
//!
//! **確度は目安で、権限の境界ではない。** AI の自己申告で、確かめた値ではない。自動で進むのは精査済みの印
//! までで、採用（Idea から Todo へ）・作業の開始・承認・予算の判断には使わない。この印を読んで何かを
//! 実行する処理を足すときは、確度ではなく利用者の判断を根拠にする。
//!
//! - **材料は Idea ごとに1つ：** いちばん新しい精査（Issue のコメント）に確度があればその精査、なければ
//!   一括の判定。2つの確度は比べも混ぜもしない。提案も1つの材料から作るので、二重に積まない。
//! - **自動で進めない：** しきい値を保存していない企画、確度のない材料、答えていない要相談、判定のあとで
//!   題や Issue が動いた Idea（一括の判定だけ）、利用者が決めた Idea（採用・保留・見送り、前の提案への
//!   答え）、外の人の Issue。
//! - **精査済みの印は保存しない。** 看板を作るたびに、材料としきい値から計算する。
//! - **提案は作業もセッションも付けない。** 付けないと、開いた判断待ちの企画ごとの上限（10件で自動の開始が
//!   止まる）の数に入らない。代わりに、開いておく提案は企画ごとに [`SUGGESTION_CAP`] 件までにする。
//! - **置き場：** `<data_dir>/idea-confidence.json`。しきい値と、提案への利用者の答え。

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use deck_api::*;
use deck_store::StoredState;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::attention_stale::unneeded;
use super::dot_writes::same_repo;
use super::idea_judgments::{IdeaStanding, idea_heading};
use super::tracks::{WorkIndex, newest_review};
use super::{Inner, Service, internal, invalid, lock, not_found};

/// 保存するファイルの名前（データのフォルダの中）。
pub(super) const IDEA_CONFIDENCE_FILE: &str = "idea-confidence.json";

const FILE_VERSION: u32 = 1;
/// 企画ごとに、開いておく提案の数の上限。あふれた分は、提案に答えるか、次に判定したときに積む。
const SUGGESTION_CAP: usize = 5;
/// 提案の判断待ちの ID の頭。
const SUGGESTION_PREFIX: &str = "idea-suggestion:";
/// 提案の選択肢。採用は入れない。
const OPTIONS: [&str; 2] = ["精査済みにする", "精査済みにしない"];

/// 提案への利用者の答え。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Decision {
    /// 「精査済みにする」を選んだ。
    approved: bool,
    /// 答えたときの材料（判定か精査）の指紋。中身が変われば、精査済みの印は外れる。
    fingerprint: String,
}

/// ファイルの形。項目を足すだけなら、前の版が読めるよう版は上げない。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    thresholds: BTreeMap<String, u8>,
    /// Track の ID ごと。
    #[serde(default)]
    decisions: BTreeMap<String, Decision>,
}

/// Track ごとの、確度のある精査の指紋。
type Reviews = BTreeMap<String, String>;

pub(super) struct IdeaConfidence {
    /// 企画ごとの、前に振り分けたときの精査。覚えるだけで保存しない（起動のあとに1回そろえ直す）。
    sorted_reviews: BTreeMap<String, Reviews>,
    path: PathBuf,
    kept: File,
    /// 読めなかった理由。あれば書き込みを断り、何も自動で進めない。
    broken: Option<String>,
}

impl IdeaConfidence {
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
                "deck-service: 確度のしきい値（{}）を読めない: {reason}",
                path.display()
            );
        }
        Self {
            sorted_reviews: BTreeMap::new(),
            path,
            kept,
            broken,
        }
    }

    fn readable(&self) -> Result<(), ApiError> {
        match &self.broken {
            Some(reason) => Err(internal(format!(
                "確度のしきい値のファイルを読めない: {reason}"
            ))),
            None => Ok(()),
        }
    }

    /// 一時ファイルに書いてから置き換える。書けたら覚えも替える。
    fn save(&mut self, mut next: File) -> Result<(), ApiError> {
        self.readable()?;
        next.version = FILE_VERSION;
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string(&next)?)?;
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|error| internal(format!("確度のしきい値を残せない: {error}")))?;
        self.kept = next;
        Ok(())
    }
}

/// 利用者がまだ決めていない Idea で、つないだ Issue が外の人のものでないか。取り込んでいない Issue は、
/// だれが書いたか分からないので対象にしない。
pub(super) fn undecided(state: &StoredState, track: &Track) -> bool {
    if track.column != Column::Idea || track.archived_at.is_some() {
        return false;
    }
    track.links.iter().all(|link| {
        let TrackItem::Issue(item) = &link.item else {
            return true;
        };
        let works: Vec<&WorkSummary> = state
            .works
            .iter()
            .filter(|w| {
                w.work.project == track.project
                    && w.work.issue == item.number()
                    && same_repo(&w.work.repo, item.repo())
            })
            .collect();
        !works.is_empty()
            && works.iter().all(|w| {
                w.outside_author.is_none()
                    && !super::tracks::declined(w)
                    // 期限を過ぎた保留も、利用者が一度決めたものとする。
                    && w.triage.as_ref().is_none_or(|triage| triage.hold.is_none())
            })
    })
}

fn recommendation(verdict: IdeaVerdict) -> Option<IdeaRecommendation> {
    match verdict {
        IdeaVerdict::Adopt => Some(IdeaRecommendation::Adopt),
        IdeaVerdict::Later => Some(IdeaRecommendation::Hold),
        IdeaVerdict::Decline => Some(IdeaRecommendation::Decline),
        // 要相談は、問いに利用者が答える（`idea_judgments.rs`）。提案は重ねない。
        IdeaVerdict::Ask => None,
    }
}

/// 1つの Idea を振り分ける材料。
struct Basis {
    track: TrackId,
    number: u32,
    title: String,
    sort_key: String,
    /// 精査なら真、一括の判定なら偽。
    reviewed: bool,
    /// 要相談には勧めがない。
    recommend: Option<IdeaRecommendation>,
    confidence: Option<u8>,
    rationale: String,
    fingerprint: String,
    /// 今は自動で進めず、提案も積まない。
    waiting: bool,
}

fn judged_basis(standing: &IdeaStanding) -> Basis {
    let recommend = recommendation(standing.verdict);
    Basis {
        track: standing.track.clone(),
        number: standing.number,
        title: standing.title.clone(),
        sort_key: standing.sort_key.clone(),
        reviewed: false,
        recommend,
        confidence: standing.confidence,
        rationale: standing.reason.clone(),
        fingerprint: standing.fingerprint.clone(),
        waiting: standing.moved || standing.answered || recommend.is_none(),
    }
}

/// 確度のある精査が材料なら、それを返す。確度のない精査は材料にしない。
fn reviewed_basis(
    track: &Track,
    state: &StoredState,
    works: &WorkIndex<'_>,
    standing: Option<&IdeaStanding>,
) -> Option<Basis> {
    let review = newest_review(track, works)?;
    let confidence = review.confidence.filter(|c| *c <= 100)?;
    let (number, title, sort_key) = idea_heading(track, state)?;
    let material = serde_json::to_string(&(
        &review.url,
        review.recommend,
        confidence,
        &review.text_markdown,
    ))
    .unwrap_or_default();
    Some(Basis {
        track: track.id.clone(),
        number,
        title,
        sort_key,
        reviewed: true,
        recommend: Some(review.recommend),
        confidence: Some(confidence),
        rationale: review.text_markdown.clone(),
        fingerprint: Sha256::digest(material.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        // 要相談の問いが開いている間は、重ねて聞かない。
        waiting: standing.is_some_and(|s| s.verdict == IdeaVerdict::Ask && !s.answered),
    })
}

/// 精査済みの印を付けるか。確度がないときと、読めないときは付けない。
fn is_vetted(file: &File, project: &ProjectId, basis: &Basis) -> bool {
    if basis.waiting {
        return false;
    }
    if let Some(decision) = file.decisions.get(&basis.track.0) {
        return decision.approved && decision.fingerprint == basis.fingerprint;
    }
    match (file.thresholds.get(&project.0), basis.confidence) {
        (Some(threshold), Some(confidence)) => confidence >= *threshold,
        _ => false,
    }
}

/// 今この Idea に積む提案。積まないなら `None`。
fn wanted_suggestion(
    file: &File,
    project: &ProjectId,
    basis: &Basis,
) -> Option<(IdeaSuggestion, u8)> {
    let threshold = *file.thresholds.get(&project.0)?;
    let confidence = basis.confidence.filter(|c| *c < threshold)?;
    if basis.waiting || file.decisions.contains_key(&basis.track.0) {
        return None;
    }
    Some((
        IdeaSuggestion {
            track: basis.track.clone(),
            confidence,
            recommend: basis.recommend?,
            // 判断待ちを出すときの伏字は根拠の欄を見ないので、残す前に伏せる。
            rationale_markdown: crate::redact::redacted(&basis.rationale),
        },
        threshold,
    ))
}

fn suggestion_item(
    id: AttentionId,
    suggestion: IdeaSuggestion,
    threshold: u8,
    basis: &Basis,
    replaces: Option<AttentionId>,
    now: Timestamp,
) -> AttentionItem {
    AttentionItem {
        id,
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "Idea #{} {}：{}の確度は {}%（企画のしきい値は {threshold}%）です。精査済みにしますか。\
             採用はしません。",
            basis.number,
            basis.title,
            if basis.reviewed { "精査" } else { "判定" },
            suggestion.confidence
        ),
        options: OPTIONS.map(String::from).to_vec(),
        multi_select: false,
        recommended: None,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: None,
        replaces,
        resolution: None,
        risk: None,
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: Some(suggestion),
    }
}

impl Service {
    /// 保存してあるしきい値（`GET /v2/idea-confidence-settings`）。
    pub fn idea_confidence_settings(&self) -> Result<IdeaConfidenceSettingList, ApiError> {
        let confidence = lock(&self.idea_confidence);
        confidence.readable()?;
        let settings = confidence
            .kept
            .thresholds
            .iter()
            .map(|(project, threshold)| IdeaConfidenceSetting {
                project: ProjectId(project.clone()),
                threshold: Some(*threshold),
            })
            .collect();
        Ok(IdeaConfidenceSettingList { settings })
    }

    /// 企画のしきい値を保存する（`POST /v2/idea-confidence-settings`）。省くと外す。
    pub fn set_idea_confidence_setting(
        &self,
        request: &SetIdeaConfidenceSettingRequest,
    ) -> Result<IdeaConfidenceSetting, ApiError> {
        if request.threshold.is_some_and(|t| t > 100) {
            return Err(invalid("しきい値は 0〜100 にする"));
        }
        let print = Self::fingerprint(IdeaRoute::SetIdeaConfidenceSetting, "", &request);
        let (setting, duplicate) = self.once(&request.idempotency_key, print, || {
            let state = lock(&self.inner).store.state()?;
            let project = &request.project;
            if !state.projects.iter().any(|p| &p.id == project) {
                return Err(not_found(format!("企画 {project}")));
            }
            let mut confidence = lock(&self.idea_confidence);
            let mut next = confidence.kept.clone();
            match request.threshold {
                Some(threshold) => next.thresholds.insert(project.0.clone(), threshold),
                None => next.thresholds.remove(&project.0),
            };
            confidence.save(next)?;
            Ok((
                IdeaConfidenceSetting {
                    project: project.clone(),
                    threshold: request.threshold,
                },
                Vec::new(),
            ))
        })?;
        if !duplicate {
            self.sort_ideas_by_confidence(&setting.project);
        }
        Ok(setting)
    }

    /// 看板で精査済みの印を付ける Track。
    pub(super) fn vetted_ideas(&self, state: &StoredState) -> HashSet<TrackId> {
        let bases = self.idea_bases(state);
        let confidence = lock(&self.idea_confidence);
        state
            .tracks
            .iter()
            .filter(|track| {
                bases.iter().any(|basis| {
                    basis.track == track.id
                        && undecided(state, track)
                        && is_vetted(&confidence.kept, &track.project, basis)
                })
            })
            .map(|track| track.id.clone())
            .collect()
    }

    /// Idea の列の Track ごとの材料。確度のある精査を、一括の判定より先にする。
    fn idea_bases(&self, state: &StoredState) -> Vec<Basis> {
        let standings = self.idea_standings(state);
        let works = WorkIndex::of(&state.works);
        state
            .tracks
            .iter()
            .filter(|track| track.column == Column::Idea && track.archived_at.is_none())
            .filter_map(|track| {
                let standing = standings.iter().find(|s| s.track == track.id);
                reviewed_basis(track, state, &works, standing)
                    .or_else(|| standing.map(judged_basis))
            })
            .collect()
    }

    /// 作業を取り直したあとに、確度のある精査が変わった企画の提案をそろえる。同じ精査を読み直しただけ
    /// なら何もしない。
    pub(super) fn sort_ideas_by_new_reviews(&self) {
        if lock(&self.idea_confidence).kept.thresholds.is_empty() {
            return;
        }
        let mut inner = lock(&self.inner);
        let Ok(state) = inner.store.state() else {
            return;
        };
        let bases = self.idea_bases(&state);
        let changed: Vec<(ProjectId, Reviews)> = {
            let confidence = lock(&self.idea_confidence);
            confidence
                .kept
                .thresholds
                .keys()
                .filter_map(|project| {
                    let reviews: Reviews = state
                        .tracks
                        .iter()
                        .filter(|t| &t.project.0 == project && undecided(&state, t))
                        .filter_map(|t| {
                            let basis = bases.iter().find(|b| b.track == t.id && b.reviewed)?;
                            Some((t.id.0.clone(), basis.fingerprint.clone()))
                        })
                        .collect();
                    let sorted = confidence.sorted_reviews.get(project);
                    (sorted.cloned().unwrap_or_default() != reviews)
                        .then(|| (ProjectId(project.clone()), reviews))
                })
                .collect()
        };
        for (project, reviews) in changed {
            match self.sort_ideas_locked(&mut inner, &project) {
                Ok(()) => {
                    lock(&self.idea_confidence)
                        .sorted_reviews
                        .insert(project.0, reviews);
                }
                Err(error) => eprintln!(
                    "deck-service: 精査の確度の提案をそろえられない: {}",
                    error.message
                ),
            }
        }
    }

    /// 判定やしきい値が変わったあとに、企画の提案をそろえて、看板を取り直させる。失敗は記録だけにする
    /// （自動で進めない側に残り、次に判定したときにそろえ直す）。
    pub(super) fn sort_ideas_by_confidence(&self, project: &ProjectId) {
        let mut inner = lock(&self.inner);
        if let Err(error) = self.sort_ideas_locked(&mut inner, project) {
            eprintln!(
                "deck-service: 確度の提案をそろえられない: {}",
                error.message
            );
        }
    }

    /// 読んでから記録するまで本体のロックを持ち、同じ提案を重ねて積まない。
    fn sort_ideas_locked(&self, inner: &mut Inner, project: &ProjectId) -> Result<(), ApiError> {
        let now = self.clock.now();
        let state = inner.store.state()?;
        let bases = self.idea_bases(&state);
        let file = {
            let confidence = lock(&self.idea_confidence);
            confidence.readable()?;
            confidence.kept.clone()
        };
        let tracks = || state.tracks.iter().filter(|t| &t.project == project);
        let open: Vec<&AttentionItem> = state
            .open_attention
            .iter()
            .filter(|item| {
                item.suggestion
                    .as_ref()
                    .is_some_and(|s| tracks().any(|t| t.id == s.track))
            })
            .collect();

        let mut kept = HashSet::new();
        let mut waiting = Vec::new();
        for basis in &bases {
            let Some(track) = tracks().find(|t| t.id == basis.track) else {
                continue;
            };
            if !undecided(&state, track) {
                continue;
            }
            let Some((suggestion, threshold)) = wanted_suggestion(&file, project, basis) else {
                continue;
            };
            let old = open
                .iter()
                .find(|item| item.suggestion.as_ref().map(|s| &s.track) == Some(&track.id));
            match old {
                Some(item) if item.suggestion.as_ref() == Some(&suggestion) => {
                    kept.insert(item.id.clone());
                }
                _ => waiting.push((suggestion, threshold, basis, old.map(|i| i.id.clone()))),
            }
        }

        let mut events: Vec<DeckEvent> = open
            .iter()
            .filter(|item| !kept.contains(&item.id))
            .map(|item| unneeded(&item.id, "精査・判定かしきい値が変わった", now))
            .collect();
        // 出し直すものを先にして、空いた分を看板の順に積む。
        waiting.sort_by_key(|(_, _, basis, old)| (old.is_none(), basis.sort_key.clone()));
        let room = SUGGESTION_CAP.saturating_sub(kept.len());
        for (suggestion, threshold, basis, replaces) in waiting.into_iter().take(room) {
            let mut at = now.unix_secs();
            let id = loop {
                let id = AttentionId(format!("{SUGGESTION_PREFIX}{}:{at}", basis.track.0));
                if inner.store.attention(&id).is_err() {
                    break id;
                }
                at += 1;
            };
            events.push(DeckEvent::AttentionOpened(suggestion_item(
                id, suggestion, threshold, basis, replaces, now,
            )));
        }
        // 精査済みの印は出来事で届かないので、企画の Track を1つ記録し直して、画面に看板を取り直させる。
        if let Some(track) = tracks().find(|t| bases.iter().any(|b| b.track == t.id)) {
            events.push(DeckEvent::TrackUpdated(track.clone()));
        }
        self.record_all(inner, now, events)?;
        Ok(())
    }

    /// 提案への答えを残す。残せなければ答えを受けない（同じ提案をまた積まないため）。
    pub(super) fn keep_idea_decision(
        &self,
        suggestion: &IdeaSuggestion,
        answer: &AttentionAnswer,
    ) -> Result<(), ApiError> {
        let approved = matches!(answer, AttentionAnswer::Choice(choice) if choice.indexes == [0]);
        let state = lock(&self.inner).store.state()?;
        let fingerprint = self
            .idea_bases(&state)
            .into_iter()
            .find(|basis| basis.track == suggestion.track)
            .map(|basis| basis.fingerprint)
            .unwrap_or_default();
        let mut confidence = lock(&self.idea_confidence);
        let mut next = confidence.kept.clone();
        next.decisions.insert(
            suggestion.track.0.clone(),
            Decision {
                approved,
                fingerprint,
            },
        );
        confidence.save(next)
    }

    /// 提案に答えたあと、空いた分を積む。
    pub(super) fn follow_idea_suggestion(&self, suggestion: &IdeaSuggestion) {
        let project = lock(&self.inner).store.state().ok().and_then(|state| {
            let track = state.tracks.iter().find(|t| t.id == suggestion.track)?;
            Some(track.project.clone())
        });
        if let Some(project) = project {
            self.sort_ideas_by_confidence(&project);
        }
    }
}
