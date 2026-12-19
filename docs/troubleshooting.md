# Troubleshooting

| What you see | Where to start |
| --- | --- |
| PengWM is installed but leaves windows alone | [Check Accessibility and the active desktop](#pengwm-doesnt-manage-any-windows) |
| The menu bar says **PengWM needs Accessibility ⚠** after an update | [Grant access again](#pengwm-was-open-before-and-now-wont-open-after-an-update) |
| The installer reports another running copy | [Check which daemon is running](#two-copies-wont-install--update) |
| Shortcuts do nothing | [Check the keybindings](#keybinds-do-nothing) |
| One app stays floating | [Check the window type and config](#an-apps-windows-never-tile) |
| Firefox or another app stops resizing | [Try a fresh layout](#firefox-or-another-busy-app-stops-responding-to-layout) |
| Windows take time to settle after wake | [Wait for the Accessibility resync](#windows-take-seconds-to-re-tile-after-sleepwake) |
| Workspaces changed after docking or undocking | [Restore the display arrangement](#workspaces-look-wrong-after-dockingundocking) |
| Windows are offscreen after a crash | [Recover hidden windows](#windows-are-stranded-offscreen-daemon-died-mid-hide) |
| PengWM works on only one desktop per display | [Return to the first macOS desktop](#pengwm-doesnt-manage-my-other-desktops) |
| Displays share one set of Spaces | [Enable separate Spaces](#displays-have-separate-spaces-keeps-coming-up) |

If you installed with the default LaunchAgent, check its log for startup errors.

```bash
tail -f ~/Library/Logs/pengwm.log
```

To see window creation, focus changes, keybind matches, and layout decisions,
use the [debug launch steps](getting-started.md#debugging).

## PengWM doesn't manage any windows

1. In **System Settings → Privacy & Security → Accessibility**, enable the
   copy you installed. By default, it is `~/.pengwm/bin/pengwm`. For a
   development build launched from a terminal, macOS may use the terminal's grant.
2. In Mission Control, select the first macOS desktop on the affected
   display. PengWM waits for Accessibility access before starting window
   management and manages the [first desktop of each display](#pengwm-doesnt-manage-my-other-desktops).
3. Run `pengwm state` to see whether the daemon responds. If it does not,
   check the LaunchAgent log above for startup errors.

## PengWM was open before, and now won't open after an update

An update can change the signature macOS associates with the Accessibility
grant. PengWM prompts for access on startup and shows **PengWM needs
Accessibility ⚠** in the menu bar while it waits. An OS upgrade or a macOS
privacy reset can also withdraw access. See [ADR-0001](adr/0001-bare-binary-distribution.md).

1. Open **System Settings → Privacy & Security → Accessibility**.
2. Remove the stale PengWM entry. Add and enable `~/.pengwm/bin/pengwm`,
   or the executable in your [custom install root](distribution.md#the-install-layout).
3. Wait for the workspace list to return. PengWM starts managing windows
   automatically when macOS reports that access has been granted.

## Two copies won't install / update

The installer reports a daemon running from a checkout or another
installation. Stop the manually started daemon with `pengwm quit`, then run
the installer again. The installer replaces and restarts the LaunchAgent
copy and removes old `PengWM.app` bundles. See [installer behavior](distribution.md#installsh-behavior).

For a local development run, stop the installed daemon first and start the
checkout binary with `PENGWM_DEV=1`. For regular updates, use the installed
CLI. See [Update or uninstall](getting-started.md#update-or-uninstall).

If you chose **Skip this version** in the menu bar, the menu hides that
release until a newer one is available. The CLI still offers the update.
The skipped tag is stored in `$PENGWM_HOME/skip-update` (default
`~/.pengwm/skip-update`). Remove that file to show the skipped release in
the menu again.

## Keybinds do nothing

1. Check [Accessibility access](#pengwm-doesnt-manage-any-windows).
2. Try the equivalent [CLI command](commands.md). If the command works,
   check that the shortcut is in your configured bindings.
3. Check the log for configuration errors, verify the
   [action names](configuration.md#actions), and run `pengwm reload-config`.

An invalid config falls back to built-in defaults at startup. If a reload
fails, PengWM keeps the last valid config and logs the error.

## An app's windows never tile

- **Every window from the app floats.** Check `restricted_apps`. Remove
  the app's bundle ID and reload config to allow its regular windows to tile.
- **Only a dialog, picture-in-picture window, or floating panel stays
  out of the layout.** These appear as [popups](configuration.md#popups).
  Sheets and windows with unknown Accessibility subroles stay unmanaged.
- **One regular window floats.** Check for a
  [manual pop-out](commands.md#toggle-pop-out) or a
  [full workspace](configuration.md#workspaces).

If PengWM never sees a window, look for a `WindowCreated` notification in
the debug log.

## Firefox (or another busy app) stops responding to layout

When an app repeatedly declines a resize, PengWM pauses its writes for
15 seconds after three attempts. Finish any active resize or close the
window's modal dialog, then give PengWM time to retry. If it still stays
stuck, change layouts to give it a fresh target.

## Windows take ~seconds to re-tile after sleep/wake

PengWM waits for macOS Accessibility to return windows after wake, with a
20-second deadline. If a tracked window remains stranded afterward, try
[`pengwm reveal-all`](commands.md#reveal-all).

## Workspaces look wrong after docking/undocking

Disconnecting a display moves its workspaces to the primary display.
Connecting a display can make a previously hidden workspace visible there.
Use the [workspace and display commands](commands.md#workspace) to find
your windows. If a stale saved arrangement keeps returning, run
[`pengwm clear-session`](commands.md#clear-session) to use the configured
defaults the next time the daemon starts.

## Windows are stranded offscreen (daemon died mid-hide)

Start PengWM again and run `pengwm reveal-all` to re-tile tracked hidden
windows. With the default `bottom_edge` parking strategy, you can also open
Mission Control and drag the stranded window back from the bottom edge.
See [window settings](configuration.md#windows).

## "PengWM doesn't manage my other desktops"

Switch the affected display back to its first desktop in Mission Control (or
exit macOS native fullscreen on that display). Both non-first desktops and
native fullscreen Spaces put the display in **Space limbo**: PengWM locks its
Desktop-1 workspace there, refuses commands acting on it (optionally flashing
a monochrome `locked` pill on refused workspace switches), keeps tracking
windows in the background, and resumes managing the display on return. Other
displays on their first desktop keep working.
See [Native Spaces](configuration.md#native-spaces).

## "Displays have separate Spaces" keeps coming up

PengWM expects each display to have its own macOS Spaces. Turn on
**Displays have separate Spaces** in **System Settings → Desktop & Dock**,
then log out and back in if macOS asks you to.
