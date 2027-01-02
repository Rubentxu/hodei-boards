//! HDB-414 journey: `hodei-boards open` serves one verified local
//! instance per scope from any launch folder, refuses a foreign
//! port without opening it, shuts down after the idle window, and
//! guides first run without writing to the launch directory. The
//! `service` alias reports the real daemon state.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Fixture {
    base: PathBuf,
    home: PathBuf,
    xdg_config: PathBuf,
    xdg_data: PathBuf,
    xdg_state: PathBuf,
    xdg_cache: PathBuf,
    runtime: PathBuf,
    launch: PathBuf,
    project: PathBuf,
}

fn unique_base(tag: &str) -> PathBuf {
    // Short absolute names on purpose: the probe socket path must
    // stay under SUN_LEN even when TMPDIR itself is a long sandbox
    // prefix, so fixtures live under a short /tmp segment.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let base = PathBuf::from("/tmp").join(format!("h414-{tag}-{}-{counter}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create fixture base");
    base
}

fn write_project(root: &Path) {
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"HDB-414 fixture\"\n\
         default_status: \"To Do\"\n\
         statuses: [\"To Do\", \"In Progress\", \"Done\"]\n\
         labels: []\n\
         date_format: \"yyyy-mm-dd\"\n\
         task_prefix: \"TASK\"\n",
    )
    .expect("write project config");
}

fn fixture(tag: &str, with_project: bool) -> Fixture {
    let base = unique_base(tag);
    let fx = Fixture {
        home: base.join("home"),
        xdg_config: base.join("xdg-config"),
        xdg_data: base.join("xdg-data"),
        xdg_state: base.join("xdg-state"),
        xdg_cache: base.join("xdg-cache"),
        runtime: base.join("runtime"),
        launch: base.join("launch"),
        project: base.join("project"),
        base,
    };
    for dir in [
        &fx.home,
        &fx.xdg_config,
        &fx.xdg_data,
        &fx.xdg_state,
        &fx.xdg_cache,
        &fx.runtime,
        &fx.launch,
    ] {
        fs::create_dir_all(dir).expect("create fixture dir");
    }
    if with_project {
        write_project(&fx.project);
    }
    fx
}

fn command(fx: &Fixture, cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    cmd.current_dir(cwd)
        .env("HOME", &fx.home)
        .env("XDG_CONFIG_HOME", &fx.xdg_config)
        .env("XDG_DATA_HOME", &fx.xdg_data)
        .env("XDG_STATE_HOME", &fx.xdg_state)
        .env("XDG_CACHE_HOME", &fx.xdg_cache)
        .env("XDG_RUNTIME_DIR", &fx.runtime)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_SESSION")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    cmd
}

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn http_status_ok(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET /api/status HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut body = String::new();
    let _ = stream.read_to_string(&mut body);
    body.contains("\"initialized\"")
}

fn wait_http(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if http_status_ok(port) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    http_status_ok(port)
}

fn probe_socket(fx: &Fixture) -> PathBuf {
    fx.runtime.join("hodei-boards").join("browser.sock")
}

/// A spawned foreground server whose output lands in files the test
/// can poll, killed on drop so a failed assert never leaks it.
struct Server {
    child: Child,
    stdout_file: PathBuf,
    stderr_file: PathBuf,
}

impl Server {
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => return None,
            }
        }
    }

    fn stdout(&self) -> String {
        fs::read_to_string(&self.stdout_file).unwrap_or_default()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_file).unwrap_or_default()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_open(fx: &Fixture, cwd: &Path, args: &[String], tag: &str) -> Server {
    let logs = fx.base.join("logs");
    fs::create_dir_all(&logs).expect("create logs dir");
    let stdout_file = logs.join(format!("{tag}.out"));
    let stderr_file = logs.join(format!("{tag}.err"));
    let stdout = fs::File::create(&stdout_file).expect("create stdout file");
    let stderr = fs::File::create(&stderr_file).expect("create stderr file");
    let child = command(fx, cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("spawn hodei-boards open");
    Server {
        child,
        stdout_file,
        stderr_file,
    }
}

fn open_args(port: u16, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "open".to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
    ];
    args.extend(extra.iter().map(|value| value.to_string()));
    args
}

#[test]
fn open_twice_reuses_the_verified_instance() {
    let fx = fixture("reuse", true);
    let port = free_port();
    let mut first = spawn_open(&fx, &fx.project, &open_args(port, &[]), "first");
    assert!(
        wait_http(port, Duration::from_secs(15)),
        "first open must serve /api/status; stdout={} stderr={}",
        first.stdout(),
        first.stderr()
    );
    assert!(
        first.stdout().contains(&format!(":{port}")),
        "first open prints its URL: {}",
        first.stdout()
    );

    let socket = probe_socket(&fx);
    assert!(socket.exists(), "probe socket exists at {socket:?}");
    let dir_mode = fs::metadata(socket.parent().expect("socket parent"))
        .expect("socket dir metadata")
        .permissions()
        .mode()
        & 0o777;
    let socket_mode = fs::metadata(&socket)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "runtime dir is owner-only");
    assert_eq!(socket_mode, 0o600, "probe socket is owner-only");

    // A second open from a different folder reuses the instance by
    // probe instead of starting a competing server.
    let second = command(&fx, &fx.launch)
        .args(open_args(port, &["--no-open"]))
        .output()
        .expect("run second open");
    let second_out = String::from_utf8_lossy(&second.stdout).into_owned();
    let second_err = String::from_utf8_lossy(&second.stderr).into_owned();
    assert!(
        second.status.success(),
        "second open reuses: stdout={second_out} stderr={second_err}"
    );
    assert!(
        second_out.contains("already running") && second_out.contains(&format!(":{port}")),
        "second open names the live instance: {second_out}"
    );
    assert!(first.is_running(), "first instance still serves");
    assert!(http_status_ok(port), "instance still answers");

    // A different resolved project refuses instead of hijacking the
    // running instance or silently serving the wrong scope.
    let other_project = fx.base.join("other-project");
    write_project(&other_project);
    let other = command(&fx, &other_project)
        .args(open_args(port, &[]))
        .output()
        .expect("run open for another project");
    assert!(
        !other.status.success(),
        "another scope refuses while the instance serves"
    );
    let other_err = String::from_utf8_lossy(&other.stderr).into_owned();
    assert!(
        other_err.contains("another local instance"),
        "refusal names the running instance: {other_err}"
    );
    assert!(first.is_running(), "first instance untouched by refusal");

    // Even a hard kill leaves only a stale socket the next open
    // reclaims without manual cleanup.
    let _ = first.child.kill();
    let _ = first.child.wait();
    drop(first);
    let mut third = spawn_open(&fx, &fx.project, &open_args(port, &[]), "third");
    assert!(
        wait_http(port, Duration::from_secs(15)),
        "open after a hard kill reclaims the stale socket; stderr={}",
        third.stderr()
    );
    assert!(third.is_running());
}

#[test]
fn open_refuses_a_foreign_port_without_opening_it() {
    let fx = fixture("foreign", true);
    let port = free_port();
    let foreign = TcpListener::bind(("127.0.0.1", port)).expect("bind foreign port");

    let output = command(&fx, &fx.project)
        .args(open_args(port, &[]))
        .output()
        .expect("run open on a foreign port");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "foreign port refuses: {stdout}");
    assert!(
        stderr.contains("already in use"),
        "typed refusal names the conflict: {stderr}"
    );
    assert!(
        !stdout.contains("listening"),
        "no server started on the foreign port: {stdout}"
    );
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "the foreign listener is untouched"
    );
    drop(foreign);
}

#[test]
fn open_idle_shutdown_follows_activity() {
    let fx = fixture("idle", true);
    let port = free_port();
    let mut server = spawn_open(
        &fx,
        &fx.project,
        &open_args(port, &["--idle-seconds", "2"]),
        "idle",
    );
    assert!(
        wait_http(port, Duration::from_secs(15)),
        "idle open must serve; stderr={}",
        server.stderr()
    );

    // Requests inside the window keep the instance alive.
    for _ in 0..6 {
        assert!(http_status_ok(port), "status answers during activity");
        assert!(server.is_running(), "activity holds the instance open");
        std::thread::sleep(Duration::from_millis(300));
    }

    // Silence longer than the window shuts it down cleanly and the
    // probe socket is removed with the claim.
    let status = server
        .wait_exit(Duration::from_secs(8))
        .expect("idle instance exits on its own");
    assert!(status.success(), "idle shutdown is clean: {status}");
    assert!(
        server.stderr().contains("idle"),
        "shutdown reason is reported: {}",
        server.stderr()
    );
    assert!(
        !probe_socket(&fx).exists(),
        "probe socket removed on graceful exit"
    );
}

#[test]
fn open_empty_home_guides_without_writing_the_launch_dir() {
    let fx = fixture("empty", false);
    let port = free_port();
    let mut server = spawn_open(
        &fx,
        &fx.launch,
        &open_args(port, &["--idle-seconds", "1"]),
        "empty",
    );
    let status = server
        .wait_exit(Duration::from_secs(10))
        .expect("empty-home open serves the wizard and idles out");
    assert!(status.success(), "empty-home open exits clean: {status}");

    let stdout = server.stdout();
    for needle in ["create", "open", "connect", "init --personal"] {
        assert!(
            stdout.contains(needle),
            "guidance offers {needle}: {stdout} (stderr: {})",
            server.stderr()
        );
    }
    let launch_entries: Vec<_> = fs::read_dir(&fx.launch).expect("read launch dir").collect();
    assert!(
        launch_entries.is_empty(),
        "nothing written to the launch directory: {launch_entries:?}"
    );
    assert!(
        !fx.launch.join("backlog").exists(),
        "no legacy layout created in the launch directory"
    );
}

#[test]
fn service_status_reports_real_state_and_help_lists_open() {
    let fx = fixture("service", false);

    let status = command(&fx, &fx.launch)
        .args(["service", "status"])
        .output()
        .expect("run service status");
    assert!(
        !status.status.success(),
        "stopped service reports failure, not fake success"
    );
    let stderr = String::from_utf8_lossy(&status.stderr).into_owned();
    assert!(stderr.contains("not running"), "real state: {stderr}");

    let help = command(&fx, &fx.launch)
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout).into_owned();
    assert!(
        help_out.contains("open [--port N]"),
        "help lists open: {help_out}"
    );
    assert!(
        help_out.contains("service status|start|stop"),
        "help lists service: {help_out}"
    );

    let service_help = command(&fx, &fx.launch)
        .arg("service")
        .output()
        .expect("run bare service");
    assert!(service_help.status.success());
    let service_out = String::from_utf8_lossy(&service_help.stdout).into_owned();
    assert!(
        service_out.contains("Usage: hodei-boards daemon"),
        "service delegates to the daemon surface: {service_out}"
    );
}

#[test]
fn personal_init_twice_never_duplicates() {
    let fx = fixture("dupinit", false);
    for attempt in 0..2 {
        // The explicit slug is the identity-bearing retry: the
        // documented contract refuses an existing slug instead of
        // duplicating the project.
        let output = command(&fx, &fx.launch)
            .args(["init", "--personal", "dupproj", "--slug", "dupproj"])
            .output()
            .expect("run init --personal");
        if attempt == 0 {
            assert!(
                output.status.success(),
                "first personal init succeeds: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            assert!(
                !output.status.success(),
                "repeated personal init refuses instead of duplicating"
            );
        }
    }
    let projects = fx.xdg_data.join("hodei").join("boards").join("projects");
    let entries: Vec<_> = fs::read_dir(&projects)
        .expect("read personal projects dir")
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "exactly one managed project after repeated init: {entries:?}"
    );
    let launch_entries: Vec<_> = fs::read_dir(&fx.launch).expect("read launch dir").collect();
    assert!(
        launch_entries.is_empty(),
        "personal init writes nothing to the launch directory"
    );
}

#[test]
fn open_sse_stream_holds_the_instance_then_idle_exits_cleanly() {
    let fx = fixture("sseidle", true);
    let port = free_port();
    let mut server = spawn_open(
        &fx,
        &fx.project,
        &open_args(port, &["--idle-seconds", "2"]),
        "sseidle",
    );
    assert!(
        wait_http(port, Duration::from_secs(15)),
        "sse idle open must serve; stderr={}",
        server.stderr()
    );

    // An open wake stream is a present client: the idle window
    // must not fire while it is connected (HDB-414 H1).
    let mut sse = TcpStream::connect(("127.0.0.1", port)).expect("connect the SSE stream");
    let _ = sse.set_read_timeout(Some(Duration::from_secs(3)));
    sse.write_all(
        b"GET /api/wake/events?actor=idlecheck&cursor=0 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .expect("send the SSE request");
    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !seen.contains("connected") {
        let mut buffer = [0u8; 1024];
        match sse.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => seen.push_str(&String::from_utf8_lossy(&buffer[..read])),
        }
    }
    assert!(seen.contains("connected"), "SSE stream connects: {seen}");

    std::thread::sleep(Duration::from_secs(4));
    assert!(
        server.is_running(),
        "an open stream holds the instance past the idle window; stderr={}",
        server.stderr()
    );
    assert!(
        http_status_ok(port),
        "the instance still accepts new connections (no deaf zombie)"
    );

    // Once the last stream closes, the idle window elapses and
    // the instance exits cleanly without an orphan socket.
    drop(sse);
    let status = server
        .wait_exit(Duration::from_secs(8))
        .expect("idle instance exits after the stream closes");
    assert!(status.success(), "clean exit after stream close: {status}");
    assert!(
        !probe_socket(&fx).exists(),
        "no orphan probe socket after clean exit"
    );
}

#[test]
fn open_refuses_a_lax_mode_socket_instead_of_trusting_it() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    let fx = fixture("laxmode", true);
    let port = free_port();
    let socket = probe_socket(&fx);
    fs::create_dir_all(socket.parent().expect("socket parent")).expect("create runtime dir");
    let listener = UnixListener::bind(&socket).expect("bind the fake probe socket");
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o666))
        .expect("chmod the fake socket lax");
    let _fake_server = std::thread::spawn(move || loop {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let Ok(read_half) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && line.contains("\"probe\"") {
            let mut writer = stream;
            let _ = writer.write_all(
                format!(
                    "{{\"ok\":true,\"op\":\"probe\",\"pid\":999999,\"scope\":\"/fake\",\"url\":\"http://127.0.0.1:{port}\",\"host\":\"127.0.0.1\",\"port\":{port}}}\n"
                )
                .as_bytes(),
            );
            let _ = writer.flush();
        }
    });

    let output = command(&fx, &fx.project)
        .args(open_args(port, &[]))
        .output()
        .expect("run open against a lax-mode socket");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "a lax-mode socket is never reused as a verified instance: {stdout}"
    );
    assert!(
        !stdout.contains("already running") && !stdout.contains("999999"),
        "the fake identity is never trusted: {stdout}"
    );
    assert!(
        stderr.contains("refusing to claim it"),
        "typed refusal names the held socket: {stderr}"
    );
    assert!(
        socket.exists(),
        "the refused open does not delete a socket it does not own"
    );
}
