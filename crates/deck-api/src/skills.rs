//! 入力欄で「/」を打つと出す技能の一覧（`GET /v2/sessions/{session}/skills`、#2431）。
//!
//! 出すのは作業の会話だけで、Codex・会話用・bot の会話には出さない。中身は、その会話の CLI に
//! `initialize` を送って返る名前と説明から、組み込み（`builtin` の印）を除いたもの。サービスはメモリに
//! だけ持ち、保存しない。今は型とルートだけで、どの会話にも [`SkillListState::NotYet`] を返す。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::SessionId;

/// 技能の一覧の状態。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillListState {
    /// この会話では一覧を出さない。画面は「/」に何も出さない。
    NotOffered,
    /// 出す会話だが、一覧がまだない。画面は「技能の一覧はまだありません」と出す。
    NotYet,
    /// 一覧がある（0件のこともある）。
    Ready,
}

/// 技能か独自のコマンド1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSkill {
    /// 名前。先頭の「/」は付けない。
    pub name: String,
    /// 説明。CLI が返さなければ空。
    pub description: String,
}

/// 会話の技能の一覧。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSkillList {
    pub session: SessionId,
    pub state: SkillListState,
    /// [`SkillListState::Ready`] 以外では空。
    pub skills: Vec<SessionSkill>,
}
