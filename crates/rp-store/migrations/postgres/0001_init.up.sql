-- PostgreSQL schema, kept equal to migrations/sqlite (ADR-005). Times are milliseconds since
-- the Unix epoch (UTC); JSON is stored as text. Every integer is BIGINT.

CREATE TABLE tasks (
    id           TEXT PRIMARY KEY,           -- UUIDv7: sorts by creation time
    parent_id    TEXT,
    prompt       TEXT NOT NULL,
    state        TEXT NOT NULL,
    spec_json    TEXT NOT NULL,
    answer       TEXT,
    failure_json TEXT,
    created_ms   BIGINT NOT NULL,
    started_ms   BIGINT,
    finished_ms  BIGINT,
    steps        BIGINT NOT NULL DEFAULT 0,
    tokens_in    BIGINT NOT NULL DEFAULT 0,
    tokens_out   BIGINT NOT NULL DEFAULT 0,
    cost_usd     DOUBLE PRECISION NOT NULL DEFAULT 0,
    last_seq     BIGINT NOT NULL DEFAULT 0
);
CREATE INDEX tasks_state ON tasks (state, id);

CREATE TABLE events (
    task_id      TEXT NOT NULL,
    seq          BIGINT NOT NULL,
    ts_ms        BIGINT NOT NULL,
    kind         TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY (task_id, seq)
);

CREATE TABLE steps (
    task_id       TEXT NOT NULL,
    step          BIGINT NOT NULL,
    url           TEXT,
    title         TEXT,
    screenshot_id TEXT,
    duration_ms   BIGINT,
    view_json     TEXT NOT NULL,
    PRIMARY KEY (task_id, step)
);

CREATE TABLE artifacts (
    id         TEXT PRIMARY KEY,
    task_id    TEXT,
    kind       TEXT NOT NULL,
    sha256     TEXT NOT NULL,
    mime       TEXT NOT NULL,
    size       BIGINT NOT NULL,
    path       TEXT NOT NULL,                -- the key of the file in the blob store
    created_ms BIGINT NOT NULL
);
CREATE INDEX artifacts_task ON artifacts (task_id);
