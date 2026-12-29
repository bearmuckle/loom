use std::{cell::RefCell, collections::BTreeMap, fs, io::Write, process::Command, sync::Mutex};

use super::*;
use crate::worker::{ReleaseAsset, ReleaseInfo, asset_name, sha256_hex};

/// Serializes the tests that change `LOOM_SSH_BINARY`.
static SSH_BINARY_LOCK: Mutex<()> = Mutex::new(());

fn target() -> SshTarget {
    SshTarget::parse("ssh://dev@box.example:2222").unwrap()
}

#[test]
fn parses_ssh_urls_and_bare_destinations() {
    let parsed = target();
    assert_eq!(parsed.destination, "dev@box.example");
    assert_eq!(parsed.port, Some(2222));
    assert_eq!(parsed.remote_port, DEFAULT_REMOTE_PORT);
    assert_eq!(parsed.display(), "ssh://dev@box.example:2222");

    let bare = SshTarget::parse(" build-box ").unwrap();
    assert_eq!(bare.destination, "build-box");
    assert_eq!(bare.port, None);
    assert_eq!(bare.display(), "ssh://build-box");
    assert_eq!(SshTarget::parse("ssh://u@h/").unwrap().destination, "u@h");
}

#[test]
fn rejects_destinations_that_could_inject_options_or_arguments() {
    for bad in [
        "",
        "-oProxyCommand=evil",
        "host name",
        "host;rm",
        "host$(x)",
        "ssh://",
        "ssh://host:notaport",
        "ssh://host:99999",
    ] {
        assert!(SshTarget::parse(bad).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn builds_base_arguments_from_the_target() {
    let mut target = target();
    target.identity_file = Some("/keys/id".into());
    target.jump_host = Some("jump".to_owned());
    let args = target.base_args().join(" ");
    assert!(args.contains("BatchMode=yes"));
    assert!(args.contains("-p 2222"));
    assert!(args.contains("-i /keys/id"));
    assert!(args.contains("-J jump"));
}

#[test]
fn quotes_for_a_posix_shell() {
    assert_eq!(shell_quote("a b"), "'a b'");
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
}

#[test]
fn maps_uname_output_to_release_platforms() {
    assert_eq!(parse_uname("Linux x86_64\n").unwrap(), "linux-x86_64");
    assert_eq!(parse_uname("Linux aarch64").unwrap(), "linux-aarch64");
    assert_eq!(parse_uname("Darwin arm64").unwrap(), "macos-universal");
    assert!(
        parse_uname("Darwin x86_64").is_err(),
        "no Intel Mac release"
    );
    assert_eq!(
        parse_uname("FreeBSD amd64").unwrap_err().code,
        ErrorCode::UnsupportedCapability
    );
    assert_eq!(
        parse_uname("Linux riscv64").unwrap_err().code,
        ErrorCode::UnsupportedCapability
    );
}

#[test]
fn failures_say_how_to_fix_the_common_causes() {
    let target = target();
    let run = |stderr: &str| {
        failure(
            "Probing the host",
            &target,
            &SshOutput {
                success: false,
                stdout: String::new(),
                stderr: stderr.to_owned(),
            },
        )
        .message
    };
    assert!(run("Host key verification failed.").contains("Run `ssh dev@box.example` once"));
    assert!(run("Permission denied (publickey).").contains("ssh-agent"));
    assert!(run("ssh: Could not resolve hostname x").contains("not reachable"));
    let plain = run("boom");
    assert!(plain.contains("failed: boom"), "{plain}");
    let empty = failure("Step", &target, &SshOutput::default()).message;
    assert!(empty.starts_with("Step on dev@box.example failed"));
}

#[test]
fn the_generated_scripts_are_valid_shell() {
    for script in [
        start_script("v1.2.3", 8765, "wss://box.tail1234.ts.net/ws"),
        install_script("v1.2.3"),
        install_check_script("v1.2.3"),
        wait_healthy_script(8765),
        remove_script(false),
        remove_script(true),
        TOKEN_SCRIPT.to_owned(),
    ] {
        let mut child = Command::new("sh")
            .arg("-n")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{script}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn the_remove_script_only_disables_this_homes_unit() {
    let script = remove_script(false);
    assert!(script.contains("LOOM_NO_SYSTEMD"), "{script}");
    assert!(script.contains("FragmentPath"), "{script}");
    assert!(
        script.contains("if [ \"$loaded\" = \"$unit\" ]"),
        "{script}"
    );
}

#[test]
fn the_systemd_unit_names_the_installed_binary_and_port() {
    let script = start_script("v1.2.3", 9100, "wss://box.tail1234.ts.net/ws");
    assert!(script.contains("ExecStart=%h/.loom/server/v1.2.3/loom-server --bind 127.0.0.1:9100"));
    assert!(script.contains("--token-file %h/.loom/token"));
    assert!(script.contains("--advertise wss://box.tail1234.ts.net/ws"));
    assert!(script.contains("OOMPolicy=continue"));
}

#[test]
fn every_step_has_a_label() {
    for step in [
        ProvisionStep::Probe,
        ProvisionStep::Tailscale,
        ProvisionStep::Download,
        ProvisionStep::Upload,
        ProvisionStep::Token,
        ProvisionStep::Start,
        ProvisionStep::Health,
        ProvisionStep::Expose,
    ] {
        assert!(!step.label().is_empty());
    }
}

/// A scratch directory removed when it goes out of scope.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("loom-ssh-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs the "remote" command on this machine with a private `HOME`.
struct LocalRunner {
    home: std::path::PathBuf,
}

impl SshRunner for LocalRunner {
    fn run(&self, _: &SshTarget, command: &str, stdin: &[u8]) -> Result<SshOutput> {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(command)
            .env("HOME", &self.home)
            .env("LOOM_NO_SYSTEMD", "1")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.home.join("bin").display(),
                    env::var("PATH").unwrap_or_default()
                ),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let output = child.wait_with_output().unwrap();
        Ok(SshOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// A release with one archive for the host platform.
struct OneRelease {
    release: ReleaseInfo,
    files: BTreeMap<String, Vec<u8>>,
    downloads: RefCell<usize>,
}

impl ReleaseSource for OneRelease {
    fn release(&self, _: Option<&str>) -> Result<Option<ReleaseInfo>> {
        Ok(Some(self.release.clone()))
    }

    fn download(&self, url: &str) -> Result<Vec<u8>> {
        *self.downloads.borrow_mut() += 1;
        Ok(self.files[url].clone())
    }
}

/// A `loom-server` stand-in that answers `GET /health` on the `--bind` port.
const FAKE_SERVER: &[u8] = b"#!/bin/sh\n\
    printf '%s\\n' \"$*\" > \"$HOME/.loom/started-args\"\n\
    dir=\"$(dirname \"$0\")/www\"\n\
    mkdir -p \"$dir\"\n\
    : > \"$dir/health\"\n\
    port=\"${2##*:}\"\n\
    exec python3 -m http.server \"$port\" --bind 127.0.0.1 --directory \"$dir\"\n";

fn release_for(platform: &str) -> OneRelease {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(FAKE_SERVER.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "loom-server", FAKE_SERVER)
        .unwrap();
    let archive = builder.into_inner().unwrap().finish().unwrap();
    let (name, _) = asset_name("v9.9.9", platform);
    let sums = format!("{}  {name}\n", sha256_hex(&archive));
    let mut files = BTreeMap::new();
    files.insert("fixture://archive".to_owned(), archive);
    files.insert("fixture://sums".to_owned(), sums.into_bytes());
    OneRelease {
        release: ReleaseInfo {
            tag_name: "v9.9.9".to_owned(),
            assets: vec![
                ReleaseAsset {
                    name,
                    browser_download_url: "fixture://archive".to_owned(),
                },
                ReleaseAsset {
                    name: "SHA256SUMS".to_owned(),
                    browser_download_url: "fixture://sums".to_owned(),
                },
            ],
        },
        files,
        downloads: RefCell::new(0),
    }
}

fn host_uname_platform() -> Option<&'static str> {
    let output = Command::new("uname").arg("-sm").output().ok()?;
    parse_uname(&String::from_utf8_lossy(&output.stdout)).ok()
}

fn stop_fake_worker(home: &std::path::Path) {
    if let Ok(pid) = fs::read_to_string(home.join(".loom/server.pid")) {
        let _ = Command::new("kill").arg(pid.trim()).status();
    }
}

/// A signed-in `tailscale` on the "remote" host that records what it serves.
fn fake_tailscale(home: &std::path::Path) {
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let served = home.join("served").display().to_string();
    let script = format!(
        "#!/bin/sh\n\
         case \"$*\" in\n\
           'status --json') echo '{SIGNED_IN}' ;;\n\
           'serve status --json') [ -f {served} ] && printf '{{\"Web\":{{\"box.tail1234.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:%s\"}}}}}}}}}}\\n' \"$(cat {served})\" || echo '{{}}' ;;\n\
           'serve --bg '*) echo \"$3\" > {served} ;;\n\
           'serve --https=443 off') rm -f {served} ;;\n\
         esac\n"
    );
    let path = bin.join("tailscale");
    fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn provisions_upgrades_and_removes_a_worker() {
    let Some(platform) = host_uname_platform() else {
        return;
    };
    if Command::new("python3").arg("--version").output().is_err()
        || Command::new("curl").arg("--version").output().is_err()
    {
        return;
    }
    let home = TempDir::new();
    fake_tailscale(home.path());
    let runner = LocalRunner {
        home: home.path().to_owned(),
    };
    let source = release_for(platform);
    let mut target = SshTarget::parse("dev@box").unwrap();
    target.remote_port = crate::worker::free_loopback_port().unwrap();

    let mut steps = Vec::new();
    let worker = provision(&runner, &source, &target, &mut |step| steps.push(step)).unwrap();
    assert_eq!(worker.tag, "v9.9.9");
    assert!(worker.token.starts_with("loom-"));
    assert_eq!(worker.url, "wss://box.tail1234.ts.net/ws");
    assert!(!worker.supervised);
    assert_eq!(
        steps,
        [
            ProvisionStep::Probe,
            ProvisionStep::Tailscale,
            ProvisionStep::Download,
            ProvisionStep::Upload,
            ProvisionStep::Token,
            ProvisionStep::Start,
            ProvisionStep::Health,
            ProvisionStep::Expose,
        ]
    );
    assert_eq!(*source.downloads.borrow(), 2);
    let served = home.path().join("served");
    assert_eq!(
        fs::read_to_string(&served).unwrap().trim(),
        target.remote_port.to_string()
    );
    let started_args = fs::read_to_string(home.path().join(".loom/started-args")).unwrap();
    assert!(
        started_args.contains("--advertise wss://box.tail1234.ts.net/ws"),
        "provisioned worker must receive --advertise: {started_args}"
    );
    let token_file = home.path().join(".loom/token");
    assert_eq!(fs::read_to_string(&token_file).unwrap(), worker.token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&token_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "the token must be owner-only");
    }
    let pid = fs::read_to_string(home.path().join(".loom/server.pid")).unwrap();

    // A second run finds this version running: no download, no restart, and
    // the same token.
    let mut again = Vec::new();
    let second = provision(&runner, &source, &target, &mut |step| again.push(step)).unwrap();
    assert_eq!(second.token, worker.token);
    assert!(!again.contains(&ProvisionStep::Upload));
    assert_eq!(*source.downloads.borrow(), 2);
    assert_eq!(
        fs::read_to_string(home.path().join(".loom/server.pid")).unwrap(),
        pid
    );

    remove(&runner, &target, false).unwrap();
    assert!(!served.exists(), "the worker is no longer published");
    assert!(!home.path().join(".loom/server").exists());
    assert!(token_file.exists());
    remove(&runner, &target, true).unwrap();
    assert!(!home.path().join(".loom").exists());
    stop_fake_worker(home.path());
}

#[test]
fn a_failed_probe_surfaces_the_remote_error() {
    struct Failing;
    impl SshRunner for Failing {
        fn run(&self, _: &SshTarget, _: &str, _: &[u8]) -> Result<SshOutput> {
            Ok(SshOutput {
                success: false,
                stdout: String::new(),
                stderr: "Host key verification failed.".to_owned(),
            })
        }
    }
    let source = release_for("linux-x86_64");
    let error = provision(&Failing, &source, &target(), &mut |_| {}).unwrap_err();
    assert!(
        error.message.contains("Probing the host"),
        "{}",
        error.message
    );
    assert!(error.message.contains("host key"), "{}", error.message);
    assert_eq!(*source.downloads.borrow(), 0);
}

/// A runner where Tailscale answers as `status` and `serve` say.
struct Tailscale {
    status: &'static str,
    config: &'static str,
    serve: (bool, &'static str),
}

impl SshRunner for Tailscale {
    fn run(&self, _: &SshTarget, command: &str, _: &[u8]) -> Result<SshOutput> {
        let (success, stdout) = if command.contains("serve --bg") {
            self.serve
        } else if command.contains("serve status") {
            (true, self.config)
        } else {
            (true, self.status)
        };
        Ok(SshOutput {
            success,
            stdout: stdout.to_owned(),
            stderr: String::new(),
        })
    }
}

const SIGNED_IN: &str = r#"{"BackendState":"Running","Self":{"DNSName":"box.tail1234.ts.net."}}"#;

#[test]
fn the_tailnet_name_comes_from_a_signed_in_tailscale() {
    let runner = |status| Tailscale {
        status,
        config: "{}",
        serve: (true, ""),
    };
    assert_eq!(
        tailnet_name(&runner(SIGNED_IN), &target()).unwrap(),
        "box.tail1234.ts.net"
    );
    let missing = tailnet_name(&runner("missing\n"), &target()).unwrap_err();
    assert!(missing.message.contains("not installed"), "{missing:?}");
    for signed_out in [
        r#"{"BackendState":"NeedsLogin","Self":{"DNSName":""}}"#,
        r#"{"BackendState":"Running","Self":{"DNSName":"bad name; rm."}}"#,
    ] {
        let error = tailnet_name(&runner(signed_out), &target()).unwrap_err();
        assert!(error.message.contains("tailscale up"), "{error:?}");
    }
}

#[test]
fn something_else_on_the_https_port_is_left_alone() {
    let free = |config: &str| https_port_is_free_for(&serde_json::from_str(config).unwrap(), 8765);
    assert!(free("{}"));
    assert!(free(
        r#"{"Web":{"box.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8765"}}}}}"#
    ));
    assert!(free(
        r#"{"Web":{"box.ts.net:8443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3000"}}}}}"#
    ));
    assert!(!free(
        r#"{"Web":{"box.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3000"}}}}}"#
    ));
    assert!(!free(r#"{"TCP":{"443":{"TCPForward":"127.0.0.1:22"}}}"#));
}

#[test]
fn a_refused_publish_says_how_to_fix_it() {
    for (said, fix) in [
        (
            "Serve is not enabled. Visit https://login.tailscale.com/f/serve",
            "HTTPS is switched off",
        ),
        ("sending serve config: Access denied", "--operator"),
        ("something odd", "`tailscale serve` failed"),
    ] {
        let runner = Tailscale {
            status: SIGNED_IN,
            config: "{}",
            serve: (false, said),
        };
        let error = expose(&runner, &target()).unwrap_err();
        assert!(error.message.contains(fix), "{}", error.message);
        assert!(error.message.contains(said), "{}", error.message);
    }
}

#[test]
fn the_system_runner_reports_a_missing_ssh_binary() {
    let _guard = SSH_BINARY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized by the lock above.
    unsafe { env::set_var(SSH_BINARY_ENV, "/nonexistent/ssh") };
    let error = SystemSsh.run(&target(), "true", &[]).unwrap_err();
    assert!(error.message.contains("Install an OpenSSH client"));
    unsafe { env::remove_var(SSH_BINARY_ENV) };
}
