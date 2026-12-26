//! 作業セッションの起動に使った AI の構成の表と、起動の記録（#225）の表。

use deck_api::{AgentConfigUse, LaunchStamp, ModelSource, SessionId};
use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};

use super::SqliteStore;
use super::read::many;
use super::value::{parse_known, parse_opt, text_opt, time};
use crate::{AgentConfigStore, StoreError};

fn used(row: &Row<'_>) -> Result<AgentConfigUse, StoreError> {
    Ok(AgentConfigUse {
        name: row.get("name")?,
        commit: row.get("commit_id")?,
        at: time(row.get("at")?)?,
    })
}

/// 画面で保存した既定（[`LaunchStamp::role_model_saved`]、#407）の `model_source` の値。前の版は、知らない層として
/// 層のない記録に読む。
const ROLE_SAVED: &str = "role_saved";

/// 予算で下げた起動（[`LaunchStamp::budget_downgraded_from`]、#721）の `model_source` の値。列を足さずに残すため、
/// 層の名前の代わりにこの JSON を入れる。前の版は、`role_saved` と同じく層のない記録に読む。
#[derive(Serialize, Deserialize)]
struct Lowered {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    budget_downgraded_from: String,
}

fn launched(row: &Row<'_>) -> Result<LaunchStamp, StoreError> {
    let value: Option<String> = row.get("model_source")?;
    let lowered = value
        .as_deref()
        .and_then(|value| serde_json::from_str::<Lowered>(value).ok());
    let (source, budget_downgraded_from) = match lowered {
        Some(lowered) => (lowered.source, Some(lowered.budget_downgraded_from)),
        None => (value, None),
    };
    let role_model_saved = source.as_deref() == Some(ROLE_SAVED);
    Ok(LaunchStamp {
        executor: row.get("executor")?,
        model: row.get("model")?,
        effort: parse_opt(row.get("effort")?)?,
        permission_mode: row.get("permission_mode")?,
        settings_hash: row.get("settings_hash")?,
        at: time(row.get("at")?)?,
        // 後の版が足した層を前の版が読んでも、記録を読めなくしない。
        model_source: if role_model_saved {
            Some(ModelSource::RoleDefault)
        } else {
            parse_known(source)
        },
        role_model_saved,
        budget_downgraded_from,
        cli_version: row.get("cli_version")?,
        claude_account: row.get("claude_account")?,
        // 印のない行（名前を残す前の版の記録）は `false`。
        claude_default_login: row
            .get::<_, Option<bool>>("claude_default_login")?
            .unwrap_or(false),
    })
}

impl AgentConfigStore for SqliteStore {
    fn agent_config_uses(&self, session: &SessionId) -> Result<Vec<AgentConfigUse>, StoreError> {
        many(
            &self.connection,
            "SELECT name, commit_id, at FROM session_agent_configs WHERE session = ?1
             ORDER BY rowid",
            params![session.0],
            used,
        )
    }

    fn add_agent_config_uses(
        &mut self,
        session: &SessionId,
        uses: &[AgentConfigUse],
    ) -> Result<(), StoreError> {
        let tx = self.connection.transaction()?;
        for entry in uses {
            tx.execute(
                "INSERT INTO session_agent_configs(session, name, commit_id, at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session.0, entry.name, entry.commit, entry.at.unix_secs()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn launch_stamps(&self, session: &SessionId) -> Result<Vec<LaunchStamp>, StoreError> {
        many(
            &self.connection,
            "SELECT at, executor, model, effort, permission_mode, settings_hash, model_source,
                    cli_version, claude_account, claude_default_login
             FROM session_launches WHERE session = ?1 ORDER BY rowid",
            params![session.0],
            launched,
        )
    }

    fn add_launch_stamp(
        &mut self,
        session: &SessionId,
        stamp: &LaunchStamp,
    ) -> Result<(), StoreError> {
        let mut source = if stamp.role_model_saved {
            Some(ROLE_SAVED.into())
        } else {
            text_opt(stamp.model_source.as_ref())?
        };
        if let Some(from) = &stamp.budget_downgraded_from {
            let lowered = Lowered {
                source,
                budget_downgraded_from: from.clone(),
            };
            source = Some(
                serde_json::to_string(&lowered)
                    .map_err(|error| StoreError::Io(format!("起動の記録を書けない: {error}")))?,
            );
        }
        self.connection.execute(
            "INSERT INTO session_launches
             (session, at, executor, model, effort, permission_mode, settings_hash, model_source,
              cli_version, claude_account, claude_default_login)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                session.0,
                stamp.at.unix_secs(),
                stamp.executor,
                stamp.model,
                text_opt(stamp.effort.as_ref())?,
                stamp.permission_mode,
                stamp.settings_hash,
                source,
                stamp.cli_version,
                stamp.claude_account,
                stamp.claude_default_login,
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::Timestamp;

    #[test]
    fn uses_are_kept_per_session_in_launch_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        let a = SessionId("a".into());
        let entry = |commit: &str, secs: i64| AgentConfigUse {
            name: "skills".into(),
            commit: commit.into(),
            at: Timestamp::from_unix_secs(secs).unwrap(),
        };
        store.add_agent_config_uses(&a, &[entry("c1", 10)]).unwrap();
        store
            .add_agent_config_uses(&SessionId("b".into()), &[entry("x", 11)])
            .unwrap();
        store.add_agent_config_uses(&a, &[entry("c2", 20)]).unwrap();
        assert_eq!(
            store.agent_config_uses(&a).unwrap(),
            [entry("c1", 10), entry("c2", 20)]
        );
        assert!(
            store
                .agent_config_uses(&SessionId("none".into()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn launch_stamps_are_kept_per_session_in_launch_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        let a = SessionId("a".into());
        let stamp = |hash: &str, secs: i64| LaunchStamp {
            executor: "claude_code".into(),
            model: Some("opus".into()),
            effort: Some(deck_api::Effort::Xhigh),
            permission_mode: Some("acceptEdits".into()),
            settings_hash: hash.into(),
            at: Timestamp::from_unix_secs(secs).unwrap(),
            model_source: Some(deck_api::ModelSource::Track),
            role_model_saved: false,
            budget_downgraded_from: None,
            cli_version: Some("2.1.33".into()),
            claude_account: Some("lab".into()),
            claude_default_login: false,
        };
        let bare = LaunchStamp {
            executor: "claude_code".into(),
            model: None,
            effort: None,
            permission_mode: None,
            settings_hash: "h0".into(),
            at: Timestamp::from_unix_secs(5).unwrap(),
            model_source: None,
            role_model_saved: false,
            budget_downgraded_from: None,
            cli_version: None,
            claude_account: None,
            claude_default_login: true,
        };
        store.add_launch_stamp(&a, &bare).unwrap();
        store
            .add_launch_stamp(&SessionId("b".into()), &stamp("x", 11))
            .unwrap();
        store.add_launch_stamp(&a, &stamp("h1", 20)).unwrap();
        assert_eq!(store.launch_stamps(&a).unwrap(), [bare, stamp("h1", 20)]);
        assert!(
            store
                .launch_stamps(&SessionId("none".into()))
                .unwrap()
                .is_empty()
        );
        // 画面で保存した既定（#407）は、既定の層のまま印を付けて読む。
        let c = SessionId("c".into());
        let saved = LaunchStamp {
            model_source: Some(ModelSource::RoleDefault),
            role_model_saved: true,
            ..stamp("h1", 30)
        };
        store.add_launch_stamp(&c, &saved).unwrap();
        assert_eq!(store.launch_stamps(&c).unwrap(), [saved]);
        // 後の版が足した知らない層は、記録ごと捨てずに層なしで読む。
        store
            .connection
            .execute(
                "UPDATE session_launches SET model_source = 'later' WHERE settings_hash = 'h1'",
                [],
            )
            .unwrap();
        assert_eq!(store.launch_stamps(&a).unwrap()[1].model_source, None);
    }

    /// 予算で下げた起動（#721）は、列を足さずに `model_source` の列に入れる。下げていない起動の値は前の版と同じ。
    #[test]
    fn a_lowered_launch_is_kept_without_a_new_column() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        let a = SessionId("a".into());
        let stamp = |source, saved, from: Option<&str>| LaunchStamp {
            executor: "claude_code".into(),
            model: Some("sonnet".into()),
            effort: None,
            permission_mode: None,
            settings_hash: "h".into(),
            at: Timestamp::from_unix_secs(5).unwrap(),
            model_source: source,
            role_model_saved: saved,
            budget_downgraded_from: from.map(Into::into),
            cli_version: None,
            claude_account: None,
            claude_default_login: true,
        };
        let role = Some(ModelSource::RoleDefault);
        let stamps = [
            stamp(Some(ModelSource::Track), false, None),
            stamp(role, true, None),
            stamp(None, false, None),
            stamp(Some(ModelSource::Track), false, Some("opus")),
            stamp(role, true, Some("claude-\"x\"")),
            stamp(None, false, Some("opus")),
        ];
        for stamp in &stamps {
            store.add_launch_stamp(&a, stamp).unwrap();
        }
        assert_eq!(store.launch_stamps(&a).unwrap(), stamps);

        let kept: Vec<Option<String>> = store
            .connection
            .prepare("SELECT model_source FROM session_launches ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let text = |value: &str| Some(value.to_owned());
        assert_eq!(kept[..3], [text("track"), text("role_saved"), None]);
        assert_eq!(
            kept[3],
            text(r#"{"source":"track","budget_downgraded_from":"opus"}"#)
        );
        // 前の版の読み方（`role_saved` でなく、知らない層なら層なし）でも、行ごと読めなくはならない。
        for value in &kept[3..] {
            assert_ne!(value.as_deref(), Some(ROLE_SAVED));
            assert_eq!(parse_known::<ModelSource>(value.clone()), None);
        }
    }
}
