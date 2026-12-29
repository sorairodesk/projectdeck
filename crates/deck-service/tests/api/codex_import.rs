//! Codex の取り込みの HTTP の口（#90）。写しを扱う部品は [`crate::codex_start::Copies`] の偽物。

use std::sync::atomic::Ordering;

use deck_api::{
    CODEX_IMPORT_CONTINUE_PATH, CODEX_IMPORT_DROP_PATH, CODEX_IMPORT_PATH, CODEX_IMPORT_SCREEN,
    CODEX_IMPORT_TAKE_PATH, CODEX_IMPORT_WAITS_PATH, CODEX_UNCOMMITTED_PATH, CodexImport,
    CodexImportWaits, CodexTargetRequest, CodexUncommitted, ROLE_MODELS_SCREEN, SCREEN_HEADER,
    TakeCodexChangesRequest,
};

use crate::codex_start::{Deck, Disk, on_codex};
use crate::common::*;
use crate::start_while_paused::{Headers, asked, bearer, tailscale};

const HOST: &str = "127.0.0.1:18767";

/// 終わって、取り込みを待っている Codex の会話。
async fn waiting(disk: &Disk) -> (Deck, SessionId) {
    let d = disk.open();
    d.copies.changes.store(2, Ordering::SeqCst);
    let (id, world) = d.codex("k").await;
    world.crash();
    d.until_free(disk, &id);
    d.h.service.settle_codex_waits();
    (d, id)
}

fn path(template: &str, id: &SessionId) -> String {
    template.replace("{session}", &id.0)
}

async fn post(d: &Deck, path: &str, headers: Headers, body: &impl Serialize) -> Response {
    d.h.raw(asked("POST", path, headers, body)).await
}

/// 画面の印と、同じオリジン。
fn marks(screen: &str) -> Headers {
    vec![
        (SCREEN_HEADER, screen.to_owned()),
        ("origin", format!("http://{HOST}")),
    ]
}

fn person() -> Headers {
    [tailscale(), marks(CODEX_IMPORT_SCREEN)].concat()
}

/// 画面の人でない呼び出し。bot と MCP の窓口は、API のトークンで呼ぶ。
fn strangers() -> Vec<Headers> {
    let mut elsewhere = person();
    elsewhere[2] = ("origin", "http://elsewhere.example".into());
    vec![
        bearer(),
        [bearer(), marks(CODEX_IMPORT_SCREEN)].concat(),
        tailscale(),
        [tailscale(), marks(ROLE_MODELS_SCREEN)].concat(),
        elsewhere,
    ]
}

#[tokio::test]
async fn only_a_person_at_the_screen_takes_or_drops() {
    let disk = Disk::new("import-person");
    let (d, id) = waiting(&disk).await;
    let take = TakeCodexChangesRequest {
        version: "v".into(),
        picked: Vec::new(),
    };
    let target = CodexTargetRequest {
        target: on_codex("k").target,
    };
    for headers in strangers() {
        for template in [
            CODEX_IMPORT_TAKE_PATH,
            CODEX_IMPORT_CONTINUE_PATH,
            CODEX_IMPORT_DROP_PATH,
        ] {
            let response = post(&d, &path(template, &id), headers.clone(), &take).await;
            assert!(
                response.status().is_client_error(),
                "{template} {headers:?}"
            );
        }
        let response = post(&d, CODEX_UNCOMMITTED_PATH, headers.clone(), &target).await;
        assert!(response.status().is_client_error(), "{headers:?}");
    }
    // 断った後も、待っている。
    assert!(d.h.service.codex_import_waits(&target.target).unwrap());

    let dropped = post(&d, &path(CODEX_IMPORT_DROP_PATH, &id), person(), &()).await;
    let shown: CodexImport = read(dropped).await;
    assert_eq!(shown, CodexImport::NotWaiting);
    assert!(!d.h.service.codex_import_waits(&target.target).unwrap());
}

#[tokio::test]
async fn the_screen_learns_what_waits_and_what_is_not_copied() {
    let disk = Disk::new("import-look");
    let (d, id) = waiting(&disk).await;
    let target = CodexTargetRequest {
        target: on_codex("k").target,
    };
    // 偽物は写しを持たないので、見せられないが、捨てられる。
    let shown: CodexImport = read(d.h.get(&path(CODEX_IMPORT_PATH, &id)).await).await;
    assert!(
        matches!(shown, CodexImport::Unavailable { .. }),
        "{shown:?}"
    );
    let waits = post(&d, CODEX_IMPORT_WAITS_PATH, Vec::new(), &target).await;
    assert!(read::<CodexImportWaits>(waits).await.waiting);
    let counted = post(&d, CODEX_UNCOMMITTED_PATH, person(), &target).await;
    assert_eq!(read::<CodexUncommitted>(counted).await.uncommitted, 2);
}
