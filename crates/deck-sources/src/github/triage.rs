//! Idea の Issue のコメントから、精査と保留を読む（#163）。
//!
//! 読むのは、開いていて Idea の列にある Issue だけ。Issue の更新時刻が前に読んだときと同じなら、
//! 覚えておいた結果を使う（コメントが付くと Issue の更新時刻も進む）。読むコメントは Deck の名義
//! （`viewer`）が書いたものだけで、外の人のコメントは読まない（`docs/security.md`）。

use std::collections::HashMap;

use deck_api::{
    IdeaHold, IdeaMarker, IdeaReview, IdeaTriage, Timestamp, idea_comment_text,
    idea_review_confidence,
};
use serde::Deserialize;

use super::{GraphQl, Login};
use crate::issue_writer::without_write_mark;

/// 1回の問い合わせで読む Issue の数。
pub(super) const BATCH: usize = 25;

/// Issue 1つで読む、新しい方からのコメントの数。精査と保留はふつう最後の数件にある。
const COMMENTS: u32 = 50;

/// Issue ごとのコメントを読む問い合わせ。番号は数なので、そのまま書いてよい。
pub(super) fn query(numbers: &[u32]) -> String {
    let issues: String = numbers
        .iter()
        .map(|number| {
            format!(
                "i{number}: issue(number: {number}) {{ comments(last: {COMMENTS}) {{ \
                 nodes {{ author {{ login }} body createdAt url }} }} }} "
            )
        })
        .collect();
    format!(
        "query=query($owner: String!, $name: String!) {{ \
         repository(owner: $owner, name: $name) {{ {issues}}} }}"
    )
}

#[derive(Debug, Deserialize)]
pub(super) struct Data {
    repository: Option<HashMap<String, Option<IssueComments>>>,
}

#[derive(Debug, Deserialize)]
struct IssueComments {
    comments: Nodes,
}

#[derive(Debug, Deserialize)]
struct Nodes {
    nodes: Vec<Comment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Comment {
    /// 消えたアカウントでは `None`。
    #[serde(default)]
    author: Option<Login>,
    body: String,
    created_at: String,
    url: String,
}

/// 応答から、Issue の番号ごとのコメントを取り出す。読めなかった Issue は入れない。
pub(super) fn comments(response: GraphQl<Data>) -> HashMap<u32, Vec<Comment>> {
    response
        .data
        .repository
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(alias, issue)| {
            let number = alias.strip_prefix('i')?.parse().ok()?;
            Some((number, issue?.comments.nodes))
        })
        .collect()
}

/// コメント（古い順）から、いちばん新しい精査と、続いている保留を読む。
///
/// 保留は、そのあとに `viewer` の見送りか目印のないコメントが付けば続いていないとみなす。AI の精査
/// （書き直しも）では解かない（保留を決めるのは利用者だけ）。保留をもう一度書いたときは、新しい保留に
/// 置き換える。
///
/// 読んだ範囲が外の人のコメントだけで埋まっているときは、Deck のコメントが範囲の外に押し出された
/// だけなので、前に読んだ結果（`previous`）を使う。外の人のコメントでは保留を解かないため。
pub(super) fn read(
    comments: &[Comment],
    viewer: &str,
    previous: Option<IdeaTriage>,
) -> Option<IdeaTriage> {
    let by_viewer = |comment: &&Comment| {
        comment
            .author
            .as_ref()
            .is_some_and(|author| author.login.eq_ignore_ascii_case(viewer))
    };
    if comments.len() >= COMMENTS as usize && !comments.iter().any(|c| by_viewer(&c)) {
        return previous;
    }
    let mut review = None;
    let mut hold = None;
    for comment in comments.iter().filter(by_viewer) {
        let Ok(at) = Timestamp::parse_rfc3339(&comment.created_at) else {
            continue;
        };
        let text = without_write_mark(idea_comment_text(&comment.body)).trim();
        match IdeaMarker::parse(&comment.body) {
            Some(IdeaMarker::Review { recommend, by }) => {
                review = Some(IdeaReview {
                    recommend,
                    text_markdown: text.to_string(),
                    by,
                    at,
                    url: comment.url.clone(),
                    confidence: idea_review_confidence(&comment.body),
                });
            }
            Some(IdeaMarker::Hold { until }) => {
                hold = Some(IdeaHold {
                    until,
                    reason: (!text.is_empty()).then(|| text.to_string()),
                    at,
                    url: comment.url.clone(),
                });
            }
            Some(IdeaMarker::Decline) | None => hold = None,
        }
    }
    (review.is_some() || hold.is_some()).then_some(IdeaTriage { review, hold })
}

#[cfg(test)]
mod tests {
    use deck_api::IdeaRecommendation;

    use super::*;

    fn comment(author: &str, body: &str, at: &str) -> Comment {
        Comment {
            author: Some(Login {
                login: author.into(),
            }),
            body: body.into(),
            created_at: at.into(),
            url: format!("https://github.com/o/r/issues/1#{at}"),
        }
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    #[test]
    fn the_query_names_each_issue_by_its_number() {
        let query = query(&[3, 41]);
        assert!(query.starts_with("query=query($owner: String!, $name: String!)"));
        assert!(query.contains("i3: issue(number: 3)"));
        assert!(query.contains("i41: issue(number: 41) { comments(last: 50)"));
    }

    #[test]
    fn issues_that_could_not_be_read_are_left_out() {
        let response: GraphQl<Data> = serde_json::from_value(serde_json::json!({"data": {
            "repository": {
                "i3": {"comments": {"nodes": [
                    {"author": {"login": "deck"}, "body": "b", "createdAt": "2026-12-01T00:00:00Z",
                     "url": "u"}
                ]}},
                "i4": null,
            }
        }}))
        .unwrap();
        let comments = comments(response);
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[&3].len(), 1);
    }

    /// 確度は、精査の目印と同じく Deck の名義のコメントからだけ読む。
    #[test]
    fn the_confidence_is_read_only_from_the_viewers_review() {
        let scored = |author, confidence, time| {
            let body = deck_api::idea_review_comment_scored(
                IdeaRecommendation::Adopt,
                "dot",
                confidence,
                "根拠",
            );
            comment(author, &body, time)
        };
        let read_confidence = |comments: &[Comment]| {
            let review = read(comments, "deck", None).unwrap().review.unwrap();
            (review.confidence, review.text_markdown)
        };
        let mine = scored("deck", 60, "2026-12-01T00:00:00Z");
        let outsider = scored("someone", 100, "2026-12-02T00:00:00Z");
        assert_eq!(
            read_confidence(&[mine, outsider]),
            (Some(60), "根拠".to_string())
        );
        // 確度のない書き直しは「確度なし」で、前の確度を引き継がない。
        let mine = scored("deck", 60, "2026-12-01T00:00:00Z");
        let unscored = comment(
            "deck",
            "<!-- deck-idea-review: adopt by=muse -->\n\n根拠",
            "2026-12-03T00:00:00Z",
        );
        assert_eq!(
            read_confidence(&[mine, unscored]),
            (None, "根拠".to_string())
        );
    }

    #[test]
    fn the_newest_review_and_a_standing_hold_are_read() {
        let comments = [
            comment(
                "deck",
                "<!-- deck-idea-review: decline by=dot -->\n古い精査",
                "2026-12-01T00:00:00Z",
            ),
            comment(
                "Deck",
                "<!-- deck-idea-review: hold by=muse -->\n\n良い点：速い。\n\n<!-- deck-write:op-1 -->",
                "2026-12-02T00:00:00Z",
            ),
            comment(
                "deck",
                "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->\n同期のあとで",
                "2026-12-03T00:00:00Z",
            ),
        ];
        let triage = read(&comments, "deck", None).unwrap();
        let review = triage.review.unwrap();
        assert_eq!(review.recommend, IdeaRecommendation::Hold);
        assert_eq!(review.by.as_deref(), Some("muse"));
        assert_eq!(review.text_markdown, "良い点：速い。");
        assert_eq!(review.at, at("2026-12-02T00:00:00Z"));
        let hold = triage.hold.unwrap();
        assert_eq!(hold.until, at("2027-01-15T00:00:00Z"));
        assert_eq!(hold.reason.as_deref(), Some("同期のあとで"));
    }

    #[test]
    fn a_newer_comment_by_deck_ends_the_hold_but_an_outside_one_does_not() {
        let hold = comment(
            "deck",
            "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->",
            "2026-12-03T00:00:00Z",
        );
        let outside = comment("someone", "まだ？", "2026-12-04T00:00:00Z");
        let held = read(&[hold, outside], "deck", None).unwrap();
        assert_eq!(held.hold.unwrap().reason, None);

        let hold = comment(
            "deck",
            "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->",
            "2026-12-03T00:00:00Z",
        );
        let moved = comment("deck", "やっぱり今やる", "2026-12-04T00:00:00Z");
        assert_eq!(read(&[hold, moved], "deck", None), None);
    }

    #[test]
    fn a_new_review_does_not_end_the_hold() {
        let hold = comment(
            "deck",
            "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->",
            "2026-12-03T00:00:00Z",
        );
        let review = comment(
            "deck",
            "<!-- deck-idea-review: adopt by=muse -->\n\n今なら小さい",
            "2026-12-04T00:00:00Z",
        );
        let triage = read(&[hold, review], "deck", None).unwrap();
        assert_eq!(triage.review.unwrap().recommend, IdeaRecommendation::Adopt);
        assert_eq!(triage.hold.unwrap().until, at("2027-01-15T00:00:00Z"));
    }

    #[test]
    fn outside_markers_and_plain_comments_give_nothing() {
        let comments = [
            comment(
                "someone",
                "<!-- deck-idea-review: adopt -->\n採用して",
                "2026-12-01T00:00:00Z",
            ),
            comment("deck", "ふつうのコメント", "2026-12-02T00:00:00Z"),
        ];
        assert_eq!(read(&comments, "deck", None), None);
    }

    #[test]
    fn a_window_full_of_outside_comments_keeps_what_was_read_before() {
        let before = read(
            &[comment(
                "deck",
                "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->",
                "2026-12-03T00:00:00Z",
            )],
            "deck",
            None,
        );
        assert!(before.is_some());
        let flood: Vec<Comment> = (0..COMMENTS)
            .map(|_| comment("someone", "まだ？", "2026-12-04T00:00:00Z"))
            .collect();
        assert_eq!(read(&flood, "deck", before.clone()), before);
        // 範囲が埋まっていなければ、外の人のコメントしかないのは Deck が何も書いていないということ。
        assert_eq!(read(&flood[..3], "deck", before), None);
    }
}
