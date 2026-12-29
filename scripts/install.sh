#!/bin/sh
# Installs Loom from a GitHub release.
#
#   curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh
#   curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh -s -- --client
#   curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh -s -- --service
#
# By default it installs `loom-server`, the backend, into ~/.local/bin. With
# --client it installs the desktop client `loom-ui` as well; the client archive
# carries its own `loom-server`, so that is the one that is installed.
#
#   --client            install the desktop client and the server it starts
#   --service           run a worker as a service that starts at boot and
#                       updates itself (Linux with systemd)
#   --tailscale         with --service, reach the worker from your other devices
#                       at a wss:// address on your tailnet
#   --port <n>          the loopback port of that service (default: 8765)
#   --version <tag>     install this release (for example v0.16.0), not the latest
#   --prefix <dir>      install into <dir>/bin (default: ~/.local)
#   --dry-run           print what would happen and change nothing
#   --uninstall         remove the binaries this script installs
#   -h, --help          print this help
#
# Environment: LOOM_VERSION and LOOM_PREFIX stand in for --version and --prefix.
#
# What it does and does not do:
#   - Linux (x86_64, aarch64) and macOS only; any other platform stops with a
#     pointer to the release page. Windows archives are on the release page.
#   - Every download is checked against the release's SHA256SUMS before it is
#     unpacked. A mismatch installs nothing.
#   - It never runs sudo and never edits a shell profile. A prefix it cannot
#     write to is an error; it tells you what to do about PATH instead.
#   - --service installs under ~/.loom, as a systemd user unit with lingering
#     enabled, the same layout the desktop client sets up over SSH.
#   - Re-running it upgrades. --uninstall removes only the binaries; the
#     state a worker keeps (see docs/deployment.md) is left alone.
#
# The whole script is one function that runs on the last line, so a download
# that is cut off part-way through never executes a partial command.

set -eu

REPOSITORY="bearmuckle/loom"

say() {
    printf '%s\n' "$*"
}

fail() {
    printf 'install.sh: error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'USAGE'
Installs Loom from a GitHub release.

  curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh
  ... | sh -s -- --client
  ... | sh -s -- --service

Options:
  --client            install the desktop client (loom-ui) and the server it starts
  --service           run a worker as a service that starts at boot and updates
                      itself (Linux with systemd); with --uninstall, remove it
  --tailscale         with --service, publish the worker at a wss:// address on
                      your tailnet (Tailscale must be installed and signed in)
  --join <url>        with --service and --enroll, join an existing Loom fleet
  --enroll <code>     single-use worker enrollment code minted by a fleet peer
  --port <n>          the loopback port of that service (default: 8765)
  --version <tag>     install this release (for example v0.16.0), not the latest
  --prefix <dir>      install into <dir>/bin (default: ~/.local)
  --dry-run           print what would happen and change nothing
  --uninstall         remove the binaries this script installs
  -h, --help          print this help

By default only loom-server is installed. LOOM_VERSION and LOOM_PREFIX stand in
for --version and --prefix. Downloads are checked against the release's
SHA256SUMS; the script never uses sudo and never edits a shell profile.
USAGE
}

have() {
    command -v "$1" >/dev/null 2>&1
}

# Prints the body of URL on stdout.
fetch() {
    if have curl; then
        curl -fsSL --proto '=https,file' --tlsv1.2 "$1"
    elif have wget; then
        wget -qO- "$1"
    else
        fail "curl or wget is required"
    fi
}

# Saves URL to the file DEST.
download() {
    if have curl; then
        curl -fsSL --proto '=https,file' --tlsv1.2 -o "$2" "$1"
    else
        wget -q -O "$2" "$1"
    fi
}

# The release platform label of this machine, as used in archive names.
detect_platform() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux)
            case "$arch" in
                x86_64 | amd64) echo "linux-x86_64" ;;
                aarch64 | arm64) echo "linux-aarch64" ;;
                *) return 1 ;;
            esac
            ;;
        Darwin)
            case "$arch" in
                arm64 | aarch64) echo "macos-universal" ;;
                *) return 1 ;;
            esac
            ;;
        *) return 1 ;;
    esac
}

# The tag of the newest release, read from the redirect of /releases/latest so
# the GitHub API's rate limit never applies.
latest_tag() {
    if have curl; then
        url="$(curl -fsS --proto '=https' --tlsv1.2 -o /dev/null -w '%{url_effective}' -L \
            "https://github.com/$REPOSITORY/releases/latest")" || return 1
    else
        url="$(wget -q --max-redirect=5 -O /dev/null --server-response \
            "https://github.com/$REPOSITORY/releases/latest" 2>&1 \
            | sed -n 's/^ *Location: //p' | tail -n 1)" || return 1
    fi
    tag="${url##*/}"
    case "$tag" in
        v[0-9]*) echo "$tag" ;;
        *) return 1 ;;
    esac
}

# Prints the SHA-256 of the file named by $1.
sha256_of() {
    if have sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif have shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    else
        fail "sha256sum or shasum is required to verify the download"
    fi
}

# Checks the archive $1, which is the release asset named $2, against the
# SHA256SUMS file $3.
verify() {
    expected="$(awk -v name="$2" '$2 == name || $2 == "*" name { print $1; exit }' "$3")"
    [ -n "$expected" ] || fail "SHA256SUMS has no entry for $2; refusing an unverified download"
    actual="$(sha256_of "$1")"
    [ "$actual" = "$expected" ] || fail "checksum mismatch for $2 (expected $expected, got $actual)"
}

# Where --service keeps the worker, shared with the SSH installer.
service_home() {
    echo "$HOME/.loom"
}

unit_path() {
    echo "$HOME/.config/systemd/user/loom-server.service"
}

# Whether the unit file is one this script (or the SSH installer) wrote. The
# desktop app writes a unit of the same name that keeps its token elsewhere.
own_unit() {
    grep -q '/\.loom/token ' "$(unit_path)" 2>/dev/null
}

healthy() { # port
    if have curl; then
        curl -fsS -o /dev/null "http://127.0.0.1:$1/health" 2>/dev/null
    else
        wget -q -O /dev/null "http://127.0.0.1:$1/health" 2>/dev/null
    fi
}

require_user_systemd() {
    have systemctl || fail "--service needs systemd; start loom-server yourself instead"
    # A shell opened with su or some ssh setups lacks this, although the user
    # manager is running.
    if [ -z "${XDG_RUNTIME_DIR:-}" ] && [ -d "/run/user/$(id -u)" ]; then
        XDG_RUNTIME_DIR="/run/user/$(id -u)"
        export XDG_RUNTIME_DIR
    fi
    systemctl --user show-environment >/dev/null 2>&1 ||
        fail "the systemd user manager is not available; log in as this user directly (for example over ssh) and run this again"
}

# This machine's name on the tailnet. Stops with what to do when Tailscale
# cannot provide one.
tailnet_name() {
    sign_in="sign it in with: sudo tailscale up --operator=\$USER"
    have tailscale ||
        fail "Tailscale is not installed; get it from https://tailscale.com/download and $sign_in"
    status="$(tailscale status --json 2>/dev/null)" || fail "Tailscale is not running; $sign_in"
    printf '%s\n' "$status" | grep -q '"BackendState": *"Running"' ||
        fail "Tailscale is not signed in; $sign_in"
    # The first DNSName in the report is this machine's own.
    name="$(printf '%s\n' "$status" | sed -n 's/.*"DNSName": *"\([A-Za-z0-9.-]*\)\.".*/\1/p' | head -n 1)"
    [ -n "$name" ] || fail "Tailscale reports no name for this machine; enable MagicDNS for your tailnet"
    echo "$name"
}

# Refuses to take over port 443 from something else served on the tailnet.
require_free_https() { # port
    config="$(tailscale serve status --json 2>/dev/null)" || return 0
    case "$config" in
        *':443"'* | *'"443"'*)
            case "$config" in
                *"127.0.0.1:$1\""*) ;;
                *) fail "something else is already served on your tailnet address; see: tailscale serve status" ;;
            esac
            ;;
    esac
}

publish() { # port
    limit=""
    # With HTTPS off for the tailnet, `serve` waits for a person.
    have timeout && limit="timeout 30"
    if ! output="$($limit tailscale serve --bg "$1" </dev/null 2>&1)"; then
        say "$output"
        fail "the worker runs but could not be published. If a link is shown above, open it to enable HTTPS; if access was denied, run: sudo tailscale set --operator=\$USER. Then run this again."
    fi
}

# Installs the verified binary $1 as release $2 and runs it on port $3; with a
# tailnet name in $4, publishes it there; with $5/$6, joins an existing fleet
# before writing and starting the service unit (so the single-use enrollment
# code is never persisted in the unit file).
install_service() {
    home="$(service_home)"
    unit="$(unit_path)"
    (umask 077 && mkdir -p "$home")
    mkdir -p "$home/server/$2" "$(dirname "$unit")"
    cp "$1" "$home/server/$2/.loom-server.new"
    chmod 755 "$home/server/$2/.loom-server.new"
    mv -f "$home/server/$2/.loom-server.new" "$home/server/$2/loom-server"
    if [ ! -s "$home/token" ]; then
        (umask 077 &&
            printf 'loom-%s' "$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')" > "$home/token")
    fi
    if [ -n "$4" ]; then
        address="wss://$4/ws"
    else
        address="ws://127.0.0.1:$3/ws"
    fi
    if [ -n "${5:-}" ]; then
        "$home/server/$2/loom-server" \
            --bind "127.0.0.1:$3" \
            --token-file "$home/token" \
            --persistence "$home/state.db" \
            --join "$5" \
            --enroll "$6" \
            --advertise "$address" \
            --join-only || fail "could not join the fleet at $5"
    fi
    exec_advertise=""
    if [ -n "$4" ]; then
        exec_advertise=" --advertise $address"
    fi
    cat > "$unit" <<UNIT
[Unit]
Description=Loom worker
After=network-online.target

[Service]
ExecStart=%h/.loom/server/$2/loom-server --bind 127.0.0.1:$3 --token-file %h/.loom/token --persistence %h/.loom/state.db$exec_advertise
Restart=on-failure
OOMPolicy=continue

[Install]
WantedBy=default.target
UNIT
    systemctl --user daemon-reload
    systemctl --user enable loom-server.service >/dev/null 2>&1 || fail "could not enable the service"
    systemctl --user restart loom-server.service || fail "could not start the service"
    echo systemd > "$home/supervisor"
    echo "$2" > "$home/current"

    tries=0
    until healthy "$3"; do
        tries=$((tries + 1))
        [ "$tries" -lt "${LOOM_INSTALL_HEALTH_TRIES:-60}" ] ||
            fail "the worker did not start; see: journalctl --user -u loom-server -n 50"
        sleep 1
    done

    user="$(id -un)"
    loginctl enable-linger "$user" >/dev/null 2>&1 || true
    say ""
    if loginctl show-user "$user" -p Linger 2>/dev/null | grep -q '=yes'; then
        say "Loom worker $2 is running. It starts at boot and updates itself."
    else
        say "Loom worker $2 is running, but it will NOT start at boot yet."
        say "Run this once to fix that:"
        say "  sudo loginctl enable-linger $user"
    fi
    if [ -n "$4" ]; then
        publish "$3"
        address="wss://$4/ws"
    else
        address="ws://127.0.0.1:$3/ws"
    fi
    say ""
    if [ -n "$4" ]; then
        say "Connect from any device on your tailnet, in Settings, Workers:"
    else
        say "Connect from this machine, in Settings, Workers:"
    fi
    say "  address: $address"
    # The token goes to a terminal only, never into a log of this run.
    if [ -t 1 ]; then
        say "  token:   $(cat "$home/token")"
    else
        say "  token:   in $home/token"
    fi
    if [ -n "$4" ]; then
        say "  browser: https://bearmuckle.github.io/loom/?remote=$address"
    else
        say ""
        say "The worker listens on this machine only. Run this again with --tailscale"
        say "to reach it from your other devices."
    fi
    say "Remove it with --service --uninstall."
}

uninstall_service() {
    home="$(service_home)"
    unit="$(unit_path)"
    if [ ! -e "$unit" ]; then
        say "no Loom service is installed"
        return 0
    fi
    own_unit || fail "$unit was not installed by this script; remove it from the app that set it up"
    if [ "$1" -eq 1 ]; then
        say "would stop and remove the service and $home/server"
        return 0
    fi
    require_user_systemd
    port="$(sed -n 's/.*--bind 127\.0\.0\.1:\([0-9]*\).*/\1/p' "$unit" | head -n 1)"
    if have tailscale && [ -n "$port" ] &&
        tailscale serve status --json 2>/dev/null | grep -q "127.0.0.1:$port\""; then
        tailscale serve --https=443 off >/dev/null 2>&1 || true
    fi
    systemctl --user disable --now loom-server.service >/dev/null 2>&1 || true
    rm -f "$unit"
    systemctl --user daemon-reload >/dev/null 2>&1 || true
    rm -rf "$home/server" "$home/current" "$home/supervisor"
    say "removed the Loom service; its token and data remain in $home"
}

main() {
    client=0
    service=0
    tailscale=0
    join_url=""
    enroll_code=""
    port=8765
    dry_run=0
    uninstall=0
    version="${LOOM_VERSION:-}"
    prefix="${LOOM_PREFIX:-$HOME/.local}"
    # Tests point this at a local directory of release assets.
    base_url="${LOOM_INSTALL_BASE_URL:-}"

    while [ $# -gt 0 ]; do
        case "$1" in
            --client) client=1 ;;
            --service) service=1 ;;
            --tailscale) tailscale=1 ;;
            --join)
                [ $# -ge 2 ] || fail "--join needs a fleet sponsor URL"
                join_url="$2"
                shift
                ;;
            --join=*) join_url="${1#--join=}" ;;
            --enroll)
                [ $# -ge 2 ] || fail "--enroll needs an enrollment code"
                enroll_code="$2"
                shift
                ;;
            --enroll=*) enroll_code="${1#--enroll=}" ;;
            --port)
                [ $# -ge 2 ] || fail "--port needs a number"
                port="$2"
                shift
                ;;
            --port=*) port="${1#--port=}" ;;
            --dry-run) dry_run=1 ;;
            --uninstall) uninstall=1 ;;
            --version)
                [ $# -ge 2 ] || fail "--version needs a release tag"
                version="$2"
                shift
                ;;
            --version=*) version="${1#--version=}" ;;
            --prefix)
                [ $# -ge 2 ] || fail "--prefix needs a directory"
                prefix="$2"
                shift
                ;;
            --prefix=*) prefix="${1#--prefix=}" ;;
            -h | --help)
                usage
                return 0
                ;;
            *) fail "unknown option '$1' (try --help)" ;;
        esac
        shift
    done

    bin_dir="$prefix/bin"
    case "$port" in
        '' | *[!0-9]*) fail "'$port' is not a port number" ;;
    esac
    if [ "$tailscale" -eq 1 ] && [ "$service" -eq 0 ]; then
        fail "--tailscale goes with --service"
    fi
    if [ -n "$join_url" ] && [ -z "$enroll_code" ]; then
        fail "--join requires --enroll <code>"
    fi
    if [ -n "$enroll_code" ] && [ -z "$join_url" ]; then
        fail "--enroll requires --join <url>"
    fi
    if [ -n "$join_url" ] && [ "$service" -eq 0 ]; then
        fail "--join goes with --service"
    fi
    if [ "$service" -eq 1 ] && [ "$client" -eq 1 ]; then
        fail "--service and --client cannot be combined; the desktop app installs its own worker"
    fi

    if [ "$uninstall" -eq 1 ] && [ "$service" -eq 1 ]; then
        uninstall_service "$dry_run"
        return 0
    fi

    if [ "$uninstall" -eq 1 ]; then
        for name in loom-server loom-ui; do
            if [ -e "$bin_dir/$name" ]; then
                if [ "$dry_run" -eq 1 ]; then
                    say "would remove $bin_dir/$name"
                else
                    rm -f "$bin_dir/$name"
                    say "removed $bin_dir/$name"
                fi
            fi
        done
        return 0
    fi

    platform="$(detect_platform)" ||
        fail "no Loom release is built for $(uname -s) $(uname -m); see https://github.com/$REPOSITORY/releases for the available archives"
    # Releases are built for modern macOS only.
    if [ "$(uname -s)" = Darwin ] && have sw_vers; then
        macos_major="$(sw_vers -productVersion 2>/dev/null | cut -d. -f1)"
        case "$macos_major" in
            '' | *[!0-9]*) ;;
            *)
                [ "$macos_major" -ge 14 ] ||
                    fail "Loom needs macOS 14 or newer; this is macOS $(sw_vers -productVersion)"
                ;;
        esac
    fi

    if [ -z "$version" ]; then
        version="$(latest_tag)" || fail "could not find the latest release; pass --version <tag>"
    fi
    case "$version" in
        v[0-9]*) ;;
        [0-9]*) version="v$version" ;;
        *) fail "'$version' is not a release tag such as v0.16.0" ;;
    esac
    # A tag becomes part of a URL and a file name, so keep it to what a tag is.
    case "$version" in
        *[!A-Za-z0-9._-]*) fail "'$version' is not a release tag such as v0.16.0" ;;
    esac

    if [ "$client" -eq 1 ]; then
        component="loom-ui"
        binaries="loom-ui loom-server"
    else
        component="loom-server"
        binaries="loom-server"
    fi
    asset="$component-$version-$platform.tar.gz"
    if [ -z "$base_url" ]; then
        base_url="https://github.com/$REPOSITORY/releases/download/$version"
    fi

    if [ "$service" -eq 1 ]; then
        case "$platform" in
            linux-*) ;;
            *) fail "--service supports Linux; on macOS use the desktop app to install a worker" ;;
        esac
        say "Installing Loom $version as a service ($platform) in $(service_home)"
    else
        say "Installing Loom $version ($component, $platform) into $bin_dir"
    fi
    if [ "$dry_run" -eq 1 ]; then
        say "would download $base_url/$asset"
        say "would verify it against $base_url/SHA256SUMS"
        if [ "$service" -eq 1 ]; then
            say "would install and start $(unit_path) on 127.0.0.1:$port"
            [ "$tailscale" -eq 0 ] || say "would publish it on your tailnet with tailscale serve"
        else
            for name in $binaries; do
                say "would install $bin_dir/$name"
            done
        fi
        return 0
    fi

    have tar || fail "tar is required"
    if [ "$service" -eq 1 ]; then
        # Checked before anything is downloaded or changed.
        require_user_systemd
        tailnet=""
        if [ "$tailscale" -eq 1 ]; then
            tailnet="$(tailnet_name)"
            require_free_https "$port"
        fi
        if [ -e "$(unit_path)" ]; then
            own_unit ||
                fail "a worker set up by the desktop app already uses $(unit_path); nothing was changed"
        elif healthy "$port"; then
            fail "something already answers on port $port; choose another with --port"
        fi
    else
        mkdir -p "$bin_dir" 2>/dev/null || true
        [ -d "$bin_dir" ] && [ -w "$bin_dir" ] ||
            fail "cannot write to $bin_dir; choose another directory with --prefix (this script never uses sudo)"
    fi

    work="$(mktemp -d "${TMPDIR:-/tmp}/loom-install.XXXXXX")" || fail "could not create a temporary directory"
    trap 'rm -rf "$work"' EXIT INT TERM

    say "Downloading $asset"
    download "$base_url/$asset" "$work/$asset" || fail "could not download $base_url/$asset"
    download "$base_url/SHA256SUMS" "$work/SHA256SUMS" || fail "could not download $base_url/SHA256SUMS"
    verify "$work/$asset" "$asset" "$work/SHA256SUMS"
    say "Checksum verified"

    mkdir "$work/unpacked"
    tar -xzf "$work/$asset" -C "$work/unpacked" || fail "could not unpack $asset"
    for name in $binaries; do
        [ -f "$work/unpacked/$name" ] || fail "$asset does not contain $name"
    done
    if [ "$service" -eq 1 ]; then
        install_service "$work/unpacked/loom-server" "$version" "$port" "$tailnet" "$join_url" "$enroll_code"
        return 0
    fi
    for name in $binaries; do
        chmod 755 "$work/unpacked/$name"
        # Moved into place from the same directory, so a running binary is
        # replaced atomically instead of being overwritten in place.
        cp "$work/unpacked/$name" "$bin_dir/.$name.new"
        mv -f "$bin_dir/.$name.new" "$bin_dir/$name"
        say "Installed $bin_dir/$name"
    done

    case ":$PATH:" in
        *":$bin_dir:"*) ;;
        *)
            say ""
            say "$bin_dir is not on your PATH. Add it, for example:"
            say "  export PATH=\"$bin_dir:\$PATH\""
            ;;
    esac

    say ""
    say "Next steps:"
    say "  loom-server --help           start a worker (see docs/deployment.md)"
    if [ "$client" -eq 1 ]; then
        say "  loom-ui                      open the desktop client"
    else
        say "  Re-run with --service to run a worker that starts at boot."
        say "  Re-run with --client to add the desktop client."
    fi
    say "  Upgrade by running this script again; remove with --uninstall."
}

main "$@"
