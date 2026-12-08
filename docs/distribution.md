# Distribution (single bare binary + LaunchAgent)

PengWM ships as one macOS executable with the daemon, CLI, menu bar item,
and workspace pills. The installer places the executable in your home
directory and registers a launchd LaunchAgent to run it at login.
See [ADR-0011](adr/0011-single-process-menubar-and-pills.md).

Use [Getting started](getting-started.md) for everyday installation,
[updates, or removal](getting-started.md#update-or-uninstall).
This page covers the [files](#the-install-layout), [release builds](#what-ci-produces),
[signing](#signing-modes), and [installer flags](#installsh-behavior).

## The install layout

| Default path | Purpose |
| --- | --- |
| `~/.pengwm/bin/pengwm` | Executable for the daemon and CLI |
| `/usr/local/bin/pengwm` | CLI symlink to the executable |
| `~/Library/LaunchAgents/com.pengwm.daemon.plist` | Starts the installed daemon now and at login |
| `~/Library/Logs/pengwm.log` | LaunchAgent output and errors |

If `/usr/local/bin` is unwritable, the installer puts the CLI symlink in
`~/.local/bin`. Override the symlink directory with `--prefix DIR` and the
install root with `--home DIR`. A custom root puts the executable in
`DIR/bin` and records `PENGWM_HOME=DIR` in the LaunchAgent so the daemon
resolves the same root.

## What CI produces

The [release workflow](../.github/workflows/release.yml) builds
`pengwm-<tag>-<target>.tar.gz` and a matching `.sha256` file for each target.

| Mac | Release target |
| --- | --- |
| Apple silicon | `aarch64-apple-darwin` |
| Intel | `x86_64-apple-darwin` |

Each archive contains the `pengwm` executable and `LICENSE`. The installer
verifies the SHA-256 checksum when the sidecar is available and warns when
it is missing. A failed code signature check stops installation. A Gatekeeper
rejection prints a warning and can occur with ad-hoc builds.

## Signing modes

| Release signing | Behavior | Accessibility after updates |
| --- | --- | --- |
| Ad hoc (current) | `codesign -s -` | macOS may require a new grant. |
| Developer ID | `codesign --options runtime --timestamp` | A stable signing identity lets macOS preserve the grant. |

The same caveat applies to ad-hoc source builds. When you run a development
build from a terminal, macOS may use the terminal's Accessibility grant.
For a launchd install, grant access to the installed executable itself.
See [ADR-0001](adr/0001-bare-binary-distribution.md) for the signing trade-off
and [Accessibility recovery](troubleshooting.md#pengwm-was-open-before-and-now-wont-open-after-an-update)
for re-grant steps.

## Enabling Developer-ID signing (optional, not currently used)

1. Create a **Developer ID Application** certificate through the Apple
   Developer Program and export it as a `.p12`.
2. Add the three secrets consumed by the release workflow.

   | Secret | Value |
   | --- | --- |
   | `APPLE_CERTIFICATE_P12` | Base64-encoded certificate export |
   | `APPLE_CERTIFICATE_PASSWORD` | Certificate export password |
   | `APPLE_DEVELOPER_IDENTITY` | Signing identity, such as `Developer ID Application: Your Name (TEAMID)` |

3. Tag a release and check the workflow log for `Signing with Developer ID`.
   Notarization would require a separate `notarytool` step and credentials.

## install.sh behavior

Run `./install.sh` from a checkout to install or update to the latest release.
Use `./install.sh --help` for the full usage.

| Option | Effect |
| --- | --- |
| `--version TAG` | Install a specific release. |
| `--home DIR` | Put the executable in `DIR/bin`. |
| `--prefix DIR` | Put the CLI symlink in `DIR`. |
| `--from-source` | Build and install from the checkout with Cargo. |
| `--repo OWNER/REPO` | Download releases from another repository. |
| `--no-agent` | Skip LaunchAgent setup. Start the installed executable manually. |

The installer reports a manually started daemon from another path. It stops
legacy `pengwm-menubar` processes and removes the separate executable and its
symlink. It also removes old `PengWM.app` bundles from `/Applications` and
`~/Applications`. Set `PENGWM_DEV=1` to preserve old bundles when testing.

## No Homebrew

Use the installer for new installations. Existing PengWM binaries in the
Homebrew Cellar can still run. To switch to the current distribution, use
the [installation steps](getting-started.md). See [ADR-0004](adr/0004-homebrew-dropped.md).

## Migrating from the v0.5.x bundle / source builds

Run `./install.sh` to install the supported layout. The CLI symlink now
points into `$PENGWM_HOME/bin`. macOS may ask for a new Accessibility
grant when the executable replaces the bundle. Grant access to the new
binary using the [Accessibility recovery steps](troubleshooting.md#pengwm-was-open-before-and-now-wont-open-after-an-update).

To run a development build directly from a checkout, stop the installed
daemon first and start the checkout binary with `PENGWM_DEV=1`.
