//! 来週の判断に効く材料を、AI が振り返りから根拠つきで選ぶ（#230 の残り、
//! [`deck_api::weekly_review_paths::WEEKLY_PICKS`]）。
//!
//! - 頼まれたときだけ選ぶ。選べた材料はその週の写し（[`super::snapshots`]）に残し、同じ週は写しを返す。
//!   選び直すのは `redo` のときだけ。
//! - AI に渡すのは振り返りの項目の短い参照（`d1` など）・種類・題・短い理由だけ。本文や差分は渡さない。
//! - 答えの根拠の参照が渡した項目にないものは捨て、根拠が1つも残らない材料も捨てる。
//! - claude が使えない・利用の枠が切れた・答えが壊れていたときは、材料なしで理由を返す（写しには残さず、
//!   次に頼んだときにもう一度選ぶ）。振り返り自体は今までどおり返す。
//! - 選ぶ役（[`WeeklyPicker`]）は、データの置き場ごとに差し替えられる（[`Service::set_weekly_picker`]、
//!   試験用）。差し替えていなければ、Sonnet の使い捨ての `claude -p`（[`ClaudeWeeklyPicker`]）。
//!   サービスの依存（`Deps`）に入れるまでのつなぎ。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use deck_agent::{
    AgentError, ClaudeWeeklyPicker, PickedMaterial, ProcessCliLauncher, WeeklyPickItem,
    WeeklyPicker,
};
use deck_api::*;

use super::super::Service;
use super::snapshots;

/// 選ぶのに使うモデル。
const PICK_MODEL: &str = "sonnet";
/// 1つの種類から AI に渡す項目の数の上限。
const ITEMS_PER_KIND: usize = 30;
/// AI に渡す短い理由の長さの上限（文字数）。
const NOTE_CHARS: usize = 120;

/// データの置き場ごとに差し替えた選ぶ役。
static PICKERS: Mutex<Option<HashMap<PathBuf, Arc<dyn WeeklyPicker>>>> = Mutex::new(None);
/// 同時に2つ選ばない（同じ週を2回選ばないように、写しを見てから選ぶまでを1つずつにする）。
static PICKING: Mutex<()> = Mutex::new(());

impl Service {
    /// 来週の材料を選ぶ（`POST /v2/weekly-review/picks`）。答えは振り返り全体で、`picks` に材料が入る。
    pub fn weekly_picks(&self, request: &WeeklyPicksRequest) -> Result<WeeklyReview, ApiError> {
        let _picking = PICKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let query = WeeklyReviewQuery {
            project: request.project.clone(),
            days: request.days,
        };
        let mut review = self.weekly_review(&query)?;
        if review.picks.is_some() && !request.redo {
            return Ok(review);
        }
        let file = self.weekly_reviews_file();
        let (items, evidence) = items_of(&review);
        let at = self.clock.now();
        let picks = if items.is_empty() {
            WeeklyPicks {
                at,
                picks: Vec::new(),
                error: Some("この期間の振り返りに、選ぶもとになる項目がありません".into()),
            }
        } else {
            let picker = file.as_deref().and_then(Path::parent).map(picker_for);
            match picker {
                None => WeeklyPicks {
                    at,
                    picks: Vec::new(),
                    error: Some("データの置き場がないので選べません".into()),
                },
                Some(picker) => match picker.pick(&items) {
                    Ok(found) => WeeklyPicks {
                        at,
                        picks: checked(found, &evidence),
                        error: None,
                    },
                    Err(error) => WeeklyPicks {
                        at,
                        picks: Vec::new(),
                        error: Some(reason(error)),
                    },
                },
            }
        };
        if let (Some(file), None) = (&file, &picks.error) {
            let days = query.days.unwrap_or(WEEKLY_REVIEW_DAYS);
            snapshots::save_picks(file, &snapshots::Snapshot::of(&review, days), picks.clone());
        }
        review.picks = Some(picks);
        Ok(review)
    }

    /// 来週の材料を選ぶ役を差し替える（このサービスのデータの置き場の分だけ）。試験で偽物を使う。
    pub fn set_weekly_picker(&self, picker: Arc<dyn WeeklyPicker>) {
        let Some(dir) = self
            .weekly_reviews_file()
            .and_then(|file| file.parent().map(Path::to_path_buf))
        else {
            return;
        };
        PICKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert_with(HashMap::new)
            .insert(dir, picker);
    }
}

/// データの置き場の選ぶ役。差し替えていなければ本物。
fn picker_for(data_dir: &Path) -> Arc<dyn WeeklyPicker> {
    let set = PICKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|pickers| pickers.get(data_dir).cloned());
    set.unwrap_or_else(|| {
        // 使い捨ての `claude` の作業フォルダ。下書きと同じ置き場の中なので、セッションの一覧に出ない。
        let cwd = data_dir.join("drafts").join("weekly-picks");
        Arc::new(ClaudeWeeklyPicker::new(
            ProcessCliLauncher::default(),
            cwd,
            PICK_MODEL,
        ))
    })
}

fn reason(error: AgentError) -> String {
    let text = match error {
        AgentError::Draft(text) => text,
        other => other.to_string(),
    };
    format!("来週の材料を選べませんでした（{text}）")
}

/// AI に渡す項目と、参照から根拠への対応。
fn items_of(review: &WeeklyReview) -> (Vec<WeeklyPickItem>, HashMap<String, WeeklyEvidence>) {
    let mut items = Vec::new();
    let mut evidence = HashMap::new();
    let mut add = |prefix: &str, n: usize, kind: &str, title: &str, note: String, target| {
        let reference = format!("{prefix}{}", n + 1);
        items.push(WeeklyPickItem {
            reference: reference.clone(),
            kind: kind.to_string(),
            title: title.to_string(),
            note: short(&note),
        });
        evidence.insert(reference, target);
    };
    let decision = |d: &WeeklyDecision| WeeklyEvidence::Decision {
        id: d.id.clone(),
        title: d.title.clone(),
    };
    let track = |t: &WeeklyTrack| WeeklyEvidence::Track {
        id: t.id.clone(),
        project: t.project.clone(),
        title: t.title.clone(),
    };
    for (n, d) in review.decisions.iter().take(ITEMS_PER_KIND).enumerate() {
        let mut note = d.answer.clone().unwrap_or_default();
        if d.by_deck {
            note = format!("Deck が決めた。{note}");
        }
        add("d", n, "決めた判断", &d.title, note, decision(d));
    }
    for (n, d) in review.pending.iter().take(ITEMS_PER_KIND).enumerate() {
        let note = d.kind_label.clone();
        add("p", n, "答えていない判断待ち", &d.title, note, decision(d));
    }
    for (n, t) in review.tracks_done.iter().take(ITEMS_PER_KIND).enumerate() {
        add("t", n, "終わった Track", &t.title, String::new(), track(t));
    }
    for (n, t) in review
        .tracks_stalled
        .iter()
        .take(ITEMS_PER_KIND)
        .enumerate()
    {
        let column = match t.column {
            Column::Preview => "Preview",
            _ => "作業中",
        };
        let note = format!("{column}の列のまま動いていない");
        add("s", n, "止まった Track", &t.title, note, track(t));
    }
    let mut seen = HashSet::new();
    let incidents = review
        .incidents
        .iter()
        .filter(|i| seen.insert((i.repo.clone(), i.pr)))
        .take(ITEMS_PER_KIND);
    for (n, i) in incidents.enumerate() {
        let note = match &i.reason {
            Some(reason) => format!("{}：{reason}", i.kind.label()),
            None => i.kind.label().to_string(),
        };
        let target = WeeklyEvidence::Pr {
            repo: i.repo.clone(),
            pr: i.pr,
            title: i.title.clone(),
        };
        add("i", n, "PR の失敗", &i.title, note, target);
    }
    if let Some(follow_up) = &review.follow_up {
        let mut n = 0;
        for d in follow_up.decisions.iter().filter(|d| !d.state.settled()) {
            let target = WeeklyEvidence::Decision {
                id: d.id.clone(),
                title: d.title.clone(),
            };
            let note = d.state.label().to_string();
            add(
                "f",
                n,
                "前の週から残っている判断待ち",
                &d.title,
                note,
                target,
            );
            n += 1;
        }
        for t in follow_up.tracks.iter().filter(|t| !t.state.settled()) {
            let target = WeeklyEvidence::Track {
                id: t.id.clone(),
                project: t.project.clone(),
                title: t.title.clone(),
            };
            let note = t.state.label().to_string();
            add("f", n, "前の週から残っている Track", &t.title, note, target);
            n += 1;
        }
        for i in follow_up.incidents.iter().filter(|i| !i.state.settled()) {
            let target = WeeklyEvidence::Pr {
                repo: i.repo.clone(),
                pr: i.pr,
                title: i.title.clone(),
            };
            let note = i.state.label().to_string();
            add(
                "f",
                n,
                "前の週から残っている失敗した PR",
                &i.title,
                note,
                target,
            );
            n += 1;
        }
    }
    (items, evidence)
}

fn short(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(NOTE_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// 根拠の参照を振り返りの項目に直す。知らない参照は捨て、根拠が残らない材料も捨てる。
fn checked(
    found: Vec<PickedMaterial>,
    evidence: &HashMap<String, WeeklyEvidence>,
) -> Vec<WeeklyPick> {
    found
        .into_iter()
        .filter_map(|pick| {
            let mut seen = HashSet::new();
            let evidence: Vec<WeeklyEvidence> = pick
                .evidence
                .iter()
                .filter(|reference| seen.insert(reference.as_str()))
                .filter_map(|reference| evidence.get(reference).cloned())
                .collect();
            (!evidence.is_empty()).then_some(WeeklyPick {
                title: pick.title,
                reason: pick.reason,
                evidence,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn review() -> WeeklyReview {
        let decision = |id: &str| WeeklyDecision {
            id: AttentionId(id.into()),
            project: None,
            kind_label: "選ぶ".into(),
            title: format!("{id} の問い"),
            answer: Some("A".into()),
            by_deck: false,
            created_at: at(0),
            resolved_at: Some(at(10)),
            session: None,
        };
        let incident = WeeklyIncident {
            at: at(5),
            kind: WeeklyIncidentKind::CiFailed,
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            pr: IssueNumber(3),
            title: "直す".into(),
            reason: Some("あ".repeat(NOTE_CHARS + 10)),
            failed_checks: Vec::new(),
            issues: Vec::new(),
        };
        WeeklyReview {
            since: at(0),
            until: at(7 * 86_400),
            project: None,
            decisions: vec![decision("a1")],
            pending: vec![decision("a2")],
            tracks_done: Vec::new(),
            tracks_stalled: vec![WeeklyTrack {
                id: TrackId("t".into()),
                project: ProjectId("p".into()),
                title: "止まった".into(),
                column: Column::InProgress,
                updated_at: at(0),
            }],
            incidents: vec![incident.clone(), incident],
            incidents_error: None,
            cost: None,
            time_use: Vec::new(),
            follow_up: None,
            picks: None,
        }
    }

    #[test]
    fn items_carry_short_references_and_one_line_per_pr() {
        let (items, evidence) = items_of(&review());
        let refs: Vec<&str> = items.iter().map(|i| i.reference.as_str()).collect();
        assert_eq!(refs, ["d1", "p1", "s1", "i1"]);
        assert_eq!(items[0].note, "A");
        assert_eq!(items[3].note.chars().count(), NOTE_CHARS + 1);
        assert!(matches!(
            evidence.get("s1"),
            Some(WeeklyEvidence::Track { id, .. }) if id.0 == "t"
        ));
    }

    #[test]
    fn unknown_references_and_picks_without_evidence_are_dropped() {
        let (_, evidence) = items_of(&review());
        let pick = |title: &str, refs: &[&str]| PickedMaterial {
            title: title.into(),
            reason: "理由".into(),
            evidence: refs.iter().map(|r| r.to_string()).collect(),
        };
        let kept = checked(
            vec![
                pick("両方", &["d1", "x9", "d1", "i1"]),
                pick("知らないだけ", &["x9"]),
                pick("根拠なし", &[]),
            ],
            &evidence,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].title, "両方");
        assert_eq!(kept[0].evidence.len(), 2);
    }
}
