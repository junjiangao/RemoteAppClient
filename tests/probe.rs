use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::thread;
use std::time::Duration;

#[test]
fn probes_security_negotiation_without_freerdp_or_a_display() {
    let cases: &[(&[u8], bool, &str)] = &[
        (
            &[
                3, 0, 0, 19, 14, 0xd0, 0, 0, 0x12, 0x34, 0, 2, 0, 8, 0, 1, 0, 0, 0,
            ],
            true,
            "selected TLS.",
        ),
        (
            &[
                3, 0, 0, 19, 14, 0xd0, 0, 0, 0x12, 0x34, 0, 2, 1, 8, 0, 2, 0, 0, 0,
            ],
            true,
            "selected CredSSP (NLA).",
        ),
        (
            &[
                3, 0, 0, 19, 14, 0xd0, 0, 0, 0x12, 0x34, 0, 2, 0, 8, 0, 8, 0, 0, 0,
            ],
            true,
            "selected CredSSP (NLA) with Early User Authorization.",
        ),
        (
            &[3, 0, 0, 11, 6, 0xd0, 0, 0, 0x12, 0x34, 0],
            true,
            "selected Standard RDP Security.",
        ),
        (
            &[
                3, 0, 0, 19, 14, 0xd0, 0, 0, 0x12, 0x34, 0, 3, 0, 8, 0, 5, 0, 0, 0,
            ],
            false,
            "server rejected negotiation (0x5): CredSSP required",
        ),
        (&[3, 0, 0xff, 0xff], false, "invalid TPKT header"),
    ];

    for &(response, success, expected) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 19];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(
                request,
                [3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 11, 0, 0, 0],
            );
            stream.write_all(response).unwrap();
            // This command stops before TLS, CredSSP or MCS sends any bytes.
            let mut next = [0];
            assert_eq!(stream.read(&mut next).unwrap(), 0);
        });
        let output = Command::new(env!("CARGO_BIN_EXE_remoteapp-client"))
            .args(["probe", &address.to_string()])
            .env_remove("DISPLAY")
            .env("PATH", "/nonexistent")
            .env("REMOTEAPP_FREERDP", "/nonexistent/xfreerdp")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.success(), success, "{}", stderr);
        assert!(
            if success { &stdout } else { &stderr }.contains(expected),
            "expected {:?}, got stdout {:?}, stderr {:?}",
            expected,
            stdout,
            stderr,
        );
        server.join().unwrap();
    }
}

#[test]
fn retries_a_stalled_setup_once_with_a_fresh_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        let writer = thread::spawn(move || {
            let mut request = [0; 19];
            first.read_exact(&mut request).unwrap();
            // Bytes keep arriving, but the whole confirm still exceeds the setup deadline.
            for byte in [3, 0, 0, 19, 14, 0xd0] {
                if first.write_all(&[byte]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(300));
            }
        });
        let (mut second, _) = listener.accept().unwrap();
        let mut request = [0; 19];
        second.read_exact(&mut request).unwrap();
        second
            .write_all(&[3, 0, 0, 11, 6, 0xd0, 0, 0, 0, 0, 0])
            .unwrap();
        writer.join().unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_remoteapp-client"))
        .args([
            "probe",
            &address.to_string(),
            "--connect-timeout",
            "1",
            "--retries",
            "1",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}", stderr);
    assert!(stderr.contains("Retry 1/1"), "{}", stderr);
    server.join().unwrap();
}
