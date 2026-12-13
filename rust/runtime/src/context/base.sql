CREATE TABLE IF NOT EXISTS context_view(
  view_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,watermarks_json TEXT NOT NULL,created_at REAL NOT NULL,
  source_chat_id TEXT NOT NULL DEFAULT '',child_id TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS context_text(
  text_key TEXT PRIMARY KEY,search_text TEXT NOT NULL,search_folded TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS context_source(
  view_id TEXT NOT NULL,ordinal INTEGER NOT NULL,source_id TEXT NOT NULL,kind TEXT NOT NULL,
  descriptor_json TEXT NOT NULL,text_key TEXT NOT NULL,
  PRIMARY KEY(view_id,source_id),FOREIGN KEY(view_id) REFERENCES context_view(view_id) ON DELETE CASCADE,
  FOREIGN KEY(text_key) REFERENCES context_text(text_key));
CREATE INDEX IF NOT EXISTS context_source_order ON context_source(view_id,ordinal);
CREATE INDEX IF NOT EXISTS context_source_text ON context_source(text_key);
