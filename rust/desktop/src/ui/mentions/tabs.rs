use super::*;

pub(in crate::ui) struct Picker {
    owner: String,
    epoch: u64,
    choices: Vec<Reference>,
}

fn choose_tab(ui: &mut Ui, choices: &[Reference], draft: &Draft) -> Option<Action> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.strong("Mention a browser tab");
        if ui.button("Cancel").clicked() {
            action = Some(Action::Close);
        }
    });
    ui.label("Sending shares the tab’s title, address and ID with the selected model and saves the reference in this chat. The model can request to read the page.");
    if choices.is_empty() {
        ui.weak(
            "No eligible loaded tabs. Check the address and wait for the page to finish loading.",
        );
    }
    ScrollArea::vertical()
        .id_salt("mention-tabs")
        .max_height((ui.ctx().content_rect().height() - 238.).clamp(106., 410.))
        .show(ui, |ui| {
            for item in choices {
                ui.separator();
                ui.add(Label::new(&item.label).wrap());
                ui.add(
                    Label::new(RichText::new(&item.detail).monospace())
                        .wrap()
                        .selectable(true),
                );
                let added = draft.contains(item);
                if ui
                    .add_enabled(
                        !added,
                        Button::new(if added { "Added" } else { "Add to draft" }),
                    )
                    .clicked()
                {
                    action = Some(Action::Choose(item.clone()));
                }
            }
        });
    action
}

impl Desktop {
    pub(super) fn tab_mention_button(&mut self, ui: &mut Ui) {
        let owner = &self.deck.active;
        if self.browser.can_mention_tabs(owner) && ui.button("Mention a tab…").clicked() {
            ui.close();
            self.attachments.tab_mentions = Some(Picker {
                owner: owner.clone(),
                epoch: self.deck.epoch,
                choices: self.browser.mention_tabs(owner),
            });
        }
    }

    pub(super) fn tab_mention_modal(&mut self, ctx: &Context, blocked: bool) {
        let Some(p) = self.attachments.tab_mentions.take() else {
            return;
        };
        if blocked
            || !self.mentions_allowed()
            || p.epoch != self.deck.epoch
            || p.owner != self.deck.active
        {
            return;
        }
        let Some(chat) = self.deck.current() else {
            return;
        };
        let modal = Modal::new(Id::unique("mention-tabs"))
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .corner_radius(3.)
                    .inner_margin(16)
                    .stroke((1., EDGE)),
            )
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 80.).clamp(248., 500.));
                choose_tab(ui, &p.choices, &chat.mentions)
            });
        if modal.should_close() {
            return;
        }
        match modal.inner {
            Some(Action::Choose(reference)) => {
                if !self.browser.mention_tabs(&p.owner).contains(&reference)
                    || !self.deck.add_mention(reference, p.epoch)
                {
                    self.deck.notice = "The tab changed. Choose a loaded tab again.".into();
                }
            }
            Some(_) => (),
            None => self.attachments.tab_mentions = Some(p),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tab_add_requires_explicit_choice_including_for_a_single_row() {
        let item = Reference::tab(
            "viewer",
            "url:tab",
            "Example",
            "https://example.invalid/",
            9,
        )
        .unwrap();
        let ctx = Context::default();
        let mut selected = false;
        let mut draw = |click: Option<Pos2>| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(480., 400.))),
                ..Default::default()
            };
            if let Some(pos) = click {
                input.events.push(Event::PointerMoved(pos));
                for pressed in [true, false] {
                    input.events.push(Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            let mut out = ctx.run_ui(input, |ui| {
                ui.set_width(300.);
                if let Some(Action::Choose(r)) =
                    choose_tab(ui, std::slice::from_ref(&item), &Draft::default())
                {
                    assert!(click.is_some() && r == item);
                    selected = true;
                }
            });
            out.textures_delta.clear();
            out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == "Add to draft" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        let button = draw(None).unwrap();
        draw(Some(button));
        assert!(selected);
    }
}
