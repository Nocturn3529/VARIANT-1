//! Inline CSV example. Only fills an empty draft. Use the normal send path
//! so the user can review the text, route, and any charge before submission.
use super::*;
#[cfg(test)]
mod tests;

const FIRST: &str = concat!(
    "Use Python to load these refunds as a table named refunds. Which orders were refunded twice? ",
    "Show counts and totals per matching order. Keep the table for my next question.\n\n",
    include_str!("../refunds.csv")
);
const NEXT: &str = "Exclude December and compare both results.";

pub(super) fn destination(deck: &Deck) -> String {
    let unavailable = "Model destination and billing unconfirmed.";
    let Some(chat) = deck.current() else {
        return unavailable.into();
    };
    match selection(deck) {
        Selection::Missing => return "Choose a model before sending.".into(),
        Selection::Unavailable => {
            return "Model unavailable. Check your selection before sending.".into();
        }
        Selection::Unknown => return unavailable.into(),
        Selection::Selected => (),
    }
    let mut routes = deck
        .catalog
        .iter()
        .filter(|c| c.key.matches(&chat.route) && c.disabled_reason.is_none());
    let Some(route) = routes.next() else {
        return unavailable.into();
    };
    if routes.next().is_some() {
        return unavailable.into();
    }
    let provider = route.key.provider.as_str();
    if route.key.mode == "local" {
        return if chat.route["provider"]
            .as_str()
            .is_none_or(|p| p.is_empty() || p == "local")
        {
            "Local route · Check connected server charges".into()
        } else {
            unavailable.into()
        };
    }
    match provider {
        "chatgpt" if route.account_binding.is_some() => "ChatGPT · Plan usage or credits".into(),
        "opencode-go" => "OpenCode Go · Plan limits and balance charges may apply".into(),
        "opencode-zen" => "OpenCode Zen · Console balance".into(),
        "minimax" | "minimax-cn" => "MiniMax · Plan or API billing depends on your key".into(),
        "openai" | "xai" | "gemini" | "anthropic" => {
            format!("{} · API charges may apply", route.provider_name)
        }
        id if id.starts_with("custom-") => format!(
            "Custom endpoint · {} · Billing unconfirmed",
            route.provider_name
        ),
        _ => format!("{} · Billing unconfirmed", route.provider_name),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Example {
    First,
    FollowUp,
}

impl Example {
    fn for_chat(deck: &Deck) -> Option<Self> {
        let chat = deck.current()?;
        if !deck.ready()
            || deck.active.is_empty()
            || chat.history_unavailable
            || chat.pending.is_some()
            || !chat.controls_idle()
            || chat.goals.current.is_some()
            || chat.has_rejected()
            || deck.recovery.status().is_some()
            || deck.questions.pending(&deck.active)
            || deck.match_window().is_some()
            || deck.earlier_lines().is_some()
        {
            return None;
        }
        match chat.lines.as_slice() {
            [] => Some(Self::First),
            [question, answer]
                if question.user
                    && question.text == FIRST
                    && !answer.user
                    && !answer.omitted
                    && !answer.text.trim().is_empty() =>
            {
                Some(Self::FollowUp)
            }
            _ => None,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::First => FIRST,
            Self::FollowUp => NEXT,
        }
    }

    fn button(self) -> &'static str {
        match self {
            Self::First => "Draft CSV example",
            Self::FollowUp => "Draft follow-up",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::First => "Which orders were refunded twice?",
            Self::FollowUp => NEXT,
        }
    }

    fn insert(self, deck: &mut Deck) -> bool {
        if Self::for_chat(deck) != Some(self) {
            return false;
        }
        let Some(chat) = deck.chats.get_mut(&deck.active).filter(|c| !c.has_draft()) else {
            return false;
        };
        chat.draft = self.text().into();
        chat.goals.draft_edited();
        true
    }
}

fn button(ui: &mut Ui, example: Example) -> bool {
    ui.add(
        Button::new(RichText::new(example.button()).size(12.).color(PAPER))
            .fill(RAISED)
            .stroke((1., EDGE))
            .min_size(vec2(131., 26.)),
    )
    .on_hover_text(format!(
        "Preview in the draft before sending.\n\n{}",
        example.text()
    ))
    .clicked()
}

fn offer_row(ui: &mut Ui, example: Example) -> bool {
    ui.horizontal(|ui| {
        let clicked = button(ui, example);
        if ui.available_width() > 100. {
            ui.add(
                Label::new(RichText::new(example.title()).color(SECONDARY).size(12.5)).truncate(),
            )
            .on_hover_text(example.title());
        }
        clicked
    })
    .inner
}

impl Desktop {
    fn example(&self) -> Option<Example> {
        if !self.project_owner()
            || self.dictating()
            || self.attachments.busy()
            || self.attachments.reviewing()
            || self.reviews.pending.is_some()
            || self.computer.pending.is_some()
            || self.deck.deletion.active()
        {
            return None;
        }
        Example::for_chat(&self.deck)
    }

    pub(super) fn example_guide(&mut self, ui: &mut Ui) {
        let Some(example) = self.example() else {
            return;
        };
        forms::section(ui, "Try Python with five sample refunds");
        model_rows::inset(ui, |ui| {
            ui.strong(example.title());
            if example == Example::First {
                ui.weak("Then ask to exclude December. Compare both outputs in What changed?");
            }
            if self.deck.current().is_some_and(|c| c.has_draft()) {
                ui.weak("Your draft is preserved. Use an empty draft to try the example.");
            } else {
                ui.weak("Review the sample in chat before sending.");
                if button(ui, example) {
                    self.insert_example(ui.ctx());
                }
            }
        });
    }

    pub(in crate::ui) fn example_strip(
        &self,
        ui: &mut Ui,
        composer: Rect,
        top: f32,
        start: f32,
    ) -> (f32, bool) {
        let Some(example) = self.example() else {
            return (top, false);
        };
        let Some(chat) = self.deck.current() else {
            return (top, false);
        };
        let offer =
            !chat.has_draft() && (self.deck.sessions.len() <= 1 || example == Example::FollowUp);
        if (!offer && !chat.has_draft()) || composer.width() < 170. {
            return (top, false);
        }
        let label = destination(&self.deck);
        let mut layout = text::LayoutJob::simple(
            label.clone(),
            FontId::monospace(11.),
            SECONDARY,
            composer.width(),
        );
        layout.wrap.max_rows = 3;
        let note = ui.painter().layout_job(layout);
        let height = note.size().y.ceil() + if offer { 38. } else { 8. };
        if top - height < start + 62. {
            return (top, false);
        }
        let bounds = Rect::from_min_size(
            pos2(composer.left(), top - height),
            vec2(composer.width(), height),
        );
        let mut row = sub(ui, bounds, ("example", &self.deck.active, self.deck.epoch));
        let clicked = offer && offer_row(&mut row, example);
        row.add(Label::new(note)).on_hover_text(label);
        (bounds.top() - 4., clicked)
    }

    pub(in crate::ui) fn insert_example(&mut self, ctx: &Context) {
        let Some(example) = self.example() else {
            return;
        };
        if self.menu
            || (self.settings.open && !self.settings.guide)
            || (!self.settings.open && !self.commands_available())
            || !example.insert(&mut self.deck)
        {
            return;
        }
        if self.settings.guide {
            self.leave_settings();
            self.settings = Settings::default();
            self.list_only = false;
            self.dock.reveal(Pane::Chat);
        }
        ctx.memory_mut(|m| m.request_focus(Id::unique(("draft", &self.deck.active))));
        ctx.request_repaint();
    }
}
