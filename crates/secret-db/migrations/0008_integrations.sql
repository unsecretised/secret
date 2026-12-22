-- Links that show a file or a chat to everyone who has them.
CREATE TABLE shares (
    id               uuid PRIMARY KEY,
    user_id          uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Of the secret in its address.
    token_hash       bytea NOT NULL UNIQUE,
    name             text NOT NULL,
    -- Either one version of a file, which never changes, ...
    artifact_id      uuid,
    artifact_version integer,
    -- ... or a copy of what the user chose to show of a chat.
    chat_id          uuid REFERENCES chats ON DELETE SET NULL,
    content          jsonb,
    -- A salt and what Argon2 makes of it and the password.
    password         bytea,
    expires_at       timestamptz,
    max_uses         integer CHECK (max_uses > 0),
    uses             integer NOT NULL DEFAULT 0,
    created_at       timestamptz NOT NULL DEFAULT now(),
    CHECK ((artifact_id IS NULL) <> (content IS NULL)),
    CHECK ((artifact_id IS NULL) = (artifact_version IS NULL)),
    FOREIGN KEY (artifact_id, artifact_version) REFERENCES artifact_versions (artifact_id, version) ON DELETE CASCADE
);
CREATE INDEX shares_user ON shares (user_id, id DESC);
CREATE INDEX shares_artifact ON shares (artifact_id, artifact_version);
CREATE INDEX shares_chat ON shares (chat_id);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['shares'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;
