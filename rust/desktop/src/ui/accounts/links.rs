use super::*;

// These public destinations are fixed here. A catalog or account response
// cannot supply an address, append a token or redirect an external action.
fn signup(id: &str) -> Option<&'static str> {
    Some(match id {
        "opencode-go" => "https://opencode.ai/docs/console/go/",
        "minimax" => "https://platform.minimax.io/docs/m-plan/faq",
        "minimax-cn" => "https://platform.minimaxi.com/",
        "anthropic" => "https://console.anthropic.com/",
        "openai" => "https://platform.openai.com/api-keys",
        "xai" => "https://console.x.ai/",
        "nvidia" => "https://build.nvidia.com/",
        "gemini" => "https://aistudio.google.com/app/apikey",
        "openrouter" => "https://openrouter.ai/",
        "deepseek" => "https://platform.deepseek.com/",
        "fireworks" => "https://app.fireworks.ai/settings/users/api-keys",
        "deepinfra" => "https://deepinfra.com/dash/api_keys",
        "nebius-token-factory" => "https://tokenfactory.nebius.com/",
        "upstage" => "https://console.upstage.ai/api-keys",
        "ai-gateway" => "https://vercel.com/ai-gateway",
        "tencent-tokenhub" => "https://cloud.tencent.com/document/product/1823/130050",
        "alibaba" => "https://www.alibabacloud.com/product/model-studio",
        "alibaba-cn" | "alibaba-token-plan" | "alibaba-token-plan-cn" => {
            "https://help.aliyun.com/zh/model-studio/"
        }
        "commandcode" | "commandcode-anthropic" => "https://commandcode.ai/",
        _ => return None,
    })
}
fn destination(ui: &mut Ui, label: &str, url: &'static str) {
    ui.push_id(url, |ui| {
        ui.collapsing(label, |ui| {
            ui.add(
                Label::new(RichText::new(url).monospace().size(12.))
                    .wrap()
                    .selectable(true),
            );
            ui.horizontal_wrapped(|ui| {
                if ui.button("Copy link").clicked() {
                    ui.ctx().copy_text(url.to_owned());
                }
                if ui.button("Open in browser").clicked() {
                    let opened = open(url);
                    if !opened {
                        ui.ctx().copy_text(url.to_owned());
                        ui.label("Link copied.");
                    }
                }
            });
        });
    });
}
pub(super) fn key(ui: &mut Ui, id: &str) {
    if let Some(url) = signup(id) {
        let label = match id {
            "opencode-go" => "Go key setup ↗",
            "minimax" => "M Plan key guide ↗",
            _ => "Get API key ↗",
        };
        destination(ui, label, url);
    }
}
pub(super) fn plans(ui: &mut Ui) {
    ui.collapsing("Grok, Google AI and Claude plans",|ui|{
        ui.label("Direct sign-in for these subscriptions isn’t available here. VARIANT-1 does not use Grok CLI, Antigravity or Claude Code credentials.");
        ui.label("Google limits Ultra plan access to eligible apps. VARIANT-1 isn’t on Google’s list.");
        destination(ui,"Google AI plan eligibility ↗","https://aistudio.google.com/docs/google-ai-plan-in-other-apps");
        ui.weak("To use their APIs, choose xAI, Google Gemini or Anthropic under API keys. Separate limits and charges apply. Check eligibility for developer credits with each provider.");
        destination(ui,"Claude API credit eligibility ↗","https://platform.claude.com/docs/en/about-claude/api-credits-for-subscribers");
        destination(ui,"Google developer credit eligibility ↗","https://developers.google.com/profile/help/benefits");
    });
}
#[test]
fn setup_links_have_fixed_destinations() {
    assert_eq!(
        signup("openai"),
        Some("https://platform.openai.com/api-keys")
    );
    assert!(signup("openai?token=secret").is_none());
    assert!(signup("custom-openai").is_none());
}
// Only a compiled-in destination or a ChatGPT challenge already validated
// by the account state machine can reach the system browser. A private
// challenge must never fall back to the clipboard, a log or an egui label.
pub(super) fn authorization(link: &crate::accounts::Verification) -> bool {
    link.expires > Instant::now() && open(&link.address)
}

pub(super) fn usage(ui: &mut Ui) {
    const USAGE: &str = "https://chatgpt.com/settings/usage";
    let key = ui.make_persistent_id("usage-browser-failed");
    let failed = ui.ctx().data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    let label = if failed {
        "Copy usage link"
    } else {
        "Manage usage ↗"
    };
    let response = ui
        .link(RichText::new(label).size(12.).color(PAPER))
        .on_hover_text(USAGE);
    if response.clicked() {
        if failed {
            ui.ctx().copy_text(USAGE.into());
            ui.ctx().data_mut(|d| d.remove::<bool>(key));
        } else if !open(USAGE) {
            ui.ctx().data_mut(|d| d.insert_temp(key, true));
        }
    }
}

#[cfg(any(test, feature = "smoke"))]
fn open(_: &str) -> bool {
    false
}

#[cfg(all(target_os = "macos", not(any(test, feature = "smoke"))))]
fn open(address: &str) -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    let exact = NSString::from_str(address);
    NSURL::URLWithString(&exact).is_some_and(|url| {
        url.absoluteString().as_deref() == Some(&*exact)
            && NSWorkspace::sharedWorkspace().openURL(&url)
    })
}

#[cfg(all(target_os = "windows", not(any(test, feature = "smoke"))))]
fn open(address: &str) -> bool {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let url = zeroize::Zeroizing::new(address.encode_utf16().chain([0]).collect::<Vec<_>>());
    // SAFETY: the sole parameter is the NUL-terminated HTTPS URL. Both
    // strings remain live until ShellExecuteW returns. No command interpreter.
    unsafe {
        ShellExecuteW(
            null_mut(),
            windows_sys::core::w!("open"),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            > 32
    }
}

#[cfg(all(target_os = "linux", not(any(test, feature = "smoke"))))]
fn open(address: &str) -> bool {
    // Ask the desktop portal rather than publishing a private URL in argv.
    let options = std::collections::HashMap::<&str, zbus::zvariant::Value<'_>>::new();
    zbus::blocking::connection::Builder::session()
        .and_then(|b| b.method_timeout(Duration::from_secs(2)).build())
        .and_then(|bus| {
            bus.call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.OpenURI"),
                "OpenURI",
                &("", address, options),
            )
        })
        .is_ok()
}

#[cfg(not(any(
    test,
    feature = "smoke",
    target_os = "macos",
    target_os = "linux",
    target_os = "windows"
)))]
fn open(_: &str) -> bool {
    false
}
