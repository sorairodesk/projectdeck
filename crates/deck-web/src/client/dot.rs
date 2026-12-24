use deck_api::{
    AttachmentId, Coordinator, CoordinatorDetail, CoordinatorId, CoordinatorList,
    CoordinatorSendOutcome, CreateCoordinatorRequest, DotApproval, DotReport, DotRoute,
    IdempotencyKey, ProjectId, SendRequest, SetDotApprovalRequest,
};

use super::{ClientError, json_call, json_text};
use crate::route;

/// dot（統括のセッション）の一覧（`GET /v2/coordinators`）。
pub async fn fetch_coordinators() -> Result<CoordinatorList, ClientError> {
    json_call("GET", DotRoute::ListCoordinators.path(), None).await
}

/// 企画の dot の書き込みの承認を変える（`POST /v2/dot-approvals`）。
pub async fn set_dot_approval(request: &SetDotApprovalRequest) -> Result<DotApproval, ClientError> {
    let body = json_text(request)?;
    json_call("POST", DotRoute::SetDotApproval.path(), Some(body)).await
}

/// 企画の dot の報告欄（`GET /v2/projects/{project}/dot-report`）。
pub async fn fetch_dot_report(project: &ProjectId) -> Result<DotReport, ClientError> {
    json_call(
        "GET",
        &route::api_path(DotRoute::GetDotReport, &[&project.0]),
        None,
    )
    .await
}

/// 企画の dot を作る。あれば、そのまま返る（`POST /v2/coordinators`）。
pub async fn create_coordinator(project: &ProjectId) -> Result<Coordinator, ClientError> {
    let body = json_text(&CreateCoordinatorRequest {
        project: project.clone(),
    })?;
    json_call("POST", DotRoute::CreateCoordinator.path(), Some(body)).await
}

/// dot の状態と、世代ごとのセッション（`GET /v2/coordinators/{coordinator}`）。
pub async fn fetch_coordinator(id: &CoordinatorId) -> Result<CoordinatorDetail, ClientError> {
    json_call(
        "GET",
        &route::api_path(DotRoute::GetCoordinator, &[&id.0]),
        None,
    )
    .await
}

/// dot に送る。同じ鍵の再送は二重に送られない（`POST /v2/coordinators/{coordinator}/messages`）。
pub async fn send_to_coordinator(
    id: &CoordinatorId,
    text: &str,
    attachments: Vec<AttachmentId>,
    key: IdempotencyKey,
) -> Result<CoordinatorSendOutcome, ClientError> {
    let body = json_text(&SendRequest {
        text: text.into(),
        attachments,
        interrupt: false,
        idempotency_key: key,
    })?;
    json_call(
        "POST",
        &route::api_path(DotRoute::SendCoordinatorMessage, &[&id.0]),
        Some(body),
    )
    .await
}
