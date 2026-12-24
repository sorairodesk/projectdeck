//! 作業セッションの起動に使った AI の構成の表と、起動の記録（#225）の表。

use deck_api::{AgentConfigUse, LaunchStamp, ModelSource, SessionId};
use rusqlite::{Row, params};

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

fn launched(row: &Row<'_>) -> Result<LaunchStamp, StoreError> {
    let source: Option<String> = row.get("model_source")?;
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
                if stamp.role_model_saved {
                    Some(ROLE_SAVED.into())
                } else {
                    text_opt(stamp.model_source.as_ref())?
                },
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
}
