Name:           fbox-usb
Version:        0.1.0
Release:        1%{?dist}
Summary:        FBox Remote USB client for Linux
License:        MIT or Apache-2.0
URL:            https://github.com/your-org/fbox-usb
BuildArch:      x86_64
Source0:        %{name}-%{version}.tar.gz

Requires:       gtk3
Requires:       libappindicator
Recommends:     udev
Recommends:     kmod

%description
Exports generic USB devices attached to a FRITZ!Box through USB/IP and
vhci_hcd. Includes owner-only daemon, CLI, system tray, and fixed-operation
privileged helper.

%prep
%setup -q

%build
cargo build --release --workspace
cargo build --release --target x86_64-unknown-linux-musl \
  -p aura-usbd -p fbox-usb -p host-export

%install
install -D -m755 target/x86_64-unknown-linux-musl/release/aura-usbd %{buildroot}/usr/bin/aura-usbd
install -D -m755 target/x86_64-unknown-linux-musl/release/fbox-usb %{buildroot}/usr/bin/fbox-usb
install -D -m755 target/x86_64-unknown-linux-musl/release/fbox-usb-priv %{buildroot}/usr/libexec/fbox-usb-priv
install -D -m755 target/release/fbox-tray %{buildroot}/usr/bin/fbox-tray
install -D -m644 packaging/aura-usbd.service %{buildroot}/usr/lib/systemd/user/aura-usbd.service
install -D -m644 packaging/fbox-tray.service %{buildroot}/usr/lib/systemd/user/fbox-tray.service
install -D -m644 packaging/vhci-hcd.conf %{buildroot}/usr/lib/modules-load.d/vhci-hcd.conf
install -D -m644 packaging/99-fbox-usb-vhci.rules %{buildroot}/usr/lib/udev/rules.d/99-fbox-usb-vhci.rules
install -D -m644 packaging/fbox-tray.desktop %{buildroot}/usr/share/applications/fbox-tray.desktop
install -D -m644 .env.example %{buildroot}/usr/share/fbox-usb/aura-usbd.env.example

%post
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload-rules || :
fi
if command -v modprobe >/dev/null 2>&1; then
  modprobe vhci_hcd || :
fi

%files
%defattr(-,root,root,-)
%attr(0755,root,root) /usr/bin/aura-usbd
%attr(0755,root,root) /usr/bin/fbox-usb
%attr(0755,root,root) /usr/bin/fbox-tray
%attr(0755,root,root) /usr/libexec/fbox-usb-priv
%attr(0644,root,root) /usr/lib/systemd/user/aura-usbd.service
%attr(0644,root,root) /usr/lib/systemd/user/fbox-tray.service
%attr(0644,root,root) /usr/lib/modules-load.d/vhci-hcd.conf
%attr(0644,root,root) /usr/lib/udev/rules.d/99-fbox-usb-vhci.rules
%attr(0644,root,root) /usr/share/applications/fbox-tray.desktop
%attr(0644,root,root) /usr/share/fbox-usb/aura-usbd.env.example

%changelog
* Tue Dec 08 2026 fbox-usb maintainers <root@localhost> - 0.1.0-1
- Initial Linux FBox Remote USB client package.
