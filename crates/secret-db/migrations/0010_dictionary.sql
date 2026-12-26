-- Words that speech gets wrong: how to say them, and what they are misheard as.
CREATE TABLE dictionary (
    id          uuid PRIMARY KEY,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- As it is written.
    word        text NOT NULL,
    -- Read aloud in its place. Null says it as it is written.
    say         text,
    -- What transcription writes instead of it.
    heard       text[] NOT NULL DEFAULT '{}',
    -- `user` or `agent`.
    author      text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX dictionary_word ON dictionary (user_id, lower(word));

ALTER TABLE dictionary ENABLE ROW LEVEL SECURITY;
CREATE POLICY own ON dictionary TO secret_app USING (user_id = app_user_id() OR app_is_system());
GRANT SELECT, INSERT, UPDATE, DELETE ON dictionary TO secret_app;
