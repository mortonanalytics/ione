use anyhow::Context;
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::{
    models::{BindingStatus, WorkspacePeerBinding},
    rls::org_scoped_tx,
    services::workspace_peer_binding::WhoamiResponse,
};

/// Every method runs inside `rls::org_scoped_tx` for the caller's org: the
/// org-isolation policy on `workspace_peer_bindings` filters every read and
/// rejects every write made without that context.
pub struct WorkspacePeerBindingRepo {
    pool: PgPool,
}

impl WorkspacePeerBindingRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn upsert_from_subscribe(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        peer_id: Uuid,
        whoami: Option<&WhoamiResponse>,
    ) -> anyhow::Result<WorkspacePeerBinding> {
        let (
            foreign_tenant_id,
            foreign_tenant_name,
            foreign_workspace_id,
            foreign_user_id,
            foreign_user_email,
            foreign_roles,
            status,
        ) = match whoami {
            Some(w) => (
                w.foreign_tenant_id.as_str(),
                w.foreign_tenant_name.as_deref(),
                w.foreign_workspace_id.as_deref(),
                w.foreign_user_id.as_deref(),
                w.foreign_user_email.as_deref(),
                w.foreign_roles.clone(),
                BindingStatus::Active,
            ),
            None => (
                "",
                None,
                None,
                None,
                None,
                Vec::new(),
                BindingStatus::Pending,
            ),
        };

        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let binding = sqlx::query_as::<_, WorkspacePeerBinding>(
            "INSERT INTO workspace_peer_bindings
               (workspace_id, peer_id, foreign_tenant_id, foreign_tenant_name,
                foreign_workspace_id, foreign_user_id, foreign_user_email,
                foreign_roles, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (workspace_id, peer_id) DO UPDATE SET
                foreign_tenant_name = CASE
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' OR workspace_peer_bindings.foreign_tenant_id = EXCLUDED.foreign_tenant_id
                    THEN EXCLUDED.foreign_tenant_name
                    ELSE workspace_peer_bindings.foreign_tenant_name
                END,
                foreign_workspace_id = CASE
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' OR workspace_peer_bindings.foreign_tenant_id = EXCLUDED.foreign_tenant_id
                    THEN EXCLUDED.foreign_workspace_id
                    ELSE workspace_peer_bindings.foreign_workspace_id
                END,
                foreign_user_id = CASE
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' OR workspace_peer_bindings.foreign_tenant_id = EXCLUDED.foreign_tenant_id
                    THEN EXCLUDED.foreign_user_id
                    ELSE workspace_peer_bindings.foreign_user_id
                END,
                foreign_user_email = CASE
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' OR workspace_peer_bindings.foreign_tenant_id = EXCLUDED.foreign_tenant_id
                    THEN EXCLUDED.foreign_user_email
                    ELSE workspace_peer_bindings.foreign_user_email
                END,
                foreign_roles = CASE
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' OR workspace_peer_bindings.foreign_tenant_id = EXCLUDED.foreign_tenant_id
                    THEN EXCLUDED.foreign_roles
                    ELSE workspace_peer_bindings.foreign_roles
                END,
                foreign_tenant_id = CASE
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' THEN EXCLUDED.foreign_tenant_id
                    ELSE workspace_peer_bindings.foreign_tenant_id
                END,
                status = CASE
                    WHEN EXCLUDED.foreign_tenant_id = '' THEN workspace_peer_bindings.status
                    WHEN workspace_peer_bindings.foreign_tenant_id = '' OR workspace_peer_bindings.foreign_tenant_id = EXCLUDED.foreign_tenant_id
                    THEN 'active'::binding_status
                    ELSE 'conflict'::binding_status
                END,
                whoami_refreshed_at = now()
             RETURNING id, org_id, workspace_id, peer_id, foreign_tenant_id,
                       foreign_tenant_name, foreign_workspace_id, foreign_user_id,
                       foreign_user_email, foreign_roles, scope, status,
                       whoami_refreshed_at, created_at, updated_at",
        )
        .bind(workspace_id)
        .bind(peer_id)
        .bind(foreign_tenant_id)
        .bind(foreign_tenant_name)
        .bind(foreign_workspace_id)
        .bind(foreign_user_id)
        .bind(foreign_user_email)
        .bind(foreign_roles)
        .bind(status)
        .fetch_one(&mut *tx)
        .await
        .context("failed to upsert workspace peer binding")?;
        tx.commit()
            .await
            .context("failed to commit binding upsert")?;
        Ok(binding)
    }

    pub async fn get_by_workspace_peer(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        peer_id: Uuid,
    ) -> anyhow::Result<Option<WorkspacePeerBinding>> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let binding = sqlx::query_as::<_, WorkspacePeerBinding>(sqlx::AssertSqlSafe(
            select_binding_sql("WHERE workspace_id = $1 AND peer_id = $2 AND org_id = $3"),
        ))
        .bind(workspace_id)
        .bind(peer_id)
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to get workspace peer binding")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(binding)
    }

    pub async fn list_by_workspace(
        &self,
        workspace_id: Uuid,
        org_id: Uuid,
    ) -> anyhow::Result<Vec<WorkspacePeerBinding>> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let bindings = sqlx::query_as::<_, WorkspacePeerBinding>(
            sqlx::AssertSqlSafe(select_binding_sql(
                "WHERE b.workspace_id = $1
                   AND EXISTS (SELECT 1 FROM workspaces w WHERE w.id = b.workspace_id AND w.org_id = $2)",
            )),
        )
        .bind(workspace_id)
        .bind(org_id)
        .fetch_all(&mut *tx)
        .await
        .context("failed to list workspace peer bindings")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(bindings)
    }

    pub async fn list_by_peer(
        &self,
        peer_id: Uuid,
        org_id: Uuid,
    ) -> anyhow::Result<Vec<WorkspacePeerBinding>> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let bindings = sqlx::query_as::<_, WorkspacePeerBinding>(
            sqlx::AssertSqlSafe(select_binding_sql(
                "WHERE b.peer_id = $1
                   AND EXISTS (SELECT 1 FROM peers p WHERE p.id = b.peer_id AND p.org_id = $2)
                   AND EXISTS (SELECT 1 FROM workspaces w WHERE w.id = b.workspace_id AND w.org_id = $2)",
            )),
        )
        .bind(peer_id)
        .bind(org_id)
        .fetch_all(&mut *tx)
        .await
        .context("failed to list peer bindings")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(bindings)
    }

    /// Returns all active Peer records that have an active binding to `workspace_id`
    /// within `org_id`. Used by the map-layer fan-out service.
    ///
    /// Each handle is tagged with `workspace_scope = workspace_id` so outbound MCP
    /// auth resolves the pre-broker per-(workspace, peer) credential for exactly
    /// this workspace and no other.
    pub async fn list_active_peers_for_workspace(
        &self,
        workspace_id: Uuid,
        org_id: Uuid,
    ) -> anyhow::Result<Vec<crate::models::Peer>> {
        let columns = crate::models::Peer::columns_aliased("p");
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let peers = sqlx::query_as::<_, crate::models::Peer>(sqlx::AssertSqlSafe(format!(
            "SELECT {columns}
             FROM workspace_peer_bindings b
             JOIN peers p ON p.id = b.peer_id
             WHERE b.workspace_id = $1
               AND b.status = 'active'
               AND p.status = 'active'
               AND p.org_id = $2
               AND EXISTS (
                   SELECT 1 FROM workspaces w WHERE w.id = b.workspace_id AND w.org_id = $2
               )
             ORDER BY b.created_at DESC"
        )))
        .bind(workspace_id)
        .bind(org_id)
        .fetch_all(&mut *tx)
        .await
        .context("failed to list active peers for workspace")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(peers
            .into_iter()
            .map(|peer| peer.scoped_to(workspace_id))
            .collect())
    }

    pub async fn get_by_id_org_scoped(
        &self,
        id: Uuid,
        org_id: Uuid,
    ) -> anyhow::Result<Option<WorkspacePeerBinding>> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let binding = sqlx::query_as::<_, WorkspacePeerBinding>(
            sqlx::AssertSqlSafe(select_binding_sql(
                "WHERE b.id = $1
                   AND EXISTS (SELECT 1 FROM workspaces w WHERE w.id = b.workspace_id AND w.org_id = $2)",
            )),
        )
        .bind(id)
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to get org-scoped binding")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(binding)
    }

    pub async fn create_manual(
        &self,
        workspace_id: Uuid,
        peer_id: Uuid,
        org_id: Uuid,
        foreign_tenant_id: &str,
        foreign_workspace_id: Option<&str>,
        scope: Value,
    ) -> anyhow::Result<WorkspacePeerBinding> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM workspaces w, peers p
                WHERE w.id = $1 AND p.id = $2
                  AND w.org_id = $3 AND p.org_id = $3
                  AND p.status = 'active'::peer_status
             )",
        )
        .bind(workspace_id)
        .bind(peer_id)
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to validate binding ownership")?;
        if !allowed {
            anyhow::bail!("binding target not found");
        }
        let duplicate_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM workspace_peer_bindings
                WHERE workspace_id = $1 AND peer_id = $2
             )",
        )
        .bind(workspace_id)
        .bind(peer_id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check duplicate workspace peer binding")?;
        if duplicate_exists {
            anyhow::bail!("duplicate workspace peer binding");
        }

        let binding = sqlx::query_as::<_, WorkspacePeerBinding>(
            "INSERT INTO workspace_peer_bindings
               (workspace_id, peer_id, foreign_tenant_id, foreign_workspace_id, scope, status)
             VALUES ($1, $2, $3, $4, $5, 'active'::binding_status)
             RETURNING id, org_id, workspace_id, peer_id, foreign_tenant_id,
                       foreign_tenant_name, foreign_workspace_id, foreign_user_id,
                       foreign_user_email, foreign_roles, scope, status,
                       whoami_refreshed_at, created_at, updated_at",
        )
        .bind(workspace_id)
        .bind(peer_id)
        .bind(foreign_tenant_id)
        .bind(foreign_workspace_id)
        .bind(scope)
        .fetch_one(&mut *tx)
        .await
        .context("failed to create manual workspace peer binding")?;
        tx.commit()
            .await
            .context("failed to commit binding create")?;
        Ok(binding)
    }

    pub async fn patch(
        &self,
        id: Uuid,
        org_id: Uuid,
        foreign_tenant_id: Option<&str>,
        foreign_workspace_id: Option<Option<&str>>,
        scope: Option<Value>,
    ) -> anyhow::Result<Option<WorkspacePeerBinding>> {
        let Some(current) = self.get_by_id_org_scoped(id, org_id).await? else {
            return Ok(None);
        };

        let next_tenant = foreign_tenant_id.unwrap_or(&current.foreign_tenant_id);
        let next_workspace =
            foreign_workspace_id.unwrap_or(current.foreign_workspace_id.as_deref());
        let next_scope = scope.unwrap_or(current.scope);
        let next_status = if current.status == BindingStatus::Pending && !next_tenant.is_empty() {
            BindingStatus::Active
        } else {
            current.status
        };

        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let binding = sqlx::query_as::<_, WorkspacePeerBinding>(
            "UPDATE workspace_peer_bindings
             SET foreign_tenant_id = $2,
                 foreign_workspace_id = $3,
                 scope = $4,
                 status = $5
             WHERE id = $1
             RETURNING id, org_id, workspace_id, peer_id, foreign_tenant_id,
                       foreign_tenant_name, foreign_workspace_id, foreign_user_id,
                       foreign_user_email, foreign_roles, scope, status,
                       whoami_refreshed_at, created_at, updated_at",
        )
        .bind(id)
        .bind(next_tenant)
        .bind(next_workspace)
        .bind(next_scope)
        .bind(next_status)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to patch workspace peer binding")?;
        tx.commit()
            .await
            .context("failed to commit binding patch")?;
        Ok(binding)
    }

    pub async fn delete_by_id_org_scoped(&self, id: Uuid, org_id: Uuid) -> anyhow::Result<bool> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let result = sqlx::query(
            "DELETE FROM workspace_peer_bindings b
             WHERE b.id = $1
               AND EXISTS (SELECT 1 FROM workspaces w WHERE w.id = b.workspace_id AND w.org_id = $2)",
        )
        .bind(id)
        .bind(org_id)
        .execute(&mut *tx)
        .await
        .context("failed to delete workspace peer binding")?;
        tx.commit()
            .await
            .context("failed to commit binding delete")?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn apply_whoami_refresh(
        &self,
        id: Uuid,
        org_id: Uuid,
        whoami: &WhoamiResponse,
    ) -> anyhow::Result<Option<(WorkspacePeerBinding, bool)>> {
        let Some(current) = self.get_by_id_org_scoped(id, org_id).await? else {
            return Ok(None);
        };
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let drift = !current.foreign_tenant_id.is_empty()
            && current.foreign_tenant_id != whoami.foreign_tenant_id;
        if drift {
            let row = sqlx::query_as::<_, WorkspacePeerBinding>(
                "UPDATE workspace_peer_bindings
                 SET status = 'conflict'::binding_status,
                     whoami_refreshed_at = now()
                 WHERE id = $1
                 RETURNING id, org_id, workspace_id, peer_id, foreign_tenant_id,
                           foreign_tenant_name, foreign_workspace_id, foreign_user_id,
                           foreign_user_email, foreign_roles, scope, status,
                           whoami_refreshed_at, created_at, updated_at",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .context("failed to mark binding conflict")?;
            tx.commit()
                .await
                .context("failed to commit binding refresh")?;
            return Ok(Some((row, true)));
        }

        let row = sqlx::query_as::<_, WorkspacePeerBinding>(
            "UPDATE workspace_peer_bindings
             SET foreign_tenant_id = $2,
                 foreign_tenant_name = $3,
                 foreign_workspace_id = $4,
                 foreign_user_id = $5,
                 foreign_user_email = $6,
                 foreign_roles = $7,
                 status = 'active'::binding_status,
                 whoami_refreshed_at = now()
             WHERE id = $1
             RETURNING id, org_id, workspace_id, peer_id, foreign_tenant_id,
                       foreign_tenant_name, foreign_workspace_id, foreign_user_id,
                       foreign_user_email, foreign_roles, scope, status,
                       whoami_refreshed_at, created_at, updated_at",
        )
        .bind(id)
        .bind(&whoami.foreign_tenant_id)
        .bind(&whoami.foreign_tenant_name)
        .bind(&whoami.foreign_workspace_id)
        .bind(&whoami.foreign_user_id)
        .bind(&whoami.foreign_user_email)
        .bind(&whoami.foreign_roles)
        .fetch_one(&mut *tx)
        .await
        .context("failed to refresh workspace peer binding")?;
        tx.commit()
            .await
            .context("failed to commit binding refresh")?;
        Ok(Some((row, false)))
    }

    pub async fn set_inactive_for_peer(&self, org_id: Uuid, peer_id: Uuid) -> anyhow::Result<u64> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let result = sqlx::query(
            "UPDATE workspace_peer_bindings
             SET status = 'inactive'::binding_status
             WHERE peer_id = $1
               AND org_id = $2
               AND status <> 'inactive'::binding_status",
        )
        .bind(peer_id)
        .bind(org_id)
        .execute(&mut *tx)
        .await
        .context("failed to inactivate peer bindings")?;
        tx.commit()
            .await
            .context("failed to commit binding inactivation")?;
        Ok(result.rows_affected())
    }

    pub async fn peer_for_binding(&self, id: Uuid, org_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let row = sqlx::query(
            "SELECT b.peer_id
             FROM workspace_peer_bindings b
             JOIN workspaces w ON w.id = b.workspace_id
             WHERE b.id = $1 AND w.org_id = $2",
        )
        .bind(id)
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to get peer for binding")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(row.map(|r| r.get("peer_id")))
    }

    /// Whether this workspace has an active binding to this peer.
    pub async fn is_active(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        peer_id: Uuid,
    ) -> anyhow::Result<bool> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let active = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1
                FROM workspace_peer_bindings b
                JOIN workspaces w ON w.id = b.workspace_id
                JOIN peers p ON p.id = b.peer_id
                WHERE b.workspace_id = $1
                  AND b.peer_id = $2
                  AND b.status = 'active'
                  AND w.org_id = $3
                  AND p.org_id = $3
             )",
        )
        .bind(workspace_id)
        .bind(peer_id)
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check workspace peer binding status")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(active)
    }

    /// Whether this workspace has an active binding to any active peer.
    pub async fn has_active_peer(&self, org_id: Uuid, workspace_id: Uuid) -> anyhow::Result<bool> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let exists = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM workspace_peer_bindings b
                JOIN peers p ON p.id = b.peer_id
                WHERE b.workspace_id = $1 AND b.org_id = $2
                  AND b.status = 'active' AND p.status = 'active'
             )",
        )
        .bind(workspace_id)
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check for an active peer binding")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(exists)
    }

    /// The foreign tenant of the peer's most recently refreshed active binding.
    pub async fn canonical_foreign_tenant(
        &self,
        org_id: Uuid,
        peer_id: Uuid,
    ) -> anyhow::Result<Option<String>> {
        let mut tx = org_scoped_tx(&self.pool, org_id).await?;
        let tenant = sqlx::query_scalar(
            "SELECT foreign_tenant_id
             FROM workspace_peer_bindings
             WHERE peer_id = $1 AND org_id = $2
               AND status = 'active' AND foreign_tenant_id <> ''
             ORDER BY whoami_refreshed_at DESC NULLS LAST, created_at DESC
             LIMIT 1",
        )
        .bind(peer_id)
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to read the peer's foreign tenant")?;
        tx.commit().await.context("failed to commit binding read")?;
        Ok(tenant)
    }
}

fn select_binding_sql(where_clause: &str) -> String {
    format!(
        "SELECT b.id, b.org_id, b.workspace_id, b.peer_id, b.foreign_tenant_id,
                b.foreign_tenant_name, b.foreign_workspace_id, b.foreign_user_id,
                b.foreign_user_email, b.foreign_roles, b.scope, b.status,
                b.whoami_refreshed_at, b.created_at, b.updated_at
         FROM workspace_peer_bindings b
         {where_clause}
         ORDER BY b.created_at DESC"
    )
}
