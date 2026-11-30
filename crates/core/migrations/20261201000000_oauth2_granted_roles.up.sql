ALTER TABLE users ADD COLUMN oauth2_granted_roles TEXT[] NOT NULL DEFAULT '{}';
