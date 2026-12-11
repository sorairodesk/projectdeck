use deck_api::{
    ApprovalMode, CreateIdeaRequest, Idea, IdeaId, IdeaIssueSetting, IdeaList, IdeaRoute,
    IdempotencyKey, ProjectId, PromoteIdeaRequest, SetIdeaIssueSettingRequest,
};

use super::{ClientError, json_call, json_text};
use crate::route;

/// Idea の一覧（`GET /v2/ideas`）。新しい順。
pub async fn fetch_ideas() -> Result<IdeaList, ClientError> {
    json_call("GET", IdeaRoute::ListIdeas.path(), None).await
}

/// Idea を保存する（`POST /v2/ideas`）。同じ鍵で送り直しても、二重に保存されない。
pub async fn create_idea(request: &CreateIdeaRequest) -> Result<Idea, ClientError> {
    let body = json_text(request)?;
    json_call("POST", IdeaRoute::CreateIdea.path(), Some(body)).await
}

/// Idea を Issue にする（`POST /v2/ideas/{idea}/issue`）。途中で止まった Idea は続きから進む。
pub async fn promote_idea(id: &IdeaId, request: &PromoteIdeaRequest) -> Result<Idea, ClientError> {
    let body = json_text(request)?;
    json_call(
        "POST",
        &route::api_path(IdeaRoute::PromoteIdea, &[&id.0]),
        Some(body),
    )
    .await
}

/// 下書きを作る（作り直す）よう頼む（`POST /v2/ideas/{idea}/draft`）。できるのを待たずに返る。
pub async fn create_idea_draft(id: &IdeaId) -> Result<Idea, ClientError> {
    json_call(
        "POST",
        &route::api_path(IdeaRoute::CreateIdeaDraft, &[&id.0]),
        None,
    )
    .await
}

/// 企画ごとの、下書きから Issue を作る設定を変える（`POST /v2/idea-issue-settings`）。
pub async fn set_idea_issue_setting(
    project: ProjectId,
    mode: ApprovalMode,
    key: IdempotencyKey,
) -> Result<IdeaIssueSetting, ClientError> {
    let body = json_text(&SetIdeaIssueSettingRequest {
        project,
        mode,
        idempotency_key: key,
    })?;
    json_call("POST", IdeaRoute::SetIdeaIssueSetting.path(), Some(body)).await
}
