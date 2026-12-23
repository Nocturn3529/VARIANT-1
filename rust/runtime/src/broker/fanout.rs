use anyhow::{ensure, Context, Result};
use serde_json::Value;
use tokio::sync::Semaphore;

pub(super) struct Limit {
    width: usize,
    pub(super) slots: Semaphore,
}

impl Limit {
    pub(super) fn for_cell(namespace: &Value, host: usize) -> Result<Self> {
        let requested = match namespace.get("host_fanout") {
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=64).contains(n))
                .context("invalid host_fanout")? as usize,
            None => host,
        };
        let width = host.min(requested);
        ensure!(width > 0, "kernel concurrency unavailable");
        Ok(Self {
            width,
            slots: Semaphore::new(width),
        })
    }

    pub(super) fn batch_width(&self, requested: &Value) -> Result<usize> {
        if requested.is_null() {
            return Ok(self.width);
        }
        let count = requested
            .as_u64()
            .or_else(|| requested.as_i64().map(|_| 1))
            .context("max_concurrency must be an integer")?;
        Ok(count.clamp(1, self.width as u64) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn route_caps_cover_both_individual_requests_and_bounded_batches() -> Result<()> {
        for (namespace, expected) in [
            (json!({}), 8),
            (json!({"host_fanout":1}), 1),
            (json!({"host_fanout":3}), 3),
            (json!({"host_fanout":64}), 8),
        ] {
            let limit = Limit::for_cell(&namespace, 8)?;
            let held = limit.slots.try_acquire_many(expected as u32)?;
            assert!(limit.slots.try_acquire().is_err());
            assert_eq!(limit.batch_width(&Value::Null)?, expected);
            assert_eq!(limit.batch_width(&json!(u64::MAX))?, expected);
            assert_eq!(limit.batch_width(&json!(2))?, 2.min(expected));
            assert_eq!(limit.batch_width(&json!(-1))?, 1);
            assert_eq!(limit.batch_width(&json!(0))?, 1);
            assert!(limit.batch_width(&json!("8")).is_err());
            drop(held);
            assert_eq!(limit.slots.available_permits(), expected);
        }
        for value in [
            json!(0),
            json!(-1),
            json!(65),
            json!(null),
            json!(false),
            json!("8"),
        ] {
            assert!(Limit::for_cell(&json!({"host_fanout":value}), 8).is_err());
        }
        Ok(())
    }
}
