// Only navigation belongs here. Selecting a result must not send a prompt,
// start a terminal, attach a file, or accept a pending review.
use super::*;
use settings::Page;
use turns::Control;
mod surface;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    NewChat,
    Search,
    Pane(Pane),
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    FilePreview,
    TerminalFind,
    Settings(Page),
    Control(Control),
    Overview,
    Monitor,
    Automations,
    Layout(String),
    Chat(String),
    Dock(String),
}

struct Item {
    action: Action,
    label: String,
    group: &'static str,
    keywords: String,
}

impl Item {
    fn new(action: Action, title: impl Into<String>, group: &'static str, extra: &str) -> Self {
        let label = title.into();
        let keywords = format!("{label} {group} {extra}").to_lowercase();
        Self {
            action,
            label,
            group,
            keywords,
        }
    }
}

fn results<'a>(items: &'a [Item], input: &str, scope: &str) -> Vec<&'a Item> {
    let words = input.to_lowercase();
    let terms = words.split_whitespace().collect::<Vec<_>>();
    items
        .iter()
        .filter(|item| match scope {
            "All" => true,
            "Chats" => matches!(item.action, Action::Chat(_) | Action::Dock(_)),
            _ => item.group == scope,
        })
        .filter(|item| terms.iter().all(|word| item.keywords.contains(word)))
        .take(60)
        .collect()
}

pub(super) struct Palette {
    owner: String,
    epoch: u64,
    query: String,
    focus: bool,
    selected: usize,
    layouts: Vec<(String, Vec<(Pane, Rect)>)>,
    scope: &'static str,
}

impl Palette {
    fn advance(&mut self, count: usize, prev: bool) {
        self.selected = if count == 0 {
            0
        } else {
            (self.selected.min(count - 1) + if prev { count - 1 } else { 1 }) % count
        };
    }
}

impl Desktop {
    pub(super) fn commands_available(&self) -> bool {
        !self.pinned
            && !self.menu
            && !self.settings.open
            && !self.quit_active()
            && !self.tasks.open
            && !self.voice_modal_active()
            && !self.attachments.reviewing()
            && self.computer.pending.is_none()
            && self.reviews.pending.is_none()
            && self.deck.library.edit.is_none()
            && !self.deck.deletion.active()
            && !self.dock.dragging()
            && !self.footer_ui.blocking()
            && self.deck.switching.is_none()
            && !self.console.confirming()
            && !self.tools.confirming()
            && self.continuity.reviewing().is_none()
            && self.continuity.release_preview().is_none()
            && self.continuity.preview().is_none()
    }

    pub(super) fn open_commands(&mut self, ctx: &Context) {
        #[cfg(target_os = "macos")]
        if self.trace_reviewing() {
            return;
        }
        if !self.commands_available() {
            return;
        }
        self.dismiss_suggestions();
        self.footer_ui.dismiss_popup();
        self.commands = Some(Palette {
            owner: self.deck.active.clone(),
            epoch: self.deck.epoch,
            query: String::new(),
            selected: 0,
            focus: true,
            scope: "All",
            layouts: self
                .layout_names()
                .into_iter()
                .map(|name| {
                    let tiles = self.layout_preview(&name);
                    (name, tiles)
                })
                .collect(),
        });
        ctx.request_repaint();
    }

    fn choices(&self, palette: &Palette) -> Vec<Item> {
        let mut choices = Vec::new();
        for session in &self.deck.sessions {
            let id = &session.id;
            if self.windows.contains(id) {
                choices.push(Item::new(
                    Action::Chat(id.clone()),
                    format!("Focus {}", session.title),
                    "Chat windows",
                    "detached",
                ));
                if self.windows.dockable(id) {
                    choices.push(Item::new(
                        Action::Dock(id.clone()),
                        format!("Dock {}", session.title),
                        "Chat windows",
                        "return",
                    ));
                }
            }
        }
        if self.deck.ready() {
            choices.push(Item::new(Action::NewChat, "New chat", "Chat", "create"));
        }
        choices.push(Item::new(
            Action::Search,
            "Search conversations",
            "Chat",
            "find history messages agent sessions",
        ));
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if self.deck.ready() {
            choices.push(Item::new(
                Action::FilePreview,
                "Preview selected file",
                "Panels",
                "files project quick look space",
            ));
        }
        for (pane, label, extra) in [
            (Pane::Files, "Focus Files", "folder project"),
            (Pane::Changes, "Focus Review", "git changes diff"),
            (Pane::Terminal, "Focus Terminal", "shell processes"),
            #[cfg(any(target_os = "macos", windows))]
            (Pane::Browser, "Focus Browser", "preview web"),
        ] {
            #[cfg(windows)]
            if pane == Pane::Browser && !self.browser_available() {
                continue;
            }
            choices.push(Item::new(Action::Pane(pane), label, "Panels", extra));
        }
        if self.console.active(&self.deck)
            && self.console.ready()
            && self.console.selected().is_some()
        {
            choices.push(Item::new(
                Action::TerminalFind,
                "Find in terminal output",
                "Panels",
                "search shell process logs",
            ));
        }
        choices.push(Item::new(
            Action::Automations,
            "Automations",
            "Workspace",
            "schedule",
        ));
        choices.push(Item::new(
            Action::Overview,
            "Overview",
            "Workspace",
            "system performance inference cloud models",
        ));
        if self.activity_visible() {
            choices.push(Item::new(
                Action::Monitor,
                "Log monitor",
                "Workspace",
                "live logs",
            ));
        }
        for control in [
            Control::Goal,
            Control::Queue,
            Control::Tools,
            Control::Agents,
            Control::Usage,
        ] {
            if self.can_open_control(control) {
                choices.push(Item::new(
                    Action::Control(control),
                    control.label(),
                    "Current chat",
                    "",
                ));
            }
        }
        for (name, _) in &palette.layouts {
            choices.push(Item::new(
                Action::Layout(name.clone()),
                name,
                "Layouts",
                "workspace preset",
            ));
        }
        for (group, pages) in settings::GROUPS {
            for &page in *pages {
                if page.available(&self.deck, self.project_owner()) {
                    choices.push(Item::new(
                        Action::Settings(page),
                        page.name(),
                        "Settings",
                        &format!("{group} {}", page.aliases()),
                    ));
                }
            }
        }
        for session in &self.deck.sessions {
            if !session.archived && !self.windows.contains(&session.id) {
                choices.push(Item::new(
                    Action::Chat(session.id.clone()),
                    &session.title,
                    "Chats",
                    &session.project,
                ));
            }
        }
        choices
    }

    pub(super) fn command_palette(&mut self, ctx: &Context) {
        let Some(mut palette) = self.commands.take() else {
            return;
        };
        if !self.commands_available()
            || self.deck.active != palette.owner
            || self.deck.epoch != palette.epoch
        {
            return;
        }
        let choices = self.choices(&palette);
        let (dismissed, action) = palette.draw(ctx, &choices);
        if dismissed {
            return;
        }
        let Some(action) = action else {
            self.commands = Some(palette);
            return;
        };
        match action {
            Action::NewChat => self.change(None),
            Action::Search => self.toggle_list(ctx.content_rect().width(), true),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Action::FilePreview => self.show_file_preview(ctx),
            Action::TerminalFind => {
                self.dock.reveal(Pane::Terminal);
                self.console.open_search();
            }
            Action::Pane(pane) => {
                if self.dock.visible(pane) {
                    self.dock.reveal(pane);
                    self.list_only = false;
                } else {
                    self.toggle_pane(pane);
                }
            }
            Action::Chat(id) => self.change(Some(&id)),
            Action::Dock(id) => self.windows.request_dock(&id),
            Action::Settings(page) => {
                let cmd = self.settings_page(page);
                self.post(cmd);
            }
            Action::Control(kind) => self.open_control(kind),
            Action::Overview => self.footer_ui.overview(),
            Action::Monitor => self.footer_ui.logs(ctx),
            Action::Automations => self.tasks.open(),
            Action::Layout(name) => {
                self.apply_layout(&name);
            }
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface(ctx: &Context, path: &std::path::Path) -> Desktop {
        let mut desktop = Desktop::surface(
            Config::fixture(path),
            Link::disconnected(),
            logo(ctx),
            false,
        );
        desktop.deck.online(1);
        desktop.deck.ingest(serde_json::json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a","title":"Welcome"},{"id":"b","title":"Other"}]}));
        desktop
            .deck
            .ingest(serde_json::json!({"type":"chat:session","session":{"id":"a","messages":[]}}));
        desktop.deck.chats.get_mut("a").unwrap().draft = "Unsent".into();
        desktop
    }

    fn input(desktop: &mut Desktop, ctx: &Context, key: Option<Key>) {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(760., 520.))),
            ..Default::default()
        };
        if let Some(key) = key {
            for pressed in [true, false] {
                input.events.push(Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: if key == Key::K {
                        Modifiers::COMMAND
                    } else {
                        Modifiers::NONE
                    },
                });
            }
        }
        let mut output = ctx.run_ui(input, |_| {
            desktop.keyboard(ctx, 760.);
            desktop.command_palette(ctx);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn choosing_a_scope_precedes_the_result_limit_and_preserves_chat_windows() {
        let mut many: Vec<_> = (0..75)
            .map(|n| Item::new(Action::Overview, format!("Item {n}"), "Workspace", ""))
            .collect();
        many.push(Item::new(
            Action::Layout("Quad".into()),
            "Quad",
            "Layouts",
            "preset",
        ));
        many.push(Item::new(
            Action::Dock("open".into()),
            "Return chat",
            "Chat windows",
            "",
        ));
        assert_eq!(results(&many, "", "All").len(), 60);
        assert_eq!(results(&many, "prEset", "Layouts")[0].label, "Quad");
        assert_eq!(results(&many, "", "Chats")[0].label, "Return chat");
        assert!(results(&many, "Quad", "Panels").is_empty());
    }

    #[test]
    fn layout_thumbnails_match_the_live_grid_without_applying_it() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = surface(&ctx, tmp.path());
        app.open_commands(&ctx);
        let palette = app.commands.take().unwrap();
        let tiles = |name: &str| &palette.layouts.iter().find(|(n, _)| n == name).unwrap().1;
        assert_eq!(tiles("Default").len(), 3);
        assert!(tiles("Default").iter().all(|(p, _)| *p != Pane::Terminal));
        assert_eq!(tiles("Focus").len(), 2);
        assert_eq!(tiles("Quad").len(), 4);
        assert_eq!(tiles("Terminal Deck").len(), 4);
        assert_ne!(tiles("Quad"), tiles("Terminal Deck"));
        assert!(app.layout_preview("missing").is_empty());
        for (_, layout) in &palette.layouts {
            for (i, (_, cell)) in layout.iter().enumerate() {
                assert!(
                    cell.is_positive()
                        && Rect::from_min_size(Pos2::ZERO, Vec2::splat(1.))
                            .expand(0.0001)
                            .contains_rect(*cell)
                );
                assert!(
                    !layout[..i]
                        .iter()
                        .any(|(_, other)| other.shrink(0.0001).intersects(*cell))
                );
            }
        }
        assert!(!app.files.open && !app.files.changes.open && !app.console.open);
        assert_eq!(app.deck.current().unwrap().draft, "Unsent");
    }

    #[test]
    fn pointer_can_filter_and_choose_a_layout_at_phone_and_desktop_widths() {
        for width in [300., 670.] {
            let tmp = tempfile::tempdir().unwrap();
            let ctx = Context::default();
            desktop_style(&ctx);
            let mut app = surface(&ctx, tmp.path());
            app.open_commands(&ctx);
            let mut palette = app.commands.take().unwrap();
            let choices = app.choices(&palette);
            let mut paint = |click: Option<Pos2>| {
                let mut input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 426.))),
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
                let mut action = None;
                let mut out = ctx.run_ui(input, |_| {
                    let (close, new) = palette.draw(&ctx, &choices);
                    assert!(!close);
                    if new.is_some() {
                        action = new;
                    }
                });
                out.textures_delta.clear();
                let mut labels = std::collections::HashMap::new();
                for item in out.shapes {
                    if let Shape::Text(text) = item.shape {
                        let center = text.visual_bounding_rect().center();
                        if item.clip_rect.contains(center) {
                            labels
                                .entry(text.galley.text().to_string())
                                .or_insert(center);
                        }
                    }
                }
                (labels, action)
            };
            for _ in 0..2 {
                paint(None);
            }
            let labels = paint(None).0;
            for tab in ["All", "Chats", "Panels", "Layouts", "Settings"] {
                assert!(labels[tab].x < width);
            }
            assert!(paint(Some(labels["Layouts"])).1.is_none());
            let filtered = paint(None).0;
            assert!(!filtered.contains_key("New chat"));
            assert_eq!(
                paint(Some(filtered["Quad"])).1,
                Some(Action::Layout("Quad".into()))
            );
            assert!(app.deck.ready() && app.deck.current().unwrap().draft == "Unsent");
        }
    }

    #[test]
    fn extra_modifiers_and_repeat_cannot_toggle_a_pane_or_confirm_an_action() {
        let mut input = InputState::default();
        let key = |modifiers, repeat| Event::Key {
            key: Key::K,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers,
        };
        let other = key(Modifiers::COMMAND | Modifiers::SHIFT, false);
        input
            .events
            .extend([other.clone(), key(Modifiers::COMMAND, true)]);
        assert!(!take_key(&mut input, Modifiers::COMMAND, Key::K));
        assert_eq!(input.events, [other]);
        input.events.push(key(Modifiers::COMMAND, false));
        assert!(take_key(&mut input, Modifiers::COMMAND, Key::K));
        assert!(!take_key(&mut input, Modifiers::COMMAND, Key::K));
    }

    #[test]
    fn command_k_filters_and_opens_without_touching_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = surface(&ctx, dir.path());
        input(&mut app, &ctx, Some(Key::K));
        app.commands.as_mut().unwrap().query = "ABOUT settings".into();
        input(&mut app, &ctx, None);
        input(&mut app, &ctx, Some(Key::Enter));
        assert!(app.commands.is_none() && app.settings.open);
        assert!(app.deck.library.query.is_empty());
        assert_eq!(app.deck.current().unwrap().draft, "Unsent");
        assert!(app.deck.current().unwrap().pending.is_none());
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn preview_palette_reveals_files_without_opening_a_folder_or_changing_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = surface(&ctx, dir.path());
        input(&mut app, &ctx, Some(Key::K));
        app.commands.as_mut().unwrap().query = "Preview selected file".into();
        input(&mut app, &ctx, None);
        input(&mut app, &ctx, Some(Key::Enter));
        assert!(app.commands.is_none() && app.files.open && app.dock.focus == Pane::Files);
        assert!(app.deck.notice.contains("project folder"));
        assert_eq!(app.deck.current().unwrap().draft, "Unsent");
        assert!(app.deck.current().unwrap().pending.is_none());
    }

    #[test]
    fn palette_dismissal_and_stale_ownership_never_apply_an_old_destination() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = surface(&ctx, dir.path());
        input(&mut app, &ctx, Some(Key::K));
        input(&mut app, &ctx, Some(Key::Escape));
        assert!(app.commands.is_none());
        input(&mut app, &ctx, Some(Key::K));
        app.commands.as_mut().unwrap().query = "Terminal".into();
        app.deck.active = "b".into();
        input(&mut app, &ctx, Some(Key::Enter));
        assert!(app.commands.is_none() && !app.console.open);
        assert_eq!(app.deck.chats["a"].draft, "Unsent");
    }

    #[test]
    fn terms_are_case_insensitive_across_labels_groups_and_aliases() {
        let mut items = vec![Item::new(
            Action::Settings(Page::About),
            "About",
            "Settings",
            Page::About.aliases(),
        )];
        items.extend((0..120).map(|i| {
            Item::new(
                Action::Chat(i.to_string()),
                format!("Café {i}"),
                "Chats",
                "Research",
            )
        }));
        assert_eq!(
            results(&items, "  about SETtings ", "All")[0].action,
            Action::Settings(Page::About)
        );
        assert_eq!(
            results(&items, " research CAFÉ 117", "All")[0].action,
            Action::Chat("117".into())
        );
        assert_eq!(results(&items, "", "All").len(), 60);
        assert!(results(&items, "unknown", "All").is_empty());
    }

    #[test]
    fn no_result_is_safe_and_arrows_wrap() {
        let mut state = Palette {
            owner: "c".into(),
            epoch: 3,
            layouts: vec![],
            scope: "All",
            query: String::new(),
            focus: false,
            selected: 0,
        };
        state.advance(0, true);
        assert_eq!(state.selected, 0);
        state.advance(4, true);
        assert_eq!(state.selected, 3);
        state.advance(4, false);
        assert_eq!(state.selected, 0);
    }
}
