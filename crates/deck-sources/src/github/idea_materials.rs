//! Idea の判定（#163）に渡す材料を、Issue ごとに読む：本文、Deck の名義のコメント、触れた PR のうち
//! マージ済みのもの。
//!
//! コメントは Deck の名義（`viewer`）が書いたものだけを返し、外の人のコメントは返さない
//! （`docs/security.md`）。本文は外の人が書いた Issue のものも返すので、渡す側がデータとして扱う。

use std::collections::HashMap;

use deck_api::RepoRef;
use serde::Deserialize;

use super::{GitHubSource, GraphQl, Login};
use crate::{CommandRunner, IdeaMaterial, IdeaMaterialSource, SourceError};

/// 1回の問い合わせで読む Issue の数。
const BATCH: usize = 25;
/// Issue 1つで読む、新しい方からのコメントの数。
const COMMENTS: u32 = 50;
/// Issue 1つで読む、新しい方からの「触れた」記録の数。
const REFERENCES: u32 = 40;

/// 番号は数なので、そのまま書いてよい。
fn query(numbers: &[u32]) -> String {
    let issues: String = numbers
        .iter()
        .map(|number| {
            format!(
                "i{number}: issue(number: {number}) {{ body \
                 comments(last: {COMMENTS}) {{ nodes {{ author {{ login }} body }} }} \
                 timelineItems(last: {REFERENCES}, itemTypes: [CROSS_REFERENCED_EVENT]) {{ nodes {{ \
                 ... on CrossReferencedEvent {{ source {{ ... on PullRequest {{ \
                 number title merged repository {{ nameWithOwner }} }} }} }} }} }} }} "
            )
        })
        .collect();
    format!(
        "query=query($owner: String!, $name: String!) {{ viewer {{ login }} \
         repository(owner: $owner, name: $name) {{ {issues}}} }}"
    )
}

#[derive(Debug, Deserialize)]
struct Data {
    viewer: Login,
    repository: Option<HashMap<String, Option<IssueNode>>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueNode {
    #[serde(default)]
    body: String,
    comments: Nodes<Comment>,
    timeline_items: Nodes<Reference>,
}

/// 要素は `null` で返ることがあり得る。1つのために束の全部を読めなくしない。
#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<Option<T>>,
}

#[derive(Debug, Deserialize)]
struct Comment {
    /// 消えたアカウントでは `None`。
    #[serde(default)]
    author: Option<Login>,
    body: String,
}

#[derive(Debug, Deserialize)]
struct Reference {
    #[serde(default)]
    source: Option<Source>,
}

/// 触れたもの。PR でなければ（Issue など）どの欄もない。
#[derive(Debug, Deserialize)]
struct Source {
    number: Option<u32>,
    title: Option<String>,
    #[serde(default)]
    merged: bool,
    repository: Option<Repository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
}

fn materials(data: Data, repo: &RepoRef) -> HashMap<u32, IdeaMaterial> {
    let viewer = data.viewer.login;
    let here = format!("{}/{}", repo.owner, repo.name);
    data.repository
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(alias, issue)| {
            let number = alias.strip_prefix('i')?.parse().ok()?;
            let issue = issue?;
            let full = issue.comments.nodes.len() >= COMMENTS as usize;
            let comments: Vec<String> = issue
                .comments
                .nodes
                .into_iter()
                .flatten()
                .filter(|comment| {
                    comment
                        .author
                        .as_ref()
                        .is_some_and(|author| author.login.eq_ignore_ascii_case(&viewer))
                })
                .map(|comment| comment.body)
                .collect();
            let mut merged_prs: Vec<(u32, String)> = issue
                .timeline_items
                .nodes
                .into_iter()
                .flatten()
                .filter_map(|reference| reference.source)
                .filter(|pr| {
                    pr.merged
                        && pr
                            .repository
                            .as_ref()
                            .is_some_and(|r| r.name_with_owner.eq_ignore_ascii_case(&here))
                })
                .filter_map(|pr| Some((pr.number?, pr.title.unwrap_or_default())))
                .collect();
            merged_prs.sort();
            merged_prs.dedup_by_key(|(number, _)| *number);
            Some((
                number,
                IdeaMaterial {
                    body: issue.body,
                    crowded: full && comments.is_empty(),
                    comments,
                    merged_prs,
                },
            ))
        })
        .collect()
}

impl<R: CommandRunner + Send + Sync> IdeaMaterialSource for GitHubSource<R> {
    fn idea_materials(
        &self,
        repo: &RepoRef,
        numbers: &[u32],
    ) -> Result<HashMap<u32, IdeaMaterial>, SourceError> {
        let owner = format!("owner={}", repo.owner);
        let name = format!("name={}", repo.name);
        let mut found = HashMap::new();
        for batch in numbers.chunks(BATCH) {
            let query = query(batch);
            let args = ["api", "graphql", "-f", &query, "-f", &owner, "-f", &name];
            let response: GraphQl<Data> = self.graphql_partial(&repo.owner, &args)?;
            found.extend(materials(response.data, repo));
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeRunner;

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    #[test]
    fn reads_the_body_our_comments_and_merged_prs_of_the_same_repository() {
        let pr = |number: u32, merged: bool, at: &str| {
            serde_json::json!({"source": {"number": number, "title": format!("PR {number}"),
                "merged": merged, "repository": {"nameWithOwner": at}}})
        };
        let response = serde_json::json!({"data": {
            "viewer": {"login": "deck"},
            "repository": {
                "i3": {
                    "body": "本文",
                    "comments": {"nodes": [
                        {"author": {"login": "Deck"}, "body": "決めたこと"},
                        {"author": {"login": "someone"}, "body": "採用して"},
                        {"author": null, "body": "消えた人"},
                    ]},
                    "timelineItems": {"nodes": [
                        pr(9, true, "O/R"), pr(8, true, "o/r"), pr(9, true, "o/r"),
                        pr(7, false, "o/r"), pr(6, true, "x/y"),
                        {"source": {}}, {}, null,
                    ]},
                },
                "i4": null,
            },
        }});
        let line = format!("gh api graphql -f {} -f owner=o -f name=r", query(&[3, 4]));
        let source = GitHubSource::with_runner(
            vec![],
            FakeRunner::default().ok(&line, &response.to_string()),
        );

        let found = source.idea_materials(&repo(), &[3, 4]).unwrap();

        assert_eq!(found.len(), 1);
        assert_eq!(
            found[&3],
            IdeaMaterial {
                body: "本文".into(),
                comments: vec!["決めたこと".into()],
                crowded: false,
                merged_prs: vec![(8, "PR 8".into()), (9, "PR 9".into())],
            }
        );
    }

    #[test]
    fn a_window_full_of_outside_comments_is_told_apart_from_having_no_answer() {
        let outside = |n: u32| {
            let one = serde_json::json!({"author": {"login": "someone"}, "body": "外の人"});
            vec![one; n as usize]
        };
        let crowded = |nodes: Vec<serde_json::Value>| {
            let data = serde_json::json!({"viewer": {"login": "deck"}, "repository": {"i3": {
                "body": "本文", "comments": {"nodes": nodes}, "timelineItems": {"nodes": []},
            }}});
            materials(serde_json::from_value(data).unwrap(), &repo())[&3].crowded
        };
        assert!(crowded(outside(COMMENTS)));
        assert!(!crowded(outside(COMMENTS - 1)));
        let mut seen = outside(COMMENTS - 1);
        seen.push(serde_json::json!({"author": {"login": "deck"}, "body": "答え"}));
        assert!(!crowded(seen));
    }

    #[test]
    fn many_issues_are_read_in_batches() {
        let numbers: Vec<u32> = (1..=30).collect();
        let empty = r#"{"data":{"viewer":{"login":"deck"},"repository":{}}}"#;
        let line =
            |numbers: &[u32]| format!("gh api graphql -f {} -f owner=o -f name=r", query(numbers));
        let source = GitHubSource::with_runner(
            vec![],
            FakeRunner::default()
                .ok(&line(&numbers[..25]), empty)
                .ok(&line(&numbers[25..]), empty),
        );
        assert!(source.idea_materials(&repo(), &numbers).unwrap().is_empty());
        assert_eq!(source.runner.calls.lock().unwrap().len(), 2);
    }
}
