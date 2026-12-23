# Source setup

The [Rust desktop and host](#rust-desktop-and-host) run by default on
Apple Silicon macOS, Windows x64 and Linux x86_64. For a setup without npm,
follow [Set up only the Rust app](#set-up-only-the-rust-app).

Python and desktop tools run with your user account's permissions and can
access files outside the chosen project. Use sample files or recoverable copies
for your first workflows. See the [README](../README.md) for release downloads
and the [release process](RELEASING.md) for packaging.

## Prerequisites

- CPython **3.13** with the `venv` module and pip support. Match the Node.js
  architecture, x64 on Windows and Linux or arm64 on Apple Silicon. If your Linux
  distribution packages `venv` separately, install the package for Python 3.13.
- Node.js **22.12.0 or later** with npm. CI runs on the Node 22 release line.
- Git for source checkout and the Git workbench features.
- A Rust toolchain with Cargo for the native desktop. The local checks use
  Rust 1.100.1. See [toolchain setup](VALIDATION.md#rust-kernel-supervisor)
  if you keep rustup inside this checkout.
- A graphical desktop session to open a window.

To send a chat message, connect your cloud provider account or configure a
local inference runtime and model after launch.

## Run from source

```sh
git clone https://github.com/Nocturn3529/VARIANT-1.git
cd VARIANT-1
npm run setup:backend -- --native
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
npm start -- --check
npm start
```

Both `npm start` and `npm run dev` use the offline Cargo launcher. The
`--check` step verifies both native builds and worker imports without
opening a profile. If the build fails, the command stops. Choose
`npm start -- --electron` or `npm run dev -- --electron` explicitly for
the legacy app. It still needs the full Node.js and Python setup.
The launcher respects your Cargo and rustup settings. When Cargo is absent
from `PATH` and both home variables are unset, npm can use an existing
checkout-local rustup installation under `runtimes/rust`. For direct Cargo
commands, [select the toolchain in your shell](VALIDATION.md#rust-kernel-supervisor).

Run these commands from your normal desktop account. The native setup creates
`backend/.venv` if needed and checks the pinned Python worker dependencies.
The first installation needs network access. This path needs no `npm ci`.
It leaves existing additional Python packages in place. For the optional
browser or speech client, follow the sections below. For computer use, run
`node scripts/install-cua-driver.js` separately.

### Python discovery on Linux

Setup checks `VARIANT1_PYTHON`, then `python3.13`, `python3`, interpreters
under `runtimes/python`, and finally an already-installed uv-managed CPython
3.13. You can keep a different system Python active. If you use uv and need to
install 3.13, run `uv python install 3.13` before backend setup.
[Managing Python with uv](https://docs.astral.sh/uv/concepts/python-versions/)

For an interpreter installed elsewhere, pass its executable path in your shell.

```sh
VARIANT1_PYTHON=/absolute/path/to/python3.13 npm run setup:backend -- --native
```

If setup reports an incompatible existing environment, move `backend/.venv`
aside before rerunning it. The native setup checks the worker dependencies.
For the [full environment](#use-the-full-development-environment), check the
server dependencies against the Linux lock as well.

```sh
backend/.venv/bin/python -m pip check
backend/.venv/bin/python scripts/validate_backend_lock.py --lock backend/requirements-linux-x86_64.lock
```

To launch Electron using native Wayland on a Wayland desktop, run
`npm start -- --electron --ozone-platform=wayland`. To see which window system the
desktop driver uses to discover and control other apps, open **Settings →
Desktop control**. For development tests, see the
[validation guide](VALIDATION.md).

## Rust desktop and host

Source and relocated
desktop tests have run on Apple Silicon macOS, Windows x64 and Linux x64. The
[Windows report](WINDOWS_NATIVE_QUALIFICATION.md) and
[Linux report](LINUX_NATIVE_QUALIFICATION.md) identify the tested builds,
remaining limitations and manual rollback procedures.

### Set up only the Rust app

For a checkout dedicated to the Rust desktop, you can run Cargo directly
without installing Node.js, Electron or the Python web server. Use a new
checkout with no `backend/.venv`. If you already have the full development
environment, keep it and follow the [full setup](#use-the-full-development-environment).

Use CPython 3.13 with `venv` and pip, the [Rust toolchain](VALIDATION.md#rust-kernel-supervisor)
and a graphical desktop. Match your machine's architecture. From the
repository root on macOS or Linux, prepare the Python worker and check
the pinned data packages.

```sh
python3.13 -m venv backend/.venv
backend/.venv/bin/python -I -m pip install -r backend/requirements-native-source.txt
backend/.venv/bin/python -I -m pip check
backend/.venv/bin/python -I -B scripts/verify-backend-data.py
```

On Windows use `py -3.13 -m venv backend/.venv` for the first command and
`backend\.venv\Scripts\python.exe` for the remaining Python commands.

Fetch the two Rust workspaces' dependencies once while online. The last
command checks the worker and builds the desktop and host offline without
opening a profile.

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
cargo native --check
```

Run `cargo native` to open the app or `cargo native --release` for
optimized builds. The [source requirements](../backend/requirements-native-source.txt)
use the existing worker and build constraints. This setup covers notebook
cells and tool checks. Installing Python extensions with dependencies
also needs pip. For a checkout that also runs Electron and the Python server,
use the [full setup](#use-the-full-development-environment).

### Add managed browsing to the Rust app

This optional setup downloads Playwright and its matching Chromium builds.
The Playwright wheel supplies the browser driver and its own Node executable.
You can leave system Node.js and npm uninstalled. Use a shell with
`PLAYWRIGHT_NODEJS_PATH` unset. Keep the browser files in
`backend/.playwright-browsers` so the native host can find them.

On macOS or Linux, run these commands from the repository root.

```sh
backend/.venv/bin/python -I -m pip install -r backend/requirements-native-browser.txt
PLAYWRIGHT_BROWSERS_PATH="$PWD/backend/.playwright-browsers" \
  backend/.venv/bin/python -I -m playwright install chromium
```

On Windows, use PowerShell from the repository root.

```powershell
$python = ".\backend\.venv\Scripts\python.exe"
& $python -I -m pip install -r backend\requirements-native-browser.txt
if ($LASTEXITCODE -ne 0) { throw "Playwright setup failed." }
$previousBrowsers = $env:PLAYWRIGHT_BROWSERS_PATH
try {
    $env:PLAYWRIGHT_BROWSERS_PATH = Join-Path $PWD "backend\.playwright-browsers"
    & $python -I -m playwright install chromium
    if ($LASTEXITCODE -ne 0) { throw "Chromium setup failed." }
} finally {
    $env:PLAYWRIGHT_BROWSERS_PATH = $previousBrowsers
}
```

Restart the app. Review browser access separately for each chat on
[macOS](NATIVE_DESKTOP.md#choose-a-browser-on-macos) or
[Windows and Linux](NATIVE_DESKTOP.md#choose-a-browser-on-windows-or-linux).

### Add Edge speech to the Rust app

Edge speech uses a network service. Using it sends text to that service.
To add it to a source build, run the following from the repository root.
On Windows, substitute `backend\.venv\Scripts\python.exe`.

```sh
backend/.venv/bin/python -I -m pip install -c backend/requirements-worker-build.lock edge-tts
```

Restart the app and review [Voice settings](NATIVE_DESKTOP.md#voice-settings).
Spoken replies are off by default.

### Use the full development environment

Install the prerequisites above and a Rust toolchain with Cargo. On Apple
Silicon, use an arm64 terminal, Node.js and Python. If auto-detection selects
the wrong interpreter, set `VARIANT1_PYTHON` to the absolute path to CPython
3.13 before setup. From the repository root, run `npm ci` and
`npm run setup:backend` once. The full setup adds Electron, the Python
server and test packages, installs the pinned desktop driver and downloads
Playwright Chromium into `backend/.playwright-browsers`. If the Chromium
download fails, rerun `npm run setup:backend` before using browser automation.
Next, fetch the dependencies for both Rust workspaces and check the launch
without opening the app.

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
npm start -- --check
```

After the check succeeds, run `npm start` or `cargo native`.
Use `cargo native --release` for an optimized build. The desktop opens a
[dedicated profile](NATIVE_DESKTOP.md) and shows [model setup](NATIVE_DESKTOP.md#set-up-a-model)
when needed. To return to the Electron profile, quit the native app and use
`npm start -- --electron`. The two profiles do not synchronize.

For a trial with existing data, quit the original app first. Follow the
[installed app](NATIVE_HOST.md#copy-data-from-an-installed-electron-app) or
[development checkout](NATIVE_HOST.md#copy-an-electron-development-profile)
copy procedure. After verifying the copy, use
[`--trial-profile` on each launch](NATIVE_HOST.md#open-a-copy-with-background-work-paused).
A normal launch can run queued jobs.

## Optional Rust components for the Python server

The explicit Electron launch needs no Rust installation. Developers can opt
into the [worker supervisor](VALIDATION.md#rust-kernel-supervisor), the
[host bridge and file reader](VALIDATION.md#rust-host-services), or both.
Each option keeps the persistent CPython interpreter and tool API. Only
load a library you trust, since it runs inside the backend process.

## Choose inference

### Cloud providers and custom endpoints

Connect your own supported provider credentials, account, or custom endpoint.
Follow the provider's eligibility, subscription, privacy, and usage terms.
Cloud providers set their own costs and quotas; account authorization does not
mean inference is free.

Model availability changes. A provider catalog entry does not mean that every
model supports every tool, image, or reasoning feature. Check the capabilities
of the connection you intend to use.

### Local llama.cpp inference

VARIANT-1 does not bundle llama.cpp. In Settings > Providers > Local models,
download the llama.cpp engine once: VARIANT-1 picks the official release build
for your platform and hardware (CUDA, Vulkan or CPU on Windows; Vulkan or CPU on
Linux; Metal on Apple silicon) and checks it against a pinned SHA-256 digest.
Then add your separately obtained GGUF model in Local Models. You can also point
VARIANT-1 at a llama-server or other OpenAI-compatible server you run yourself.

Other supported local runtimes and custom endpoints have their own installation
requirements. No model weights, CUDA redistributables, or native executables are
committed to this repository.

## Claude and Google accounts in native chat

**Claude.** In Settings → Providers → API keys, add a Claude Console API key. Max, Ultra and Team subscribers with the developer-credit benefit can claim their monthly credits in Claude, link the Console organization and use a key from that organization. Anthropic currently lists Free, Pro and Enterprise as ineligible for this benefit. Ordinary Console usage follows the organization’s billing settings. Claude Code subscription sign-in belongs to that agent. Claude Platform OAuth is a separate organization-linked billing product. [Anthropic subscriber credits](https://platform.claude.com/docs/en/about-claude/api-credits-for-subscribers) · [Claude authentication rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use) · [Platform OAuth](https://platform.claude.com/docs/en/manage-claude/oauth-apps/overview)

**Gemini.** Add a Google AI Studio key under **Settings → API keys → Google Gemini**, then choose a Gemini model in the chat. Eligible Google AI Pro and Ultra subscribers can apply developer credits to eligible Gemini API usage. [Google AI Studio](https://aistudio.google.com/) · [Developer credit benefits](https://developers.google.com/profile/help/benefits)

If a chat used an older Google sign-in, select a model for that chat. You can remove the saved Gemini project connection under **Settings → Providers → Using a Claude or Google plan in VARIANT-1 chat**.

## Google subscription OAuth limitation

This public source build does not bundle a third-party Google OAuth client
identity. Google AI subscription (Antigravity) login and token refresh require an
authorized client configured through `VARIANT1_GOOGLE_OAUTH_CLIENT_ID` and
`VARIANT1_GOOGLE_OAUTH_CLIENT_SECRET` before app startup.

An arbitrary Google Cloud client is not guaranteed access to the subscription
service. Without an authorized configuration, use another supported inference
connection. Do not commit client credentials or copy another application's
credentials into source.

## Optional speech

The baseline installer configuration excludes offline speech engines and model
weights. Speech setup is separate from the basic source installation.

### Kokoro through an external service

Install and start your own
[OpenAI-compatible speech server](https://github.com/remsky/Kokoro-FastAPI)
following that project's setup instructions. In Voice settings, choose Kokoro
and set Speech server URL to the API base URL, including `/v1` (for example,
`http://127.0.0.1:8880/v1`). Choose a server-supported model and voice, then use
Preview.

VARIANT-1 neither installs nor starts that service. Any Docker or Python
requirements belong to the chosen server, not the baseline app.

### Local Whisper and cloud speech

Local Whisper requires a complete whisper.cpp Windows distribution:
`whisper-server.exe`, its adjacent DLLs, and a compatible ggml `.bin` model in
`%APPDATA%/VARIANT-1/models/speech/whisper`. The app starts this user-provided
sidecar when transcription is requested. Cloud speech uses its provider settings.

### Optional source-only Kokoro engine

Source developers may install `backend/requirements-speech-optional.txt` and
supply the Kokoro ONNX/voices pair for the optional in-process development path.
Installing these dependencies into system Python does not add them to a frozen
application. See [the speech model instructions](../models/speech/README.txt).

## Optional components

External MCP servers, command-line integrations, Docker-backed services, and
provider applications may require separate dependencies. They are not all
supplied by `npm ci`. Speech engines and model weights are user-supplied as
described above.

The Live2D cat, vendor libraries, and floating overlay have been removed.

### Local plugins

Place a trusted plugin folder directly under `config/plugins` in the profile you
intend to use. Starting the app leaves new folders alone. Existing installed
versions, activation choices and chat pins are preserved.

In Electron, open **Plugins** and choose **Rescan** when you are ready. Check
every folder first. A rescan can install packages, build dependencies and
enable new plugins. The reviewed Rust host flow lets you inspect one local
source, install that version disabled and review activation separately.
See [Plugin review](NATIVE_HOST.md#plugin-review) for the host controls.

## Personal state

Source builds write app settings, session data, and logs to `config/`, `data/`,
and `logs/` in the checkout. Packaged Windows installations normally store state
under `%APPDATA%\VARIANT-1`. On Linux, packaged builds use
`$XDG_CONFIG_HOME/VARIANT-1` (normally `~/.config/VARIANT-1`). Do not commit populated
configuration, databases, tokens, browser profiles, conversations, or attachments.
Back up personal data before trying builds with migration changes.

Live Python state, saved chat records, checkpoints, and approved memory have
different lifetimes. See [Architecture](ARCHITECTURE.md#state-lifetimes) before
relying on state surviving a restart.
