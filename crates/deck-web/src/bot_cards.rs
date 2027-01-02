//! bot が Deck に書き込んだとき、会話の返答の下に出す小さなカード。ブラウザに触れないので、そのまま試験できる。
//!
//! 書き込んだものは、bot のツールの呼び出しと結果（[`ContentBlock`]）から読む。状態は後から変わるので、
//! 結果に書いてある状態は使わず、描くたびに [`StateSnapshot`] から今の値を引く。

use std::collections::HashMap;

use deck_api::{
    AttentionId, BindingTarget, ContentBlock, ConversationMessage, MergeQueueEntryId,
    MergeQueueState, MessageRole, SessionId, SessionState, StateSnapshot, TrackId,
};
use serde_json::Value;

use crate::cards::{column_class, column_label, session_class};
use crate::chat;
use crate::codex;
use crate::markdown::safe_href;
use crate::route;

/// bot が書き込んだもの。結果から読めた ID だけを持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Track {
        id: TrackId,
        /// 結果にあった題。Track が看板から消えたときの表示に使う。
        title: Option<String>,
    },
    Issue {
        repo: Option<String>,
        number: u32,
        url: Option<String>,
        title: Option<String>,
    },
    Session {
        id: SessionId,
    },
    Queue {
        entry: MergeQueueEntryId,
    },
    /// 承認待ちで、まだ行われていない。
    Pending {
        kind: Kind,
        attention: AttentionId,
        title: Option<String>,
    },
}

/// カードの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Track,
    Issue,
    Session,
    Queue,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Track => "Track",
            Kind::Issue => "Issue",
            Kind::Session => "作業セッション",
            Kind::Queue => "キュー",
        }
    }
}

fn kind_of(tool: &str) -> Option<Kind> {
    Some(match tool {
        // Idea の精査（#163）は、精査を書いた Track のカードで出す。
        "create_track" | "move_track" | "review_idea" => Kind::Track,
        "create_issue" | "report_deck_issue" => Kind::Issue,
        "start_track_session" | "send_to_session" => Kind::Session,
        "enqueue_pr" => Kind::Queue,
        _ => return None,
    })
}

/// 発言の中の、Deck への書き込みのカードの元。ツールの結果は `results`（`tool_use_id` から結果の本文）で引く。
/// 結果がまだない呼び出しと、失敗した呼び出しは出さない。
pub fn written(message: &ConversationMessage, results: &Results) -> Vec<Written> {
    if message.role == MessageRole::User {
        return notice(&message.text()).into_iter().collect();
    }
    message
        .blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse(tool) => {
                let name = tool.name.rsplit("__").next().unwrap_or(&tool.name);
                let kind = kind_of(name)?;
                let result = results.get(&tool.tool_use_id)?;
                read(kind, name, &tool.input_preview, result)
            }
            _ => None,
        })
        .collect()
}

/// `tool_use_id` から、成功したツールの結果の本文。
pub type Results = HashMap<String, String>;

/// 会話の発言から、成功したツールの結果を集める。
pub fn results<'a>(messages: impl IntoIterator<Item = &'a ConversationMessage>) -> Results {
    messages
        .into_iter()
        .flat_map(|m| m.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult(r) if !r.is_error => {
                Some((r.tool_use_id.clone(), r.preview.clone()))
            }
            _ => None,
        })
        .collect()
}

/// 承認の結果の知らせ（`［Deck からの自動の知らせ］承認を頼んだ操作の結果です。`）の本文から、
/// 行われた書き込みか、断られたことを読む。承認を頼んだ呼び出しの結果は `awaiting_approval` で、
/// 行われたもののIDはこの知らせにだけ届く。
fn notice(text: &str) -> Option<Written> {
    let body = text.trim_start().strip_prefix(NOTICE)?;
    let ask = body
        .split_once("頼んだこと: ")?
        .1
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    // 行の途中の同じ文字（題の中の「結果: 」）は、結果の行ではない。
    let outcome = body.split_once("\n結果: ")?.1;
    // 断られたときは、知らせそのものを別のカードが出すので、ここでは出さない。
    let json = outcome.strip_prefix("許可され、行いました。")?;
    let json = json.split("\n内容:").next().unwrap_or(json).trim();
    let value: Value = serde_json::from_str(json).ok()?;
    let name = if value.get("merge_queue_entry").is_some() {
        "enqueue_pr"
    } else if value.get("issue").is_some() {
        "create_issue"
    } else if value.get("session").is_some() {
        "send_to_session"
    } else if value.get("track").is_some() {
        "create_track"
    } else {
        return None;
    };
    done(name, &Value::Null, &value, Some(&ask))
}

const NOTICE: &str = "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。";

/// 一覧の応答で本文が切れた Track の結果から、Track の ID だけを読む（切れた JSON は読めない）。
fn truncated_track(result: &str, input: &Value) -> Option<Written> {
    let rest = result.split_once("\"track\":{")?.1;
    let id = rest.split_once("\"id\":\"")?.1.split('"').next()?;
    Some(Written::Track {
        id: TrackId(id.to_owned()),
        title: input
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn read(kind: Kind, name: &str, input: &str, result: &str) -> Option<Written> {
    let input: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    let Ok(result) = serde_json::from_str::<Value>(result.trim()) else {
        return matches!(name, "create_track" | "move_track")
            .then(|| truncated_track(result, &input))
            .flatten();
    };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    if result.get("status").and_then(Value::as_str) == Some("awaiting_approval") {
        return Some(Written::Pending {
            kind,
            attention: AttentionId(text(&result, "attention")?),
            title: text(&input, "title"),
        });
    }
    if result.get("status").and_then(Value::as_str) != Some("done") {
        return None;
    }
    done(name, &input, &result, None)
}

/// 行われた書き込みの結果から、カードの元を読む。`ask` は承認の知らせの「頼んだこと」で、題の代わりに使う。
fn done(name: &str, input: &Value, result: &Value, ask: Option<&str>) -> Option<Written> {
    let input_title = || {
        input
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| ask.map(str::to_owned))
    };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    match name {
        "create_track" | "move_track" | "review_idea" => {
            // Track は ID だけの値か、Track の値で返る。
            let track = result.get("track")?;
            let id = track
                .as_str()
                .map(str::to_owned)
                .or_else(|| text(track, "id"))?;
            Some(Written::Track {
                id: TrackId(id),
                title: text(track, "title").or_else(input_title),
            })
        }
        "create_issue" | "report_deck_issue" => {
            let issue = result.get("issue")?;
            Some(Written::Issue {
                repo: text(result, "repo"),
                number: u32::try_from(issue.get("number")?.as_u64()?).ok()?,
                url: text(issue, "url").filter(|url| safe_href(url)),
                title: input_title(),
            })
        }
        "start_track_session" | "send_to_session" => Some(Written::Session {
            id: SessionId(text(result, "session")?),
        }),
        "enqueue_pr" => Some(Written::Queue {
            entry: MergeQueueEntryId(text(result, "merge_queue_entry")?),
        }),
        _ => None,
    }
}

/// カードの行き先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub href: String,
    pub label: &'static str,
    /// GitHub など画面の外。新しいタブで開く。
    pub external: bool,
}

/// 描くカード。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotCard {
    pub kind: &'static str,
    pub title: String,
    /// 今の列や状態。
    pub status: String,
    /// 色を選ぶクラス（`col-*` と `ses-*`）。承認待ちは黄色。
    pub tone: &'static str,
    /// まだ行われていない（承認待ち）。
    pub pending: bool,
    pub link: Option<Link>,
}

/// 今の状態で、カードに出す値を決める。
pub fn card(written: &Written, snapshot: &StateSnapshot) -> BotCard {
    match written {
        Written::Track { id, title } => {
            let found = snapshot.tracks.iter().find(|c| c.track.id == *id);
            let Some(card) = found else {
                return BotCard {
                    kind: Kind::Track.label(),
                    title: title.clone().unwrap_or_else(|| "Track".into()),
                    status: "看板に見つからない".into(),
                    tone: "ses-unknown",
                    pending: false,
                    link: None,
                };
            };
            let track = &card.track;
            let (status, tone) = if track.archived_at.is_some() {
                ("しまった".to_owned(), "ses-idle")
            } else {
                (
                    column_label(track.column).to_owned(),
                    column_class(track.column),
                )
            };
            BotCard {
                kind: Kind::Track.label(),
                title: track.title.clone(),
                status,
                tone,
                pending: false,
                link: Some(Link {
                    href: route::works_href(&track.project),
                    label: "看板で開く",
                    external: false,
                }),
            }
        }
        Written::Issue {
            repo,
            number,
            url,
            title,
        } => {
            let work = snapshot.works.iter().find(|w| {
                w.work.issue.0 == *number
                    && repo.as_ref().is_none_or(|repo| {
                        repo.eq_ignore_ascii_case(&format!(
                            "{}/{}",
                            w.work.repo.owner, w.work.repo.name
                        ))
                    })
            });
            match work {
                Some(w) => BotCard {
                    kind: Kind::Issue.label(),
                    title: format!("#{number} {}", w.title),
                    status: column_label(w.column).to_owned(),
                    tone: column_class(w.column),
                    pending: false,
                    link: Some(Link {
                        href: route::work_href(&w.work),
                        label: "Issue を開く",
                        external: false,
                    }),
                },
                None => BotCard {
                    kind: Kind::Issue.label(),
                    title: match title {
                        Some(title) => format!("#{number} {title}"),
                        None => format!("#{number}"),
                    },
                    status: "看板にまだない".into(),
                    tone: "ses-unknown",
                    pending: false,
                    link: url.clone().map(|href| Link {
                        href,
                        label: "GitHub で開く",
                        external: true,
                    }),
                },
            }
        }
        Written::Session { id } => {
            let session = snapshot.sessions.iter().find(|s| s.id == *id);
            // 題は、紐づいた Track か Issue の題にする。
            let linked = snapshot
                .bindings
                .iter()
                .filter(|b| b.session == *id)
                .find_map(|b| match &b.target {
                    BindingTarget::Track(track) => snapshot
                        .tracks
                        .iter()
                        .find(|c| c.track.id == *track)
                        .map(|c| c.track.title.clone()),
                    BindingTarget::Work(work) => snapshot
                        .works
                        .iter()
                        .find(|w| w.work == *work)
                        .map(|w| w.title.clone()),
                    _ => None,
                });
            let (state, label) = session.map(|s| (s.state, codex::state_label(s))).unzip();
            let limited = session.is_some_and(|s| chat::limit_wait(snapshot, s).is_some());
            let paused = session.is_some_and(|s| chat::paused_since(s).is_some());
            BotCard {
                kind: Kind::Session.label(),
                title: linked
                    .or_else(|| session.and_then(|s| s.name.clone()))
                    .unwrap_or_else(|| "作業セッション".into()),
                status: if limited {
                    chat::LIMIT_LABEL
                } else if paused {
                    chat::PAUSED_LABEL
                } else {
                    label.unwrap_or("状態を取れない")
                }
                .to_owned(),
                tone: session_class(if paused || limited {
                    Some(SessionState::Interrupted)
                } else {
                    state
                }),
                pending: false,
                link: Some(Link {
                    href: route::session_href(id),
                    label: "会話を開く",
                    external: false,
                }),
            }
        }
        Written::Queue { entry } => {
            let found = snapshot.merge_queue.iter().find(|e| e.id == *entry);
            let Some(e) = found else {
                return BotCard {
                    kind: Kind::Queue.label(),
                    title: "マージキュー".into(),
                    status: "キューの記録にない".into(),
                    tone: "ses-unknown",
                    pending: false,
                    link: None,
                };
            };
            let (status, tone) = match e.state {
                MergeQueueState::Waiting => {
                    // 同じ企画の待っている件のうち、先にあるものの数。
                    let turn = 1 + snapshot
                        .merge_queue
                        .iter()
                        .filter(|o| {
                            o.project == e.project
                                && o.state == MergeQueueState::Waiting
                                && o.position < e.position
                        })
                        .count();
                    (format!("順番待ち（{turn} 番目）"), "ses-idle")
                }
                MergeQueueState::Merged => ("develop に merge 済み".to_owned(), "ses-working"),
                MergeQueueState::Deploying => ("本番に入れている".to_owned(), "ses-working"),
                MergeQueueState::Deployed => ("本番に入った".to_owned(), "ses-done"),
                MergeQueueState::Failed => (
                    format!("止まった：{}", e.message.as_deref().unwrap_or("理由なし")),
                    "ses-failed",
                ),
                MergeQueueState::Removed => ("外した".to_owned(), "ses-idle"),
            };
            BotCard {
                kind: Kind::Queue.label(),
                title: format!("#{} {}", e.pr.number().0, e.title),
                status,
                tone,
                pending: false,
                link: Some(Link {
                    href: crate::markdown::safe_external(e.url.clone()),
                    label: "PR を開く",
                    external: true,
                }),
            }
        }
        Written::Pending {
            kind,
            attention,
            title,
        } => {
            let open = snapshot.attention.iter().find(|a| a.id == *attention);
            match open {
                Some(item) => BotCard {
                    kind: kind.label(),
                    title: title
                        .clone()
                        .unwrap_or_else(|| item.ask.lines().next().unwrap_or_default().to_owned()),
                    status: "承認待ち。まだ行われていません".into(),
                    tone: "ses-waiting",
                    pending: true,
                    link: Some(Link {
                        href: route::ATTENTION_HREF.to_owned(),
                        label: "判断待ちを開く",
                        external: false,
                    }),
                },
                // 判断は済んだ。許可なら行われ、結果は会話に「Deck からの自動の知らせ」で届く。
                None => BotCard {
                    kind: kind.label(),
                    title: title.clone().unwrap_or_else(|| kind.label().to_owned()),
                    status: "判断済み。行われたかは会話の知らせで分かる".into(),
                    tone: "ses-unknown",
                    pending: false,
                    link: None,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{MessageRole, Timestamp, ToolResultBlock, ToolUseBlock};

    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_000).unwrap()
    }

    fn message(blocks: Vec<ContentBlock>) -> ConversationMessage {
        ConversationMessage {
            attachments: Vec::new(),
            session: SessionId("s".into()),
            seq: 1,
            role: MessageRole::Assistant,
            blocks,
            at: at(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
        }
    }

    fn call(id: &str, name: &str, input: &str) -> ContentBlock {
        ContentBlock::ToolUse(ToolUseBlock {
            block_id: deck_api::BlockId(format!("{id}:u")),
            tool_use_id: id.into(),
            name: name.into(),
            input_preview: input.into(),
            truncation: None,
        })
    }

    fn result(id: &str, text: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolResult(ToolResultBlock {
            block_id: deck_api::BlockId(format!("{id}:r")),
            tool_use_id: id.into(),
            is_error,
            preview: text.into(),
            truncation: None,
        })
    }

    fn pairs(calls: Vec<ContentBlock>, results_: Vec<ContentBlock>) -> Vec<Written> {
        let said = message(calls);
        let got = message(results_);
        written(&said, &results([&said, &got]))
    }

    #[test]
    fn reads_what_the_bot_wrote_from_the_results() {
        let found = pairs(
            vec![
                call(
                    "1",
                    "mcp__deck__create_track",
                    r#"{"title":"新しい Track"}"#,
                ),
                call(
                    "2",
                    "mcp__deck__start_track_session",
                    "{\"track\":\"t1\",\"prompt\":\"長い…",
                ),
                call("3", "mcp__deck__enqueue_pr", r#"{"repo":"a/b","number":7}"#),
                call("4", "mcp__deck__create_issue", r#"{"title":"題"}"#),
                call("5", "mcp__deck__deck_state", "{}"),
                call("6", "mcp__deck__report_deck_issue", r#"{"title":"題"}"#),
                call("7", "mcp__deck__report_deck_issue", r#"{"title":"題"}"#),
            ],
            vec![
                result(
                    "1",
                    r#"{"status":"done","track":{"id":"t1","title":"T"}}"#,
                    false,
                ),
                result("2", r#"{"status":"done","session":"s9"}"#, false),
                result(
                    "3",
                    r#"{"status":"done","merge_queue_entry":"q1","state":"waiting"}"#,
                    false,
                ),
                result(
                    "4",
                    r#"{"status":"done","issue":{"number":12,"url":"https://github.com/a/b/issues/12"},"repo":"a/b"}"#,
                    false,
                ),
                result("5", r#"{"tracks":[]}"#, false),
                result(
                    "6",
                    r#"{"status":"done","issue":{"number":13,"url":"https://github.com/a/b/issues/13"},"repo":"a/b"}"#,
                    false,
                ),
                // 似た Issue があって作らなかったものは、カードにしない。
                result(
                    "7",
                    r#"{"status":"similar","similar":[{"number":12}]}"#,
                    false,
                ),
            ],
        );
        assert_eq!(found.len(), 5);
        assert!(matches!(found[4], Written::Issue { number: 13, .. }));
        assert_eq!(
            found[0],
            Written::Track {
                id: TrackId("t1".into()),
                title: Some("T".into())
            }
        );
        assert_eq!(
            found[1],
            Written::Session {
                id: SessionId("s9".into())
            }
        );
        assert_eq!(
            found[2],
            Written::Queue {
                entry: MergeQueueEntryId("q1".into())
            }
        );
        assert!(matches!(found[3], Written::Issue { number: 12, .. }));
    }

    #[test]
    fn approval_wait_is_pending_and_failures_and_missing_results_are_skipped() {
        let found = pairs(
            vec![
                call("1", "mcp__deck__start_track_session", "{}"),
                call("2", "mcp__deck__create_track", "{}"),
                call("3", "mcp__deck__move_track", "{}"),
            ],
            vec![
                result(
                    "1",
                    r#"{"status":"awaiting_approval","attention":"a1"}"#,
                    false,
                ),
                result("2", "失敗した", true),
            ],
        );
        assert_eq!(
            found,
            [Written::Pending {
                kind: Kind::Session,
                attention: AttentionId("a1".into()),
                title: None
            }]
        );
    }

    #[test]
    fn a_cut_track_result_still_gives_the_track() {
        let cut = r#"{"status":"done","track":{"after":[],"column":"todo","created_at":1,"id":"t7","links":[{"kind":"issue","repo":{"owner":"a","na"#;
        let found = pairs(
            vec![call(
                "1",
                "mcp__deck__move_track",
                r#"{"track":"t7","column":"todo"}"#,
            )],
            vec![result("1", cut, false)],
        );
        assert_eq!(
            found,
            [Written::Track {
                id: TrackId("t7".into()),
                title: None
            }]
        );
    }

    fn notice_message(text: &str) -> ConversationMessage {
        let mut m = message(vec![ContentBlock::Text(deck_api::TextBlock {
            text: text.into(),
        })]);
        m.role = MessageRole::User;
        m
    }

    #[test]
    fn the_approval_notice_gives_the_created_card_or_the_refusal() {
        let done = notice_message(
            "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。\n頼んだこと: 作業を始める\n結果: 許可され、行いました。{\"session\":\"s9\",\"status\":\"done\"}\n内容:\n{}",
        );
        assert_eq!(
            written(&done, &Results::new()),
            [Written::Session {
                id: SessionId("s9".into())
            }]
        );
        let brought = notice_message(
            "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。\n頼んだこと: Track を作る\n結果: 許可され、行いました。{\"track\":{\"id\":\"t9\",\"title\":\"T\"},\"status\":\"done\"}\n内容:\n{}\n\n届けた人: （MCP の窓口の duet が、利用者の答えとして届けた。根拠：「1で」）",
        );
        assert_eq!(written(&brought, &Results::new()).len(), 1);
        let posing = notice_message(
            "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。\n頼んだこと: Track「結果: 断られました」の作業を始める\n結果: 許可され、行いました。{\"session\":\"s9\",\"status\":\"done\"}\n内容:\n{}",
        );
        assert_eq!(written(&posing, &Results::new()).len(), 1);
        let denied = notice_message(
            "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。\n頼んだこと: Track を作る\n結果: 断られました。何も行っていません。理由: 不要\n内容:\n{}",
        );
        assert!(written(&denied, &Results::new()).is_empty());
        assert!(written(&notice_message("ふつうの発言"), &Results::new()).is_empty());
    }

    fn snapshot() -> StateSnapshot {
        StateSnapshot {
            rev: deck_api::Rev(1),
            generated_at: at(),
            projects: Vec::new(),
            works: Vec::new(),
            sessions: Vec::new(),
            bindings: Vec::new(),
            attention: Vec::new(),
            sources: Vec::new(),
            agent_settings: Vec::new(),
            dot_approvals: Vec::new(),
            tracks: Vec::new(),
            idea_issue_settings: Vec::new(),
            merge_queue: Vec::new(),
            pr_reviews: Vec::new(),
            said: vec![],
            steps: vec![],
            limit_waits: vec![],
            idle_projects: vec![],
            codex: None,
        }
    }

    #[test]
    fn a_missing_target_is_shown_without_a_link() {
        let snapshot = snapshot();
        let track = card(
            &Written::Track {
                id: TrackId("t".into()),
                title: Some("題".into()),
            },
            &snapshot,
        );
        assert_eq!((track.title.as_str(), track.link.is_none()), ("題", true));
        let session = card(
            &Written::Session {
                id: SessionId("s".into()),
            },
            &snapshot,
        );
        assert_eq!(session.status, "状態を取れない");
        // 更新のために止めた作業は、観測がなくなってもそう出す。
        let mut paused = snapshot.clone();
        paused.sessions = vec![
            serde_json::from_value(serde_json::json!({
                "id": "s", "provider": "claude_code", "state": "unknown", "freshness": "stale",
                "ownership": {"kind": "owned", "data": {"pid": 1}}, "host": "h",
            }))
            .unwrap(),
        ];
        paused.sessions[0].paused_for_update = Some(at());
        let shown = card(
            &Written::Session {
                id: SessionId("s".into()),
            },
            &paused,
        );
        assert_eq!(
            (shown.status.as_str(), shown.tone),
            (chat::PAUSED_LABEL, "ses-idle")
        );
        assert_eq!(
            session.link.map(|l| l.href),
            Some("#/sessions/s".to_owned())
        );
    }

    #[test]
    fn pending_card_is_amber_while_open_and_plain_after_the_decision() {
        let pending = Written::Pending {
            kind: Kind::Track,
            attention: AttentionId("a1".into()),
            title: Some("Track を作る".into()),
        };
        let decided = card(&pending, &snapshot());
        assert!(!decided.pending);
        assert_ne!(decided.tone, "ses-waiting");
        let mut open = snapshot();
        open.attention.push(deck_api::AttentionItem {
            id: AttentionId("a1".into()),
            kind: deck_api::AttentionKind::Permission,
            status: deck_api::AttentionStatus::Open,
            ask: "Track を作る\n詳細".into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        });
        let waiting = card(&pending, &open);
        assert!(waiting.pending);
        assert_eq!(waiting.tone, "ses-waiting");
        assert!(waiting.status.contains("まだ行われていません"));
    }

    /// bot のカードも、終わる途中の Codex を会話の画面と同じ言葉で出す（#2173）。
    #[test]
    fn an_ending_codex_is_named_as_in_its_session() {
        let ending: deck_api::AgentSession = serde_json::from_value(serde_json::json!({
            "id": "x", "provider": "codex",
            "ownership": {"kind": "owned", "data": {"pid": 1}},
            "state": "interrupted", "freshness": "fresh", "host": "h",
        }))
        .unwrap();
        let mut state = snapshot();
        let id = ending.id.clone();
        state.sessions = vec![ending];
        let shown = card(&Written::Session { id }, &state);
        assert_eq!(shown.status, codex::ENDING_LABEL);
    }
}
