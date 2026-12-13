//! Idea の保留と見送り（#163、`POST /v2/tracks/{track}/triage`）。
//!
//! - 正本は Issue のコメント。つないだ Issue すべてに目印つきのコメントを書き、見送りでは
//!   [`IDEA_DECLINED_LABEL`] も付ける。Issue は閉じない。
//! - GitHub に書けたら、作業の写し（[`WorkSummary::triage`]）を次の取得を待たずに書き換え、
//!   `WorkUpdated` を出す。見送りでは Track をしまう。しまった Track の Issue からは、ラベルが
//!   付いている間は Track を作り直さない（[`super::tracks_from_works`]）。
//! - GitHub を呼ぶ間は `inner` も `runtime` も持たない。途中で GitHub への書き込みが失敗したら、
//!   書けた分は残したまま `Upstream` を返す（同じ要求を送り直すと、書けた Issue にもう一度書く）。

use deck_api::{
    ApiError, DeckEvent, GitHubItem, IDEA_DECLINED_LABEL, IdeaHold, IdeaMarker, IdeaTriage, Tag,
    Timestamp, Track, TrackId, TrackItem, TrackRoute, TriageDecision, TriageTrackRequest,
    WorkSummary,
};
use deck_sources::PostedComment;
use deck_store::{IdempotentResponse, StoreWrite};

use super::super::{Service, batch, conflict, internal, invalid, lock, upstream};
use super::{issue_of, stored_track};

impl Service {
    pub fn triage_track(
        &self,
        id: &TrackId,
        request: TriageTrackRequest,
    ) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::TriageTrack, &id.0, &request);
        let key = &request.idempotency_key;
        let issues = {
            let inner = lock(&self.inner);
            if let Some(response) = Self::replay(&inner, key, &print)? {
                return Ok(response);
            }
            let state = inner.store.state()?;
            let track = stored_track(&state, id)?;
            check(track, &request.decision, self.clock.now())?;
            linked_issues(track)
        };
        if issues.is_empty() {
            return Err(invalid(
                "この Track には Issue がつながっていないので、保留も見送りも書けない",
            ));
        }
        let declined = matches!(request.decision, TriageDecision::Decline(_));
        let body = comment_body(&request.decision);
        let mut posted = Vec::new();
        for item in &issues {
            let comment = self
                .issues
                .comment(item.repo(), item.number(), &body)
                .map_err(upstream)?;
            if declined {
                self.issues
                    .add_label(item.repo(), item.number(), IDEA_DECLINED_LABEL)
                    .map_err(upstream)?;
            }
            posted.push((item.clone(), comment));
        }

        let _writes = lock(&self.runtime);
        let mut inner = lock(&self.inner);
        if let Some(response) = Self::replay(&inner, key, &print)? {
            return Ok(response);
        }
        let now = self.clock.now();
        let state = inner.store.state()?;
        let mut track = stored_track(&state, id)?.clone();
        track.updated_at = now;
        if declined {
            track.archived_at = Some(now);
        }
        let mut events = vec![DeckEvent::TrackUpdated(track.clone())];
        for (item, comment) in &posted {
            let Some(work) = state
                .works
                .iter()
                .find(|w| w.work.project == track.project && issue_of(w) == *item)
            else {
                continue;
            };
            events.push(DeckEvent::WorkUpdated(decided(
                work,
                &request.decision,
                comment,
            )));
        }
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
            },
        )?;
        self.publish(&inner, rev, count)?;
        Ok(track)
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
