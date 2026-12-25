//! Codex の確認（コマンドの実行やファイルの変更の許可の求め）を、版つきで開く（#90）。本物の
//! [`deck_agent::ProcessPool`] と偽の app-server で動かす。

use deck_store::{ApprovalStore, EventsSince};
use serde_json::{Value, json};

use crate::codex_start::codex_support::World;
use crate::codex_start::{Deck, Disk};
use crate::common::*;

impl World {
    /// コマンドの許可を求める。
    fn ask(&self, rpc: i64, command: &str, decisions: &[&str]) {
        self.request(
            rpc,
            "commandExecution",
            json!({ "itemId": "c", "command": command, "cwd": self.cwd,
                    "availableDecisions": decisions }),
        );
    }

    fn request(&self, rpc: i64, kind: &str, mut params: Value) {
        params["threadId"] = json!("th1");
        params["turnId"] = json!("tu1");
        let method = format!("item/{kind}/requestApproval");
        self.push_json(json!({ "id": rpc, "method": method, "params": params }));
        self.read_all();
    }

    fn notice(&self, method: &str, mut params: Value) {
        params["threadId"] = json!("th1");
        self.push_json(json!({ "method": method, "params": params }));
        self.read_all();
    }
}

const ALL: [&str; 3] = ["accept", "decline", "cancel"];

impl Deck {
    /// ターンの途中の Codex。
    async fn working(&self) -> (SessionId, World) {
        let (id, world) = self.codex("k").await;
        self.h
            .service
            .send_message(&id, say("a", "a"), true)
            .unwrap();
        world.settle("turn/start");
        self.h.service.pump_runtime();
        (id, world)
    }

    /// 開いている確認。
    async fn cards(&self) -> Vec<AttentionItem> {
        self.h.service.pump_runtime();
        self.h.state().await.attention
    }

    async fn card(&self) -> AttentionItem {
        let mut cards = self.cards().await;
        assert_eq!(cards.len(), 1, "{cards:?}");
        cards.remove(0)
    }
}

fn offer(item: &AttentionItem) -> &ApprovalOffer {
    let permission = item.permission.as_ref().unwrap();
    permission.approval.as_ref().unwrap()
}

/// 開いた確認には、状態にも、記録した出来事にも、同じ版と選べる答えが付く。秘密は、伏せてから保存する。
#[tokio::test]
async fn a_codex_card_opens_with_its_version() {
    let disk = Disk::new("approve-open");
    let d = disk.open();
    let (id, world) = d.working().await;
    let token = format!("ghp_{}", "a1B2".repeat(9));
    world.ask(1, &format!("push {token}"), &ALL);
    let card = d.card().await;
    let offer = offer(&card);
    assert_eq!(offer.generation, disk.generation(&id));
    assert_eq!(offer.fingerprint.len(), 64);
    assert_eq!(offer.choices, ["allow_once", "deny", "cancel"]);
    assert_eq!(card.deadline, Some(at(T0 + 600)));

    let store = disk.store();
    let EventsSince::Events(events) = store.events_since(Rev(0), 1000).unwrap() else {
        panic!("出来事が残っていない");
    };
    let opened = events.into_iter().find_map(|event| match event.event {
        DeckEvent::AttentionOpened(item) if item.id == card.id => Some(item),
        _ => None,
    });
    let row = store.approval(&card.id).unwrap().unwrap();
    assert_eq!((row.route.as_str(), &row.session), ("codex", &id));
    for item in [store.attention(&card.id).unwrap(), opened.unwrap()] {
        assert_eq!(self::offer(&item), offer);
        let preview = &item.permission.as_ref().unwrap().input_preview;
        assert!(preview.starts_with("push [伏字"), "{preview}");
    }
    // 定期の整理は、答えも閉じもしない。
    d.h.advance(599);
    assert_eq!(d.card().await.id, card.id);
}

/// 見せた後で差分が変わったら、古い確認を取り下げ、別の ID と版で開き直す。
#[tokio::test]
async fn a_changed_patch_opens_another_card() {
    let disk = Disk::new("approve-patch");
    let d = disk.open();
    let (_, world) = d.working().await;
    let changes = |diff: &str| json!([{ "path": "a.rs", "kind": { "type": "update", "move_path": null }, "diff": diff }]);
    let item = json!({ "type": "fileChange", "id": "f", "changes": changes("-a\n+b") });
    world.notice("item/started", json!({ "item": item }));
    world.request(1, "fileChange", json!({ "itemId": "f" }));
    let first = d.card().await;
    let changed = json!({ "itemId": "f", "changes": changes("-a\n+c") });
    world.notice("item/fileChange/patchUpdated", changed);
    let second = d.card().await;
    assert_ne!(first.id, second.id);
    assert_ne!(offer(&first).fingerprint, offer(&second).fingerprint);
    // ファイルの変更は、許可できない。
    assert_eq!(offer(&second).choices, ["deny", "cancel"]);
    let old = disk.store().attention(&first.id).unwrap();
    assert_eq!(old.status, AttentionStatus::Dismissed);
}
