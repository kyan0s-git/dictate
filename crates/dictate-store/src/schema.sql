-- Dictate schema v1 (SPEC §7.3). Applied inside a transaction.
CREATE TABLE workspace (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('course','project','personal')),
    policy_json TEXT NOT NULL DEFAULT '{}',
    created_at  INTEGER NOT NULL
);
CREATE TABLE folder (
    id           TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspace(id) ON DELETE CASCADE,
    parent_id    TEXT REFERENCES folder(id) ON DELETE CASCADE,
    name         TEXT NOT NULL
);
CREATE TABLE session (
    id                     TEXT PRIMARY KEY,
    workspace_id           TEXT NOT NULL REFERENCES workspace(id) ON DELETE CASCADE,
    folder_id              TEXT REFERENCES folder(id) ON DELETE SET NULL,
    title                  TEXT NOT NULL,
    state                  TEXT NOT NULL,
    source                 TEXT NOT NULL,
    language               TEXT,
    started_at             INTEGER,
    ended_at               INTEGER,
    duration_ms            INTEGER NOT NULL DEFAULT 0,
    retention_until        INTEGER,
    data_key_wrapped       BLOB,               -- NULL after crypto-shred
    pipeline_versions_json TEXT NOT NULL DEFAULT '{}',
    created_at             INTEGER NOT NULL,
    updated_at             INTEGER NOT NULL
);
CREATE INDEX session_ws ON session(workspace_id, created_at DESC);
CREATE INDEX session_state ON session(state);

CREATE TABLE session_event (
    id         INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,
    type       TEXT NOT NULL,
    payload    TEXT NOT NULL DEFAULT '{}',
    at         INTEGER NOT NULL,
    UNIQUE (session_id, seq)
);

CREATE TABLE person (
    id             TEXT PRIMARY KEY,
    workspace_id   TEXT NOT NULL REFERENCES workspace(id) ON DELETE CASCADE,
    display_name   TEXT NOT NULL,
    voiceprint_enc BLOB,              -- opt-in biometric (SPEC §9.4)
    consent_at     INTEGER
);
CREATE TABLE speaker (
    session_id   TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    label        INTEGER NOT NULL,
    display_name TEXT,
    person_id    TEXT REFERENCES person(id) ON DELETE SET NULL,
    color        TEXT,
    PRIMARY KEY (session_id, label)
);

CREATE TABLE transcript_version (
    id         INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN ('live','final','edited')),
    model_ids  TEXT NOT NULL DEFAULT '[]',
    blob       BLOB NOT NULL,         -- zstd(postcard(TranscriptDoc)), sealed with session key
    created_at INTEGER NOT NULL
);
CREATE INDEX tv_session ON transcript_version(session_id, id DESC);

CREATE TABLE segment (
    rowid      INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    version_id INTEGER NOT NULL REFERENCES transcript_version(id) ON DELETE CASCADE,
    seg_id     INTEGER NOT NULL,
    speaker    INTEGER,
    start_ms   INTEGER NOT NULL,
    end_ms     INTEGER NOT NULL,
    text       TEXT NOT NULL,
    avg_conf   REAL NOT NULL,
    overlap    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX segment_version ON segment(version_id, seg_id);

CREATE VIRTUAL TABLE segment_fts USING fts5(text, content='segment', content_rowid='rowid', tokenize='trigram');
CREATE TRIGGER segment_ai AFTER INSERT ON segment BEGIN
    INSERT INTO segment_fts(rowid, text) VALUES (new.rowid, new.text);
END;
CREATE TRIGGER segment_ad AFTER DELETE ON segment BEGIN
    INSERT INTO segment_fts(segment_fts, rowid, text) VALUES ('delete', old.rowid, old.text);
END;

CREATE TABLE note (
    id         INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    template   TEXT NOT NULL,
    model_id   TEXT NOT NULL,
    blob       BLOB NOT NULL,          -- zstd(json), sealed with session key
    created_at INTEGER NOT NULL
);
CREATE TABLE note_item (
    id             INTEGER PRIMARY KEY,
    note_id        INTEGER NOT NULL REFERENCES note(id) ON DELETE CASCADE,
    kind           TEXT NOT NULL,
    text           TEXT NOT NULL,
    citations_json TEXT NOT NULL,
    verified       INTEGER NOT NULL
);

CREATE TABLE job (
    id              INTEGER PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    stage           TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('pending','running','done','failed','skipped')),
    attempt         INTEGER NOT NULL DEFAULT 0,
    checkpoint_blob BLOB,
    error_code      TEXT,
    updated_at      INTEGER NOT NULL,
    UNIQUE (session_id, stage)
);

CREATE TABLE tag (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE session_tag (
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    tag_id     INTEGER NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
    PRIMARY KEY (session_id, tag_id)
);

CREATE TABLE audit_log (
    id        INTEGER PRIMARY KEY,
    at        TEXT NOT NULL,
    actor     TEXT NOT NULL,
    action    TEXT NOT NULL,
    object    TEXT NOT NULL,
    prev_hash TEXT NOT NULL,
    hash      TEXT NOT NULL
);

CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
