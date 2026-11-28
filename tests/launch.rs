use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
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
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self { path }
    }

    fn client(&self, version: &str) -> Command {
        let script = r#"#!/bin/sh
set -eu
case "$1" in
    /remoteapp-session-version) echo remoteapp-session-v2; exit 0 ;;
    /version) printf '%s\n' 'This is FreeRDP version VERSION_BANNER'; exit 0 ;;
esac
printf '%s\n' "$@"
stat -c '%a' "$1"
cat "$1"
if [ -n "${REMOTEAPP_LAUNCH_QUEUE:-}" ]; then
    printf 'queue:%s\n' "$REMOTEAPP_LAUNCH_QUEUE"
    if [ -f "$REMOTEAPP_LAUNCH_QUEUE/0" ]; then
        stat -c '%a' "$REMOTEAPP_LAUNCH_QUEUE/0"
        cat "$REMOTEAPP_LAUNCH_QUEUE/0"
    fi
    echo run >> "$MARKERS/backend-starts"
    printf '%s\n' "$REMOTEAPP_LAUNCH_QUEUE" > "$MARKERS/active-queue"
    if [ "${HOLD_REMOTEAPP:-}" = 1 ]; then
        for i in $(seq 1 500); do
            if [ -f "$MARKERS/release-backend" ]; then
                touch "$MARKERS/backend-released"
                exit 0
            fi
            sleep 0.02
        done
        exit 88
    fi
fi
exit 27
"#;
        self.client_with_backend(&script.replace("VERSION_BANNER", version))
    }

    fn script(&self, name: &str, source: &str) -> PathBuf {
        let path = self.path.join(name);
        // The writer belongs to its own process, so a concurrent test fork
        // cannot inherit a writable descriptor for the executable fixture.
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$1\"", "fixture-writer"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn client_with_backend(&self, script: &str) -> Command {
        let backend = self.script("xfreerdp", script);
        self.command(&backend)
    }

    fn command(&self, backend: &std::path::Path) -> Command {
        let mut client = Command::new(env!("CARGO_BIN_EXE_remoteapp-client"));
        client
            .env("REMOTEAPP_FREERDP", backend)
            .env("TMPDIR", &self.path)
            .env("XDG_RUNTIME_DIR", &self.path)
            .env("MARKERS", &self.path)
            .env("DISPLAY", ":123");
        client
    }

    fn active_queue(&self) -> PathBuf {
        let marker = self.path.join("active-queue");
        for _ in 0..200 {
            if let Ok(contents) = fs::read_to_string(&marker) {
                if !contents.trim().is_empty() {
                    return PathBuf::from(contents.trim());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the test backend did not start");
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
fn launches_an_explicit_windows_path_with_separate_arguments() {
    let fixture = Fixture::new();
    let output = fixture
        .client("2.11.7")
        .args([
            "app",
            "rds.example.test",
            "--path",
            "D:/Program Files/工具/Player.exe",
            "--args",
            r#""D:\Media\样例 file.mp3""#,
        ])
        .output()
        .unwrap();
    let launch = profile_and_args(output);
    assert!(launch.contains("remoteapplicationprogram:s:D:\\Program Files\\工具\\Player.exe\r\n"));
    assert!(launch.contains("remoteapplicationcmdline:s:\"D:\\Media\\样例 file.mp3\"\r\n"));
}

#[test]
fn native_profiles_reject_mixed_hosts_accounts_and_unsupported_routes() {
    let fixture = Fixture::new();
    let first = fixture.path.join("First App.rdp");
    let second = fixture.path.join("Second App.rdp");
    fs::write(
        &first,
        "full address:s:rds.example.test\nremoteapplicationprogram:s:C:\\Tools\\app.exe\n",
    )
    .unwrap();
    for (profile, expected) in [
        (
            "full address:s:rds.example.test:3391\nremoteapplicationprogram:s:||second\n",
            "server and port must match the first profile",
        ),
        (
            "full address:s:rds.example.test\nusername:s:alice\nremoteapplicationprogram:s:||second\n",
            "Windows account must match the first profile",
        ),
        (
            "full address:s:rds.example.test\ngatewayhostname:s:gw.example.test\nremoteapplicationprogram:s:||second\n",
            "RD Gateway or broker routing",
        ),
        (
            "full address:s:rds.example.test\nremoteapplicationprogram:s:C:second.exe\n",
            "expected a drive-qualified or UNC Windows executable path",
        ),
    ] {
        fs::write(&second, profile).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_remoteapp-client"))
            .arg("open").arg(&first).arg(&second).arg("--native")
            .env_remove("DISPLAY")
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{}", error);
        assert!(error.contains(expected), "{}", error);
    }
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
    let queue = launch
        .lines()
        .find_map(|line| line.strip_prefix("queue:"))
        .unwrap();
    assert!(!PathBuf::from(queue).exists());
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
        .contains("shared RemoteApp session"));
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
fn unmodified_backend_is_rejected_for_session_reuse() {
    let fixture = Fixture::new();
    let output = fixture
        .client_with_backend("#!/bin/sh\necho 'This is FreeRDP version 3.15.0'\n")
        .args(["app", "rds.test", "one"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("lacks the shared RemoteApp extension")
    );
}

#[test]
fn separate_invocations_submit_single_and_batch_launches_to_running_session() {
    let fixture = Fixture::new();
    let connection = fixture.path.join("Work.rdp");
    fs::write(
        &connection,
        "full address:s:RDS.test:3389\nusername:s:alice\ndomain:s:CORP\n",
    )
    .unwrap();

    // A single application starts the session. Later commands can launch one or several.
    let first = fixture
        .client("3.15.0")
        .env("HOLD_REMOTEAPP", "1")
        .arg("app")
        .arg("--profile")
        .arg(&connection)
        .args(["calc", "--cert", "strict"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let queue = fixture.active_queue();
    let backend = fixture.path.join("xfreerdp");
    let denied = fixture
        .command(&backend)
        .args([
            "app",
            "rds.test",
            "denied",
            "-u",
            "CORP\\alice",
            "--cert",
            "tofu",
        ])
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&denied.stderr).contains("different certificate policy"));

    let single = fixture
        .command(&backend)
        .args([
            "app",
            "rds.test",
            "notepad",
            "--args",
            "C:\\样例.txt",
            "-u",
            "CORP\\alice",
        ])
        .output()
        .unwrap();
    assert!(single.status.success(), "{:?}", single);
    assert!(String::from_utf8_lossy(&single.stdout).contains("existing session"));

    let batch = fixture
        .command(&backend)
        .arg("app")
        .arg("--profile")
        .arg(connection)
        .args(["paint", "wordpad"])
        .output()
        .unwrap();
    assert!(batch.status.success(), "{:?}", batch);
    assert!(String::from_utf8_lossy(&batch.stdout).contains("Submitted 2"));

    assert_eq!(
        fs::read_to_string(queue.join("0")).unwrap(),
        "||notepad\nC:\\样例.txt\n"
    );
    assert_eq!(
        fs::read_to_string(queue.join("1")).unwrap(),
        "||paint\n\n||wordpad\n\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.path.join("backend-starts")).unwrap(),
        "run\n"
    );

    fs::write(fixture.path.join("release-backend"), "").unwrap();
    let output = first.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("remoteapplicationprogram:s:||calc"));
    assert!(!queue.exists());
}

#[test]
fn concurrent_first_invocations_elect_one_backend() {
    let fixture = Fixture::new();
    fixture.client("2.11.7");
    let backend = fixture.path.join("xfreerdp");
    let mut calc = fixture.command(&backend);
    let mut paint = fixture.command(&backend);
    let mut calc = calc
        .env("HOLD_REMOTEAPP", "1")
        .args(["app", "rds.test", "calc"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut paint = paint
        .env("HOLD_REMOTEAPP", "1")
        .args(["app", "rds.test", "paint"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if calc.try_wait().unwrap().is_some() || paint.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    fs::write(fixture.path.join("release-backend"), "").unwrap();
    assert!(calc.wait().unwrap().success());
    assert!(paint.wait().unwrap().success());
    assert_eq!(
        fs::read_to_string(fixture.path.join("backend-starts")).unwrap(),
        "run\n"
    );
}

#[test]
fn backend_retains_the_session_lease_after_its_launcher_exits() {
    let fixture = Fixture::new();
    let mut first = fixture
        .client("2.11.7")
        .env("HOLD_REMOTEAPP", "1")
        .args(["app", "rds.test", "calc"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    fixture.active_queue();
    first.kill().unwrap();
    first.wait().unwrap();

    let result = fixture
        .command(&fixture.path.join("no-second-backend"))
        .args(["app", "rds.test", "paint"])
        .output();
    fs::write(fixture.path.join("release-backend"), "").unwrap();
    let released = fixture.path.join("backend-released");
    for _ in 0..200 {
        if released.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(released.exists());
    let result = result.unwrap();
    assert!(result.status.success(), "{:?}", result);
    assert!(String::from_utf8_lossy(&result.stdout).contains("existing session"));
}
