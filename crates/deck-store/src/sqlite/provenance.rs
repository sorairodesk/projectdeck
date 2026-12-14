//! Track を作った人と採用の記録の表（#319、`track_creators`・`track_adoptions`）。

use deck_api::{TrackActor, TrackAdoption, TrackId, TrackProvenance};
use rusqlite::{Connection, OptionalExtension, params};

use super::read::many;
use super::value::time;
use crate::{StoreError, TrackRecord};

/// 呼び手を JSON にする（値を持つ enum なので、ほかの列の `value::text` は使えない）。
fn actor_text(actor: &TrackActor) -> Result<String, StoreError> {
    serde_json::to_string(actor).map_err(|error| StoreError::Io(error.to_string()))
}

/// 後の版が足した呼び手（この版の知らない `TrackActor`）は `None`。
fn known_actor(text: &str) -> Option<TrackActor> {
    serde_json::from_str(text).ok()
}

/// 記録を、呼ぶ側のトランザクションの中で書く。
pub(super) fn record(c: &Connection, at: i64, records: &[TrackRecord]) -> Result<(), StoreError> {
    for record in records {
        match record {
            TrackRecord::Created { track, by } => {
                c.execute(
                    "INSERT INTO track_creators(track, actor, at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(track) DO NOTHING",
                    params![track.0, actor_text(by)?, at],
                )?;
            }
            TrackRecord::Adopted { track, adoption } => {
                c.execute(
                    "INSERT INTO track_adoptions(track, at, actor, approval) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        track.0,
                        adoption.at.unix_secs(),
                        actor_text(&adoption.by)?,
                        adoption.approval
                    ],
                )?;
            }
        }
    }
    Ok(())
}

/// 後の版が足した呼び手（この版の知らない `TrackActor`）の行は、作った人なら記録なし（取り込み）、
/// 採用なら飛ばして読む。記録を読めなくしない。
pub(super) fn provenance(c: &Connection, track: &TrackId) -> Result<TrackProvenance, StoreError> {
    let created: Option<(String, i64)> = c
        .query_row(
            "SELECT actor, at FROM track_creators WHERE track = ?1",
            [&track.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let created = match created {
        Some((actor, at)) => known_actor(&actor)
            .map(|actor| Ok::<_, StoreError>((actor, time(at)?)))
            .transpose()?,
        None => None,
    };
    let adoptions = many(
        c,
        "SELECT at, actor, approval FROM track_adoptions WHERE track = ?1 ORDER BY seq",
        [&track.0],
        |row| {
            let by = known_actor(&row.get::<_, String>("actor")?);
            Ok(match by {
                Some(by) => Some(TrackAdoption {
                    at: time(row.get("at")?)?,
                    by,
                    approval: row.get("approval")?,
                }),
                None => None,
            })
        },
    )?;
    let (created_by, created_at) = match created {
        Some((actor, at)) => (actor, Some(at)),
        None => (TrackActor::Imported, None),
    };
    Ok(TrackProvenance {
        track: track.clone(),
        created_by,
        created_at,
        adoptions: adoptions.into_iter().flatten().collect(),
    })
}
