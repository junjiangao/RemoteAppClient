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
        let backend = self.path.join("xfreerdp");
        fs::write(
            &backend,
            format!(
                "#!/bin/sh\nif [ \"$1\" = /version ]; then\n  printf '%s\\n' 'This is FreeRDP version {}'\n  exit 0\nfi\nprintf '%s\\n' \"$@\"\nstat -c '%a' \"$1\"\ncat \"$1\"\nexit 27\n",
                version
            ),
        )
        .unwrap();
        fs::set_permissions(&backend, fs::Permissions::from_mode(0o700)).unwrap();
        let mut client = Command::new(env!("CARGO_BIN_EXE_remoteapp-client"));
        client
            .env("REMOTEAPP_FREERDP", backend)
            .env("TMPDIR", &self.path)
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
