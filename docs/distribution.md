# Distribution (single bare binary + LaunchAgent)

Prebuilt, checksummed artifacts: a **flat binary tarball** (primary — a
single `pengwm` executable installed to `~/.pengwm/bin`, `pengwm` CLI
symlink on PATH, launchd LaunchAgent runs the daemon and in-process menubar
at login, per [ADR-0011](adr/0011-single-process-menubar-and-pills.md)). No App
Store, no auto-updater, no `.app` bundle, no Homebrew (ADR-0004).

> **Why no bundle:** the project is certificate-less, and under ad-hoc
> signing a bundle buys nothing — TCC's designated requirement for an
> ad-hoc signature can degrade to a per-build cdhash, so an update may
> require a new Accessibility grant. ADR-0001
> (`docs/adr/0001-bare-binary-distribution.md`) records the full reasoning
> and this possibility. A Developer ID certificate would provide a stable
> signing identity and can preserve grants across updates
> and re-enable notarization; the signing checklist below is ready if that
> decision is ever revisited.

Source builds (`--from-source`, developers only) are ad-hoc signed the same
way: macOS may require a new grant after a rebuild. Running a dev build from a terminal
does not re-prompt because TCC attributes terminal-launched binaries to the
terminal app — don't use that to predict launchd behavior, where the daemon
stands alone. Dev checkouts run outside the blessed install root and must
opt in with `PENGWM_DEV=1`.

## The install layout

```
$PENGWM_HOME/bin/pengwm           # daemon + CLI + in-process menubar/pills
                                  # (PENGWM_HOME default ~/.pengwm)
$PREFIX/pengwm -> $PENGWM_HOME/bin/pengwm       # CLI symlink
                                                # (default $PREFIX /usr/local/bin,
                                                #  falls back to ~/.local/bin)
~/Library/LaunchAgents/com.pengwm.daemon.plist  # ProgramArguments = $BIN_DIR/pengwm
~/Library/Logs/pengwm.log                       # agent stdout/stderr
```

`PENGWM_HOME` is the one layout seam: `install.sh --home DIR` installs to
`DIR/bin` and persists `PENGWM_HOME=DIR` in the LaunchAgent's
`EnvironmentVariables` so the daemon's one-copy policy (`location.rs`)
resolves the same root. Pre-existing Homebrew Cellar pengwm copies remain
accepted by the policy (grandfathered from the dropped brew path), but
they can no longer be *installed* — see ADR-0004.

## What CI produces

On every `v*` tag, `.github/workflows/release.yml` builds `pengwm` for each
architecture and uploads, per arch:

```
pengwm-<tag>-<target>.tar.gz      (+ .sha256)   # the one install artifact
```

`<target>` is `aarch64-apple-darwin` or `x86_64-apple-darwin`. The tarball
contains the single `pengwm` binary + `LICENSE` at its root (ADR-0011).
`install.sh` verifies the sidecar, `codesign --verify`s `pengwm` (hard fail),
and soft-warns when `spctl` rejects the build (the expected ad-hoc case).

## Signing modes

| Secrets configured | `codesign` behavior | User experience |
|---|---|---|
| `APPLE_CERTIFICATE_P12` + `APPLE_DEVELOPER_IDENTITY` | Developer ID, `--options runtime --timestamp` | Stable identity, grant survives updates. |
| none | ad-hoc (`codesign -s -`) | Installs and runs; macOS may require a new Accessibility grant after an update. |

No special entitlements are needed for AX/CGEventTap — those are TCC grants
in System Settings, not entitlements. (The old `packaging/entitlements.plist`
was deleted with the bundle; hardened-runtime signing can re-add minimal
entitlements if a Developer ID is ever configured.)

## Enabling Developer-ID signing (optional, not currently used)

1. Apple Developer Program ($99/yr). Create a **Developer ID Application**
   certificate, export the `.p12`.
2. Add repo/actions secrets:
   - `APPLE_CERTIFICATE_P12` — base64 of the `.p12`
     (`base64 -i cert.p12 | pbcopy`)
   - `APPLE_CERTIFICATE_PASSWORD` — `.p12` export password
   - `APPLE_DEVELOPER_IDENTITY` — e.g. `Developer ID Application: Your Name (TEAMID)`
   - `APPLE_TEAM_ID`
3. Tag a release and check the workflow log for `Signing with Developer ID`.
   Notarization (optional, needs the API-key secrets + a zip artifact) was
   removed from the workflow with the bundle; re-add `xcrun notarytool`
   steps if Gatekeeper prompting matters.

## install.sh behavior

```
./install.sh                    # latest release → $PENGWM_HOME/bin (+ CLI symlink + agent)
./install.sh --version v0.6.0   # pinned version
./install.sh --home DIR         # install root override (binary in DIR/bin)
./install.sh --prefix DIR       # where the CLI symlink goes
./install.sh --from-source      # (developers) cargo build → install from target/release
./install.sh --repo OWNER/REPO  # fork testing
```

At install time it also:
- **Retires legacy `pengwm-menubar` copies (ADR-0011):** stops any running
  `pengwm-menubar` process and removes `$PENGWM_HOME/bin/pengwm-menubar` and
  `$PREFIX/pengwm-menubar` so upgrades from two-binary releases leave no orphan.
- **Retires the old v0.5.x `.app` layout:** any `/Applications/PengWM.app` or
  `~/Applications/PengWM.app` is booted out and removed (skipped under
  `PENGWM_DEV=1`), and reports a daemon running from a non-target path
  (typically started by hand or an IDE from a checkout). `PENGWM_DEV=1`
  suppresses checkout warnings for developer rebuilds.

Support-burden note: migrating from the bundle layout may require an
Accessibility re-grant (the TCC entry is bound per layout: bundle id vs
binary path), as can a signing-identity change.

## No Homebrew

Homebrew distribution was dropped on 2026-10-13 (ADR-0004): the tap and
its bump automation are gone, and installs go through the curl one-liner
or a checkout's `./install.sh`, with `pengwm update` (or re-running the
installer) keeping an installed copy current. The tombstoned cask in the
tap repo will simply never resolve again; pre-existing Cellar installs
stay runnable and updatable in place via `pengwm update`.

## Migrating from the v0.5.x bundle / source builds

`cargo build` users and bundle installs just re-run `./install.sh`. The
`pengwm` CLI path (`$PREFIX/pengwm`) stays a symlink — it now points into
`$PENGWM_HOME/bin` — and the signing mode is unchanged (ad-hoc). macOS may
require an Accessibility re-grant for the migration or a future update
(System Settings → Accessibility → add `~/.pengwm/bin/pengwm`); the daemon
checks permission at startup and prompts if it is missing.
