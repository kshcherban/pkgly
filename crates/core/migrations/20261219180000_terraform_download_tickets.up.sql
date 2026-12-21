CREATE TABLE IF NOT EXISTS terraform_download_tickets (
    id UUID PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    repository_id UUID NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    user_id INTEGER REFERENCES users(id) ON DELETE CASCADE,
    auth_token_id INTEGER REFERENCES user_auth_tokens(id) ON DELETE CASCADE,
    artifact_path TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    consumed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_terraform_download_tickets_expires_at
    ON terraform_download_tickets (expires_at);
