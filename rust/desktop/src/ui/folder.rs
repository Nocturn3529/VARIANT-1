use eframe::egui::Context;
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
use std::sync::mpsc;

pub(crate) enum Purpose {
    Project,
    Profile,
    Preview,
}

pub(crate) fn open(ctx: Context, purpose: Purpose) -> mpsc::Receiver<Option<String>> {
    let panel = NSOpenPanel::openPanel(objc2::MainThreadMarker::new().expect("Main thread"));
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    if matches!(purpose, Purpose::Profile | Purpose::Preview) {
        panel.setCanCreateDirectories(false);
        panel.setResolvesAliases(false);
    }
    let (tx, rx) = mpsc::channel();
    let selected = panel.clone();
    let done = block2::RcBlock::new(move |response| {
        let folder = if response == NSModalResponseOK {
            selected.URL().and_then(|v| v.path()).map(|v| v.to_string())
        } else {
            None
        };
        let _ = tx.send(folder);
        ctx.request_repaint();
    });
    panel.beginWithCompletionHandler(&done);
    rx
}
