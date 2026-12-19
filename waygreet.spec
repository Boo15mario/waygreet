Name:           waygreet
Version:        0.1.0
Release:        2%{?dist}
Summary:        Accessibility-first Wayland GTK greeter for greetd

License:        MIT
URL:            https://github.com/Boo15mario/waygreet
Source0:        %{name}-%{version}.tar.gz
# cargo vendor output (crates.io dependency closure). The COPR
# builders have no network access, so the build runs fully offline
# against this vendor tree; see the .cargo config written in %%prep.
Source1:        %{name}-%{version}-vendor.tar.xz

ExclusiveArch:  %{rust_arches}

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  pkg-config
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(libadwaita-1)
BuildRequires:  pkgconfig(gtk4-layer-shell-0)

Requires:       greetd
Requires:       cage
Requires:       orca

%description
Waygreet is an accessibility-first Wayland greeter for greetd,
written in Rust with GTK4 and Relm4. It runs inside cage, starts
the Orca screen reader and PipeWire audio by default, discovers
Wayland and X11 sessions automatically, and offers high-contrast
theming and font scaling. All of its UI elements carry accessible
names, and Orca is started as a subprocess of the greeter so it
inherits the correct session environment.

This package installs the waygreet binary, its default stylesheets
and example configurations under /usr/share/waygreet, and the
waygreet-orca systemd user unit. The greetd configuration that
launches it (and the /etc/greetd/waygreet.toml settings file) is
provided by the access-os-config package in Access OS; the example
files shipped here show the expected contents.

This package is built for Access OS, a Fedora Remix. It is not
provided or supported by the Fedora Project.

%prep
%autosetup -n %{name}-%{version}
# Vendored crates for the offline COPR build.
mkdir -p .cargo
tar -xJf %{SOURCE1} -C .cargo --strip-components=1 || tar -xJf %{SOURCE1}
cat > .cargo/config.toml <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"
[source.vendored-sources]
directory = ".cargo/vendor"
EOF

%build
export CARGO_HOME=$PWD/.cargo-home
cargo build --release --locked --offline

%install
install -d %{buildroot}%{_bindir}
install -p -m 0755 target/release/waygreet %{buildroot}%{_bindir}/waygreet
install -d %{buildroot}%{_datadir}/waygreet
install -p -m 0644 data/waygreet.css data/waygreet-high-contrast.css \
    %{buildroot}%{_datadir}/waygreet/
install -p -m 0644 data/waygreet.toml.example \
    contrib/greetd-config.toml.example \
    %{buildroot}%{_datadir}/waygreet/
install -d %{buildroot}%{_userunitdir}
install -p -m 0644 systemd/waygreet-orca.service \
    %{buildroot}%{_userunitdir}/

%files
%license LICENSE
%doc README.md
%{_bindir}/waygreet
%{_datadir}/waygreet/
%{_userunitdir}/waygreet-orca.service

%changelog
* Fri Dec 18 2026 Alek Don Balaberda <alek@boo15mario.com> - 0.1.0-2
- Security fixes from the Hermes review (2026-12-18): redact passwords
  from Debug output of credential-bearing messages; proper greetd
  conversation state machine (CreateSession once, per-type prompt
  responses, CancelSession on abandon); clear the password from the
  login form on submit; exit the greeter after StartSession succeeds;
  never fall back to DemoAuthenticator when greetd is unreachable
  (error state, login disabled, bounded reconnect retries); scope
  accessibility process checks to the greeter's own UID.
* Fri Dec 18 2026 Alek Don Balaberda <alek@boo15mario.com> - 0.1.0-1
- Initial package of waygreet 0.1.0 for the Access OS COPR:
  greetd greeter binary, default stylesheets and example configs
  under /usr/share/waygreet, and the waygreet-orca systemd user
  unit. Crates.io dependencies are vendored (Source1) because the
  COPR builders have no network access.
