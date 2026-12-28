use super::*;
use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::WKContentWorld;
use std::time::{Duration, Instant};
use uuid::Uuid;
use wry::WebViewExtMacOS;

const SOURCE: &str = include_str!("outline.js");
const MAX_BYTES: usize = 48 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);
const EXPIRES: Duration = Duration::from_secs(60);

type Items = Vec<(u8, String)>;

fn parse(raw: &str) -> Option<Items> {
    if raw.len() > MAX_BYTES {
        return None;
    }
    let rows: Items = serde_json::from_str(raw).ok()?;
    if rows.len() > 96 || rows.iter().any(|(level, label)| {
        *level > 6 || label.trim().is_empty() || label.chars().count() > 96 ||
        label.chars().any(|c| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    }) {
        return None;
    }
    Some(rows)
}

struct Request {
    started: Instant,
    jump: bool,
    result: Rc<OnceCell<Option<String>>>,
}

impl Request {
    fn start(view: &WebView, ctx: &Context, token: Uuid, target: Option<usize>) -> Self {
        let target = target.map_or(-1, |index| index as i32);
        let script = format!("const token='{token}', target={target};\n{SOURCE}");
        let result = Rc::new(OnceCell::new());
        let pending = Rc::downgrade(&result);
        let repaint = ctx.clone();
        let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            let Some(pending) = pending.upgrade() else {
                return;
            };
            let value = if error.is_null() {
                unsafe { value.as_ref() }
                    .and_then(|v| v.downcast_ref::<NSString>())
                    .filter(|s| s.len() <= MAX_BYTES)
                    .map(|s| s.to_string())
            } else {
                None
            };
            let _ = pending.set(value);
            repaint.request_repaint();
        });
        let main = MainThreadMarker::new().expect("WebKit runs on the UI thread");
        unsafe {
            view.webview()
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(&script),
                    None,
                    None,
                    &WKContentWorld::defaultClientWorld(main),
                    Some(&done),
                );
        }
        ctx.request_repaint_after(TIMEOUT);
        Self {
            started: Instant::now(),
            jump: target >= 0,
            result,
        }
    }
}

pub(super) struct Outline {
    token: Uuid,
    document: u64,
    serial: u64,
    since: Instant,
    pending: Option<Request>,
    items: Items,
    filter: String,
    links: bool,
    notice: &'static str,
    #[cfg(feature = "smoke")]
    heading: Option<Pos2>,
}

impl Outline {
    fn read(tab: &Tab, ctx: &Context) -> Option<Self> {
        if !tab.local_document() || tab.loading.get() || tab.failure.is_some() {
            return None;
        }
        let token = Uuid::new_v4();
        let view = tab.view.as_ref()?;
        ctx.request_repaint_after(EXPIRES);
        Some(Self {
            token,
            document: tab.document.get(),
            serial: tab.tracker.borrow().serial(),
            since: Instant::now(),
            pending: Some(Request::start(view, ctx, token, None)),
            items: Vec::new(),
            filter: String::new(),
            links: false,
            notice: "",
            #[cfg(feature = "smoke")]
            heading: None,
        })
    }

    fn settle(&mut self, now: Instant) -> bool {
        if now.duration_since(self.since) >= EXPIRES {
            self.pending = None;
            self.items.clear();
            self.notice = "Outline expired. Refresh to read this page again.";
            return false;
        }
        let Some(request) = self.pending.as_ref() else {
            return false;
        };
        let timeout = now.duration_since(request.started) >= TIMEOUT;
        if !timeout && request.result.get().is_none() {
            return false;
        }
        let request = self.pending.take().unwrap();
        let data = request.result.get().and_then(|value| value.as_deref());
        if timeout {
            self.notice = "The page did not respond. Refresh to try again.";
        } else if request.jump {
            if data == Some("moved") {
                return true;
            }
            self.notice = "The page changed. Refresh the outline.";
        } else if let Some(items) = data.and_then(parse) {
            self.links = items.iter().all(|entry| entry.0 == 0);
            self.items = items;
            return false;
        } else {
            self.notice = "This page could not be outlined.";
        }
        self.items.clear();
        false
    }

    fn rows(&self) -> impl Iterator<Item = (usize, &(u8, String))> {
        let filter = self.filter.trim().to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(move |(_, (level, label))| {
                (*level == 0) == self.links
                    && (filter.is_empty() || label.to_lowercase().contains(&filter))
            })
    }
}

impl Tab {
    pub(super) fn outline_panel(&mut self, ui: &mut Ui, area: Rect, eligible: bool) -> f32 {
        let Some(mut outline) = self.outline.take() else {
            return 0.;
        };
        if !eligible
            || area.height() < 108.
            || self.loading.get()
            || self.failure.is_some()
            || outline.document != self.document.get()
            || outline.serial != self.tracker.borrow().serial()
            || !self.local_document()
            || outline.settle(Instant::now())
        {
            ui.ctx().request_repaint();
            return 0.;
        }
        let height = (area.height() - 36.).min(245.);
        let rect = area.with_max_y(area.top() + height);
        ui.painter().rect_filled(rect, 0., PANEL);
        let mut panel = sub(
            ui,
            rect.shrink(4.),
            ("outline", &self.meta.id, outline.token),
        );
        let mut close = false;
        let mut refresh = false;
        let mut jump = None;
        panel.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            ui.selectable_value(&mut outline.links, false, "Headings");
            ui.selectable_value(&mut outline.links, true, "Links");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                close = ui
                    .small_button("×")
                    .on_hover_text("Close page outline")
                    .clicked();
                refresh = ui
                    .small_button("Refresh")
                    .on_hover_text("Read headings and links again")
                    .clicked();
            });
        });
        if close {
            ui.ctx().request_repaint();
            return 0.;
        }
        if refresh {
            self.outline = Outline::read(self, ui.ctx());
            ui.ctx().request_repaint();
            return height;
        }
        if let Some(request) = &outline.pending {
            panel.weak(if request.jump {
                "Moving to section…"
            } else {
                "Reading this page…"
            });
        } else if !outline.notice.is_empty() {
            panel.weak(outline.notice);
        } else {
            if height > 96. {
                panel.add(
                    TextEdit::singleline(&mut outline.filter)
                        .hint_text("Filter outline")
                        .char_limit(100)
                        .desired_width(f32::INFINITY),
                );
            }
            #[cfg(feature = "smoke")]
            let mut heading = None;
            let mut rows = outline.rows().peekable();
            if rows.peek().is_none() {
                panel.weak(if !outline.filter.is_empty() {
                    "No matches"
                } else if outline.links {
                    "No visible links"
                } else {
                    "No visible headings"
                });
            }
            ScrollArea::vertical()
                .id_salt(outline.links)
                .min_scrolled_height(16.)
                .auto_shrink([false, false])
                .show(&mut panel, |ui| {
                    for (index, (level, label)) in rows {
                        let marker = if *level == 0 {
                            "Link".into()
                        } else {
                            format!("H{level}")
                        };
                        let name = format!("{marker}  {label}");
                        let hit = ui
                            .push_id(index, |ui| {
                                ui.add_sized(
                                    [ui.available_width(), 23.],
                                    Label::new(name).truncate().sense(Sense::click()),
                                )
                            })
                            .inner;
                        #[cfg(feature = "smoke")]
                        if index == 0 && hit.interact_rect.contains(hit.rect.center()) {
                            heading = Some(hit.rect.center());
                        }
                        if hit
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(format!("Scroll to {label}"))
                            .clicked()
                        {
                            jump = Some(index);
                        }
                    }
                });
            #[cfg(feature = "smoke")]
            {
                outline.heading = heading;
            }
        }
        if let Some(index) = jump
            && let Some(view) = &self.view
        {
            outline.pending = Some(Request::start(view, ui.ctx(), outline.token, Some(index)));
        }
        self.outline = Some(outline);
        height
    }

    pub(super) fn toggle_outline(&mut self, ctx: &Context) {
        if self.outline.take().is_none() {
            self.outline = Outline::read(self, ctx);
        }
    }
}

#[cfg(feature = "smoke")]
impl Browser {
    pub(crate) fn outline_heading_for_smoke(&self, owner: &str) -> Option<Pos2> {
        let group = self.groups.get(owner)?;
        let tab = &group.tabs[group.current];
        let outline = tab.outline.as_ref()?;
        if outline.pending.is_some() {
            return None;
        }
        assert!(tab.local_document());
        assert!(outline.notice.is_empty(), "{}", outline.notice);
        assert_eq!(
            outline.items,
            [(2, "Panel outline".into()), (0, "Jump link".into())]
        );
        outline.heading
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Outline {
        Outline {
            token: Uuid::nil(),
            document: 5,
            serial: 7,
            since: Instant::now(),
            pending: Some(Request {
                started: Instant::now(),
                jump: false,
                result: Rc::default(),
            }),
            items: vec![],
            filter: String::new(),
            links: false,
            notice: "",
            #[cfg(feature = "smoke")]
            heading: None,
        }
    }

    #[test]
    fn labels_are_bounded_and_only_valid_descriptors_are_displayed() {
        for raw in [
            r#"[[7,"Title"]]"#,
            r#"[[1,"  "]]"#,
            r#"[[0,"private","url"]]"#,
            r#"[[1,"back\u202e"]]"#,
            r#"[[1,"a\nb"]]"#,
        ] {
            assert!(parse(raw).is_none());
        }
        assert!(parse(&serde_json::to_string(&vec![(1, "Intro"); 97]).unwrap()).is_none());
        assert!(parse(&serde_json::to_string(&[(1, "x".repeat(97))]).unwrap()).is_none());
        let mut outline = fixture();
        let raw = r#"[[1,"Welcome"],[0,"Get started"],[2,"Getting started"],[0,"Contact"]]"#;
        outline
            .pending
            .as_ref()
            .unwrap()
            .result
            .set(Some(raw.to_owned()))
            .unwrap();
        assert!(!outline.settle(Instant::now()));
        outline.filter = "STARTED".into();
        assert_eq!(outline.rows().map(|r| r.0).collect::<Vec<_>>(), [2]);
        outline.links = true;
        assert_eq!(outline.rows().map(|r| r.0).collect::<Vec<_>>(), [1]);
        assert!(!outline.settle(Instant::now() + EXPIRES));
        assert!(outline.items.is_empty() && !outline.notice.is_empty());
    }

    #[test]
    fn late_callbacks_and_stale_targets_never_count_as_a_jump() {
        let mut outline = fixture();
        let request = outline.pending.as_mut().unwrap();
        request.jump = true;
        request.result.set(Some("moved".into())).unwrap();
        assert!(!outline.settle(Instant::now() + TIMEOUT));
        assert!(outline.pending.is_none());
        for moved in [false, true] {
            let mut outline = fixture();
            let request = outline.pending.as_mut().unwrap();
            request.jump = true;
            request
                .result
                .set(Some(if moved { "moved" } else { "stale" }.into()))
                .unwrap();
            assert_eq!(outline.settle(Instant::now()), moved);
        }
        let mut tab = Tab {
            outline: Some(fixture()),
            ..Default::default()
        };
        let weak = Rc::downgrade(
            &tab.outline
                .as_ref()
                .unwrap()
                .pending
                .as_ref()
                .unwrap()
                .result,
        );
        tab.show(None);
        assert!(tab.outline.is_none() && weak.upgrade().is_none());
    }
}
