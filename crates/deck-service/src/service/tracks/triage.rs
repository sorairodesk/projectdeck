//! Idea の保留と見送り（#163、`POST /v2/tracks/{track}/triage`）。
//!
//! - 正本は Issue のコメント。つないだ Issue すべてに目印つきのコメントを書き、見送りでは
//!   [`IDEA_DECLINED_LABEL`] も付ける。Issue は閉じない。
//! - GitHub に書けたら、作業の写し（[`WorkSummary::triage`]）を次の取得を待たずに書き換え、
//!   `WorkUpdated` を出す。見送りでは Track をしまう。しまった Track の Issue からは、ラベルが
//!   付いている間は Track を作り直さない（[`super::tracks_from_works`]）。
//! - 要求は1件ずつ処理する（`Service::triage`）。GitHub を呼ぶ間は `inner` も `runtime` も持たない。
//! - Issue が複数あって途中で GitHub への書き込みが失敗したら、書き終えた Issue の作業の写しだけを
//!   記録して `Upstream` を返す。送り直すと、写しが同じ判断になっている Issue は飛ばし、残りだけを書く。
//!   見送りでコメントは書けてラベルを付けられなかった Issue は、送り直しでコメントをもう一度書く。
//! - GitHub に書いている間に Track の列やつないだ Issue が変わったら、Track は変えずに Conflict を返す
//!   （書いたコメントとラベルは GitHub に残る）。

use deck_api::{
    ApiError, DeckEvent, GitHubItem, IDEA_DECLINED_LABEL, IdeaHold, IdeaMarker, IdeaTriage, Tag,
    Timestamp, Track, TrackId, TrackItem, TrackRoute, TriageDecision, TriageTrackRequest,
    WorkSummary,
};
use deck_sources::PostedComment;
use deck_store::{IdempotentResponse, StoreWrite, StoredState};

use super::super::{Service, batch, conflict, internal, invalid, lock, upstream};
use super::{issue_of, stored_track};

/// 理由の長さの上限（文字数）。理由は1〜2行の想定で、長すぎるとコメントを GitHub に断られる。
const REASON_MAX_CHARS: usize = deck_api::TRIAGE_REASON_MAX_CHARS;

impl Service {
    pub fn triage_track(
        &self,
        id: &TrackId,
        request: TriageTrackRequest,
    ) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::TriageTrack, &id.0, &request);
        let key = &request.idempotency_key;
        let _one_at_a_time = lock(&self.triage);
        let (issues, todo) = {
            let inner = lock(&self.inner);
            if let Some(response) = Self::replay(&inner, key, &print)? {
                return Ok(response);
            }
            let state = inner.store.state()?;
            let track = stored_track(&state, id)?;
            check(track, &request.decision, self.clock.now())?;
            let issues = linked_issues(track);
            // 前の要求が途中まで書いた Issue は飛ばす。
            let todo: Vec<GitHubItem> = issues
                .iter()
                .filter(|item| {
                    !work_of(&state, track, item)
                        .is_some_and(|work| already(work, &request.decision))
                })
                .cloned()
                .collect();
            (issues, todo)
        };
        if issues.is_empty() {
            return Err(invalid(
                "この Track には Issue がつながっていないので、保留も見送りも書けない",
            ));
        }
        let declined = matches!(request.decision, TriageDecision::Decline(_));
        let body = comment_body(&request.decision);
        let mut posted = Vec::new();
        let mut failed = None;
        for item in &todo {
            let written = self
                .issues
                .comment(item.repo(), item.number(), &body)
                .and_then(|comment| {
                    if declined {
                        self.issues
                            .add_label(item.repo(), item.number(), IDEA_DECLINED_LABEL)?;
                    }
                    Ok(comment)
                });
            match written {
                Ok(comment) => posted.push((item.clone(), comment)),
                Err(error) => {
                    failed = Some(error);
                    break;
                }
            }
        }

        let _writes = lock(&self.runtime);
        let mut inner = lock(&self.inner);
        if let Some(response) = Self::replay(&inner, key, &print)? {
            return Ok(response);
        }
        let now = self.clock.now();
        let state = inner.store.state()?;
        let stored = stored_track(&state, id)?;
        let mut events: Vec<DeckEvent> = posted
            .iter()
            .filter_map(|(item, comment)| {
                let work = work_of(&state, stored, item)?;
                Some(DeckEvent::WorkUpdated(decided(
                    work,
                    &request.decision,
                    comment,
                )))
            })
            .collect();
        let finished = match failed {
            Some(error) => Err(upstream(error)),
            None if stored.column != deck_api::Column::Idea || linked_issues(stored) != issues => {
                Err(conflict(format!(
                    "GitHub に書いている間に Track {id} の列かつないだ Issue が変わったので、Track は変えない（Issue に書いたコメントは残る）"
                )))
            }
            None => Ok(()),
        };
        if let Err(error) = finished {
            // 書けた分の作業の写しだけを記録する。応答は覚えないので、送り直すと残りを書く。
            if !events.is_empty() {
                self.write_works(&mut inner, now, events)?;
            }
            return Err(error);
        }
        let mut track = stored.clone();
        track.updated_at = now;
        if declined {
            track.archived_at = Some(now);
        }
        events.insert(0, DeckEvent::TrackUpdated(track.clone()));
        let response = Some(IdempotentResponse {
            key: key.clone(),
            response: Self::remembered(print, &track).map_err(internal)?,
        });
        let events = batch(&inner, now, events)?;
        let count = events.len();
        let rev = inner.store.write(
            now,
            StoreWrite {
                events,
                moves: Vec::new(),
                response,

                ..StoreWrite::default()
            },
        )?;
        self.publish(&inner, rev, count)?;
        Ok(track)
    }

    /// 応答を覚えずに、作業の写しだけを記録する。
    fn write_works(
        &self,
        inner: &mut super::super::Inner,
        now: Timestamp,
        events: Vec<DeckEvent>,
    ) -> Result<(), ApiError> {
        let events = batch(inner, now, events)?;
        let count = events.len();
        let rev = inner.store.write(
            now,
            StoreWrite {
                events,
                moves: Vec::new(),
                response: None,

                ..StoreWrite::default()
            },
        )?;
        self.publish(inner, rev, count)?;
        Ok(())
    }
}

/// Track の企画の、Issue 1つの作業の写し。
fn work_of<'a>(
    state: &'a StoredState,
    track: &Track,
    item: &GitHubItem,
) -> Option<&'a WorkSummary> {
    state
        .works
        .iter()
        .find(|w| w.work.project == track.project && issue_of(w) == *item)
}

/// 作業の写しが、もうこの判断になっているか（前の要求が書き終えた Issue）。保留は期限と理由が同じとき、
/// 見送りはラベルが付いているとき。
fn already(work: &WorkSummary, decision: &TriageDecision) -> bool {
    match decision {
        TriageDecision::Hold(hold) => work
            .triage
            .as_ref()
            .and_then(|triage| triage.hold.as_ref())
            .is_some_and(|held| held.until == hold.until && held.reason == reason(decision)),
        TriageDecision::Decline(_) => super::declined(work),
    }
}

/// Idea の列の Track にだけ書ける。保留の期限は今より後にする。
fn check(track: &Track, decision: &TriageDecision, now: Timestamp) -> Result<(), ApiError> {
    if track.column != deck_api::Column::Idea {
        return Err(conflict(format!(
            "Track {} は Idea の列にないので、保留も見送りもできない",
            track.id
        )));
    }
    if let TriageDecision::Hold(hold) = decision
        && hold.until <= now
    {
        return Err(invalid("保留の期限が今より前になっている"));
    }
    if reason(decision).is_some_and(|reason| reason.chars().count() > REASON_MAX_CHARS) {
        return Err(invalid(format!("理由は {REASON_MAX_CHARS} 文字までにする")));
    }
    Ok(())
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

/// 理由。空白だけなら無しにする。
fn reason(decision: &TriageDecision) -> Option<String> {
    let reason = match decision {
        TriageDecision::Hold(hold) => hold.reason.as_deref(),
        TriageDecision::Decline(decline) => decline.reason.as_deref(),
    };
    reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_string)
}

/// コメントの本文。1行目が目印で、理由があれば空行のあとに続ける（読むときは目印の行を除いた本文が
/// 理由になる）。
fn comment_body(decision: &TriageDecision) -> String {
    let marker = match decision {
        TriageDecision::Hold(hold) => IdeaMarker::Hold { until: hold.until },
        TriageDecision::Decline(_) => IdeaMarker::Decline,
    };
    match reason(decision) {
        Some(reason) => format!("{}\n\n{reason}", marker.to_line()),
        None => marker.to_line(),
    }
}

/// 判断を書いたあとの作業の写し。精査は残し、保留は書いたものにする（見送りでは保留を解く）。見送りでは
/// ラベルも足す。
fn decided(work: &WorkSummary, decision: &TriageDecision, comment: &PostedComment) -> WorkSummary {
    let mut work = work.clone();
    let review = work.triage.take().and_then(|triage| triage.review);
    let hold = match decision {
        TriageDecision::Hold(hold) => Some(IdeaHold {
            until: hold.until,
            reason: reason(decision),
            at: comment.at,
            url: comment.url.clone(),
        }),
        TriageDecision::Decline(_) => None,
    };
    work.triage = (review.is_some() || hold.is_some()).then_some(IdeaTriage { review, hold });
    if let TriageDecision::Decline(_) = decision
        && !work.tags.iter().any(|tag| tag.0 == IDEA_DECLINED_LABEL)
    {
        work.tags.push(Tag(IDEA_DECLINED_LABEL.into()));
    }
    work
}

#[cfg(test)]
mod tests {
    use deck_api::{TriageDecline, TriageHold};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    #[test]
    fn the_comment_starts_with_the_marker_and_reads_back_as_the_reason() {
        let hold = TriageDecision::Hold(TriageHold {
            until: Timestamp::parse_rfc3339("2027-01-15T00:00:00Z").unwrap(),
            reason: Some("  同期のあとで \n".into()),
        });
        let body = comment_body(&hold);
        assert_eq!(
            body,
            "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->\n\n同期のあとで"
        );
        assert_eq!(deck_api::idea_comment_text(&body), "同期のあとで");
        let decline = TriageDecision::Decline(TriageDecline {
            reason: Some(" ".into()),
        });
        assert_eq!(comment_body(&decline), "<!-- deck-idea-decline -->");
    }

    #[test]
    fn a_hold_must_end_later_than_now() {
        let mut track = Track {
            id: TrackId("t".into()),
            project: deck_api::ProjectId("p".into()),
            title: "案".into(),
            column: deck_api::Column::Idea,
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
        let hold = |until| {
            TriageDecision::Hold(TriageHold {
                until,
                reason: None,
            })
        };
        assert!(check(&track, &hold(at(1)), at(0)).is_ok());
        assert!(check(&track, &hold(at(0)), at(0)).is_err());
        track.column = deck_api::Column::Todo;
        let decline = TriageDecision::Decline(TriageDecline { reason: None });
        assert_eq!(
            check(&track, &decline, at(0)).unwrap_err().kind,
            deck_api::ApiErrorKind::Conflict
        );
    }
}
