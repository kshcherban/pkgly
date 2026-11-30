// ABOUTME: Resolves verified OAuth identities to local accounts in PostgreSQL.
// ABOUTME: Commits eligible account links before the callback synchronizes roles and issues a session.
use axum::response::Response;
use nr_core::{
    database::entities::user::UserSafeData,
    user::{Email, Username},
};
use sqlx::{PgConnection, PgPool};
use tracing::{error, warn};

use super::super::sso::generate_username_candidate;
use super::{
    IdTokenClaims, OAuth2Rbac, build_principal, internal_login_error, oauth_denied_redirect,
};

pub(super) fn role_subject(user: &UserSafeData) -> &str {
    user.email
        .as_ref()
        .map(AsRef::as_ref)
        .unwrap_or(user.username.as_ref())
}

pub(super) async fn authorize(
    pool: &PgPool,
    claims: &IdTokenClaims,
    auto_create: bool,
    rbac: Option<&OAuth2Rbac>,
    mapped_roles: &[String],
) -> Result<(UserSafeData, Vec<String>), Response> {
    if claims.sub.is_empty() {
        return Err(deny(claims, None, "identity_conflict"));
    }
    let mut tx = pool.begin().await.map_err(database_error)?;
    let linked: Option<UserSafeData> = sqlx::query_as(
        "SELECT u.* FROM users u JOIN oauth_identities i ON i.user_id = u.id
         WHERE i.issuer = $1 AND i.subject = $2 FOR UPDATE OF u",
    )
    .bind(&claims.iss)
    .bind(&claims.sub)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?;
    let user = match linked {
        Some(user) => user,
        None => {
            let user = first_login(&mut tx, claims, auto_create).await?;
            bind_identity(&mut tx, claims, user.id).await?;
            user
        }
    };
    if !user.active {
        return Err(deny(claims, Some(user.id), "inactive"));
    }
    let mut roles = mapped_roles.to_vec();
    if let Some(engine) = rbac.filter(|_| roles.is_empty()) {
        roles = engine
            .roles_for_user(role_subject(&user))
            .await
            .map_err(|err| {
                error!(%err, user_id = user.id, "Failed to load local OAuth2 grants");
                internal_login_error()
            })?;
        if roles.is_empty() {
            return Err(deny(claims, Some(user.id), "no_roles"));
        }
    }
    tx.commit().await.map_err(database_error)?;
    Ok((user, roles))
}

async fn first_login(
    conn: &mut PgConnection,
    claims: &IdTokenClaims,
    auto_create: bool,
) -> Result<UserSafeData, Response> {
    let email = claims
        .email
        .as_deref()
        .filter(|_| claims.email_verified == Some(true))
        .ok_or_else(|| deny(claims, None, "unverified_email"))?;
    let principal = build_principal(claims);
    for attempt in 0..=20 {
        if let Some(user) = sqlx::query_as("SELECT * FROM users WHERE email = $1 FOR UPDATE")
            .bind(email)
            .fetch_optional(&mut *conn)
            .await
            .map_err(database_error)?
        {
            return Ok(user);
        }
        if !auto_create {
            return Err(deny(claims, None, "no_account"));
        }
        let email =
            Email::new(email.to_owned()).map_err(|_| deny(claims, None, "invalid_email"))?;
        let username = Username::new(generate_username_candidate(&principal.username, attempt))
            .map_err(|_| deny(claims, None, "invalid_username"))?;
        // Recheck the email after a concurrent insert, or try the next available username.
        if let Some(user) = sqlx::query_as(
            "INSERT INTO users (name, username, email) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING RETURNING *",
        )
        .bind(&principal.display_name)
        .bind(username)
        .bind(email)
        .fetch_optional(&mut *conn)
        .await
        .map_err(database_error)?
        {
            return Ok(user);
        }
    }
    Err(deny(claims, None, "identity_conflict"))
}

async fn bind_identity(
    conn: &mut PgConnection,
    claims: &IdTokenClaims,
    user_id: i32,
) -> Result<(), Response> {
    let result = sqlx::query(
        "INSERT INTO oauth_identities (issuer, subject, user_id) VALUES ($1, $2, $3)
         ON CONFLICT DO NOTHING",
    )
    .bind(&claims.iss)
    .bind(&claims.sub)
    .bind(user_id)
    .execute(&mut *conn)
    .await
    .map_err(database_error)?;
    if result.rows_affected() == 0 {
        let linked: Option<i32> = sqlx::query_scalar(
            "SELECT user_id FROM oauth_identities WHERE issuer = $1 AND subject = $2",
        )
        .bind(&claims.iss)
        .bind(&claims.sub)
        .fetch_optional(conn)
        .await
        .map_err(database_error)?;
        if linked != Some(user_id) {
            return Err(deny(claims, Some(user_id), "identity_conflict"));
        }
    }
    Ok(())
}

fn deny(claims: &IdTokenClaims, user_id: Option<i32>, reason: &'static str) -> Response {
    warn!(
        issuer = claims.iss.as_str(),
        subject = claims.sub.as_str(),
        user_id,
        reason,
        "OAuth2 login denied"
    );
    oauth_denied_redirect(reason)
}

fn database_error(err: sqlx::Error) -> Response {
    error!(%err, "Failed to resolve OAuth2 account");
    internal_login_error()
}
