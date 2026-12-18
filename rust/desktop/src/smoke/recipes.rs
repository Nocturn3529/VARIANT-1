use super::*;
use crate::recipes::{Action, Panel};

fn replacement(owner: (u64, &str)) -> (Panel, Option<serde_json::Value>) {
    let mut next = Panel::default();
    next.bind(Some(owner));
    let read = next.refresh(Instant::now());
    (next, read)
}

impl Smoke {
    pub(super) fn recipes(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        if !matches!(self.step, 13 | 32) {
            return false;
        }
        if !app.deck.ready() || app.deck.active != self.first {
            return true;
        }
        let root = self.fixture_root();
        let panel = app.settings.recipes.as_ref().filter(|p| !p.waiting());
        let book = panel.and_then(|p| p.book.as_ref());
        if self.answer_step != 19 && panel.is_some_and(|p| p.notice.is_some() && p.book.is_none()) {
            panic!(
                "Native smoke step {} recipe {} unconfirmed",
                self.step, self.answer_step
            );
        }
        let state = book.filter(|b| b.job.is_empty() && !b.busy);
        let draft = panel.and_then(|p| p.draft.as_ref());
        let review = panel.and_then(Panel::review);
        let waiting_model = panel
            .and_then(|p| p.models.as_ref())
            .and_then(|m| m.models.iter().position(|m| m.path.ends_with("wait.gguf")));
        let model_label = format!("Recipe file {}", waiting_model.unwrap_or_default());
        let hit = match (self.step, self.answer_step) {
            (_, 0) => "Settings",
            (_, 1) => "Recipes",
            (_, 2) if state.is_some() => {
                let b = state.unwrap();
                assert!(b.guarded && b.active.is_none());
                assert_eq!(b.rows.len(), 1);
                assert_eq!(b.rows[0].id, "recipe-demo");
                if self.step == 32 {
                    assert_eq!(b.rows[0].name, "Studio Δ");
                    "Close settings"
                } else {
                    assert_eq!(b.rows[0].name, "Studio");
                    "Edit recipe 0"
                }
            }
            (13, 3) if draft.is_some() => "Recipe name",
            (13, 4) => {
                for pressed in [true, false] {
                    self.input.push(Event::Key {
                        key: eframe::egui::Key::A,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::COMMAND,
                    });
                }
                self.input.push(Event::Text("Studio Δ".into()));
                ""
            }
            (13, 5) if draft.is_some_and(|d| d.name == "Studio Δ") => "Review recipe",
            (13, 6 | 26) if matches!(review, Some(Action::Save(_))) => "Confirm recipe",
            (13, 7) if state.is_some_and(|b| b.rows[0].name == "Studio Δ") => "Launch recipe 0",
            (13, 8) if review == Some(Action::Launch(0)) => {
                self.snapshot(ctx, "recipe-review");
                ""
            }
            (13, 9) if root.join("recipe-review.png").exists() => "Back from recipe review",
            (13, 10) if review.is_none() => "Launch recipe 0",
            (13, 11 | 28) if matches!(review, Some(Action::Launch(_))) => "Confirm recipe",
            (13, 12) if state.is_some_and(|b| b.active == Some(0)) => {
                self.snapshot(ctx, "recipes");
                ""
            }
            (13, 13) if root.join("recipes.png").exists() => "Stop recipe 0",
            (13, 14) if review == Some(Action::Stop(0)) => {
                self.prior_recipe = app.settings.recipes.take();
                let (next, read) = replacement((app.deck.epoch, &app.deck.active));
                app.settings.recipes = Some(next);
                app.post(read);
                ""
            }
            (13, 15) if state.is_some() => "Restart recipe 0",
            (13, 16) if review == Some(Action::Restart(0)) => "Confirm recipe",
            (13, 17) if state.is_some_and(|b| b.active == Some(0) && b.guarded) => {
                let stale = self.prior_recipe.take().unwrap();
                self.current_recipe_pid = state.unwrap().pid;
                assert_ne!(self.current_recipe_pid, stale.book.as_ref().unwrap().pid);
                app.settings.recipes = Some(stale);
                ""
            }
            (13, 18 | 21) if review == Some(Action::Stop(0)) => "Confirm recipe",
            (13, 19) if panel.is_some_and(|p| p.book.is_none() && p.notice.is_some()) => {
                "Refresh recipes"
            }
            (13, 20) if state.is_some() => {
                assert_eq!(state.unwrap().pid, self.current_recipe_pid);
                "Stop recipe 0"
            }
            (13, 22) if state.is_some_and(|b| b.active.is_none()) => "New recipe",
            (13, 23) if draft.is_some() => "Recipe name",
            (13, 24) if draft.is_some_and(|d| d.name.is_empty()) => {
                self.input.push(Event::Text("Waiting".into()));
                return true;
            }
            (13, 24) if draft.is_some_and(|d| d.name == "Waiting") => &model_label,
            (13, 25)
                if draft.is_some_and(|d| {
                    d.name == "Waiting" && d.model.is_some() && d.model == waiting_model
                }) =>
            {
                "Review recipe"
            }
            (13, 27) if state.is_some_and(|b| b.rows.len() == 2) => "Launch recipe 1",
            (13, 29)
                if book.is_some_and(|b| b.starting == Some(1))
                    && fs::read_to_string(
                        root.parent().unwrap().join("Local simulator/starts"),
                    )
                    .is_ok_and(|l| l.lines().count() == 3) =>
            {
                "Cancel recipe launch"
            }
            (13, 30) if review == Some(Action::Cancel) => "Confirm recipe",
            (13, 31) if state.is_some_and(|b| b.active.is_none() && b.rows.len() == 2) => {
                "Remove recipe 1"
            }
            (13, 32) if review == Some(Action::Remove(1)) => "Confirm recipe",
            (13, 33) if state.is_some_and(|b| b.rows.len() == 1 && b.active.is_none()) => {
                "Close settings"
            }
            (13, 34) | (32, 3) if !app.settings.open && app.settings.recipes.is_none() => {
                return false;
            }
            _ => return true,
        };
        if !hit.is_empty() {
            let Some(&pos) = app.manager.targets.get(hit) else {
                return true;
            };
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} recipe {}",
            self.step, self.answer_step
        );
        true
    }
}

#[test]
fn stale_stop_fixture_keeps_the_new_read_only_for_the_same_owner() {
    let owner = (19, "chat-a");
    for changed in [None, Some((20, "chat-a")), Some((19, "chat-b"))] {
        let (mut next, read) = replacement(owner);
        assert_eq!(read.unwrap()["type"], "local-models:get");
        next.bind(Some(owner));
        assert!(next.waiting());
        assert!(next.notice.is_none());
        next.bind(changed);
        assert!(!next.waiting());
        assert!(next.notice.is_some());
    }
}
