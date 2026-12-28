use super::*;
use zeroize::{Zeroize, Zeroizing};

const INVALID: &str =
    "Paste one key with up to 16,384 printable ASCII characters, without spaces or commas.";
const EMPTY: &str = "Copy the key as plain text, then choose Paste.";

#[cfg(all(target_os = "macos", not(test)))]
fn clipboard_text() -> Result<Zeroizing<String>, &'static str> {
    // Read text only on a click in this exact review. A delayed global paste
    // could otherwise reach a different field after Cancel or expiry.
    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
    let kind = objc2_foundation::NSString::from_str("public.utf8-plain-text");
    let text = board.stringForType(&kind).ok_or(EMPTY)?;
    if text.length() > KEY_LIMIT + 256 {
        return Err(INVALID);
    }
    Ok(Zeroizing::new(text.to_string()))
}

pub(super) fn show(ui: &mut Ui, m: &mut sidebar::Manager, review: &mut Review) {
    #[cfg(all(target_os = "macos", not(test)))]
    let read = clipboard_text;
    #[cfg(any(not(target_os = "macos"), test))]
    let read = || Err(EMPTY);
    edit(ui, m, review, read);
}

fn edit(
    ui: &mut Ui,
    m: &mut sidebar::Manager,
    review: &mut Review,
    read: impl FnOnce() -> Result<Zeroizing<String>, &'static str>,
) {
    let id = ui.make_persistent_id(("provider_key", review.original.id));
    if ui.is_enabled() && std::mem::take(&mut review.focus_key) {
        ui.memory_mut(|mem| mem.request_focus(id));
    }
    if ui.is_enabled() && ui.memory(|mem| mem.has_focus(id)) {
        // Single-line editors turn newlines into spaces. Trim only the edges
        // of a pasted key before egui inserts it. Keep internal spaces invalid.
        ui.input_mut(|input| {
            for event in &mut input.events {
                if let Event::Paste(text) = event {
                    let trimmed = text.trim_ascii();
                    if trimmed.is_empty() {
                        review.paste_error = Some(EMPTY);
                    }
                    if trimmed.len() != text.len() {
                        let clean = trimmed.to_owned();
                        text.zeroize();
                        *text = clean;
                    }
                }
            }
        });
    }
    ui.horizontal(|ui| {
        let width = ui.available_width() - if cfg!(target_os = "macos") { 76. } else { 0. };
        let mut field = TextEdit::singleline(&mut *review.key)
            .id(id)
            .password(true)
            .hint_text("API key")
            .desired_width(width.max(64.))
            .char_limit(KEY_LIMIT + 1)
            .show(ui);
        field.state.clear_undoer();
        let response = field.response.response;
        m.watch("Provider key entry", &response);
        if response.changed() {
            review.paste_error = None;
        }
        if cfg!(target_os = "macos") && button(ui, m, "Paste", true) {
            match read() {
                Ok(text) if !text.trim_ascii().is_empty() => {
                    review.key = Zeroizing::new(text.trim_ascii().to_owned());
                    review.paste_error = None;
                }
                Ok(_) => review.paste_error = Some(EMPTY),
                Err(reason) => review.paste_error = Some(reason),
            }
            response.request_focus();
            ui.ctx().request_repaint();
        }
    });
    if let Some(reason) = review.paste_error {
        ui.colored_label(Color32::LIGHT_RED, reason);
    } else if !review.key.is_empty() && !review.ready() {
        ui.colored_label(Color32::LIGHT_RED, INVALID);
    } else {
        ui.weak("Saving won’t contact the provider or change your model selection.");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
