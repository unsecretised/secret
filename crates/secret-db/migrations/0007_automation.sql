-- Things that start by themselves.

-- Messages that are sent to a chat at certain times.
CREATE TABLE schedules (
    id          uuid PRIMARY KEY,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id  uuid,
    name        text NOT NULL,
    -- One of these: again and again, or once.
    cron        text,
    at          timestamptz,
    time_zone   text NOT NULL,
    text        text NOT NULL,
    -- Whether the assistant answers, or the message is only a reminder.
    answer      boolean NOT NULL,
    model_id    uuid REFERENCES models ON DELETE SET NULL,
    -- Always this chat, or a new one each time.
    chat_id     uuid REFERENCES chats ON DELETE CASCADE,
    -- If Secret was not running at the time.
    missed      text NOT NULL CHECK (missed IN ('run', 'skip')),
    -- If the time before is not finished.
    overlap     text NOT NULL CHECK (overlap IN ('skip', 'wait', 'allow')),
    enabled     boolean NOT NULL,
    -- What whoever set it up was allowed to do.
    permissions text[] NOT NULL,
    next_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    CHECK ((cron IS NULL) <> (at IS NULL)),
    UNIQUE (id, user_id),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX schedules_user ON schedules (user_id);
CREATE INDEX schedules_profile ON schedules (profile_id);
CREATE INDEX schedules_chat ON schedules (chat_id);
CREATE INDEX schedules_next ON schedules (next_at) WHERE enabled;

CREATE TABLE schedule_runs (
    id          uuid PRIMARY KEY,
    schedule_id uuid NOT NULL,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    due_at      timestamptz NOT NULL,
    -- 'started' says nothing about how the answer went. See the run.
    state       text NOT NULL CHECK (state IN ('started', 'skipped', 'failed')),
    -- Someone asked for it, outside of the usual times.
    manual      boolean NOT NULL,
    reason      text,
    chat_id     uuid REFERENCES chats ON DELETE SET NULL,
    run_id      uuid REFERENCES runs ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (schedule_id, user_id) REFERENCES schedules (id, user_id) ON DELETE CASCADE
);
CREATE INDEX schedule_runs_list ON schedule_runs (schedule_id, id DESC);
CREATE INDEX schedule_runs_chat ON schedule_runs (chat_id);
CREATE INDEX schedule_runs_run ON schedule_runs (run_id);

-- What happens when something arrives from elsewhere.
CREATE TABLE webhooks (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id   uuid,
    name         text NOT NULL,
    -- 'address' and 'email' differ in how it is reached.
    source       text NOT NULL CHECK (source IN ('address', 'email')),
    -- Of the secret in its address.
    token_hash   bytea UNIQUE,
    -- How senders prove who they are, and what with, encrypted.
    verification text NOT NULL CHECK (verification IN ('none', 'header', 'github', 'standard')),
    header       text,
    secret       bytea,
    -- Python that looks at it first, and what to tell the assistant.
    code         text,
    text         text,
    model_id     uuid REFERENCES models ON DELETE SET NULL,
    chat_id      uuid REFERENCES chats ON DELETE CASCADE,
    enabled      boolean NOT NULL,
    permissions  text[] NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    CHECK (code IS NOT NULL OR text IS NOT NULL),
    CHECK ((source = 'address') = (token_hash IS NOT NULL)),
    CHECK ((verification = 'none') = (secret IS NULL)),
    UNIQUE (id, user_id),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX webhooks_user ON webhooks (user_id);
CREATE INDEX webhooks_profile ON webhooks (profile_id);
CREATE INDEX webhooks_chat ON webhooks (chat_id);

CREATE TABLE webhook_deliveries (
    id          uuid PRIMARY KEY,
    webhook_id  uuid NOT NULL,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- What the sender calls it. The same one again is ignored.
    key         text,
    headers     jsonb NOT NULL,
    body        bytea NOT NULL,
    test        boolean NOT NULL,
    state       text NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed')),
    -- What the code said, or why it failed.
    output      text,
    chat_id     uuid REFERENCES chats ON DELETE SET NULL,
    run_id      uuid REFERENCES runs ON DELETE SET NULL,
    received_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    UNIQUE (webhook_id, key),
    FOREIGN KEY (webhook_id, user_id) REFERENCES webhooks (id, user_id) ON DELETE CASCADE
);
CREATE INDEX webhook_deliveries_list ON webhook_deliveries (webhook_id, id DESC);
CREATE INDEX webhook_deliveries_open ON webhook_deliveries (id) WHERE state IN ('pending', 'running');
CREATE INDEX webhook_deliveries_chat ON webhook_deliveries (chat_id);
CREATE INDEX webhook_deliveries_run ON webhook_deliveries (run_id);

-- Programs that Secret keeps running.
CREATE TABLE services (
    id          uuid PRIMARY KEY,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id  uuid,
    name        text NOT NULL,
    command     text NOT NULL,
    directory   text,
    -- Encrypted.
    env         bytea,
    -- Given to it as PORT, and to no other service.
    port        integer UNIQUE,
    -- Asked now and then whether it still works.
    health_path text,
    restart     text NOT NULL CHECK (restart IN ('always', 'on_failure', 'never')),
    -- Whether it should be running, also after Secret restarts.
    enabled     boolean NOT NULL,
    permissions text[] NOT NULL,
    -- How it is.
    state       text NOT NULL DEFAULT 'stopped' CHECK (state IN ('stopped', 'running', 'waiting', 'failed')),
    error       text,
    -- Since it was last started by someone.
    restarts    integer NOT NULL DEFAULT 0,
    command_id  uuid REFERENCES commands ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, name),
    CHECK (health_path IS NULL OR port IS NOT NULL),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX services_profile ON services (profile_id);
CREATE INDEX services_command ON services (command_id);

-- Where notifications go. A device belongs to a session, and goes with it.
CREATE TABLE devices (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    session_id uuid REFERENCES sessions ON DELETE CASCADE,
    token      text NOT NULL UNIQUE,
    sandbox    boolean NOT NULL,
    name       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX devices_user ON devices (user_id);
CREATE INDEX devices_session ON devices (session_id);

-- Written along with what they are about, and sent afterwards.
CREATE TABLE notifications (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- What it is about, so that nobody is told twice.
    key        text NOT NULL,
    event      text NOT NULL,
    title      text NOT NULL,
    body       text NOT NULL,
    chat_id    uuid REFERENCES chats ON DELETE CASCADE,
    run_id     uuid REFERENCES runs ON DELETE SET NULL,
    state      text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'sent', 'unsent', 'failed')),
    error      text,
    sent_to    uuid[] NOT NULL DEFAULT '{}',
    attempts   integer NOT NULL DEFAULT 0,
    next_at    timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, key)
);
CREATE INDEX notifications_due ON notifications (next_at) WHERE state = 'pending';
CREATE INDEX notifications_user ON notifications (user_id, created_at DESC, id DESC);
CREATE INDEX notifications_chat ON notifications (chat_id);
CREATE INDEX notifications_run ON notifications (run_id);

-- Encrypted. Of the server, not of any user.
CREATE TABLE server_secrets (
    name       text PRIMARY KEY,
    sealed     bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE server_secrets ENABLE ROW LEVEL SECURITY;
CREATE POLICY system ON server_secrets TO secret_app USING (app_is_system());
GRANT SELECT, INSERT, UPDATE, DELETE ON server_secrets TO secret_app;

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['schedules', 'schedule_runs', 'webhooks', 'webhook_deliveries', 'services',
                             'devices', 'notifications'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;
