-- Phase 5: research tasks and their sub-tasks.

-- `agent` or `research` (rp_protocol::TaskKind). Sub-tasks have `parent_id` set.
ALTER TABLE tasks ADD COLUMN kind TEXT NOT NULL DEFAULT 'agent';
CREATE INDEX tasks_parent ON tasks (parent_id, id);

-- What the researchers of a research task recorded, numbered from 1 in the task.
CREATE TABLE findings (
    task_id      TEXT NOT NULL,
    n            INTEGER NOT NULL,
    agent        TEXT NOT NULL,
    created_ms   BIGINT NOT NULL,
    finding_json TEXT NOT NULL,              -- rp_protocol::FindingView
    PRIMARY KEY (task_id, n)
);
