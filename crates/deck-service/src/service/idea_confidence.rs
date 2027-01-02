//! Idea の一括の判定の確度による振り分け（#203）。企画ごとのしきい値（[`deck_api::IdeaConfidenceSetting`]）と
//! 比べて、確度が届いた Idea には「精査済み」の印（[`CardIdea::vetted`]）を付け、届かない Idea は提案
//! （[`AttentionItem::suggestion`]）を付けた判断待ちにする。
//!
//! **確度は目安で、権限の境界ではない。** AI の自己申告で、確かめた値ではない。自動で進むのは精査済みの印
//! までで、採用（Idea から Todo へ）・作業の開始・承認・予算の判断には使わない。この印を読んで何かを
//! 実行する処理を足すときは、確度ではなく利用者の判断を根拠にする。
//!
//! - **自動で進めない：** しきい値を保存していない企画、確度のない判定、要相談、判定のあとで題や Issue が
//!   動いた Idea、利用者が決めた Idea（採用・保留・見送り、前の提案への答え）、外の人の Issue。
//! - **精査済みの印は保存しない。** 看板を作るたびに、判定としきい値から計算する。
//! - **提案は作業もセッションも付けない。** 付けないと、開いた判断待ちの企画ごとの上限（10件で自動の開始が
//!   止まる）の数に入らない。代わりに、開いておく提案は企画ごとに [`SUGGESTION_CAP`] 件までにする。
//! - **置き場：** `<data_dir>/idea-confidence.json`。しきい値と、提案への利用者の答え。

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use deck_api::*;
use deck_store::StoredState;
use serde::{Deserialize, Serialize};

use super::attention_stale::unneeded;
use super::dot_writes::same_repo;
use super::idea_judgments::IdeaStanding;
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
    /// 答えたときの判定の指紋。中身が変われば、精査済みの印は外れる。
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

pub(super) struct IdeaConfidence {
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
        Self { path, kept, broken }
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

/// 精査済みの印を付けるか。確度がないときと、読めないときは付けない。
fn is_vetted(file: &File, project: &ProjectId, standing: &IdeaStanding) -> bool {
    if standing.moved || standing.answered || recommendation(standing.verdict).is_none() {
        return false;
    }
    if let Some(decision) = file.decisions.get(&standing.track.0) {
        return decision.approved && decision.fingerprint == standing.fingerprint;
    }
    match (file.thresholds.get(&project.0), standing.confidence) {
        (Some(threshold), Some(confidence)) => confidence >= *threshold,
        _ => false,
    }
}

/// 今この Idea に積む提案。積まないなら `None`。
fn wanted_suggestion(
    file: &File,
    project: &ProjectId,
    standing: &IdeaStanding,
) -> Option<(IdeaSuggestion, u8)> {
    let threshold = *file.thresholds.get(&project.0)?;
    let confidence = standing.confidence.filter(|c| *c < threshold)?;
    if standing.moved || standing.answered || file.decisions.contains_key(&standing.track.0) {
        return None;
    }
    Some((
        IdeaSuggestion {
            track: standing.track.clone(),
            confidence,
            recommend: recommendation(standing.verdict)?,
            // 判断待ちを出すときの伏字は根拠の欄を見ないので、残す前に伏せる。
            rationale_markdown: crate::redact::redacted(&standing.reason),
        },
        threshold,
    ))
}

fn suggestion_item(
    id: AttentionId,
    suggestion: IdeaSuggestion,
    threshold: u8,
    standing: &IdeaStanding,
    replaces: Option<AttentionId>,
    now: Timestamp,
) -> AttentionItem {
    AttentionItem {
        id,
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "Idea #{} {}：判定の確度は {}%（企画のしきい値は {threshold}%）です。精査済みにしますか。\
             採用はしません。",
            standing.number, standing.title, suggestion.confidence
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
        let standings = self.idea_standings(state);
        let confidence = lock(&self.idea_confidence);
        standings
            .iter()
            .filter(|standing| {
                state.tracks.iter().any(|track| {
                    track.id == standing.track
                        && undecided(state, track)
                        && is_vetted(&confidence.kept, &track.project, standing)
                })
            })
            .map(|standing| standing.track.clone())
            .collect()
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
        let standings = self.idea_standings(&state);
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
        for standing in &standings {
            let Some(track) = tracks().find(|t| t.id == standing.track) else {
                continue;
            };
            if !undecided(&state, track) {
                continue;
            }
            let Some((suggestion, threshold)) = wanted_suggestion(&file, project, standing) else {
                continue;
            };
            let old = open
                .iter()
                .find(|item| item.suggestion.as_ref().map(|s| &s.track) == Some(&track.id));
            match old {
                Some(item) if item.suggestion.as_ref() == Some(&suggestion) => {
                    kept.insert(item.id.clone());
                }
                _ => waiting.push((suggestion, threshold, standing, old.map(|i| i.id.clone()))),
            }
        }

        let mut events: Vec<DeckEvent> = open
            .iter()
            .filter(|item| !kept.contains(&item.id))
            .map(|item| unneeded(&item.id, "判定かしきい値が変わった", now))
            .collect();
        // 出し直すものを先にして、空いた分を看板の順に積む。
        waiting.sort_by_key(|(_, _, standing, old)| (old.is_none(), standing.sort_key.clone()));
        let room = SUGGESTION_CAP.saturating_sub(kept.len());
        for (suggestion, threshold, standing, replaces) in waiting.into_iter().take(room) {
            let mut at = now.unix_secs();
            let id = loop {
                let id = AttentionId(format!("{SUGGESTION_PREFIX}{}:{at}", standing.track.0));
                if inner.store.attention(&id).is_err() {
                    break id;
                }
                at += 1;
            };
            events.push(DeckEvent::AttentionOpened(suggestion_item(
                id, suggestion, threshold, standing, replaces, now,
            )));
        }
        // 精査済みの印は出来事で届かないので、企画の Track を1つ記録し直して、画面に看板を取り直させる。
        if let Some(track) = tracks().find(|t| standings.iter().any(|s| s.track == t.id)) {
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
        let fingerprint = self.idea_fingerprint(&suggestion.track).unwrap_or_default();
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
