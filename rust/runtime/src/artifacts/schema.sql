CREATE TABLE IF NOT EXISTS artifact_object (
    ref TEXT PRIMARY KEY,
    sha256 TEXT NOT NULL UNIQUE,
    bytes INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    kind TEXT NOT NULL,
    created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS artifact_grant (
    scope TEXT NOT NULL,
    ref TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    kind TEXT NOT NULL,
    created_at REAL NOT NULL,
    PRIMARY KEY(scope, ref)
);
CREATE TABLE IF NOT EXISTS artifact_semantic_grant (
    scope TEXT NOT NULL,
    ref TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    kind TEXT NOT NULL,
    created_at REAL NOT NULL,
    PRIMARY KEY(scope, ref, media_type, kind)
);
CREATE INDEX IF NOT EXISTS idx_artifact_semantic_kind
    ON artifact_semantic_grant(scope, kind, created_at, ref);

CREATE TABLE IF NOT EXISTS artifact_retired_scope (
    scope TEXT PRIMARY KEY,
    retired_at REAL NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS artifact_grant_retired BEFORE INSERT ON artifact_grant
    WHEN EXISTS (SELECT 1 FROM artifact_retired_scope WHERE scope=NEW.scope)
    BEGIN SELECT RAISE(ABORT, 'artifact scope retired'); END;
CREATE TRIGGER IF NOT EXISTS artifact_semantic_grant_retired BEFORE INSERT ON artifact_semantic_grant
    WHEN EXISTS (SELECT 1 FROM artifact_retired_scope WHERE scope=NEW.scope)
    BEGIN SELECT RAISE(ABORT, 'artifact scope retired'); END;
CREATE TRIGGER IF NOT EXISTS artifact_grant_retired_update BEFORE UPDATE OF scope ON artifact_grant
    WHEN EXISTS (SELECT 1 FROM artifact_retired_scope WHERE scope=NEW.scope)
    BEGIN SELECT RAISE(ABORT, 'artifact scope retired'); END;
CREATE TRIGGER IF NOT EXISTS artifact_semantic_grant_retired_update BEFORE UPDATE OF scope ON artifact_semantic_grant
    WHEN EXISTS (SELECT 1 FROM artifact_retired_scope WHERE scope=NEW.scope)
    BEGIN SELECT RAISE(ABORT, 'artifact scope retired'); END;

INSERT OR IGNORE INTO artifact_object(ref, sha256, bytes, media_type, kind, created_at)
SELECT ref, sha256, bytes, media_type, kind, created_at FROM artifact_grant
ORDER BY created_at ASC, scope ASC;
INSERT OR IGNORE INTO artifact_semantic_grant(scope, ref, sha256, bytes, media_type, kind, created_at)
SELECT scope, ref, sha256, bytes, media_type, kind, created_at FROM artifact_grant g
WHERE NOT EXISTS (SELECT 1 FROM artifact_retired_scope r WHERE r.scope=g.scope);
