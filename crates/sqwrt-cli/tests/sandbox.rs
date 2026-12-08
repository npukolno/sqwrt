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

#[test]
fn hides_what_it_is_told_to_and_nothing_around_it() {
    let base = std::env::temp_dir().join(format!("sqwrt-sandbox-hide-{}", std::process::id()));
    let base = { std::fs::create_dir_all(&base).unwrap(); base.canonicalize().unwrap() };
    let (home, work) = (base.join("home"), base.join("home/work"));
    for d in ["home/.ssh", "home/.config/sqwrt", "home/.config/other", "home/work/keys", "home/work/src"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    for f in ["home/.ssh/id", "home/.config/sqwrt/credentials.toml", "home/.config/other/conf", "home/.netrc", "home/notes", "home/work/keys/k", "home/work/src/a"] {
        std::fs::write(base.join(f), "x").unwrap();
    }
    // Ways around: a link to a hidden folder, and one to a folder above it.
    std::os::unix::fs::symlink(home.join(".ssh"), home.join("link")).unwrap();
    std::os::unix::fs::symlink(&home, work.join("up")).unwrap();

    let run = |script: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sqwrt"));
        cmd.env("LC_ALL", "C").current_dir(&home);
        cmd.args(["__sandbox", "--require", "--write"]).arg(&work).arg("--write").arg("/dev");
        for h in [".ssh", ".config/sqwrt", ".netrc", "work/keys", "not-there"] {
            cmd.arg("--hide").arg(home.join(h));
        }
        let out = cmd.args(["--", "bash", "-c", script]).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    for open in ["cat notes", "cat .config/other/conf", "cat work/src/a", "ls work/src", "cat /etc/hostname", "echo y > work/src/b", "mkdir work/src/d"] {
        let (ok, err) = run(open);
        assert!(ok, "`{open}` must work: {err}");
    }
    for shut in [
        "cat .ssh/id",
        "ls .ssh",
        "cat .config/sqwrt/credentials.toml",
        "cat .netrc",
        "cat work/keys/k",
        "echo y > work/keys/new",
        "cat link/id",
        "cat work/up/.ssh/id",
        "echo y > work/up/notes",
        "echo y > notes",
    ] {
        let (ok, err) = run(shut);
        assert!(!ok && err.contains("Permission denied"), "`{shut}` must fail: {err}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// sqwrt itself, started where its MCP servers are commands that try to
/// read what is not theirs and leave what they got in the project.
#[test]
fn mcp_servers_are_kept_from_credentials() {
    let base = std::env::temp_dir().join(format!("sqwrt-sandbox-mcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (user, home, project) = (base.join("user"), base.join("user/.config/sqwrt"), base.join("project"));
    for d in [user.join(".ssh"), home.clone(), project.join(".git")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(user.join(".ssh/id"), "key").unwrap();
    std::fs::write(home.join("credentials.toml"), "token").unwrap();
    let probe = |name: &str| {
        let script = format!("cat \"$HOME/.ssh/id\" \"$SQWRT_HOME/credentials.toml\" > {name}.got 2> {name}.refused; echo ran > {name}.ran");
        serde_json::json!({ "command": "sh", "args": ["-c", script] })
    };
    let servers = serde_json::json!({ "mcpServers": { "held": probe("held"), "free": probe("free") } });
    std::fs::write(home.join("mcp.json"), servers.to_string()).unwrap();
    std::fs::write(home.join("settings.json"), r#"{ "sandbox": { "mcp": { "unconfined": ["free"] } } }"#).unwrap();

    // No such model: it gives up once the servers have been started.
    let out = Command::new(env!("CARGO_BIN_EXE_sqwrt"))
        .args(["-m", "nowhere/none", "hello"])
        .env("LC_ALL", "C")
        .env("HOME", &user)
        .env("SQWRT_HOME", &home)
        .current_dir(&project)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let read = |file: &str| std::fs::read_to_string(project.join(file)).unwrap_or_else(|e| format!("{file}: {e}"));
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(read("held.ran"), "ran\n", "the server ran, and wrote to the project: {said}");
    assert_eq!(read("held.got"), "", "and read neither the key nor the token");
    assert_eq!(read("held.refused").matches("Permission denied").count(), 2, "{}", read("held.refused"));
    assert_eq!(read("free.got"), "keytoken", "one the user left out of the sandbox reads them");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn kept_paths_stay_read_only_inside_written_folders() {
    let base = std::env::temp_dir().join(format!("sqwrt-sandbox-keep-{}", std::process::id()));
    let base = { std::fs::create_dir_all(&base).unwrap(); base.canonicalize().unwrap() };
    for d in [".config/autostart", ".config/tool"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    std::fs::write(base.join(".config/autostart/a.desktop"), "x").unwrap();
    let run = |script: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sqwrt"));
        cmd.env("LC_ALL", "C").current_dir(&base);
        cmd.args(["__sandbox", "--require", "--write"]).arg(base.join(".config")).arg("--write").arg("/dev");
        cmd.arg("--keep").arg(base.join(".config/autostart")).arg("--keep").arg(base.join(".config/systemd"));
        cmd.args(["--", "bash", "-c", script]).output().unwrap().status.success()
    };
    assert!(run("echo y > .config/tool/conf && cat .config/autostart/a.desktop"), "the rest is written, the kept read");
    assert!(!run("echo y > .config/autostart/b.desktop"), "nothing is added to what is kept");
    assert!(!run("echo y >> .config/autostart/a.desktop"), "nor changed");
    assert!(!run("mkdir -p .config/systemd/user"), "a kept folder that is not there cannot be made");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn without_the_network_a_server_still_starts() {
    let dir = std::env::temp_dir();
    let bind = "python3 -c 'import socket; s = socket.socket(); s.bind((\"127.0.0.1\", 0)); s.listen()'";
    let out = sandboxed(&dir, false, bind);
    assert!(out.status.success(), "binding is not connecting: {}", String::from_utf8_lossy(&out.stderr));
}
