use super::Request;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(crate) struct Images(Arc<Mutex<Option<Observation>>>);

struct Observation {
    execution: String,
    tool: String,
    image: Option<Value>,
}

impl Images {
    pub(crate) fn begin(&self, execution: &str, tool: &str) {
        *self.0.lock().unwrap() = Some(Observation {
            execution: execution.to_owned(),
            tool: tool.to_owned(),
            image: None,
        });
    }

    pub(crate) fn take(&self, execution: &str) -> Option<Value> {
        self.0
            .lock()
            .unwrap()
            .take_if(|item| item.execution == execution)?
            .image
    }

    pub(in crate::native) fn deliver(&self, origin: &Value, image: Value) -> Result<()> {
        let mut slot = self.0.lock().unwrap();
        let item = slot
            .as_mut()
            .filter(|item| {
                origin["cell_execution_id"] == item.execution
                    && origin["outer_tool_call_id"] == item.tool
            })
            .context("inactive capture")?;
        item.image = Some(image);
        Ok(())
    }
}

impl Request<'_> {
    pub(super) async fn capture(
        &self,
        result: &mut Value,
        prior: &Value,
        current: &Value,
        view: &mut Value,
    ) -> Result<()> {
        ensure!(
            prior["url"] == current["url"]
                && prior["document_epoch"] == current["document_epoch"]
                && ["tab_id", "owner_chat_id", "url"]
                    .iter()
                    .all(|key| result.get(key).is_none_or(|v| *v == current[*key])),
            "browser document changed before capture"
        );
        ensure!(
            result.get("media_type").is_none_or(|v| v == "image/png"),
            "expected PNG"
        );
        let width = result["image_width"]
            .as_u64()
            .context("missing capture width")?;
        let height = result["image_height"]
            .as_u64()
            .context("missing capture height")?;
        ensure!(
            width > 0 && height > 0 && width.saturating_mul(height) <= 16_777_216,
            "invalid capture size"
        );
        let key = if result.get("image").is_some() {
            "image"
        } else {
            "data_b64"
        };
        let Value::String(body) = result[key].take() else {
            anyhow::bail!("missing capture")
        };
        ensure!(body.len() <= 8_000_000, "capture exceeds image budget");
        let store = self.browser.artifacts.clone();
        let chat = self.call.chat_id.clone();
        let call = self.call.clone();
        let (reference, size, image, blob) = tokio::task::spawn_blocking(move || {
            let raw = STANDARD.decode(&body).context("invalid capture encoding")?;
            let reader = image::ImageReader::with_format(
                std::io::Cursor::new(&raw),
                image::ImageFormat::Png,
            );
            let (w, h) = reader.into_dimensions()?;
            ensure!(
                u64::from(w) == width && u64::from(h) == height,
                "capture dimensions changed"
            );
            let reference = store.put_bytes(&raw, "image/png", "browser_screenshot", &chat)?;
            let mut image = json!({"media_type":"image/png"});
            image["data_b64"] = Value::String(body);
            let blob = variant1_runtime::artifact_tools::ArtifactTools::new(
                store,
                &call.cwd,
                &chat,
                &call.origin,
                &call.dispatch,
            )?
            .blob(&reference)?;
            Ok::<_, anyhow::Error>((reference, raw.len(), image, blob))
        })
        .await??;
        let active = self.browser.runs.lock().unwrap();
        let run = active
            .get(&self.call.chat_id)
            .filter(|r| r.id == self.call.run_id && !r.finalizing && !*r.cancel.borrow())
            .context("capture no longer belongs to an active turn")?;
        ensure!(
            !self.cancel.is_cancelled() && self.browser.inside.lock().unwrap().epoch == self.epoch,
            "capture cancelled"
        );
        run.images.deliver(&self.call.origin, image)?;
        view["artifact"] = json!({"ref":reference,"media_type":"image/png","bytes":size});
        view["image"] = blob;
        view["image_width"] = width.into();
        view["image_height"] = height.into();
        Ok(())
    }
}
