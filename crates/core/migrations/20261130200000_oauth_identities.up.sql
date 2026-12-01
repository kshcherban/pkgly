-- ABOUTME: Binds verified OAuth issuer and subject pairs to local users.
-- ABOUTME: Each user can link one subject per issuer.
CREATE TABLE oauth_identities (
    issuer TEXT COLLATE "C" NOT NULL,
    subject TEXT COLLATE "C" NOT NULL CHECK (subject <> ''),
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (issuer, subject),
    UNIQUE (user_id, issuer)
);
