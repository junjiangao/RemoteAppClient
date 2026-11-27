use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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
        self.client_with_backend(&format!(
                "#!/bin/sh\nif [ \"$1\" = /version ]; then\n  printf '%s\\n' 'This is FreeRDP version {}'\n  exit 0\nfi\nprintf '%s\\n' \"$@\"\nstat -c '%a' \"$1\"\ncat \"$1\"\nexit 27\n",
                version
            ))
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
fn multiple_apps_start_concurrently_and_an_app_failure_leaves_its_sibling_running() {
    let fixture = Fixture::new();
    let terminal = fixture.script(
        "terminal",
        r#"#!/bin/sh
set -eu
test "$1" = -T
test "$3" = -e
title="$2"
shift 3
status=0
"$@" || status=$?
if [ "$title" = 'RemoteApp: ||first' ]; then
    touch "$MARKERS/first-exited"
fi
exit "$status"
"#,
    );
    let logs = fixture.path.join("logs");
    let mut client = fixture.client_with_backend(
        r#"#!/bin/sh
set -eu
if [ "$1" = /version ]; then
    echo 'This is FreeRDP version 2.0.0-dev5'
    exit 0
fi
app=$(sed -n 's/^remoteapplicationprogram:s://p' "$1" | tr -d '\r')
printf '%s\n' "$@" >> "$WLOG_FILEAPPENDER_OUTPUT_FILE_PATH/$WLOG_FILEAPPENDER_OUTPUT_FILE_NAME"
cat "$1" >> "$WLOG_FILEAPPENDER_OUTPUT_FILE_PATH/$WLOG_FILEAPPENDER_OUTPUT_FILE_NAME"
case "$app" in
    '||first') marker=second-running; status=19 ;;
    '||second') touch "$MARKERS/second-running"; marker=first-exited; status=0 ;;
    *) exit 80 ;;
esac
for i in $(seq 1 100); do
    if [ -f "$MARKERS/$marker" ]; then exit "$status"; fi
    sleep 0.03
done
exit 81
"#,
    );
    let output = client
        .env("REMOTEAPP_TERMINAL", terminal)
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
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("exit status: 19"), "{}", text);
    assert!(!text.contains("exit status: 81"), "{}", text);
    let files = session_logs(&logs);
    assert_eq!(files.len(), 2);
    let first = files
        .iter()
        .find(|file| file.contains("remoteapplicationprogram:s:||first"))
        .unwrap();
    let second = files
        .iter()
        .find(|file| file.contains("remoteapplicationprogram:s:||second"))
        .unwrap();
    assert!(first.contains("remoteapplicationcmdline:s:--literal-first-argument"));
    assert!(first.contains("exit status: 19"));
    assert!(second.contains("remoteapplicationcmdline:s:C:\\Second, Document.txt"));
    assert!(second.contains("exit status: 0"));
    for file in files {
        assert!(file.contains(
            "/network:broadband-low\n+compression\n-wallpaper\n-menu-anims\n-window-drag\n"
        ));
        assert!(file.contains("/log-level:INFO\n"));
        assert!(file.contains("loadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.Collection"));
    }
}

fn session_logs(directory: &Path) -> Vec<String> {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::read_to_string(path).unwrap()
        })
        .collect()
}

#[test]
fn multiple_imported_profiles_keep_their_own_remote_app_and_host() {
    let fixture = Fixture::new();
    let first = fixture.path.join("First app.rdp");
    let second = fixture.path.join("Second app.rdp");
    fs::write(&first, "full address:s:rds-one.test\nremoteapplicationmode:i:1\nremoteapplicationprogram:s:||one\n").unwrap();
    fs::write(&second, "full address:s:rds-two.test\nremoteapplicationmode:i:1\nremoteapplicationprogram:s:||two\n").unwrap();
    let terminal = fixture.script("terminal", "#!/bin/sh\nshift 3\nexec \"$@\"\n");
    let output = fixture
        .client("3.15.0")
        .env("REMOTEAPP_TERMINAL", terminal)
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
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("full address:s:rds-one.test\r\nremoteapplicationmode:i:1\r\nremoteapplicationprogram:s:||one\r\n"));
    assert!(stdout.contains("full address:s:rds-two.test\r\nremoteapplicationmode:i:1\r\nremoteapplicationprogram:s:||two\r\n"));
    assert!(!stdout.contains("/network:"));
}
