//! `Vault` の区画の HTTP の振り分け。

use super::*;
use crate::limits::VAULT_BODY_MAX;

/// 書類の作成と保存の本文の上限。本文の JSON の文字列は、書類の上限より長くなる。
pub(super) fn body_limit(route: VaultRoute) -> Option<usize> {
    match route {
        VaultRoute::CreateVaultDoc | VaultRoute::SaveVaultDoc => Some(VAULT_BODY_MAX),
        _ => None,
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: VaultRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        uri,
        headers,
        payload,
        ..
    } = *req;
    let project = ProjectId(params[0].clone());
    match route {
        VaultRoute::ListVault => json(service.list_vault(&project)?),
        VaultRoute::GetVaultDoc => {
            let VaultPathQuery { path } = query(uri)?;
            json(service.vault_doc(&project, &path)?)
        }
        VaultRoute::GetVaultFile => {
            let VaultPathQuery { path } = query(uri)?;
            let (file, kind) = service.vault_file(&project, &path)?;
            vault_file_response(file, &path, kind, headers)
        }
        VaultRoute::CreateVaultDoc => {
            let request: CreateVaultDocRequest = body(headers, payload)?;
            json(service.create_vault_doc(&project, request)?)
        }
        VaultRoute::SaveVaultDoc => {
            let request: SaveVaultDocRequest = body(headers, payload)?;
            json(service.save_vault_doc(&project, request)?)
        }
        VaultRoute::SearchVault => json(service.search_vault(&project, query(uri)?)?),
        VaultRoute::GetVaultLinks => {
            let VaultPathQuery { path } = query(uri)?;
            json(service.vault_doc_links(&project, &path)?)
        }
        VaultRoute::ListVaultTags => json(service.vault_tags(&project)?),
        VaultRoute::GetVaultTag => json(service.vault_tag_docs(&project, query(uri)?)?),
    }
}

/// Vault のファイルの中身。利用者や SMB が置いた何でもありのファイルを、認証のないサービスが同じ
/// オリジンで配るので、ブラウザがページとして動かさないようにする。
fn vault_file_response(
    file: File,
    path: &str,
    kind: VaultFileKind,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let lower = path.to_ascii_lowercase();
    let content_type = match kind {
        VaultFileKind::Image if lower.ends_with(".png") => "image/png",
        VaultFileKind::Image if lower.ends_with(".gif") => "image/gif",
        VaultFileKind::Image if lower.ends_with(".webp") => "image/webp",
        VaultFileKind::Image if lower.ends_with(".svg") => "image/svg+xml",
        VaultFileKind::Image => "image/jpeg",
        VaultFileKind::Pdf => "application/pdf",
        VaultFileKind::Markdown | VaultFileKind::Text => "text/plain; charset=utf-8",
        VaultFileKind::Other => "application/octet-stream",
    };
    let mut response = opened_file_response(file, content_type, headers)?;
    let out = response.headers_mut();
    // 中身は SMB などで変わるので、毎回確かめさせる。
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    out.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    // PDF はブラウザの表示部品が sandbox の下で開けないので、スクリプトを止めるだけにする。SVG を含む
    // ほかのものは、直に開かれても中の `<script>` やイベント属性が動かないよう、何も読み込ませず sandbox に
    // 入れる（見た目のための inline の style だけ許す）。
    let policy = match kind {
        VaultFileKind::Pdf => "script-src 'none'; object-src 'none'",
        _ => "default-src 'none'; style-src 'unsafe-inline'; sandbox",
    };
    out.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    if kind == VaultFileKind::Other {
        out.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    Ok(response)
}
