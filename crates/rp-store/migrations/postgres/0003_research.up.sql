-- Phase 5: research tasks and their sub-tasks (as migrations/sqlite/0003).
ALTER TABLE tasks ADD COLUMN kind TEXT NOT NULL DEFAULT 'agent';
CREATE INDEX tasks_parent ON tasks (parent_id, id);

CREATE TABLE findings (
    task_id      TEXT NOT NULL,
    n            BIGINT NOT NULL,
    agent        TEXT NOT NULL,
    created_ms   BIGINT NOT NULL,
    finding_json TEXT NOT NULL,
    PRIMARY KEY (task_id, n)
);
