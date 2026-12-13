CREATE TABLE IF NOT EXISTS kernel_capsule_authority(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    secret BLOB NOT NULL CHECK(length(secret)=32),
    established REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS kernel_capsule_lineage(
    chat_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    capsule_ref TEXT NOT NULL,
    pointer_ref TEXT NOT NULL UNIQUE,
    previous_pointer TEXT NOT NULL,
    mac BLOB NOT NULL CHECK(length(mac)=32),
    PRIMARY KEY(chat_id, revision)
);
CREATE TRIGGER IF NOT EXISTS kernel_capsule_authority_no_update
BEFORE UPDATE ON kernel_capsule_authority BEGIN
    SELECT RAISE(ABORT, 'kernel capsule authority is immutable');
END;
CREATE TRIGGER IF NOT EXISTS kernel_capsule_authority_no_delete
BEFORE DELETE ON kernel_capsule_authority BEGIN
    SELECT RAISE(ABORT, 'kernel capsule authority is immutable');
END;
CREATE TRIGGER IF NOT EXISTS kernel_capsule_lineage_no_update
BEFORE UPDATE ON kernel_capsule_lineage BEGIN
    SELECT RAISE(ABORT, 'kernel capsule lineage is append-only');
END;
CREATE TRIGGER IF NOT EXISTS kernel_capsule_lineage_no_delete
BEFORE DELETE ON kernel_capsule_lineage BEGIN
    SELECT RAISE(ABORT, 'kernel capsule lineage is append-only');
END;
