use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, ConversationHistoryItem, CoreError,
    HarnessAvailability, HarnessSessionRef, HostSecurityPolicy, McpServerConfig,
    ProbeHarnessRequest, Result, SecretCipher,
};
use kbots_db::{BotRow, DbPool, MessageRow, NotificationRow, ThreadRow, repos};
use kbots_emulators::EmulatorAgentHarness;
use kbots_harness::OAuthManager;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use utoipa::ToSchema;

use crate::mentions::resolve_team_mentions;

const MAX_REPLAY_EVENTS: usize = 4096;
const STREAM_BROADCAST_CAPACITY: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SequencedSseEvent {
    pub seq: u64,
    pub event: String,
    pub thread_id: String,
    pub message_id: String,
    pub data: serde_json::Value,
}

struct ThreadStreamInner {
    next_seq: u64,
    history: VecDeque<SequencedSseEvent>,
    tx: broadcast::Sender<SequencedSseEvent>,
}

pub struct ThreadStreamSubscription {
    pub replay: Vec<SequencedSseEvent>,
    pub rx: broadcast::Receiver<SequencedSseEvent>,
    pub effective_last_sent: u64,
    pub sequence_reset: bool,
}

pub struct ThreadStreamHub {
    inner: Mutex<ThreadStreamInner>,
    closed: CancellationToken,
}

impl Default for ThreadStreamHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ThreadStreamHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(STREAM_BROADCAST_CAPACITY);
        Self {
            inner: Mutex::new(ThreadStreamInner {
                next_seq: 1,
                history: VecDeque::with_capacity(256),
                tx,
            }),
            closed: CancellationToken::new(),
        }
    }

    pub fn close(&self) {
        self.closed.cancel();
    }

    pub fn closed_token(&self) -> CancellationToken {
        self.closed.clone()
    }

    pub async fn publish(
        &self,
        event: &str,
        thread_id: &str,
        message_id: &str,
        data: serde_json::Value,
    ) -> SequencedSseEvent {
        let mut guard = self.inner.lock().await;
        let seq = guard.next_seq;
        guard.next_seq += 1;
        let ev = SequencedSseEvent {
            seq,
            event: event.to_string(),
            thread_id: thread_id.to_string(),
            message_id: message_id.to_string(),
            data,
        };
        if guard.history.len() >= MAX_REPLAY_EVENTS {
            guard.history.pop_front();
        }
        guard.history.push_back(ev.clone());
        let _ = guard.tx.send(ev.clone());
        ev
    }

    pub async fn subscribe(
        &self,
        last_event_id: Option<u64>,
    ) -> (
        Vec<SequencedSseEvent>,
        broadcast::Receiver<SequencedSseEvent>,
    ) {
        let sub = self.subscribe_with_reset_check(last_event_id).await;
        (sub.replay, sub.rx)
    }

    pub async fn subscribe_with_reset_check(
        &self,
        last_event_id: Option<u64>,
    ) -> ThreadStreamSubscription {
        let guard = self.inner.lock().await;
        let rx = guard.tx.subscribe();
        let current_max_seq = guard.next_seq.saturating_sub(1);
        let (effective_last_sent, sequence_reset) = match last_event_id {
            Some(after) if after > current_max_seq => (0, true),
            Some(after) => (after, false),
            None => (0, false),
        };
        let replay = if effective_last_sent == 0 {
            guard.history.iter().cloned().collect()
        } else {
            guard
                .history
                .iter()
                .filter(|e| e.seq > effective_last_sent)
                .cloned()
                .collect()
        };
        ThreadStreamSubscription {
            replay,
            rx,
            effective_last_sent,
            sequence_reset,
        }
    }

    pub async fn replay_since(&self, after: u64) -> Vec<SequencedSseEvent> {
        let guard = self.inner.lock().await;
        guard
            .history
            .iter()
            .filter(|e| e.seq > after)
            .cloned()
            .collect()
    }
}

#[derive(Clone)]
struct ActiveThreadTurn {
    message_id: String,
    bot_id: String,
    cancel: CancellationToken,
}

/// Result of preparing turn-scoped MCP servers and optional sandbox resources.
pub struct PreparedTurnContext {
    pub mcp_servers: Vec<McpServerConfig>,
    pub lease: Option<Box<dyn Send + Sync>>,
    pub system_context_note: Option<String>,
    pub computer_unavailable_reason: Option<String>,
}

/// Optional hook invoked right before an agent turn executes to optionally wake the bot's
/// sandbox, hold an active lease, and assemble injected MCP servers (Cua + Internal kbots + Integrations).
#[async_trait::async_trait]
pub trait TurnContextHook: Send + Sync {
    async fn prepare_turn(
        &self,
        workspace_id: &str,
        bot: &BotRow,
        thread_id: &str,
        team_id: Option<&str>,
        turn_id: &str,
        user_message: &str,
    ) -> Result<PreparedTurnContext>;
}

/// Resolves an `AgentHarness` for a given bot (Rig embedded runtime in production,
/// `EmulatorAgentHarness` when running in `--emulator-mode`).
#[async_trait::async_trait]
pub trait HarnessResolver: Send + Sync {
    async fn resolve(&self, bot: &BotRow) -> Result<(String, Arc<dyn AgentHarness>)>;
    async fn probe_all(&self, workspace_id: &str) -> Vec<HarnessAvailability>;
    async fn probe_rig(
        &self,
        workspace_id: &str,
        req: &ProbeHarnessRequest,
    ) -> Result<HarnessAvailability>;
}

pub struct RegistryHarnessResolver {
    registry: kbots_harness::HarnessRegistry,
}

impl RegistryHarnessResolver {
    pub fn new(
        emulator_mode: bool,
        db: DbPool,
        cipher: Arc<SecretCipher>,
        oauth: Arc<OAuthManager>,
    ) -> Self {
        let emu: Option<Arc<dyn AgentHarness>> = if emulator_mode {
            Some(Arc::new(EmulatorAgentHarness::new()))
        } else {
            None
        };
        Self {
            registry: kbots_harness::HarnessRegistry::new(emu, db, cipher, oauth),
        }
    }
}

#[async_trait::async_trait]
impl HarnessResolver for RegistryHarnessResolver {
    async fn resolve(&self, bot: &BotRow) -> Result<(String, Arc<dyn AgentHarness>)> {
        let cfg: serde_json::Value =
            serde_json::from_str(&bot.harness_config_json).unwrap_or_else(|_| json!({}));
        self.registry
            .resolve(&bot.workspace_id, &bot.harness_type, &cfg)
    }

    async fn probe_all(&self, workspace_id: &str) -> Vec<HarnessAvailability> {
        self.registry.probe_all(workspace_id).await
    }

    async fn probe_rig(
        &self,
        workspace_id: &str,
        req: &ProbeHarnessRequest,
    ) -> Result<HarnessAvailability> {
        self.registry.probe_rig(workspace_id, req).await
    }
}

/// Coordinates per-thread single-turn locking, per-bot Computer execution serialization,
/// SSE replay hubs, and workspace notification broadcasting.
pub struct TurnCoordinator {
    db: DbPool,
    streams: Mutex<HashMap<String, Arc<ThreadStreamHub>>>,
    active_threads: Mutex<HashMap<String, Vec<ActiveThreadTurn>>>,
    bot_queues: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    bot_active_execution: Mutex<HashMap<String, usize>>,
    notifications_tx: broadcast::Sender<NotificationRow>,
    harness_resolver: Arc<dyn HarnessResolver>,
    turn_hook: Option<Arc<dyn TurnContextHook>>,
}

impl TurnCoordinator {
    pub fn new(
        db: DbPool,
        harness_resolver: Arc<dyn HarnessResolver>,
        turn_hook: Option<Arc<dyn TurnContextHook>>,
    ) -> Self {
        let (notifications_tx, _) = broadcast::channel(256);
        Self {
            db,
            streams: Mutex::new(HashMap::new()),
            active_threads: Mutex::new(HashMap::new()),
            bot_queues: Mutex::new(HashMap::new()),
            bot_active_execution: Mutex::new(HashMap::new()),
            notifications_tx,
            harness_resolver,
            turn_hook,
        }
    }

    pub fn subscribe_notifications(&self) -> broadcast::Receiver<NotificationRow> {
        self.notifications_tx.subscribe()
    }

    pub fn broadcast_notification(&self, notif: NotificationRow) {
        let _ = self.notifications_tx.send(notif);
    }

    pub async fn probe_harnesses(&self, workspace_id: &str) -> Vec<HarnessAvailability> {
        self.harness_resolver.probe_all(workspace_id).await
    }

    pub async fn probe_rig_harness(
        &self,
        workspace_id: &str,
        req: &ProbeHarnessRequest,
    ) -> Result<HarnessAvailability> {
        self.harness_resolver.probe_rig(workspace_id, req).await
    }

    pub async fn get_or_create_stream(&self, thread_id: &str) -> Arc<ThreadStreamHub> {
        let mut guard = self.streams.lock().await;
        guard
            .entry(thread_id.to_string())
            .or_insert_with(|| Arc::new(ThreadStreamHub::new()))
            .clone()
    }

    pub async fn remove_thread_stream(&self, thread_id: &str) {
        if let Some(hub) = self.streams.lock().await.remove(thread_id) {
            hub.close();
        }
    }

    pub async fn remove_bot_state(&self, bot_id: &str, thread_ids: &[String]) {
        {
            let mut streams = self.streams.lock().await;
            for thread_id in thread_ids {
                if let Some(hub) = streams.remove(thread_id) {
                    hub.close();
                }
            }
        }
        self.bot_queues.lock().await.remove(bot_id);
    }

    pub async fn remove_team_state(&self, thread_ids: &[String]) {
        for thread_id in thread_ids {
            self.cancel_thread_turn(thread_id).await;
        }
        let mut streams = self.streams.lock().await;
        for thread_id in thread_ids {
            if let Some(hub) = streams.remove(thread_id) {
                hub.close();
            }
        }
    }

    async fn remove_active_turn(&self, thread_id: &str, message_id: &str) {
        let mut guard = self.active_threads.lock().await;
        if let Some(list) = guard.get_mut(thread_id) {
            list.retain(|t| t.message_id != message_id);
            if list.is_empty() {
                guard.remove(thread_id);
            }
        }
    }

    pub async fn publish_computer_unavailable(
        &self,
        thread_id: &str,
        message_id: &str,
        reason: &str,
    ) {
        let hub = self.get_or_create_stream(thread_id).await;
        hub.publish(
            "computer_unavailable",
            thread_id,
            message_id,
            json!({ "reason": reason }),
        )
        .await;
    }

    async fn bot_queue_lock(&self, bot_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self.bot_queues.lock().await;
        guard
            .entry(bot_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn is_bot_turn_active(&self, bot_id: &str) -> bool {
        self.bot_active_execution
            .lock()
            .await
            .get(bot_id)
            .copied()
            .unwrap_or(0)
            > 0
    }

    pub async fn cancel_thread_turn(&self, thread_id: &str) -> bool {
        let guard = self.active_threads.lock().await;
        if let Some(list) = guard.get(thread_id)
            && !list.is_empty()
        {
            for active in list {
                tracing::info!(
                    target: "kbots_server::chat",
                    thread_id,
                    bot_id = %active.bot_id,
                    message_id = %active.message_id,
                    "cancelling active thread turn"
                );
                active.cancel.cancel();
            }
            true
        } else {
            false
        }
    }

    pub async fn cancel_thread_message_turn(&self, thread_id: &str, message_id: &str) -> bool {
        let guard = self.active_threads.lock().await;
        if let Some(list) = guard.get(thread_id)
            && let Some(active) = list.iter().find(|t| t.message_id == message_id)
        {
            tracing::info!(
                target: "kbots_server::chat",
                thread_id,
                bot_id = %active.bot_id,
                message_id = %active.message_id,
                "cancelling specific thread turn"
            );
            active.cancel.cancel();
            true
        } else {
            false
        }
    }

    pub async fn cancel_bot_turns(&self, bot_id: &str) -> usize {
        let guard = self.active_threads.lock().await;
        let mut cancelled = 0;
        for list in guard.values() {
            for active in list {
                if active.bot_id == bot_id {
                    active.cancel.cancel();
                    cancelled += 1;
                }
            }
        }
        cancelled
    }

    pub async fn cancel_all_turns(&self) -> usize {
        let guard = self.active_threads.lock().await;
        let mut cancelled = 0;
        for list in guard.values() {
            for active in list {
                active.cancel.cancel();
                cancelled += 1;
            }
        }
        cancelled
    }

    /// Starts a user chat turn on `thread_id` (single-bot thread).
    /// Enforces single-active-turn-per-thread (`409 Conflict` if busy) and spawns execution
    /// serialized on the per-bot Computer execution queue.
    pub async fn start_chat_turn(
        self: &Arc<Self>,
        workspace_id: &str,
        thread: &ThreadRow,
        bot: &BotRow,
        sender_user_id: Option<&str>,
        user_content: &str,
        timeout: Duration,
    ) -> Result<(
        MessageRow,
        MessageRow,
        tokio::task::JoinHandle<Result<MessageRow>>,
    )> {
        let cancel = CancellationToken::new();
        let placeholder_id = format!("pending-{}", kbots_core::new_id());

        // Enforce single active/queued turn per solo thread_id
        {
            let mut active = self.active_threads.lock().await;
            if active.get(&thread.id).is_some_and(|v| !v.is_empty()) {
                return Err(CoreError::Conflict(
                    "a turn is already active on this thread".to_string(),
                ));
            }
            active.insert(
                thread.id.clone(),
                vec![ActiveThreadTurn {
                    message_id: placeholder_id.clone(),
                    bot_id: bot.id.clone(),
                    cancel: cancel.clone(),
                }],
            );
        }

        let user_msg = match repos::insert_message(
            &self.db,
            workspace_id,
            &thread.id,
            None,
            "user",
            sender_user_id,
            user_content,
            "completed",
        )
        .await
        {
            Ok(m) => m,
            Err(e) => {
                self.remove_active_turn(&thread.id, &placeholder_id).await;
                return Err(e);
            }
        };

        let assistant_msg = match repos::insert_message(
            &self.db,
            workspace_id,
            &thread.id,
            Some(&bot.id),
            "assistant",
            None,
            "",
            "streaming",
        )
        .await
        {
            Ok(m) => m,
            Err(e) => {
                self.remove_active_turn(&thread.id, &placeholder_id).await;
                return Err(e);
            }
        };

        {
            let mut active = self.active_threads.lock().await;
            if let Some(list) = active.get_mut(&thread.id)
                && let Some(slot) = list.iter_mut().find(|t| t.message_id == placeholder_id)
            {
                slot.message_id = assistant_msg.id.clone();
            }
        }

        let stream_hub = self.get_or_create_stream(&thread.id).await;
        let coord = self.clone();
        let ws_id = workspace_id.to_string();
        let thread_clone = thread.clone();
        let bot_clone = bot.clone();
        let prompt = user_content.to_string();
        let user_msg_id = user_msg.id.clone();
        let asst_id = assistant_msg.id.clone();

        tracing::info!(
            target: "kbots_server::chat",
            workspace_id,
            bot_id = %bot.id,
            thread_id = %thread.id,
            message_id = %assistant_msg.id,
            harness_type = %bot.harness_type,
            prompt_len = user_content.len(),
            timeout_secs = timeout.as_secs(),
            "chat turn queued"
        );

        let turn_span = tracing::info_span!(
            target: "kbots_server::chat",
            "bot_turn",
            workspace_id = %ws_id,
            bot_id = %bot_clone.id,
            thread_id = %thread_clone.id,
            message_id = %asst_id,
        );

        let join = tokio::spawn(
            async move {
                coord
                    .execute_turn_task(
                        ws_id,
                        thread_clone,
                        bot_clone,
                        user_msg_id,
                        asst_id,
                        prompt,
                        timeout,
                        stream_hub,
                        cancel,
                    )
                    .await
            }
            .instrument(turn_span),
        );

        Ok((user_msg, assistant_msg, join))
    }

    /// Posts a user message to a team thread and spawns parallel turns for all mentioned team bots
    /// (and notifies any mentioned workspace users). Does not block if other bots are already running.
    pub async fn start_team_message(
        self: &Arc<Self>,
        workspace_id: &str,
        thread: &ThreadRow,
        team_id: &str,
        sender_user_id: Option<&str>,
        user_content: &str,
        timeout: Duration,
    ) -> Result<(MessageRow, Vec<MessageRow>)> {
        let user_msg = repos::insert_message(
            &self.db,
            workspace_id,
            &thread.id,
            None,
            "user",
            sender_user_id,
            user_content,
            "completed",
        )
        .await?;

        let stream_hub = self.get_or_create_stream(&thread.id).await;
        stream_hub
            .publish(
                "message_created",
                &thread.id,
                &user_msg.id,
                json!({ "message": user_msg }),
            )
            .await;

        let team = repos::get_team(&self.db, workspace_id, team_id).await?;
        let team_bots = repos::list_team_bots(&self.db, workspace_id, team_id).await?;
        let workspace_users = repos::list_workspace_users(&self.db, workspace_id).await?;

        let sender_user =
            sender_user_id.and_then(|uid| workspace_users.iter().find(|u| u.id == uid).cloned());
        let sender_label = match &sender_user {
            Some(u) => format!("[User: {} (@{})]", u.display_name, u.handle),
            None => "[User]".to_string(),
        };

        let resolved = resolve_team_mentions(
            user_content,
            &team_bots,
            &workspace_users,
            None,
            sender_user_id,
        );

        // Notify any other workspace users explicitly mentioned by this user
        for target_user in &resolved.users {
            let sender_name = sender_user
                .as_ref()
                .map(|u| format!("{} (@{})", u.display_name, u.handle))
                .unwrap_or_else(|| "A teammate".to_string());
            let title = format!("{sender_name} mentioned you in {}", team.name);
            let body = truncate_notification_preview(user_content, 240);
            if let Ok(notif) = repos::create_targeted_notification(
                &self.db,
                workspace_id,
                Some(&target_user.id),
                None,
                Some(team_id),
                Some(&thread.id),
                &title,
                &body,
                "info",
            )
            .await
            {
                self.broadcast_notification(notif);
            }
        }

        let trigger_prompt = format!("{sender_label}: {user_content}");
        let mut assistant_msgs = Vec::with_capacity(resolved.bots.len());
        for bot in resolved.bots {
            let msg = self
                .spawn_team_bot_turn(
                    workspace_id,
                    thread,
                    &bot,
                    &user_msg.id,
                    &trigger_prompt,
                    timeout,
                )
                .await?;
            assistant_msgs.push(msg);
        }

        Ok((user_msg, assistant_msgs))
    }

    async fn spawn_team_bot_turn(
        self: &Arc<Self>,
        workspace_id: &str,
        thread: &ThreadRow,
        bot: &BotRow,
        trigger_msg_id: &str,
        trigger_prompt: &str,
        timeout: Duration,
    ) -> Result<MessageRow> {
        let cancel = CancellationToken::new();
        let assistant_msg = repos::insert_message(
            &self.db,
            workspace_id,
            &thread.id,
            Some(&bot.id),
            "assistant",
            None,
            "",
            "streaming",
        )
        .await?;

        {
            let mut active = self.active_threads.lock().await;
            active
                .entry(thread.id.clone())
                .or_default()
                .push(ActiveThreadTurn {
                    message_id: assistant_msg.id.clone(),
                    bot_id: bot.id.clone(),
                    cancel: cancel.clone(),
                });
        }

        let stream_hub = self.get_or_create_stream(&thread.id).await;
        stream_hub
            .publish(
                "message_created",
                &thread.id,
                &assistant_msg.id,
                json!({
                    "message": assistant_msg,
                    "bot_name": bot.name,
                    "bot_handle": bot.slug,
                }),
            )
            .await;

        let coord = self.clone();
        let ws_id = workspace_id.to_string();
        let thread_clone = thread.clone();
        let bot_clone = bot.clone();
        let trig_id = trigger_msg_id.to_string();
        let asst_id = assistant_msg.id.clone();
        let prompt = trigger_prompt.to_string();

        tracing::info!(
            target: "kbots_server::chat",
            workspace_id,
            team_id = ?thread.team_id,
            bot_id = %bot.id,
            bot_handle = %bot.slug,
            thread_id = %thread.id,
            message_id = %assistant_msg.id,
            "team bot turn queued"
        );

        let turn_span = tracing::info_span!(
            target: "kbots_server::chat",
            "team_bot_turn",
            workspace_id = %ws_id,
            team_id = ?thread_clone.team_id,
            bot_id = %bot_clone.id,
            thread_id = %thread_clone.id,
            message_id = %asst_id,
        );

        let fut: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(
            async move {
                let _ = coord
                    .execute_turn_task(
                        ws_id,
                        thread_clone,
                        bot_clone,
                        trig_id,
                        asst_id,
                        prompt,
                        timeout,
                        stream_hub,
                        cancel,
                    )
                    .await;
            }
            .instrument(turn_span),
        );
        tokio::spawn(fut);

        Ok(assistant_msg)
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_turn_task(
        self: &Arc<Self>,
        workspace_id: String,
        thread: ThreadRow,
        bot: BotRow,
        user_msg_id: String,
        assistant_msg_id: String,
        prompt: String,
        timeout: Duration,
        stream_hub: Arc<ThreadStreamHub>,
        cancel: CancellationToken,
    ) -> Result<MessageRow> {
        let bot_lock = self.bot_queue_lock(&bot.id).await;
        let queued_at = Instant::now();

        // Wait for per-bot Computer execution queue, aborting cleanly if cancelled while queued
        let _bot_guard = tokio::select! {
            _ = cancel.cancelled() => {
                tracing::info!(
                    target: "kbots_server::chat",
                    queue_wait_ms = queued_at.elapsed().as_millis() as u64,
                    "chat turn cancelled while waiting in bot queue"
                );
                let _ = repos::update_message_state(
                    &self.db,
                    &workspace_id,
                    &assistant_msg_id,
                    "",
                    "[]",
                    "cancelled",
                    Some("Cancelled while queued"),
                ).await;
                stream_hub.publish(
                    "message_completed",
                    &thread.id,
                    &assistant_msg_id,
                    json!({ "status": "cancelled" }),
                ).await;
                self.remove_active_turn(&thread.id, &assistant_msg_id).await;
                return repos::get_message(&self.db, &workspace_id, &assistant_msg_id).await;
            }
            guard = bot_lock.lock_owned() => guard,
        };

        let queue_wait_ms = queued_at.elapsed().as_millis() as u64;
        tracing::debug!(
            target: "kbots_server::chat",
            queue_wait_ms,
            "acquired per-bot execution lock"
        );

        {
            let mut exec_map = self.bot_active_execution.lock().await;
            *exec_map.entry(bot.id.clone()).or_insert(0) += 1;
        }

        let turn_res = self
            .run_locked_turn(
                &workspace_id,
                &thread,
                &bot,
                &user_msg_id,
                &assistant_msg_id,
                &prompt,
                timeout,
                &stream_hub,
                &cancel,
            )
            .await;

        {
            let mut exec_map = self.bot_active_execution.lock().await;
            if let Some(cnt) = exec_map.get_mut(&bot.id) {
                *cnt = cnt.saturating_sub(1);
                if *cnt == 0 {
                    exec_map.remove(&bot.id);
                }
            }
        }
        self.remove_active_turn(&thread.id, &assistant_msg_id).await;

        // Release bot queue lock before dispatching follow-up mentions in a team thread
        drop(_bot_guard);

        if let Ok(ref completed_msg) = turn_res
            && completed_msg.status == "completed"
            && !cancel.is_cancelled()
            && let Some(ref team_id) = thread.team_id
        {
            self.handle_team_bot_reply_mentions(
                &workspace_id,
                &thread,
                team_id,
                &bot,
                completed_msg,
                timeout,
            )
            .await;
        }

        turn_res
    }

    fn handle_team_bot_reply_mentions<'a>(
        self: &'a Arc<Self>,
        workspace_id: &'a str,
        thread: &'a ThreadRow,
        team_id: &'a str,
        sender_bot: &'a BotRow,
        completed_msg: &'a MessageRow,
        timeout: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if completed_msg.content.trim().is_empty() {
                return;
            }
            let Ok(team) = repos::get_team(&self.db, workspace_id, team_id).await else {
                return;
            };
            let Ok(team_bots) = repos::list_team_bots(&self.db, workspace_id, team_id).await else {
                return;
            };
            let Ok(workspace_users) = repos::list_workspace_users(&self.db, workspace_id).await
            else {
                return;
            };

            let resolved = resolve_team_mentions(
                &completed_msg.content,
                &team_bots,
                &workspace_users,
                Some(&sender_bot.id),
                None,
            );

            // 1. Notify every mentioned user with a targeted notification + deep link metadata
            for user in &resolved.users {
                let title = format!(
                    "{} (@{}) mentioned you in {}",
                    sender_bot.name, sender_bot.slug, team.name
                );
                let body = truncate_notification_preview(&completed_msg.content, 240);
                match repos::create_targeted_notification(
                    &self.db,
                    workspace_id,
                    Some(&user.id),
                    Some(&sender_bot.id),
                    Some(team_id),
                    Some(&thread.id),
                    &title,
                    &body,
                    "info",
                )
                .await
                {
                    Ok(notif) => self.broadcast_notification(notif),
                    Err(e) => {
                        tracing::warn!(
                            target: "kbots_server::chat",
                            workspace_id,
                            team_id,
                            user_id = %user.id,
                            error = %e,
                            "failed to persist user mention notification"
                        );
                    }
                }
            }

            // 2. Spawn parallel turns for every mentioned fellow bot (excluding sender_bot)
            if !resolved.bots.is_empty() {
                let trigger_prompt = format!(
                    "[Bot: {} (@{})]: {}",
                    sender_bot.name, sender_bot.slug, completed_msg.content
                );
                for target_bot in resolved.bots {
                    if let Err(e) = self
                        .spawn_team_bot_turn(
                            workspace_id,
                            thread,
                            &target_bot,
                            &completed_msg.id,
                            &trigger_prompt,
                            timeout,
                        )
                        .await
                    {
                        tracing::warn!(
                            target: "kbots_server::chat",
                            workspace_id,
                            team_id,
                            target_bot_id = %target_bot.id,
                            error = %e,
                            "failed to spawn mentioned bot turn"
                        );
                    }
                }
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_locked_turn(
        &self,
        workspace_id: &str,
        thread: &ThreadRow,
        bot: &BotRow,
        user_msg_id: &str,
        assistant_msg_id: &str,
        prompt: &str,
        timeout: Duration,
        stream_hub: &Arc<ThreadStreamHub>,
        cancel: &CancellationToken,
    ) -> Result<MessageRow> {
        let turn_started = Instant::now();
        // Prepare optional sandbox lease + MCP servers via TurnContextHook
        let turn_ctx = match &self.turn_hook {
            Some(hook) => match hook
                .prepare_turn(
                    workspace_id,
                    bot,
                    &thread.id,
                    thread.team_id.as_deref(),
                    assistant_msg_id,
                    prompt,
                )
                .await
            {
                Ok(ctx) => ctx,
                Err(e) => {
                    let msg = format!("failed to prepare MCP context: {e}");
                    tracing::error!(
                        target: "kbots_server::chat",
                        error = %msg,
                        "failed to prepare turn MCP/sandbox context"
                    );
                    let _ = repos::update_message_state(
                        &self.db,
                        workspace_id,
                        assistant_msg_id,
                        "",
                        "[]",
                        "failed",
                        Some(&msg),
                    )
                    .await;
                    stream_hub
                        .publish(
                            "error",
                            &thread.id,
                            assistant_msg_id,
                            json!({ "message": msg }),
                        )
                        .await;
                    return repos::get_message(&self.db, workspace_id, assistant_msg_id).await;
                }
            },
            None => PreparedTurnContext {
                mcp_servers: Vec::new(),
                lease: None,
                system_context_note: None,
                computer_unavailable_reason: None,
            },
        };
        let _lease_guard = turn_ctx.lease;
        let mcp_servers = turn_ctx.mcp_servers;

        if let Some(reason) = &turn_ctx.computer_unavailable_reason {
            stream_hub
                .publish(
                    "computer_unavailable",
                    &thread.id,
                    assistant_msg_id,
                    json!({ "reason": reason }),
                )
                .await;
        }

        let (driver_key, harness) = match self.harness_resolver.resolve(bot).await {
            Ok(pair) => pair,
            Err(e) => {
                let msg = format!("harness resolution failed: {e}");
                tracing::error!(
                    target: "kbots_server::chat",
                    harness_type = %bot.harness_type,
                    error = %msg,
                    "harness resolution failed"
                );
                let _ = repos::update_message_state(
                    &self.db,
                    workspace_id,
                    assistant_msg_id,
                    "",
                    "[]",
                    "failed",
                    Some(&msg),
                )
                .await;
                stream_hub
                    .publish(
                        "error",
                        &thread.id,
                        assistant_msg_id,
                        json!({ "message": msg }),
                    )
                    .await;
                return repos::get_message(&self.db, workspace_id, assistant_msg_id).await;
            }
        };

        let is_team_thread = thread.team_id.is_some();
        let existing_session = if is_team_thread {
            None
        } else {
            match (&thread.harness_session_driver, &thread.harness_session_id) {
                (Some(drv), Some(sid)) => Some(HarnessSessionRef {
                    driver: drv.clone(),
                    session_id: sid.clone(),
                }),
                _ => None,
            }
        };

        // Load bounded multi-turn conversation history for Rig (and emulator fallback),
        // excluding both the in-progress assistant row and the current turn's triggering message.
        const MAX_HISTORY_MESSAGES: usize = 50;
        const MAX_HISTORY_CHARS: usize = 80_000;
        let all_msgs = repos::list_thread_messages(&self.db, workspace_id, &thread.id)
            .await
            .unwrap_or_default();
        type AuthorLookup = HashMap<String, (String, String)>;
        let (bots_by_id, users_by_id): (AuthorLookup, AuthorLookup) = if is_team_thread {
            let b_map = repos::list_bots(&self.db, workspace_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|b| (b.id, (b.name, b.slug)))
                .collect();
            let u_map = repos::list_workspace_users(&self.db, workspace_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|u| (u.id, (u.display_name, u.handle)))
                .collect();
            (b_map, u_map)
        } else {
            (HashMap::new(), HashMap::new())
        };
        let mut selected_history = Vec::new();
        let mut total_chars = 0usize;
        for m in all_msgs.into_iter().rev() {
            if m.id == assistant_msg_id || m.id == user_msg_id || m.status != "completed" {
                continue;
            }
            if selected_history.len() >= MAX_HISTORY_MESSAGES {
                break;
            }
            let (role, content) = if is_team_thread {
                match m.sender_type.as_str() {
                    "assistant" if m.bot_id.as_deref() == Some(bot.id.as_str()) => {
                        ("assistant".to_string(), m.content)
                    }
                    "assistant" => {
                        let label = m
                            .bot_id
                            .as_deref()
                            .and_then(|bid| bots_by_id.get(bid))
                            .map(|(name, slug)| format!("[Bot: {name} (@{slug})]"))
                            .unwrap_or_else(|| "[Bot]".to_string());
                        ("user".to_string(), format!("{label}: {}", m.content))
                    }
                    "user" => {
                        let label = m
                            .sender_user_id
                            .as_deref()
                            .and_then(|uid| users_by_id.get(uid))
                            .map(|(name, handle)| format!("[User: {name} (@{handle})]"))
                            .unwrap_or_else(|| "[User]".to_string());
                        ("user".to_string(), format!("{label}: {}", m.content))
                    }
                    other => (other.to_string(), m.content),
                }
            } else {
                (m.sender_type, m.content)
            };
            let msg_len = content.len();
            if !selected_history.is_empty() && total_chars + msg_len > MAX_HISTORY_CHARS {
                break;
            }
            total_chars += msg_len;
            selected_history.push(ConversationHistoryItem { role, content });
        }
        selected_history.reverse();
        let recent_history = selected_history;

        let harness_config: serde_json::Value =
            serde_json::from_str(&bot.harness_config_json).unwrap_or_else(|_| json!({}));

        let effective_system_prompt = match &turn_ctx.system_context_note {
            Some(note) if !bot.system_prompt.trim().is_empty() => {
                format!("{}\n\n{note}", bot.system_prompt.trim())
            }
            Some(note) => note.clone(),
            None => bot.system_prompt.clone(),
        };

        let mcp_names: Vec<&str> = mcp_servers.iter().map(|s| s.name()).collect();
        tracing::info!(
            target: "kbots_server::chat",
            driver_key = %driver_key,
            model = ?bot.harness_model,
            resuming_session = existing_session.is_some(),
            mcp_server_count = mcp_servers.len(),
            mcp_servers = ?mcp_names,
            "starting agent harness turn"
        );

        let req = AgentTurnRequest {
            workspace_id: workspace_id.to_string(),
            bot_id: bot.id.clone(),
            thread_id: thread.id.clone(),
            driver_key: driver_key.clone(),
            existing_session,
            recent_history,
            system_prompt: effective_system_prompt,
            user_message: prompt.to_string(),
            model: bot.harness_model.clone(),
            harness_config,
            mcp_servers,
            security_policy: HostSecurityPolicy::SandboxOnly,
            timeout,
        };

        let (ev_tx, mut ev_rx) = mpsc::channel::<AgentStreamEvent>(128);
        let child_cancel = cancel.child_token();

        let hub_clone = stream_hub.clone();
        let db_clone = self.db.clone();
        let ws_owned = workspace_id.to_string();
        let th_owned = thread.id.clone();
        let msg_owned = assistant_msg_id.to_string();

        let consumer_span = tracing::Span::current();
        let consumer = tokio::spawn(
            async move {
                let mut accumulated_text = String::new();
                let mut accumulated_thinking = String::new();
                let mut tool_events: Vec<serde_json::Value> = Vec::new();
                let mut session_ref: Option<(String, String)> = None;

                while let Some(ev) = ev_rx.recv().await {
                    match ev {
                        AgentStreamEvent::TextDelta { text } => {
                            accumulated_text.push_str(&text);
                            hub_clone
                                .publish(
                                    "text_delta",
                                    &th_owned,
                                    &msg_owned,
                                    json!({ "text": text }),
                                )
                                .await;
                        }
                        AgentStreamEvent::ThinkingDelta { text } => {
                            accumulated_thinking.push_str(&text);
                            hub_clone
                                .publish(
                                    "thinking_delta",
                                    &th_owned,
                                    &msg_owned,
                                    json!({ "text": text }),
                                )
                                .await;
                        }
                        AgentStreamEvent::ToolCallStart {
                            id,
                            server_name,
                            tool_name,
                            arguments_json,
                        } => {
                            tracing::info!(
                                target: "kbots_server::chat",
                                tool_call_id = %id,
                                server_name = %server_name,
                                tool_name = %tool_name,
                                "agent tool call started"
                            );
                            let ev_json = json!({
                                "id": id,
                                "server_name": server_name,
                                "tool_name": tool_name,
                                "arguments_json": arguments_json,
                                "status": "running"
                            });
                            tool_events.push(ev_json.clone());
                            hub_clone
                                .publish("tool_call_start", &th_owned, &msg_owned, ev_json)
                                .await;
                        }
                        AgentStreamEvent::ToolCallResult {
                            id,
                            is_error,
                            output_preview,
                        } => {
                            if is_error {
                                tracing::warn!(
                                    target: "kbots_server::chat",
                                    tool_call_id = %id,
                                    is_error,
                                    output_len = output_preview.len(),
                                    "agent tool call finished with error"
                                );
                            } else {
                                tracing::debug!(
                                    target: "kbots_server::chat",
                                    tool_call_id = %id,
                                    is_error,
                                    output_len = output_preview.len(),
                                    "agent tool call completed"
                                );
                            }
                            if let Some(entry) = tool_events
                                .iter_mut()
                                .rev()
                                .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(&id))
                            {
                                entry["status"] =
                                    json!(if is_error { "error" } else { "completed" });
                                entry["is_error"] = json!(is_error);
                                entry["output_preview"] = json!(output_preview);
                            }
                            hub_clone
                                .publish(
                                    "tool_call_result",
                                    &th_owned,
                                    &msg_owned,
                                    json!({
                                        "id": id,
                                        "is_error": is_error,
                                        "output_preview": output_preview
                                    }),
                                )
                                .await;
                        }
                        AgentStreamEvent::SessionEstablished {
                            driver,
                            harness_session_id,
                        } => {
                            tracing::debug!(
                                target: "kbots_server::chat",
                                driver = %driver,
                                harness_session_id = %harness_session_id,
                                "harness session established"
                            );
                            if !is_team_thread {
                                let _ = repos::update_thread_harness_session(
                                    &db_clone,
                                    &ws_owned,
                                    &th_owned,
                                    &driver,
                                    &harness_session_id,
                                )
                                .await;
                            }
                            session_ref = Some((driver, harness_session_id));
                        }
                        AgentStreamEvent::Completed { .. } | AgentStreamEvent::Failed { .. } => {}
                    }
                }
                (
                    accumulated_text,
                    accumulated_thinking,
                    tool_events,
                    session_ref,
                )
            }
            .instrument(consumer_span),
        );

        let harness_res =
            tokio::time::timeout(timeout, harness.run_turn(req, ev_tx, child_cancel.clone())).await;

        let (accumulated_text, accumulated_thinking, tool_events, _session_ref) = consumer
            .await
            .unwrap_or_else(|_| (String::new(), String::new(), Vec::new(), None));
        let tool_events_str =
            serde_json::to_string(&tool_events).unwrap_or_else(|_| "[]".to_string());

        let duration_ms = turn_started.elapsed().as_millis() as u64;
        match harness_res {
            Ok(Ok(turn_out)) => {
                if !is_team_thread && let Some(sess) = turn_out.session {
                    let _ = repos::update_thread_harness_session(
                        &self.db,
                        workspace_id,
                        &thread.id,
                        &sess.driver,
                        &sess.session_id,
                    )
                    .await;
                }
                let final_text = if accumulated_text.is_empty() {
                    turn_out.full_text
                } else {
                    accumulated_text
                };
                let final_thinking = turn_out
                    .thinking_content
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!accumulated_thinking.is_empty()).then_some(accumulated_thinking));
                let input_tokens = turn_out
                    .usage
                    .as_ref()
                    .and_then(|u| u.input_tokens)
                    .map(|v| v as i64);
                let output_tokens = turn_out
                    .usage
                    .as_ref()
                    .and_then(|u| u.output_tokens)
                    .map(|v| v as i64);
                tracing::info!(
                    target: "kbots_server::chat",
                    driver_key = %driver_key,
                    status = "completed",
                    duration_ms,
                    response_len = final_text.len(),
                    tool_calls = tool_events.len(),
                    input_tokens = ?input_tokens,
                    output_tokens = ?output_tokens,
                    "agent turn completed"
                );
                let _ = repos::update_message_state_with_metrics(
                    &self.db,
                    workspace_id,
                    assistant_msg_id,
                    &final_text,
                    &tool_events_str,
                    "completed",
                    None,
                    input_tokens,
                    output_tokens,
                    final_thinking.as_deref(),
                )
                .await;
                stream_hub
                    .publish(
                        "message_completed",
                        &thread.id,
                        assistant_msg_id,
                        json!({
                            "status": "completed",
                            "content": final_text,
                            "tool_events": tool_events,
                            "usage": turn_out.usage,
                            "thinking_content": final_thinking,
                        }),
                    )
                    .await;
            }
            Ok(Err(CoreError::Cancelled(_))) => {
                tracing::info!(
                    target: "kbots_server::chat",
                    driver_key = %driver_key,
                    status = "cancelled",
                    duration_ms,
                    tool_calls = tool_events.len(),
                    "agent turn cancelled"
                );
                let _ = repos::update_message_state(
                    &self.db,
                    workspace_id,
                    assistant_msg_id,
                    &accumulated_text,
                    &tool_events_str,
                    "cancelled",
                    Some("Turn cancelled"),
                )
                .await;
                stream_hub
                    .publish(
                        "message_completed",
                        &thread.id,
                        assistant_msg_id,
                        json!({
                            "status": "cancelled",
                            "content": accumulated_text
                        }),
                    )
                    .await;
            }
            Ok(Err(e)) => {
                let err_msg = e.to_string();
                tracing::error!(
                    target: "kbots_server::chat",
                    driver_key = %driver_key,
                    status = "failed",
                    duration_ms,
                    tool_calls = tool_events.len(),
                    error = %err_msg,
                    "agent turn failed"
                );
                let _ = repos::update_message_state(
                    &self.db,
                    workspace_id,
                    assistant_msg_id,
                    &accumulated_text,
                    &tool_events_str,
                    "failed",
                    Some(&err_msg),
                )
                .await;
                stream_hub
                    .publish(
                        "error",
                        &thread.id,
                        assistant_msg_id,
                        json!({ "status": "failed", "message": err_msg }),
                    )
                    .await;
            }
            Err(_) => {
                child_cancel.cancel();
                let err_msg = format!("turn timed out after {}s", timeout.as_secs());
                tracing::warn!(
                    target: "kbots_server::chat",
                    driver_key = %driver_key,
                    status = "timed_out",
                    duration_ms,
                    timeout_secs = timeout.as_secs(),
                    tool_calls = tool_events.len(),
                    "agent turn timed out"
                );
                let _ = repos::update_message_state(
                    &self.db,
                    workspace_id,
                    assistant_msg_id,
                    &accumulated_text,
                    &tool_events_str,
                    "failed",
                    Some(&err_msg),
                )
                .await;
                stream_hub
                    .publish(
                        "error",
                        &thread.id,
                        assistant_msg_id,
                        json!({ "status": "timed_out", "message": err_msg }),
                    )
                    .await;
            }
        }

        repos::get_message(&self.db, workspace_id, assistant_msg_id).await
    }
}

fn truncate_notification_preview(text: &str, max_chars: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= max_chars {
        single_line
    } else {
        let prefix: String = single_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{prefix}…")
    }
}
