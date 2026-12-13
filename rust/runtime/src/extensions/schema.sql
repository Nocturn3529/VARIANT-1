CREATE TABLE IF NOT EXISTS extension_package_v2(
    package_id TEXT NOT NULL, version TEXT NOT NULL, package_digest TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL, manifest_json TEXT NOT NULL, source_manifest_json TEXT NOT NULL,
    source_path TEXT NOT NULL, environment_path TEXT NOT NULL, worker_json TEXT NOT NULL,
    status TEXT NOT NULL, installed_at REAL NOT NULL, PRIMARY KEY(package_id,version));
CREATE TABLE IF NOT EXISTS extension_activation_v2(
    package_id TEXT PRIMARY KEY, package_digest TEXT NOT NULL, catalog_revision TEXT NOT NULL,
    predecessor_digest TEXT NOT NULL DEFAULT '', activated_at REAL NOT NULL);
CREATE TABLE IF NOT EXISTS extension_catalog_pointer_v2(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), catalog_revision TEXT NOT NULL, updated_at REAL NOT NULL);
CREATE TABLE IF NOT EXISTS extension_contribution_v2(
    package_digest TEXT NOT NULL, kind TEXT NOT NULL, contribution_id TEXT NOT NULL,
    descriptor_json TEXT NOT NULL, descriptor_digest TEXT NOT NULL,
    PRIMARY KEY(package_digest,kind,contribution_id));
CREATE TABLE IF NOT EXISTS extension_pin_v2(
    chat_id TEXT NOT NULL, package_id TEXT NOT NULL, package_digest TEXT NOT NULL,
    catalog_revision TEXT NOT NULL, pinned_at REAL NOT NULL, PRIMARY KEY(chat_id,package_id));
CREATE TABLE IF NOT EXISTS extension_dev_mount_v2(
    chat_id TEXT NOT NULL, package_id TEXT NOT NULL, source_path TEXT NOT NULL,
    source_digest TEXT NOT NULL, manifest_json TEXT NOT NULL, mounted_at REAL NOT NULL,
    PRIMARY KEY(chat_id,package_id));
CREATE TABLE IF NOT EXISTS extension_retired_chat_v2(
    chat_id TEXT PRIMARY KEY NOT NULL, retired_at REAL NOT NULL);
CREATE TABLE IF NOT EXISTS extension_publication_v2(
    package_digest TEXT PRIMARY KEY NOT NULL, token TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS extension_event_v2(
    sequence INTEGER PRIMARY KEY AUTOINCREMENT, event_type TEXT NOT NULL, package_id TEXT NOT NULL,
    package_digest TEXT NOT NULL, payload_json TEXT NOT NULL, created_at REAL NOT NULL);
