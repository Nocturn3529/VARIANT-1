use super::Report;
use crate::host::compare::{Files, Jobs};
use serde_json::json;

pub(super) fn receipt(report: &Report) -> Option<String> {
    let checked = report.artifacts.as_ref()?;
    let original = checked.original.as_ref()?;
    let trial = checked.trial.as_ref()?;
    let [job] = report.trial_jobs.as_slice() else {
        return None;
    };
    let rows = [
        ("Indexed objects", 1, 1),
        ("Access grants", 1, 1),
        ("Typed access grants", 1, 1),
        ("Retired scopes", 0, 0),
    ];
    let warnings = [
        super::LOCKS,
        "Review scheduled and queued automations before launch.",
        "Review pending or failed task notifications.",
        "Some jobs need the Python host or have unclear ownership. Check both profiles before starting a service or retrying work.",
        "Some work remains unfinished.",
    ];
    if *original
        != (Files {
            objects: 1,
            bytes: 13,
        })
        || *trial
            != (Files {
                objects: 2,
                bytes: 13,
            })
        || !checked
            .rows
            .iter()
            .map(|r| (r.label, r.retained, r.added))
            .eq(rows.map(|(label, retained, added)| (label, Some(retained), added)))
        || report.trial != warnings
        || *job
            != (Jobs {
                label: "Python automation results",
                queued: 0,
                continuation: 1,
                retry: 0,
                held: 0,
            })
    {
        return None;
    }
    let grants = &checked.rows[1];
    Some(
        json!({
            "verifyArtifacts": true,
            "originalFiles": original.objects,
            "trialFiles": trial.objects,
            "originalBytes": original.bytes,
            "trialBytes": trial.bytes,
            "retainedGrants": grants.retained?,
            "extraGrants": grants.added,
            "resumedAutomations": job.continuation
        })
        .to_string(),
    )
}
