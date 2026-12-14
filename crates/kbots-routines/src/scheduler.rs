use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use kbots_core::{Result, format_rfc3339, parse_rfc3339};
use kbots_db::{DbPool, RoutineRow, RoutineRunRow, repos};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::schedule::compute_next_cron_utc;

#[derive(Debug, Clone)]
pub struct RoutineExecutionOutcome {
    pub status: String, // succeeded | failed | timed_out
    pub thread_id: Option<String>,
    pub summary: Option<String>,
    pub error_message: Option<String>,
}

/// Callback implemented by `kbots-server` to actually run a routine prompt on its bot
/// (acquiring the per-bot Computer queue + sandbox lease + invoking AgentHarness with timeout).
#[async_trait]
pub trait RoutineExecutor: Send + Sync {
    async fn execute_routine_run(
        &self,
        routine: &RoutineRow,
        run: &RoutineRunRow,
    ) -> RoutineExecutionOutcome;
}

pub struct RoutineScheduler {
    db: DbPool,
    executor: Arc<dyn RoutineExecutor>,
    wakeup: Arc<Notify>,
    shutdown: CancellationToken,
}

impl RoutineScheduler {
    pub fn new(db: DbPool, executor: Arc<dyn RoutineExecutor>) -> Self {
        Self {
            db,
            executor,
            wakeup: Arc::new(Notify::new()),
            shutdown: CancellationToken::new(),
        }
    }

    pub fn notify_change(&self) {
        self.wakeup.notify_one();
    }

    pub fn shutdown(&self) {
        self.shutdown.cancel();
        self.wakeup.notify_waiters();
    }

    /// Startup crash recovery:
    /// 1. Mark any orphaned `routine_runs.status = 'running'` -> `interrupted`.
    /// 2. Drain and dispatch all persisted `routine_runs.status = 'queued'`.
    pub async fn recover_and_drain_on_startup(self: &Arc<Self>) -> Result<(u64, usize)> {
        let interrupted = repos::reconcile_orphaned_running_routine_runs(&self.db).await?;
        let drained = self.dispatch_queued_runs().await?;
        if interrupted > 0 || drained > 0 {
            tracing::info!(
                target: "kbots_routines::scheduler",
                interrupted_runs = interrupted,
                drained_queued_runs = drained,
                "routine scheduler completed startup recovery"
            );
        }
        Ok((interrupted, drained))
    }

    /// Claims all due routines (`next_run_at <= now`) atomically and spawns execution for queued runs.
    pub async fn tick_once(self: &Arc<Self>) -> Result<usize> {
        let now = Utc::now();
        let now_str = format_rfc3339(now);
        let due = repos::list_due_routines(&self.db, &now_str).await?;

        for routine in due {
            let scheduled_for = routine
                .next_run_at
                .clone()
                .unwrap_or_else(|| now_str.clone());
            let (next_run_at, disable) = match routine.trigger_type.as_str() {
                "cron" => {
                    let base = parse_rfc3339(&scheduled_for).unwrap_or(now).max(now);
                    let next = routine
                        .cron_expr
                        .as_deref()
                        .and_then(|expr| compute_next_cron_utc(expr, &routine.timezone, base).ok())
                        .map(format_rfc3339);
                    (next, false)
                }
                "once" => (None, true),
                _ => (None, false),
            };

            let _ = repos::claim_scheduled_routine_run(
                &self.db,
                &routine,
                &scheduled_for,
                next_run_at.as_deref(),
                disable,
            )
            .await;
            tracing::info!(
                target: "kbots_routines::scheduler",
                workspace_id = %routine.workspace_id,
                routine_id = %routine.id,
                bot_id = %routine.bot_id,
                trigger_type = %routine.trigger_type,
                scheduled_for = %scheduled_for,
                next_run_at = ?next_run_at,
                "claimed due scheduled routine"
            );
        }

        self.dispatch_queued_runs().await
    }

    /// Queries all persisted `routine_runs` with `status = 'queued'` and spawns background execution
    /// respecting per-routine concurrency locks (`skipped_locked`).
    pub async fn dispatch_queued_runs(self: &Arc<Self>) -> Result<usize> {
        let queued = repos::list_queued_routine_runs(&self.db).await?;
        let mut dispatched = 0;

        for run in queued {
            let acquired =
                repos::try_mark_routine_run_running(&self.db, &run.id, &run.routine_id).await?;
            if !acquired {
                tracing::debug!(
                    target: "kbots_routines::scheduler",
                    workspace_id = %run.workspace_id,
                    routine_id = %run.routine_id,
                    run_id = %run.id,
                    "skipped queued routine run (routine lock held by active run)"
                );
                continue;
            }
            dispatched += 1;
            tracing::debug!(
                target: "kbots_routines::scheduler",
                workspace_id = %run.workspace_id,
                routine_id = %run.routine_id,
                run_id = %run.id,
                bot_id = %run.bot_id,
                "dispatched routine run"
            );
            let db = self.db.clone();
            let exec = self.executor.clone();
            let wakeup = self.wakeup.clone();
            tokio::spawn(async move {
                let routine =
                    match repos::get_routine(&db, &run.workspace_id, &run.routine_id).await {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = repos::finish_routine_run(
                                &db,
                                &run.id,
                                "failed",
                                run.thread_id.as_deref(),
                                None,
                                Some(&format!("routine lookup failed: {e}")),
                            )
                            .await;
                            return;
                        }
                    };

                let outcome = exec.execute_routine_run(&routine, &run).await;
                let _ = repos::finish_routine_run(
                    &db,
                    &run.id,
                    &outcome.status,
                    outcome.thread_id.as_deref(),
                    outcome.summary.as_deref(),
                    outcome.error_message.as_deref(),
                )
                .await;
                wakeup.notify_one();
            });
        }

        Ok(dispatched)
    }

    pub fn spawn_daemon(self: &Arc<Self>) -> JoinHandle<()> {
        let sched = self.clone();
        tokio::spawn(async move {
            if let Err(e) = sched.recover_and_drain_on_startup().await {
                tracing::warn!(error = %e, "routine scheduler startup recovery error");
            }
            loop {
                if sched.shutdown.is_cancelled() {
                    break;
                }
                if let Err(e) = sched.tick_once().await {
                    tracing::warn!(error = %e, "routine scheduler tick error");
                }

                let sleep_dur = match repos::next_scheduled_routine_time(&sched.db).await {
                    Ok(Some(ts)) => match parse_rfc3339(&ts) {
                        Ok(next_dt) => {
                            let diff = next_dt.signed_duration_since(Utc::now());
                            if diff <= chrono::Duration::zero() {
                                Duration::from_millis(50)
                            } else {
                                diff.to_std()
                                    .unwrap_or(Duration::from_secs(30))
                                    .min(Duration::from_secs(30))
                            }
                        }
                        Err(_) => Duration::from_secs(15),
                    },
                    _ => Duration::from_secs(15),
                };

                tokio::select! {
                    _ = sched.shutdown.cancelled() => break,
                    _ = sched.wakeup.notified() => {},
                    _ = tokio::time::sleep(sleep_dur) => {},
                }
            }
        })
    }
}
