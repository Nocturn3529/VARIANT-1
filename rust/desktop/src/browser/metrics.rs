use block2::RcBlock;
use eframe::egui::Context;
use objc2::{MainThreadMarker, runtime::AnyObject};
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::WKContentWorld;
use std::{
    cell::OnceCell,
    rc::Rc,
    time::{Duration, Instant},
};
use wry::{WebView, WebViewExtMacOS};

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REPLY: usize = 128;
const SOURCE: &str = r#"
const nav = performance.getEntriesByType("navigation")[0];
const resources = performance.getEntriesByType("resource");
const count = Math.min(resources.length, 512);
let known = 0, errors = 0, longest = 0;
for (let i = 0; i < count; i++) {
    const entry = resources[i];
    const status = entry.responseStatus;
    if (Number.isInteger(status) && status >= 100 && status <= 599) {
        known++;
        if (status >= 400) errors++;
    }
    longest = Math.max(longest, entry.duration);
}
return JSON.stringify([
    window.innerWidth, window.innerHeight,
    Math.round(nav?.domContentLoadedEventEnd ?? 0), Math.round(nav?.loadEventEnd ?? 0),
    resources.length, known, errors, Math.round(longest)
]);
"#;

fn summary(raw: &str) -> Option<String> {
    if raw.len() > MAX_REPLY {
        return None;
    }
    let [width, height, dom, load, total, known, errors, longest] =
        serde_json::from_str::<[u32; 8]>(raw).ok()?;
    let count = total.min(512);
    if !(1..=65535).contains(&width)
        || !(1..=65535).contains(&height)
        || dom.max(load).max(longest) > 86_400_000
        || (load != 0 && load < dom)
        || errors > known
        || known > count
        || (count == 0 && longest != 0)
    {
        return None;
    }
    let timing = |ms| {
        if ms == 0 {
            "unavailable".to_owned()
        } else {
            format!("{ms} ms")
        }
    };
    let mut text = format!(
        "Page metrics · viewport {width}×{height} CSS px · DOMContentLoaded {} · load {} · resources sampled {count}/{total}",
        timing(dom),
        timing(load)
    );
    if count > 0 {
        text.push_str(&format!(" · longest resource {}", timing(longest)));
        if known == 0 {
            text.push_str(" · HTTP statuses unavailable");
        } else {
            text.push_str(&format!(
                " · HTTP 4xx/5xx {errors} of {known} reported statuses"
            ));
        }
    }
    Some(text)
}

struct Sample {
    document: u64,
    started: Instant,
    result: Rc<OnceCell<Option<String>>>,
}

#[derive(Default)]
pub(super) struct Metrics(Option<Sample>);

impl Metrics {
    pub(super) fn pending(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn sample(&mut self, view: &WebView, document: u64, ctx: &Context) {
        if document == 0 {
            self.0 = None;
            return;
        }
        if self
            .0
            .as_ref()
            .is_some_and(|sample| sample.document == document && sample.started.elapsed() < TIMEOUT)
        {
            return;
        }
        let sample = self.0.insert(Sample {
            document,
            started: Instant::now(),
            result: Rc::default(),
        });
        let weak = Rc::downgrade(&sample.result);
        let repaint = ctx.clone();
        let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            let Some(result) = weak.upgrade() else { return };
            let data = if error.is_null() {
                unsafe { value.as_ref() }
                    .and_then(|v| v.downcast_ref::<NSString>())
                    .filter(|s| s.len() <= MAX_REPLY)
                    .and_then(|s| summary(&s.to_string()))
            } else {
                None
            };
            let _ = result.set(data);
            repaint.request_repaint();
        });
        let main = MainThreadMarker::new().expect("WebKit runs on the UI thread");
        ctx.request_repaint_after(TIMEOUT);
        unsafe {
            let world = WKContentWorld::defaultClientWorld(main);
            view.webview()
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(SOURCE),
                    None,
                    None,
                    &world,
                    Some(&done),
                );
        }
    }

    pub(super) fn collect(&mut self, document: u64) -> Option<String> {
        let sample = self.0.as_ref()?;
        if document == 0 || document != sample.document || sample.started.elapsed() >= TIMEOUT {
            self.0 = None;
            return None;
        }
        let result = sample.result.get()?.clone();
        self.0 = None;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_aggregate_numbers_can_reach_the_summary() {
        let report = summary("[1280,720,314,820,901,5,2,83]").unwrap();
        assert_eq!(
            report,
            "Page metrics · viewport 1280×720 CSS px · DOMContentLoaded 314 ms · load 820 ms · resources sampled 512/901 · longest resource 83 ms · HTTP 4xx/5xx 2 of 5 reported statuses"
        );
        let opaque = summary("[320,240,0,0,2,0,0,15]").unwrap();
        assert!(opaque.contains("load unavailable"));
        assert!(opaque.contains("HTTP statuses unavailable"));
        assert!(!opaque.contains("4xx/5xx"));
        assert!(!summary("[320,240,1,2,0,0,0,0]").unwrap().contains("HTTP"));
        for raw in [
            r#"[1,2,3,4,5,6,7,"https://private.invalid"]"#,
            "[100,100,1,2,10,5,2,0,0]",
            "[100,100,1,2,10,5,2]",
            "[0,100,0,0,0,0,0,0]",
            "[1,1,2,1,0,0,0,0]",
            "[1,1,0,0,0,0,0,2]",
            "[1,1,0,0,4,1,2,0]",
            "[1,1,0,0,1000,513,1,0]",
            "[1,1,0,0,1,1,0,86400001]",
            "[1,1,0,0,1,1,-1,0]",
            "[1,1,0,0,1,null,0,0]",
        ] {
            assert!(summary(raw).is_none(), "{raw}");
        }
        assert!(summary(&format!("{}[1,1,0,0,0,0,0,0]", " ".repeat(MAX_REPLY))).is_none());
    }

    #[test]
    fn sample_is_single_use_and_expires_with_its_document_or_deadline() {
        let pending = || {
            Metrics(Some(Sample {
                document: 7,
                started: Instant::now(),
                result: Rc::default(),
            }))
        };
        let mut metrics = pending();
        assert_eq!(metrics.collect(7), None);
        assert!(metrics.pending());
        metrics
            .0
            .as_ref()
            .unwrap()
            .result
            .set(Some("fresh".into()))
            .unwrap();
        assert_eq!(metrics.collect(7).as_deref(), Some("fresh"));
        assert_eq!(metrics.collect(7), None);
        assert!(!metrics.pending());
        for doc in [0, 7, 8] {
            let mut metrics = pending();
            let sample = metrics.0.as_mut().unwrap();
            if doc == 7 {
                sample.started -= TIMEOUT;
            }
            sample.result.set(Some("old".into())).unwrap();
            let late = Rc::downgrade(&sample.result);
            assert_eq!(metrics.collect(doc), None);
            assert!(!metrics.pending());
            assert!(late.upgrade().is_none());
        }
    }
}
