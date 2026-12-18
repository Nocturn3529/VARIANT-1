CREATE TABLE IF NOT EXISTS mcp_server_v2(
    server_id TEXT PRIMARY KEY, spec_json TEXT NOT NULL, enabled INTEGER NOT NULL,
    generation INTEGER NOT NULL, capability_revision INTEGER NOT NULL,
    status TEXT NOT NULL, updated_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS mcp_subscription_v2(
    server_id TEXT NOT NULL, uri TEXT NOT NULL, active INTEGER NOT NULL,
    updated_at REAL NOT NULL, PRIMARY KEY(server_id,uri)
);
CREATE TABLE IF NOT EXISTS mcp_chat_subscription_v2(
    server_id TEXT NOT NULL, chat_id TEXT NOT NULL, uri TEXT NOT NULL,
    descriptor_digest TEXT NOT NULL, active INTEGER NOT NULL, updated_at REAL NOT NULL,
    PRIMARY KEY(server_id,chat_id,uri)
);
CREATE TABLE IF NOT EXISTS mcp_retired_chat_v2(
    chat_id TEXT PRIMARY KEY, retired_at REAL NOT NULL
);
CREATE TRIGGER IF NOT EXISTS mcp_subscription_owner_guard_v2 BEFORE INSERT ON mcp_chat_subscription_v2
WHEN EXISTS(SELECT 1 FROM mcp_retired_chat_v2 WHERE chat_id=NEW.chat_id)
BEGIN SELECT RAISE(ABORT,'MCP subscription owner retired'); END;
