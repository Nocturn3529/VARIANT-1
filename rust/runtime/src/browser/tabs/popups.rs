use super::{Observation, Tab, Tabs, Wire};
use crate::browser::nonce;
use anyhow::{ensure, Context, Result};

pub(super) const PAGE_LIMIT: usize = 128;

impl Tabs {
    pub(super) async fn discover_popups(&mut self, wire: &mut Wire) -> Result<()> {
        if self.options["mode"] != "managed" {
            return Ok(());
        }
        while self.items.len() < PAGE_LIMIT {
            let Some((page, opener)) = wire.next_popup() else {
                break;
            };
            ensure!(
                self.items.values().any(|tab| tab.page == opener),
                "Unconfirmed browser opener."
            );
            let id = format!("popup:{}", nonce()?);
            ensure!(!self.items.contains_key(&id), "Duplicate browser target.");
            let epoch = wire.page(&page).context("Missing popup.")?.epoch;
            wire.scope(&page).await?;
            self.items.insert(
                id,
                Tab {
                    page,
                    run: String::new(),
                    mark: String::new(),
                    title: String::new(),
                    epoch,
                    observed: Observation::default(),
                    viewport: None,
                },
            );
        }
        Ok(())
    }

    pub(super) fn temporary(&self, wire: &Wire, tab: &Tab, run: &str) -> bool {
        tab.run == run
            && tab.mark.is_empty()
            && (self.options["mode"] != "managed"
                || (tab.title.is_empty()
                    && tab.observed.count() == 0
                    && wire
                        .page(&tab.page)
                        .is_some_and(|page| page.url == "about:blank")))
    }
}
