import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  CheckCircle2,
  FlaskConical,
  Link2,
  Plug,
  Plus,
  Sparkles,
  Trash2,
  XCircle,
} from "lucide-react";
import {
  api,
  extractErrorMessage,
  type AuthStatusResponse,
  type IntegrationResponse,
  type IntegrationTestResult,
  type RoutineResponse,
} from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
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

const EVENT_PRESETS: Record<string, string[]> = {
  slack: ["app_mention", "message"],
  github: ["issues.opened", "issue_comment.created", "pull_request.opened", "push"],
};

function SubscriptionsSection({
  integration,
  allRoutines,
}: {
  integration: IntegrationResponse;
  allRoutines: { botName: string; routine: RoutineResponse }[];
}) {
  const qc = useQueryClient();
  const [eventType, setEventType] = useState(
    EVENT_PRESETS[integration.kind]?.[0] ?? "issues.opened",
  );
  const [routineId, setRoutineId] = useState(allRoutines[0]?.routine.id ?? "");
  const [filterText, setFilterText] = useState("");
  const [subErr, setSubErr] = useState<string | null>(null);

  const subsQuery = useQuery({
    queryKey: ["integration-subs", integration.id],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/integrations/{id}/subscriptions", {
        params: { path: { id: integration.id } },
      });
      if (error) throw error;
      return data ?? [];
    },
  });

  async function handleAdd(e: React.FormEvent) {
    e.preventDefault();
    setSubErr(null);
    const chosenRoutine = routineId || allRoutines[0]?.routine.id;
    if (!chosenRoutine) {
      setSubErr("Create a bot routine first before subscribing to events.");
      return;
    }
    let filter: Record<string, unknown> | undefined;
    if (filterText.trim()) {
      try {
        filter = JSON.parse(filterText.trim()) as Record<string, unknown>;
      } catch {
        setSubErr("Filter must be valid JSON (e.g. {\"channel\":\"C_GENERAL\"}).");
        return;
      }
    }
    const { error } = await api.POST("/api/integrations/{id}/subscriptions", {
      params: { path: { id: integration.id } },
      body: {
        routine_id: chosenRoutine,
        event_type: eventType.trim(),
        filter,
        enabled: true,
      },
    });
    if (error) {
      setSubErr(await extractErrorMessage(error, "Failed to create subscription"));
      return;
    }
    setFilterText("");
    await qc.invalidateQueries({ queryKey: ["integration-subs", integration.id] });
  }

  async function handleDelete(subId: string) {
    await api.DELETE("/api/integrations/{id}/subscriptions/{sub_id}", {
      params: { path: { id: integration.id, sub_id: subId } },
    });
    await qc.invalidateQueries({ queryKey: ["integration-subs", integration.id] });
  }

  const subs = subsQuery.data ?? [];

  return (
    <div
      className="border-t pt-3 space-y-2.5"
      data-testid={`subscriptions-section-${integration.id}`}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-semibold inline-flex items-center gap-1.5">
          <Link2 className="h-3.5 w-3.5 text-muted-foreground" />
          Event-to-Routine Subscriptions ({subs.length})
        </span>
      </div>

      {subs.length > 0 ? (
        <div className="space-y-1.5">
          {subs.map((s) => {
            const match = allRoutines.find((r) => r.routine.id === s.routine_id);
            return (
              <div
                key={s.id}
                className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/20 px-2.5 py-1.5 text-xs"
                data-testid="subscription-item"
              >
                <div className="flex flex-wrap items-center gap-1.5 min-w-0">
                  <Badge variant="outline">{s.event_type}</Badge>
                  <span className="text-muted-foreground">→</span>
                  <span className="font-medium truncate">
                    {match ? `${match.botName} / ${match.routine.name}` : s.routine_id}
                  </span>
                  {s.filter_json && s.filter_json !== "{}" ? (
                    <code className="text-[11px] text-muted-foreground font-mono">
                      {s.filter_json}
                    </code>
                  ) : null}
                </div>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="h-6 w-6 text-muted-foreground hover:text-destructive"
                  onClick={() => void handleDelete(s.id)}
                  aria-label="Delete subscription"
                >
                  <Trash2 className="h-3 w-3" />
                </Button>
              </div>
            );
          })}
        </div>
      ) : null}

      {subErr ? (
        <p className="text-xs text-destructive">{subErr}</p>
      ) : null}

      <form onSubmit={handleAdd} className="grid grid-cols-1 sm:grid-cols-4 gap-2">
        <Input
          list={`events-${integration.id}`}
          value={eventType}
          onChange={(e) => setEventType(e.target.value)}
          placeholder="event_type"
          className="text-xs h-8"
          data-testid={`sub-event-input-${integration.id}`}
        />
        <datalist id={`events-${integration.id}`}>
          {(EVENT_PRESETS[integration.kind] ?? []).map((ev) => (
            <option key={ev} value={ev} />
          ))}
        </datalist>

        <Select
          value={routineId || allRoutines[0]?.routine.id || ""}
          onChange={(e) => setRoutineId(e.target.value)}
          className="text-xs h-8"
          data-testid={`sub-routine-select-${integration.id}`}
        >
          {allRoutines.length === 0 ? (
            <option value="">No routines yet</option>
          ) : (
            allRoutines.map(({ botName, routine }) => (
              <option key={routine.id} value={routine.id}>
                {botName} / {routine.name}
              </option>
            ))
          )}
        </Select>

        <Input
          value={filterText}
          onChange={(e) => setFilterText(e.target.value)}
          placeholder='Filter JSON (optional)'
          className="text-xs h-8"
        />

        <Button
          type="submit"
          size="sm"
          variant="secondary"
          className="h-8 text-xs"
          disabled={allRoutines.length === 0}
          data-testid={`add-sub-btn-${integration.id}`}
        >
          <Plus className="h-3 w-3 mr-1" />
          Subscribe
        </Button>
      </form>
    </div>
  );
}

export function IntegrationsPage({ auth }: { auth: AuthStatusResponse }) {
  const qc = useQueryClient();
  const isOwner = auth.user?.role === "owner" || auth.dev_no_auth;

  const [dialogOpen, setDialogOpen] = useState(false);
  const [editing, setEditing] = useState<IntegrationResponse | null>(null);
  const [kind, setKind] = useState("slack");
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [defaultRepo, setDefaultRepo] = useState("");
  const [command, setCommand] = useState("");
  const [argsText, setArgsText] = useState("");
  const [secretToken, setSecretToken] = useState("");
  const [webhookSecret, setWebhookSecret] = useState("");
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, IntegrationTestResult>>({});
  const [testingId, setTestingId] = useState<string | null>(null);

  const integrationsQuery = useQuery({
    queryKey: ["integrations"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/integrations");
      if (error) throw error;
      return data ?? [];
    },
  });

  const emulatorsQuery = useQuery({
    queryKey: ["system", "emulators"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/system/emulators");
      if (error) return null;
      return data ?? null;
    },
  });

  const allRoutinesQuery = useQuery({
    queryKey: ["workspace-all-routines"],
    queryFn: async () => {
      const { data: bots } = await api.GET("/api/bots");
      const list: { botName: string; routine: RoutineResponse }[] = [];
      for (const b of bots ?? []) {
        const { data: routines } = await api.GET("/api/bots/{id}/routines", {
          params: { path: { id: b.id } },
        });
        for (const r of routines ?? []) {
          list.push({ botName: b.name, routine: r });
        }
      }
      return list;
    },
  });

  const emulators = emulatorsQuery.data;

  function openCreate(initialKind = "slack") {
    setEditing(null);
    setKind(initialKind);
    setName("");
    setUrl("");
    setDefaultRepo("");
    setCommand("");
    setArgsText("");
    setSecretToken("");
    setWebhookSecret("");
    setFormError(null);
    setDialogOpen(true);
  }

  function openEdit(item: IntegrationResponse) {
    setEditing(item);
    setKind(item.kind);
    setName(item.name);
    const cfg = (item.config ?? {}) as Record<string, unknown>;
    setUrl(String(cfg.api_base_url ?? cfg.url ?? ""));
    setDefaultRepo(String(cfg.default_repo ?? ""));
    setCommand(String(cfg.command ?? ""));
    setArgsText(Array.isArray(cfg.args) ? cfg.args.join(" ") : "");
    setSecretToken("");
    setWebhookSecret("");
    setFormError(null);
    setDialogOpen(true);
  }

  function applyLocalEmulator() {
    if (!emulators?.enabled) return;
    if (kind === "slack") {
      if (!name.trim()) setName("Local Slack Emulator");
      setUrl(emulators.slack_api_url ?? "");
      setSecretToken(emulators.slack_token ?? "");
      setWebhookSecret(emulators.slack_signing_secret ?? "");
    } else if (kind === "github") {
      if (!name.trim()) setName("Local GitHub Emulator");
      setUrl(emulators.github_api_url ?? "");
      setSecretToken(emulators.github_token ?? "");
      setWebhookSecret(emulators.github_webhook_secret ?? "");
    }
  }

  async function handleSave(e: React.FormEvent) {
    e.preventDefault();
    setFormError(null);
    setSaving(true);
    try {
      const config: Record<string, unknown> = {};
      const secrets: Record<string, unknown> = {};

      if (kind === "mcp_http") {
        config.url = url.trim();
        if (secretToken.trim()) secrets.bearer_token = secretToken.trim();
      } else if (kind === "mcp_stdio") {
        config.command = command.trim();
        config.args = argsText.trim() ? argsText.trim().split(/\s+/) : [];
      } else if (kind === "slack") {
        if (url.trim()) config.api_base_url = url.trim();
        if (secretToken.trim()) secrets.bot_token = secretToken.trim();
        if (webhookSecret.trim()) secrets.signing_secret = webhookSecret.trim();
      } else if (kind === "github") {
        if (url.trim()) config.api_base_url = url.trim();
        if (defaultRepo.trim()) config.default_repo = defaultRepo.trim();
        if (secretToken.trim()) secrets.token = secretToken.trim();
        if (webhookSecret.trim()) secrets.webhook_secret = webhookSecret.trim();
      }

      if (editing) {
        const { error } = await api.PATCH("/api/integrations/{id}", {
          params: { path: { id: editing.id } },
          body: {
            name: name.trim(),
            config,
            secrets: Object.keys(secrets).length > 0 ? secrets : undefined,
          },
        });
        if (error) {
          setFormError(await extractErrorMessage(error, "Failed to update integration"));
          return;
        }
      } else {
        const { error } = await api.POST("/api/integrations", {
          body: {
            kind,
            name: name.trim(),
            config,
            secrets: Object.keys(secrets).length > 0 ? secrets : undefined,
            enabled: true,
          },
        });
        if (error) {
          setFormError(await extractErrorMessage(error, "Failed to create integration"));
          return;
        }
      }
      await qc.invalidateQueries({ queryKey: ["integrations"] });
      setDialogOpen(false);
    } finally {
      setSaving(false);
    }
  }

  async function handleTest(id: string) {
    setTestingId(id);
    try {
      const { data, error } = await api.POST("/api/integrations/{id}/test", {
        params: { path: { id } },
      });
      if (error || !data) {
        setTestResults((prev) => ({
          ...prev,
          [id]: { ok: false, message: "Test request failed", tools: [] },
        }));
        return;
      }
      setTestResults((prev) => ({ ...prev, [id]: data }));
    } finally {
      setTestingId(null);
    }
  }

  async function handleToggle(item: IntegrationResponse, enabled: boolean) {
    await api.PATCH("/api/integrations/{id}", {
      params: { path: { id: item.id } },
      body: { enabled },
    });
    await qc.invalidateQueries({ queryKey: ["integrations"] });
  }

  async function handleDelete(id: string) {
    await api.DELETE("/api/integrations/{id}", {
      params: { path: { id } },
    });
    await qc.invalidateQueries({ queryKey: ["integrations"] });
  }

  const integrations = integrationsQuery.data ?? [];
  const allRoutines = allRoutinesQuery.data ?? [];

  return (
    <div className="mx-auto max-w-4xl p-4 sm:p-6 space-y-6" data-testid="integrations-page">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-semibold tracking-tight">Integrations</h1>
          <p className="text-sm text-muted-foreground">
            Connect Slack, GitHub, and MCP servers to expose tools to bots and trigger routines from webhooks.
          </p>
        </div>
        <Button onClick={() => openCreate("slack")} data-testid="add-integration-btn">
          <Plus className="h-4 w-4 mr-1.5" />
          Add Integration
        </Button>
      </div>

      {emulators?.enabled ? (
        <Card className="border-amber-500/30 bg-amber-500/5">
          <CardHeader className="pb-2">
            <CardTitle className="text-sm flex items-center gap-2">
              <Sparkles className="h-4 w-4 text-amber-500" />
              Local Emulators Active
            </CardTitle>
            <CardDescription className="text-xs">
              Offline Slack and GitHub emulators are running. Use &ldquo;Use Local Emulator&rdquo; when adding Slack or GitHub integrations.
            </CardDescription>
          </CardHeader>
          <CardContent className="flex flex-wrap gap-2 text-xs">
            {emulators.slack_api_url ? (
              <Badge variant="outline">Slack: {emulators.slack_api_url}</Badge>
            ) : null}
            {emulators.github_api_url ? (
              <Badge variant="outline">GitHub: {emulators.github_api_url}</Badge>
            ) : null}
          </CardContent>
        </Card>
      ) : null}

      {integrations.length === 0 ? (
        <Card>
          <CardContent className="py-10 text-center space-y-2">
            <Plug className="h-8 w-8 mx-auto text-muted-foreground" />
            <p className="text-sm font-medium">No workspace integrations yet</p>
            <p className="text-xs text-muted-foreground">
              Add Slack, GitHub, or remote Streamable HTTP MCP servers to extend your bots.
            </p>
          </CardContent>
        </Card>
      ) : (
        <div className="space-y-4">
          {integrations.map((item) => {
            const testRes = testResults[item.id];
            const isEventCapable = item.kind === "slack" || item.kind === "github";
            const webhookPath =
              item.kind === "slack"
                ? `/api/webhooks/slack/${item.id}`
                : item.kind === "github"
                  ? `/api/webhooks/github/${item.id}`
                  : null;
            return (
              <Card key={item.id} data-testid="integration-card">
                <CardHeader className="pb-3">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="space-y-1 min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <CardTitle className="text-base">{item.name}</CardTitle>
                        <Badge variant="secondary">{item.kind}</Badge>
                        {item.has_secrets ? (
                          <Badge variant="outline">Credentials saved</Badge>
                        ) : null}
                      </div>
                      {webhookPath ? (
                        <p className="text-xs font-mono text-muted-foreground break-all">
                          Webhook: {window.location.origin}
                          {webhookPath}
                        </p>
                      ) : null}
                    </div>
                    <div className="flex items-center gap-2">
                      <Switch
                        checked={item.enabled}
                        onCheckedChange={(v) => void handleToggle(item, v)}
                        aria-label={`Toggle ${item.name}`}
                      />
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        disabled={testingId === item.id}
                        data-testid={`test-integration-${item.id}`}
                        onClick={() => void handleTest(item.id)}
                      >
                        <FlaskConical className="h-3.5 w-3.5 mr-1" />
                        {testingId === item.id ? "Testing..." : "Test Connection"}
                      </Button>
                      {(item.kind !== "mcp_stdio" || isOwner) ? (
                        <>
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => openEdit(item)}
                          >
                            Edit
                          </Button>
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon"
                            className="h-8 w-8 text-muted-foreground hover:text-destructive"
                            onClick={() => void handleDelete(item.id)}
                            aria-label={`Delete ${item.name}`}
                          >
                            <Trash2 className="h-4 w-4" />
                          </Button>
                        </>
                      ) : null}
                    </div>
                  </div>
                </CardHeader>
                <CardContent className="space-y-3">
                  {testRes ? (
                    <div
                      className={`rounded-md border px-3 py-2 text-xs space-y-1 ${
                        testRes.ok
                          ? "border-emerald-500/40 bg-emerald-500/10"
                          : "border-destructive/40 bg-destructive/10 text-destructive"
                      }`}
                      data-testid="integration-test-result"
                    >
                      <div className="flex items-center gap-1.5 font-medium">
                        {testRes.ok ? (
                          <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                        ) : (
                          <XCircle className="h-3.5 w-3.5" />
                        )}
                        <span>{testRes.message}</span>
                      </div>
                      {testRes.tools.length > 0 ? (
                        <div className="flex flex-wrap gap-1 pt-1">
                          {testRes.tools.map((t) => (
                            <Badge key={t} variant="secondary" className="text-[10px] font-mono">
                              {t}
                            </Badge>
                          ))}
                        </div>
                      ) : null}
                    </div>
                  ) : null}

                  {isEventCapable ? (
                    <SubscriptionsSection integration={item} allRoutines={allRoutines} />
                  ) : null}
                </CardContent>
              </Card>
            );
          })}
        </div>
      )}

      <Dialog open={dialogOpen} onOpenChange={setDialogOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{editing ? "Edit Integration" : "Add Integration"}</DialogTitle>
            <DialogDescription>
              Secrets are encrypted at rest with ChaCha20-Poly1305 and never returned in API responses.
            </DialogDescription>
          </DialogHeader>
          <form onSubmit={handleSave} className="space-y-3 mt-2">
            {formError ? (
              <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
                {formError}
              </div>
            ) : null}

            <div className="space-y-1">
              <label className="text-xs font-medium">Integration Kind</label>
              <Select
                value={kind}
                onChange={(e) => setKind(e.target.value)}
                disabled={Boolean(editing)}
                data-testid="integration-kind-select"
              >
                <option value="slack">Slack</option>
                <option value="github">GitHub</option>
                <option value="mcp_http">MCP (Streamable HTTP)</option>
                {isOwner ? (
                  <option value="mcp_stdio">MCP (Local Stdio — Owner Only)</option>
                ) : null}
              </Select>
            </div>

            {emulators?.enabled && (kind === "slack" || kind === "github") ? (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                className="w-full"
                data-testid="use-local-emulator-btn"
                onClick={applyLocalEmulator}
              >
                <Sparkles className="h-3.5 w-3.5 mr-1.5" />
                Use Local {kind === "slack" ? "Slack" : "GitHub"} Emulator
              </Button>
            ) : null}

            <div className="space-y-1">
              <label className="text-xs font-medium">Name</label>
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder={kind === "slack" ? "Engineering Slack" : "Workspace Integration"}
                required
                data-testid="integration-name-input"
              />
            </div>

            {kind === "mcp_stdio" ? (
              <>
                <div className="space-y-1">
                  <label className="text-xs font-medium">Command</label>
                  <Input
                    value={command}
                    onChange={(e) => setCommand(e.target.value)}
                    placeholder="npx"
                    required
                  />
                </div>
                <div className="space-y-1">
                  <label className="text-xs font-medium">Arguments (space-separated)</label>
                  <Input
                    value={argsText}
                    onChange={(e) => setArgsText(e.target.value)}
                    placeholder="-y @modelcontextprotocol/server-filesystem /tmp"
                  />
                </div>
              </>
            ) : (
              <>
                <div className="space-y-1">
                  <label className="text-xs font-medium">
                    {kind === "mcp_http" ? "MCP Endpoint URL" : "API Base URL (optional)"}
                  </label>
                  <Input
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                    placeholder={
                      kind === "mcp_http"
                        ? "http://127.0.0.1:8080/mcp"
                        : kind === "slack"
                          ? "https://slack.com/api"
                          : "https://api.github.com"
                    }
                    required={kind === "mcp_http"}
                    data-testid="integration-url-input"
                  />
                </div>

                {kind === "github" ? (
                  <div className="space-y-1">
                    <label className="text-xs font-medium">Default Repo (optional, owner/repo)</label>
                    <Input
                      value={defaultRepo}
                      onChange={(e) => setDefaultRepo(e.target.value)}
                      placeholder="acme/kbots"
                    />
                  </div>
                ) : null}

                <div className="space-y-1">
                  <label className="text-xs font-medium">
                    {kind === "slack"
                      ? "Bot Token (xoxb-...)"
                      : kind === "github"
                        ? "Personal Access Token"
                        : "Bearer Token (optional)"}
                  </label>
                  <Input
                    type="password"
                    value={secretToken}
                    onChange={(e) => setSecretToken(e.target.value)}
                    placeholder={editing ? "Leave blank to keep existing" : "Secret token"}
                    data-testid="integration-token-input"
                  />
                </div>

                {kind === "slack" || kind === "github" ? (
                  <div className="space-y-1">
                    <label className="text-xs font-medium">
                      {kind === "slack" ? "Signing Secret" : "Webhook Secret"}
                    </label>
                    <Input
                      type="password"
                      value={webhookSecret}
                      onChange={(e) => setWebhookSecret(e.target.value)}
                      placeholder={editing ? "Leave blank to keep existing" : "Webhook signing secret"}
                      data-testid="integration-webhook-secret-input"
                    />
                  </div>
                ) : null}
              </>
            )}

            <div className="flex justify-end gap-2 pt-2">
              <Button type="button" variant="outline" onClick={() => setDialogOpen(false)}>
                Cancel
              </Button>
              <Button type="submit" disabled={saving} data-testid="save-integration-btn">
                {saving ? "Saving..." : editing ? "Save Changes" : "Create Integration"}
              </Button>
            </div>
          </form>
        </DialogContent>
      </Dialog>
    </div>
  );
}
