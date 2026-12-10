//! UI pick の指示メモと、企画ごとの mod の設定の表。

use deck_api::{ModConfig, ProjectId, ProjectMod, UiNote, UiNoteId};
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{StoreError, UiPickStore};

fn kind(config: &ModConfig) -> &'static str {
    match config {
        ModConfig::UiPick(_) => "ui_pick",
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|error| StoreError::Io(error.to_string()))
}

fn from_json<T: DeserializeOwned>(text: &str) -> Result<T, StoreError> {
    serde_json::from_str(text)
        .map_err(|error| StoreError::Io(format!("保存した値を読めない: {error}")))
}

fn project_mod(row: &Row<'_>) -> Result<ProjectMod, StoreError> {
    Ok(ProjectMod {
        project: ProjectId(row.get("project")?),
        enabled: row.get("enabled")?,
        config: from_json(&row.get::<_, String>("config")?)?,
        updated_at: time(row.get("updated_at")?)?,
    })
}

impl UiPickStore for SqliteStore {
    fn project_mods(&self) -> Result<Vec<ProjectMod>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM project_mods ORDER BY project, kind",
            [],
            project_mod,
        )
    }

    fn put_project_mod(&mut self, record: &ProjectMod) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO project_mods(project, kind, enabled, config, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project, kind) DO UPDATE SET enabled = ?3, config = ?4, updated_at = ?5",
            params![
                record.project.0,
                kind(&record.config),
                record.enabled,
                to_json(&record.config)?,
                record.updated_at.unix_secs(),
            ],
        )?;
        Ok(())
    }

    fn ui_note(&self, id: &UiNoteId) -> Result<Option<UiNote>, StoreError> {
        let note: Option<String> = self
            .connection
            .query_row("SELECT note FROM ui_notes WHERE id = ?1", [&id.0], |row| {
                row.get(0)
            })
            .optional()?;
        note.map(|note| from_json(&note)).transpose()
    }

    fn ui_notes(&self, project: &ProjectId) -> Result<Vec<UiNote>, StoreError> {
        many(
            &self.connection,
            "SELECT note FROM ui_notes WHERE project = ?1 ORDER BY created_at DESC, rowid DESC",
            [&project.0],
            |row| from_json(&row.get::<_, String>(0)?),
        )
    }

    fn put_ui_note(&mut self, note: &UiNote) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO ui_notes(id, project, created_at, note) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET note = ?4",
            params![
                note.id.0,
                note.project.0,
                note.created_at.unix_secs(),
                to_json(note)?,
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        ChannelRef, NoteDelivery, NoteFailed, PageContext, PageMatch, Timestamp, UiPick,
        UiPickConfig, Viewport,
    };

    use super::*;
    use crate::fake::MemoryStore;
    use crate::{DeckStore, StoreLocation};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn note(id: &str, project: &str, secs: i64) -> UiNote {
        UiNote {
            id: UiNoteId(id.into()),
            project: ProjectId(project.into()),
            text: "直す".into(),
            pick: UiPick {
                page: PageContext {
                    url: "http://127.0.0.1:18765/web/".into(),
                    title: "Deck".into(),
                    viewport: Viewport {
                        width: 1440,
                        height: 900,
                    },
                },
                elements: Vec::new(),
                image: None,
            },
            destination: ChannelRef::Project(ProjectId(project.into())),
            created_at: at(secs),
            delivery: NoteDelivery::Failed(NoteFailed {
                error: "未送信".into(),
            }),
            issue: None,
        }
    }

    fn check(store: &mut dyn DeckStore) {
        let project = ProjectId("p1".into());
        for (id, owner, secs) in [("un1", "p1", 10), ("un2", "p1", 20), ("un3", "p2", 30)] {
            store.put_ui_note(&note(id, owner, secs)).unwrap();
        }
        let mut changed = note("un1", "p1", 10);
        changed.text = "直した".into();
        store.put_ui_note(&changed).unwrap();
        assert_eq!(
            store.ui_notes(&project).unwrap(),
            vec![note("un2", "p1", 20), changed.clone()]
        );
        assert_eq!(store.ui_note(&changed.id).unwrap(), Some(changed));
        assert_eq!(store.ui_note(&UiNoteId("none".into())).unwrap(), None);

        let mut record = ProjectMod {
            project,
            enabled: false,
            config: ModConfig::UiPick(UiPickConfig {
                pages: vec![PageMatch::DeckWeb],
            }),
            updated_at: at(10),
        };
        store.put_project_mod(&record).unwrap();
        record.enabled = true;
        record.updated_at = at(20);
        store.put_project_mod(&record).unwrap();
        assert_eq!(store.project_mods().unwrap(), vec![record]);
    }

    #[test]
    fn sqlite_and_memory_stores_keep_notes_and_mods() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        check(&mut SqliteStore::open(location.clone()).unwrap());
        // 開き直しても残る。
        let store = SqliteStore::open(location).unwrap();
        assert_eq!(store.ui_notes(&ProjectId("p1".into())).unwrap().len(), 2);
        check(&mut MemoryStore::default());
    }
}
