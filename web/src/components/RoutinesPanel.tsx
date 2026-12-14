import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Bot,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  ExternalLink,
  KeyRound,
  Play,
  Plus,
  RefreshCw,
  Trash2,
  User,
  Webhook,
} from "lucide-react";
import {
  api,
  extractErrorMessage,
  type RoutineResponse,
  type RoutineRunRow,
} from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";

const CRON_PRESETS = [
  { label: "Every 15m", expr: "*/15 * * * *" },
  { label: "Hourly", expr: "0 * * * *" },
  { label: "Daily 09:00", expr: "0 9 * * *" },
  { label: "Weekdays 09:00", expr: "0 9 * * 1-5" },
];

const TZ_SUGGESTIONS = [
  "UTC",
  "America/Sao_Paulo",
  "America/New_York",
  "America/Los_Angeles",
  "Europe/London",
  "Europe/Berlin",
  "Asia/Tokyo",
];

function statusVariant(status: string): "success" | "destructive" | "warning" | "secondary" {
  if (status === "succeeded" || status === "completed") return "success";
  if (status === "failed" || status === "timed_out") return "destructive";
  if (status === "running" || status === "queued") return "warning";
  return "secondary";
}

function RoutineRunsList({
  routineId,
  onSelectThread,
}: {
  routineId: string;
  onSelectThread?: (threadId: string) => void;
}) {
  const runsQuery = useQuery({
    queryKey: ["routine-runs", routineId],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/routines/{id}/runs", {
        params: { path: { id: routineId } },
      });
      if (error) throw error;
      return data ?? [];
    },
    refetchInterval: 2500,
  });

  const runs: RoutineRunRow[] = runsQuery.data ?? [];

  if (runsQuery.isLoading) {
    return <p className="text-xs text-muted-foreground py-2">Loading run history...</p>;
  }
  if (runs.length === 0) {
    return (
      <p className="text-xs text-muted-foreground py-2" data-testid={`routine-runs-empty-${routineId}`}>
        No runs yet. Click &ldquo;Run Now&rdquo; to execute this routine immediately.
      </p>
    );
  }

  return (
    <div className="space-y-1.5 pt-2" data-testid={`routine-runs-${routineId}`}>
      {runs.map((run) => (
        <div
          key={run.id}
          className="rounded-md border bg-muted/20 p-2 text-xs space-y-1"
          data-testid="routine-run-item"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-1.5">
              <Badge variant={statusVariant(run.status)}>{run.status}</Badge>
              <span className="text-[11px] text-muted-foreground">
                {new Date(run.started_at ?? run.scheduled_for).toLocaleString()}
              </span>
            </div>
            {run.thread_id && onSelectThread ? (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 px-2 text-[11px]"
                data-testid={`open-run-thread-${run.id}`}
                onClick={() => onSelectThread(run.thread_id!)}
              >
                <ExternalLink className="h-3 w-3 mr-1" />
                Open Thread
              </Button>
            ) : null}
          </div>
          {run.summary ? (
            <p className="text-muted-foreground break-words line-clamp-2">{run.summary}</p>
          ) : null}
          {run.error_message ? (
            <p className="text-destructive break-words">{run.error_message}</p>
          ) : null}
        </div>
      ))}
    </div>
  );
}

export function RoutinesPanel({
  botId,
  onSelectThread,
}: {
  botId: string;
  onSelectThread?: (threadId: string) => void;
}) {
  const qc = useQueryClient();
  const [dialogOpen, setDialogOpen] = useState(false);
  const [editing, setEditing] = useState<RoutineResponse | null>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [revealedSecret, setRevealedSecret] = useState<{ routineId: string; secret: string } | null>(
    null,
  );
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  // Form state
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState("");
  const [triggerType, setTriggerType] = useState("cron");
  const [cronExpr, setCronExpr] = useState("0 9 * * *");
  const [timezone, setTimezone] = useState("UTC");
  const [runAt, setRunAt] = useState("");
  const [timeoutSecs, setTimeoutSecs] = useState("600");
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  const routinesQuery = useQuery({
    queryKey: ["routines", botId],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/bots/{id}/routines", {
        params: { path: { id: botId } },
      });
      if (error) throw error;
      return data ?? [];
    },
    refetchInterval: 4000,
  });

  function openCreate() {
    setEditing(null);
    setName("");
    setPrompt("");
    setTriggerType("cron");
    setCronExpr("0 9 * * *");
    setTimezone("UTC");
    setRunAt("");
    setTimeoutSecs("600");
    setFormError(null);
    setDialogOpen(true);
  }

  function openEdit(r: RoutineResponse) {
    setEditing(r);
    setName(r.name);
    setPrompt(r.prompt);
    setTriggerType(r.trigger_type);
    setCronExpr(r.cron_expr ?? "0 9 * * *");
    setTimezone(r.timezone ?? "UTC");
    setRunAt(r.run_at ?? "");
    setTimeoutSecs(String(r.timeout_secs ?? 600));
    setFormError(null);
    setDialogOpen(true);
  }

  async function handleSave(e: React.FormEvent) {
    e.preventDefault();
    setFormError(null);
    setSaving(true);
    try {
      const parsedTimeout = Number.parseInt(timeoutSecs, 10);
      const timeoutVal = Number.isFinite(parsedTimeout) && parsedTimeout > 0 ? parsedTimeout : 600;
      if (editing) {
        const { error } = await api.PATCH("/api/routines/{id}", {
          params: { path: { id: editing.id } },
          body: {
            name: name.trim(),
            prompt: prompt.trim(),
            trigger_type: triggerType,
            cron_expr: triggerType === "cron" ? cronExpr.trim() : null,
            timezone: timezone.trim() || "UTC",
            run_at: triggerType === "once" && runAt.trim() ? runAt.trim() : null,
            timeout_secs: timeoutVal,
          },
        });
        if (error) {
          setFormError(await extractErrorMessage(error, "Failed to update routine"));
          return;
        }
      } else {
        const { data, error } = await api.POST("/api/bots/{id}/routines", {
          params: { path: { id: botId } },
          body: {
            name: name.trim(),
            prompt: prompt.trim(),
            trigger_type: triggerType,
            cron_expr: triggerType === "cron" ? cronExpr.trim() : null,
            timezone: timezone.trim() || "UTC",
            run_at: triggerType === "once" && runAt.trim() ? runAt.trim() : null,
            enabled: true,
            timeout_secs: timeoutVal,
          },
        });
        if (error || !data) {
          setFormError(await extractErrorMessage(error, "Failed to create routine"));
          return;
        }
        if (data.webhook_secret) {
          setRevealedSecret({ routineId: data.routine.id, secret: data.webhook_secret });
        }
      }
      await qc.invalidateQueries({ queryKey: ["routines", botId] });
      setDialogOpen(false);
    } finally {
      setSaving(false);
    }
  }

  async function handleToggle(r: RoutineResponse, enabled: boolean) {
    setActionError(null);
    const { error } = await api.PATCH("/api/routines/{id}", {
      params: { path: { id: r.id } },
      body: { enabled },
    });
    if (error) {
      setActionError(await extractErrorMessage(error, "Failed to update routine"));
      return;
    }
    await qc.invalidateQueries({ queryKey: ["routines", botId] });
  }

  async function handleRunNow(r: RoutineResponse) {
    setActionError(null);
    const { error } = await api.POST("/api/routines/{id}/run", {
      params: { path: { id: r.id } },
    });
    if (error) {
      setActionError(await extractErrorMessage(error, "Failed to run routine"));
      return;
    }
    setExpandedId(r.id);
    await qc.invalidateQueries({ queryKey: ["routine-runs", r.id] });
    await qc.invalidateQueries({ queryKey: ["threads", botId] });
  }

  async function handleRotateSecret(r: RoutineResponse) {
    setActionError(null);
    const { data, error } = await api.POST("/api/routines/{id}/rotate-secret", {
      params: { path: { id: r.id } },
    });
    if (error || !data) {
      setActionError(await extractErrorMessage(error, "Failed to rotate webhook secret"));
      return;
    }
    setRevealedSecret({ routineId: r.id, secret: data.webhook_secret });
  }

  async function handleDelete(id: string) {
    setActionError(null);
    const { error } = await api.DELETE("/api/routines/{id}", {
      params: { path: { id } },
    });
    if (error) {
      setActionError(await extractErrorMessage(error, "Failed to delete routine"));
      return;
    }
    if (expandedId === id) setExpandedId(null);
    await qc.invalidateQueries({ queryKey: ["routines", botId] });
  }

  function copyValue(key: string, value: string) {
    void navigator.clipboard?.writeText(value);
    setCopiedKey(key);
    setTimeout(() => setCopiedKey(null), 1500);
  }

  const routines = routinesQuery.data ?? [];

  return (
    <div className="flex flex-col h-full min-h-0 overflow-hidden" data-testid="routines-panel">
      <div className="flex items-center justify-between gap-2 border-b px-3 py-2 shrink-0">
        <div className="flex items-center gap-2 min-w-0">
          <Clock className="h-4 w-4 text-muted-foreground shrink-0" />
          <span className="text-sm font-semibold truncate">Routines</span>
          <Badge variant="secondary">{routines.length}</Badge>
        </div>
        <div className="flex items-center gap-1.5">
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="h-7 w-7"
            onClick={() => void routinesQuery.refetch()}
            aria-label="Refresh routines"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </Button>
          <Button
            type="button"
            size="sm"
            onClick={openCreate}
            data-testid="new-routine-btn"
          >
            <Plus className="h-3.5 w-3.5 mr-1" />
            New Routine
          </Button>
        </div>
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-3">
        {actionError ? (
          <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
            {actionError}
          </div>
        ) : null}

        {revealedSecret ? (
          <div
            className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 space-y-2 text-xs"
            data-testid="webhook-secret-banner"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="font-semibold">Webhook Secret (shown once)</span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 px-2"
                onClick={() => setRevealedSecret(null)}
              >
                Dismiss
              </Button>
            </div>
            <div className="flex items-center gap-2">
              <code className="flex-1 rounded bg-background/80 px-2 py-1 font-mono text-[11px] break-all">
                {revealedSecret.secret}
              </code>
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => copyValue("secret", revealedSecret.secret)}
              >
                <Copy className="h-3 w-3 mr-1" />
                {copiedKey === "secret" ? "Copied" : "Copy"}
              </Button>
            </div>
          </div>
        ) : null}

        {routines.length === 0 ? (
          <div className="rounded-lg border border-dashed p-6 text-center space-y-2">
            <p className="text-sm font-medium">No routines configured</p>
            <p className="text-xs text-muted-foreground">
              Schedule recurring tasks, webhook triggers, or let this bot create its own routines during chat.
            </p>
          </div>
        ) : (
          routines.map((r) => {
            const expanded = expandedId === r.id;
            const webhookUrl = `${window.location.origin}/api/webhooks/routines/${r.id}`;
            return (
              <div
                key={r.id}
                className="rounded-lg border bg-card p-3 space-y-2"
                data-testid="routine-card"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0 space-y-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-medium text-sm break-words">{r.name}</span>
                      <Badge variant="outline">{r.trigger_type}</Badge>
                      <Badge
                        variant={r.created_by === "bot" ? "warning" : "secondary"}
                        data-testid={`routine-created-by-${r.created_by}`}
                      >
                        {r.created_by === "bot" ? (
                          <Bot className="h-3 w-3 mr-1" />
                        ) : (
                          <User className="h-3 w-3 mr-1" />
                        )}
                        {r.created_by === "bot" ? "Bot" : "User"}
                      </Badge>
                    </div>
                    <p className="text-xs text-muted-foreground line-clamp-2 break-words">
                      {r.prompt}
                    </p>
                    {r.trigger_type === "cron" && r.cron_expr ? (
                      <p className="text-[11px] font-mono text-muted-foreground">
                        {r.cron_expr} ({r.timezone})
                        {r.next_run_at ? ` · next: ${new Date(r.next_run_at).toLocaleString()}` : ""}
                      </p>
                    ) : null}
                    {r.trigger_type === "once" && r.run_at ? (
                      <p className="text-[11px] text-muted-foreground">
                        Run at: {new Date(r.run_at).toLocaleString()} ({r.timezone})
                      </p>
                    ) : null}
                  </div>
                  <Switch
                    checked={r.enabled}
                    onCheckedChange={(val) => void handleToggle(r, val)}
                    aria-label={`Toggle ${r.name}`}
                  />
                </div>

                {r.trigger_type === "webhook" ? (
                  <div className="rounded-md bg-muted/40 p-2 space-y-1.5 text-[11px]">
                    <div className="flex items-center justify-between gap-2">
                      <span className="inline-flex items-center gap-1 text-muted-foreground font-medium">
                        <Webhook className="h-3 w-3" /> Webhook Endpoint
                      </span>
                      <div className="flex items-center gap-1">
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          className="h-6 px-2 text-[11px]"
                          onClick={() => copyValue(`url-${r.id}`, webhookUrl)}
                        >
                          <Copy className="h-3 w-3 mr-1" />
                          {copiedKey === `url-${r.id}` ? "Copied" : "Copy URL"}
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          className="h-6 px-2 text-[11px]"
                          onClick={() => void handleRotateSecret(r)}
                        >
                          <KeyRound className="h-3 w-3 mr-1" />
                          Rotate Secret
                        </Button>
                      </div>
                    </div>
                    <code className="block font-mono text-[11px] text-muted-foreground break-all">
                      {webhookUrl}
                    </code>
                  </div>
                ) : null}

                <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t">
                  <button
                    type="button"
                    className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                    data-testid={`toggle-runs-${r.id}`}
                    onClick={() => setExpandedId(expanded ? null : r.id)}
                  >
                    {expanded ? (
                      <ChevronDown className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronRight className="h-3.5 w-3.5" />
                    )}
                    Run History
                  </button>
                  <div className="flex items-center gap-1.5">
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      className="h-7 px-2.5 text-xs"
                      data-testid="run-routine-now-btn"
                      onClick={() => void handleRunNow(r)}
                    >
                      <Play className="h-3 w-3 mr-1" />
                      Run Now
                    </Button>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-7 px-2 text-xs"
                      onClick={() => openEdit(r)}
                    >
                      Edit
                    </Button>
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7 text-muted-foreground hover:text-destructive"
                      aria-label={`Delete ${r.name}`}
                      onClick={() => void handleDelete(r.id)}
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>

                {expanded ? (
                  <RoutineRunsList routineId={r.id} onSelectThread={onSelectThread} />
                ) : null}
              </div>
            );
          })
        )}
      </div>

      <Dialog open={dialogOpen} onOpenChange={setDialogOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{editing ? "Edit Routine" : "Create Routine"}</DialogTitle>
            <DialogDescription>
              Automate bot turns on a cron schedule, one-shot timestamp, webhook, or integration event.
            </DialogDescription>
          </DialogHeader>
          <form onSubmit={handleSave} className="space-y-3 mt-2">
            {formError ? (
              <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
                {formError}
              </div>
            ) : null}
            <div className="space-y-1">
              <label className="text-xs font-medium">Name</label>
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="Morning Standup Summary"
                required
                data-testid="routine-name-input"
              />
            </div>
            <div className="space-y-1">
              <label className="text-xs font-medium">Trigger Type</label>
              <Select
                value={triggerType}
                onChange={(e) => setTriggerType(e.target.value)}
                data-testid="routine-trigger-select"
              >
                <option value="cron">Cron Schedule</option>
                <option value="once">One-Shot Timestamp</option>
                <option value="webhook">Signed Webhook</option>
                <option value="event">Integration Event</option>
              </Select>
            </div>
            {triggerType === "cron" ? (
              <div className="space-y-2">
                <div className="space-y-1">
                  <label className="text-xs font-medium">Cron Expression (5-field standard UNIX)</label>
                  <Input
                    value={cronExpr}
                    onChange={(e) => setCronExpr(e.target.value)}
                    placeholder="0 9 * * *"
                    required
                    data-testid="routine-cron-input"
                  />
                </div>
                <div className="flex flex-wrap gap-1">
                  {CRON_PRESETS.map((p) => (
                    <Button
                      key={p.label}
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-6 px-2 text-[11px]"
                      onClick={() => setCronExpr(p.expr)}
                    >
                      {p.label}
                    </Button>
                  ))}
                </div>
              </div>
            ) : null}
            {triggerType === "once" ? (
              <div className="space-y-1">
                <label className="text-xs font-medium">Run At (ISO-8601 UTC)</label>
                <Input
                  value={runAt}
                  onChange={(e) => setRunAt(e.target.value)}
                  placeholder="2026-12-31T12:00:00Z"
                  required
                />
              </div>
            ) : null}
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <div className="space-y-1">
                <label className="text-xs font-medium">IANA Timezone</label>
                <Input
                  list="tz-suggestions"
                  value={timezone}
                  onChange={(e) => setTimezone(e.target.value)}
                  placeholder="UTC"
                />
                <datalist id="tz-suggestions">
                  {TZ_SUGGESTIONS.map((tz) => (
                    <option key={tz} value={tz} />
                  ))}
                </datalist>
              </div>
              <div className="space-y-1">
                <label className="text-xs font-medium">Timeout (seconds)</label>
                <Input
                  type="number"
                  min={10}
                  max={3600}
                  value={timeoutSecs}
                  onChange={(e) => setTimeoutSecs(e.target.value)}
                />
              </div>
            </div>
            <div className="space-y-1">
              <label className="text-xs font-medium">Prompt</label>
              <Textarea
                rows={4}
                value={prompt}
                onChange={(e) => setPrompt(e.target.value)}
                placeholder="Check open GitHub issues and summarize urgent bugs."
                required
                data-testid="routine-prompt-input"
              />
            </div>
            <div className="flex justify-end gap-2 pt-2">
              <Button type="button" variant="outline" onClick={() => setDialogOpen(false)}>
                Cancel
              </Button>
              <Button type="submit" disabled={saving} data-testid="save-routine-btn">
                {saving ? "Saving..." : editing ? "Save Changes" : "Create Routine"}
              </Button>
            </div>
          </form>
        </DialogContent>
      </Dialog>
    </div>
  );
}
