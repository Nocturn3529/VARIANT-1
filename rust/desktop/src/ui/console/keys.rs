use super::*;

pub(super) fn screen_id(console: &Console, deck: &Deck) -> Option<Id> {
    let row = console.selected()?;
    Some(Id::unique((
        "terminal surface",
        &deck.active,
        deck.epoch,
        &row.key,
        row.pid,
    )))
}

fn encode(key: Key, m: Modifiers, app: bool) -> Option<String> {
    if m.mac_cmd {
        return None;
    }
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
    let special = match key {
        Key::Escape => "\x1b",
        Key::Tab if m.shift => "\x1b[Z",
        Key::Tab => "\t",
        Key::Enter => "\r",
        Key::Backspace if m.ctrl => "\x08",
        Key::Backspace => "\x7f",
        Key::ArrowUp => "A",
        Key::ArrowDown => "B",
        Key::ArrowRight => "C",
        Key::ArrowLeft => "D",
        Key::Home => "H",
        Key::End => "F",
        Key::F1 => "P",
        Key::F2 => "Q",
        Key::F3 => "R",
        Key::F4 => "S",
        Key::Insert => "2~",
        Key::Delete => "3~",
        Key::PageUp => "5~",
        Key::PageDown => "6~",
        Key::F5 => "15~",
        Key::F6 => "17~",
        Key::F7 => "18~",
        Key::F8 => "19~",
        Key::F9 => "20~",
        Key::F10 => "21~",
        Key::F11 => "23~",
        Key::F12 => "24~",
        _ if m.ctrl && !m.alt => {
            let c = match key.name().as_bytes() {
                [b @ b'A'..=b'Z'] => b - b'A' + 1,
                _ => match key {
                    Key::OpenBracket => 27,
                    Key::Backslash => 28,
                    Key::CloseBracket => 29,
                    Key::Num6 => 30,
                    Key::Minus => 31,
                    _ => return None,
                },
            };
            return Some((c as char).to_string());
        }
        _ => return None,
    };
    Some(if special.as_bytes()[0].is_ascii_control() {
        special.into()
    } else if let Some(code) = special.strip_suffix('~') {
        if modifier == 1 {
            format!("\x1b[{special}")
        } else {
            format!("\x1b[{code};{modifier}~")
        }
    } else if modifier != 1 {
        format!("\x1b[1;{modifier}{special}")
    } else if app || matches!(key, Key::F1 | Key::F2 | Key::F3 | Key::F4) {
        format!("\x1bO{special}")
    } else {
        format!("\x1b[{special}")
    })
}

fn forward(console: &mut Console, deck: &Deck, ctx: &Context, now: Instant) -> Option<Value> {
    let app = console.output.screen.as_ref()?.application;
    let mut copied = None;
    ctx.input_mut(|input| {
        let modifiers = input.modifiers;
        input.events.retain_mut(|event| {
            if matches!(event, Event::Key{modifiers,..} if modifiers.mac_cmd) {
                return true;
            }
            if !console.direct.focused {
                return !matches!(
                    event,
                    Event::Key { .. }
                        | Event::Text(_)
                        | Event::Ime(_)
                        | Event::Copy
                        | Event::Paste(_)
                        | Event::Cut
                        | Event::PasteImage(_)
                );
            }
            match event {
                Event::Key {
                    key: Key::C,
                    modifiers,
                    pressed: true,
                    ..
                } if modifiers.ctrl && modifiers.shift => {
                    if let Some([a, b]) = console.direct.selection
                        && let Some(screen) = &console.output.screen
                    {
                        copied = Some(screen.selection(a, b));
                    }
                }
                Event::Key {
                    key,
                    modifiers,
                    pressed: true,
                    ..
                } => {
                    if let Some(key) = encode(*key, *modifiers, app) {
                        console.type_key(deck, now, &key, false);
                    }
                }
                Event::Text(text) | Event::Ime(ImeEvent::Commit(text)) => {
                    if text.contains(['\r', '\n', '\t']) {
                        console.review_paste(deck, now, text);
                    } else {
                        console.type_key(deck, now, text, true);
                    }
                    zeroize::Zeroize::zeroize(text);
                }
                Event::Paste(text) => {
                    console.review_paste(deck, now, text);
                    zeroize::Zeroize::zeroize(text);
                }
                Event::Copy | Event::Cut => {
                    if let Some([a, b]) = console.direct.selection
                        && let Some(screen) = &console.output.screen
                    {
                        copied = Some(screen.selection(a, b));
                    } else if !cfg!(target_os = "macos") && modifiers.ctrl {
                        console.type_key(
                            deck,
                            now,
                            if matches!(event, Event::Copy) {
                                "\x03"
                            } else {
                                "\x18"
                            },
                            false,
                        );
                    }
                }
                Event::PasteImage(_) => {
                    console.note = "Only text can be pasted into this terminal."
                }
                Event::Key { .. } | Event::Ime(_) => (),
                _ => return true,
            }
            false
        });
    });
    if let Some(text) = copied.filter(|s| !s.is_empty()) {
        ctx.copy_text(text);
    }
    console.flush_keys(deck, now)
}

impl Desktop {
    pub(in crate::ui) fn terminal_keyboard(&mut self, ctx: &Context) -> bool {
        if !self.console.direct.focused {
            return false;
        }
        let id = screen_id(&self.console, &self.deck);
        let allowed = self.console.active(&self.deck)
            && self.console.can_type()
            && !self.console.confirming()
            && !self.pinned
            && !self.list_only
            && !self.windows.contains(&self.deck.active)
            && self.dock.focus == Pane::Terminal
            && self.dock.visible(Pane::Terminal)
            && !self.dock.dragging()
            && !self.menu
            && !self.settings.open
            && !Popup::is_any_open(ctx)
            && ctx.input(|i| i.focused && !i.pointer.any_pressed())
            && id.is_some_and(|id| ctx.memory(|m| m.has_focus(id)));
        if !allowed {
            self.console.direct.reset();
            if let Some(id) = id {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            return false;
        }
        let action = forward(&mut self.console, &self.deck, ctx, Instant::now());
        self.post(action);
        !ctx.input(|i| {
            i.events
                .iter()
                .any(|event| matches!(event, Event::Key{modifiers,..} if modifiers.mac_cmd))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicking_the_grid_focuses_keys_and_paste_waits_for_review() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use serde_json::json;
        let mut deck = Deck::default();
        deck.online(12);
        deck.active = "chat".into();
        deck.chats.entry("chat".into()).or_default().loaded = true;
        let mut console = Console::default();
        console.open = true;
        let now = Instant::now();
        let scan = console.update(&mut deck, true, now).unwrap();
        let body = "\x1b[?1h\x1b[?2004h\x1b[33mhello\x1b[0m \x1b[2;2H東京";
        let size = body.len();
        let row = json!({"id":"t","chat_id":"chat","schema":"variant1.execution-terminal.v1",
            "owner":{"kind":"chat","id":"chat","scope":{"chat_id":"chat"}},"state":"running",
            "transport":"posix_pty","pid":321,"revision":2,"cwd":"/tmp","profile":"fixture",
            "capabilities":{"true_pty":true,"resize":true},"dimensions":{"cols":80,"rows":20},"output_cursor":size});
        let snapshot = json!({"request_id":scan["request_id"],"type":"execution:snapshot","chat_id":"chat","scope":{"chat_id":"chat"},
            "schema":"variant1.execution-snapshot.v1","guarded_controls":true,"guarded_input":true,"terminals":[row],"processes":[]});
        assert!(console.receive(&deck, &snapshot, now));
        let read = console.update(&mut deck, true, now).unwrap();
        let page = json!({"type":"terminal:accepted","request_id":read["request_id"],"operation":"read",
            "schema":"variant1.execution-command.v1","chat_id":"chat","result":{"schema":"variant1.execution-output-page.v1",
            "entity":{"kind":"terminal","id":"t"},"after_cursor":0,"end_cursor":size,"next_cursor":size,
            "chat_id":"chat","more":false,"frames":[{"stream":"terminal","bytes":size,"start_cursor":0,"end_cursor":size,"data_base64":STANDARD.encode(body)}]}});
        assert!(console.receive(&deck, &page, now));
        assert!(console.can_type());
        let ctx = Context::default();
        let id = screen_id(&console, &deck).unwrap();
        let mut manager = Manager::default();
        let mut frame = |console: &mut Console, events: Vec<Event>| {
            let mut sent = None;
            let mut output = ctx.run_ui(
                RawInput {
                    focused: true,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(270., 255.))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if console.direct.focused
                        && ctx.memory(|m| m.has_focus(id))
                        && let Some(msg) = forward(console, &deck, &ctx, now)
                    {
                        assert!(sent.replace(msg).is_none());
                    }
                    if console.paste().is_some() {
                        assert!(
                            super::super::paste(ui, &mut manager, console, &deck, now).is_none()
                        );
                    } else {
                        super::super::surface::show(ui, console, &deck, &mut manager);
                    }
                },
            );
            assert!(!output.shapes.is_empty());
            output.textures_delta.clear();
            sent
        };
        assert!(frame(&mut console, vec![Event::Text("ignored".into())]).is_none());
        let point = pos2(45., 30.);
        let button = |pressed| Event::PointerButton {
            pos: point,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        frame(
            &mut console,
            vec![Event::PointerMoved(point), button(true), button(false)],
        );
        frame(&mut console, vec![]);
        assert!(console.direct.focused);
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for (i, (code, data)) in [
            (Key::ArrowUp, "\x1bOA"),
            (Key::Tab, "\t"),
            (Key::Escape, "\x1b"),
        ]
        .into_iter()
        .enumerate()
        {
            let command = frame(&mut console, vec![key(code)]).unwrap();
            assert_eq!(command["data"], data);
            let mut receipt = json!({"request_id":command["request_id"],"type":"terminal:accepted","chat_id":"chat",
                "operation":"write","schema":"variant1.execution-command.v1","result":row});
            receipt["result"]["revision"] = (i + 3).into();
            assert!(console.receive(&deck, &receipt, now));
        }
        assert!(
            frame(
                &mut console,
                vec![Event::Paste("first\nsecond".into()), key(Key::Enter)]
            )
            .is_none()
        );
        assert_eq!(console.paste(), Some(("first\rsecond", true)));
        assert!(!console.writing());
    }

    #[test]
    fn raw_keys_use_vt_sequences_and_application_cursor_mode() {
        for (key, mods, app, want) in [
            (Key::Enter, Modifiers::NONE, false, "\r"),
            (Key::Tab, Modifiers::SHIFT, false, "\x1b[Z"),
            (Key::ArrowRight, Modifiers::NONE, false, "\x1b[C"),
            (Key::ArrowRight, Modifiers::NONE, true, "\x1bOC"),
            (Key::ArrowDown, Modifiers::CTRL, true, "\x1b[1;5B"),
            (Key::C, Modifiers::CTRL, false, "\x03"),
            (Key::D, Modifiers::CTRL, false, "\x04"),
            (Key::Escape, Modifiers::NONE, false, "\x1b"),
            (Key::F3, Modifiers::NONE, false, "\x1bOR"),
            (Key::F5, Modifiers::NONE, false, "\x1b[15~"),
            (Key::Delete, Modifiers::CTRL, false, "\x1b[3;5~"),
            (Key::Backspace, Modifiers::NONE, false, "\x7f"),
        ] {
            assert_eq!(encode(key, mods, app).as_deref(), Some(want));
        }
        assert_eq!(encode(Key::A, Modifiers::NONE, false), None);
        assert_eq!(
            encode(
                Key::C,
                Modifiers {
                    mac_cmd: true,
                    ..Default::default()
                },
                false
            ),
            None
        );
    }
}
