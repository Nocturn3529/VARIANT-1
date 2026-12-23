CREATE TABLE IF NOT EXISTS work_artifact_revision_detail (
    artifact_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    parent_revision INTEGER NOT NULL DEFAULT 0,
    source_ref TEXT NOT NULL DEFAULT '',
    manifest_ref TEXT NOT NULL DEFAULT '',
    producer_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY(artifact_id, revision),
    FOREIGN KEY(artifact_id, revision) REFERENCES work_artifact_revision(artifact_id, revision)
);
CREATE TABLE IF NOT EXISTS work_artifact_render (
    render_id TEXT PRIMARY KEY,
    artifact_id TEXT NOT NULL,
    artifact_revision INTEGER NOT NULL,
    format TEXT NOT NULL,
    renderer TEXT NOT NULL,
    renderer_version TEXT NOT NULL,
    output_ref TEXT NOT NULL DEFAULT '',
    preview_refs_json TEXT NOT NULL DEFAULT '[]',
    diagnostics_ref TEXT NOT NULL DEFAULT '',
    normalized_sha256 TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    created_at REAL NOT NULL,
    FOREIGN KEY(artifact_id, artifact_revision) REFERENCES work_artifact_revision(artifact_id, revision)
);
CREATE INDEX IF NOT EXISTS work_artifact_render_revision_idx
    ON work_artifact_render(artifact_id, artifact_revision, created_at);
CREATE TABLE IF NOT EXISTS work_artifact_validation (
    validation_id TEXT PRIMARY KEY,
    artifact_id TEXT NOT NULL,
    artifact_revision INTEGER NOT NULL,
    validator TEXT NOT NULL,
    validator_version TEXT NOT NULL,
    status TEXT NOT NULL,
    findings_json TEXT NOT NULL DEFAULT '[]',
    report_ref TEXT NOT NULL DEFAULT '',
    created_at REAL NOT NULL,
    render_id TEXT NOT NULL DEFAULT '',
    FOREIGN KEY(artifact_id, artifact_revision) REFERENCES work_artifact_revision(artifact_id, revision)
);
CREATE INDEX IF NOT EXISTS work_artifact_validation_revision_idx
    ON work_artifact_validation(artifact_id, artifact_revision, created_at);
CREATE TABLE IF NOT EXISTS work_artifact_alias (
    scope_key TEXT NOT NULL,
    alias TEXT NOT NULL,
    artifact_id TEXT NOT NULL,
    artifact_revision INTEGER NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    updated_at REAL NOT NULL,
    PRIMARY KEY(scope_key, alias),
    FOREIGN KEY(artifact_id, artifact_revision) REFERENCES work_artifact_revision(artifact_id, revision)
);
CREATE TRIGGER IF NOT EXISTS work_artifact_revision_no_update
BEFORE UPDATE ON work_artifact_revision
BEGIN SELECT RAISE(ABORT, 'artifact revisions are immutable'); END;
CREATE TRIGGER IF NOT EXISTS work_artifact_revision_no_delete
BEFORE DELETE ON work_artifact_revision
BEGIN SELECT RAISE(ABORT, 'artifact revisions are immutable'); END;
CREATE TRIGGER IF NOT EXISTS work_artifact_detail_no_update
BEFORE UPDATE ON work_artifact_revision_detail
BEGIN SELECT RAISE(ABORT, 'artifact revision details are immutable'); END;
CREATE TRIGGER IF NOT EXISTS work_artifact_render_no_update
BEFORE UPDATE ON work_artifact_render
BEGIN SELECT RAISE(ABORT, 'artifact renders are immutable'); END;
CREATE TRIGGER IF NOT EXISTS work_artifact_validation_no_update
BEFORE UPDATE ON work_artifact_validation
BEGIN SELECT RAISE(ABORT, 'artifact validations are immutable'); END;
CREATE TRIGGER IF NOT EXISTS work_artifact_link_no_update
BEFORE UPDATE ON work_artifact_link
BEGIN SELECT RAISE(ABORT, 'artifact links are immutable'); END;
