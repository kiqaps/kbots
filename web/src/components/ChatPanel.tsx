import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  AtSign,
  BookOpen,
  Bot,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  Loader2,
  Send,
  Square,
  Trash2,
  User,
  Users,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  api,
  type BotResponse,
  type MessageRow,
  type TeamResponse,
  type ThreadRow,
  type WorkspaceMemberSummary,
} from "@/api/client";
import { MentionChip } from "@/components/ChatMention";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import {
  rehypeChatMentions,
  splitTextWithMentions,
  type MentionMeta,
} from "@/lib/mentions";
import type { SystemSettingsTab } from "@/pages/SystemSettingsPage";

const REMARK_PLUGINS = [remarkGfm];
const TEAM_REHYPE_PLUGINS = [rehypeChatMentions];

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
  threadId: string;
  messageId: string;
  botId?: string | null;
  text: string;
  thinking: string;
  tools: ToolEvent[];
  inputTokens?: number | null;
  outputTokens?: number | null;
  status: "streaming" | "completed" | "failed" | "cancelled";
}

interface MentionOption {
  handle: string;
  label: string;
  subtitle: string;
  kind: "all" | "bot" | "user";
}

function advanceSafeBoundary(text: string, targetIndex: number): number {
  if (targetIndex >= text.length) return text.length;
  if (targetIndex <= 0) return 0;
  const code = text.charCodeAt(targetIndex - 1);
  if (code >= 0xd800 && code <= 0xdbff && targetIndex < text.length) {
    return targetIndex + 1;
  }
  return targetIndex;
}

function renderTextWithMentions(
  text: string,
  onPrimaryBubble: boolean,
  resolveMention: (handle: string) => MentionMeta,
) {
  return splitTextWithMentions(text, { ignoreBackticks: true }).map((seg, idx) => {
    if (seg.type === "mention") {
      return (
        <MentionChip
          key={idx}
          raw={seg.raw}
          meta={resolveMention(seg.handle)}
          onPrimaryBubble={onPrimaryBubble}
        />
      );
    }
    return <span key={idx}>{seg.value}</span>;
  });
}

function findActiveMentionQuery(
  value: string,
  cursor: number,
): { start: number; query: string } | null {
  const prefix = value.slice(0, cursor);
  const match = prefix.match(/(?:^|[^a-zA-Z0-9_-])@([a-zA-Z0-9_-]*)$/);
  if (!match) return null;
  const query = match[1] ?? "";
  const start = cursor - query.length - 1;
  if (start < 0 || value[start] !== "@") return null;
  return { start, query };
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

interface ChatPanelProps {
  bot?: BotResponse | null;
  team?: TeamResponse | null;
  allBots?: BotResponse[];
  workspaceMembers?: WorkspaceMemberSummary[];
  currentUserHandle?: string | null;
  thread: ThreadRow | null;
  onCreateThread: () => Promise<ThreadRow | null>;
  onDeleteThread?: (thread: ThreadRow) => void;
  suspendStream?: boolean;
  onOpenSystemSettings?: (tab?: SystemSettingsTab) => void;
  mentionInsertion?: { handle: string; nonce: number } | null;
}

export function ChatPanel({
  bot,
  team,
  allBots = [],
  workspaceMembers = [],
  currentUserHandle,
  thread,
  onCreateThread,
  onDeleteThread,
  suspendStream = false,
  onOpenSystemSettings,
  mentionInsertion,
}: ChatPanelProps) {
  const isTeamMode = Boolean(team);
  const scopeKey = team ? `team:${team.id}` : bot?.id ?? "";
  const qc = useQueryClient();

  const [input, setInput] = useState("");
  const [cursorPos, setCursorPos] = useState(0);
  const [mentionIdx, setMentionIdx] = useState(0);
  const [slashDismissed, setSlashDismissed] = useState(false);
  const [slashHighlightIdx, setSlashHighlightIdx] = useState(0);
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [computerNotice, setComputerNotice] = useState<string | null>(null);
  const [reconnecting, setReconnecting] = useState(false);
  const [overlays, setOverlays] = useState<Record<string, StreamOverlay>>({});
  const [revealedLengths, setRevealedLengths] = useState<Record<string, number>>({});

  const lastSeqRef = useRef<number>(0);
  const liveMessageIdsRef = useRef<Set<string>>(new Set());
  const rawMessagesRef = useRef<MessageRow[]>([]);
  const overlaysRef = useRef<Record<string, StreamOverlay>>({});
  const revealedRef = useRef<Record<string, number>>({});
  const rafIdRef = useRef<number | null>(null);
  const timelineRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const shouldAutoScrollRef = useRef(true);
  const bottomRef = useRef<HTMLDivElement>(null);

  // Quick mention insertion from Team Members panel
  useEffect(() => {
    if (!mentionInsertion) return;
    const token = `@${mentionInsertion.handle} `;
    setInput((prev) => {
      const needsSpace = prev.length > 0 && !/\s$/.test(prev);
      const next = `${prev}${needsSpace ? " " : ""}${token}`;
      setCursorPos(next.length);
      return next;
    });
    textareaRef.current?.focus();
  }, [mentionInsertion]);

  const botsById = useMemo(() => {
    const map = new Map<string, BotResponse>();
    for (const b of allBots) map.set(b.id, b);
    if (team) {
      for (const b of team.bots) map.set(b.id, b);
    }
    if (bot) map.set(bot.id, bot);
    return map;
  }, [allBots, team, bot]);

  const membersById = useMemo(() => {
    const map = new Map<string, WorkspaceMemberSummary>();
    for (const m of workspaceMembers) map.set(m.id, m);
    return map;
  }, [workspaceMembers]);

  const botsByHandle = useMemo(() => {
    const map = new Map<string, BotResponse>();
    for (const b of allBots) map.set(b.slug.toLowerCase(), b);
    if (team) {
      for (const b of team.bots) map.set(b.slug.toLowerCase(), b);
    }
    if (bot) map.set(bot.slug.toLowerCase(), bot);
    return map;
  }, [allBots, team, bot]);

  const membersByHandle = useMemo(() => {
    const map = new Map<string, WorkspaceMemberSummary>();
    for (const m of workspaceMembers) {
      if (m.handle) map.set(m.handle.toLowerCase(), m);
    }
    return map;
  }, [workspaceMembers]);

  const resolveMentionMeta = useCallback(
    (handle: string): MentionMeta => {
      const normalized = handle.toLowerCase();
      if (normalized === "all") {
        return { kind: "all", handle: "all", label: "All Team Bots" };
      }
      const matchedBot = botsByHandle.get(normalized);
      if (matchedBot) {
        return { kind: "bot", handle: matchedBot.slug, label: matchedBot.name };
      }
      const matchedMember = membersByHandle.get(normalized);
      if (matchedMember) {
        const isSelf = Boolean(
          currentUserHandle &&
            matchedMember.handle.toLowerCase() === currentUserHandle.toLowerCase(),
        );
        return {
          kind: isSelf ? "self" : "user",
          handle: matchedMember.handle,
          label: matchedMember.display_name,
        };
      }
      if (currentUserHandle && normalized === currentUserHandle.toLowerCase()) {
        return { kind: "self", handle: currentUserHandle, label: currentUserHandle };
      }
      return { kind: "unknown", handle: normalized };
    },
    [botsByHandle, membersByHandle, currentUserHandle],
  );

  const markdownComponents = useMemo<Components>(
    () => ({
      code: ({ className, children }) => (
        <CodeBlock className={className}>{children}</CodeBlock>
      ),
      span: ({ node: _node, children, ...props }) => {
        const attrs = props as Record<string, unknown>;
        const mentionHandle = attrs["data-mention"];
        if (typeof mentionHandle === "string" && mentionHandle.length > 0) {
          const raw =
            typeof attrs["data-mention-raw"] === "string"
              ? attrs["data-mention-raw"]
              : `@${mentionHandle}`;
          return <MentionChip raw={raw} meta={resolveMentionMeta(mentionHandle)} />;
        }
        return <span {...props}>{children}</span>;
      },
    }),
    [resolveMentionMeta],
  );

  const mentionOptions = useMemo<MentionOption[]>(() => {
    if (!team) return [];
    const opts: MentionOption[] = [];
    if (team.bots.length > 0) {
      opts.push({
        handle: "all",
        label: "All Team Bots",
        subtitle: `Notify all ${team.bots.length} bots in ${team.name}`,
        kind: "all",
      });
    }
    for (const b of team.bots) {
      opts.push({
        handle: b.slug,
        label: b.name,
        subtitle: b.description || "Team bot",
        kind: "bot",
      });
    }
    for (const u of workspaceMembers) {
      opts.push({
        handle: u.handle,
        label: u.display_name,
        subtitle: "Workspace user (sends notification)",
        kind: "user",
      });
    }
    return opts;
  }, [team, workspaceMembers]);

  const activeMention = useMemo(() => {
    if (!isTeamMode) return null;
    return findActiveMentionQuery(input, cursorPos);
  }, [isTeamMode, input, cursorPos]);

  const filteredMentions = useMemo(() => {
    if (!activeMention) return [];
    const q = activeMention.query.toLowerCase();
    return mentionOptions.filter(
      (opt) =>
        !q ||
        opt.handle.toLowerCase().includes(q) ||
        opt.label.toLowerCase().includes(q),
    );
  }, [activeMention, mentionOptions]);

  useEffect(() => {
    setMentionIdx(0);
  }, [activeMention?.query]);

  function applyMention(option: MentionOption) {
    if (!activeMention) return;
    const before = input.slice(0, activeMention.start);
    const after = input.slice(cursorPos);
    const insert = `@${option.handle} `;
    const next = `${before}${insert}${after}`;
    const nextCursor = before.length + insert.length;
    setInput(next);
    setCursorPos(nextCursor);
    requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(nextCursor, nextCursor);
      }
    });
  }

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

  const botSkillsQuery = useQuery({
    queryKey: ["bots", bot?.id, "skills"],
    enabled: Boolean(bot?.id) && !suspendStream,
    queryFn: async ({ signal }) => {
      const { data } = await api.GET("/api/bots/{id}/skills", {
        params: { path: { id: bot!.id } },
        signal,
      });
      return data ?? [];
    },
  });

  const botSkills = botSkillsQuery.data ?? [];

  // Detect active `/query` token right before the cursor for skill autocomplete
  const slashMatch = useMemo(() => {
    if (slashDismissed || botSkills.length === 0) return null;
    const beforeCursor = input.slice(0, cursorPos);
    const match = /(^|\s)\/([a-z0-9-]*)$/.exec(beforeCursor);
    if (!match) return null;
    const query = match[2] ?? "";
    const tokenStart = beforeCursor.length - query.length - 1;
    const matches = botSkills.filter(
      (s) =>
        s.name.toLowerCase().includes(query.toLowerCase()) ||
        (query.length > 0 && s.description.toLowerCase().includes(query.toLowerCase())),
    );
    if (matches.length === 0) return null;
    return { tokenStart, tokenEnd: cursorPos, query, matches };
  }, [input, cursorPos, slashDismissed, botSkills]);

  useEffect(() => {
    setSlashHighlightIdx(0);
  }, [slashMatch?.query, slashMatch?.matches.length]);

  function applySlashSkill(skillName: string) {
    if (!slashMatch) return;
    const before = input.slice(0, slashMatch.tokenStart);
    const after = input.slice(slashMatch.tokenEnd);
    const insert = `/${skillName} `;
    const next = `${before}${insert}${after}`;
    const nextCursor = before.length + insert.length;
    setInput(next);
    setCursorPos(nextCursor);
    setSlashDismissed(false);
    requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(nextCursor, nextCursor);
      }
    });
  }

  const rawMessages: MessageRow[] = messagesQuery.data ?? [];
  rawMessagesRef.current = rawMessages;

  for (const m of rawMessages) {
    if (m.status === "streaming") {
      liveMessageIdsRef.current.add(m.id);
    }
  }

  // Sequence-aware SSE connection with automatic Last-Event-ID reconnect
  useEffect(() => {
    if (rafIdRef.current !== null) {
      window.cancelAnimationFrame(rafIdRef.current);
      rafIdRef.current = null;
    }
    revealedRef.current = {};
    overlaysRef.current = {};
    setOverlays({});
    setRevealedLengths({});
    setComputerNotice(null);
    lastSeqRef.current = 0;
    setReconnecting(false);
    shouldAutoScrollRef.current = true;
    if (!thread?.id || suspendStream) return;

    const threadId = thread.id;
    const activeBotId = bot?.id ?? null;
    const activeTeamId = team?.id ?? null;
    let closed = false;
    let es: EventSource | null = null;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;

    function connect() {
      if (closed) return;
      const qs = lastSeqRef.current > 0 ? `?last_event_id=${lastSeqRef.current}` : "";
      es = new EventSource(`/api/threads/${threadId}/stream${qs}`, {
        withCredentials: true,
      });

      es.onopen = () => {
        setReconnecting(false);
      };

      es.addEventListener("stream_reset", () => {
        if (closed) return;
        lastSeqRef.current = 0;
      });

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
          if (activeBotId) {
            void qc.invalidateQueries({ queryKey: ["bots", activeBotId, "sandbox"] });
          }
          void qc.invalidateQueries({ queryKey: ["bots"] });
          if (activeTeamId) {
            void qc.invalidateQueries({ queryKey: ["teams"] });
          }
          return;
        }

        if (type === "thread_title_updated") {
          const nextTitle =
            typeof parsed.data.title === "string" ? parsed.data.title.trim() : "";
          if (nextTitle) {
            if (activeBotId) {
              qc.setQueryData<ThreadRow[]>(["threads", activeBotId], (prev) =>
                prev?.map((t) => (t.id === threadId ? { ...t, title: nextTitle } : t)),
              );
              void qc.invalidateQueries({ queryKey: ["threads", activeBotId] });
            }
            if (activeTeamId) {
              qc.setQueryData<ThreadRow[]>(["team-threads", activeTeamId], (prev) =>
                prev?.map((t) => (t.id === threadId ? { ...t, title: nextTitle } : t)),
              );
              void qc.invalidateQueries({ queryKey: ["team-threads", activeTeamId] });
            }
          }
          return;
        }

        if (type === "message_created") {
          const created = parsed.data.message as MessageRow | undefined;
          if (created && created.id) {
            if (created.sender_type === "assistant" && created.status === "streaming") {
              liveMessageIdsRef.current.add(created.id);
            }
            qc.setQueryData<MessageRow[]>(["threads", threadId, "messages"], (prev) => {
              const list = prev ?? [];
              if (list.some((m) => m.id === created.id)) {
                return list;
              }
              return [...list, created];
            });
          }
          return;
        }

        const alreadyCompletedInDb =
          !liveMessageIdsRef.current.has(parsed.message_id) &&
          rawMessagesRef.current.some(
            (m) => m.id === parsed.message_id && m.status === "completed",
          );
        if (alreadyCompletedInDb) {
          return;
        }

        setOverlays((prev) => {
          const existing = prev[parsed.message_id];
          const dbMsg = rawMessagesRef.current.find((m) => m.id === parsed.message_id);
          const base: StreamOverlay =
            existing && existing.threadId === threadId
              ? { ...existing, tools: [...existing.tools] }
              : {
                  threadId,
                  messageId: parsed.message_id,
                  botId: dbMsg?.bot_id ?? activeBotId,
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
              if (activeBotId) {
                void qc.invalidateQueries({ queryKey: ["bots", activeBotId, "sandbox"] });
              }
              void qc.invalidateQueries({ queryKey: ["bots"] });
              if (activeTeamId) {
                void qc.invalidateQueries({ queryKey: ["teams"] });
              }
            }
            if (toolName === "activate_skill") {
              void qc.invalidateQueries({ queryKey: ["threads", threadId, "skills"] });
            }
          } else if (type === "tool_call_result") {
            const tid = String(parsed.data.id ?? "");
            const idx = base.tools.findIndex((t) => t.id === tid);
            if (idx >= 0) {
              const toolName = base.tools[idx].tool_name;
              base.tools[idx] = {
                ...base.tools[idx],
                is_error: Boolean(parsed.data.is_error),
                status: parsed.data.is_error ? "error" : "completed",
                output_preview: String(parsed.data.output_preview ?? ""),
              };
              if (activeTeamId && toolName.startsWith("team_file_")) {
                void qc.invalidateQueries({ queryKey: ["teams", activeTeamId, "files"] });
              }
            }
          } else if (type === "message_completed") {
            const st = String(parsed.data.status ?? "completed");
            base.status = st === "cancelled" ? "cancelled" : "completed";
            if (
              typeof parsed.data.content === "string" &&
              parsed.data.content.length >= base.text.length
            ) {
              base.text = parsed.data.content;
            }
            if (
              typeof parsed.data.thinking_content === "string" &&
              parsed.data.thinking_content.length >= base.thinking.length
            ) {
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
            void qc.invalidateQueries({ queryKey: ["threads", threadId, "skills"] });
            if (activeBotId) {
              void qc.invalidateQueries({ queryKey: ["bots", activeBotId, "routines"] });
              void qc.invalidateQueries({ queryKey: ["bots", activeBotId, "memory"] });
              void qc.invalidateQueries({ queryKey: ["bots", activeBotId, "sandbox"] });
            }
            if (activeTeamId) {
              void qc.invalidateQueries({ queryKey: ["teams", activeTeamId, "files"] });
            }
          } else if (type === "error") {
            base.status = "failed";
            void qc.invalidateQueries({ queryKey: ["threads", threadId, "messages"] });
          }

          return { ...prev, [parsed.message_id]: base };
        });
      };

      for (const t of [
        "message_created",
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
  }, [thread?.id, scopeKey, bot?.id, team?.id, qc, suspendStream]);

  const activeOverlays = useMemo(() => {
    const out: Record<string, StreamOverlay> = {};
    for (const [id, ov] of Object.entries(overlays)) {
      if (ov.threadId === thread?.id) {
        out[id] = ov;
        if (ov.status === "streaming") {
          liveMessageIdsRef.current.add(id);
        }
      }
    }
    return out;
  }, [overlays, thread?.id]);

  overlaysRef.current = activeOverlays;

  useEffect(() => {
    return () => {
      if (rafIdRef.current !== null) {
        window.cancelAnimationFrame(rafIdRef.current);
        rafIdRef.current = null;
      }
    };
  }, []);

  // Multi-message frame-paced token reveal across concurrent streaming overlays
  useEffect(() => {
    const entries = Object.values(activeOverlays);
    if (entries.length === 0) {
      if (rafIdRef.current !== null) {
        window.cancelAnimationFrame(rafIdRef.current);
        rafIdRef.current = null;
      }
      if (Object.keys(revealedRef.current).length > 0) {
        revealedRef.current = {};
        setRevealedLengths({});
      }
      return;
    }

    let needsAnim = false;
    let immediateChanged = false;
    const nextRevealed = { ...revealedRef.current };

    for (const ov of entries) {
      const shouldAnimate =
        liveMessageIdsRef.current.has(ov.messageId) || ov.status === "streaming";
      const cur = nextRevealed[ov.messageId] ?? (shouldAnimate ? 0 : ov.text.length);
      if (!shouldAnimate || ov.status === "cancelled" || ov.status === "failed") {
        if (cur !== ov.text.length) {
          nextRevealed[ov.messageId] = ov.text.length;
          immediateChanged = true;
        }
      } else if (cur > ov.text.length) {
        nextRevealed[ov.messageId] = ov.text.length;
        immediateChanged = true;
      } else if (cur < ov.text.length) {
        needsAnim = true;
      }
    }

    if (immediateChanged) {
      revealedRef.current = nextRevealed;
      setRevealedLengths(nextRevealed);
    }

    const stepReveal = () => {
      rafIdRef.current = null;
      const targets = Object.values(overlaysRef.current);
      const updated = { ...revealedRef.current };
      let more = false;
      let changed = false;

      for (const target of targets) {
        const shouldAnim =
          liveMessageIdsRef.current.has(target.messageId) || target.status === "streaming";
        if (!shouldAnim || target.status === "cancelled" || target.status === "failed") {
          continue;
        }
        const curLen = Math.min(updated[target.messageId] ?? 0, target.text.length);
        const remaining = target.text.length - curLen;
        if (remaining <= 0) continue;

        const step = remaining <= 4 ? remaining : Math.max(2, Math.ceil(remaining / 7));
        const nextLen = advanceSafeBoundary(
          target.text,
          Math.min(target.text.length, curLen + step),
        );
        updated[target.messageId] = nextLen;
        changed = true;
        if (nextLen < target.text.length) {
          more = true;
        }
      }

      if (changed) {
        revealedRef.current = updated;
        setRevealedLengths(updated);
      }
      if (more) {
        rafIdRef.current = window.requestAnimationFrame(stepReveal);
      }
    };

    if (needsAnim && rafIdRef.current === null) {
      rafIdRef.current = window.requestAnimationFrame(stepReveal);
    }
  }, [activeOverlays]);

  function getVisibleOverlayText(ov: StreamOverlay): { text: string; catchingUp: boolean } {
    const isLive = liveMessageIdsRef.current.has(ov.messageId) || ov.status === "streaming";
    const len =
      ov.messageId in revealedLengths
        ? Math.min(revealedLengths[ov.messageId], ov.text.length)
        : isLive
          ? 0
          : ov.text.length;
    const catchingUp =
      liveMessageIdsRef.current.has(ov.messageId) &&
      len < ov.text.length &&
      (ov.status === "streaming" || ov.status === "completed");
    return { text: ov.text.slice(0, len), catchingUp };
  }

  const mergedMessages: MessageRow[] = rawMessages.map((m) => {
    const ov = activeOverlays[m.id];
    if (!ov) return m;
    const { text: visText, catchingUp } = getVisibleOverlayText(ov);
    if (m.status === "streaming" || (catchingUp && liveMessageIdsRef.current.has(m.id))) {
      return {
        ...m,
        content: ov.text ? visText : m.content,
        thinking_content: ov.thinking || m.thinking_content,
        input_tokens: ov.inputTokens ?? m.input_tokens,
        output_tokens: ov.outputTokens ?? m.output_tokens,
        status: catchingUp ? "streaming" : ov.status,
        tool_events_json: ov.tools.length > 0 ? JSON.stringify(ov.tools) : m.tool_events_json,
      };
    }
    return m;
  });

  // Append any streaming overlay not yet reflected in rawMessages
  for (const ov of Object.values(activeOverlays)) {
    const { text: visText, catchingUp } = getVisibleOverlayText(ov);
    if (
      (ov.status === "streaming" || catchingUp) &&
      !rawMessages.some((m) => m.id === ov.messageId)
    ) {
      mergedMessages.push({
        id: ov.messageId,
        workspace_id: team?.workspace_id ?? bot?.workspace_id ?? "",
        thread_id: ov.threadId,
        bot_id: ov.botId ?? bot?.id ?? null,
        sender_type: "assistant",
        sender_user_id: null,
        content: visText,
        thinking_content: ov.thinking || null,
        tool_events_json: JSON.stringify(ov.tools),
        status: catchingUp ? "streaming" : ov.status,
        error_message: null,
        input_tokens: ov.inputTokens ?? null,
        output_tokens: ov.outputTokens ?? null,
        created_at: new Date().toISOString(),
        completed_at: null,
      });
    }
  }

  const streamingMessageCount = mergedMessages.filter((m) => m.status === "streaming").length;
  const isStreaming =
    streamingMessageCount > 0 ||
    Object.values(activeOverlays).some((ov) => ov.status === "streaming");

  const totalVisibleOverlayChars = Object.values(activeOverlays).reduce(
    (sum, ov) => sum + (revealedLengths[ov.messageId] ?? 0) + ov.thinking.length + ov.tools.length,
    0,
  );

  useEffect(() => {
    if (!shouldAutoScrollRef.current) return;
    const el = timelineRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    } else {
      bottomRef.current?.scrollIntoView({ behavior: "auto" });
    }
  }, [mergedMessages.length, totalVisibleOverlayChars]);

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

      const { data, error } = await api.POST("/api/threads/{id}/messages", {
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
      setCursorPos(0);
      shouldAutoScrollRef.current = true;

      if (data?.user_message) {
        const spawnedAssistants: MessageRow[] =
          data.assistant_messages && data.assistant_messages.length > 0
            ? data.assistant_messages
            : data.assistant_message
              ? [data.assistant_message]
              : [];
        for (const asst of spawnedAssistants) {
          liveMessageIdsRef.current.add(asst.id);
        }
        qc.setQueryData<MessageRow[]>(["threads", targetThread.id, "messages"], (prev) => {
          const existing = prev ?? [];
          const byId = new Map(existing.map((m) => [m.id, m]));
          byId.set(data.user_message.id, data.user_message);
          for (const asst of spawnedAssistants) {
            const cur = byId.get(asst.id);
            if (!cur || cur.status === "streaming") {
              byId.set(asst.id, asst);
            }
          }
          return Array.from(byId.values());
        });
      } else {
        await qc.invalidateQueries({ queryKey: ["threads", targetThread.id, "messages"] });
      }
    } finally {
      setSending(false);
    }
  }

  async function handleCancel(messageId?: string) {
    if (!thread?.id) return;
    await api.POST("/api/threads/{id}/cancel", {
      params: {
        path: { id: thread.id },
        query: messageId ? { message_id: messageId } : undefined,
      },
    });
    await qc.invalidateQueries({ queryKey: ["threads", thread.id, "messages"] });
  }

  const headerTitle = thread
    ? thread.title
    : team
      ? `${team.name} — New Team Thread`
      : `${bot?.name ?? "Bot"} — New Conversation`;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Thread Header */}
      <div className="flex items-center justify-between gap-2 border-b px-4 py-2.5 shrink-0">
        <div className="flex items-center gap-2 min-w-0">
          {isTeamMode ? <Users className="h-4 w-4 text-primary shrink-0" /> : null}
          <h2 className="text-sm font-semibold truncate">{headerTitle}</h2>
          {thread ? (
            <Badge variant="outline" className="text-[10px]">
              {isTeamMode ? "team" : thread.origin}
            </Badge>
          ) : null}
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          {team ? (
            <Badge variant="secondary" className="text-[11px]">
              {team.bots.length} {team.bots.length === 1 ? "bot" : "bots"}
            </Badge>
          ) : bot ? (
            <Badge variant="secondary" className="text-[11px]">
              {bot.harness_type}
              {bot.harness_model ? ` · ${bot.harness_model}` : ""}
            </Badge>
          ) : null}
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
      <div
        ref={timelineRef}
        onScroll={() => {
          const el = timelineRef.current;
          if (!el) return;
          const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
          shouldAutoScrollRef.current = distFromBottom <= 80;
        }}
        className="flex-1 overflow-y-auto p-4 space-y-4 min-h-0"
        data-testid="chat-timeline"
      >
        {mergedMessages.length === 0 ? (
          <div className="flex flex-col items-center justify-center h-full text-center py-12 space-y-2">
            {team ? (
              <>
                <Users className="h-8 w-8 text-primary/70" />
                <p className="text-sm font-medium">Start a thread with {team.name}</p>
                <p className="text-xs text-muted-foreground max-w-md">
                  Bots read the full thread history and act when mentioned via{" "}
                  <code className="rounded bg-muted px-1 py-0.5">@handle</code> or{" "}
                  <code className="rounded bg-muted px-1 py-0.5">@all</code>. They can also mention
                  each other, notify you with your <code className="rounded bg-muted px-1 py-0.5">@handle</code>,
                  and collaborate in the shared Files workspace.
                </p>
                {team.bots.length > 0 ? (
                  <div className="flex flex-wrap items-center justify-center gap-1.5 pt-2">
                    {team.bots.map((member) => (
                      <button
                        key={member.id}
                        type="button"
                        onClick={() => {
                          const token = `@${member.slug} `;
                          setInput((prev) => `${prev}${prev && !/\s$/.test(prev) ? " " : ""}${token}`);
                          textareaRef.current?.focus();
                        }}
                        className="inline-flex items-center gap-1 rounded-full border bg-card px-2.5 py-1 text-xs hover:bg-accent cursor-pointer"
                      >
                        <Bot className="h-3 w-3 text-primary" />
                        <span>{member.name}</span>
                        <span className="font-mono text-muted-foreground">@{member.slug}</span>
                      </button>
                    ))}
                  </div>
                ) : (
                  <p className="text-xs text-amber-600 dark:text-amber-400">
                    This team currently has no bots. Add bots in the Members panel to collaborate.
                  </p>
                )}
              </>
            ) : bot ? (
              <>
                <p className="text-sm font-medium">Start a conversation with {bot.name}</p>
                <p className="text-xs text-muted-foreground max-w-sm">
                  {bot.sandbox_provider === "none"
                    ? "Your bot is ready for chat with persistent memory, scheduled routines, and attached integrations."
                    : "Your bot has persistent memory, scheduled routines, attached integrations, and an isolated Linux Computer."}
                </p>
              </>
            ) : null}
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
            const msgBot = !isUser && msg.bot_id ? botsById.get(msg.bot_id) : null;
            const msgUser = isUser && msg.sender_user_id ? membersById.get(msg.sender_user_id) : null;

            return (
              <div
                key={msg.id}
                className={`flex flex-col ${isUser ? "items-end" : "items-start"}`}
                data-testid={`chat-msg-${msg.sender_type}`}
                data-bot-handle={msgBot?.slug}
              >
                {isTeamMode ? (
                  <div className="mb-1 flex items-center gap-1.5 px-1 text-[11px] text-muted-foreground">
                    {isUser ? (
                      <>
                        <User className="h-3 w-3" />
                        <span className="font-medium text-foreground">
                          {msgUser?.display_name ?? "User"}
                        </span>
                        {msgUser?.handle ? (
                          <span className="font-mono">@{msgUser.handle}</span>
                        ) : null}
                      </>
                    ) : (
                      <>
                        <Bot className="h-3 w-3 text-primary" />
                        <span className="font-medium text-foreground">
                          {msgBot?.name ?? "Bot"}
                        </span>
                        {msgBot?.slug ? (
                          <span className="font-mono">@{msgBot.slug}</span>
                        ) : null}
                        {msg.status === "streaming" ? (
                          <button
                            type="button"
                            onClick={() => void handleCancel(msg.id)}
                            className="ml-1 inline-flex items-center gap-0.5 rounded px-1 py-0 text-[10px] text-destructive hover:bg-destructive/10 cursor-pointer"
                            title="Stop this bot"
                            data-testid={`stop-msg-btn-${msg.id}`}
                          >
                            <Square className="h-2.5 w-2.5" />
                            Stop
                          </button>
                        ) : null}
                      </>
                    )}
                  </div>
                ) : null}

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
                    <p className="whitespace-pre-wrap">
                      {isTeamMode
                        ? renderTextWithMentions(msg.content, true, resolveMentionMeta)
                        : msg.content}
                    </p>
                  ) : msg.content ? (
                    <div
                      className={`prose prose-sm dark:prose-invert max-w-none [&>p]:my-1 [&>ul]:my-1 [&>ol]:my-1 ${
                        msg.status === "streaming" ? "streaming-markdown" : ""
                      }`}
                      data-streaming={msg.status === "streaming" ? "true" : undefined}
                    >
                      <ReactMarkdown
                        remarkPlugins={REMARK_PLUGINS}
                        rehypePlugins={isTeamMode ? TEAM_REHYPE_PLUGINS : undefined}
                        components={markdownComponents}
                      >
                        {msg.content}
                      </ReactMarkdown>
                    </div>
                  ) : msg.status === "streaming" &&
                    !msg.thinking_content &&
                    tools.length === 0 ? (
                    <div
                      className="flex items-center gap-1 py-1 text-muted-foreground"
                      data-testid="msg-waiting-indicator"
                      aria-label="Generating response"
                    >
                      <span className="h-1.5 w-1.5 rounded-full bg-current animate-bounce [animation-delay:-0.3s]" />
                      <span className="h-1.5 w-1.5 rounded-full bg-current animate-bounce [animation-delay:-0.15s]" />
                      <span className="h-1.5 w-1.5 rounded-full bg-current animate-bounce" />
                    </div>
                  ) : null}

                  {!isUser &&
                  (msg.status === "cancelled" || msg.status === "failed") ? (
                    <div className="mt-1.5 text-[11px] text-muted-foreground">
                      {msg.status === "cancelled" ? (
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
      <div className="relative border-t p-3 shrink-0 bg-background">
        {/* @mention autocomplete popover (team threads) */}
        {isTeamMode && activeMention && filteredMentions.length > 0 ? (
          <div
            className="absolute bottom-full left-3 right-3 mb-1.5 max-h-56 overflow-y-auto rounded-lg border bg-popover text-popover-foreground shadow-lg p-1 z-30"
            data-testid="mention-autocomplete"
          >
            {filteredMentions.map((opt, idx) => (
              <button
                key={`${opt.kind}-${opt.handle}`}
                type="button"
                onMouseDown={(e) => {
                  e.preventDefault();
                  applyMention(opt);
                }}
                data-testid={`mention-option-${opt.handle}`}
                className={`w-full flex items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left text-xs cursor-pointer ${
                  idx === mentionIdx ? "bg-accent text-accent-foreground" : "hover:bg-accent/50"
                }`}
              >
                <div className="flex items-center gap-2 min-w-0">
                  {opt.kind === "all" ? (
                    <AtSign className="h-3.5 w-3.5 text-primary shrink-0" />
                  ) : opt.kind === "bot" ? (
                    <Bot className="h-3.5 w-3.5 text-primary shrink-0" />
                  ) : (
                    <User className="h-3.5 w-3.5 text-muted-foreground shrink-0" />
                  )}
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5">
                      <span className="font-mono font-semibold">@{opt.handle}</span>
                      <span className="truncate font-medium">{opt.label}</span>
                    </div>
                    <p className="text-[11px] text-muted-foreground truncate">{opt.subtitle}</p>
                  </div>
                </div>
                <Badge variant="outline" className="text-[10px] shrink-0">
                  {opt.kind}
                </Badge>
              </button>
            ))}
          </div>
        ) : slashMatch ? (
          <div
            className="absolute bottom-full left-3 right-3 mb-1.5 rounded-lg border bg-popover text-popover-foreground shadow-lg overflow-hidden z-30 max-h-56 overflow-y-auto"
            role="listbox"
            aria-label="Available skills"
            data-testid="skill-slash-autocomplete"
          >
            <div className="px-2.5 py-1 border-b bg-muted/40 flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-muted-foreground">
              <span className="flex items-center gap-1">
                <BookOpen className="h-3 w-3" />
                Skills
              </span>
              <span>Tab / Enter to insert</span>
            </div>
            {slashMatch.matches.map((skill, idx) => {
              const active = idx === slashHighlightIdx;
              return (
                <button
                  key={skill.id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  data-testid={`skill-slash-option-${skill.name}`}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    applySlashSkill(skill.name);
                  }}
                  onMouseEnter={() => setSlashHighlightIdx(idx)}
                  className={`w-full px-2.5 py-1.5 text-left flex flex-col gap-0.5 cursor-pointer transition-colors ${
                    active ? "bg-accent text-accent-foreground" : "hover:bg-accent/60"
                  }`}
                >
                  <span className="font-mono text-xs font-semibold">/{skill.name}</span>
                  <span className="text-[11px] text-muted-foreground line-clamp-1">
                    {skill.description}
                  </span>
                </button>
              );
            })}
          </div>
        ) : null}

        {sendError ? (
          <p className="text-xs text-destructive mb-2" role="alert">
            {sendError}
          </p>
        ) : null}

        <div className="flex items-end gap-2">
          <Textarea
            ref={textareaRef}
            value={input}
            onChange={(e) => {
              setInput(e.target.value);
              setCursorPos(e.target.selectionStart ?? e.target.value.length);
              setSlashDismissed(false);
            }}
            onClick={(e) => {
              setCursorPos(e.currentTarget.selectionStart ?? input.length);
            }}
            onKeyUp={(e) => {
              setCursorPos(e.currentTarget.selectionStart ?? input.length);
            }}
            onKeyDown={(e) => {
              if (isTeamMode && activeMention && filteredMentions.length > 0) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setMentionIdx((i) => (i + 1) % filteredMentions.length);
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setMentionIdx(
                    (i) => (i - 1 + filteredMentions.length) % filteredMentions.length,
                  );
                  return;
                }
                if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
                  e.preventDefault();
                  applyMention(filteredMentions[mentionIdx] ?? filteredMentions[0]);
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setCursorPos(0);
                  return;
                }
              }
              if (slashMatch) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setSlashHighlightIdx((i) => (i + 1) % slashMatch.matches.length);
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setSlashHighlightIdx(
                    (i) => (i - 1 + slashMatch.matches.length) % slashMatch.matches.length,
                  );
                  return;
                }
                if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
                  e.preventDefault();
                  const chosen = slashMatch.matches[slashHighlightIdx] ?? slashMatch.matches[0];
                  if (chosen) applySlashSkill(chosen.name);
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setSlashDismissed(true);
                  return;
                }
              }
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void handleSend();
              }
            }}
            placeholder={
              team
                ? `Message ${team.name}... Use @handle or @all to invoke bots (Enter to send)`
                : botSkills.length > 0
                  ? `Message ${bot?.name ?? "bot"}... (Type / for skills, Enter to send)`
                  : `Message ${bot?.name ?? "bot"}... (Enter to send, Shift+Enter for newline)`
            }
            rows={2}
            className="min-h-[44px] max-h-40 resize-none"
            data-testid="chat-input"
          />
          {isTeamMode ? (
            <div className="flex items-center gap-1.5 shrink-0">
              {isStreaming ? (
                <Button
                  type="button"
                  variant="destructive"
                  size="icon"
                  onClick={() => void handleCancel()}
                  aria-label="Stop all active bots"
                  title="Stop all active bots"
                  data-testid="chat-stop-btn"
                >
                  <Square className="h-4 w-4" />
                </Button>
              ) : null}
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
            </div>
          ) : isStreaming ? (
            <Button
              type="button"
              variant="destructive"
              size="icon"
              onClick={() => void handleCancel()}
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
