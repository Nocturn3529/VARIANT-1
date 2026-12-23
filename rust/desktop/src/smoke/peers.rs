use super::*;
use crate::peers::{Data, Query};

impl Smoke {
    pub(super) fn peers(&mut self, app: &Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || self.first != app.deck.active {
            return true;
        }
        let panel = app
            .settings
            .peers
            .as_deref()
            .filter(|p| p.active(&app.deck));
        if let Some(p) = panel {
            assert!(!p.saving() && p.reviewing().is_none() && p.notice.is_empty());
        }
        let data = panel.and_then(|p| p.data.as_ref());
        let label = match (self.step, self.answer_step) {
            (_, 0) => {
                self.fixture_root();
                assert!(panel.is_none() && !app.settings.open);
                "Settings"
            }
            (_, 1) if app.settings.open => "Peers",
            (stage, 2) if matches!(data,Some(Data::Messages(rows)) if rows.is_empty()) => {
                assert!(panel.unwrap().page == Query::inbox());
                if stage == 32 {
                    "Close settings"
                } else {
                    "Peers Directory"
                }
            }
            (32, 3) | (13, 10) if !app.settings.open && panel.is_none() => return false,
            (13, 3) if matches!(data, Some(Data::Directory(_))) => {
                let Some(Data::Directory(rows)) = data else {
                    unreachable!()
                };
                for chat in [&self.first, &self.second] {
                    assert!(
                        rows.iter()
                            .any(|row| row.peer == format!("chat:{chat}") && !row.external)
                    );
                }
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "peers");
                ""
            }
            (13, 4) if self.output.join("peers.png").exists() => "Peer history",
            (13, 5) if matches!(data,Some(Data::Messages(rows)) if rows.is_empty()) => {
                assert!(panel.unwrap().page == Query::history(&format!("chat:{}", self.second)));
                if !self.capture_ready() {
                    return true;
                }
                self.snapshot(ctx, "peer-history");
                ""
            }
            (13, 6) if self.output.join("peer-history.png").exists() => "Peer page back",
            (13, 7) if matches!(data, Some(Data::Directory(_))) => "Peers Grok bridge",
            (13, 8) if matches!(data, Some(Data::Bridge(b)) if !b.published && b.rows.is_empty()) => {
                "Refresh peers"
            }
            (13, 9) if matches!(data, Some(Data::Bridge(b)) if !b.published && b.rows.is_empty()) => {
                "Close settings"
            }
            _ => return true,
        };
        if !label.is_empty() {
            let Some(&pos) = app.manager.targets.get(label) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!("Native smoke step {} peers {}", self.step, self.answer_step);
        true
    }
}
