-- Values that code may be given by name. The assistant sees only the names.
CREATE TABLE secrets (
    id          uuid PRIMARY KEY,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Null offers it everywhere.
    profile_id  uuid,
    -- Also the environment variable that code finds it in.
    name        text NOT NULL,
    description text NOT NULL DEFAULT '',
    -- Encrypted.
    value       bytea NOT NULL,
    -- May be used without asking, if the tool may.
    allow       boolean NOT NULL DEFAULT false,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, name),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX secrets_profile ON secrets (profile_id);

ALTER TABLE secrets ENABLE ROW LEVEL SECURITY;
CREATE POLICY own ON secrets TO secret_app USING (user_id = app_user_id() OR app_is_system());
GRANT SELECT, INSERT, UPDATE, DELETE ON secrets TO secret_app;

-- Names of the secrets that this version is given.
ALTER TABLE custom_tool_versions ADD COLUMN secrets text[] NOT NULL DEFAULT '{}';
