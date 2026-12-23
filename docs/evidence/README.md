# Native qualification evidence

Each platform directory preserves the original files, including screenshots,
JSON receipts and dated reports. Use [Validation](../VALIDATION.md) and
[Releasing](../RELEASING.md) for a new run. Keep its results separate.

| Platform | Baseline | December 2026 follow-ups |
| --- | --- | --- |
| [Linux x64](../LINUX_NATIVE_QUALIFICATION.md) | [Builds](linux-native/executables.json) · [Desktop](linux-native/gui.json) · [Handoff](linux-native/handoff.json) | [18 Dec integration](linux-native/2026-12-18/README.md) · [21 Dec AppImage](linux-native/2026-12-21/README.md) |
| [Windows x64](../WINDOWS_NATIVE_QUALIFICATION.md) | [Builds](windows-native/executables.json) · [Desktop](windows-native/gui.json) · [Handoff](windows-native/handoff.json) | [18 Dec integration](windows-native/2026-12-18/README.md) · [21 Dec delivery](windows-native/2026-12-21/README.md) · [22 Dec browser](windows-native/2026-12-22/README.md) · [22 Dec MSI registration](windows-native/2026-12-22-msi-registration/README.md) |

## Links from archived reports

The reports keep their original relative paths. For references that lead
outside the archive, use these current destinations.

- [Linux qualification](../LINUX_NATIVE_QUALIFICATION.md) and [Windows qualification](../WINDOWS_NATIVE_QUALIFICATION.md), including [MSI builds](../WINDOWS_NATIVE_QUALIFICATION.md#build-a-windows-x64-msi) and [manual recovery](../WINDOWS_NATIVE_QUALIFICATION.md#manual-replacement-and-recovery)
- [Source setup](../SETUP.md), [worker packaging](../NATIVE_WORKER.md), [saved desktop results](../host/rollout.md#check-saved-desktop-results) and [browser controls on Windows](../desktop/browser.md#browse-in-a-windows-chat)
- [Browser transport](../../rust/runtime/src/browser/transport.rs) and [release handoff tests](../../worker/tests/packaging/test_release_handoff.py)
