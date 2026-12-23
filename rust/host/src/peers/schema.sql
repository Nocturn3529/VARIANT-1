CREATE TABLE IF NOT EXISTS peer_clock(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    revision INTEGER NOT NULL
);
INSERT OR IGNORE INTO peer_clock(singleton,revision) VALUES(1,0);

CREATE TABLE IF NOT EXISTS peer_delivery_preference(
    peer_id TEXT PRIMARY KEY,
    mode TEXT NOT NULL,
    revision INTEGER NOT NULL,
    updated_at REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS peer_endpoint(
    peer_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    chat_id TEXT NOT NULL DEFAULT '',
    adapter TEXT NOT NULL DEFAULT '',
    external_session_id TEXT NOT NULL DEFAULT '',
    terminal_id TEXT NOT NULL DEFAULT '',
    process_id TEXT NOT NULL DEFAULT '',
    process_generation INTEGER NOT NULL DEFAULT 0,
    connection_epoch INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    capabilities_json TEXT NOT NULL DEFAULT '{}',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    revision INTEGER NOT NULL,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS peer_endpoint_adapter
    ON peer_endpoint(adapter,status,peer_id);

CREATE TABLE IF NOT EXISTS peer_message(
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id TEXT NOT NULL UNIQUE,
    exchange_id TEXT NOT NULL,
    sender_peer_id TEXT NOT NULL,
    target_peer_id TEXT NOT NULL,
    in_reply_to TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    delivery TEXT NOT NULL,
    state TEXT NOT NULL,
    delivery_ticket_id TEXT NOT NULL DEFAULT '',
    target_run_id TEXT NOT NULL DEFAULT '',
    request_id TEXT NOT NULL DEFAULT '',
    claim_adapter TEXT NOT NULL DEFAULT '',
    claim_connection_id TEXT NOT NULL DEFAULT '',
    claim_connection_epoch INTEGER NOT NULL DEFAULT 0,
    claim_at REAL,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    error TEXT NOT NULL DEFAULT '',
    revision INTEGER NOT NULL,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    replied_at REAL
);
CREATE UNIQUE INDEX IF NOT EXISTS peer_message_request
    ON peer_message(sender_peer_id,request_id)
    WHERE request_id!='';
CREATE INDEX IF NOT EXISTS peer_message_inbox
    ON peer_message(target_peer_id,sequence);
CREATE INDEX IF NOT EXISTS peer_message_outbox
    ON peer_message(sender_peer_id,sequence);
CREATE INDEX IF NOT EXISTS peer_message_sender_run
    ON peer_message(sender_peer_id,json_extract(evidence_json,'$.sender_invocation.run_id'),sequence);
CREATE INDEX IF NOT EXISTS peer_message_delivery
    ON peer_message(target_peer_id,state,sequence);
CREATE INDEX IF NOT EXISTS peer_message_ticket
    ON peer_message(delivery_ticket_id);

CREATE TABLE IF NOT EXISTS peer_connection(
    connection_id TEXT PRIMARY KEY,
    harness TEXT NOT NULL,
    native_session_id TEXT NOT NULL,
    peer_id TEXT NOT NULL,
    process_id TEXT NOT NULL DEFAULT '',
    process_started_at REAL NOT NULL DEFAULT 0,
    runtime_id TEXT NOT NULL,
    runtime_pid TEXT NOT NULL DEFAULT '',
    runtime_started_at REAL NOT NULL DEFAULT 0,
    epoch INTEGER NOT NULL,
    status TEXT NOT NULL,
    last_seen REAL NOT NULL,
    lease_seconds REAL NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    revision INTEGER NOT NULL,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    closed_at REAL
);
CREATE INDEX IF NOT EXISTS peer_connection_identity
    ON peer_connection(harness,native_session_id,status,last_seen);
CREATE INDEX IF NOT EXISTS peer_connection_peer
    ON peer_connection(peer_id,status,last_seen);
