# Linux packaging

## Install

```sh
./packaging/install.sh
```

Installer builds release binaries and installs:

- `/usr/bin/aura-usbd` — per-user daemon
- `/usr/bin/fbox-usb` — CLI
- `/usr/libexec/fbox-usb-priv` — fixed-operation privileged helper
- `/usr/lib/systemd/user/aura-usbd.service` — user service
- `/usr/lib/modules-load.d/vhci-hcd.conf` — loads Linux virtual host controller
- `/usr/lib/udev/rules.d/99-fbox-usb-vhci.rules` — grants `plugdev` access to `attach`/`detach`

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
```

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
