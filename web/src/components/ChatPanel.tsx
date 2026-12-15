import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  Loader2,
  Send,
  Square,
  Trash2,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { api, type BotResponse, type MessageRow, type ThreadRow } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";

interface ToolEvent {
  id: string;
  server_name: string;
  tool_name: string;
  arguments_json?: unknown;
  status?: string;
  is_error?: boolean;
  output_preview?: string;
}

interface StreamOverlay {
  messageId: string;
  text: string;
  thinking: string;
  tools: ToolEvent[];
  inputTokens?: number | null;
  outputTokens?: number | null;
  status: "streaming" | "completed" | "failed" | "cancelled";
}

function CodeBlock({ className, children }: { className?: string; children?: React.ReactNode }) {
  const [copied, setCopied] = useState(false);
  const raw = String(children ?? "").replace(/\n$/, "");
  const isBlock = Boolean(className) || raw.includes("\n");
  if (!isBlock) {
    return (
      <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-xs">{children}</code>
    );
  }
  return (
    <div className="relative my-2 rounded-lg border bg-muted/60 overflow-hidden">
      <div className="flex items-center justify-between border-b px-3 py-1 text-[11px] text-muted-foreground">
        <span>{className?.replace("language-", "") || "code"}</span>
        <button
          type="button"
          className="inline-flex items-center gap-1 hover:text-foreground cursor-pointer"
          onClick={() => {
            void navigator.clipboard?.writeText(raw);
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          }}
        >
          {copied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre className="overflow-x-auto p-3 text-xs font-mono leading-relaxed">
        <code>{raw}</code>
      </pre>
    </div>
  );
}

function ToolCallCard({ tool }: { tool: ToolEvent }) {
  const [expanded, setExpanded] = useState(false);
  const isRunning = tool.status === "running";
  const isErr = Boolean(tool.is_error) || tool.status === "error";

  return (
    <div
      className="rounded-lg border bg-background/80 text-xs my-1.5 overflow-hidden"
      data-testid="tool-call-card"
    >
      <button
        type="button"
        onClick={() => setExpanded((v) => !v)}
        className="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 hover:bg-accent/50 transition-colors cursor-pointer text-left"
      >
        <div className="flex items-center gap-1.5 min-w-0">
          {expanded ? (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          )}
          <Wrench className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          <Badge variant="outline" className="text-[10px] px-1.5 py-0">
            {tool.server_name}
          </Badge>
          <span className="font-mono font-medium truncate">{tool.tool_name}</span>
        </div>
        <div className="shrink-0">
          {isRunning ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-500" />
          ) : isErr ? (
            <XCircle className="h-3.5 w-3.5 text-destructive" />
          ) : (
            <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
          )}
        </div>
      </button>
      {expanded ? (
        <div className="border-t p-2.5 space-y-2 bg-muted/30">
          <div>
            <p className="text-[10px] font-medium uppercase text-muted-foreground mb-1">
              Arguments
            </p>
            <pre className="overflow-x-auto rounded bg-background p-2 font-mono text-[11px]">
              {JSON.stringify(tool.arguments_json ?? {}, null, 2)}
            </pre>
          </div>
          {tool.output_preview ? (
            <div>
              <p className="text-[10px] font-medium uppercase text-muted-foreground mb-1">
                Result
              </p>
              <pre className="overflow-x-auto rounded bg-background p-2 font-mono text-[11px] whitespace-pre-wrap break-all">
                {tool.output_preview}
              </pre>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

import type { SystemSettingsTab } from "@/pages/SystemSettingsPage";

interface ChatPanelProps {
  bot: BotResponse;
  thread: ThreadRow | null;
  onCreateThread: () => Promise<ThreadRow | null>;
  onDeleteThread?: (thread: ThreadRow) => void;
  suspendStream?: boolean;
  onOpenSystemSettings?: (tab?: SystemSettingsTab) => void;
}

export function ChatPanel({
  bot,
  thread,
  onCreateThread,
  onDeleteThread,
  suspendStream = false,
  onOpenSystemSettings,
}: ChatPanelProps) {
  const qc = useQueryClient();
  const [input, setInput] = useState("");
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [computerNotice, setComputerNotice] = useState<string | null>(null);
  const [reconnecting, setReconnecting] = useState(false);
  const [overlay, setOverlay] = useState<StreamOverlay | null>(null);
  const lastSeqRef = useRef<number>(0);
  const bottomRef = useRef<HTMLDivElement>(null);

  const messagesQuery = useQuery({
    queryKey: ["threads", thread?.id, "messages"],
    enabled: Boolean(thread?.id) && !suspendStream,
    queryFn: async ({ signal }) => {
      const { data } = await api.GET("/api/threads/{id}/messages", {
        params: { path: { id: thread!.id } },
        signal,
      });
      return data ?? [];
    },
  });

  // Sequence-aware SSE connection with automatic Last-Event-ID reconnect
  useEffect(() => {
    setOverlay(null);
    setComputerNotice(null);
    lastSeqRef.current = 0;
    setReconnecting(false);
    if (!thread?.id || suspendStream) return;

    const threadId = thread.id;
    let closed = false;
    let es: EventSource | null = null;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;

    function connect() {
      if (closed) return;
      const qs = lastSeqRef.current > 0 ? `?last_event_id=${lastSeqRef.current}` : "";
      es = new EventSource(`/api/threads/${threadId}/stream${qs}`);

      es.onopen = () => {
        setReconnecting(false);
      };

      const handleEvent = (type: string) => (ev: MessageEvent<string>) => {
        if (closed) return;
        let parsed: {
          seq: number;
          message_id: string;
          data: Record<string, unknown>;
        };
        try {
          parsed = JSON.parse(ev.data);
        } catch {
          return;
        }
        if (parsed.seq <= lastSeqRef.current) {
          return;
        }
        lastSeqRef.current = parsed.seq;

        if (type === "computer_unavailable") {
          const reason = String(parsed.data.reason ?? "Sandbox backend is unreachable.");
          setComputerNotice(reason);
          void qc.invalidateQueries({ queryKey: ["bots", bot.id, "sandbox"] });
          void qc.invalidateQueries({ queryKey: ["bots"] });
          return;
        }

        if (type === "thread_title_updated") {
          const nextTitle =
            typeof parsed.data.title === "string" ? parsed.data.title.trim() : "";
          if (nextTitle) {
            qc.setQueryData<ThreadRow[]>(["threads", bot.id], (prev) =>
              prev?.map((t) => (t.id === threadId ? { ...t, title: nextTitle } : t)),
            );
            void qc.invalidateQueries({ queryKey: ["threads", bot.id] });
          }
          return;
        }

        setOverlay((prev) => {
          const base: StreamOverlay =
            prev && prev.messageId === parsed.message_id
              ? { ...prev, tools: [...prev.tools] }
              : {
                  messageId: parsed.message_id,
                  text: "",
                  thinking: "",
                  tools: [],
                  status: "streaming",
                };

          if (type === "text_delta") {
            base.text += String(parsed.data.text ?? "");
          } else if (type === "thinking_delta") {
            base.thinking += String(parsed.data.text ?? "");
          } else if (type === "tool_call_start") {
            const serverName = String(parsed.data.server_name ?? "mcp");
            const toolName = String(parsed.data.tool_name ?? "tool");
            base.tools.push({
              id: String(parsed.data.id ?? ""),
              server_name: serverName,
              tool_name: toolName,
              arguments_json: parsed.data.arguments_json,
              status: "running",
            });
            if (serverName === "cua" || toolName.startsWith("sandbox_")) {
              void qc.invalidateQueries({ queryKey: ["bots", bot.id, "sandbox"] });
              void qc.invalidateQueries({ queryKey: ["bots"] });
            }
          } else if (type === "tool_call_result") {
            const tid = String(parsed.data.id ?? "");
            const idx = base.tools.findIndex((t) => t.id === tid);
            if (idx >= 0) {
              base.tools[idx] = {
                ...base.tools[idx],
                is_error: Boolean(parsed.data.is_error),
                status: parsed.data.is_error ? "error" : "completed",
                output_preview: String(parsed.data.output_preview ?? ""),
              };
            }
          } else if (type === "message_completed") {
            const st = String(parsed.data.status ?? "completed");
            base.status = st === "cancelled" ? "cancelled" : "completed";
            if (typeof parsed.data.content === "string" && parsed.data.content.length >= base.text.length) {
              base.text = parsed.data.content;
            }
            if (typeof parsed.data.thinking_content === "string" && parsed.data.thinking_content.length >= base.thinking.length) {
              base.thinking = parsed.data.thinking_content;
            }
            const usage = parsed.data.usage as
              | { input_tokens?: number | null; output_tokens?: number | null }
              | undefined;
            if (usage) {
              base.inputTokens = usage.input_tokens ?? base.inputTokens;
              base.outputTokens = usage.output_tokens ?? base.outputTokens;
            }
            void qc.invalidateQueries({ queryKey: ["threads", threadId, "messages"] });
            void qc.invalidateQueries({ queryKey: ["bots", bot.id, "routines"] });
            void qc.invalidateQueries({ queryKey: ["bots", bot.id, "memory"] });
            void qc.invalidateQueries({ queryKey: ["bots", bot.id, "sandbox"] });
          } else if (type === "error") {
            base.status = "failed";
            void qc.invalidateQueries({ queryKey: ["threads", threadId, "messages"] });
          }
          return base;
        });
      };

      for (const t of [
        "text_delta",
        "thinking_delta",
        "tool_call_start",
        "tool_call_result",
        "computer_unavailable",
        "thread_title_updated",
        "message_completed",
        "error",
      ]) {
        es.addEventListener(t, handleEvent(t));
      }

      es.onerror = () => {
        if (closed) return;
        setReconnecting(true);
        es?.close();
        retryTimer = setTimeout(connect, 1000);
      };
    }

    connect();

    return () => {
      closed = true;
      if (retryTimer) clearTimeout(retryTimer);
      es?.close();
    };
  }, [thread?.id, bot.id, qc, suspendStream]);

  const rawMessages: MessageRow[] = messagesQuery.data ?? [];
  const mergedMessages = rawMessages.map((m) => {
    if (overlay && overlay.messageId === m.id && m.status === "streaming") {
      return {
        ...m,
        content: overlay.text || m.content,
        thinking_content: overlay.thinking || m.thinking_content,
        input_tokens: overlay.inputTokens ?? m.input_tokens,
        output_tokens: overlay.outputTokens ?? m.output_tokens,
        status: overlay.status,
        tool_events_json:
          overlay.tools.length > 0 ? JSON.stringify(overlay.tools) : m.tool_events_json,
      };
    }
    return m;
  });

  const isStreaming =
    mergedMessages.some((m) => m.status === "streaming") ||
    overlay?.status === "streaming";

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [mergedMessages.length, overlay?.text]);

  async function handleSend() {
    const trimmed = input.trim();
    if (!trimmed || sending) return;
    setSendError(null);
    setSending(true);
    try {
      let targetThread = thread;
      if (!targetThread) {
        targetThread = await onCreateThread();
      }
      if (!targetThread) return;

      const { error } = await api.POST("/api/threads/{id}/messages", {
        params: { path: { id: targetThread.id } },
        body: { content: trimmed },
      });
      if (error) {
        setSendError(
          typeof (error as { error?: string }).error === "string"
            ? (error as { error: string }).error
            : "Failed to send message",
        );
        return;
      }
      setInput("");
      await qc.invalidateQueries({ queryKey: ["threads", targetThread.id, "messages"] });
    } finally {
      setSending(false);
    }
  }

  async function handleCancel() {
    if (!thread?.id) return;
    await api.POST("/api/threads/{id}/cancel", {
      params: { path: { id: thread.id } },
    });
    await qc.invalidateQueries({ queryKey: ["threads", thread.id, "messages"] });
  }

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Thread Header */}
      <div className="flex items-center justify-between gap-2 border-b px-4 py-2.5 shrink-0">
        <div className="flex items-center gap-2 min-w-0">
          <h2 className="text-sm font-semibold truncate">
            {thread ? thread.title : `${bot.name} — New Conversation`}
          </h2>
          {thread ? (
            <Badge variant="outline" className="text-[10px]">
              {thread.origin}
            </Badge>
          ) : null}
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          <Badge variant="secondary" className="text-[11px]">
            {bot.harness_type}
            {bot.harness_model ? ` · ${bot.harness_model}` : ""}
          </Badge>
          {thread && onDeleteThread ? (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="h-7 w-7 text-muted-foreground hover:text-destructive"
              aria-label={`Delete thread ${thread.title || "Untitled Thread"}`}
              title="Delete thread"
              data-testid="chat-delete-thread-btn"
              onClick={() => onDeleteThread(thread)}
            >
              <Trash2 className="h-3.5 w-3.5" />
            </Button>
          ) : null}
        </div>
      </div>

      {reconnecting ? (
        <div className="bg-amber-500/15 border-b border-amber-500/30 px-4 py-1.5 text-xs text-amber-700 dark:text-amber-300 flex items-center gap-2">
          <Loader2 className="h-3.5 w-3.5 animate-spin" />
          Connection lost — reconnecting with Last-Event-ID catch-up...
        </div>
      ) : null}

      {computerNotice ? (
        <div
          className="bg-amber-500/10 border-b border-amber-500/30 px-4 py-2 text-xs text-amber-900 dark:text-amber-200 flex items-start justify-between gap-2"
          data-testid="chat-computer-degraded-banner"
        >
          <div className="flex items-start gap-2 min-w-0">
            <AlertTriangle className="h-3.5 w-3.5 shrink-0 mt-0.5 text-amber-600 dark:text-amber-400" />
            <div className="min-w-0 space-y-0.5">
              <p className="font-medium">
                Bot Computer unavailable — continuing without Computer tools
              </p>
              <p className="text-muted-foreground break-words">{computerNotice}</p>
            </div>
          </div>
          <div className="flex items-center gap-1 shrink-0">
            {onOpenSystemSettings ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 px-2 text-[11px]"
                onClick={() => onOpenSystemSettings("runtime")}
              >
                System Settings
              </Button>
            ) : null}
            <Button
              type="button"
              size="icon"
              variant="ghost"
              className="h-6 w-6"
              aria-label="Dismiss notice"
              onClick={() => setComputerNotice(null)}
            >
              <X className="h-3.5 w-3.5" />
            </Button>
          </div>
        </div>
      ) : null}

      {/* Message Timeline */}
      <div className="flex-1 overflow-y-auto p-4 space-y-4 min-h-0" data-testid="chat-timeline">
        {mergedMessages.length === 0 ? (
          <div className="flex flex-col items-center justify-center h-full text-center py-12 space-y-2">
            <p className="text-sm font-medium">Start a conversation with {bot.name}</p>
            <p className="text-xs text-muted-foreground max-w-sm">
              {bot.sandbox_provider === "none"
                ? "Your bot is ready for chat with persistent FTS5 memory, scheduled routines, and attached integrations."
                : "Your bot has persistent FTS5 memory, scheduled routines, attached integrations, and an isolated Linux Computer."}
            </p>
          </div>
        ) : (
          mergedMessages.map((msg) => {
            let tools: ToolEvent[] = [];
            try {
              tools = JSON.parse(msg.tool_events_json || "[]");
            } catch {
              tools = [];
            }
            const isUser = msg.sender_type === "user";
            return (
              <div
                key={msg.id}
                className={`flex flex-col ${isUser ? "items-end" : "items-start"}`}
                data-testid={`chat-msg-${msg.sender_type}`}
              >
                <div
                  className={`max-w-[92%] sm:max-w-[82%] rounded-xl px-3.5 py-2.5 text-sm break-words ${
                    isUser
                      ? "bg-primary text-primary-foreground"
                      : "border bg-card text-card-foreground"
                  }`}
                >
                  {!isUser && msg.thinking_content ? (
                    <details
                      className="mb-2 rounded-md border bg-muted/40 px-2.5 py-1.5 text-xs"
                      data-testid="msg-thinking-block"
                    >
                      <summary className="cursor-pointer select-none font-medium text-muted-foreground">
                        Thinking{msg.status === "streaming" ? "..." : ""}
                      </summary>
                      <p className="mt-1.5 whitespace-pre-wrap text-[11px] text-muted-foreground leading-relaxed">
                        {msg.thinking_content}
                      </p>
                    </details>
                  ) : null}

                  {tools.length > 0 ? (
                    <div className="mb-2">
                      {tools.map((t, idx) => (
                        <ToolCallCard key={t.id || `${msg.id}-tool-${idx}`} tool={t} />
                      ))}
                    </div>
                  ) : null}

                  {isUser ? (
                    <p className="whitespace-pre-wrap">{msg.content}</p>
                  ) : (
                    <div className="prose prose-sm dark:prose-invert max-w-none [&>p]:my-1 [&>ul]:my-1 [&>ol]:my-1">
                      <ReactMarkdown
                        remarkPlugins={[remarkGfm]}
                        components={{
                          code: ({ className, children }) => (
                            <CodeBlock className={className}>{children}</CodeBlock>
                          ),
                        }}
                      >
                        {msg.content || (msg.status === "streaming" ? "..." : "")}
                      </ReactMarkdown>
                    </div>
                  )}

                  {!isUser && msg.status !== "completed" ? (
                    <div className="mt-1.5 text-[11px] text-muted-foreground">
                      {msg.status === "streaming" ? (
                        <div className="flex items-center gap-1.5">
                          <Loader2 className="h-3 w-3 animate-spin" />
                          <span>Streaming...</span>
                        </div>
                      ) : msg.status === "cancelled" ? (
                        <Badge variant="warning" data-testid="msg-cancelled-badge">
                          Cancelled
                        </Badge>
                      ) : (
                        <div
                          className="rounded-md border border-destructive/40 bg-destructive/10 p-2 text-xs text-destructive space-y-1.5 break-words"
                          data-testid="msg-failed-banner"
                        >
                          <p className="font-medium">
                            Failed{msg.error_message ? `: ${msg.error_message}` : ""}
                          </p>
                          {onOpenSystemSettings &&
                          msg.error_message &&
                          /docker|sandbox|llm provider|openai|oauth|reconnect|api key/i.test(
                            msg.error_message,
                          ) ? (
                            <Button
                              type="button"
                              size="sm"
                              variant="outline"
                              className="h-6 px-2 text-[11px]"
                              onClick={() =>
                                onOpenSystemSettings(
                                  /llm provider|openai|oauth|reconnect|api key/i.test(
                                    msg.error_message ?? "",
                                  )
                                    ? "providers"
                                    : "runtime",
                                )
                              }
                            >
                              Open System Settings
                            </Button>
                          ) : null}
                        </div>
                      )}
                    </div>
                  ) : null}

                  {!isUser &&
                  (msg.input_tokens != null || msg.output_tokens != null) ? (
                    <div
                      className="mt-1.5 flex items-center gap-2 text-[10px] text-muted-foreground"
                      data-testid="msg-token-usage"
                    >
                      {msg.input_tokens != null ? <span>{msg.input_tokens} in</span> : null}
                      {msg.output_tokens != null ? <span>{msg.output_tokens} out</span> : null}
                    </div>
                  ) : null}
                </div>
              </div>
            );
          })
        )}
        <div ref={bottomRef} />
      </div>

      {/* Composer */}
      <div className="border-t p-3 shrink-0 bg-background">
        {sendError ? (
          <p className="text-xs text-destructive mb-2" role="alert">
            {sendError}
          </p>
        ) : null}
        <div className="flex items-end gap-2">
          <Textarea
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void handleSend();
              }
            }}
            placeholder={`Message ${bot.name}... (Enter to send, Shift+Enter for newline)`}
            rows={2}
            className="min-h-[44px] max-h-40 resize-none"
            data-testid="chat-input"
          />
          {isStreaming ? (
            <Button
              type="button"
              variant="destructive"
              size="icon"
              onClick={handleCancel}
              aria-label="Stop generation"
              data-testid="chat-stop-btn"
            >
              <Square className="h-4 w-4" />
            </Button>
          ) : (
            <Button
              type="button"
              size="icon"
              disabled={sending || !input.trim()}
              onClick={() => void handleSend()}
              aria-label="Send message"
              data-testid="chat-send-btn"
            >
              <Send className="h-4 w-4" />
            </Button>
          )}
        </div>
      </div>
    </div>
  );
}
