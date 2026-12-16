# Windows x64 native qualification

This report tracks the Windows rehearsal of the Rust migration in [PR #31](https://github.com/Nocturn3529/VARIANT-1/pull/31). The baseline is [8ae702c2](https://github.com/Nocturn3529/VARIANT-1/commit/8ae702c2ce9b476907583cdd57c2934524b6b604). A separate, clean checkout preserves that revision. Follow-up changes and their reruns are recorded separately.

The rehearsal uses Windows 11 x64, synthetic providers and disposable profiles. It covers source and relocated native executables, the frozen CPython worker, desktop interactions, the Windows packaging path, and return to the Python host and an earlier native build.

## Status

Qualification is in progress. The desktop and host guides describe a private staging layout for Windows. The existing Windows release process builds an Electron installer. Staging checks and installer checks have distinct outcomes.
