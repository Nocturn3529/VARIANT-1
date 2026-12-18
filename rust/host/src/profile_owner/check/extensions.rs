use super::{child, rehearsal, stores::require, Check, Directory};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::json;
use variant1_runtime::extensions::Extensions;

const CATALOG: &[(&str, &str)] = &[
    ("extension_package_v2", "package_id,version"),
    ("extension_activation_v2", "package_id"),
    ("extension_pin_v2", "chat_id,package_id"),
    ("extension_dev_mount_v2", "chat_id,package_id"),
    (
        "extension_contribution_v2",
        "package_digest,kind,contribution_id",
    ),
    ("extension_catalog_pointer_v2", "singleton"),
    ("extension_event_v2", "sequence"),
];

fn present(db: &Connection, table: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM sqlite_schema WHERE name=? COLLATE NOCASE")?
        .exists([table])?)
}

impl Check {
    pub(super) fn extension_inventory(&mut self, data: &Directory) -> Result<()> {
        self.step = "check_extension_store";
        let Some(folder) = child(data, "extensions")? else {
            return Ok(());
        };
        let Some(db) = self.open_inventory(&folder, "extensions.sqlite3")? else {
            return Ok(());
        };
        let legacy = Extensions::has_legacy_sources(&db)?;
        let mut catalog = false;
        for &(name, _) in CATALOG {
            if present(&db, name)? {
                require(&db, &[name])?;
                catalog = true;
            }
        }
        ensure!(catalog || legacy, "unrecognized plugin database");
        let count = |table: &str| -> Result<i64> {
            if !catalog {
                return Ok(0);
            }
            Ok(db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
        };
        let packages = count("extension_package_v2")?;
        let active = count("extension_activation_v2")?;
        let pins = count("extension_pin_v2")?;
        let mounts = count("extension_dev_mount_v2")?;
        if active > 0 || pins > 0 || mounts > 0 {
            self.warnings.push("review_active_plugins");
        }
        if legacy {
            self.warnings.push("archive_legacy_plugins");
        }
        if self.verify_upgrade {
            self.step = rehearsal::failure("extensions");
            rehearsal::verify(&db, "extensions")?;
        }
        self.stores.insert(
            "extensions".to_owned(),
            json!({
                "packages":packages,"activations":active,"pins":pins,"development_mounts":mounts
            }),
        );
        Ok(())
    }
}

pub(super) fn rehearse(source: &Connection, copy: &mut Connection) -> Result<()> {
    Extensions::migrate_schema(copy)?;
    ensure!(
        !Extensions::has_legacy_sources(copy)?,
        "incomplete plugin archive"
    );
    require(
        copy,
        &[
            "extension_package_v2",
            "extension_activation_v2",
            "extension_pin_v2",
            "extension_contribution_v2",
        ],
    )?;
    ensure!(
        !copy
            .prepare(
                "SELECT 1 FROM (
            SELECT package_id,package_digest FROM extension_activation_v2
            UNION ALL SELECT package_id,package_digest FROM extension_pin_v2
        ) g LEFT JOIN extension_package_v2 p USING(package_id,package_digest)
          WHERE p.package_id IS NULL
        UNION ALL SELECT 1 FROM extension_contribution_v2 c
            LEFT JOIN extension_package_v2 p USING(package_digest) WHERE p.package_id IS NULL"
            )?
            .exists([])?,
        "missing plugin revision"
    );
    let retiring = Extensions::has_legacy_sources(source)?;
    for &(table, order) in CATALOG {
        if retiring && table != "extension_event_v2" {
            continue;
        }
        if present(source, table)? {
            rehearsal::unchanged(
                source,
                copy,
                &format!("SELECT * FROM {table} ORDER BY {order}"),
            )?;
        }
    }
    Ok(())
}
