CREATE TABLE IF NOT EXISTS messaging_ingress (
    adapter TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL,
    reply TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY(adapter, conversation_id, message_id)
);
CREATE INDEX IF NOT EXISTS idx_messaging_ingress_status
    ON messaging_ingress(status, updated_at, adapter, conversation_id, message_id);
CREATE TABLE IF NOT EXISTS messaging_adapter_cursor (
    adapter TEXT PRIMARY KEY,
    cursor INTEGER NOT NULL,
    updated_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_adapter_state (
    adapter TEXT NOT NULL,
    key TEXT NOT NULL,
    value_json TEXT NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY(adapter, key)
);
CREATE TABLE IF NOT EXISTS messaging_outbox (
    adapter TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    reply TEXT NOT NULL,
    confirmed_chars INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT NOT NULL DEFAULT '',
    available_at REAL NOT NULL DEFAULT 0,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY(adapter, conversation_id, message_id)
);
CREATE INDEX IF NOT EXISTS idx_messaging_outbox_pending
    ON messaging_outbox(status, updated_at, adapter);
CREATE TABLE IF NOT EXISTS messaging_native_ticket (
    ticket_id TEXT PRIMARY KEY,
    request_fingerprint TEXT NOT NULL,
    route_key TEXT NOT NULL,
    session_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_native_delivery (
    delivery_id TEXT PRIMARY KEY,
    ticket_id TEXT NOT NULL,
    start_char INTEGER NOT NULL,
    end_char INTEGER NOT NULL,
    digest TEXT NOT NULL,
    status TEXT NOT NULL,
    receipt TEXT NOT NULL DEFAULT '',
    updated_at REAL NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_messaging_delivery_once
    ON messaging_native_delivery(ticket_id,start_char) WHERE status!='not_sent';
CREATE UNIQUE INDEX IF NOT EXISTS idx_messaging_delivery_proof
    ON messaging_native_delivery(ticket_id,receipt) WHERE status='confirmed';
