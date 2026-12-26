use super::*;

pub(crate) struct Watch {
    pub key: Key,
    pub output: Output,
    pub ratio: f32,
    poll: Option<Instant>,
    next: bool,
}

impl Console {
    pub(crate) fn watched(&self) -> Option<&Entry> {
        let watch = self.watch.as_ref()?;
        self.rows.iter().find(|e| e.key == watch.key)
    }

    fn split_allowed(&self) -> bool {
        self.ready()
            && !self.confirming()
            && !self.writing()
            && !self.direct.pending()
            && self.selected().is_some()
    }

    pub(crate) fn watch(&mut self, key: &Key) {
        if !self.split_allowed() || self.selection.as_ref() == Some(key) {
            return;
        }
        let Some(row) = self.rows.iter().find(|e| e.key == *key) else {
            return;
        };
        let output = Output::tail(row.end);
        self.watch = Some(Watch {
            key: key.clone(),
            output,
            poll: None,
            next: true,
            ratio: 0.55,
        });
        self.sync_watch();
        self.picking_split = false;
        self.request = None;
        self.direct.reset();
        self.note = "";
    }

    pub(crate) fn end_watch(&mut self) {
        self.picking_split = false;
        if self.request.as_ref().is_some_and(|r|matches!(&r.call,Call::Read(key) if self.watch.as_ref().is_some_and(|w|*key==w.key))) {
            self.request=None;
        }
        self.watch = None;
    }

    pub(crate) fn swap_watch(&mut self) {
        if !self.split_allowed() || self.watched().is_none() {
            return;
        }
        if !self.line.is_empty() {
            self.note = "Send or clear the unsent line before switching terminals.";
            return;
        }
        let Some(watch) = self.watch.as_mut() else {
            return;
        };
        let Some(key) = self.selection.as_mut() else {
            return;
        };
        std::mem::swap(&mut watch.key, key);
        std::mem::swap(&mut watch.output, &mut self.output);
        std::mem::swap(&mut watch.poll, &mut self.poll);
        watch.output.search = None;
        watch.output.plain_selection = None;
        self.direct.reset();
        self.request = None;
        self.note = "";
    }

    pub(crate) fn start_beside(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.active(deck)
            || !self.split_allowed()
            || !self.picking_split
            || self.watch.is_some()
        {
            return None;
        }
        self.note = "";
        self.picking_split = false;
        self.command(Call::Open { beside: true }, now)
    }

    pub(super) fn reconcile_watch(&mut self, rows: &[Entry]) -> Option<()> {
        let Some(prev) = self.watched() else {
            return Some(());
        };
        let Some(row) = rows.iter().find(|e| e.key == prev.key) else {
            self.end_watch();
            return Some(());
        };
        if row.revision < prev.revision || row.end < prev.end {
            return None;
        }
        if row.pid != prev.pid || row.mode != prev.mode || row.chat_owned != prev.chat_owned {
            self.end_watch();
        }
        Some(())
    }

    pub(super) fn sync_watch(&mut self) {
        let Some(watch) = &mut self.watch else { return };
        let Some(row) = self
            .rows
            .iter()
            .find(|e| e.key == watch.key && Some(&e.key) != self.selection.as_ref())
        else {
            self.end_watch();
            return;
        };
        if let Some(dim) = row.viewport.filter(|_| row.mode == Mode::Pty) {
            if let Some(screen) = &mut watch.output.screen {
                screen.resize(dim);
            } else {
                watch.output = Output::tail(row.end);
                watch.output.screen = Some(screen::Screen::new(dim));
                watch.poll = None;
            }
        } else {
            watch.output.screen = None;
        }
    }

    pub(super) fn next_read(&mut self, now: Instant) -> Option<Key> {
        let row = self.selected()?;
        let primary = (self.output.cursor < row.end
            || (row.live() && self.poll.is_none_or(|next| now >= next)))
        .then(|| row.key.clone());
        if let Some(watch) = &mut self.watch
            && let Some(row) = self.rows.iter().find(|e| e.key == watch.key)
        {
            let waiting = watch.output.cursor < row.end
                || (row.live() && watch.poll.is_none_or(|next| now >= next));
            if waiting && (watch.next || primary.is_none()) {
                watch.next = false;
                return Some(row.key.clone());
            }
            watch.next = true;
        }
        primary
    }

    pub(super) fn read_cursor(&self, key: &Key) -> Option<u64> {
        if self.selection.as_ref() == Some(key) {
            return Some(self.output.cursor);
        }
        self.watch
            .as_ref()
            .filter(|w| w.key == *key)
            .map(|w| w.output.cursor)
    }

    pub(super) fn read_page(&mut self, key: &Key, result: &Value, now: Instant) -> Option<()> {
        let row = self.rows.iter_mut().find(|r| r.key == *key)?;
        if result["end_cursor"].as_u64()? < row.end {
            return None;
        }
        let primary = self.selection.as_ref() == Some(key);
        let (output, poll) = if primary {
            (&mut self.output, &mut self.poll)
        } else {
            let watch = self.watch.as_mut().filter(|w| w.key == *key)?;
            (&mut watch.output, &mut watch.poll)
        };
        let prior = output.cursor;
        row.end = output.append(result, key.kind.name(), &key.id)?;
        if output.cursor != prior {
            if primary {
                self.direct.selection = None;
            }
            output.plain_selection = None;
        }
        *poll = Some(
            now + if primary && self.direct.focused {
                Duration::from_millis(32)
            } else {
                INTERVAL
            },
        );
        Some(())
    }
}
