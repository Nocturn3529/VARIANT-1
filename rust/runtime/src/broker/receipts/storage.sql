CREATE TABLE IF NOT EXISTS kernel_worker_binding(
   chat_id TEXT PRIMARY KEY, source TEXT NOT NULL, key_hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS kernel_worker_profile(
   chat_id TEXT PRIMARY KEY REFERENCES kernel_worker_binding(chat_id),
   parent_chat_id TEXT NOT NULL, identity_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS kernel_tool_admission(
   id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, run_id TEXT NOT NULL, generation INTEGER NOT NULL,
   origin TEXT NOT NULL, capability TEXT NOT NULL, request_sha256 TEXT NOT NULL,
   admitted_at REAL NOT NULL);
CREATE INDEX IF NOT EXISTS kernel_tool_origin ON kernel_tool_admission(chat_id,run_id);
CREATE TABLE IF NOT EXISTS kernel_tool_outcome(
   id TEXT PRIMARY KEY REFERENCES kernel_tool_admission(id),
   status TEXT NOT NULL, code TEXT NOT NULL, result_sha256 TEXT NOT NULL,
   metadata TEXT NOT NULL, settled_at REAL NOT NULL);
INSERT OR IGNORE INTO kernel_tool_outcome
   SELECT id,'unknown_effect','kernel_host_interrupted','','{}',unixepoch()
   FROM kernel_tool_admission WHERE id NOT IN (SELECT id FROM kernel_tool_outcome);
