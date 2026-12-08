# PengWM Documentation

[PengWM README](../README.md) · [Changelog](../CHANGELOG.md)

## Use PengWM

| I want to… | Guide |
| --- | --- |
| Install PengWM and try it on two windows | [Getting Started](getting-started.md) |
| Change shortcuts, layouts, workspaces, or window rules | [Configuration](configuration.md) |
| Look up a command or use PengWM in a script | [CLI Commands](commands.md) |
| Fix permissions, window placement, or startup problems | [Troubleshooting](troubleshooting.md) |
| Update or remove PengWM | [Update or uninstall](getting-started.md#update-or-uninstall) |

## Develop and distribute

The `pengwm` executable starts the daemon when run without arguments.
Subcommands send requests to the daemon over a Unix domain socket.

| Component | Description |
|-----------|-------------|
| `pengwm-daemon` | The `pengwm` executable, including the daemon, CLI, and macOS integration |
| `pengwm-core` | Layout engine, shared types, and IPC protocol |

- [Architecture](architecture.md) covers the event flow, workspace model, and macOS integration.
- [Distribution](distribution.md) describes the installer, signing, and release artifacts.
- [Architecture decisions](adr/) and [specifications](specs/) record design decisions and behavior.
