//! The connection application code runs on in tests: the restricted `ione_app`
//! role, on the same database the suite's own pool is connected to.
//!
//! A suite's own pool is the owner's (`DATABASE_URL`, normally `ione`), which
//! migrates, truncates and writes fixtures for any org. The application under
//! test must not get that pool: `ione` is SUPERUSER, so row security never
//! applies to it and a query that forgot its org context would still pass.

use sqlx::{postgres::PgPoolOptions, PgPool};

/// Fixed by migration 0050.
const RUNTIME_ROLE: &str = "ione_app";
const RUNTIME_PASSWORD: &str = "ione_app";

pub async fn runtime_pool(owner: &PgPool) -> PgPool {
    let options = owner
        .connect_options()
        .as_ref()
        .clone()
        .username(RUNTIME_ROLE)
        .password(RUNTIME_PASSWORD);
    PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .expect("failed to connect to Postgres as ione_app")
}
