CREATE TABLE IF NOT EXISTS chat_goal(
    goal_id TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL,
    request_id TEXT NOT NULL DEFAULT '',
    submitted_objective TEXT NOT NULL DEFAULT '',
    first_run_id TEXT NOT NULL DEFAULT '',
    objective TEXT NOT NULL,
    objective_revision INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL,
    token_budget INTEGER,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    time_used_s REAL NOT NULL DEFAULT 0,
    active_since REAL,
    status_reason TEXT NOT NULL DEFAULT '',
    submission_pending INTEGER NOT NULL DEFAULT 0,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    completed_at REAL,
    completed_run_id TEXT NOT NULL DEFAULT '',
    cleared_at REAL,
    version INTEGER NOT NULL DEFAULT 1
);
CREATE UNIQUE INDEX IF NOT EXISTS chat_goal_current
    ON chat_goal(chat_id) WHERE cleared_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS chat_goal_request
    ON chat_goal(chat_id,request_id) WHERE request_id!='';
CREATE INDEX IF NOT EXISTS chat_goal_active
    ON chat_goal(status) WHERE cleared_at IS NULL;
CREATE INDEX IF NOT EXISTS chat_goal_completed_run
    ON chat_goal(chat_id,completed_run_id) WHERE status='complete';
CREATE TABLE IF NOT EXISTS work_schema_migration(
    version INTEGER PRIMARY KEY, applied_at REAL NOT NULL, description TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS native_goal_activation(
    chat_id TEXT PRIMARY KEY,
    goal_id TEXT NOT NULL,
    active_since REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS chat_goal_usage(
    usage_key TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL,
    goal_id TEXT NOT NULL,
    delta INTEGER NOT NULL,
    applied_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS chat_goal_usage_chat ON chat_goal_usage(chat_id);
CREATE TABLE IF NOT EXISTS chat_goal_turn(
    ordinal INTEGER PRIMARY KEY,
    chat_id TEXT NOT NULL,
    goal_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    objective_revision INTEGER NOT NULL,
    settled INTEGER NOT NULL DEFAULT 1,
    empty_turns INTEGER NOT NULL,
    failed_turns INTEGER NOT NULL,
    UNIQUE(chat_id,run_id)
);
CREATE INDEX IF NOT EXISTS chat_goal_turn_streak ON chat_goal_turn(goal_id,objective_revision,ordinal);
CREATE TABLE IF NOT EXISTS chat_goal_tombstone(
    chat_id TEXT PRIMARY KEY,
    retired_at REAL NOT NULL
);
CREATE TRIGGER IF NOT EXISTS chat_goal_owner_retired BEFORE INSERT ON chat_goal
WHEN EXISTS(SELECT 1 FROM chat_goal_tombstone WHERE chat_id=NEW.chat_id)
BEGIN SELECT RAISE(ABORT,'retired goal owner'); END;
