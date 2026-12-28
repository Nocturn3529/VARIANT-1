use super::*;
use crate::deck::mentions::Reference;
use eframe::egui::text::{CCursor, CCursorRange};
use std::ops::Range;

const COMMANDS: [(&str, &str); 2] = [
    ("/goal", "Set a goal for this chat"),
    ("/system-status", "Show system status"),
];

#[derive(PartialEq, Eq, Clone, Debug)]
struct Token {
    range: Range<usize>,
    value: String,
}

// TextEdit indexes Unicode scalars. Keep the exact UTF-8 byte range for replacement.
fn token(draft: &str, cursor: usize) -> Option<Token> {
    let end = draft
        .char_indices()
        .nth(cursor)
        .map(|(index, _)| index)
        .or_else(|| (cursor == draft.chars().count()).then_some(draft.len()))?;
    let left = &draft[..end];
    let value = left.split(char::is_whitespace).next_back()?;
    let start = end - value.len();
    let command = value.starts_with('/')
        && draft[..start].trim().is_empty()
        && COMMANDS
            .iter()
            .any(|(command, _)| command.starts_with(value) && *command != value);
    if value.len() > 200 || !(command || value.starts_with('@')) {
        return None;
    }
    Some(Token {
        range: start..end,
        value: value.into(),
    })
}

#[derive(Clone, PartialEq, Eq)]
enum Entry {
    Command(&'static str, &'static str),
    Peer(Reference),
    #[cfg(target_os = "macos")]
    Tab(Reference),
}

impl Entry {
    fn row(&self, ui: &mut Ui, selected: bool) -> Response {
        let (name, detail) = match self {
            Self::Command(command, help) => (*command, *help),
            Self::Peer(item) => (&*item.label, "Peer"),
            #[cfg(target_os = "macos")]
            Self::Tab(item) => (&*item.label, "Browser tab"),
        };
        let (r, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 32.), Sense::click());
        let p = ui.painter();
        if selected || hit.hovered() || hit.has_focus() {
            p.rect_filled(r, 0., RAISED);
        }
        if selected {
            p.rect_filled(
                Rect::from_center_size(r.left_center() + vec2(10., 0.), vec2(9., 2.)),
                0.,
                GREEN,
            );
        }
        let field = r.shrink2(vec2(10., 0.)).with_min_x(r.left() + 23.);
        let width = if matches!(self, Self::Command(..)) {
            132.
        } else {
            field.width() - 100.
        };
        let split = field.left() + width;
        let name_rect = if field.width() > 214. {
            fit(p, field.with_min_x(split), detail, 12., SECONDARY);
            field.with_max_x(split - 6.)
        } else {
            field
        };
        fit_font(p, name_rect, name, FontId::monospace(12.5), PAPER);
        let label = self.label();
        hit.widget_info(|| WidgetInfo::selected(Role::Button, hit.enabled(), selected, &label));
        hit.on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(label)
    }

    fn label(&self) -> String {
        match self {
            Self::Command(cmd, text) => format!("{cmd}   {text}"),
            Self::Peer(item) => format!("Peer   {} · {}", item.label, item.detail),
            #[cfg(target_os = "macos")]
            Self::Tab(item) => format!("Tab   {} · {}", item.label, item.detail),
        }
    }
}

#[derive(Default)]
pub(super) struct Menu {
    owner: String,
    epoch: u64,
    token: Option<Token>,
    rows: Vec<Entry>,
    selected: usize,
    dismissed: bool,
    bounds: Option<Rect>,
}

impl Menu {
    fn update(&mut self, deck: &Deck, next: Option<Token>) {
        if self.epoch != deck.epoch || self.owner != deck.active || self.token != next {
            *self = Self {
                owner: deck.active.clone(),
                epoch: deck.epoch,
                token: next,
                ..Self::default()
            };
        }
    }

    fn advance(&mut self, delta: isize) {
        if !self.rows.is_empty() {
            self.selected =
                (self.selected as isize + delta).rem_euclid(self.rows.len() as isize) as usize;
        }
    }
}

pub(super) fn set_cursor(ctx: &Context, owner: &str, index: usize) {
    let id = Id::unique(("draft", owner));
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(index))));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
    ctx.request_repaint();
}

fn replace(draft: &mut String, token: &Token, replacement: &str) -> usize {
    draft.replace_range(token.range.clone(), replacement);
    draft[..token.range.start + replacement.len()]
        .chars()
        .count()
}

impl Desktop {
    pub(in crate::ui) fn command_tools(&mut self, ui: &mut Ui) {
        let Some(chat) = self.deck.current() else {
            return;
        };
        let waiting = chat.pending.is_some();
        let clean =
            chat.draft.trim().is_empty() && chat.files.is_empty() && chat.mentions.is_empty();
        let available = self.can_open_control(turns::Control::Goal);
        let mut chosen = None;
        let menu = ui.menu_button(
            (
                Atom::custom(IdSalt::new("command icon"), Vec2::splat(16.)),
                "Commands",
                Atom::grow(),
                RichText::new("/").weak(),
            ),
            |ui| {
                ui.set_min_width(208.);
                for (cmd, title) in COMMANDS {
                    let enabled = !waiting && if cmd == "/goal" { available } else { clean };
                    if ui
                        .add_enabled(
                            enabled,
                            Button::new((cmd, Atom::grow(), RichText::new(title).size(11.).weak())),
                        )
                        .on_hover_text(if cmd == "/system-status" && !clean {
                            "Use a blank draft without attachments."
                        } else {
                            title
                        })
                        .clicked()
                    {
                        chosen = Some(cmd);
                        ui.close();
                    }
                }
            },
        );
        symbol(
            ui.painter(),
            menu.response.rect.left_center() + vec2(17., 0.),
            Icon::Terminal,
            SECONDARY,
        );
        if let Some(command) = chosen
            && let Some(chat) = self.deck.chats.get_mut(&self.deck.active)
        {
            if command == "/goal" {
                if crate::goals::shortcut(&chat.draft).is_none() {
                    chat.draft.insert_str(0, "/goal ");
                }
            } else {
                chat.draft = command.into();
            }
            chat.goals.draft_edited();
            set_cursor(ui.ctx(), &self.deck.active, chat.draft.chars().count());
            ui.close();
        }
        if waiting
            && self.can_open_control(turns::Control::Queue)
            && ui.button("Message queue…").clicked()
        {
            ui.close();
            self.open_control(turns::Control::Queue);
        }
    }

    pub(in crate::ui) fn dismiss_suggestions(&mut self) -> bool {
        let menu = &mut self.compose.suggestions;
        if menu.epoch == self.deck.epoch
            && menu.owner == self.deck.active
            && menu.token.is_some()
            && !menu.dismissed
        {
            menu.dismissed = true;
            menu.rows.clear();
            menu.bounds = None;
            self.close_inline_peers();
            return true;
        }
        false
    }

    fn suggestions_for(&self, token: &Token) -> Vec<Entry> {
        if token.value.starts_with('/') {
            return COMMANDS
                .iter()
                .filter(|(cmd, _)| cmd.starts_with(&token.value))
                .map(|&(cmd, label)| Entry::Command(cmd, label))
                .collect();
        }
        let query = token.value[1..].to_lowercase();
        let matches = |r: &Reference| {
            (r.label.to_lowercase().contains(&query) || r.detail.to_lowercase().contains(&query))
                && self
                    .deck
                    .current()
                    .is_some_and(|chat| !chat.mentions.contains(r))
        };
        let mut rows = vec![];
        if let Some(directory) = &self.attachments.directory {
            rows.extend(
                directory
                    .rows
                    .iter()
                    .filter(|r| matches(r))
                    .take(6)
                    .cloned()
                    .map(Entry::Peer),
            );
        }
        #[cfg(target_os = "macos")]
        rows.extend(
            self.browser
                .mention_tabs(&self.deck.active)
                .into_iter()
                .filter(matches)
                .take(6)
                .map(Entry::Tab),
        );
        rows
    }

    fn complete(&mut self, ctx: &Context, entry: Entry, token: &Token) -> bool {
        let menu = &self.compose.suggestions;
        if self.deck.active != menu.owner
            || self.deck.epoch != menu.epoch
            || self.deck.current().is_none_or(|chat| {
                chat.draft.get(token.range.clone()) != Some(token.value.as_str())
            })
        {
            return false;
        }
        let replace_with = match entry {
            Entry::Command("/goal", _) => "/goal ",
            Entry::Command(name, _) => name,
            Entry::Peer(peer) => {
                if !self.mentions_allowed()
                    || !self
                        .attachments
                        .directory
                        .as_ref()
                        .is_some_and(|d| d.current(&self.deck) && d.rows.contains(&peer))
                    || !self.deck.add_mention(peer, menu.epoch)
                {
                    return false;
                }
                ""
            }
            #[cfg(target_os = "macos")]
            Entry::Tab(tab) => {
                if !self.mentions_allowed()
                    || !self.browser.mention_tabs(&menu.owner).contains(&tab)
                    || !self.deck.add_mention(tab, menu.epoch)
                {
                    self.deck.notice = "The tab changed. Choose a loaded tab again.".into();
                    return false;
                }
                ""
            }
        };
        if let Some(chat) = self.deck.chats.get_mut(&self.deck.active) {
            let index = replace(&mut chat.draft, token, replace_with);
            chat.goals.draft_edited();
            set_cursor(ctx, &self.deck.active, index);
        }
        self.dismiss_suggestions();
        true
    }

    pub(super) fn suggest(&mut self, ui: &mut Ui, focus: Id, enabled: bool) -> bool {
        let menu = &self.compose.suggestions;
        let hovering = menu
            .bounds
            .is_some_and(|r| ui.input(|i| i.pointer.interact_pos().is_some_and(|p| r.contains(p))));
        let focused = ui.memory(|m| m.has_focus(focus));
        let active = enabled
            && !self.pinned
            && (focused
                || hovering && ui.input(|i| i.pointer.any_down() || i.pointer.any_released()));
        let next = if active {
            TextEdit::load_state(ui.ctx(), focus)
                .and_then(|s| s.cursor.char_range())
                .filter(|r| r.is_empty())
                .and_then(|r| token(&self.deck.current()?.draft, r.primary.index.0))
                .filter(|t| {
                    if t.value.starts_with('@') {
                        self.mentions_allowed()
                    } else {
                        self.deck.current().is_some_and(|c| c.pending.is_none())
                    }
                })
        } else {
            None
        };
        self.compose.suggestions.update(&self.deck, next.clone());
        if !next.as_ref().is_some_and(|t| t.value.starts_with('@'))
            || self.compose.suggestions.dismissed
        {
            self.close_inline_peers();
        }
        let Some(token) = next.filter(|_| !self.compose.suggestions.dismissed) else {
            return false;
        };
        let mention = token.value.starts_with('@');
        if mention {
            self.inline_peers(ui.ctx());
        }
        let rows = self.suggestions_for(&token);
        let menu = &mut self.compose.suggestions;
        let changed = menu.rows != rows;
        if changed {
            menu.rows = rows;
            menu.selected = 0;
        }
        let mut moved = false;
        let accept = focused
            && ui.input_mut(|i| {
                if plain_key(i, Key::ArrowUp) {
                    menu.advance(-1);
                    moved = true;
                }
                if plain_key(i, Key::ArrowDown) {
                    menu.advance(1);
                    moved = true;
                }
                plain_key(i, Key::Tab) || plain_key(i, Key::Enter)
            });
        // egui schedules Tab traversal before we consume the completion key.
        // Cancel it before the draft is rendered so typing continues there.
        if moved || accept {
            ui.memory_mut(|m| m.move_focus(FocusDirection::None));
        }
        let mut chosen = None;
        let area = Area::new(Id::unique(("suggestions", &self.deck.active)))
            .fade_in(false)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(self.composer.left_top() - vec2(0., 4.))
            .order(Order::Foreground)
            .show(ui.ctx(), |ui| {
                popup_frame(8)
                    .show(ui, |ui| {
                        ui.set_width((self.composer.width() - 18.).clamp(100., 420.));
                        if mention || menu.rows.len() > 1 {
                            ui.horizontal(|ui| {
                                let title = if mention { "MENTIONS" } else { "COMMANDS" };
                                ui.label(RichText::new(title).monospace().size(11.).color(SECONDARY));
                                if ui.available_width() > 137. {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(RichText::new("Tab / Enter").monospace().size(11.).color(MUTED));
                                    });
                                }
                            });
                            ui.separator();
                        }
                        if mention {
                            #[cfg(target_os = "macos")]
                            let hint = "Sending shares names and IDs with the model. Tab addresses are saved and the model can request to read the page.";
                            #[cfg(not(target_os = "macos"))]
                            let hint = "Sending shares the peer’s name and ID with the model. No message is sent to the peer.";
                            ui.add(Label::new(RichText::new(hint).small().weak()).wrap());
                        }
                        if menu.rows.is_empty() {
                            let loading = self.attachments.directory.as_ref().is_some_and(|d| d.loading());
                            ui.weak(if loading { "Loading peers…" } else { "No matches. Use + for the full directory, or Esc for plain text." });
                        }
                        ScrollArea::vertical()
                            .max_height((self.composer.top() - 140.).clamp(55., 170.))
                            .show(ui, |ui| {
                                for (i, row) in menu.rows.iter().enumerate() {
                                    let hit = row.row(ui, i == menu.selected);
                                    if i == menu.selected && moved {
                                        hit.scroll_to_me(None);
                                    }
                                    if hit.clicked() {
                                        chosen = Some(i);
                                    }
                                }
                            });
                    });
            });
        menu.bounds = Some(area.response.rect);
        if let Some(index) = chosen.or(accept.then_some(menu.selected))
            && (!changed || !mention)
            && let Some(entry) = menu.rows.get(index).cloned()
        {
            return self.complete(ui.ctx(), entry, &token) || accept;
        }
        accept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacing_a_middle_mention_preserves_unicode_around_the_caret() {
        let mut draft = String::from("🌱 東京 @Des  after 🐝");
        let before = "🌱 東京 @Des".chars().count();
        let at = token(&draft, before).unwrap();
        assert_eq!(at.value, "@Des");
        let cursor = replace(&mut draft, &at, "");
        assert_eq!(draft, "🌱 東京   after 🐝");
        assert_eq!(cursor, "🌱 東京 ".chars().count());
        assert!(token("first@example.net", 17).is_none());
        assert!(token(" /goal", 6).is_none());
        assert!(token(" /g", 3).is_some());
    }

    #[test]
    fn commands_wrap_and_reset_across_chat_and_epoch() {
        let mut menu = Menu::default();
        let mut deck = Deck::default();
        deck.online(1);
        deck.active = "a".into();
        menu.update(&deck, token("/", 1));
        menu.rows = COMMANDS
            .iter()
            .map(|&(name, label)| Entry::Command(name, label))
            .collect();
        menu.advance(-1);
        assert_eq!(menu.selected, 1);
        menu.advance(1);
        assert_eq!(menu.selected, 0);
        deck.active = "b".into();
        menu.update(&deck, token("/", 1));
        assert!(menu.rows.is_empty());
        menu.dismissed = true;
        deck.epoch += 1;
        menu.update(&deck, token("/", 1));
        assert!(!menu.dismissed);
    }
    #[test]
    fn inline_peers_bind_to_the_reviewed_chat_and_only_replace_the_typed_fragment() {
        use crate::deck::mentions::Directory;
        use serde_json::json;
        use std::time::Instant;
        let ctx = Context::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = super::super::tests::fixture(&ctx, tmp.path());
        let text = "🌱 東京 @Des  after 🐝";
        app.deck.chats.get_mut("a").unwrap().draft = text.into();
        let word = token(text, "🌱 東京 @Des".chars().count()).unwrap();
        let now = Instant::now();
        let (mut page, read) = Directory::open(&app.deck, now).unwrap();
        assert_eq!(read["query"], "");
        page.receive(&app.deck,&json!({"type":"peers:result","chat_id":"a","request_id":read["request_id"],"operation":"list",
            "ok":true,"result":{"items":[{"peer_id":"chat:b","chat_id":"b","display_name":"Design","kind":"variant_chat","status":"idle","archived":false}],"has_more":false}}),now);
        app.attachments.directory = Some(Box::new(page));
        app.attachments.inline_directory = true;
        app.compose
            .suggestions
            .update(&app.deck, Some(word.clone()));
        let row = app.suggestions_for(&word).pop().unwrap();
        app.deck.active = "b".into();
        app.complete(&ctx, row.clone(), &word);
        assert!(app.deck.chats["a"].mentions.is_empty());
        assert_eq!(app.deck.chats["a"].draft, text);
        app.deck.active = "a".into();
        app.complete(&ctx, row, &word);
        let chat = app.deck.current().unwrap();
        assert_eq!(chat.mentions.items()[0].label, "@Design");
        assert_eq!(chat.draft, "🌱 東京   after 🐝");
        assert!(app.attachments.directory.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unloaded_tab_cannot_be_substituted_for_a_live_tab() {
        let ctx = Context::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = super::super::tests::fixture(&ctx, tmp.path());
        app.deck.chats.get_mut("a").unwrap().draft = "@Notes".into();
        let word = token("@Notes", 6).unwrap();
        app.compose
            .suggestions
            .update(&app.deck, Some(word.clone()));
        let tab = Reference::tab("a", "old", "Notes", "https://example.invalid/notes", 1).unwrap();
        app.complete(&ctx, Entry::Tab(tab), &word);
        assert!(app.deck.chats["a"].mentions.is_empty());
        assert_eq!(app.deck.chats["a"].draft, "@Notes");
    }
}
