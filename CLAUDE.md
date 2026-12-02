# CLAUDE.md — IONe

## What this is
IONe is a **pre-alpha** single Rust binary (axum + tokio + sqlx/Postgres 16 +
pgvector) with a static UI (`static/`), serving as the MCP-based federation
substrate underneath GroundPulse and TerraYield: brokered identity (OIDC/SAML),
signed webhook ingress, generator↔adversarial LLM loop with human approval +
audit, and a ref-rendering UX shell. It is **OSS engineering infrastructure,
not a standalone product** — no standalone GTM.

Canonical design: `md/design/ione-substrate.md` (integration-fabric framing).
App-integration contract: `md/design/app-integration-playbook.md`.
IONe is domain-agnostic federation infrastructure, not a geospatial product. Sonicata
(`../sonicata`) is a separate product that draws on IONe and relay; never put product
or GTM framing into this repo.

Preserve node and tenant boundaries, audit events, auth policy, migration safety, and
the static UI/API contract. Changes shared with TerraYield (`../eo_ag`) need matching
issue-level interface contracts in both repos before either side changes.

## Quickstart
```bash
cp .env.example .env          # sets IONE_SEED_DEMO=1 (demo workspace)
docker compose up -d postgres minio
cargo sqlx database create
cargo sqlx migrate run
cargo run --release           # http://localhost:3000
```
Two-node federation demo: `./scripts/demo.sh` (nodes on :3000 and :3001).

## Tests
```bash
# Cheap unit path:
cargo test --test phase01_chat

# Integration: live Postgres, serial, #[ignore]-gated:
DATABASE_URL=postgres://ione:ione@localhost:5433/ione \
  IONE_SKIP_LIVE=1 \
  cargo test -- --ignored --test-threads=1

# Playwright e2e:
npm run test:e2e

# Everything CI runs, under CI's environment (suite list and env block are
# read out of ci.yml, so the mirror cannot drift from it):
./scripts/ci-mirror.sh [--with-e2e]
```
Unset `IONE_SKIP_LIVE` to exercise live Ollama generator/critic/router paths.

## Automation loops
Three loops, each driven by a skill in `.agents/skills/` (symlinked into
`.claude/skills/`). The builder runs from a local launchd job
(`~/.local/bin/ione-loop.sh`); cloud routines can't push here because the Claude
GitHub App isn't installed on the `mortonanalytics` account. Don't propose re-linking it.

| Skill | Cadence | Writes |
|---|---|---|
| `ione-scout` | Mon, Thu | `research-candidate` issues — OLAP, OLTP, data connections, federated data, edge, app support |
| `ione-triage` | Mon, Wed, Fri | reproduces inbound `bug` reports into `bug-candidate` issues |
| `ione-backlog` | Mon, Wed, Fri | one `backlog-ready` issue → `automation-pr` → green CI → squash merge |

The loop is autonomous end to end. `auto-backlog-ready.yml` promotes
`bug-candidate` and `research-candidate` to `backlog-ready`, and the builder
merges its own PR once CI is green. Nothing waits on a human.

Green CI is the only merge authority — no merging on red or pending checks, no
admin override, and no deploy, release, or version bump from any loop. The
issue body is the specification, since nobody reads it before the change lands.

Ryan steers by filing issues. Hold labels (`deferred`, `needs-human-auth`,
`blocked-on-infra`) keep an issue out of the loop, and only Ryan applies them.
A red `main` is fixed before any new work.

Change only what the issue names, by a measured step; never swing to the opposite
extreme. Commit by explicit paths, never `git add -A`. Run local gates first and push
once. Test sign-ups use test-domain or plus-alias addresses the backend verifies itself;
never route logins or verification emails through Ryan.

Enforcement lives in CI, not in skill prose:

| Workflow | Enforces |
|---|---|
| branch protection on `main` | every CI check green before merge, admins included — this is what makes "green CI is the only merge authority" true rather than promised |
| `pr-issue-link.yml` | every PR cites `Closes #N`, a resolvable `Refs #N`, or `no-issue: <reason>` |
| `auto-merge.yml` | arms auto-merge at PR open, so the builder can exit instead of waiting out CI inside its run |
| `loop-liveness.yml` | opens an issue when work is ready and nothing has merged in 7 days |
| `audit.yml` + `dependabot.yml` | advisories against `Cargo.lock` and weekly bumps across cargo, npm, actions, docker |
| `scripts/check-migrations-immutable.sh` (in CI) | migrations are append-only — editing an applied one breaks every existing database's checksum |

## Secrets
`IONE_TOKEN_KEY` / `IONE_WEBHOOK_SECRET_KEY` live in `.env` (gitignored).
Never commit `.env` or embed key values in settings/permissions entries.
