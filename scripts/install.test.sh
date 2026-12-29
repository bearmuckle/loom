#!/bin/sh
# Tests scripts/install.sh against a local directory of fake release assets.
#
#   sh scripts/install.test.sh
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
installer="$here/install.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

failures=0
pass() { printf 'ok   %s\n' "$1"; }
flunk() { printf 'FAIL %s\n' "$1"; failures=$((failures + 1)); }
expect() { # description, command...
    description="$1"
    shift
    if "$@"; then pass "$description"; else flunk "$description"; fi
}
refuse() { # description, command...: the command must fail
    description="$1"
    shift
    if "$@" >/dev/null 2>&1; then flunk "$description"; else pass "$description"; fi
}

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64 | Linux-amd64) platform=linux-x86_64 ;;
    Linux-aarch64 | Linux-arm64) platform=linux-aarch64 ;;
    Darwin-arm64) platform=macos-universal ;;
    Darwin-*) echo "skipped: no release platform for this machine"; exit 0 ;;
    *) echo "skipped: no release platform for this machine"; exit 0 ;;
esac

tag=v9.9.9
assets="$work/assets"
mkdir -p "$assets" "$work/server" "$work/client"
printf '#!/bin/sh\necho fake loom-server\n' > "$work/server/loom-server"
printf '#!/bin/sh\necho fake loom-ui\n' > "$work/client/loom-ui"
cp "$work/server/loom-server" "$work/client/loom-server"
tar -czf "$assets/loom-server-$tag-$platform.tar.gz" -C "$work/server" loom-server
tar -czf "$assets/loom-ui-$tag-$platform.tar.gz" -C "$work/client" loom-ui loom-server
(cd "$assets" && if command -v sha256sum >/dev/null 2>&1; then sha256sum -- *; else shasum -a 256 -- *; fi > SHA256SUMS)

run() { # prefix, args...
    prefix="$1"
    shift
    LOOM_INSTALL_BASE_URL="file://$assets" sh "$installer" --prefix "$prefix" --version "$tag" "$@"
}

# A default install puts only the server in place, and it runs.
p1="$work/p1"
run "$p1" >/dev/null 2>&1
expect "installs loom-server by default" test -x "$p1/bin/loom-server"
expect "does not install the client by default" test ! -e "$p1/bin/loom-ui"
expect "the installed server runs" test "$("$p1/bin/loom-server")" = "fake loom-server"
expect "leaves no temporary files in bin" test "$(ls -A "$p1/bin" | wc -l | tr -d ' ')" = 1

# --client adds the app, and a second run upgrades in place.
run "$p1" --client >/dev/null 2>&1
expect "--client installs loom-ui" test -x "$p1/bin/loom-ui"
expect "--client keeps loom-server" test -x "$p1/bin/loom-server"

# A version without the leading v is accepted.
p2="$work/p2"
LOOM_INSTALL_BASE_URL="file://$assets" sh "$installer" --prefix "$p2" --version 9.9.9 >/dev/null 2>&1
expect "accepts a version without the v" test -x "$p2/bin/loom-server"

# --dry-run changes nothing.
p3="$work/p3"
run "$p3" --dry-run >/dev/null 2>&1
expect "--dry-run installs nothing" test ! -e "$p3"

# Uninstall removes the binaries.
run "$p1" --uninstall >/dev/null 2>&1
expect "--uninstall removes loom-server" test ! -e "$p1/bin/loom-server"
expect "--uninstall removes loom-ui" test ! -e "$p1/bin/loom-ui"

# A tampered archive installs nothing.
p4="$work/p4"
tampered="$work/tampered"
cp -R "$assets" "$tampered"
printf 'x' >> "$tampered/loom-server-$tag-$platform.tar.gz"
refuse "refuses a checksum mismatch" \
    env LOOM_INSTALL_BASE_URL="file://$tampered" sh "$installer" --prefix "$p4" --version "$tag"
expect "a mismatch installs nothing" test ! -e "$p4/bin/loom-server"

# An archive with no SHA256SUMS entry is refused.
p5="$work/p5"
nosums="$work/nosums"
cp -R "$assets" "$nosums"
: > "$nosums/SHA256SUMS"
refuse "refuses an archive missing from SHA256SUMS" \
    env LOOM_INSTALL_BASE_URL="file://$nosums" sh "$installer" --prefix "$p5" --version "$tag"
expect "a missing entry installs nothing" test ! -e "$p5/bin/loom-server"

# Bad input is refused before anything is downloaded.
refuse "refuses a version that is not a tag" run "$work/p6" --version "v1/../x"
refuse "refuses an unknown option" run "$work/p6" --nope
refuse "refuses a missing release" \
    env LOOM_INSTALL_BASE_URL="file://$work/none" sh "$installer" --prefix "$work/p6" --version "$tag"

# An unwritable prefix is an error, never a sudo.
if [ "$(id -u)" != 0 ]; then
    ro="$work/ro"
    mkdir -p "$ro/bin"
    chmod 555 "$ro/bin"
    refuse "refuses an unwritable prefix" run "$ro"
    chmod 755 "$ro/bin"
fi

# --service runs the worker as a user service. systemctl, loginctl and the
# health check are faked, so the test never touches this machine's services.
case "$platform" in
linux-*)
    fake="$work/service-bin"
    mkdir -p "$fake"
    real_curl="$(command -v curl)"
    cat > "$fake/systemctl" <<FAKE
#!/bin/sh
echo "\$*" >> "$work/systemctl.log"
case "\$*" in
    *restart*) : > "$work/running" ;;
    *disable*) rm -f "$work/running" ;;
esac
FAKE
    cat > "$fake/loginctl" <<FAKE
#!/bin/sh
echo "\$*" >> "$work/loginctl.log"
case "\$*" in
    show-user*) echo "Linger=\${FAKE_LINGER:-yes}" ;;
esac
FAKE
    cat > "$fake/curl" <<FAKE
#!/bin/sh
case "\$*" in
    */health*) test -e "$work/running" ;;
    *) exec "$real_curl" "\$@" ;;
esac
FAKE
    # A tailscale that is always present and publishes nothing, so a test that
    # does not ask for one can never reach the real Tailscale of the machine it
    # runs on (an uninstall would otherwise stop publishing a real worker).
    cat > "$fake/tailscale" <<FAKE
#!/bin/sh
echo "\$*" >> "$work/tailscale-default.log"
case "\$*" in
    "serve status --json") echo '{}' ;;
esac
FAKE
    chmod +x "$fake/systemctl" "$fake/loginctl" "$fake/curl" "$fake/tailscale"
    service() { # home, args...
        home="$1"
        shift
        HOME="$home" PATH="$fake:$PATH" LOOM_INSTALL_HEALTH_TRIES=2 \
            LOOM_INSTALL_BASE_URL="file://$assets" \
            sh "$installer" --service --version "$tag" "$@"
    }

    h1="$work/h1"
    mkdir -p "$h1"
    output="$(service "$h1" 2>&1)"
    unit="$h1/.config/systemd/user/loom-server.service"
    expect "--service installs into the self-updating layout" test -x "$h1/.loom/server/$tag/loom-server"
    expect "--service writes the unit" grep -q "ExecStart=%h/.loom/server/$tag/loom-server --bind 127.0.0.1:8765" "$unit"
    expect "--service sets OOMPolicy=continue" grep -q "^OOMPolicy=continue$" "$unit"
    expect "--service starts at login-independent boot" grep -q "enable-linger" "$work/loginctl.log"
    expect "--service enables the unit" grep -q -- "--user enable loom-server.service" "$work/systemctl.log"
    expect "--service creates a private token" test "$(ls -l "$h1/.loom/token" | cut -c1-10)" = "-rw-------"
    expect "--service says it starts at boot" sh -c 'case "$1" in *"starts at boot"*) ;; *) exit 1 ;; esac' _ "$output"
    expect "--service keeps the token out of captured output" \
        sh -c 'case "$1" in *"$(cat "$2")"*) exit 1 ;; esac' _ "$output" "$h1/.loom/token"

    # Running it again keeps the token.
    before="$(cat "$h1/.loom/token")"
    service "$h1" --port 9000 >/dev/null 2>&1
    expect "a second run keeps the token" test "$(cat "$h1/.loom/token")" = "$before"
    expect "--port changes the unit" grep -q "127.0.0.1:9000" "$unit"

    output="$(FAKE_LINGER=no service "$h1" 2>&1)"
    expect "says so when it cannot start at boot" \
        sh -c 'case "$1" in *"will NOT start at boot"*"sudo loginctl enable-linger"*) ;; *) exit 1 ;; esac' _ "$output"

    service "$h1" --uninstall >/dev/null 2>&1
    expect "--service --uninstall removes the unit" test ! -e "$unit"
    expect "--service --uninstall keeps the token" test -s "$h1/.loom/token"
    expect "--service --uninstall never unpublishes what is not published" \
        sh -c '! grep -q "off" "$1"' _ "$work/tailscale-default.log"

    # The desktop app's unit is left alone.
    h2="$work/h2"
    mkdir -p "$h2/.config/systemd/user"
    other="$h2/.config/systemd/user/loom-server.service"
    echo "ExecStart=/x/loom-server --token-file /x/local-worker/token" > "$other"
    refuse "refuses to replace the desktop app's worker" service "$h2"
    refuse "refuses to uninstall the desktop app's worker" service "$h2" --uninstall
    expect "the desktop app's unit is unchanged" grep -q local-worker "$other"

    # Something else on the port.
    : > "$work/running"
    h3="$work/h3"
    mkdir -p "$h3"
    refuse "refuses a port that is already answering" service "$h3"
    expect "a refused port installs nothing" test ! -e "$h3/.loom"
    refuse "refuses --service with --client" service "$h3" --client
    refuse "refuses a port that is not a number" service "$h3" --port abc

    # --tailscale publishes the worker and prints its wss:// address.
    rm -f "$work/running"
    cat > "$fake/tailscale" <<FAKE
#!/bin/sh
echo "\$*" >> "$work/tailscale.log"
case "\$*" in
    "status --json")
        printf '{\n  "BackendState": "%s",\n  "Self": {\n    "DNSName": "box.tail1234.ts.net.",\n  },\n  "Peer": {"x": {\n    "DNSName": "other.tail1234.ts.net.",\n  }}\n}\n' "\${FAKE_STATE:-Running}" ;;
    "serve status --json") echo "\${FAKE_SERVE:-{}}" ;;
    "serve --bg "*) [ -z "\${FAKE_DENY:-}" ] || { echo "Access denied"; exit 1; } ;;
esac
FAKE
    chmod +x "$fake/tailscale"
    h4="$work/h4"
    mkdir -p "$h4"
    output="$(service "$h4" --tailscale 2>&1)"
    expect "--tailscale publishes the worker" grep -q "^serve --bg 8765$" "$work/tailscale.log"
    expect "--tailscale prints this machine's wss address" \
        sh -c 'case "$1" in *"address: wss://box.tail1234.ts.net/ws"*) ;; *) exit 1 ;; esac' _ "$output"
    FAKE_SERVE='{"Web":{"box:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8765"}}}}}' \
        service "$h4" --uninstall >/dev/null 2>&1
    expect "--uninstall stops publishing it" grep -q "^serve --https=443 off$" "$work/tailscale.log"

    h5="$work/h5"
    mkdir -p "$h5"
    rm -f "$work/running"
    export FAKE_STATE=NeedsLogin
    refuse "refuses a Tailscale that is not signed in" service "$h5" --tailscale
    unset FAKE_STATE
    export FAKE_SERVE='{"Web":{"box:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3000"}}}}}'
    refuse "refuses to take over a used tailnet address" service "$h5" --tailscale
    unset FAKE_SERVE
    expect "a refused publish installs nothing" test ! -e "$h5/.loom"
    export FAKE_DENY=1
    output="$(service "$h5" --tailscale 2>&1 || true)"
    unset FAKE_DENY
    expect "a denied publish says how to allow it" \
        sh -c 'case "$1" in *"tailscale set --operator"*) ;; *) exit 1 ;; esac' _ "$output"
    refuse "refuses --tailscale without --service" run "$work/p8" --tailscale
    refuse "refuses --join without --enroll" service "$h5" --join wss://sponsor.ts.net/ws
    refuse "refuses --enroll without --join" service "$h5" --enroll loom_join_abc
    refuse "refuses --join without --service" run "$work/p8" --join wss://sponsor.ts.net/ws --enroll loom_join_abc
    h6="$work/h6"
    mkdir -p "$h6"
    rm -f "$work/running"
    expect "joins fleet during --service --tailscale --join --enroll" \
        service "$h6" --tailscale --join wss://sponsor.ts.net/ws --enroll loom_join_secret123
    expect "enrollment code is never written into the systemd unit" \
        sh -c '! grep -q "loom_join_secret123" "$1"' _ "$h6/.config/systemd/user/loom-server.service"
    expect "systemd unit advertises the tailnet address" \
        grep -q -- "--advertise wss://box.tail1234.ts.net/ws" "$h6/.config/systemd/user/loom-server.service"
    ;;
esac

# An unsupported platform stops with a pointer to the release page.
fakebin="$work/fakebin"
mkdir -p "$fakebin"
printf '#!/bin/sh\necho Plan9\n' > "$fakebin/uname"
chmod +x "$fakebin/uname"
if [ "$(PATH="$fakebin:$PATH" uname -s)" = Plan9 ]; then
    message="$(PATH="$fakebin:$PATH" sh "$installer" --prefix "$work/p7" --version "$tag" 2>&1 || true)"
    case "$message" in
        *"no Loom release is built for Plan9"*"releases"*) pass "names the release page on an unsupported platform" ;;
        *) flunk "names the release page on an unsupported platform: $message" ;;
    esac
else
    # A shell with a built-in uname (BusyBox) ignores the stand-in.
    echo "skip names the release page on an unsupported platform"
fi

# The script is one function that runs on the last line, so a truncated
# download defines nothing it could execute.
last="$(tail -n 1 "$installer")"
expect "runs main only on the last line" test "$last" = 'main "$@"'
expect "parses as POSIX sh" sh -n "$installer"

if [ "$failures" -ne 0 ]; then
    printf '%s test(s) failed\n' "$failures"
    exit 1
fi
printf 'all install tests passed\n'
