CREATE TABLE IF NOT EXISTS schema_migration (
    version INTEGER PRIMARY KEY,
    applied_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS astb_chat_runtime (
    chat_id TEXT PRIMARY KEY,
    lifecycle_state TEXT NOT NULL,
    action_surface TEXT NOT NULL,
    provider_tool_schema_revision TEXT NOT NULL,
    graph_revision TEXT NOT NULL,
    catalog_release_id TEXT NOT NULL,
    environment_digest TEXT NOT NULL,
    trust_profile TEXT NOT NULL,
    kernel_generation INTEGER NOT NULL DEFAULT 0,
    disclosure_profile_id TEXT NOT NULL,
    disclosure_profile_revision TEXT NOT NULL,
    discovery_state_ref TEXT NOT NULL DEFAULT '',
    mount_revision INTEGER,
    selected_category_id TEXT NOT NULL DEFAULT '',
    overlay_revision INTEGER NOT NULL DEFAULT 0,
    continuation_state TEXT NOT NULL DEFAULT 'ready',
    mutation_write_enabled INTEGER NOT NULL DEFAULT 0,
    mutation_authority_revision INTEGER NOT NULL DEFAULT 0,
    mutation_authority_updated_at REAL NOT NULL DEFAULT 0,
    mutation_authority_actor TEXT NOT NULL DEFAULT '',
    budget_limits_json TEXT NOT NULL DEFAULT '{}',
    budget_used_json TEXT NOT NULL DEFAULT '{}',
    creation_saga_state TEXT NOT NULL DEFAULT 'complete',
    deletion_saga_state TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    tombstoned_at REAL
);
CREATE TABLE IF NOT EXISTS native_reply_checkpoint (
    chat_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    admission_id TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    FOREIGN KEY(chat_id) REFERENCES astb_chat_runtime(chat_id)
);
CREATE TABLE IF NOT EXISTS native_child_budget (
    child_id TEXT NOT NULL,
    child_chat_id TEXT NOT NULL,
    parent_chat_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    job_id TEXT NOT NULL UNIQUE,
    run_id TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK(state IN ('running','measured','charged','unknown')),
    usage_json TEXT NOT NULL,
    binding_sha256 TEXT NOT NULL CHECK(length(binding_sha256)=64),
    updated_at REAL NOT NULL,
    PRIMARY KEY(child_id,generation),
    UNIQUE(child_chat_id,generation),
    FOREIGN KEY(parent_chat_id) REFERENCES astb_chat_runtime(chat_id)
);
CREATE INDEX IF NOT EXISTS native_child_budget_pending ON native_child_budget(parent_chat_id,state)
    WHERE state IN ('running','measured');
CREATE TABLE IF NOT EXISTS astb_budget_event (
    event_id TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    usage_json TEXT NOT NULL,
    created_at REAL NOT NULL,
    FOREIGN KEY(chat_id) REFERENCES astb_chat_runtime(chat_id)
);

CREATE TABLE IF NOT EXISTS astb_budget_charge (
    chat_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    usage_json TEXT NOT NULL,
    event_id TEXT NOT NULL,
    created_at REAL NOT NULL,
    PRIMARY KEY(chat_id, run_id),
    FOREIGN KEY(chat_id) REFERENCES astb_chat_runtime(chat_id)
);
CREATE TABLE IF NOT EXISTS astb_input_ticket (
    ticket_id TEXT PRIMARY KEY,
    submission_fingerprint TEXT NOT NULL DEFAULT '',
    initial_admission_id TEXT NOT NULL DEFAULT '',
    chat_id TEXT NOT NULL,
    delivery TEXT NOT NULL,
    text TEXT NOT NULL,
    state TEXT NOT NULL,
    client_id TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT '',
    attachment_id TEXT NOT NULL DEFAULT '',
    run_id TEXT NOT NULL DEFAULT '',
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    selected_at REAL,
    transcript_committed_at REAL,
    completed_at REAL,
    proof_json TEXT NOT NULL DEFAULT '{}',
    error TEXT NOT NULL DEFAULT '',
    FOREIGN KEY(chat_id) REFERENCES astb_chat_runtime(chat_id)
);
CREATE INDEX IF NOT EXISTS idx_astb_input_queue
    ON astb_input_ticket(chat_id, state, delivery, created_at, ticket_id);
CREATE TABLE IF NOT EXISTS astb_input_queue_revision (
    chat_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 0
);
CREATE TRIGGER IF NOT EXISTS input_queue_insert_revision_v6
AFTER INSERT ON astb_input_ticket WHEN NEW.delivery != 'initial' BEGIN
    INSERT INTO astb_input_queue_revision(chat_id,revision) VALUES(NEW.chat_id,1)
    ON CONFLICT(chat_id) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS input_queue_update_revision_v6
AFTER UPDATE ON astb_input_ticket WHEN OLD.delivery != 'initial' OR NEW.delivery != 'initial' BEGIN
    INSERT INTO astb_input_queue_revision(chat_id,revision) VALUES(NEW.chat_id,1)
    ON CONFLICT(chat_id) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS input_queue_delete_revision_v6
AFTER DELETE ON astb_input_ticket WHEN OLD.delivery != 'initial' BEGIN
    INSERT INTO astb_input_queue_revision(chat_id,revision) VALUES(OLD.chat_id,1)
    ON CONFLICT(chat_id) DO UPDATE SET revision=revision+1;
END;
CREATE TABLE IF NOT EXISTS astb_outer_tool_call (
    chat_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    state TEXT NOT NULL,
    outcome_json TEXT NOT NULL DEFAULT '{}',
    error TEXT NOT NULL DEFAULT '',
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY(chat_id, run_id, call_id),
    FOREIGN KEY(chat_id) REFERENCES astb_chat_runtime(chat_id)
);
CREATE INDEX IF NOT EXISTS idx_astb_outer_tool_state
    ON astb_outer_tool_call(chat_id, state, updated_at);
CREATE TABLE IF NOT EXISTS astb_run_settlement (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id TEXT NOT NULL,
    admission_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    final_reply TEXT NOT NULL,
    reply_truncated INTEGER NOT NULL,
    settled_at REAL NOT NULL,
    UNIQUE(chat_id, admission_id),
    FOREIGN KEY(chat_id) REFERENCES astb_chat_runtime(chat_id)
);
CREATE INDEX IF NOT EXISTS idx_run_settlement_identity
    ON astb_run_settlement(chat_id, run_id, sequence);
CREATE INDEX IF NOT EXISTS idx_run_settlement_chat_cursor
    ON astb_run_settlement(chat_id, sequence);
CREATE INDEX IF NOT EXISTS idx_ticket_admission_proof
    ON astb_input_ticket(chat_id,json_extract(proof_json,'$.admission_id'),state,ticket_id);
CREATE INDEX IF NOT EXISTS idx_completed_native_request
    ON astb_input_ticket(ticket_id) WHERE state='completed' AND source GLOB 'peer:*';
