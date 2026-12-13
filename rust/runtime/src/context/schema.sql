CREATE TABLE IF NOT EXISTS context_record(
  record_id INTEGER PRIMARY KEY,source_chat_id TEXT NOT NULL,source_id TEXT NOT NULL,
  kind TEXT NOT NULL,version TEXT NOT NULL,descriptor_json TEXT NOT NULL,
  text_key TEXT NOT NULL REFERENCES context_text(text_key),parents_json TEXT,
  UNIQUE(source_chat_id,source_id,version));
CREATE INDEX IF NOT EXISTS context_record_source ON context_record(source_chat_id,source_id);
CREATE INDEX IF NOT EXISTS context_record_text ON context_record(text_key);
CREATE INDEX IF NOT EXISTS context_record_scoped_text ON context_record(text_key,source_chat_id);
CREATE INDEX IF NOT EXISTS context_incomplete_cells ON context_record(source_chat_id,record_id)
  WHERE kind='cell' AND json_extract(descriptor_json,'$.search_incomplete')=1;
CREATE UNIQUE INDEX IF NOT EXISTS context_text_identity ON context_text(text_id);
CREATE TABLE IF NOT EXISTS context_stream(
  stream_id TEXT PRIMARY KEY,source_chat_id TEXT NOT NULL,kind TEXT NOT NULL,
  identity TEXT NOT NULL,count INTEGER NOT NULL DEFAULT 0,last_sequence INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS context_stream_owner ON context_stream(source_chat_id,kind,identity);
CREATE TABLE IF NOT EXISTS context_member(
  stream_id TEXT NOT NULL REFERENCES context_stream(stream_id) ON DELETE CASCADE,
  ordinal INTEGER NOT NULL,record_id INTEGER NOT NULL REFERENCES context_record(record_id),
  PRIMARY KEY(stream_id,ordinal),UNIQUE(stream_id,record_id));
CREATE INDEX IF NOT EXISTS context_member_record ON context_member(record_id,stream_id,ordinal);
CREATE TABLE IF NOT EXISTS context_view_span(
  view_id TEXT NOT NULL REFERENCES context_view(view_id) ON DELETE CASCADE,
  position INTEGER NOT NULL,stream_id TEXT NOT NULL REFERENCES context_stream(stream_id),
  count INTEGER NOT NULL,offset INTEGER NOT NULL,PRIMARY KEY(view_id,position));
CREATE TABLE IF NOT EXISTS context_canonical_head(
  source_chat_id TEXT NOT NULL,conversation_id TEXT NOT NULL,head_node_id TEXT NOT NULL,
  stream_id TEXT NOT NULL REFERENCES context_stream(stream_id) ON DELETE CASCADE,
  count INTEGER NOT NULL,PRIMARY KEY(source_chat_id,conversation_id,head_node_id));
CREATE TABLE IF NOT EXISTS context_stream_metadata(
  stream_id TEXT PRIMARY KEY REFERENCES context_stream(stream_id) ON DELETE CASCADE,metadata_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS context_stream_thread(
  stream_id TEXT NOT NULL REFERENCES context_stream(stream_id) ON DELETE CASCADE,thread_id TEXT NOT NULL,
  PRIMARY KEY(stream_id,thread_id));
CREATE TABLE IF NOT EXISTS context_canonical_latest(
  source_chat_id TEXT NOT NULL,conversation_id TEXT NOT NULL,head_node_id TEXT NOT NULL,
  stream_id TEXT NOT NULL REFERENCES context_stream(stream_id) ON DELETE CASCADE,
  count INTEGER NOT NULL,PRIMARY KEY(source_chat_id,conversation_id));
CREATE INDEX IF NOT EXISTS context_views_scope ON context_view(chat_id,child_id,created_at DESC,view_id DESC);
CREATE TABLE IF NOT EXISTS context_tombstone(
  chat_id TEXT PRIMARY KEY,retired_at REAL NOT NULL);
CREATE TRIGGER IF NOT EXISTS context_owner_retired BEFORE INSERT ON context_view
WHEN EXISTS(SELECT 1 FROM context_tombstone WHERE chat_id IN (NEW.chat_id,NEW.source_chat_id))
BEGIN SELECT RAISE(ABORT,'retired context owner'); END;
