-- Questions the assistant asks. The run waits until they are answered.
CREATE TABLE questions (
    id          uuid PRIMARY KEY,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    chat_id     uuid NOT NULL REFERENCES chats ON DELETE CASCADE,
    run_id      uuid NOT NULL REFERENCES runs ON DELETE CASCADE,
    call_id     text NOT NULL,
    -- A list of { question, kind, options }.
    questions   jsonb NOT NULL,
    -- One { choices, text } for each, once answered.
    answers     jsonb,
    state       text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'answered', 'dismissed', 'cancelled')),
    created_at  timestamptz NOT NULL DEFAULT now(),
    answered_at timestamptz,
    UNIQUE (run_id, call_id)
);
CREATE INDEX questions_pending ON questions (user_id, id) WHERE state = 'pending';
CREATE INDEX questions_chat ON questions (chat_id);

-- Files that users and the assistant make. Contents are on disk.
CREATE TABLE artifacts (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Deleting a profile or chat keeps the files made in it.
    profile_id uuid,
    chat_id    uuid REFERENCES chats ON DELETE SET NULL,
    name       text NOT NULL,
    media_type text NOT NULL,
    version    integer NOT NULL DEFAULT 0,
    size_bytes bigint NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE SET NULL (profile_id)
);
CREATE INDEX artifacts_list ON artifacts (user_id, id DESC);
CREATE INDEX artifacts_profile ON artifacts (profile_id);
CREATE INDEX artifacts_chat ON artifacts (chat_id);

CREATE TABLE artifact_versions (
    artifact_id uuid NOT NULL REFERENCES artifacts ON DELETE CASCADE,
    version     integer NOT NULL,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    size_bytes  bigint NOT NULL,
    sha256      text NOT NULL,
    author      text NOT NULL CHECK (author IN ('user', 'assistant')),
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (artifact_id, version)
);
CREATE INDEX artifact_versions_user ON artifact_versions (user_id);

-- Instructions for a kind of task, loaded when needed.
CREATE TABLE skills (
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id  uuid,
    name        text NOT NULL,
    description text NOT NULL,
    body        text NOT NULL,
    enabled     boolean NOT NULL,
    author      text NOT NULL CHECK (author IN ('user', 'agent')),
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, name),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX skills_profile ON skills (profile_id);
-- The only skills a profile may use, or null for all.
ALTER TABLE profiles ADD COLUMN skills text[];

CREATE TABLE mcp_servers (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id uuid,
    name       text NOT NULL,
    enabled    boolean NOT NULL,
    -- One runs here, or it is elsewhere.
    command    text,
    url        text,
    -- Encrypted: environment variables or headers, and an OAuth sign-in.
    secrets    bytea,
    sign_in    bytea,
    policy     text NOT NULL CHECK (policy IN ('allow', 'ask')),
    -- What it had when last connected, so that chats need not connect first.
    tools      jsonb NOT NULL,
    error      text,
    checked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, name),
    CHECK ((command IS NULL) <> (url IS NULL)),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX mcp_servers_profile ON mcp_servers (profile_id);
-- The only MCP servers a profile may use, or null for all.
ALTER TABLE profiles ADD COLUMN mcp_servers text[];
-- Tools a chat found by searching, when there are too many to list.
ALTER TABLE chats ADD COLUMN loaded_tools text[] NOT NULL DEFAULT '{}';

-- Where a user's mail can be forwarded to. Only a hash of the secret in it.
CREATE TABLE email_addresses (
    user_id    uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE emails (
    id          uuid PRIMARY KEY,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    sender      text NOT NULL,
    recipients  text NOT NULL,
    subject     text NOT NULL,
    sent_at     timestamptz,
    received_at timestamptz NOT NULL,
    size_bytes  bigint NOT NULL,
    attachments integer NOT NULL,
    -- The text, for searching. The rest is read from the message.
    body        text NOT NULL,
    sha256      bytea NOT NULL,
    raw         bytea NOT NULL,
    UNIQUE (user_id, sha256)
);
CREATE INDEX emails_list ON emails (user_id, id DESC);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['questions', 'artifacts', 'artifact_versions', 'skills', 'mcp_servers', 'email_addresses',
        'emails'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;
