use super::{CellRequest, KernelManager};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde_json::{json, Value};
use std::path::PathBuf;

pub(crate) struct Cell {
    pub call: String,
    pub execution: String,
    pub sequence: u64,
    pub generation: u64,
    pub count: u64,
    pub status: String,
    pub result: String,
    pub root: PathBuf,
    pub revision: u64,
}

impl KernelManager {
    pub(crate) fn turn_cells(
        &self,
        chat: &str,
        run: &str,
        conversation: &str,
        branch: &str,
        limit: usize,
    ) -> Result<Vec<Cell>> {
        let ledger = self.ledger()?;
        let db = ledger.connection()?;
        super::tombstone::require_open(&db, chat)?;
        let mut query=db.prepare_cached(
            "SELECT execution_id,outer_tool_call_id,sequence,kernel_generation,execution_count,status,
                result_ref,result_sha256,workspace_root_ids_json,workspace_revision,work_scope_json,workspace_fingerprint
             FROM kernel_cell_ledger WHERE chat_id=? AND run_id=?
             ORDER BY status='unknown_effect' DESC,sequence LIMIT ?")?;
        let mut records = query.query(params![chat, run, limit])?;
        let mut cells = Vec::new();
        const MAX: u64 = (1 << 53) - 1;
        while let Some(row) = records.next()? {
            let text = |i: usize, max: usize| -> Result<&str> {
                let text = row.get_ref(i)?.as_str()?;
                ensure!((1..=max).contains(&text.len()), "invalid cell metadata");
                Ok(text)
            };
            let scope: Value = serde_json::from_str(text(10, 16384)?)?;
            let roots: Value = serde_json::from_str(text(8, 8192)?)?;
            let root = PathBuf::from(roots[0].as_str().context("missing workspace")?);
            let binding = CellRequest::workspace_binding(
                &root,
                &json!({"work_scope":scope,"workspace_root_ids":roots}),
            )?;
            let cell = Cell {
                execution: text(0, 512)?.into(),
                call: text(1, 2048)?.into(),
                sequence: row.get(2)?,
                generation: row.get(3)?,
                count: row.get(4)?,
                status: text(5, 64)?.into(),
                result: text(6, 128)?.into(),
                root,
                revision: row.get(9)?,
            };
            ensure!(
                scope["chat_id"] == chat
                    && scope["run_id"] == run
                    && scope["conversation_id"] == conversation
                    && scope["branch_id"] == branch
                    && scope["kernel_generation"] == cell.generation
                    && scope["workspace_revision"] == cell.revision
                    && roots.as_array().is_some_and(|a| a.len() == 1)
                    && cell.root.is_absolute()
                    && binding["workspace_fingerprint"] == text(11, 64)?
                    && (1..=MAX).contains(&cell.sequence)
                    && (1..=MAX).contains(&cell.generation)
                    && cell.count <= MAX
                    && cell.result.strip_prefix("artifact://sha256/") == Some(text(7, 64)?),
                "cell evidence mismatch"
            );
            cells.push(cell);
        }
        Ok(cells)
    }
}
