use axum::{
    extract::{Path, Query, State},
    response::{Json, Redirect},
    Extension,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    auth::{require_org_permission, require_permission, AuthContext},
    error::AppError,
    repos::{ConnectorRepo, PeerRepo, StreamRepo, WorkspacePeerBindingRepo},
    services::peer::auto_create_connector_for_peer,
    state::AppState,
};

// ── Request types ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePeerRequest {
    pub peer_url: String,
}

#[derive(Deserialize)]
pub(crate) struct AuthorizeAllowlistBody {
    #[serde(rename = "toolAllowlist")]
    pub tool_allowlist: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct CallbackQuery {
    pub code: String,
    pub state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyCreatePeerRequest {
    pub name: String,
    pub mcp_url: String,
    pub issuer_id: Uuid,
    pub sharing_policy: Option<Value>,
}

// ── Handlers ──────────────────────────────────────────────────────────────────

/// GET /api/v1/peers — list all known peers.
pub async fn list_peers(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Value>, AppError> {
    let repo = PeerRepo::new(state.pool.clone());
    let items = repo
        .list_for_org(ctx.org_id)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(json!({ "items": items })))
}

/// POST /api/v1/peers — begin OAuth federation with a peer.
pub async fn create_peer(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<Value>,
) -> Result<Json<Value>, AppError> {
    // Peer rows are org-scoped, so peer registration is an org-level grant (H-2).
    require_org_permission(&ctx, &state.pool, "peers:manage").await?;
    if req.get("peerUrl").is_none() {
        return create_legacy_peer(state, ctx, req).await;
    }

    let req: CreatePeerRequest = serde_json::from_value(req)
        .map_err(|e| AppError::BadRequest(format!("invalid peer request: {e}")))?;
    if req.peer_url.is_empty() {
        return Err(AppError::BadRequest("peerUrl is required".into()));
    }

    let issuer_id = ensure_local_peer_issuer(&state, ctx.org_id).await?;
    let peer = crate::services::peer::register_peer(
        &state.pool,
        ctx.org_id,
        &peer_name_from_url(&req.peer_url),
        &req.peer_url,
        issuer_id,
        json!({}),
    )
    .await
    .map_err(map_peer_registration_error)?;

    let begin =
        crate::services::peer_oauth::begin_federation(&state, peer.id, &req.peer_url).await?;

    Ok(Json(json!({
        "id": peer.id,
        "status": "pending_oauth",
        "authorizeUrl": begin.authorize_url,
    })))
}

async fn create_legacy_peer(
    state: AppState,
    ctx: AuthContext,
    req: Value,
) -> Result<Json<Value>, AppError> {
    let req: LegacyCreatePeerRequest = serde_json::from_value(req)
        .map_err(|e| AppError::BadRequest(format!("invalid peer request: {e}")))?;
    if req.name.is_empty() {
        return Err(AppError::BadRequest("name is required".into()));
    }
    if req.mcp_url.is_empty() {
        return Err(AppError::BadRequest("mcpUrl is required".into()));
    }

    let sharing_policy = req.sharing_policy.unwrap_or_else(|| json!({}));

    let peer = crate::services::peer::register_peer(
        &state.pool,
        ctx.org_id,
        &req.name,
        &req.mcp_url,
        req.issuer_id,
        sharing_policy,
    )
    .await
    .map_err(map_peer_registration_error)?;

    Ok(Json(
        serde_json::to_value(&peer).map_err(|e| AppError::Internal(e.into()))?,
    ))
}

pub(crate) async fn callback(
    State(state): State<AppState>,
    Query(q): Query<CallbackQuery>,
) -> Result<Redirect, AppError> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "DELETE FROM peer_oauth_pending
         WHERE nonce = $1 AND expires_at > now()
         RETURNING peer_id, code_verifier",
    )
    .bind(&q.state)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.into()))?;
    let (peer_id, code_verifier) =
        row.ok_or_else(|| AppError::BadRequest("invalid or expired state".into()))?;
    let peer = PeerRepo::new(state.pool.clone())
        .get(peer_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::BadRequest("peer not found".into()))?;
    let (discovery, _discovery_url) =
        crate::services::peer_oauth::fetch_peer_discovery(&state, &peer.mcp_url).await?;
    let pending = crate::services::peer_oauth::PendingFederation {
        peer_id,
        peer_url: peer.mcp_url.clone(),
        discovery,
        code_verifier,
        code_challenge: String::new(),
        client_id: peer.oauth_client_id.unwrap_or_default(),
        redirect_uri: format!("{}/api/v1/peers/callback", state.config.oauth_issuer),
        nonce: q.state.clone(),
    };
    crate::services::peer_oauth::complete_callback(&state, &pending, &q.code)
        .await
        .map_err(AppError::Internal)?;
    let _ = fetch_manifest_over_mcp(&state, peer_id).await;
    Ok(Redirect::to(&format!("/#/peers/{peer_id}")))
}

pub(crate) async fn get_manifest(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(peer_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    ensure_peer_in_org(&state, peer_id, ctx.org_id).await?;
    let manifest = fetch_manifest_over_mcp(&state, peer_id)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(manifest))
}

pub(crate) async fn refresh_manifest(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(peer_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    ensure_peer_in_org(&state, peer_id, ctx.org_id).await?;
    let manifest = crate::services::federation::force_refresh_manifest(&state, peer_id, &ctx)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(json!({ "manifest": manifest })))
}

pub(crate) async fn get_session(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(peer_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    ensure_peer_in_org(&state, peer_id, ctx.org_id).await?;
    let peer = PeerRepo::new(state.pool.clone())
        .get(peer_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound("peer not found".into()))?;
    let governor = state
        .peer_governor
        .get(&peer_id)
        .map(|entry| entry.value().snapshot())
        .or_else(|| crate::services::peer_tokens::governor_snapshot(peer_id));
    Ok(Json(json!({
        "peerId": peer_id,
        "sessionStatus": peer.session_status,
        "lastConnectedAt": peer.last_connected_at,
        "lastSessionError": peer.last_session_error,
        "runtimeState": state.peer_sessions.snapshot(peer_id),
        "breaker": governor,
    })))
}

pub(crate) async fn reconnect_session(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(peer_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    ensure_peer_in_org(&state, peer_id, ctx.org_id).await?;
    state.peer_sessions.reconnect(state.clone(), peer_id);
    Ok(Json(json!({ "peerId": peer_id, "status": "connecting" })))
}

pub(crate) async fn authorize_allowlist(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(peer_id): Path<Uuid>,
    Json(body): Json<AuthorizeAllowlistBody>,
) -> Result<Json<Value>, AppError> {
    ensure_peer_in_org(&state, peer_id, ctx.org_id).await?;
    require_org_permission(&ctx, &state.pool, "peers:manage").await?;
    let allowlist = Value::Array(body.tool_allowlist.into_iter().map(Value::String).collect());
    let peer_repo = PeerRepo::new(state.pool.clone());
    peer_repo
        .set_allowlist(peer_id, &allowlist)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(json!({ "id": peer_id, "status": "active" })))
}

pub(crate) async fn delete_peer(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(peer_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    ensure_peer_in_org(&state, peer_id, ctx.org_id).await?;
    require_org_permission(&ctx, &state.pool, "peers:manage").await?;
    let peer_repo = PeerRepo::new(state.pool.clone());
    peer_repo
        .set_status(peer_id, "revoked")
        .await
        .map_err(AppError::Internal)?;
    WorkspacePeerBindingRepo::new(state.pool.clone())
        .set_inactive_for_peer(ctx.org_id, peer_id)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(json!({ "ok": true })))
}

/// POST /api/v1/workspaces/:id/peers/:peerId/subscribe — subscribe a workspace to a peer.
/// Creates the mcp_client connector in the workspace and triggers a first poll.
pub async fn subscribe_peer(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path((workspace_id, peer_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    ensure_workspace_and_peer_in_org(&state, workspace_id, peer_id, ctx.org_id).await?;
    // Binding a peer into a workspace is workspace-scoped peers:manage
    // (workspace admins pass via the `admin` short-circuit).
    require_permission(&ctx, &state.pool, workspace_id, "peers:manage").await?;
    let peer_repo = PeerRepo::new(state.pool.clone());
    let peer = peer_repo
        .get(peer_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::BadRequest(format!("peer {} not found", peer_id)))?
        // Subscribe happens in this workspace's scope, so the whoami handshake
        // below must present this workspace's pre-broker credential (#19).
        .scoped_to(workspace_id);

    if peer.status != crate::models::PeerStatus::Active {
        return Err(AppError::BadRequest(format!(
            "peer {} is not active (current status: {:?})",
            peer_id, peer.status
        )));
    }

    let connector = auto_create_connector_for_peer(&state.pool, workspace_id, &peer)
        .await
        .map_err(AppError::Internal)?;

    let binding = match crate::services::workspace_peer_binding::bind_on_subscribe(
        &state,
        workspace_id,
        &peer,
    )
    .await
    {
        Ok(binding) => Some(binding),
        Err(e) => {
            tracing::warn!(
                error = %e,
                workspace_id = %workspace_id,
                peer_id = %peer.id,
                "bind_on_subscribe failed; subscribe continues without binding"
            );
            None
        }
    };

    // Only trigger the first poll once an Active binding exists: the connector resolves
    // its poll scope from the binding's foreign_workspace_id and now fails closed without
    // one, so polling before the binding is Active would be unscoped/erroring work.
    let binding_active = matches!(
        &binding,
        Some(b) if b.status == crate::models::BindingStatus::Active
    );
    if binding_active {
        trigger_first_poll(&state, connector.id);
    }

    Ok(Json(json!({
        "connector": connector,
        "binding": binding,
        "firstPollDeferred": !binding_active,
    })))
}

pub(crate) async fn ensure_peer_in_org(
    state: &AppState,
    peer_id: Uuid,
    org_id: Uuid,
) -> Result<(), AppError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM peers WHERE id = $1 AND org_id = $2)")
            .bind(peer_id)
            .bind(org_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.into()))?;
    if !exists {
        return Err(AppError::NotFound("peer not found".into()));
    }
    Ok(())
}

pub(crate) async fn ensure_workspace_and_peer_in_org(
    state: &AppState,
    workspace_id: Uuid,
    peer_id: Uuid,
    org_id: Uuid,
) -> Result<(), AppError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM workspaces w, peers p
            WHERE w.id = $1 AND p.id = $2
              AND w.org_id = $3 AND p.org_id = $3
         )",
    )
    .bind(workspace_id)
    .bind(peer_id)
    .bind(org_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.into()))?;
    if !exists {
        return Err(AppError::NotFound("workspace or peer not found".into()));
    }
    Ok(())
}

/// Spawn a background task to create streams and poll them for the first time.
fn trigger_first_poll(state: &AppState, connector_id: Uuid) {
    let pool = state.pool.clone();
    tokio::spawn(async move {
        if let Err(e) = first_poll_connector(&pool, connector_id).await {
            tracing::warn!(connector_id = %connector_id, error = %e, "first poll failed");
        }
    });
}

async fn first_poll_connector(pool: &sqlx::PgPool, connector_id: Uuid) -> anyhow::Result<()> {
    use crate::connectors::build_from_row_with_pool;
    use crate::repos::StreamEventRepo;

    let connector_repo = ConnectorRepo::new(pool.clone());
    let stream_repo = StreamRepo::new(pool.clone());
    let event_repo = StreamEventRepo::new(pool.clone());

    let connector = connector_repo
        .get(connector_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("connector {} not found", connector_id))?;

    let impl_ = build_from_row_with_pool(&connector, pool.clone())?;
    let descriptors = impl_.default_streams().await?;

    for desc in descriptors {
        let stream = stream_repo
            .upsert_named(connector_id, &desc.name, desc.schema, desc.view_config)
            .await?;

        let poll_result = impl_.poll(&desc.name, None).await?;
        for event in poll_result.events {
            event_repo
                .insert_if_absent(stream.id, event.payload, event.observed_at)
                .await?;
        }
    }

    Ok(())
}

async fn ensure_local_peer_issuer(state: &AppState, org_id: Uuid) -> Result<Uuid, AppError> {
    sqlx::query_scalar(
        "INSERT INTO trust_issuers (org_id, issuer_url, audience, jwks_uri, claim_mapping)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (org_id, issuer_url, audience) DO UPDATE
         SET jwks_uri = trust_issuers.jwks_uri
         RETURNING id",
    )
    .bind(org_id)
    .bind(&state.config.oauth_issuer)
    .bind("mcp")
    .bind("local-peer-federation")
    .bind(json!({ "sub": "sub" }))
    .fetch_one(&state.pool)
    .await
    .map_err(|e| AppError::Internal(e.into()))
}

/// Human-readable peer name derived from its MCP URL.
///
/// The port is part of the name whenever it is present and not the scheme's
/// default — `Url::port()` returns `None` in both of the other cases — because
/// `peers_org_id_name_key UNIQUE (org_id, name)` makes the name the identity of
/// the peer, and two services behind one hostname on different ports are two
/// peers. Peers already registered on a default-port URL keep the bare host they
/// were named with, so nothing existing is renamed.
fn peer_name_from_url(peer_url: &str) -> String {
    reqwest::Url::parse(peer_url)
        .ok()
        .and_then(|url| {
            let host = url.host_str().filter(|host| !host.is_empty())?;
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        })
        .unwrap_or_else(|| peer_url.to_owned())
}

fn map_peer_registration_error(e: anyhow::Error) -> AppError {
    // Alternate Display walks the whole chain: `PeerRepo::insert` wraps the sqlx
    // error in `.context("failed to insert peer")`, so the constraint violation
    // is only visible below the top-level message.
    let msg = format!("{e:#}");
    if msg.contains("unique") || msg.contains("duplicate") {
        AppError::BadRequest("peer URL already registered".into())
    } else if msg.contains("not found") || msg.contains("issuer_id") {
        AppError::BadRequest(msg)
    } else {
        AppError::Internal(e)
    }
}

/// Contract §8.1 page cap, same as `federation::paginated_list` and
/// `peer_panels::list_peer_resources`: a peer returning an endless cursor is
/// truncated rather than followed forever.
const MANIFEST_MAX_PAGES: usize = 50;

async fn fetch_manifest_over_mcp(state: &AppState, peer_id: Uuid) -> anyhow::Result<Value> {
    let peer_repo = PeerRepo::new(state.pool.clone());
    let peer = peer_repo
        .get(peer_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("peer {peer_id} not found"))?;

    if peer.status != crate::models::PeerStatus::PendingAllowlist {
        anyhow::bail!("peer is not pending allowlist");
    }

    let endpoint = peer.mcp_url.trim_end_matches('/');
    let mut cursor: Option<Value> = None;
    let mut tools: Vec<Value> = Vec::new();

    // Contract §8.1: follow `nextCursor` on every list path. The operator decides
    // the allowlist from this response, so a peer whose tools span more than one
    // page must not have the rest of them hidden from that decision.
    for page in 0..MANIFEST_MAX_PAGES {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({ "cursor": cursor }))
            .unwrap_or(Value::Null);
        let request_id = crate::services::peer_tokens::next_request_id();
        let response = crate::services::peer_tokens::send_mcp_request(
            &state.pool,
            &state.http,
            &peer,
            endpoint,
            &json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "tools/list",
                "params": params
            }),
        )
        .await?
        .error_for_status()?;
        let message =
            crate::services::peer_tokens::read_jsonrpc_reply(response, &request_id).await?;
        if let Some(err) = message.get("error").filter(|value| !value.is_null()) {
            anyhow::bail!("peer MCP error on tools/list: {err}");
        }
        let result = message.get("result").cloned().unwrap_or(Value::Null);
        if let Some(items) = result.get("tools").and_then(Value::as_array) {
            tools.extend(items.iter().cloned());
        }

        cursor = crate::services::peer_panels::next_cursor(&result);
        if cursor.is_none() {
            break;
        }
        if page + 1 == MANIFEST_MAX_PAGES {
            tracing::warn!(
                peer_id = %peer.id,
                "peer manifest tools/list hit page cap ({MANIFEST_MAX_PAGES}); truncating results"
            );
        }
    }

    Ok(json!({ "tools": tools }))
}
