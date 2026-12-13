CREATE TABLE IF NOT EXISTS execution_terminal (
  terminal_id TEXT PRIMARY KEY,
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  scope_json TEXT NOT NULL,
  profile TEXT NOT NULL,
  cwd TEXT NOT NULL,
  cols INTEGER NOT NULL,
  rows INTEGER NOT NULL,
  state TEXT NOT NULL,
  transport TEXT NOT NULL,
  capabilities_json TEXT NOT NULL,
  pid INTEGER NOT NULL DEFAULT 0,
  pid_started_at REAL NOT NULL DEFAULT 0,
  backend_instance_id TEXT NOT NULL,
  output_cursor INTEGER NOT NULL DEFAULT 0,
  live_start_cursor INTEGER NOT NULL DEFAULT 0,
  attachments INTEGER NOT NULL DEFAULT 0,
  exit_code INTEGER,
  recovery_json TEXT NOT NULL DEFAULT '{}',
  revision INTEGER NOT NULL DEFAULT 1,
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL,
  exited_at REAL NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS execution_terminal_owner
  ON execution_terminal(owner_kind, owner_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS execution_terminal_state
  ON execution_terminal(state, updated_at);

CREATE TABLE IF NOT EXISTS execution_process (
  process_id TEXT PRIMARY KEY,
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  scope_json TEXT NOT NULL,
  recipe_json TEXT NOT NULL,
  state TEXT NOT NULL,
  pid INTEGER NOT NULL DEFAULT 0,
  pid_started_at REAL NOT NULL DEFAULT 0,
  backend_instance_id TEXT NOT NULL,
  attempt INTEGER NOT NULL DEFAULT 1,
  output_cursor INTEGER NOT NULL DEFAULT 0,
  live_start_cursor INTEGER NOT NULL DEFAULT 0,
  exit_code INTEGER,
  health_json TEXT NOT NULL DEFAULT '{}',
  recovery_json TEXT NOT NULL DEFAULT '{}',
  revision INTEGER NOT NULL DEFAULT 1,
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL,
  exited_at REAL NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS execution_process_owner
  ON execution_process(owner_kind, owner_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS execution_process_state
  ON execution_process(state, updated_at);

CREATE TABLE IF NOT EXISTS execution_output_chunk (
  entity_kind TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  start_cursor INTEGER NOT NULL,
  end_cursor INTEGER NOT NULL,
  stream TEXT NOT NULL,
  payload BLOB NOT NULL,
  created_at REAL NOT NULL,
  PRIMARY KEY(entity_kind, entity_id, start_cursor),
  CHECK(end_cursor > start_cursor)
);
CREATE INDEX IF NOT EXISTS execution_output_chunk_read
  ON execution_output_chunk(entity_kind, entity_id, end_cursor);

CREATE TABLE IF NOT EXISTS execution_output_segment (
  entity_kind TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  start_cursor INTEGER NOT NULL,
  end_cursor INTEGER NOT NULL,
  stream TEXT NOT NULL,
  artifact_ref TEXT NOT NULL,
  artifact_bytes INTEGER NOT NULL,
  created_at REAL NOT NULL,
  PRIMARY KEY(entity_kind, entity_id, start_cursor),
  CHECK(end_cursor > start_cursor)
);
CREATE INDEX IF NOT EXISTS execution_output_segment_read
  ON execution_output_segment(entity_kind, entity_id, end_cursor);

CREATE TABLE IF NOT EXISTS execution_event (
  sequence INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id TEXT NOT NULL UNIQUE,
  entity_kind TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  event_type TEXT NOT NULL,
  revision INTEGER NOT NULL,
  payload_json TEXT NOT NULL,
  created_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS execution_event_entity
  ON execution_event(entity_kind, entity_id, sequence);
CREATE TABLE IF NOT EXISTS execution_chat_tombstone (
    chat_id TEXT PRIMARY KEY,
    retired_at REAL NOT NULL
);
CREATE TRIGGER IF NOT EXISTS execution_process_retired BEFORE INSERT ON execution_process
WHEN EXISTS(SELECT 1 FROM execution_chat_tombstone WHERE chat_id=json_extract(NEW.scope_json,'$.chat_id'))
BEGIN SELECT RAISE(ABORT,'execution chat retired'); END;
CREATE TRIGGER IF NOT EXISTS execution_terminal_retired BEFORE INSERT ON execution_terminal
WHEN EXISTS(SELECT 1 FROM execution_chat_tombstone WHERE chat_id=json_extract(NEW.scope_json,'$.chat_id'))
BEGIN SELECT RAISE(ABORT,'execution chat retired'); END;
