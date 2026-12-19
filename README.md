# fbox-remote-usb-client

**An unofficial Linux client for FRITZ!Box USB Remote Connection (FRITZ!Box USB-Fernanschluss)**

Expose a USB device connected to a FRITZ!Box (**USB-Fernanschluss** / USB Remote Connection) as a standard local USB device so Linux kernel drivers can use it directly via `vhci_hcd`, `lsusb`, `dmesg`, and `udev`.

> **Disclaimer:** Independent community project; **not affiliated with, endorsed by, or supported by FRITZ! GmbH** (formerly AVM GmbH). *FRITZ!* and *FRITZ!Box* are registered trademarks of FRITZ! GmbH.

---

## Features

- **Device-agnostic:** Works with USB devices exposed by FRITZ!Box (printers, scanners, storage, dongles, etc.).
- **Native Linux integration:** Bridges AURA to `vhci_hcd` so devices behave like local hardware.
- **Least-privilege attach modes:** `pkexec`-backed helper (`helper`, default) or `plugdev` + `udev` (`direct`).
- **Hardened credential handling:** Owner-only (`0600`) credential store; no passwords required in CLI flags, env vars, or git.
- **User-level services:** `aura-usbd` and optional `fbox-tray` run as `systemd --user` units—no root daemon.
- **CLI + Desktop tray:** `fbox-usb` for scripts/SSH; `fbox-tray` for status and diagnostics ([see screenshots](#screenshots)).
- **Packaging & linkage:** Static `musl` daemon/CLI/helper binaries (where built with the `musl` target), system GTK tray, and `.deb`/`.rpm` packaging.

---

## Screenshots

1. **Sign in to FRITZ!Box**

   ![Sign in to FRITZ!Box dialog](docs/assets/fbox-login.png)

2. **Discovered device ready to attach**

   ![Device listed as Closed before attach](docs/assets/fbox-connect.png)

3. **Attached and visible to Linux**

   ![CanoScan attached with lsusb output](docs/assets/fbox-connected.png)

---

## Architecture

### Data Flow

```text
FRITZ!Box (AURA / UPnP)
       │
       ▼
aura-usbd ◄── JSON-RPC (Unix socket) ──► fbox-usb (CLI) / fbox-tray (GUI)
       │
       ▼
host-export (vhci_hcd) ──► fbox-usb-priv (sysfs IPC)
       │
       ▼
Linux kernel ─► udev / lsusb ─► OS driver
```

### Runtime Components

| Binary | Role | Linkage |
| :--- | :--- | :--- |
| `aura-usbd` | Per-user daemon; speaks AURA to FRITZ!Box and exports USB/IP to `vhci_hcd` | Static `musl` |
| `fbox-usb` | CLI client talking to `aura-usbd` over JSON-RPC | Static `musl` |
| `fbox-usb-priv` | Privileged helper; narrow IPC surface for sysfs `attach`/`detach` | Static `musl` |
| `fbox-tray` | System tray (AppIndicator) + diagnostics UI | `glibc` + system GTK |

### Workspace Layout

```text
fbox-usb/
├── crates/
│   ├── aura-proto/      # Remote USB wire protocol (port 2066), HTTP Digest auth, mock box
│   ├── usbip/           # USB/IP framing & URB UNLINK cancellation rules
│   ├── aura-core/       # Box/device state machines & recovery coordinator
│   ├── host-export/     # Linux vhci_hcd attachment via privileged-helper IPC
│   ├── aura-usbd/       # Remote USB client daemon + JSON-RPC server
│   ├── fbox-usb/        # CLI client
│   └── fbox-tray/       # System tray & diagnostics window
├── packaging/           # install.sh, build-deb.sh, build-rpm.sh, systemd & udev assets
└── dist/                # Build artifacts (gitignored)
```

---

## CLI Reference

`aura-usbd` must already be running; subcommands communicate over JSON-RPC at `$XDG_RUNTIME_DIR/fbox-usb/sock` rather than auto-spawning the daemon.

| Command | Purpose |
| :--- | :--- |
| `connect` | Interactive first-run login and device attach |
| `login` | Store host, user, and password in the credential store |
| `logout` | Remove stored credentials |
| `up` | Attach the configured device |
| `down` | Detach the device |
| `status` | Show daemon and device state |
| `devices` | List USB devices reported by the FRITZ!Box |
| `help` | Print command help |

---

## Building from Source

### Prerequisites

- Rust `1.75+`
- `musl` target (for static builds): `rustup target add x86_64-unknown-linux-musl`
- GTK 3 headers (for `fbox-tray`): `libgtk-3-dev` (Debian/Ubuntu) or `gtk3-devel` (Fedora/RHEL)
- `dpkg-deb` / `rpmbuild` (for native package scripts)

### Build & Package

```bash
# Workspace build
cargo build --release --workspace

# Optional: static musl build for daemon/CLI/helper (adjust package flags as needed)
cargo build --release --target x86_64-unknown-linux-musl -p aura-usbd -p fbox-usb

# Native packages
./packaging/build-deb.sh
./packaging/build-rpm.sh
```

---

## Development & Testing

```bash
# Unit & integration tests (uses mock FRITZ!Box)
cargo test --workspace

# Hardware-in-the-loop tests (requires a real FRITZ!Box)
cargo test --workspace --features aura-proto/hardware
```

Design boundaries to keep intact:

- `aura-proto` and `aura-core` stay free of host/OS side effects so state machines remain testable.
- `host-export` / `fbox-usb-priv` stays a minimal privileged boundary.
- `fbox-usb` and `fbox-tray` remain thin RPC clients.

---

## License

Apache-2.0