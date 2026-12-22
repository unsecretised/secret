-- Only a superuser may add this, so `secret init-db` and onboarding do.
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector') THEN
        RAISE EXCEPTION 'pgvector is not set up in this database; run `secret init-db` or `secret onboard`';
    END IF;
END $$;

CREATE TABLE profiles (
    id                 uuid PRIMARY KEY,
    user_id            uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    name               text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    description        text NOT NULL,
    -- Null uses the main chat role.
    model_id           uuid REFERENCES models ON DELETE SET NULL,
    -- Also read memory that belongs to no profile.
    uses_global_memory boolean NOT NULL,
    -- Tools the assistant may use. Null allows all that the user may use.
    tools              text[],
    created_at         timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, name),
    -- Lets other tables prove that a profile is its owner's.
    UNIQUE (id, user_id)
);

ALTER TABLE chats
    ADD COLUMN profile_id uuid,
    -- False neither reads nor writes memory.
    ADD COLUMN memory boolean NOT NULL DEFAULT true,
    -- Not cascading: deleting a profile must not silently delete chats, nor
    -- move them, and what they say, into global memory.
    ADD FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id);
CREATE INDEX chats_profile ON chats (profile_id);

ALTER TABLE messages
    -- Its text can be found from other chats.
    ADD COLUMN indexed boolean NOT NULL DEFAULT false,
    -- Time spent receiving output, without waiting for tools.
    ADD COLUMN output_ms integer;
CREATE INDEX messages_unindexed ON messages (id) WHERE NOT indexed AND role = 'assistant';

-- What is always in the prompt. Every change adds a row; the newest counts.
CREATE TABLE core_memory (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Null applies outside profiles, and in profiles that use global memory.
    profile_id uuid,
    kind       text NOT NULL CHECK (kind IN ('soul', 'rules')),
    body       text NOT NULL,
    author     text NOT NULL CHECK (author IN ('user', 'agent')),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX core_memory_current ON core_memory (user_id, profile_id, kind, id DESC);

-- Facts, and the documents of the knowledge base.
CREATE TABLE memories (
    id              uuid PRIMARY KEY,
    user_id         uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id      uuid,
    kind            text NOT NULL CHECK (kind IN ('fact', 'document')),
    title           text NOT NULL,
    body            text NOT NULL,
    author          text NOT NULL CHECK (author IN ('user', 'agent')),
    -- The chat it was saved from.
    source_chat_id  uuid REFERENCES chats ON DELETE SET NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    last_used_at    timestamptz,
    -- No longer true or wanted. Kept, but never recalled.
    retired_at      timestamptz,
    replaced_by     uuid REFERENCES memories ON DELETE SET NULL,
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE
);
CREATE INDEX memories_list ON memories (user_id, profile_id, id DESC);
CREATE INDEX memories_source_chat ON memories (source_chat_id);
CREATE INDEX memories_replaced_by ON memories (replaced_by);

-- Searchable pieces of memories and past chats.
CREATE TABLE chunks (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile_id uuid,
    source     text NOT NULL CHECK (source IN ('fact', 'document', 'chat')),
    memory_id  uuid REFERENCES memories ON DELETE CASCADE,
    message_id uuid REFERENCES messages ON DELETE CASCADE,
    chat_id    uuid REFERENCES chats ON DELETE CASCADE,
    position   integer NOT NULL,
    body       text NOT NULL,
    search     tsvector GENERATED ALWAYS AS (to_tsvector('simple', body)) STORED,
    FOREIGN KEY (profile_id, user_id) REFERENCES profiles (id, user_id) ON DELETE CASCADE,
    CHECK ((memory_id IS NULL) = (source = 'chat')),
    CHECK ((message_id IS NULL) = (source <> 'chat'))
);
CREATE INDEX chunks_user ON chunks (user_id, profile_id);
CREATE INDEX chunks_memory ON chunks (memory_id);
CREATE INDEX chunks_message ON chunks (message_id);
CREATE INDEX chunks_chat ON chunks (chat_id);
CREATE INDEX chunks_search ON chunks USING gin (search);

-- Vectors of different models are never compared, so the model is in the key.
CREATE TABLE embeddings (
    chunk_id  uuid NOT NULL REFERENCES chunks ON DELETE CASCADE,
    model_id  uuid NOT NULL REFERENCES models ON DELETE CASCADE,
    user_id   uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Null if the model refused this text, so it is not tried forever.
    embedding halfvec,
    dims      integer,
    PRIMARY KEY (user_id, model_id, chunk_id)
);
CREATE INDEX embeddings_chunk ON embeddings (chunk_id);
CREATE INDEX embeddings_model ON embeddings (model_id);

-- The model whose vectors cover everything, and so are searched.
CREATE TABLE memory_index (
    user_id  uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    model_id uuid REFERENCES models ON DELETE SET NULL
);

-- What an answer was given to work with.
CREATE TABLE memory_uses (
    -- The answer.
    message_id        uuid NOT NULL REFERENCES messages ON DELETE CASCADE,
    user_id           uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    core_id           uuid REFERENCES core_memory ON DELETE CASCADE,
    memory_id         uuid REFERENCES memories ON DELETE CASCADE,
    source_message_id uuid REFERENCES messages ON DELETE CASCADE,
    CHECK (num_nonnulls(core_id, memory_id, source_message_id) = 1),
    UNIQUE NULLS NOT DISTINCT (message_id, core_id, memory_id, source_message_id)
);
CREATE INDEX memory_uses_core ON memory_uses (core_id);
CREATE INDEX memory_uses_memory ON memory_uses (memory_id);
CREATE INDEX memory_uses_source ON memory_uses (source_message_id);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['profiles', 'core_memory', 'memories', 'chunks', 'embeddings', 'memory_index', 'memory_uses'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY own ON %I TO secret_app
            USING (user_id = app_user_id() OR app_is_system())', t);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO secret_app', t);
    END LOOP;
END $$;
