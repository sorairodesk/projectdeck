//! 注意予算と生成側の背圧（#272）の認可の主体。
//!
//! 設定 API（`PUT`・旧 `POST`）と計測・設定の GET は、認証済みの主体ごとに、企画の閲覧権限と管理権限を
//! 検査する（設計 §4.2「読み取りは企画閲覧権限、変更は人の管理権限」、§4.1「権限を失った呼出者は成功済み
//! キャッシュを読めない」）。
//!
//! この製品には企画ごとの権限表がない。HTTP の入口が認証できるのは、API トークンの持ち主・Tailscale の
//! 利用者・トークン未設定のローカルの3種で、いずれも全企画の閲覧・管理ができる人（[`Principal::human`]）。
//! 範囲を絞った主体（[`Principal::scoped`]）は、権限の仕組みが入ったときに HTTP の入口が作る。service は
//! 主体の範囲を毎回検査し、冪等の再送では保存した応答の範囲を今の権限で確かめ直す。

use std::collections::BTreeSet;

use deck_api::{PressureErrorCode, PressureFailure, ProjectId};

/// 認証済みの呼び出し元。冪等の検索キーと監査の主体に使う `id` と、閲覧・管理できる企画の範囲を持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    id: String,
    /// `None` は全企画。
    view: Option<BTreeSet<ProjectId>>,
    /// `None` は全企画。管理できる企画は閲覧もできる。
    manage: Option<BTreeSet<ProjectId>>,
}

impl Principal {
    /// 全企画を閲覧・管理できる人（API トークン・Tailscale の利用者・ローカル）。
    pub fn human(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            view: None,
            manage: None,
        }
    }

    /// 閲覧できる企画と管理できる企画を絞った主体。管理できる企画は閲覧もできる。
    pub fn scoped(
        id: impl Into<String>,
        view: impl IntoIterator<Item = ProjectId>,
        manage: impl IntoIterator<Item = ProjectId>,
    ) -> Self {
        Self {
            id: id.into(),
            view: Some(view.into_iter().collect()),
            manage: Some(manage.into_iter().collect()),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn can_manage(&self, project: &ProjectId) -> bool {
        self.manage.as_ref().is_none_or(|set| set.contains(project))
    }

    pub fn can_view(&self, project: &ProjectId) -> bool {
        self.can_manage(project) || self.view.as_ref().is_none_or(|set| set.contains(project))
    }

    /// 閲覧できなければ 403。
    pub(super) fn require_view(&self, project: &ProjectId) -> Result<(), PressureFailure> {
        if self.can_view(project) {
            Ok(())
        } else {
            Err(forbidden(project, "閲覧"))
        }
    }

    /// 管理できなければ 403。
    pub(super) fn require_manage(&self, project: &ProjectId) -> Result<(), PressureFailure> {
        if self.can_manage(project) {
            Ok(())
        } else {
            Err(forbidden(project, "管理"))
        }
    }
}

fn forbidden(project: &ProjectId, what: &str) -> PressureFailure {
    // 企画の存在や中身は漏らさない（権限がないことだけを返す）。
    let _ = project;
    PressureFailure::new(
        PressureErrorCode::Forbidden,
        format!("この企画の{what}権限がない"),
    )
}
