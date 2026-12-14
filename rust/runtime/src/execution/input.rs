use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Input {
    queue: VecDeque<Write>,
    bytes: usize,
    closed: bool,
}

struct Write {
    data: Vec<u8>,
    offset: usize,
    receipt: Value,
}

impl Input {
    pub(super) fn pending(&self) -> bool {
        !self.queue.is_empty()
    }

    pub(super) fn closed(&self) -> bool {
        self.closed
    }

    pub(super) fn enqueue(&mut self, job: &Job, data: Vec<u8>, write_id: String) -> Result<Value> {
        self.enqueue_with(data, write_id, |receipt| {
            job.event("input_queued", receipt)?;
            Ok(receipt.clone())
        })
    }

    pub(super) fn enqueue_with(
        &mut self,
        data: Vec<u8>,
        write_id: String,
        persist: impl FnOnce(&Value) -> Result<Value>,
    ) -> Result<Value> {
        ensure!(!self.closed, "stdin is closed for this process generation");
        ensure!(
            data.len() <= MAX_INPUT,
            "one input write cannot exceed 1 MiB"
        );
        ensure!(
            self.bytes + data.len() <= MAX_INPUT && self.queue.len() < 64,
            "stdin backpressure: pending input queue is full, inspect delivery before retrying"
        );
        let receipt = json!({"write_id":write_id,"state":"queued","accepted_bytes":data.len(),
            "written_bytes":0,"cancel_requested":false});
        let result = persist(&receipt)?;
        self.bytes += data.len();
        self.queue.push_back(Write {
            data,
            offset: 0,
            receipt,
        });
        Ok(result)
    }

    pub(super) fn pump(&mut self, job: &Job, child: &Process) -> Result<bool> {
        let Some(write) = self.queue.front_mut() else {
            return Ok(false);
        };
        if write.receipt["state"] == "queued" {
            write.receipt["state"] = "writing".into();
            write.receipt["written_bytes"] = Value::Null;
            job.event("input_writing", &write.receipt)?;
        }
        if write.offset < write.data.len() {
            let end = (write.offset + 65536).min(write.data.len());
            match child.write(&write.data[write.offset..end]) {
                Ok(0) => return Ok(false),
                Ok(n) => write.offset += n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    return Ok(false)
                }
                Err(e) => {
                    write.receipt["error"] = e.to_string().into();
                    write.receipt["error_type"] = format!("{:?}", e.kind()).into();
                    self.finish(job, "unknown_effect", false)?;
                    self.close(job)?;
                    return Ok(true);
                }
            }
        }
        if write.offset == write.data.len() {
            self.finish(job, "written", false)?;
        }
        Ok(true)
    }

    fn finish(&mut self, job: &Job, state: &str, cancelled: bool) -> Result<()> {
        let mut write = self.queue.pop_front().context("missing pending input")?;
        self.bytes -= write.data.len();
        write.receipt["state"] = state.into();
        write.receipt["cancel_requested"] = cancelled.into();
        if state != "unknown_effect" {
            write.receipt["written_bytes"] = write.offset.into();
        }
        job.event(&format!("input_{state}"), &write.receipt)
    }

    pub(super) fn close(&mut self, job: &Job) -> Result<()> {
        self.closed = true;
        let mut error = None;
        while let Some(write) = self.queue.front() {
            let state = if write.offset != 0 {
                "partial"
            } else if write.receipt["state"] == "writing" {
                "unknown_effect"
            } else {
                "cancelled"
            };
            if let Err(e) = self.finish(job, state, true) {
                error = Some(e);
            }
        }
        error.map_or(Ok(()), Err)
    }
}
