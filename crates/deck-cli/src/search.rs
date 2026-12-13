//! 横断検索（`search`、#267）。Track・Idea・開いている判断待ちを、語でまとめて探す。今ある API
//! （`GET /v2/state` と `GET /v2/ideas`）を読み、CLI の中で絞る。

use deck_api::{AttentionItem, Idea, IdeaDraft, IdeaList, StateSnapshot, TrackCard};
use serde::Serialize;

use crate::board::{column_name, endpoint};
use crate::idea::idea_line;
use crate::{CliError, Endpoint, open_attention};

pub const SEARCH_USAGE: &str = "deck-cli search <語>... [--project <企画のID>] [--json] [--server <URL>]
    Track（題・タグ・Issue と PR の番号）、Idea（本文・下書きの題・Issue の番号）、開いている判断待ち
    （問い・選択肢）から、すべての語を含むものを探す。大文字と小文字は区別しない。#123 で番号を探せる。
    終わった・片付けた Track も探す。";

/// `search` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCommand {
    pub server: Endpoint,
    pub words: Vec<String>,
    pub project: Option<String>,
    pub json: bool,
}

pub fn parse_search(args: &[String], server: Option<String>) -> Result<SearchCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{SEARCH_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "search" {
        return Err(usage("知らないコマンド"));
    }
    let (mut words, mut project, mut server, mut json) = (Vec::new(), None, server, false);
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--project" | "--server" => {
                let value = iter
                    .next()
                    .ok_or_else(|| usage(&format!("{arg} の値がない")))?
                    .clone();
                if arg == "--project" {
                    project = Some(value);
                } else {
                    server = Some(value);
                }
            }
            // `--` のあとは、`-` で始まる語も語として読む。
            "--" => words.extend(iter.by_ref().cloned()),
            other if other.starts_with("--") => {
                return Err(usage(&format!("知らない指定 {other}")));
            }
            word => words.push(word.to_owned()),
        }
    }
    let words: Vec<String> = words
        .iter()
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return Err(usage("探す語がない"));
    }
    Ok(SearchCommand {
        server: endpoint(server),
        words,
        project,
        json,
    })
}

/// 見つかったもの。`--json` ではこの形で出す（中身は API の型のまま）。
#[derive(Debug, Serialize)]
pub struct SearchResult<'a> {
    pub tracks: Vec<&'a TrackCard>,
    pub ideas: Vec<&'a Idea>,
    pub attention: Vec<&'a AttentionItem>,
}

impl SearchResult<'_> {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.ideas.is_empty() && self.attention.is_empty()
    }
}

fn matches(words: &[String], fields: &[&str]) -> bool {
    let haystack = fields.join("\n").to_lowercase();
    words.iter().all(|word| haystack.contains(word.as_str()))
}

fn track_fields(card: &TrackCard) -> Vec<String> {
    let mut fields = vec![card.track.title.clone(), card.track.id.0.clone()];
    fields.extend(card.display.tags.iter().cloned());
    fields.extend(
        card.display
            .issues
            .iter()
            .map(|issue| format!("#{}", issue.number.0)),
    );
    if let Some(pr) = &card.pr {
        fields.push(format!("#{}", pr.number));
    }
    fields
}

fn idea_fields(idea: &Idea) -> Vec<String> {
    let mut fields = vec![idea.text.clone(), idea.id.0.clone()];
    if let Some(IdeaDraft::Ready(draft)) = &idea.draft {
        fields.push(draft.title.clone());
    }
    if let Some(issue) = &idea.issue {
        fields.push(format!("#{}", issue.number.0));
    }
    fields
}

fn attention_fields(item: &AttentionItem) -> Vec<String> {
    let mut fields = vec![item.ask.clone(), item.id.0.clone()];
    if let Some(display) = &item.display {
        fields.push(display.title.clone());
    }
    fields.extend(item.options.iter().cloned());
    if let Some(work) = &item.work {
        fields.push(format!("#{}", work.issue.0));
    }
    fields
}

fn found(words: &[String], fields: Vec<String>) -> bool {
    let refs: Vec<&str> = fields.iter().map(String::as_str).collect();
    matches(words, &refs)
}

/// 語をすべて含むものを探す。並びは元の並び（看板は列の順、Idea は新しい順）。
pub fn search<'a>(
    state: &'a StateSnapshot,
    ideas: &'a IdeaList,
    words: &[String],
    project: Option<&str>,
) -> SearchResult<'a> {
    let mut tracks: Vec<&TrackCard> = state
        .tracks
        .iter()
        .filter(|card| project.is_none_or(|p| card.track.project.0 == p))
        .filter(|card| found(words, track_fields(card)))
        .collect();
    tracks.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    let ideas = ideas
        .ideas
        .iter()
        .filter(|idea| {
            project.is_none_or(|p| idea.target.as_ref().is_some_and(|t| t.project.0 == p))
        })
        .filter(|idea| found(words, idea_fields(idea)))
        .collect();
    let attention = open_attention(state, project)
        .into_iter()
        .filter(|item| found(words, attention_fields(item)))
        .collect();
    SearchResult {
        tracks,
        ideas,
        attention,
    }
}

pub fn search_lines(result: &SearchResult<'_>) -> Vec<String> {
    if result.is_empty() {
        return vec!["見つからない".into()];
    }
    let mut lines = Vec::new();
    if !result.tracks.is_empty() {
        lines.push(format!("Track（{}）", result.tracks.len()));
        for card in &result.tracks {
            let archived = if card.track.archived_at.is_some() {
                " 片付けた"
            } else {
                ""
            };
            lines.push(format!(
                "  {} [{}]{archived} 「{}」",
                card.track.id.0,
                column_name(card.track.column),
                card.track.title
            ));
        }
    }
    if !result.ideas.is_empty() {
        lines.push(format!("Idea（{}）", result.ideas.len()));
        lines.extend(
            result
                .ideas
                .iter()
                .map(|idea| format!("  {}", idea_line(idea))),
        );
    }
    if !result.attention.is_empty() {
        lines.push(format!("判断待ち（{}）", result.attention.len()));
        for item in &result.attention {
            let title = item.display.as_ref().map_or(&item.ask, |d| &d.title);
            lines.push(format!("  {} {title}", item.id.0));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = include_str!("../../../tests/fixtures/api/state_snapshot.json");

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| (*s).to_owned()).collect()
    }

    fn ideas() -> IdeaList {
        serde_json::from_value(serde_json::json!({ "ideas": [
            {"id": "i1", "text": "Cargo の依存を見直す", "created_at": "2026-12-01T09:00:00Z", "state": "saved"},
            {"id": "i2", "text": "夜も動く", "created_at": "2026-12-01T08:00:00Z", "state": "saved"},
        ]}))
        .expect("Idea の一覧を作れる")
    }

    #[test]
    fn arguments_are_read() {
        let cmd = parse_search(
            &args(&[
                "search",
                "Cargo",
                "--json",
                "toml",
                "--project",
                "p",
                "--",
                "--x",
            ]),
            None,
        )
        .expect("読める");
        assert_eq!(cmd.words, vec!["cargo", "toml", "--x"]);
        assert_eq!(cmd.project.as_deref(), Some("p"));
        assert!(cmd.json);
        assert!(matches!(
            parse_search(&args(&["search", "--json"]), None),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse_search(&args(&["search", "a", "--column", "x"]), None),
            Err(CliError::Usage(_))
        ));
    }

    #[test]
    fn every_word_must_match_across_kinds() {
        let state: StateSnapshot = serde_json::from_str(STATE).unwrap();
        let ideas = ideas();
        let words = |w: &[&str]| w.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
        // 判断待ちの問い「Edit を Cargo.toml に使ってよいか」と、Idea の本文の両方に当たる。
        let result = search(&state, &ideas, &words(&["cargo"]), None);
        assert_eq!(result.attention.len(), 1);
        assert_eq!(result.ideas.len(), 1);
        assert!(result.tracks.is_empty());
        // 語はすべて含むものだけ。
        let result = search(&state, &ideas, &words(&["cargo", "toml"]), None);
        assert_eq!((result.attention.len(), result.ideas.len()), (1, 0));
        // 番号で Track を探せる（PR #134）。
        let result = search(&state, &ideas, &words(&["#134"]), None);
        assert_eq!(result.tracks.len(), 1);
        let lines = search_lines(&result);
        assert_eq!(lines[0], "Track（1）");
        assert!(lines[1].starts_with("  tr6a1f0000-0123456789abcdef [in_progress] 「"));
        assert_eq!(
            search_lines(&search(&state, &ideas, &words(&["ない語"]), None)),
            vec!["見つからない"]
        );
        // 企画で絞ると、Issue の先のない Idea は出ない。
        let result = search(&state, &ideas, &words(&["cargo"]), Some("project-deck"));
        assert_eq!((result.attention.len(), result.ideas.len()), (1, 0));
    }
}
