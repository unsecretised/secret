-- Set only by secret_db::begin_auth, which signs people in before it is known
-- who they are.
CREATE FUNCTION app_is_authenticating() RETURNS boolean LANGUAGE sql STABLE AS
$$ SELECT coalesce(current_setting('app.authenticating', true), '') = 'on' $$;

GRANT DELETE ON users TO secret_app;

-- Differences from the defaults of the user's role. Account metadata, like
-- users, so no row-level security.
CREATE TABLE permission_overrides (
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    permission text NOT NULL,
    allowed    boolean NOT NULL,
    PRIMARY KEY (user_id, permission)
);
GRANT SELECT, INSERT, UPDATE, DELETE ON permission_overrides TO secret_app;

CREATE TABLE passkeys (
    id            uuid PRIMARY KEY,
    user_id       uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    name          text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    -- Passkeys only work for the domain they were created on.
    domain        text NOT NULL,
    credential_id bytea NOT NULL UNIQUE,
    -- Public key, counter, and flags. Contains nothing secret.
    credential    jsonb NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_used_at  timestamptz
);
CREATE INDEX passkeys_user ON passkeys (user_id);

-- Tokens and codes are random, so a plain SHA-256 is enough to store them.
CREATE TABLE sessions (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    token_hash   bytea NOT NULL UNIQUE,
    -- The User-Agent at sign-in, to help people recognise a session.
    client       text NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX sessions_user ON sessions (user_id);

CREATE TABLE api_tokens (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    name         text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    token_hash   bytea NOT NULL UNIQUE,
    scopes       text[] NOT NULL,
    expires_at   timestamptz,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);
CREATE INDEX api_tokens_user ON api_tokens (user_id);

-- A code is deleted when it is used.
CREATE TABLE recovery_codes (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    code_hash  bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX recovery_codes_user ON recovery_codes (user_id);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['passkeys', 'sessions', 'api_tokens', 'recovery_codes'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_authenticating())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;

-- At most one row: the code that lets the first person become admin.
CREATE TABLE setup_code (
    only_row   boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    code_hash  bytea NOT NULL,
    expires_at timestamptz NOT NULL
);
ALTER TABLE setup_code ENABLE ROW LEVEL SECURITY;
CREATE POLICY sign_in ON setup_code TO secret_app USING (app_is_authenticating());
GRANT SELECT, INSERT, UPDATE, DELETE ON setup_code TO secret_app;
