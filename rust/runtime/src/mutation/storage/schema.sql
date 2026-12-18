CREATE TABLE IF NOT EXISTS mounts(
    chat_id TEXT NOT NULL,mount_revision INTEGER NOT NULL,epoch INTEGER NOT NULL,
    catalog_release_id TEXT NOT NULL,category_id TEXT NOT NULL,reason TEXT NOT NULL,
    created_at REAL NOT NULL,PRIMARY KEY(chat_id,mount_revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS mutation_operator(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    allowed INTEGER NOT NULL CHECK(allowed IN (0,1)), revision INTEGER NOT NULL
);
INSERT OR IGNORE INTO mutation_operator VALUES(1,1,0);
CREATE TABLE IF NOT EXISTS mutation_authority(
    chat_id TEXT PRIMARY KEY,generation INTEGER NOT NULL DEFAULT 0,
    write_enabled INTEGER NOT NULL DEFAULT 0 CHECK(write_enabled IN (0,1)),
    authority_revision INTEGER NOT NULL DEFAULT 0,overlay_revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS mutation_draft(
    draft_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,epoch INTEGER NOT NULL,
    generation INTEGER NOT NULL,authority_revision INTEGER NOT NULL,slot_id TEXT NOT NULL,
    status TEXT NOT NULL,body_json TEXT NOT NULL,validation_json TEXT NOT NULL DEFAULT 'null',
    host_test_json TEXT NOT NULL DEFAULT 'null',created_at REAL NOT NULL,updated_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS mutation_drafts ON mutation_draft(chat_id,created_at DESC);
CREATE TABLE IF NOT EXISTS mutation_version(
    chat_id TEXT NOT NULL,epoch INTEGER NOT NULL,slot_id TEXT NOT NULL,version INTEGER NOT NULL,
    draft_id TEXT NOT NULL REFERENCES mutation_draft(draft_id),
    previous_version INTEGER NOT NULL,content_sha256 TEXT NOT NULL,method_heads_json TEXT NOT NULL,
    status TEXT NOT NULL,created_at REAL NOT NULL,PRIMARY KEY(chat_id,slot_id,version),UNIQUE(draft_id)
);
CREATE TABLE IF NOT EXISTS mutation_activation(
    chat_id TEXT NOT NULL,epoch INTEGER NOT NULL,slot_id TEXT NOT NULL,
    version INTEGER NOT NULL,draft_id TEXT NOT NULL,active INTEGER NOT NULL CHECK(active IN (0,1)),
    action TEXT NOT NULL,mount_revision INTEGER NOT NULL,receipt_digest TEXT NOT NULL,created_at REAL NOT NULL,
    PRIMARY KEY(chat_id,mount_revision)
);
CREATE UNIQUE INDEX IF NOT EXISTS mutation_active ON mutation_activation(chat_id,epoch,slot_id) WHERE active=1;
CREATE TABLE IF NOT EXISTS mutation_probation(
    chat_id TEXT NOT NULL,epoch INTEGER NOT NULL,slot_id TEXT NOT NULL,version INTEGER NOT NULL,
    draft_id TEXT NOT NULL,previous_version INTEGER NOT NULL,lkg_version INTEGER NOT NULL,
    status TEXT NOT NULL,calls INTEGER NOT NULL,successful_calls INTEGER NOT NULL,
    semantic_errors INTEGER NOT NULL,mechanical_errors INTEGER NOT NULL,updated_at REAL NOT NULL,
    PRIMARY KEY(chat_id,epoch,slot_id)
);
CREATE TABLE IF NOT EXISTS mutation_receipt(
    receipt_id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, draft_id TEXT NOT NULL,kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,receipt_digest TEXT NOT NULL,created_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS mutation_receipts ON mutation_receipt(chat_id,created_at DESC);
CREATE TABLE IF NOT EXISTS mutation_invocation(
    invocation_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,draft_id TEXT NOT NULL,slot_id TEXT NOT NULL,
    version INTEGER NOT NULL,generation INTEGER NOT NULL,status TEXT NOT NULL,
    observed_calls_json TEXT NOT NULL,result_sha256 TEXT NOT NULL,
    metadata_json TEXT NOT NULL,created_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS mutation_invocations ON mutation_invocation(chat_id,created_at DESC);
CREATE TABLE IF NOT EXISTS mutation_failure(
    failure_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,draft_id TEXT NOT NULL,stage TEXT NOT NULL,
    proposal_fingerprint TEXT NOT NULL,code TEXT NOT NULL,details_json TEXT NOT NULL,created_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS mutation_failures ON mutation_failure(chat_id,created_at DESC);
