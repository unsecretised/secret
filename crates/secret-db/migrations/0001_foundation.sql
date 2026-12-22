-- Runs as secret_owner. The server connects as secret_app, which owns nothing
-- and is therefore subject to every policy below.

GRANT USAGE ON SCHEMA public TO secret_app;
GRANT SELECT ON _sqlx_migrations TO secret_app;

-- The current user, set per transaction by secret_db::begin.
CREATE FUNCTION app_user_id() RETURNS uuid LANGUAGE sql STABLE AS
$$ SELECT nullif(current_setting('app.user_id', true), '')::uuid $$;

CREATE FUNCTION app_is_admin() RETURNS boolean LANGUAGE sql STABLE AS
$$ SELECT coalesce(current_setting('app.is_admin', true), '') = 'on' $$;

-- Account metadata only. No row-level security: sign-in must find a user
-- before it knows who they are.
CREATE TABLE users (
    id             uuid PRIMARY KEY,
    handle         text NOT NULL CHECK (length(handle) BETWEEN 1 AND 64),
    display_name   text NOT NULL,
    role           text NOT NULL CHECK (role IN ('admin', 'user')),
    status         text NOT NULL CHECK (status IN ('pending', 'active', 'suspended', 'rejected')),
    -- The identity used by `secret serve --dev`. Never counts as the first sign-up.
    is_development boolean NOT NULL DEFAULT false,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX users_handle_key ON users (lower(handle));
CREATE UNIQUE INDEX users_one_development ON users (is_development) WHERE is_development;
GRANT SELECT, INSERT, UPDATE ON users TO secret_app;

CREATE TABLE settings (
    key        text NOT NULL,
    scope      text NOT NULL CHECK (scope IN ('system', 'user', 'profile', 'chat')),
    -- The user, profile, or chat. The nil UUID for system scope.
    scope_id   uuid NOT NULL,
    -- The owner of the row. Null for system scope.
    user_id    uuid REFERENCES users ON DELETE CASCADE,
    value      jsonb NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (key, scope, scope_id),
    CHECK ((scope = 'system') = (user_id IS NULL)),
    CHECK (scope <> 'system' OR scope_id = '00000000-0000-0000-0000-000000000000'),
    CHECK (scope <> 'user' OR scope_id = user_id)
);
CREATE INDEX settings_user ON settings (user_id);
ALTER TABLE settings ENABLE ROW LEVEL SECURITY;
CREATE POLICY read ON settings FOR SELECT TO secret_app
    USING (scope = 'system' OR user_id = app_user_id());
CREATE POLICY add ON settings FOR INSERT TO secret_app
    WITH CHECK (CASE WHEN scope = 'system' THEN app_is_admin() ELSE user_id = app_user_id() END);
CREATE POLICY change ON settings FOR UPDATE TO secret_app
    USING (CASE WHEN scope = 'system' THEN app_is_admin() ELSE user_id = app_user_id() END);
CREATE POLICY remove ON settings FOR DELETE TO secret_app
    USING (CASE WHEN scope = 'system' THEN app_is_admin() ELSE user_id = app_user_id() END);
GRANT SELECT, INSERT, UPDATE, DELETE ON settings TO secret_app;

-- Append only.
CREATE TABLE setting_changes (
    id         uuid PRIMARY KEY,
    seq        bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
    key        text NOT NULL,
    scope      text NOT NULL,
    scope_id   uuid NOT NULL,
    user_id    uuid REFERENCES users ON DELETE CASCADE,
    -- Null means "not set", so the value came from a less specific scope.
    old_value  jsonb,
    new_value  jsonb,
    actor_id   uuid,
    undo_of    uuid REFERENCES setting_changes ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((scope = 'system') = (user_id IS NULL))
);
CREATE INDEX setting_changes_target ON setting_changes (key, scope, scope_id, seq DESC);
CREATE INDEX setting_changes_user ON setting_changes (user_id, seq DESC);
ALTER TABLE setting_changes ENABLE ROW LEVEL SECURITY;
CREATE POLICY read ON setting_changes FOR SELECT TO secret_app
    USING (CASE WHEN scope = 'system' THEN app_is_admin() ELSE user_id = app_user_id() END);
CREATE POLICY add ON setting_changes FOR INSERT TO secret_app
    WITH CHECK (CASE WHEN scope = 'system' THEN app_is_admin() ELSE user_id = app_user_id() END);
GRANT SELECT, INSERT ON setting_changes TO secret_app;

-- Append only. actor_id has no foreign key, so entries outlive the account.
CREATE TABLE audit_log (
    id         uuid PRIMARY KEY,
    seq        bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
    actor_id   uuid,
    action     text NOT NULL,
    target     text NOT NULL,
    detail     jsonb NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE audit_log ENABLE ROW LEVEL SECURITY;
CREATE POLICY read ON audit_log FOR SELECT TO secret_app
    USING (app_is_admin() OR actor_id = app_user_id());
CREATE POLICY add ON audit_log FOR INSERT TO secret_app
    WITH CHECK (actor_id IS NOT DISTINCT FROM app_user_id());
GRANT SELECT, INSERT ON audit_log TO secret_app;
