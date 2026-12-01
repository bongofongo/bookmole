//! Automatic sync while the daemon hosts the engine: on each tick it asks the engine whether a
//! sync is due, which runs one if so. The engine decides when; this only asks.

use std::time::Duration;

use bookmole_api::{Api, SyncIfDueDto};
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub const TICK: Duration = Duration::from_secs(10);
/// How long stopping waits for a sync under way before dropping it. A dropped sync loses
/// nothing: what it committed stays, and the next one carries on.
pub const GRACE: Duration = Duration::from_secs(10);

/// The ticking task, aborted when this is dropped.
pub struct AutoSync {
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl AutoSync {
    pub fn start(api: Api, every: Duration) -> AutoSync {
        let (stop, mut stopped) = watch::channel(false);
        let task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    _ = stopped.changed() => return,
                    _ = tick.tick() => {}
                }
                match api.sync_if_due().await {
                    Ok(SyncIfDueDto::Ran { outcome }) => tracing::info!(
                        sent = outcome.sent,
                        received = outcome.received,
                        "synced automatically"
                    ),
                    Ok(_) => {}
                    Err(error) => tracing::warn!(
                        code = ?error.code,
                        "an automatic sync failed; the engine tries again later"
                    ),
                }
            }
        });
        AutoSync {
            stop,
            task: Some(task),
        }
    }

    /// Stops ticking: at once between syncs, or once the sync under way ends, dropping it after
    /// `grace`.
    pub async fn stop(mut self, grace: Duration) {
        self.stop.send_replace(true);
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            tracing::warn!("stopped a sync under way; the next sync carries on from it");
            task.abort();
            task.await.ok();
        }
    }
}

impl Drop for AutoSync {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use bookmole::test_server::TestServer;
    use bookmole_api::BookDto;

    async fn synced_library(dir: &std::path::Path, url: &str) -> Api {
        let api = Api::open(dir).await.expect("open");
        api.save_book(BookDto {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .expect("save");
        api.create_sync_library(url, "Study").await.expect("create");
        api
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let waited = tokio::time::timeout(Duration::from_secs(20), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "{what} never happened");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_tick_runs_a_due_sync() {
        let server = TestServer::default();
        let http = server.serve().expect("serve");
        let dir = tempfile::tempdir().expect("tempdir");
        let api = synced_library(dir.path(), &http.url()).await;
        assert_eq!(server.log_len(), 0);

        let ticking = AutoSync::start(api.clone(), Duration::from_millis(50));
        until("an automatic sync", || server.log_len() > 0).await;
        ticking.stop(GRACE).await;
        let schedule = api.sync_schedule().await.expect("schedule");
        assert!(!schedule.running);
        assert!(matches!(
            api.sync_if_due().await.expect("ask"),
            SyncIfDueDto::NotDue { .. }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopping_drops_a_sync_under_way_and_the_next_sends_everything() {
        let server = TestServer::default();
        let http = server.serve().expect("serve");
        let dir = tempfile::tempdir().expect("tempdir");
        let api = synced_library(dir.path(), &http.url()).await;

        server.hold_on("append");
        let ticking = AutoSync::start(api.clone(), Duration::from_millis(50));
        tokio::time::timeout(Duration::from_secs(20), server.held())
            .await
            .expect("the sync reached the server");
        ticking.stop(Duration::from_millis(100)).await;
        assert_eq!(server.log_len(), 0);
        server.release();
        assert!(!api.sync_schedule().await.expect("schedule").running);

        let SyncIfDueDto::Ran { outcome } = api.sync_if_due().await.expect("ask") else {
            panic!("still due: the dropped sync ended nothing");
        };
        assert!(outcome.sent);
        assert!(server.log_len() > 0);
    }
}
