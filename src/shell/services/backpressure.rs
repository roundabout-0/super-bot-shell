#![allow(dead_code)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};

use crate::shell::context::ShellHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    High,
    Normal,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackpressureError {
    QueueFull(Priority),
    Closed,
}

impl fmt::Display for BackpressureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull(priority) => {
                write!(f, "HTTP backpressure queue full for priority {priority:?}")
            }
            Self::Closed => write!(f, "HTTP backpressure dispatcher is closed"),
        }
    }
}

impl std::error::Error for BackpressureError {}

#[derive(Clone, Debug)]
pub struct DispatcherConfig {
    pub high_capacity: usize,
    pub normal_capacity: usize,
    pub low_capacity: usize,
    /// Dedicated fast-lane worker permits for `Priority::High` (never blocked by Normal/Low).
    pub high_concurrency: usize,
    /// Worker permits shared by `Priority::Normal` and `Priority::Low` (strictly biased to Normal).
    pub background_concurrency: usize,
    /// Max time to drain remaining queued High/Normal jobs during shell shutdown.
    pub shutdown_drain_timeout: Duration,
}

impl Default for DispatcherConfig {
    fn default() -> Self {
        Self {
            high_capacity: 128,
            normal_capacity: 512,
            low_capacity: 1024,
            high_concurrency: 2,
            background_concurrency: 4,
            shutdown_drain_timeout: Duration::from_secs(5),
        }
    }
}

/// Strongly-typed, bounded 3-lane priority HTTP backpressure dispatcher for a module.
///
/// Guarantees:
/// - Bounded RAM across High / Normal / Low lanes.
/// - Non-blocking `try_submit` for Discord event bus handlers (never causes `RecvError::Lagged`).
/// - Dedicated fast-lane concurrency for `Priority::High` (zero head-of-line blocking).
/// - Permit acquired before dequeue so `Normal` strictly preempts `Low` and capacity is exact.
pub struct PriorityDispatcher<J> {
    high_tx: mpsc::Sender<J>,
    normal_tx: mpsc::Sender<J>,
    low_tx: mpsc::Sender<J>,
}

impl<J> Clone for PriorityDispatcher<J> {
    fn clone(&self) -> Self {
        Self {
            high_tx: self.high_tx.clone(),
            normal_tx: self.normal_tx.clone(),
            low_tx: self.low_tx.clone(),
        }
    }
}

impl<J: Send + 'static> PriorityDispatcher<J> {
    pub fn spawn<F, Fut>(
        config: DispatcherConfig,
        shell: ShellHandle,
        handler: F,
    ) -> (Self, JoinHandle<()>)
    where
        F: Fn(ShellHandle, J) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let shutdown = shell.shutdown_signal();
        let shared_handler = Arc::new(handler);
        Self::spawn_with_shutdown(config, shutdown, move |job| {
            let shell_clone = shell.clone();
            let handler_clone = Arc::clone(&shared_handler);
            async move {
                handler_clone(shell_clone, job).await;
            }
        })
    }

    pub fn spawn_with_shutdown<F, Fut>(
        config: DispatcherConfig,
        shutdown: watch::Receiver<bool>,
        handler: F,
    ) -> (Self, JoinHandle<()>)
    where
        F: Fn(J) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (high_tx, high_rx) = mpsc::channel(config.high_capacity.max(1));
        let (normal_tx, normal_rx) = mpsc::channel(config.normal_capacity.max(1));
        let (low_tx, low_rx) = mpsc::channel(config.low_capacity.max(1));

        let high_conc = config.high_concurrency.clamp(1, 1024) as u32;
        let bg_conc = config.background_concurrency.clamp(1, 1024) as u32;
        let drain_timeout = config.shutdown_drain_timeout;

        let shared_handler = Arc::new(handler);

        let high_handle = tokio::spawn(run_high_lane(
            high_rx,
            high_conc,
            drain_timeout,
            Arc::clone(&shared_handler),
            shutdown.clone(),
        ));

        let bg_handle = tokio::spawn(run_background_lanes(
            normal_rx,
            low_rx,
            bg_conc,
            drain_timeout,
            shared_handler,
            shutdown,
        ));

        let supervisor = tokio::spawn(async move {
            let mut abort_guard = AbortLanesGuard {
                high: high_handle.abort_handle(),
                bg: bg_handle.abort_handle(),
                armed: true,
            };
            let (high_res, bg_res) = tokio::join!(high_handle, bg_handle);
            abort_guard.armed = false;
            if let Err(err) = high_res {
                tracing::error!(error = %err, "High-priority HTTP lane task panicked or aborted");
            }
            if let Err(err) = bg_res {
                tracing::error!(error = %err, "Background HTTP lane task panicked or aborted");
            }
        });

        let dispatcher = Self {
            high_tx,
            normal_tx,
            low_tx,
        };

        (dispatcher, supervisor)
    }

    /// Non-blocking submission for Discord event listener loops.
    /// Returns `Err(BackpressureError::QueueFull(priority))` immediately if saturated.
    pub fn try_submit(&self, priority: Priority, job: J) -> Result<(), BackpressureError> {
        let sender = match priority {
            Priority::High => &self.high_tx,
            Priority::Normal => &self.normal_tx,
            Priority::Low => &self.low_tx,
        };

        sender.try_send(job).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => BackpressureError::QueueFull(priority),
            mpsc::error::TrySendError::Closed(_) => BackpressureError::Closed,
        })
    }

    /// Awaiting submission for API handlers or background tasks that prefer backpressure over dropping.
    pub async fn submit(&self, priority: Priority, job: J) -> Result<(), BackpressureError> {
        let sender = match priority {
            Priority::High => &self.high_tx,
            Priority::Normal => &self.normal_tx,
            Priority::Low => &self.low_tx,
        };

        sender
            .send(job)
            .await
            .map_err(|_| BackpressureError::Closed)
    }

    /// Returns current queued job counts: `(high, normal, low)`.
    pub fn queue_depths(&self) -> (usize, usize, usize) {
        (
            self.high_tx
                .max_capacity()
                .saturating_sub(self.high_tx.capacity()),
            self.normal_tx
                .max_capacity()
                .saturating_sub(self.normal_tx.capacity()),
            self.low_tx
                .max_capacity()
                .saturating_sub(self.low_tx.capacity()),
        )
    }
}

struct AbortLanesGuard {
    high: AbortHandle,
    bg: AbortHandle,
    armed: bool,
}

impl Drop for AbortLanesGuard {
    fn drop(&mut self) {
        if self.armed {
            self.high.abort();
            self.bg.abort();
        }
    }
}

fn reap_finished(tasks: &mut JoinSet<()>, lane: &'static str) {
    while let Some(res) = tasks.try_join_next() {
        if let Err(err) = res {
            tracing::error!(lane, error = %err, "HTTP dispatcher job panicked or aborted");
        }
    }
}

async fn acquire_permit_or_shutdown(
    sem: &Arc<Semaphore>,
    shutdown: &mut watch::Receiver<bool>,
) -> Option<OwnedSemaphorePermit> {
    loop {
        if *shutdown.borrow() {
            return None;
        }
        tokio::select! {
            res = shutdown.changed() => {
                match res {
                    Ok(()) if !*shutdown.borrow() => continue,
                    _ => return None,
                }
            }
            res = Arc::clone(sem).acquire_owned() => return res.ok(),
        }
    }
}

async fn run_high_lane<J, F, Fut>(
    mut high_rx: mpsc::Receiver<J>,
    concurrency: u32,
    drain_timeout: Duration,
    handler: Arc<F>,
    mut shutdown: watch::Receiver<bool>,
) where
    J: Send + 'static,
    F: Fn(J) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let sem = Arc::new(Semaphore::new(concurrency as usize));
    let mut tasks = JoinSet::new();

    loop {
        reap_finished(&mut tasks, "high");

        let Some(permit) = acquire_permit_or_shutdown(&sem, &mut shutdown).await else {
            break;
        };

        if *shutdown.borrow() {
            drop(permit);
            break;
        }

        let maybe_job = tokio::select! {
            res = shutdown.changed() => {
                match res {
                    Ok(()) if !*shutdown.borrow() => continue,
                    _ => break,
                }
            }
            item = high_rx.recv() => item,
        };

        let Some(job) = maybe_job else {
            break;
        };

        let handler_clone = Arc::clone(&handler);
        tasks.spawn(async move {
            let _permit = permit;
            handler_clone(job).await;
        });
    }

    high_rx.close();
    let drain_work = async {
        while let Some(job) = high_rx.recv().await {
            spawn_with_permit(&sem, &mut tasks, &handler, job, "high").await;
        }
        while let Some(res) = tasks.join_next().await {
            if let Err(err) = res {
                tracing::error!(lane = "high", error = %err, "HTTP dispatcher job panicked or aborted");
            }
        }
    };

    if tokio::time::timeout(drain_timeout, drain_work)
        .await
        .is_err()
    {
        tracing::warn!(
            "High-priority HTTP lane timed out draining remaining jobs on shutdown; aborting remaining tasks"
        );
        tasks.abort_all();
    }
}

async fn run_background_lanes<J, F, Fut>(
    mut normal_rx: mpsc::Receiver<J>,
    mut low_rx: mpsc::Receiver<J>,
    concurrency: u32,
    drain_timeout: Duration,
    handler: Arc<F>,
    mut shutdown: watch::Receiver<bool>,
) where
    J: Send + 'static,
    F: Fn(J) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let sem = Arc::new(Semaphore::new(concurrency as usize));
    let mut tasks = JoinSet::new();
    let mut normal_open = true;
    let mut low_open = true;

    while normal_open || low_open {
        reap_finished(&mut tasks, "background");

        let Some(permit) = acquire_permit_or_shutdown(&sem, &mut shutdown).await else {
            break;
        };

        if *shutdown.borrow() {
            drop(permit);
            break;
        }

        let maybe_job = tokio::select! {
            biased;

            res = shutdown.changed() => {
                match res {
                    Ok(()) if !*shutdown.borrow() => continue,
                    _ => break,
                }
            }
            item = normal_rx.recv(), if normal_open => {
                match item {
                    Some(job) => Some(job),
                    None => {
                        normal_open = false;
                        continue;
                    }
                }
            }
            item = low_rx.recv(), if low_open => {
                match item {
                    Some(job) => Some(job),
                    None => {
                        low_open = false;
                        continue;
                    }
                }
            }
        };

        if let Some(job) = maybe_job {
            let handler_clone = Arc::clone(&handler);
            tasks.spawn(async move {
                let _permit = permit;
                handler_clone(job).await;
            });
        }
    }

    normal_rx.close();
    low_rx.close();

    let drain_work = async {
        while let Some(job) = normal_rx.recv().await {
            spawn_with_permit(&sem, &mut tasks, &handler, job, "background").await;
        }
        while let Some(res) = tasks.join_next().await {
            if let Err(err) = res {
                tracing::error!(lane = "background", error = %err, "HTTP dispatcher job panicked or aborted");
            }
        }
    };

    if tokio::time::timeout(drain_timeout, drain_work)
        .await
        .is_err()
    {
        tracing::warn!(
            "Background HTTP lane timed out waiting for in-flight jobs on shutdown; aborting remaining tasks"
        );
        tasks.abort_all();
    }
}

async fn spawn_with_permit<J, F, Fut>(
    sem: &Arc<Semaphore>,
    tasks: &mut JoinSet<()>,
    handler: &Arc<F>,
    job: J,
    lane: &'static str,
) where
    J: Send + 'static,
    F: Fn(J) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    reap_finished(tasks, lane);
    let Ok(permit) = Arc::clone(sem).acquire_owned().await else {
        return;
    };

    let handler_clone = Arc::clone(handler);
    tasks.spawn(async move {
        let _permit = permit;
        handler_clone(job).await;
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use tokio::sync::Notify;

    use super::*;

    #[tokio::test]
    async fn try_submit_returns_queue_full_when_saturated() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let gate = Arc::new(Notify::new());
        let first_entered = Arc::new(Notify::new());

        let gate_clone = Arc::clone(&gate);
        let entered_clone = Arc::clone(&first_entered);

        let (disp, handle) = PriorityDispatcher::spawn_with_shutdown(
            DispatcherConfig {
                high_capacity: 4,
                normal_capacity: 4,
                low_capacity: 2,
                high_concurrency: 1,
                background_concurrency: 1,
                shutdown_drain_timeout: Duration::from_secs(1),
            },
            shutdown_rx,
            move |_job: u32| {
                let g = Arc::clone(&gate_clone);
                let e = Arc::clone(&entered_clone);
                async move {
                    e.notify_one();
                    g.notified().await;
                }
            },
        );

        // 1st job takes the single background permit and blocks on gate
        disp.try_submit(Priority::Low, 1).unwrap();
        first_entered.notified().await;

        // Fill exact low_capacity = 2 (no extra hidden slot)
        disp.try_submit(Priority::Low, 2).unwrap();
        disp.try_submit(Priority::Low, 3).unwrap();
        assert_eq!(disp.queue_depths().2, 2);

        // 4th must reject with QueueFull(Low)
        let err = disp.try_submit(Priority::Low, 4).unwrap_err();
        assert_eq!(err, BackpressureError::QueueFull(Priority::Low));

        gate.notify_waiters();
        let _ = shutdown_tx.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn normal_lane_strictly_preempts_low_lane_when_saturated() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let gate = Arc::new(Notify::new());
        let blocker_entered = Arc::new(Notify::new());
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let gate_c = Arc::clone(&gate);
        let entered_c = Arc::clone(&blocker_entered);
        let order_c = Arc::clone(&order);

        let (disp, handle) = PriorityDispatcher::spawn_with_shutdown(
            DispatcherConfig {
                high_capacity: 2,
                normal_capacity: 2,
                low_capacity: 2,
                high_concurrency: 1,
                background_concurrency: 1,
                shutdown_drain_timeout: Duration::from_secs(1),
            },
            shutdown_rx,
            move |label: &'static str| {
                let g = Arc::clone(&gate_c);
                let e = Arc::clone(&entered_c);
                let o = Arc::clone(&order_c);
                async move {
                    if label == "blocker" {
                        e.notify_one();
                        g.notified().await;
                    } else {
                        o.lock().unwrap().push(label);
                    }
                }
            },
        );

        disp.try_submit(Priority::Low, "blocker").unwrap();
        blocker_entered.notified().await;

        // Low arrives first while permit is busy, Normal arrives second.
        disp.try_submit(Priority::Low, "low").unwrap();
        disp.try_submit(Priority::Normal, "normal").unwrap();

        gate.notify_waiters();
        let _ = shutdown_tx.send(true);
        handle.await.unwrap();

        // With permit-before-recv, Normal MUST be dequeued first (Low is discarded on shutdown).
        let seen = order.lock().unwrap();
        assert_eq!(seen.first().copied(), Some("normal"));
    }

    #[tokio::test]
    async fn dropping_shutdown_sender_exits_cleanly() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_disp, handle) = PriorityDispatcher::spawn_with_shutdown(
            DispatcherConfig::default(),
            shutdown_rx,
            |_job: u32| async {},
        );

        drop(shutdown_tx);
        tokio::time::timeout(Duration::from_millis(500), handle)
            .await
            .expect("dispatcher spun instead of exiting when shutdown_tx dropped")
            .unwrap();
    }

    #[tokio::test]
    async fn high_lane_runs_immediately_even_when_background_lane_is_jammed() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let bg_block = Arc::new(Notify::new());
        let bg_started = Arc::new(Notify::new());
        let high_done = Arc::new(Notify::new());

        let bg_block_c = Arc::clone(&bg_block);
        let bg_started_c = Arc::clone(&bg_started);
        let high_done_c = Arc::clone(&high_done);

        let (disp, handle) = PriorityDispatcher::spawn_with_shutdown(
            DispatcherConfig {
                high_capacity: 4,
                normal_capacity: 4,
                low_capacity: 4,
                high_concurrency: 1,
                background_concurrency: 1,
                shutdown_drain_timeout: Duration::from_secs(1),
            },
            shutdown_rx,
            move |is_high: bool| {
                let b = Arc::clone(&bg_block_c);
                let s = Arc::clone(&bg_started_c);
                let h = Arc::clone(&high_done_c);
                async move {
                    if is_high {
                        h.notify_one();
                    } else {
                        s.notify_one();
                        b.notified().await;
                    }
                }
            },
        );

        disp.try_submit(Priority::Low, false).unwrap();
        bg_started.notified().await;

        disp.try_submit(Priority::High, true).unwrap();
        tokio::time::timeout(Duration::from_millis(200), high_done.notified())
            .await
            .expect("high lane stalled by jammed background lane");

        bg_block.notify_waiters();
        let _ = shutdown_tx.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn graceful_shutdown_drains_queued_high_and_normal_jobs() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let executed = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let exec_clone = Arc::clone(&executed);

        let (disp, handle) = PriorityDispatcher::spawn_with_shutdown(
            DispatcherConfig {
                high_capacity: 8,
                normal_capacity: 8,
                low_capacity: 8,
                high_concurrency: 2,
                background_concurrency: 2,
                shutdown_drain_timeout: Duration::from_secs(2),
            },
            shutdown_rx,
            move |label: &'static str| {
                let list = Arc::clone(&exec_clone);
                async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    list.lock().unwrap().push(label);
                }
            },
        );

        disp.try_submit(Priority::High, "h1").unwrap();
        disp.try_submit(Priority::Normal, "n1").unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;

        let _ = shutdown_tx.send(true);
        handle.await.unwrap();

        let done = executed.lock().unwrap();
        assert!(done.contains(&"h1"));
        assert!(done.contains(&"n1"));
    }

    #[tokio::test]
    async fn resending_false_does_not_disable_shutdown_watch_when_saturated() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let gate = Arc::new(Notify::new());
        let entered = Arc::new(Notify::new());
        let gate_c = Arc::clone(&gate);
        let entered_c = Arc::clone(&entered);

        let (disp, handle) = PriorityDispatcher::spawn_with_shutdown(
            DispatcherConfig {
                high_capacity: 2,
                normal_capacity: 2,
                low_capacity: 2,
                high_concurrency: 1,
                background_concurrency: 1,
                shutdown_drain_timeout: Duration::from_millis(100),
            },
            shutdown_rx,
            move |_job: u32| {
                let g = Arc::clone(&gate_c);
                let e = Arc::clone(&entered_c);
                async move {
                    e.notify_one();
                    g.notified().await;
                }
            },
        );

        disp.try_submit(Priority::Low, 1).unwrap();
        entered.notified().await;

        // Sending false while the single permit is held used to drop the shutdown branch permanently.
        let _ = shutdown_tx.send(false);
        tokio::task::yield_now().await;

        let _ = shutdown_tx.send(true);
        tokio::time::timeout(Duration::from_millis(500), handle)
            .await
            .expect("dispatcher hung after false then true shutdown signal")
            .unwrap();
    }
}
