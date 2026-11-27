use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "remoteapp-test-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self { path }
    }

    fn client(&self, version: &str) -> Command {
        let script = r#"#!/bin/sh
set -eu
case "$1" in
    /remoteapp-batch-version) echo remoteapp-batch-v1; exit 0 ;;
    /version) printf '%s\n' 'This is FreeRDP version VERSION_BANNER'; exit 0 ;;
esac
printf '%s\n' "$@"
stat -c '%a' "$1"
cat "$1"
if [ -n "${REMOTEAPP_BATCH_MANIFEST:-}" ]; then
    printf '%s\n' "$REMOTEAPP_BATCH_MANIFEST"
    stat -c '%a' "$REMOTEAPP_BATCH_MANIFEST"
    cat "$REMOTEAPP_BATCH_MANIFEST"
    echo run >> "$MARKERS/backend-starts"
fi
exit 27
"#;
        self.client_with_backend(&script.replace("VERSION_BANNER", version))
    }

    fn script(&self, name: &str, source: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, source).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn client_with_backend(&self, script: &str) -> Command {
        let backend = self.script("xfreerdp", script);
        let mut client = Command::new(env!("CARGO_BIN_EXE_remoteapp-client"));
        client
            .env("REMOTEAPP_FREERDP", backend)
            .env("TMPDIR", &self.path)
            .env("MARKERS", &self.path)
            .env("DISPLAY", ":123");
        client
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn profile_and_args(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(27),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (profile, _) = stdout.split_once('\n').unwrap();
    assert!(
        !PathBuf::from(profile).exists(),
        "profile was not cleaned up"
    );
    assert!(stdout.lines().any(|line| line == "600"));
    stdout
}

#[test]
fn launches_desktop_with_buster_backend() {
    let fixture = Fixture::new();
    let output = fixture
        .client("2.0.0-dev")
        .args([
            "connect",
            "[::1]:3390",
            "--user",
            "DOMAIN\\alice",
            "--size",
            "1366x768",
            "--fullscreen",
            "--cert",
            "strict",
        ])
        .output()
        .unwrap();
    let launch = profile_and_args(output);
    assert!(launch.contains("-clipboard\n/f\n/cert-deny\n"));
    assert!(launch.contains("/network:auto\n+compression\n-wallpaper\n-menu-anims\n"));
    assert!(launch.contains("/log-level:WARN\n"));
    assert!(launch.contains("full address:s:[::1]:3390\r\n"));
    assert!(launch.contains("username:s:DOMAIN\\alice\r\n"));
    assert!(launch.contains("desktopwidth:i:1366\r\n"));
    assert!(!launch.contains("remoteapplicationmode"));
}

#[test]
fn opens_utf16_remote_app_without_forwarding_local_options_or_secrets() {
    let fixture = Fixture::new();
    let profile = fixture.path.join("App with spaces.rdp");
    let rdp = concat!(
        "Full Address:s:rdp.example.test\r\n",
        "server port:i:3390\r\n",
        "remoteapplicationmode:i:1\r\n",
        "remoteapplicationprogram:s:C:\\Program Files\\A,B\\工具.exe\r\n",
        "remoteapplicationcmdline:s:\"a, b\":c\r\n",
        "gatewayhostname:s:gateway.example.test\r\n",
        "gatewayusagemethod:i:1\r\n",
        "loadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.Collection\r\n",
        "screen mode id:i:2\r\n",
        "redirectclipboard:i:1\r\n",
        "drivestoredirect:s:*\r\n",
        "password 51:b:0123456789ABCDEF\r\n",
        "/cert-ignore\r\n",
    );
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend(rdp.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(&profile, utf16).unwrap();

    let output = fixture
        .client("[xfreerdp3] 3.10.3")
        .arg("open")
        .arg(profile)
        .args(["--cert", "tofu"])
        .output()
        .unwrap();
    let launch = profile_and_args(output);
    assert!(launch.contains("-clipboard\n/cert:tofu\n"));
    assert!(launch.contains("full address:s:rdp.example.test:3390\r\n"));
    assert!(launch.contains("remoteapplicationprogram:s:C:\\Program Files\\A,B\\工具.exe\r\n"));
    assert!(launch.contains("remoteapplicationcmdline:s:\"a, b\":c\r\n"));
    assert!(launch.contains("gatewayhostname:s:gateway.example.test\r\n"));
    assert!(launch.contains("loadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.Collection\r\n"));
    assert!(!launch.contains("\n/f\n"));
    assert!(!launch.contains("password"));
    assert!(!launch.contains("drivestoredirect"));
    assert!(!launch.contains("cert-ignore"));
}

#[test]
fn rejects_remote_app_profile_missing_the_program() {
    let fixture = Fixture::new();
    let profile = fixture.path.join("broken.rdp");
    fs::write(&profile, "full address:s:host\nremoteapplicationmode:i:1\n").unwrap();
    let output = fixture
        .client("3.10.3")
        .arg("open")
        .arg(profile)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires remoteapplicationprogram"));
}

#[test]
fn multiple_apps_use_one_backend_with_an_ordered_launch_queue() {
    let fixture = Fixture::new();
    let logs = fixture.path.join("logs");
    let output = fixture
        .client("2.0.0-dev5")
        .args([
            "connect",
            "rds.example.test",
            "--app",
            "||first",
            "--app-args",
            "--literal-first-argument",
            "--app",
            "||second",
            "--app-args",
            "C:\\Second, Document.txt",
            "--app",
            "||第三项",
            "--load-balance-info",
            "tsv://MS Terminal Services Plugin.1.Collection",
            "--performance",
            "low-bandwidth",
            "--log-level",
            "info",
            "--log-dir",
        ])
        .arg(&logs)
        .output()
        .unwrap();
    let launch = profile_and_args(output);
    assert_eq!(
        fs::read_to_string(fixture.path.join("backend-starts")).unwrap(),
        "run\n"
    );
    assert!(launch.contains("remoteapplicationprogram:s:||first\r\n"));
    assert!(launch.contains("remoteapplicationcmdline:s:--literal-first-argument\r\n"));
    assert!(launch.contains("loadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.Collection"));
    assert!(launch.contains("/network:broadband-low\n"));
    assert!(launch.contains("/log-level:INFO\n-auto-reconnect\n"));
    let manifest = launch.lines().find(|line| line.ends_with("/apps")).unwrap();
    assert!(!PathBuf::from(manifest).exists());
    assert!(launch.ends_with("600\n||second\nC:\\Second, Document.txt\n||第三项\n\n"));
    let files: Vec<_> = fs::read_dir(logs).unwrap().collect();
    assert_eq!(files.len(), 1);
    let log = files[0].as_ref().unwrap().path();
    assert_eq!(
        fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_to_string(log)
        .unwrap()
        .contains("shared RemoteApp session (3 apps)"));
}

#[test]
fn imports_multiple_matching_profiles_into_one_session() {
    let fixture = Fixture::new();
    let first = fixture.path.join("First app.rdp");
    let second = fixture.path.join("Second app.rdp");
    fs::write(
        &first,
        "full address:s:RDS.test\nremoteapplicationmode:i:1\nremoteapplicationprogram:s:||one\n",
    )
    .unwrap();
    fs::write(&second, "full address:s:rds.test:3389\nremoteapplicationmode:i:1\nremoteapplicationprogram:s:||two\n").unwrap();
    let output = fixture
        .client("3.15.0")
        .current_dir(&fixture.path)
        .args([
            "open",
            "First app.rdp",
            "Second app.rdp",
            "--performance",
            "compatibility",
        ])
        .output()
        .unwrap();
    let launch = profile_and_args(output);
    assert!(launch.contains("full address:s:RDS.test\r\n"));
    assert!(launch.contains("remoteapplicationprogram:s:||one\r\n"));
    assert!(launch.ends_with("600\n||two\n\n"));
    assert!(!launch.contains("/network:"));
}

#[test]
fn mismatched_profiles_fail_before_creating_a_connection() {
    let fixture = Fixture::new();
    let first = fixture.path.join("First app.rdp");
    let second = fixture.path.join("Second app.rdp");
    fs::write(
        &first,
        "full address:s:rds.test\nusername:s:alice\nremoteapplicationprogram:s:||one\n",
    )
    .unwrap();
    fs::write(
        &second,
        "full address:s:rds.test\nusername:s:bob\nremoteapplicationprogram:s:||two\n",
    )
    .unwrap();
    let output = fixture
        .client("3.15.0")
        .arg("open")
        .arg(first)
        .arg(second)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("must match the first profile"));
    assert!(!fixture.path.join("backend-starts").exists());
}

#[test]
fn unmodified_backend_is_rejected_for_multiple_apps() {
    let fixture = Fixture::new();
    let output = fixture
        .client_with_backend("#!/bin/sh\necho 'This is FreeRDP version 3.15.0'\n")
        .args(["connect", "rds.test", "--app", "||one", "--app", "||two"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("lacks the shared RemoteApp extension")
    );
}
