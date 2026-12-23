# Development and release commands

Run these commands from the repository root. [Source setup](../docs/SETUP.md)
lists the platform prerequisites.

| Directory | Purpose | Starting point |
| --- | --- | --- |
| [dev](dev/) | Set up Python, launch Rust, generate dependency locks and icons | `npm run setup:dev`, then `npm start -- --check` |
| [ci](ci/) | Check platform locks, worker imports and desktop integration | [Worker data check](ci/verify-worker-data.py) |
| [driver](driver/) | Install the pinned desktop driver and test its protocol | [Driver tests](driver/test_driver.py) |
| [tests](tests/) | Run tests, prepare synthetic profiles and rehearse installations | `npm run test:scripts` or `npm test` |
| [packaging](packaging/) | Build, inspect and assemble native releases | `npm run dist -- --help` |

The [release command](packaging/native-release.py) coordinates the host,
desktop and frozen CPython worker. Platform inputs and installer code live
in [packaging/macos](../packaging/macos/), [packaging/windows](../packaging/windows/)
and [packaging/linux](../packaging/linux/). Keep shared assembly logic here.

See [validation](../docs/VALIDATION.md) for which checks use a real desktop
and [releasing](../docs/RELEASING.md) for package and qualification steps.
