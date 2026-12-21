// ABOUTME: Issues and validates short-lived opaque download tickets for private Terraform repos.
// ABOUTME: Stores only SHA-256 ticket hashes bound to repository, principal, token scope, and path.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Duration, Utc};
use nr_core::{
    database::entities::user::{UserSafeData, UserType, auth_token::AuthToken},
    user::permissions::{
        HasPermissions, RepositoryActions, does_user_and_token_have_repository_action,
    },
};
use rand::RngCore as _;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::repository::RepositoryAuthentication;
use nr_core::repository::Visibility;

pub(crate) fn requires_ticket(visibility: Visibility, enabled: bool) -> bool {
    enabled || matches!(visibility, Visibility::Private | Visibility::Hidden)
}

use super::{
    paths::{TerraformRequest, parse_terraform_request},
    signing::sha256_hex,
};

/// Download ticket lifetime in seconds (10 minutes).
pub const TICKET_TTL_SECONDS: i64 = 600;

/// Database-backed record returned after validating a Terraform download ticket.
#[derive(Debug, Clone, FromRow)]
pub struct ValidatedTicket {
    pub id: Uuid,
    pub repository_id: Uuid,
    pub user_id: Option<i32>,
    pub auth_token_id: Option<i32>,
    pub artifact_path: String,
}

/// Generates a cryptographically random opaque base64url ticket string.
pub fn generate_opaque_ticket() -> String {
    let mut raw = [0u8; 32];
    rand::rng().fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

/// Hashes an opaque ticket string with SHA-256 for storage and lookup.
pub fn hash_ticket(ticket: &str) -> String {
    sha256_hex(ticket.as_bytes())
}

/// Extracts the `ticket` query parameter from a raw URI query string.
pub fn extract_ticket_from_query(query: Option<&str>) -> Option<String> {
    let query = query?;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == "ticket" && !value.is_empty() {
            return Some(value.into_owned());
        }
    }
    None
}

/// Returns true only for Terraform artifact GET/HEAD paths eligible for download tickets.
pub fn is_terraform_ticket_artifact_path(path: &str) -> bool {
    matches!(
        parse_terraform_request(path),
        Ok(TerraformRequest::MirrorDownload(..)
            | TerraformRequest::RegistryArchive { .. }
            | TerraformRequest::RegistryShasums { .. }
            | TerraformRequest::RegistrySignature { .. })
    )
}

/// Mints a download ticket bound to the repository, authenticated principal, token scope, and path.
pub async fn mint_ticket(
    database: &PgPool,
    repository_id: Uuid,
    user_id: Option<i32>,
    auth_token_id: Option<i32>,
    artifact_path: &str,
) -> Result<String, sqlx::Error> {
    let ticket = generate_opaque_ticket();
    let token_hash = hash_ticket(&ticket);
    let expires_at = (Utc::now() + Duration::seconds(TICKET_TTL_SECONDS)).fixed_offset();
    let normalized_path = artifact_path.trim_matches('/').to_string();

    sqlx::query(
        r#"
        INSERT INTO terraform_download_tickets (
            id, token_hash, repository_id, user_id, auth_token_id, artifact_path, expires_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(token_hash)
    .bind(repository_id)
    .bind(user_id)
    .bind(auth_token_id)
    .bind(normalized_path)
    .bind(expires_at)
    .execute(database)
    .await?;

    Ok(ticket)
}

/// Mints a download ticket when anonymous reads are restricted; returns `None` for public repos.
pub async fn mint_ticket_if_private(
    database: &PgPool,
    repository_id: Uuid,
    required: bool,
    authentication: &RepositoryAuthentication,
    artifact_path: &str,
) -> Result<Option<String>, sqlx::Error> {
    if !required {
        return Ok(None);
    }
    let (user_id, auth_token_id) = match authentication {
        RepositoryAuthentication::AuthToken(token, user)
        | RepositoryAuthentication::Basic(Some(token), user) => (Some(user.id), Some(token.id)),
        RepositoryAuthentication::Session(_, user)
        | RepositoryAuthentication::Basic(None, user) => (Some(user.id), None),
        _ => (None, None),
    };
    let Some(user_id) = user_id else {
        return Ok(None);
    };
    let ticket = mint_ticket(
        database,
        repository_id,
        Some(user_id),
        auth_token_id,
        artifact_path,
    )
    .await?;
    Ok(Some(ticket))
}

/// Validates a ticket for the given repository and exact artifact path.
/// Consumes the ticket atomically on GET (`consume = true`) while preserving HEAD checks.
pub async fn validate_and_maybe_consume_ticket(
    database: &PgPool,
    repository_id: Uuid,
    artifact_path: &str,
    ticket: &str,
    consume: bool,
) -> Result<Option<ValidatedTicket>, sqlx::Error> {
    let token_hash = hash_ticket(ticket);
    let normalized_path = artifact_path.trim_matches('/');

    let row = if consume {
        sqlx::query_as::<_, ValidatedTicket>(
            r#"
            UPDATE terraform_download_tickets
            SET consumed_at = NOW()
            WHERE token_hash = $1
              AND repository_id = $2
              AND artifact_path = $3
              AND consumed_at IS NULL
              AND expires_at > NOW()
            RETURNING id, repository_id, user_id, auth_token_id, artifact_path
            "#,
        )
        .bind(token_hash)
        .bind(repository_id)
        .bind(normalized_path)
        .fetch_optional(database)
        .await?
    } else {
        sqlx::query_as::<_, ValidatedTicket>(
            r#"
            SELECT id, repository_id, user_id, auth_token_id, artifact_path
            FROM terraform_download_tickets
            WHERE token_hash = $1
              AND repository_id = $2
              AND artifact_path = $3
              AND consumed_at IS NULL
              AND expires_at > NOW()
            "#,
        )
        .bind(token_hash)
        .bind(repository_id)
        .bind(normalized_path)
        .fetch_optional(database)
        .await?
    };

    Ok(row)
}

/// Rechecks that the repository, user, and (if present) auth token still permit reads.
pub async fn recheck_ticket_permissions(
    database: &PgPool,
    ticket: &ValidatedTicket,
) -> Result<bool, sqlx::Error> {
    let repo_active: Option<bool> =
        sqlx::query_scalar("SELECT active FROM repositories WHERE id = $1")
            .bind(ticket.repository_id)
            .fetch_optional(database)
            .await?;
    if repo_active != Some(true) {
        return Ok(false);
    }

    let Some(user_id) = ticket.user_id else {
        return Ok(false);
    };
    let Some(user) = UserSafeData::get_by_id(user_id, database).await? else {
        return Ok(false);
    };

    if !user.active {
        return Ok(false);
    }
    if let Some(auth_token_id) = ticket.auth_token_id {
        let token: Option<AuthToken> = sqlx::query_as(
            r#"
            SELECT * FROM user_auth_tokens
            WHERE id = $1
              AND user_id = $2
              AND active = true
              AND (expires_at IS NULL OR expires_at > NOW())
            "#,
        )
        .bind(auth_token_id)
        .bind(user_id)
        .fetch_optional(database)
        .await?;
        let Some(token) = token else {
            return Ok(false);
        };
        return does_user_and_token_have_repository_action(
            &user,
            &token,
            RepositoryActions::Read,
            ticket.repository_id,
            database,
        )
        .await;
    }

    user.has_action(RepositoryActions::Read, ticket.repository_id, database)
        .await
}

/// Deletes expired or consumed Terraform download tickets past retention.
pub async fn delete_expired_tickets(database: &PgPool) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"
        DELETE FROM terraform_download_tickets
        WHERE expires_at <= NOW()
           OR (consumed_at IS NOT NULL AND consumed_at <= NOW() - INTERVAL '1 hour')
        "#,
    )
    .execute(database)
    .await?;
    Ok(result.rows_affected())
}
