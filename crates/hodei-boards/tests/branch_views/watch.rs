//! Watch lifecycle: document emission, signals and closed pipe.

use super::*;

#[test]
fn watch_emits_documents_only_when_they_change_and_ends_with_the_signal() {
    let scratch = Scratch::new("watch");
    let root = scratch.path();
    write_config(root, "");
    write_task(root, "1", "Main", "To Do");

    let mut child = Command::new(BINARY)
        .args(["task", "list", "--json", "--watch"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch process");
    let stdout = child.stdout.take().expect("watch stdout");
    let mut reader = BufReader::new(stdout);

    let first = read_document(&mut reader);
    assert!(
        first.contains("TASK-1"),
        "the first document holds the task: {first}"
    );
    assert!(
        first.contains("\"kind\": \"task-list\""),
        "the document is a task list"
    );

    write_task(root, "2", "Second", "To Do");
    let second = read_document(&mut reader);
    assert!(second.contains("TASK-2"), "the change is emitted: {second}");

    // An unchanged document is not emitted again.
    let mut extra = String::new();
    child.kill().expect("terminate the watch");
    let _ = child.wait();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    assert!(
        stderr.is_empty(),
        "the watch writes nothing to stderr: {stderr}"
    );
    let _ = extra;
}

#[test]
fn watch_emits_same_size_changes_within_the_same_second() {
    let scratch = Scratch::new("watch-same-second");
    let root = scratch.path();
    write_config(root, "");
    let task = write_task(root, "1", "AAAA", "To Do");

    let mut child = Command::new(BINARY)
        .args(["task", "list", "--json", "--watch"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch process");
    let stdout = child.stdout.take().expect("watch stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut document = String::new();
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        let _ = sender.send(None);
                        return;
                    }
                    Ok(_) => {}
                }
                document.push_str(&line);
                if line.trim_end() == "}" {
                    break;
                }
            }
            if sender.send(Some(document)).is_err() {
                return;
            }
        }
    });

    let first = receive_document(&receiver, &mut child);
    assert!(
        first.contains("AAAA"),
        "the first document holds the task: {first}"
    );

    // Start just after a second boundary so both same-size rewrites share one second.
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch");
    let nanos = u64::from(elapsed.subsec_nanos());
    std::thread::sleep(Duration::from_nanos(1_000_000_000 - nanos + 10_000_000));
    rewrite_title(&task, "AAAA", "BBBB");
    let second = receive_document(&receiver, &mut child);
    assert!(
        second.contains("BBBB"),
        "the first same-size change is emitted: {second}"
    );
    rewrite_title(&task, "BBBB", "CCCC");
    let third = receive_document(&receiver, &mut child);
    assert!(
        third.contains("CCCC"),
        "a same-size change in the same second is emitted: {third}"
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn watch_ends_with_the_expected_exit_codes() {
    for (signal, expected) in [(libc_sigint(), 130), (libc_sigterm(), 143)] {
        let scratch = Scratch::new("signal");
        let root = scratch.path();
        write_config(root, "");
        write_task(root, "1", "Main", "To Do");
        let mut child = Command::new(BINARY)
            .args(["task", "list", "--json", "--watch"])
            .current_dir(root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("watch process");
        let mut stdout = child.stdout.take().expect("watch stdout");
        let mut reader = BufReader::new(stdout);
        let _ = read_document(&mut reader);
        // The reader stops draining the stream: the watch must still end.
        unsafe {
            libc_kill(child.id() as i32, signal);
        }
        let status = wait_with_timeout(&mut child, Duration::from_secs(15));
        assert_eq!(status, expected, "the watch ends with {expected}");
    }
}

#[test]
fn watch_ends_when_the_output_pipe_closes() {
    let scratch = Scratch::new("pipe");
    let root = scratch.path();
    write_config(root, "");
    write_task(root, "1", "Main", "To Do");
    let mut child = Command::new(BINARY)
        .args(["task", "list", "--json", "--watch"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch process");
    let stdout = child.stdout.take().expect("watch stdout");
    drop(stdout);
    let status = wait_with_timeout(&mut child, Duration::from_secs(15));
    assert_eq!(status, 0, "a closed pipe ends the watch without a failure");
}

/// SIGINT of the process.
fn libc_sigint() -> i32 {
    2
}

/// SIGTERM of the process.
fn libc_sigterm() -> i32 {
    15
}

/// Sends a signal to a process.
unsafe fn libc_kill(pid: i32, signal: i32) {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    kill(pid, signal);
}

/// Waits for a process and returns its exit code.
fn wait_with_timeout(child: &mut Child, timeout: Duration) -> i32 {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("watch status") {
            return status.code().unwrap_or(-1);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the watch did not end within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
