# Linux packaging

## Install

```sh
./packaging/install.sh
```

Installer builds release binaries and installs:

- `/usr/bin/aura-usbd` — per-user daemon
- `/usr/bin/fbox-usb` — CLI
- `/usr/bin/fbox-tray` — Linux system tray and diagnostics window
- `/usr/libexec/fbox-usb-priv` — fixed-operation privileged helper
- `/usr/lib/systemd/user/aura-usbd.service` — user service
- `/usr/lib/systemd/user/fbox-tray.service` — optional tray user service
- `/usr/lib/modules-load.d/vhci-hcd.conf` — loads Linux virtual host controller
- `/usr/lib/udev/rules.d/99-fbox-usb-vhci.rules` — grants `plugdev` access to `attach`/`detach`

## Native packages

Build prerequisites: Rust 1.75+, musl target, `dpkg-deb` for Debian, and
`rpmbuild` for RPM. GTK 3 development headers are needed for tray.

```sh
rustup target add x86_64-unknown-linux-musl
./packaging/build-deb.sh
./packaging/build-rpm.sh
```

Outputs land under ignored `dist/`:

- `fbox-usb_0.1.0_amd64.deb`
- `fbox-usb-0.1.0-1.x86_64.rpm`

Daemon, CLI, and privileged helper are static musl PIE binaries. Tray stays
glibc-linked and uses system GTK/AppIndicator libraries.

## Configure

```sh
mkdir -p ~/.config/fbox-usb
cp /usr/share/fbox-usb/aura-usbd.env.example ~/.config/fbox-usb/aura-usbd.env
chmod 600 ~/.config/fbox-usb/aura-usbd.env
```

Set `FBOX_PASSWORD` in env file. Never place password in command line or committed file.

```sh
systemctl --user daemon-reload
systemctl --user enable --now aura-usbd.service
fbox-usb connect
```

First run: `fbox-usb connect` prompts for the FRITZ!Box host (default
`192.168.178.1`), the user, and the password, then writes them together to the
owner-only credential store. The daemon reads that store, so `FBOX_HOST` in the
env file is optional once a host is stored; the daemon starts without it and
resolves the host lazily on box-facing operations (stored value, then
`FBOX_HOST`, then the `192.168.178.1:49000` default). For scripted refresh, use
`fbox-usb login --user <u> --host <h> --password-stdin`.

Daemon must be running before `fbox-usb login` / `connect`: login is an RPC
operation, not a daemon bootstrap. If daemon is stopped, CLI reports it as
unreachable rather than treating it as failed authentication.

Start tray after daemon (optional):

```sh
systemctl --user enable --now fbox-tray.service
```

Tray build needs GTK 3 and X11/Wayland development headers. Packaged binary
uses system GTK/AppIndicator libraries and never owns AURA session directly.

## Privilege modes

Default `FBOX_ATTACH_MODE=helper` starts `/usr/libexec/fbox-usb-priv` through `pkexec`. Polkit may show authentication prompt. Helper accepts only attach/detach IPC operations; no paths or shell commands.

`FBOX_ATTACH_MODE=direct` writes `vhci_hcd` sysfs attributes directly. Udev rule grants write access to members of `plugdev`; current user must belong to that group. Use one path only—never enable direct mode and helper mode together.

## Device IDs

Daemon selects one generic USB device. Defaults match recorded test setup:

```text
FBOX_DEVICE_INDEX=0
FBOX_BUSID=1-1
FBOX_BUSNUM=1
FBOX_DEVNUM=2
```

Override values when box exposes another device. Daemon must not encode vendor-specific behavior.
