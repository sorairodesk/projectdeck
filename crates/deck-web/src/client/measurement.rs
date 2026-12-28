use deck_api::{
    AttachedMeasurement, MeasurementContract, MeasurementContractList, MeasurementResultList,
    MeasurementTarget, RemoveMeasurementContractRequest, SetMeasurementContractRequest,
    measurement_paths,
};

use super::REQUEST_TIMEOUT_MS;
use super::{ClientError, json_call, json_text, send};

/// Idea と Track に付けた計測の契約の一覧（`GET /v2/measurement-contracts`、#205）。
pub async fn fetch_measurement_contracts() -> Result<MeasurementContractList, ClientError> {
    json_call("GET", measurement_paths::MEASUREMENT_CONTRACTS, None).await
}

/// 契約を付ける・付け直す（`PUT /v2/measurement-contracts`）。欠けのある契約は断られる。
pub async fn set_measurement_contract(
    target: MeasurementTarget,
    contract: MeasurementContract,
) -> Result<AttachedMeasurement, ClientError> {
    let body = json_text(&SetMeasurementContractRequest { target, contract })?;
    json_call("PUT", measurement_paths::MEASUREMENT_CONTRACTS, Some(body)).await
}

/// 契約を外す（`POST /v2/measurement-contracts/remove`）。応答の本文はない。
pub async fn remove_measurement_contract(target: MeasurementTarget) -> Result<(), ClientError> {
    let body = json_text(&RemoveMeasurementContractRequest { target })?;
    send(
        "POST",
        measurement_paths::MEASUREMENT_CONTRACTS_REMOVE,
        Some(body),
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(|_| ())
}

/// 候補ごとの結果と判定（`GET /v2/measurement-results?track=…`、Idea なら `?idea=…`）。残した順。
pub async fn fetch_measurement_results(
    target: &MeasurementTarget,
) -> Result<MeasurementResultList, ClientError> {
    json_call("GET", &crate::measurement::results_path(target), None).await
}
