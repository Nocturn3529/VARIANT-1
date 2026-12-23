# Contributing

VARIANT-1 is a preview for macOS, Windows and Linux. Small, reproducible issues and
focused pull requests are welcome. Discuss major architecture changes before
implementing them.

1. Read the [setup](docs/SETUP.md) and [architecture](docs/ARCHITECTURE.md) guides.
2. Work on a short-lived branch and keep one concern per pull request.
3. Follow the [validation guide](docs/VALIDATION.md). Report which checks
   passed, failed or were skipped. List installer results separately.
4. Keep tool authorization in the Rust host and preserve the CPython worker protocol and documented state lifetimes.
5. Use synthetic fixtures that can be shared with another contributor.

## Where to put a test

- Keep tests of private Rust code in its module or a sibling test module.
  This lets the [desktop](rust/desktop/src/) exercise its UI state without
  exposing test hooks in the application.
- For public APIs and executable behavior, use the crate's integration tests.
  See [host tests](rust/host/tests/) and [runtime tests](rust/runtime/tests/).
  Changes to shared crates can affect [both workspaces](docs/ARCHITECTURE.md#two-rust-workspaces).
- Put Python cases in the corresponding [worker test topic](worker/README.md#find-tests).
  For launcher and release scripts, use [script tests](scripts/tests/).

## Data and licensing

Never commit live configuration, API/OAuth tokens, browser profiles, transcripts,
model weights, generated binaries, or private test artifacts. Redact diagnostic
logs before posting them. Native desktop tests can create windows or processes;
run them in a dedicated test environment.

Contributions to original project code are under the repository's MIT license.
Retain third-party notices and disclose the source and license of imported
code or assets. Maintainers review changes before deciding whether and when
to merge or release them.
