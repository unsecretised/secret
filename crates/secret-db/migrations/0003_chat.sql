-- Set only by secret_db::begin_system, for the queue, which spans all users.
CREATE FUNCTION app_is_system() RETURNS boolean LANGUAGE sql STABLE AS
$$ SELECT coalesce(current_setting('app.system', true), '') = 'on' $$;

-- A null user_id means shared: everyone can use it, and only those who may
-- configure the system can change it.
CREATE TABLE endpoints (
    id             uuid PRIMARY KEY,
    user_id        uuid REFERENCES users ON DELETE CASCADE,
    name           text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    base_url       text NOT NULL,
    -- Runs on this machine, so it shares the machine's resources.
    is_local       boolean NOT NULL,
    -- May be on this machine or its network. Otherwise only public addresses.
    allow_private  boolean NOT NULL,
    max_concurrent integer NOT NULL CHECK (max_concurrent BETWEEN 1 AND 1000),
    -- Encrypted.
    api_key        bytea,
    created_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE NULLS NOT DISTINCT (user_id, name)
);

CREATE TABLE models (
    id             uuid PRIMARY KEY,
    endpoint_id    uuid NOT NULL REFERENCES endpoints ON DELETE CASCADE,
    user_id        uuid REFERENCES users ON DELETE CASCADE,
    name           text NOT NULL,
    context_length integer CHECK (context_length > 0),
    capabilities   text[] NOT NULL DEFAULT '{}',
    -- Someone corrected the details, so discovery must not overwrite them.
    edited         boolean NOT NULL DEFAULT false,
    -- Listed by the endpoint when it was last checked.
    available      boolean NOT NULL DEFAULT true,
    UNIQUE (endpoint_id, name)
);

-- Which models to use for a job, in order of preference.
CREATE TABLE model_roles (
    user_id  uuid REFERENCES users ON DELETE CASCADE,
    role     text NOT NULL,
    position integer NOT NULL,
    model_id uuid NOT NULL REFERENCES models ON DELETE CASCADE,
    UNIQUE NULLS NOT DISTINCT (user_id, role, position)
);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['endpoints', 'models', 'model_roles'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY read ON %I FOR SELECT TO secret_app
            USING (user_id IS NULL OR user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('CREATE POLICY add ON %I FOR INSERT TO secret_app WITH CHECK
            (CASE WHEN user_id IS NULL THEN app_is_admin() ELSE user_id = app_user_id() END)', t);
        EXECUTE format('CREATE POLICY change ON %I FOR UPDATE TO secret_app USING
            (CASE WHEN user_id IS NULL THEN app_is_admin() ELSE user_id = app_user_id() END)', t);
        EXECUTE format('CREATE POLICY remove ON %I FOR DELETE TO secret_app USING
            (CASE WHEN user_id IS NULL THEN app_is_admin() ELSE user_id = app_user_id() END)', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;

CREATE TABLE chats (
    id              uuid PRIMARY KEY,
    user_id         uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    title           text NOT NULL,
    -- Chosen by a person, so automatic titles must not replace it.
    title_is_custom boolean NOT NULL DEFAULT false,
    -- Null uses the main chat role.
    model_id        uuid REFERENCES models ON DELETE SET NULL,
    -- The last message of the visible branch.
    head_message_id uuid,
    branched_from   uuid,
    pinned          boolean NOT NULL DEFAULT false,
    archived        boolean NOT NULL DEFAULT false,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX chats_recent ON chats (user_id, archived, updated_at DESC, id DESC);

-- A tree: edits and regenerated answers are siblings, and nothing is overwritten.
CREATE TABLE messages (
    id                uuid PRIMARY KEY,
    chat_id           uuid NOT NULL REFERENCES chats ON DELETE CASCADE,
    user_id           uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    parent_id         uuid REFERENCES messages ON DELETE CASCADE,
    role              text NOT NULL CHECK (role IN ('user', 'assistant')),
    status            text NOT NULL CHECK (status IN
        ('queued', 'running', 'complete', 'stopped', 'failed', 'interrupted')),
    -- [{"type": "text" | "thinking", "text": "..."}]. Tool calls join later.
    parts             jsonb NOT NULL,
    -- The text parts alone, for search.
    body              text NOT NULL,
    -- 'simple' treats all languages alike. Cut, because a tsvector is limited to 1 MB.
    search            tsvector GENERATED ALWAYS AS (to_tsvector('simple', left(body, 200000))) STORED,
    error             text,
    model             text,
    endpoint          text,
    prompt_tokens     integer,
    completion_tokens integer,
    first_output_ms   integer,
    duration_ms       integer,
    created_at        timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX messages_chat ON messages (chat_id);
CREATE INDEX messages_parent ON messages (parent_id);
CREATE INDEX messages_search ON messages USING gin (search);

-- Stands in for older messages when a chat outgrows the model's context.
-- The messages themselves stay.
CREATE TABLE chat_summaries (
    id              uuid PRIMARY KEY,
    chat_id         uuid NOT NULL REFERENCES chats ON DELETE CASCADE,
    user_id         uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Covers this message and everything before it on its branch.
    upto_message_id uuid NOT NULL REFERENCES messages ON DELETE CASCADE,
    body            text NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (upto_message_id)
);
CREATE INDEX chat_summaries_chat ON chat_summaries (chat_id);

-- One generation of one answer. Doubles as the global queue.
CREATE TABLE runs (
    id          uuid PRIMARY KEY,
    chat_id     uuid NOT NULL REFERENCES chats ON DELETE CASCADE,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- The answer being written.
    message_id  uuid NOT NULL REFERENCES messages ON DELETE CASCADE,
    state       text NOT NULL CHECK (state IN
        ('queued', 'running', 'complete', 'stopped', 'failed', 'interrupted')),
    -- 'user', or what started it on its own.
    trigger     text NOT NULL CHECK (trigger IN ('user', 'cron', 'webhook', 'background')),
    -- Models to try in order, and the index of the current one.
    candidates  uuid[] NOT NULL,
    attempt     integer NOT NULL DEFAULT 0,
    -- Where it is running, set when it starts.
    endpoint_id uuid REFERENCES endpoints ON DELETE SET NULL,
    is_local    boolean,
    queued_at   timestamptz NOT NULL DEFAULT now(),
    started_at  timestamptz,
    finished_at timestamptz
);
CREATE UNIQUE INDEX runs_one_per_chat ON runs (chat_id) WHERE state IN ('queued', 'running');
CREATE INDEX runs_active ON runs (state, queued_at) WHERE state IN ('queued', 'running');
CREATE INDEX runs_message ON runs (message_id);

-- What clients stream. Removed a while after the run ends, when the message
-- holds the same content.
CREATE TABLE run_events (
    run_id     uuid NOT NULL REFERENCES runs ON DELETE CASCADE,
    seq        integer NOT NULL,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    kind       text NOT NULL,
    data       jsonb NOT NULL,
    PRIMARY KEY (run_id, seq)
);

CREATE TABLE idempotency_keys (
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    key          text NOT NULL CHECK (length(key) BETWEEN 1 AND 200),
    request_hash bytea NOT NULL,
    response     jsonb NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, key)
);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['chats', 'messages', 'chat_summaries', 'runs', 'run_events', 'idempotency_keys'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;
