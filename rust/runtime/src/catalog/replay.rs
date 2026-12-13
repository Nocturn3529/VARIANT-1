use super::{
    evidence::Evidence,
    operator::{digest, field, label, now, Candidate, CatalogReleases, PRIVATE},
};
use crate::{
    bridge::Cancellation, execution_store::new_execution_id, mutation::contract,
    mutation_worker::MutationWorkerClient,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;

fn keys(request: &Value, fields: &[&str]) -> Result<()> {
    ensure!(
        request
            .as_object()
            .is_some_and(|v| v.keys().all(|k| fields.contains(&k.as_str()))),
        "unknown release field"
    );
    Ok(())
}

pub(super) fn compatibility(value: &Value) -> Result<()> {
    keys(value, &["profile", "models"])?;
    ensure!(
        value["profile"] == "disclosure.topk.v1",
        "unsupported disclosure profile"
    );
    let models = value["models"].as_array().context("missing model set")?;
    ensure!(
        !models.is_empty() && models.len() <= 512,
        "invalid model set"
    );
    let mut names = HashSet::new();
    for model in models {
        ensure!(
            model.as_str().is_some_and(|s| label(s) && names.insert(s)),
            "invalid or duplicate model"
        );
    }
    Ok(())
}

impl CatalogReleases {
    pub async fn replay(
        &self,
        chat: &str,
        id: &str,
        request: &Value,
        cancel: &Cancellation,
    ) -> Result<Value> {
        keys(
            request,
            &[
                "cases",
                "held_out",
                "baseline_passes",
                "oracle_digest",
                "evaluator_version",
            ],
        )?;
        ensure!(
            request["held_out"] == true,
            "catalog replay must be explicitly held out"
        );
        let oracle = field(request, "oracle_digest")?;
        ensure!(
            oracle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)),
            "replay requires an oracle digest without oracle content"
        );
        let evaluator = field(request, "evaluator_version")?;
        let cases = &request["cases"];
        let entries = cases.as_array().context("missing held-out cases")?;
        ensure!(
            !entries.is_empty() && entries.iter().all(|case| case.get("expected").is_some()),
            "held-out cases require expected results"
        );
        let baseline = request["baseline_passes"]
            .as_i64()
            .context("missing baseline pass count")?
            .clamp(0, entries.len() as i64);
        ensure!(!cancel.is_cancelled(), "catalog replay cancelled");
        let before = self.write(|db| self.candidate(db, chat, id))?;
        let mut tested = contract::test(
            &self.worker,
            &before.draft,
            &before.contracts,
            Some(cases),
            &[],
            cancel,
        )
        .await?;
        tested["authority"] = "replay".into();
        self.write(|db|{
            ensure!(!cancel.is_cancelled(),"catalog replay cancelled");
            let current = self.candidate(db,chat,id)?;
            ensure!(current.fingerprint==before.fingerprint,"replay candidate changed");
            let results = tested["results"].as_array().context("missing replay results")?;
            ensure!(results.len()==entries.len(),"incomplete replay");
            let passes = results.iter().filter(|r|r["ok"]==true).count() as i64;
            let uplift = passes - baseline;
            let eligible = tested["ok"]==true && passes as usize==entries.len() && uplift>0
                && tested["dependencies"]==current.draft["dependencies"];
            let status = if eligible {"passed"} else {"failed"};
            let execution = MutationWorkerClient::execution_status();
            let replay = new_execution_id("replay")?;
            let (reference,sha)=self.put(cases,"catalog_release_private_replay_cases",PRIVATE)?;
            ensure!(tested["cases_sha256"]==sha,"held-out test digest changed");
            let mut public=json!({"replay_id":replay,"case_count":entries.len(),"candidate_passes":passes,
                "baseline_passes":baseline,"uplift":uplift,"held_out":true,"oracle_digest":oracle,
                "status":status,"execution_mode":execution["execution_mode"],"execution_grade":execution["execution_grade"],
                "promotion_eligible":eligible});
            let payload = json!({"replay_id":replay,"candidate_sha256":current.fingerprint,"cases_ref":reference,
                "cases_sha256":sha,"test_receipt_digest":digest(&tested)?,"execution":execution});
            let evidence=self.record(db,&current.draft,Evidence{level:"E3",kind:"paired_held_out_replay",
                evaluator,provenance:if eligible {"promotion-eligible-user-authorized-replay-worker"}
                else {"nonpromoting-mutation-replay-worker"},payload,public:public.clone()})?;
            db.execute("INSERT INTO catalog_release_replay(replay_id,chat_id,draft_id,cases_ref,cases_sha256,evaluator_version,
                candidate_passes,baseline_passes,case_count,held_out,oracle_digest,status,execution_json,promotion_eligible,evidence_id,created_at)
                VALUES(?,?,?,?,?,?,?,?,?,1,?,?,?,?,?,?)",params![replay,chat,id,reference,sha,evaluator,passes,baseline,entries.len(),
                oracle,status,execution.to_string(),eligible,evidence["evidence_id"].as_str(),now()?])?;
            ensure!(!cancel.is_cancelled(),"catalog replay cancelled");
            public["evidence"]=evidence;
            Ok(public)
        })
    }

    pub(super) fn paired(&self, db: &Connection, candidate: &Candidate) -> Result<Value> {
        let chat = field(&candidate.draft, "chat_id")?;
        let draft = field(&candidate.draft, "draft_id")?;
        let record = self
            .latest(db, chat, draft, "E3")
            .context("E4 requires a passing paired held-out replay")?;
        let checked = &record["payload"];
        let public = &record["public"];
        ensure!(
            checked["candidate_sha256"] == candidate.fingerprint,
            "replay candidate changed"
        );
        ensure!(
            record["kind"] == "paired_held_out_replay"
                && public["held_out"] == true
                && public["status"] == "passed"
                && public["promotion_eligible"] == true
                && checked["replay_id"] == public["replay_id"],
            "E4 requires a passing paired held-out replay"
        );
        let reference = field(checked, "cases_ref")?;
        let hash = field(checked, "cases_sha256")?;
        let cases = self.read(reference, hash, PRIVATE)?;
        let length = cases.as_array().context("invalid replay cases")?.len();
        ensure!(
            length > 0 && public["case_count"] == length && public["candidate_passes"] == length,
            "incomplete replay evidence"
        );
        let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM catalog_release_replay
            WHERE chat_id=? AND draft_id=? AND replay_id=? AND evidence_id=? AND cases_ref=? AND cases_sha256=?
            AND evaluator_version=? AND oracle_digest=? AND held_out=1 AND status='passed' AND promotion_eligible=1
            AND case_count=? AND candidate_passes=case_count AND baseline_passes=? AND baseline_passes<candidate_passes)",
            params![chat,draft,field(public,"replay_id")?,field(&record,"evidence_id")?,reference,hash,
                field(&record,"evaluator_version")?,field(public,"oracle_digest")?,length,public["baseline_passes"].as_i64()],
            |r|r.get(0))?;
        ensure!(valid, "replay evidence changed");
        Ok(record)
    }

    pub fn approve_e4(&self, chat: &str, draft: &str, request: &Value) -> Result<Value> {
        keys(
            request,
            &[
                "approval_note",
                "security_report",
                "canary_report",
                "compatibility",
                "evaluator_version",
            ],
        )?;
        ensure!(
            request["security_report"]["status"] == "passed",
            "security report has not passed"
        );
        ensure!(
            request["canary_report"]["status"] == "passed",
            "canary report has not passed"
        );
        let evaluator = field(request, "evaluator_version")?;
        let note = request["approval_note"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("explicit approval note required")?;
        let profile = &request["compatibility"];
        compatibility(profile)?;
        self.write(|db|{
            let candidate=self.candidate(db,chat,draft)?;
            let paired=self.paired(db,&candidate)?;
            let replay=&paired["public"]["replay_id"];
            self.record(db,&candidate.draft,Evidence{
                level:"E4",kind:"release_approval",evaluator,provenance:"explicit_operator_approval",
                payload:json!({"security_report":request["security_report"],"canary_report":request["canary_report"],
                    "approval_note":note,"compatibility":profile,"approved_by":self.actor,"candidate_sha256":candidate.fingerprint,
                    "capsule_sha256":digest(&Self::prototype(&candidate.draft))?,
                    "replay_id":replay,"replay_sha256":paired["payload_sha256"]}),
                public:json!({"security_status":"passed","canary_status":"passed","compatibility":profile,
                    "approved_by":self.actor,"replay_id":replay})
            })
        })
    }
}
