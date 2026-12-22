-- 'waiting' is for the user, and takes no place in the queue.
ALTER TABLE runs DROP CONSTRAINT runs_state_check, ADD CONSTRAINT runs_state_check CHECK (state IN
    ('queued', 'running', 'waiting', 'complete', 'stopped', 'failed', 'interrupted'));
ALTER TABLE messages DROP CONSTRAINT messages_status_check, ADD CONSTRAINT messages_status_check CHECK (status IN
    ('queued', 'running', 'waiting', 'complete', 'stopped', 'failed', 'interrupted'));
DROP INDEX runs_one_per_chat;
CREATE UNIQUE INDEX runs_one_per_chat ON runs (chat_id) WHERE state IN ('queued', 'running', 'waiting');
-- What the one who started it was allowed to do. An API token may be allowed
-- less than its user. Null is for runs from before this column.
ALTER TABLE runs ADD COLUMN permissions text[];

-- Everything the assistant has run, by command or in Python.
CREATE TABLE commands (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    chat_id      uuid REFERENCES chats ON DELETE SET NULL,
    tool         text NOT NULL,
    -- As shown to people. For Python, the code.
    command      text NOT NULL,
    place        text NOT NULL CHECK (place IN ('host', 'sandbox')),
    background   boolean NOT NULL,
    state        text NOT NULL CHECK (state IN
        ('running', 'ended', 'stopped', 'timed_out', 'failed', 'interrupted')),
    exit_code    integer,
    signal       integer,
    error        text,
    output_bytes bigint NOT NULL DEFAULT 0,
    output_cut   boolean NOT NULL DEFAULT false,
    -- The chat has been told how it ended. Always true in the foreground.
    delivered    boolean NOT NULL,
    permissions  text[] NOT NULL,
    started_at   timestamptz NOT NULL DEFAULT now(),
    finished_at  timestamptz
);
CREATE INDEX commands_list ON commands (user_id, id DESC);
CREATE INDEX commands_chat ON commands (chat_id);
CREATE INDEX commands_undelivered ON commands (id) WHERE NOT delivered;

-- A tool call that waits for the user's decision.
CREATE TABLE approvals (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    chat_id    uuid NOT NULL REFERENCES chats ON DELETE CASCADE,
    run_id     uuid NOT NULL REFERENCES runs ON DELETE CASCADE,
    -- Which call of the answer. It is run with exactly these arguments.
    call_id    text NOT NULL,
    tool       text NOT NULL,
    arguments  text NOT NULL,
    reason     text NOT NULL,
    state      text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'approved', 'denied', 'cancelled')),
    -- What the user said when deciding.
    note       text,
    created_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    UNIQUE (run_id, call_id)
);
CREATE INDEX approvals_pending ON approvals (user_id, id) WHERE state = 'pending';
CREATE INDEX approvals_chat ON approvals (chat_id);

-- Whether a tool may be used without asking. Without a row, it depends on
-- the tool. A row belongs to the user, one of their profiles, or one chat.
CREATE TABLE tool_policies (
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id uuid,
    chat_id    uuid REFERENCES chats ON DELETE CASCADE,
    tool       text NOT NULL,
    policy     text NOT NULL CHECK (policy IN ('allow', 'ask', 'deny')),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE,
    CHECK (profile_id IS NULL OR chat_id IS NULL),
    UNIQUE NULLS NOT DISTINCT (user_id, profile_id, chat_id, tool)
);
CREATE INDEX tool_policies_profile ON tool_policies (profile_id);
CREATE INDEX tool_policies_chat ON tool_policies (chat_id);

-- Tools that the assistant or the user has written in Python.
CREATE TABLE custom_tools (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Null offers it everywhere.
    profile_id uuid,
    name       text NOT NULL,
    enabled    boolean NOT NULL DEFAULT true,
    -- The version in use.
    version    integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, name),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX custom_tools_profile ON custom_tools (profile_id);

CREATE TABLE custom_tool_versions (
    tool_id     uuid NOT NULL REFERENCES custom_tools ON DELETE CASCADE,
    version     integer NOT NULL,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    description text NOT NULL,
    parameters  jsonb NOT NULL,
    code        text NOT NULL,
    author      text NOT NULL CHECK (author IN ('user', 'agent')),
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tool_id, version)
);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['commands', 'approvals', 'tool_policies', 'custom_tools', 'custom_tool_versions'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;
