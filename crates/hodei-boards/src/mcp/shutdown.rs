//! Shutdown on platform signals.

/// Ends the server with a success code when the platform asks for a shutdown.
pub(super) fn install_signal_handlers() {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut interrupt, mut terminate, mut hangup, mut pipe) = runtime.block_on(async {
            use tokio::signal::unix::{signal, SignalKind};
            (
                signal(SignalKind::interrupt()).ok(),
                signal(SignalKind::terminate()).ok(),
                signal(SignalKind::hangup()).ok(),
                signal(SignalKind::pipe()).ok(),
            )
        });
        let _ = ready_sender.send(());
        runtime.block_on(async move {
            tokio::select! {
                _ = wait_for_signal(interrupt.as_mut()) => {}
                _ = wait_for_signal(terminate.as_mut()) => {}
                _ = wait_for_signal(hangup.as_mut()) => {}
                _ = wait_for_signal(pipe.as_mut()) => {}
            }
            std::process::exit(0);
        });
    });
    let _ = ready_receiver.recv();
}

/// Waits for one signal of the platform.
async fn wait_for_signal(stream: Option<&mut tokio::signal::unix::Signal>) {
    match stream {
        Some(stream) => {
            stream.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}
