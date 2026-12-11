//! 表の列と Rust の値の変換。

use deck_api::{GitHubItem, IssueNumber, RepoRef, Timestamp, UsageTotal, WorkRef};
use rusqlite::Row;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::StoreError;

/// 値を持たない enum を、API と同じ snake_case の文字列にする。
pub(super) fn text<T: Serialize>(value: &T) -> Result<String, StoreError> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => Ok(text),
        other => Err(StoreError::Io(format!(
            "文字列にならない値を保存しようとした: {other:?}"
        ))),
    }
}

pub(super) fn parse<T: DeserializeOwned>(text: String) -> Result<T, StoreError> {
    serde_json::from_value(serde_json::Value::String(text))
        .map_err(|error| StoreError::Io(format!("保存した値を読めない: {error}")))
}

pub(super) fn text_opt<T: Serialize>(value: Option<&T>) -> Result<Option<String>, StoreError> {
    value.map(text).transpose()
}

pub(super) fn parse_opt<T: DeserializeOwned>(
    value: Option<String>,
) -> Result<Option<T>, StoreError> {
    value.map(parse).transpose()
}

/// 後の版が足した値を前の版が読んでも状態全体を読めなくしないための、知らない値を `None` にする読み方。
/// 欠けても困らない列（判断待ちの `on_timeout`・`resolution` など）にだけ使う。
pub(super) fn parse_known<T: DeserializeOwned>(value: Option<String>) -> Option<T> {
    value.and_then(|text| parse(text).ok())
}

pub(super) fn time(secs: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_unix_secs(secs)
        .ok_or_else(|| StoreError::Io(format!("保存した時刻が範囲外: {secs}")))
}

pub(super) fn time_opt(secs: Option<i64>) -> Result<Option<Timestamp>, StoreError> {
    secs.map(time).transpose()
}

/// `work_project`・`work_owner`・`work_repo`・`work_issue` の4列。
pub(super) type WorkColumns<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<u32>,
);

pub(super) fn work_columns(work: Option<&WorkRef>) -> WorkColumns<'_> {
    match work {
        Some(w) => (
            Some(&w.project.0),
            Some(&w.repo.owner),
            Some(&w.repo.name),
            Some(w.issue.0),
        ),
        None => (None, None, None, None),
    }
}

pub(super) fn read_work(row: &Row<'_>) -> Result<Option<WorkRef>, StoreError> {
    let Some(project) = row.get::<_, Option<String>>("work_project")? else {
        return Ok(None);
    };
    Ok(Some(WorkRef {
        project: deck_api::ProjectId(project),
        repo: deck_api::RepoRef {
            owner: row.get("work_owner")?,
            name: row.get("work_repo")?,
        },
        issue: deck_api::IssueNumber(row.get("work_issue")?),
    }))
}

pub(super) fn read_usage(row: &Row<'_>) -> Result<Option<UsageTotal>, StoreError> {
    let Some(input_tokens) = row.get::<_, Option<i64>>("input_tokens")? else {
        return Ok(None);
    };
    Ok(Some(UsageTotal {
        input_tokens,
        output_tokens: row.get("output_tokens")?,
        cache_read_tokens: row.get("cache_read_tokens")?,
        cost_usd: row.get("cost_usd")?,
    }))
}

/// `owner`・`repo`・`number` の列から読む。
pub(super) fn read_github(row: &Row<'_>) -> Result<GitHubItem, StoreError> {
    Ok(GitHubItem::new(
        RepoRef {
            owner: row.get("owner")?,
            name: row.get("repo")?,
        },
        IssueNumber(row.get("number")?),
    ))
}
