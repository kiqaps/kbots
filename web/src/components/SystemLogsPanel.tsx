import { useEffect, useMemo, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Activity,
  ChevronDown,
  ChevronRight,
  Download,
  Pause,
  Play,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Trash2,
} from "lucide-react";
import { api, extractErrorMessage, type LogEntry } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";

const MAX_UI_ENTRIES = 600;

const FILTER_PRESETS: Array<{ label: string; directive: string }> = [
  {
    label: "Default",
    directive:
      "info,kbots=debug,kbots_cli=debug,kbots_server=debug,kbots_harness=debug,kbots_sandbox=debug,kbots_routines=debug,kbots_integrations=debug,kbots_db=info,kbots_emulators=info,tower_http=warn,sqlx=warn",
  },
  {
    label: "Verbose (debug)",
    directive:
      "info,kbots=debug,kbots_cli=debug,kbots_server=debug,kbots_harness=debug,kbots_sandbox=debug,kbots_routines=debug,kbots_integrations=debug,kbots_db=debug,kbots_emulators=debug,tower_http=info,sqlx=warn",
  },
  {
    label: "Trace Agent & Sandbox",
    directive:
      "info,kbots_server=debug,kbots_harness=trace,kbots_sandbox=trace,kbots_routines=debug,tower_http=warn,sqlx=warn",
  },
  {
    label: "Warn & Error",
    directive: "warn",
  },
];

function levelBadgeVariant(level: string): "destructive" | "warning" | "secondary" | "outline" | "default" {
  switch (level.toUpperCase()) {
    case "ERROR":
      return "destructive";
    case "WARN":
      return "warning";
    case "INFO":
      return "default";
    case "DEBUG":
      return "secondary";
    default:
      return "outline";
  }
}

function formatShortTime(ts: string): string {
  const idx = ts.indexOf("T");
  if (idx === -1) return ts;
  return ts.slice(idx + 1).replace("Z", "");
}

function extractHighlights(entry: LogEntry): Array<{ k: string; v: string }> {
  const result: Array<{ k: string; v: string }> = [];
  const seen = new Set<string>();
  const priorityKeys = [
    "status",
    "latency_ms",
    "duration_ms",
    "request_id",
    "bot_id",
    "thread_id",
    "tool_name",
    "routine_id",
    "error",
  ];

  const all = new Map<string, unknown>();
  for (const span of entry.spans ?? []) {
    for (const [k, v] of Object.entries(span.fields ?? {})) {
      all.set(k, v);
    }
  }
  for (const [k, v] of Object.entries(entry.fields ?? {})) {
    all.set(k, v);
  }

  for (const key of priorityKeys) {
    if (all.has(key) && !seen.has(key)) {
      seen.add(key);
      const raw = all.get(key);
      const formatted = typeof raw === "string" ? raw : JSON.stringify(raw);
      result.push({
        k: key,
        v: formatted.length > 48 ? `${formatted.slice(0, 45)}...` : formatted,
      });
    }
  }
  return result.slice(0, 5);
}

export function SystemLogsPanel() {
  const qc = useQueryClient();
  const [entries, setEntries] = useState<LogEntry[]>([]);
  const [streaming, setStreaming] = useState(true);
  const [connected, setConnected] = useState(false);
  const [autoScroll, setAutoScroll] = useState(true);
  const [level, setLevel] = useState<string>("debug");
  const [target, setTarget] = useState<string>("");
  const [search, setSearch] = useState<string>("");
  const [expandedId, setExpandedId] = useState<number | null>(null);
  const [filterInput, setFilterInput] = useState<string>("");
  const [filterDirty, setFilterDirty] = useState(false);
  const [savingFilter, setSavingFilter] = useState(false);
  const [filterMsg, setFilterMsg] = useState<string | null>(null);
  const [filterErr, setFilterErr] = useState<string | null>(null);

  const listRef = useRef<HTMLDivElement | null>(null);

  const configQuery = useQuery({
    queryKey: ["system", "logs", "config"],
    refetchInterval: streaming ? 5000 : false,
    queryFn: async () => (await api.GET("/api/system/logs/config")).data,
  });

  useEffect(() => {
    if (configQuery.data?.filter && !filterDirty) {
      setFilterInput(configQuery.data.filter);
    }
  }, [configQuery.data?.filter, filterDirty]);

  const streamUrl = useMemo(() => {
    const params = new URLSearchParams();
    if (level && level !== "all") params.set("level", level);
    if (target.trim()) params.set("target", target.trim());
    if (search.trim()) params.set("search", search.trim());
    params.set("limit", "200");
    return `/api/system/logs/stream?${params.toString()}`;
  }, [level, target, search]);

  useEffect(() => {
    if (!streaming) {
      setConnected(false);
      return;
    }

    setEntries([]);
    const es = new EventSource(streamUrl, { withCredentials: true });
    es.onopen = () => setConnected(true);
    es.onerror = () => setConnected(false);
    es.addEventListener("log", (ev) => {
      try {
        const parsed = JSON.parse((ev as MessageEvent).data) as LogEntry;
        setEntries((prev) => {
          if (prev.length > 0 && prev[prev.length - 1].id === parsed.id) {
            return prev;
          }
          const next = [...prev, parsed];
          return next.length > MAX_UI_ENTRIES ? next.slice(next.length - MAX_UI_ENTRIES) : next;
        });
      } catch {
        // Ignore malformed SSE frames
      }
    });

    return () => {
      es.close();
      setConnected(false);
    };
  }, [streamUrl, streaming]);

  useEffect(() => {
    if (autoScroll && listRef.current) {
      listRef.current.scrollTop = listRef.current.scrollHeight;
    }
  }, [entries, autoScroll]);

  async function handleRefreshSnapshot() {
    const { data } = await api.GET("/api/system/logs", {
      params: {
        query: {
          level: level === "all" ? undefined : level,
          target: target.trim() || undefined,
          search: search.trim() || undefined,
          limit: 200,
        },
      },
    });
    if (data) {
      setEntries(data.entries);
      qc.setQueryData(["system", "logs", "config"], data.stats);
    }
  }

  async function handleApplyFilter(directive: string) {
    setSavingFilter(true);
    setFilterErr(null);
    setFilterMsg(null);
    try {
      const { data, error } = await api.PUT("/api/system/logs/filter", {
        body: { filter: directive },
      });
      if (error || !data) {
        setFilterErr(await extractErrorMessage(error, "Failed to update log filter"));
      } else {
        setFilterInput(data.filter);
        setFilterDirty(false);
        setFilterMsg("Runtime log filter updated.");
        qc.setQueryData(["system", "logs", "config"], data);
      }
    } finally {
      setSavingFilter(false);
    }
  }

  function handleDownloadJsonl() {
    const content = entries.map((e) => JSON.stringify(e)).join("\n") + "\n";
    const blob = new Blob([content], { type: "application/x-ndjson" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `kbots-logs-${new Date().toISOString().replace(/[:.]/g, "-")}.jsonl`;
    a.click();
    URL.revokeObjectURL(url);
  }

  const stats = configQuery.data;

  return (
    <Card data-testid="system-logs-card">
      <CardHeader className="flex flex-row items-start justify-between gap-2 space-y-0">
        <div className="space-y-1">
          <CardTitle className="flex items-center gap-2">
            <Activity className="h-4 w-4" />
            System Logs &amp; Observability
            {streaming ? (
              <Badge variant={connected ? "success" : "secondary"} className="text-[10px]">
                {connected ? "Live SSE" : "Connecting"}
              </Badge>
            ) : (
              <Badge variant="outline" className="text-[10px]">
                Paused
              </Badge>
            )}
          </CardTitle>
          <CardDescription>
            Real-time structured telemetry, correlation spans, and zero-restart log level control
          </CardDescription>
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={() => setStreaming((s) => !s)}
            data-testid="logs-toggle-stream-btn"
          >
            {streaming ? (
              <>
                <Pause className="h-3.5 w-3.5 mr-1" />
                Pause
              </>
            ) : (
              <>
                <Play className="h-3.5 w-3.5 mr-1" />
                Resume
              </>
            )}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={() => void handleRefreshSnapshot()}
            title="Refresh snapshot"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={handleDownloadJsonl}
            disabled={entries.length === 0}
            title="Export visible entries as JSONL"
          >
            <Download className="h-3.5 w-3.5" />
          </Button>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-8 text-xs"
            onClick={() => setEntries([])}
            title="Clear view"
          >
            <Trash2 className="h-3.5 w-3.5" />
          </Button>
        </div>
      </CardHeader>

      <CardContent className="space-y-4">
        {/* Diagnostics summary */}
        {stats ? (
          <div className="rounded-lg border bg-muted/20 p-3 space-y-2 text-xs">
            <div className="flex flex-wrap items-center gap-1.5">
              <Badge variant="outline">PID {stats.pid}</Badge>
              <Badge variant="outline">
                Buffer {stats.buffered_events}/{stats.buffer_capacity}
              </Badge>
              <Badge variant="outline">Total {stats.total_events}</Badge>
              <Badge variant={stats.levels.error > 0 ? "destructive" : "secondary"}>
                ERR {stats.levels.error}
              </Badge>
              <Badge variant={stats.levels.warn > 0 ? "warning" : "secondary"}>
                WARN {stats.levels.warn}
              </Badge>
              <Badge variant="secondary">INFO {stats.levels.info}</Badge>
              <Badge variant="secondary">DEBUG {stats.levels.debug}</Badge>
              {stats.dropped_file_events > 0 ? (
                <Badge variant="warning">Dropped {stats.dropped_file_events}</Badge>
              ) : null}
            </div>
            {stats.log_file_path ? (
              <p className="text-[11px] font-mono text-muted-foreground break-all">
                Log file: {stats.log_file_path}
              </p>
            ) : (
              <p className="text-[11px] text-muted-foreground">
                Persistent file sink disabled (in-memory ring buffer &amp; console active)
              </p>
            )}
          </div>
        ) : null}

        {/* Runtime EnvFilter Reload Control */}
        <div className="space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-xs font-medium text-muted-foreground flex items-center gap-1.5">
              <SlidersHorizontal className="h-3.5 w-3.5" />
              Runtime Tracing Filter (zero-restart)
            </p>
            <div className="flex flex-wrap gap-1">
              {FILTER_PRESETS.map((preset) => (
                <Button
                  key={preset.label}
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 px-2 text-[11px]"
                  disabled={savingFilter}
                  onClick={() => void handleApplyFilter(preset.directive)}
                >
                  {preset.label}
                </Button>
              ))}
            </div>
          </div>
          <form
            className="flex flex-col sm:flex-row gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              void handleApplyFilter(filterInput);
            }}
          >
            <Input
              className="font-mono text-xs"
              value={filterInput}
              onChange={(e) => {
                setFilterInput(e.target.value);
                setFilterDirty(true);
              }}
              placeholder="info,kbots_server=debug,kbots_harness=trace"
              data-testid="logs-filter-input"
            />
            <Button
              type="submit"
              size="sm"
              disabled={savingFilter || !filterInput.trim()}
              data-testid="logs-apply-filter-btn"
            >
              Apply Filter
            </Button>
          </form>
          {filterMsg ? <p className="text-xs text-emerald-500">{filterMsg}</p> : null}
          {filterErr ? <p className="text-xs text-destructive">{filterErr}</p> : null}
        </div>

        {/* Viewer Filter Controls */}
        <div className="grid grid-cols-1 sm:grid-cols-12 gap-2">
          <div className="sm:col-span-3">
            <Select
              aria-label="Minimum log level"
              value={level}
              onChange={(e) => setLevel(e.target.value)}
              data-testid="logs-level-select"
            >
              <option value="all">All levels</option>
              <option value="trace">TRACE+</option>
              <option value="debug">DEBUG+</option>
              <option value="info">INFO+</option>
              <option value="warn">WARN+</option>
              <option value="error">ERROR only</option>
            </Select>
          </div>
          <div className="sm:col-span-4">
            <Input
              placeholder="Target (e.g. kbots_harness, http)"
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              className="text-xs font-mono"
            />
          </div>
          <div className="sm:col-span-5 relative">
            <Search className="h-3.5 w-3.5 text-muted-foreground absolute left-2.5 top-2.5 pointer-events-none" />
            <Input
              placeholder="Search message, request_id, bot_id..."
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              className="pl-8 text-xs"
            />
          </div>
        </div>

        {/* Structured Log Feed */}
        <div
          ref={listRef}
          onScroll={(e) => {
            const el = e.currentTarget;
            const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 32;
            if (atBottom !== autoScroll) setAutoScroll(atBottom);
          }}
          className="h-96 overflow-y-auto rounded-lg border bg-zinc-950/95 text-zinc-100 font-mono text-[11px] divide-y divide-zinc-800/80"
          data-testid="logs-entries-list"
        >
          {entries.length === 0 ? (
            <div className="h-full flex items-center justify-center text-zinc-400 p-4">
              No matching log entries yet.
            </div>
          ) : (
            entries.map((entry) => {
              const isExpanded = expandedId === entry.id;
              const highlights = extractHighlights(entry);
              return (
                <div key={entry.id} className="hover:bg-zinc-900/80">
                  <button
                    type="button"
                    onClick={() => setExpandedId(isExpanded ? null : entry.id)}
                    className="w-full text-left px-2.5 py-1.5 flex items-start gap-2"
                  >
                    <span className="mt-0.5 text-zinc-500 shrink-0">
                      {isExpanded ? (
                        <ChevronDown className="h-3 w-3" />
                      ) : (
                        <ChevronRight className="h-3 w-3" />
                      )}
                    </span>
                    <span className="text-zinc-500 shrink-0 tabular-nums">
                      {formatShortTime(entry.timestamp)}
                    </span>
                    <Badge
                      variant={levelBadgeVariant(entry.level)}
                      className="text-[10px] px-1.5 py-0 h-4 shrink-0 font-mono"
                    >
                      {entry.level}
                    </Badge>
                    <span className="text-sky-400 shrink-0 max-w-[180px] truncate" title={entry.target}>
                      {entry.target}
                    </span>
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <p className="text-zinc-100 break-words">{entry.message || "(event)"}</p>
                      {highlights.length > 0 ? (
                        <div className="flex flex-wrap gap-1.5 text-[10px] text-zinc-400">
                          {highlights.map((h) => (
                            <span
                              key={h.k}
                              className="rounded bg-zinc-800/90 px-1.5 py-0.25 text-zinc-300"
                            >
                              <span className="text-zinc-500">{h.k}=</span>
                              {h.v}
                            </span>
                          ))}
                        </div>
                      ) : null}
                    </div>
                  </button>
                  {isExpanded ? (
                    <div className="px-7 pb-2.5 pt-1 text-[10px] text-zinc-300 bg-zinc-900/60 space-y-1.5">
                      <div className="text-zinc-400">
                        <span>id={entry.id}</span>
                        {" · "}
                        <span>{entry.timestamp}</span>
                        {entry.file ? (
                          <>
                            {" · "}
                            <span>
                              {entry.file}
                              {entry.line ? `:${entry.line}` : ""}
                            </span>
                          </>
                        ) : null}
                      </div>
                      {entry.spans && entry.spans.length > 0 ? (
                        <div>
                          <p className="text-zinc-500 mb-0.5">Spans:</p>
                          <pre className="overflow-x-auto rounded bg-zinc-950 p-2 text-zinc-200">
                            {JSON.stringify(entry.spans, null, 2)}
                          </pre>
                        </div>
                      ) : null}
                      {entry.fields && Object.keys(entry.fields).length > 0 ? (
                        <div>
                          <p className="text-zinc-500 mb-0.5">Fields:</p>
                          <pre className="overflow-x-auto rounded bg-zinc-950 p-2 text-zinc-200">
                            {JSON.stringify(entry.fields, null, 2)}
                          </pre>
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              );
            })
          )}
        </div>
      </CardContent>
    </Card>
  );
}
