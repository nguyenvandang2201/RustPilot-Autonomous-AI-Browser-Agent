-- Times are milliseconds since the Unix epoch (UTC); JSON is stored as text.
-- Written to run on PostgreSQL too (Phase 6, ADR-005).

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
    steps        INTEGER NOT NULL DEFAULT 0,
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
    payload_json TEXT NOT NULL,              -- the whole envelope
    PRIMARY KEY (task_id, seq)
);

-- A projection of the events (rp_protocol::apply_event), rebuilt from them if needed.
CREATE TABLE steps (
    task_id       TEXT NOT NULL,
    step          INTEGER NOT NULL,
    url           TEXT,
    title         TEXT,
    screenshot_id TEXT,
    duration_ms   BIGINT,
    view_json     TEXT NOT NULL,             -- rp_protocol::StepView
    PRIMARY KEY (task_id, step)
);

CREATE TABLE artifacts (
    id         TEXT PRIMARY KEY,
    task_id    TEXT,
    kind       TEXT NOT NULL,
    sha256     TEXT NOT NULL,
    mime       TEXT NOT NULL,
    size       BIGINT NOT NULL,
    path       TEXT NOT NULL,                -- relative to the artifact folder
    created_ms BIGINT NOT NULL
);
CREATE INDEX artifacts_task ON artifacts (task_id);
