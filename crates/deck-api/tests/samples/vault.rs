//! vault の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, schema};

fn plan() -> VaultDoc {
    VaultDoc {
        path: "notes/merge-queue-plan.md".into(),
        kind: VaultFileKind::Markdown,
        size: 42,
        modified_at: at("2026-12-08T09:30:00Z"),
        version: "ba7816bf8f01cfea".into(),
        text: Some("---\ntrack: 7f3c-example\n---\n# マージキューの案\n".into()),
        tracks: vec![TrackId("7f3c-example".into())],
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "vault_list",
            VaultList {
                project: ProjectId("project-deck".into()),
                entries: vec![
                    VaultEntry {
                        path: "figures/sketch.png".into(),
                        kind: VaultFileKind::Image,
                        size: 18432,
                        modified_at: at("2026-12-07T12:00:00Z"),
                        tracks: vec![],
                    },
                    VaultEntry {
                        path: "notes/merge-queue-plan.md".into(),
                        kind: VaultFileKind::Markdown,
                        size: 42,
                        modified_at: at("2026-12-08T09:30:00Z"),
                        tracks: vec![TrackId("7f3c-example".into())],
                    },
                ],
                missing: vec![VaultMissingLink {
                    track: TrackId("7f3c-example".into()),
                    path: "notes/old-name.md".into(),
                }],
                truncated: false,
            },
        ),
        case(
            "vault_path_query",
            VaultPathQuery {
                path: "notes/merge-queue-plan.md".into(),
            },
        ),
        case("vault_doc", plan()),
        case(
            "vault_doc_image",
            VaultDoc {
                path: "figures/sketch.png".into(),
                kind: VaultFileKind::Image,
                size: 18432,
                modified_at: at("2026-12-07T12:00:00Z"),
                version: "e3b0c44298fc1c14".into(),
                text: None,
                tracks: vec![],
            },
        ),
        case(
            "create_vault_doc_request",
            CreateVaultDocRequest {
                path: "notes/merge-queue-plan.md".into(),
                text: "# マージキューの案\n".into(),
                track: Some(TrackId("7f3c-example".into())),
                idempotency_key: IdempotencyKey("9b2d6c1e-vault-0001".into()),
            },
        ),
        case(
            "save_vault_doc_request",
            SaveVaultDocRequest {
                path: "notes/merge-queue-plan.md".into(),
                text: "# マージキューの案（2）\n".into(),
                version: "ba7816bf8f01cfea".into(),
            },
        ),
        case(
            "vault_search_query",
            VaultSearchQuery {
                q: "マージ キュー".into(),
                limit: Some(20),
            },
        ),
        case(
            "vault_search_result",
            VaultSearchResult {
                project: ProjectId("project-deck".into()),
                query: "マージ キュー".into(),
                hits: vec![
                    VaultHit {
                        path: "notes/merge-queue-plan.md".into(),
                        kind: VaultFileKind::Markdown,
                        modified_at: at("2026-12-08T09:30:00Z"),
                        snippet: Some("# マージキューの案".into()),
                    },
                    VaultHit {
                        path: "figures/merge-queue.png".into(),
                        kind: VaultFileKind::Image,
                        modified_at: at("2026-12-07T12:00:00Z"),
                        snippet: None,
                    },
                ],
                truncated: false,
            },
        ),
        case(
            "vault_doc_links",
            VaultDocLinks {
                path: "notes/merge-queue-plan.md".into(),
                links: vec![
                    VaultLink {
                        raw: "lanes".into(),
                        target: Some("notes/lanes.md".into()),
                        line: 5,
                    },
                    VaultLink {
                        raw: "old-name".into(),
                        target: None,
                        line: 6,
                    },
                ],
                backlinks: vec![VaultBacklink {
                    path: "notes/2026-12-08.md".into(),
                    line: 3,
                    context: "[[merge-queue-plan]] を読み直す".into(),
                }],
                tags: vec!["設計".into(), "進捗/週".into()],
            },
        ),
        case(
            "vault_tags",
            VaultTags {
                project: ProjectId("project-deck".into()),
                tags: vec![
                    VaultTagCount {
                        name: "設計".into(),
                        count: 3,
                    },
                    VaultTagCount {
                        name: "進捗/週".into(),
                        count: 1,
                    },
                ],
            },
        ),
        case(
            "vault_tag_query",
            VaultTagQuery {
                name: "設計".into(),
            },
        ),
        case(
            "vault_tag_docs",
            VaultTagDocs {
                project: ProjectId("project-deck".into()),
                tag: "設計".into(),
                hits: vec![VaultHit {
                    path: "notes/merge-queue-plan.md".into(),
                    kind: VaultFileKind::Markdown,
                    modified_at: at("2026-12-08T09:30:00Z"),
                    snippet: None,
                }],
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<VaultList>(),
        schema::<VaultPathQuery>(),
        schema::<VaultDoc>(),
        schema::<CreateVaultDocRequest>(),
        schema::<SaveVaultDocRequest>(),
        schema::<VaultSearchQuery>(),
        schema::<VaultSearchResult>(),
        schema::<VaultDocLinks>(),
        schema::<VaultTags>(),
        schema::<VaultTagQuery>(),
        schema::<VaultTagDocs>(),
    ]
}
