use super::*;
use serde::Serialize;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    base_url: String,
    autostart: bool,
}

impl Endpoint {
    fn valid(&self) -> bool {
        let base = &self.base_url;
        let Ok(url) = url::Url::parse(base) else {
            return false;
        };
        base.len() <= 2048
            && base.is_ascii()
            && matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.port() != Some(0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.as_str().trim_end_matches('/') == base
            && !["%2e", "%25", "%2f", "%5c"]
                .iter()
                .any(|token| url.path().to_ascii_lowercase().contains(token))
    }

    fn local(&self) -> bool {
        origin(&self.base_url)
            && url::Url::parse(&self.base_url).is_ok_and(|url| {
                url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            })
    }

    pub(super) fn parse(value: &Value, rows: &[Choice]) -> Option<Self> {
        let saved = Self::deserialize(value).ok()?;
        let row = rows.iter().find(|r| r.provider == "searxng")?;
        let url = url::Url::parse(&saved.base_url).ok()?;
        (saved.valid()
            && row.access == Access::Anonymous
            && row.origins.first()? == &url.origin().ascii_serialization()
            && row.autostart == (row.managed && saved.local() && saved.autostart))
            .then_some(saved)
    }
}

pub(super) struct Editor {
    draft: Endpoint,
    reviewing: bool,
}

impl Panel {
    pub(in crate::ui::settings) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn open_editor(&mut self) -> Option<()> {
        if !self.service_available
            || self.chosen.is_some()
            || self.pending.is_some()
            || self.service.is_some()
        {
            return None;
        }
        let draft = self.list.as_ref()?.endpoint.clone()?;
        self.editor = Some(Editor {
            draft,
            reviewing: false,
        });
        self.serial += 1;
        Some(())
    }

    fn save_endpoint(&mut self, now: Instant) -> Option<Value> {
        self.tick(now);
        let editor = self.editor.as_ref()?;
        let list = self.list.as_ref()?;
        let active = self.active?;
        let managed = list.rows.iter().find(|r| r.provider == "searxng")?.managed;
        let draft = editor.draft.clone();
        if !editor.reviewing
            || !self.service_available
            || self.pending.is_some()
            || list.endpoint.as_ref()? == &draft
            || list.running && list.endpoint.as_ref()?.base_url != draft.base_url
            || !draft.valid()
            || draft.autostart && !(managed && draft.local())
        {
            return None;
        }
        let proof = list.proof.clone();
        let id = self.begin(now, Some((active, proof.clone())));
        let msg = json!({"type":"web_search:choices:select","request_id":id,"provider":PROVIDERS[active].0,
            "confirmed":true,"review_id":proof,"searxng":draft});
        self.pending.as_mut()?.endpoint = Some(draft);
        Some(msg)
    }

    pub(super) fn edit_endpoint(&mut self, ui: &mut Ui, now: Instant) -> Option<Value> {
        let list = self.list.as_ref()?;
        let saved = list.endpoint.as_ref()?;
        let row = list.rows.iter().find(|r| r.provider == "searxng")?;
        let active = list.rows.get(self.active?)?.provider == "searxng";
        let editor = self.editor.as_mut()?;
        forms::section(ui, "SearXNG server");
        if editor.reviewing {
            forms::subheading(ui, "Review server settings");
            for (title, item) in [("Current", saved), ("Proposed", &editor.draft)] {
                forms::inset(ui, |ui| {
                    ui.label(forms::caption(title));
                    ui.add(
                        Label::new(RichText::new(&item.base_url).monospace())
                            .wrap()
                            .selectable(true),
                    );
                    ui.label(if item.autostart {
                        "Automatic startup on"
                    } else {
                        "Automatic startup off"
                    });
                });
            }
            ui.label(if active {
                "Future searches in all chats will send queries to this address. Saving cancels searches in progress."
            } else {
                "This saves the address for all chats. The current provider stays selected. Switching to SearXNG later will send searches to this address."
            });
            if editor.draft.autostart {
                ui.label("With SearXNG selected, a regular launch can start the managed container on this computer.");
            }
            ui.weak("Saving does not start or contact the server.");
            let mut save = false;
            ui.horizontal_wrapped(|ui| {
                if ui.button("Back").clicked() {
                    editor.reviewing = false;
                }
                save = ui.button("Save server settings").clicked();
            });
            if save {
                return self.save_endpoint(now);
            }
        } else {
            ui.label("Base URL");
            ui.add_enabled(
                !list.running,
                TextEdit::singleline(&mut editor.draft.base_url)
                    .char_limit(2048)
                    .desired_width(f32::INFINITY)
                    .font(TextStyle::Monospace)
                    .hint_text("http://127.0.0.1:8888"),
            );
            if list.running {
                ui.weak("Stop the managed server in SearXNG status and refresh before changing its address.");
            }
            let mut proposed = editor.draft.clone();
            proposed.base_url = proposed.base_url.trim().trim_end_matches('/').to_owned();
            let can_start = row.managed && proposed.local();
            if !can_start {
                proposed.autostart = false;
            }
            if !proposed.valid() {
                ui.weak("Enter a complete HTTP or HTTPS address without credentials, a query or a fragment.");
            }
            forms::row(
                ui,
                "Start managed server with VARIANT-1",
                if can_start {
                    "Applies when SearXNG is selected. Uses the configured container runtime."
                } else {
                    "Requires a managed server at a local HTTP address on 127.0.0.1 or [::1]."
                },
                44.,
                |ui| {
                    ui.add_enabled_ui(can_start, |ui| {
                        forms::switch(ui, "Auto-start SearXNG", &mut proposed.autostart)
                    })
                },
            );
            if can_start {
                editor.draft.autostart = proposed.autostart;
            }
            let mut cancel = false;
            ui.horizontal_wrapped(|ui| {
                cancel = ui.button("Cancel").clicked();
                if ui
                    .add_enabled(
                        proposed.valid() && &proposed != saved,
                        Button::new("Review changes…"),
                    )
                    .clicked()
                {
                    editor.draft = proposed;
                    editor.reviewing = true;
                }
            });
            if cancel {
                self.editor = None;
                self.serial += 1;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{ack, response};
    use super::*;

    #[test]
    fn edits_keep_the_selected_provider_and_require_a_fresh_matching_ack() {
        let now = Instant::now();
        let mut d = Deck::default();
        d.online(1);
        d.active = "chat".into();
        d.web_search_choices = true;
        for (enabled, expires, bad) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
            (true, false, false),
        ] {
            d.searxng_review = enabled;
            let (mut panel, read) = Panel::open(&d, now).unwrap();
            let mut result = response(&read);
            result["searxng_config"] = json!({"base_url":"http://127.0.0.1:8123","autostart":true});
            panel.receive(&result, now);
            if !enabled {
                assert!(panel.open_editor().is_none());
                continue;
            }
            panel.open_editor().unwrap();
            panel.editor.as_mut().unwrap().draft.base_url = "https://search.invalid".into();
            assert!(panel.save_endpoint(now).is_none());
            panel.editor.as_mut().unwrap().reviewing = true;
            assert!(panel.save_endpoint(now).is_none());
            panel.editor.as_mut().unwrap().draft.autostart = false;
            if expires {
                assert!(
                    panel
                        .save_endpoint(now + Duration::from_secs(121))
                        .is_none()
                );
                assert!(panel.editor.is_none() && panel.list.is_none());
                continue;
            }
            let change = panel.save_endpoint(now).unwrap();
            assert!(panel.saving());
            assert_eq!(change["provider"], "variant1");
            assert_eq!(
                change["searxng"],
                json!({"base_url":"https://search.invalid","autostart":false})
            );
            assert!(panel.save_endpoint(now).is_none());
            let mut receipt = ack(&change);
            if !bad {
                receipt["searxng"] = change["searxng"].clone();
            }
            panel.receive(&receipt, now);
            assert!(!panel.saving());
            assert_eq!(panel.active, (!bad).then_some(1));
        }
        for base in [
            "https://u:p@host.invalid",
            "http://host.invalid:0",
            "https://host.invalid/x?query",
            "https://host.invalid/x%2fy",
            "file:///tmp",
        ] {
            assert!(
                !Endpoint {
                    base_url: base.into(),
                    autostart: false
                }
                .valid()
            );
        }
    }
}
