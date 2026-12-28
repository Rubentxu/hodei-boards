//! Per-project worker registry (HDB-182): the `Shared` impl
//! that lazily spawns one worker per project key behind the
//! private socket, so a slow project's queue never holds up
//! another project's. Extracted verbatim from `daemon/mod.rs`;
//! the worker loop itself lives in [`super::transport`].

use std::sync::Arc;

use super::lifecycle::Shared;
use super::transport::WorkerRequest;

impl Shared {
    pub(crate) async fn worker_for(
        self: &Arc<Self>,
        project: &str,
    ) -> tokio::sync::mpsc::Sender<WorkerRequest> {
        {
            let workers = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(sender) = workers.get(project) {
                return sender.clone();
            }
        }
        let (sender, receiver) = tokio::sync::mpsc::channel(4096);
        self.workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(project.to_string(), sender.clone());
        let shared = Arc::clone(self);
        let owned_project = project.to_string();
        tokio::spawn(super::transport::run_worker(
            owned_project,
            receiver,
            shared,
        ));
        sender
    }
}
