# Windows x64 MSI checks, 22 December 2026

**The original Windows x64 0.1.105 MSI registered per user and upgraded 0.1.104.** The Desktop and Start Menu shortcuts started the installed app. Its frozen CPython worker ran managed Chromium against a loopback fixture. The independent verifier returned the same application tree before and after browser use.

The test checkout used `d7120f3edadb616c274233843871d8518fe51da1`. It supplied the packaging tools and tests. The input files came from the [21 December distribution](../2026-12-21/builds.json) and the [22 December installer](../2026-12-22/build.json). Their recorded app version is `0.1.1-preview.4`. The two MSI product versions below have different desktop and host binaries.

## Package identity

| Family | MSI version | SHA-256 of exact MSI |
| --- | --- | --- |
| Standard | 0.1.104 | `4c8e915f52278781577b9ac2813aeabb0e529493fb420b216d0579e963b2fab8` |
| Standard | 0.1.105 | `6c07b9de40e459be80fa8daa1df9d4ce8d22ae561d3ab7290a754720ff9b923e` |
| QA 6117bb6997a4 | 0.1.104 | `0ba76a9f406479875b08b78839fea48ee8e4caeab1fa1d5ca84edcaec3ff23ec` |
| QA 6117bb6997a4 | 0.1.105 | `9af6b6fa6374996642841b9e90b440f89f02503ff852e409a6a2628eab700f4a` |

Both original packages and both QA packages were unpacked with WiX Dark. Each had 1,986 app files and a separate installation record. For each version, the extracted paths, byte lengths and per-file SHA-256s matched the original staged application in both families. The only files changed between versions were `variant1-desktop.exe` and `bin/variant1-host.exe`.

| Version | Verified application tree SHA-256 |
| --- | --- |
| 0.1.104 | `6ad3e44275c3b0a618251cc0f0a602006d219d792c94dbe006ccd55c7019d2e3` |
| 0.1.105 | `a1543a023883d8af706387f727cbed9d5f7d89d7b4364187a8c51dac226e6179` |

[Package evidence](packages.json) includes original build revisions, product and family codes, external record and verifier hashes, frozen worker and browser identities, WiX 3.14.1.8722 tool hashes, shortcut tables and log digests. Each external host verified its own original stage and both corresponding extractions. All six offline packaging tests passed. The harness accepted the QA pair and rejected both standard packages in the constructor check. The two table entries per package specify Desktop and Start Menu shortcuts to the bundled desktop with no arguments. Actual shortcut creation and activation require a registered product.

## Lifecycle

[Lifecycle evidence](lifecycle.json) contains the transaction codes, log digests, independent checks, shortcut launches and browser receipts for each family. The prior 0.1.103 → 0.1.104 exercise and extracted 0.1.105 launch remain separate historical results.

The first temporary user controller exited before readiness. Its profile and account were removed. Windows cancelled the next consent prompt. After local consent, a fresh standard user ran all installer and application operations without elevation. Each family started with both product states unknown (−1), no related products, no product key, no application directory and neither link. The QA family was removed before testing the original packages.

### Original packages

Windows Installer installed the exact standard 0.1.104 bytes. The app started and accepted a second launch in the same profile. An inert, unexpected file in the empty candidate directory made the embedded verifier reject the first 0.1.105 upgrade with code 1603. Windows restored 0.1.104 and preserved the foreign file. After removing only that fixture, the unmodified 0.1.105 MSI upgraded successfully with code 0.

The previous product became unknown and its directory disappeared. The only related product was `{9E5374B5-3765-5A33-B391-B7389D3DC308}` with state 5, assignment type 0 and version 0.1.105. Windows Installer and the application registry key pointed to the same versioned install directory. Installing the older MSI directly returned 1603 and left 0.1.105 intact.

Removing the worker manifest from the test install and running `/faums` restored the expected manifest and complete application tree. After uninstalling 0.1.105, the original 0.1.104 MSI installed again. That copy passed verification before and after startup, accepted a second launch and uninstalled cleanly.

A clean install of the original 0.1.105 MSI then passed the same six desktop scenarios as the QA family. The final uninstall returned 0. All ten Windows Installer transactions in this family produced the expected result.

### QA family 6117bb6997a4

The unchanged harness completed both `--pause` and `--finish --startup` with exit 0. Both early cancellation and interruption after the candidate record appeared returned 1602. The in-flight record matched the external 0.1.105 record. Both cancellations and the separately injected verifier rejection preserved 0.1.104. Normal upgrade succeeded, direct downgrade was blocked, and repair restored the missing worker manifest. The harness removed 0.1.105, reinstalled and verified 0.1.104, removed it, then tested a clean 0.1.105 installation and uninstalled it. All 12 transactions produced their expected results.

### Installed application checks

Each family ran two shortcut sequences via `ShellExecuteExW`. In the first, Desktop launched the app and Start Menu forwarded to the same owner. The second reversed the links in a fresh profile. The checks validated the resolved target, working directory, empty arguments, owner identity, live loopback connection, exit codes and removal of the connection record. No manual Explorer clicks were used.

The installed host and frozen worker used a fresh 109-unit profile per download. Chromium ran a verified private copy of the headless shell. Each case sent one click beacon and one download GET. The fixture delayed the second 65,536 bytes by seven seconds.

| Family | Default 6 s click limit | Explicit 20 s click limit | Installed files after browser use |
| --- | --- | --- | --- |
| Original | Unknown effect at 6,018 ms | 131,072 verified bytes in 7,212 ms | Original tree, no debug log |
| QA | Unknown effect at 6,020 ms | 131,072 verified bytes in 7,205 ms | Original tree, no debug log |

No action was retried. The four private shell copies and driver directories were retired. All 40 browser process observations had exited at verification. The byte hash for both completed files was `fefcd068b3bb9c48d47e0bae503624b679a585ad864be1fae89714242802b67e`.

For each clean 0.1.105 install, the production desktop fixture opened regular, trial and implicit default profiles. Each profile had an abrupt exit followed by a successful restart and normal quit. A second launch forwarded to the same owner and a conflicting mode was refused. Trial scheduling stayed disabled. The default profile retained its newly created chat. All six launches per family released their hosts.

### Cleanup and scope

The final audit found zero related products, application keys, install directories, shortcuts or user app processes for either family. Both versions were in state −1. The test controller retired 11 disposable profile and home directories outside the Windows account profile. The helper removed its temporary Windows profile and account. An independent check in the original account confirmed the preflight and final states agreed for all four product codes.

The test covered unsigned local MSIs on one Windows x64 machine. Cancellation callbacks ran on the QA family. Both families exercised transaction rollback on verifier rejection and a separate uninstall-and-reinstall return to 0.1.104. The browser tests covered managed headless Chromium and inert loopback downloads. Signing, a live update channel and all-users deployment were outside this check.

## Reproduction

Use a fresh disposable Windows x64 VM or standard account. Check the exact product codes, both upgrade families, application keys, version directories and shortcuts before starting. Stop if any of them exist. Use separate output directories and fresh synthetic profiles. Leave the original inputs read-only.

1. Run `python -IB scripts/test-native-windows-package.py`. Match the original MSIs and sidecars against the linked records. Verify the independently retained host and record hashes before invoking the matching `variant1-host.exe --verify-installation APP --record RECORD`. Require the exact recorded tree for the version.
2. Generate one new 12-character lowercase hex test ID. For **each** original stage, use the command below with that ID, matching MSI version, WiX directory and pinned hashes. Keep each new MSI with its new JSON sidecar. Check both cabinets and their records against the corresponding original again. New QA files need their own measured hashes.

```powershell
python -IB scripts/build-native-windows.py --app $app --record $record --host $inspector --host-sha256 $inspectorHash --tree-sha256 $treeHash --wix $wix --msi-version $version --test-id $testId --out $qaMsi
```

3. Use only QA inputs with the lifecycle harness. The two phases use the same output directory, which must be absent initially. During the pause verify installed targets, launch the two links, perform the local browser checks and reverify the installed tree with the external host. Preserve the failure logs if any step fails.

```powershell
$pair = @('--previous', $qa104, '--previous-sha256', $qa104Hash, '--previous-host', $host104,
          '--candidate', $qa105, '--candidate-sha256', $qa105Hash, '--candidate-host', $host105,
          '--out', $freshEvidence)
python -IB scripts/test-native-windows-msi.py @pair --pause
# After the independent launch and browser checks in the disposable account
python -IB scripts/test-native-windows-msi.py @pair --finish --startup
```

4. Exercise the original standard MSIs separately using Windows Installer in the disposable account. For each transaction run `msiexec.exe` with `/qn /norestart /l*v` and a new log file. Wait for its exit code. Start with a clean 0.1.104 installation. Check product state 5, assignment type 0, application key, version, path, shortcut targets and external record.
5. In the empty 0.1.105 app directory, create one inert unlisted test file. Attempt the upgrade. Confirm code 1603 and the failure of `VerifyNativePayload` in the log. Verify that the old product and the test file survived. Remove only the known test file and its empty test directories. Retry the upgrade, verify the new product and confirm removal of the superseded product. Attempt the direct downgrade and reverify 0.1.105.
6. Check the desktop, second launch, frozen worker and loopback download with a tree comparison before and after use. Move only the verified test copy of the worker manifest, run `/faums` on the original 0.1.105 MSI and verify restoration. Use `/x` with the exact installed product code. Reinstall 0.1.104, check startup again and uninstall. Exercise a clean 0.1.105 install and final uninstall. Require both products to be unknown (state −1), both folders and shortcuts absent, and all observed app processes gone.
