//! The real helper on this kernel: writes outside the allowed folders and,
//! with --no-net, TCP connections fail; everything else works.
#![cfg(target_os = "linux")]

use std::process::Command;

fn sandboxed(write: &std::path::Path, net: bool, script: &str) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sqwrt"));
    cmd.env("LC_ALL", "C");
    cmd.args(["__sandbox", "--require", "--write"]).arg(write).arg("--write").arg("/dev");
    if !net {
        cmd.arg("--no-net");
    }
    cmd.args(["--", "bash", "-c", script]).output().unwrap()
}

#[test]
fn confines_writes_and_optionally_the_network() {
    let base = std::env::temp_dir().join(format!("sqwrt-sandbox-{}", std::process::id()));
    let (inside, outside) = (base.join("inside"), base.join("outside"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let out = sandboxed(&inside, true, &format!(
        "echo ok > {0}/a && cat /etc/hostname >/dev/null && echo no > {1}/b",
        inside.display(),
        outside.display()
    ));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the write outside must fail");
    assert!(stderr.contains("Permission denied"), "{stderr}");
    assert_eq!(std::fs::read_to_string(inside.join("a")).unwrap(), "ok\n", "reads and writes inside work");
    assert!(!outside.join("b").exists());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connect = format!("exec 3<>/dev/tcp/127.0.0.1/{port} && echo connected");
    assert!(sandboxed(&inside, true, &connect).status.success(), "network allowed by default");
    let blocked = sandboxed(&inside, false, &connect);
    assert!(!blocked.status.success(), "--no-net blocks TCP: {}", String::from_utf8_lossy(&blocked.stdout));
    let _ = std::fs::remove_dir_all(&base);
}
