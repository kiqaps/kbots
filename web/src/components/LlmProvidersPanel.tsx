import { useCallback, useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Copy,
  Edit3,
  ExternalLink,
  KeyRound,
  Loader2,
  Plus,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Star,
  Trash2,
  Unplug,
} from "lucide-react";
import {
  api,
  type LlmProviderResponse,
  type OpenAiApiMode,
  type ProviderProbeResult,
  type StartDeviceAuthResponse,
  extractErrorMessage,
} from "@/api/client";
import { ModelSelectorField } from "@/components/ModelSelectorField";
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

interface HeaderRow {
  id: string;
  key: string;
  value: string;
}

function originOf(rawUrl: string): string | null {
  try {
    const u = new URL(rawUrl.trim());
    return `${u.protocol}//${u.host}`.toLowerCase();
  } catch {
    return null;
  }
}

export function LlmProvidersPanel() {
  const qc = useQueryClient();
  const providersQuery = useQuery({
    queryKey: ["providers"],
    queryFn: async () => (await api.GET("/api/providers")).data ?? [],
  });

  const workspaceSettingsQuery = useQuery({
    queryKey: ["workspace", "settings"],
    queryFn: async () => (await api.GET("/api/workspace/settings")).data ?? null,
  });

  const [titleProviderId, setTitleProviderId] = useState("");
  const [titleModel, setTitleModel] = useState("");
  const [titleSaving, setTitleSaving] = useState(false);
  const [titleError, setTitleError] = useState<string | null>(null);
  const [titleSavedMsg, setTitleSavedMsg] = useState<string | null>(null);

  const [actionError, setActionError] = useState<string | null>(null);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [probeResults, setProbeResults] = useState<Record<string, ProviderProbeResult>>({});
  const [busyId, setBusyId] = useState<string | null>(null);

  // Add / Edit provider dialog state
  const [dialogOpen, setDialogOpen] = useState(false);
  const [editingProvider, setEditingProvider] = useState<LlmProviderResponse | null>(null);
  const [formName, setFormName] = useState("");
  const [formBaseUrl, setFormBaseUrl] = useState("https://api.openai.com/v1");
  const [formApiMode, setFormApiMode] = useState<OpenAiApiMode>("chat");
  const [formDefaultModel, setFormDefaultModel] = useState("");
  const [formApiKey, setFormApiKey] = useState("");
  const [clearApiKey, setClearApiKey] = useState(false);
  const [headerRows, setHeaderRows] = useState<HeaderRow[]>([]);
  const [replaceHeaders, setReplaceHeaders] = useState(false);
  const [clearCustomHeaders, setClearCustomHeaders] = useState(false);
  const [formIsDefault, setFormIsDefault] = useState(false);
  const [formEnabled, setFormEnabled] = useState(true);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // OpenAI OAuth Device-Code dialog state
  const [deviceDialogOpen, setDeviceDialogOpen] = useState(false);
  const [deviceTargetProviderId, setDeviceTargetProviderId] = useState<string | null>(null);
  const [deviceName, setDeviceName] = useState("OpenAI ChatGPT");
  const [deviceDefaultModel, setDeviceDefaultModel] = useState("");
  const [deviceIsDefault, setDeviceIsDefault] = useState(false);
  const [deviceStarting, setDeviceStarting] = useState(false);
  const [deviceSession, setDeviceSession] = useState<StartDeviceAuthResponse | null>(null);
  const [deviceStatus, setDeviceStatus] = useState<
    "idle" | "pending" | "connected" | "expired" | "error"
  >("idle");
  const [deviceError, setDeviceError] = useState<string | null>(null);
  const [deviceConnectedProvider, setDeviceConnectedProvider] =
    useState<LlmProviderResponse | null>(null);
  const [deviceSavingModel, setDeviceSavingModel] = useState(false);
  const [copiedCode, setCopiedCode] = useState(false);
  const [countdownSecs, setCountdownSecs] = useState<number>(0);

  const providers = providersQuery.data ?? [];
  const usableProviders = useMemo(
    () => providers.filter((p) => p.enabled && (p.kind === "openai_compatible" || p.oauth_connected)),
    [providers],
  );
  const savedTitleProviderId = workspaceSettingsQuery.data?.thread_title_provider_id ?? "";
  const savedTitleModel = workspaceSettingsQuery.data?.thread_title_model ?? "";
  const savedTitleProvider = usableProviders.find((p) => p.id === savedTitleProviderId) ?? null;
  const hasValidTitleConfig = Boolean(savedTitleProvider && savedTitleModel.trim());

  useEffect(() => {
    if (!workspaceSettingsQuery.data) return;
    const nextPid =
      usableProviders.find((p) => p.id === workspaceSettingsQuery.data?.thread_title_provider_id)
        ?.id ??
      usableProviders.find((p) => p.is_default)?.id ??
      usableProviders[0]?.id ??
      "";
    setTitleProviderId(nextPid);
    setTitleModel(workspaceSettingsQuery.data.thread_title_model ?? "");
  }, [workspaceSettingsQuery.data, usableProviders]);

  const handleDiscoverTitleModels = useCallback(async (): Promise<ProviderProbeResult | null> => {
    if (!titleProviderId) return null;
    const { data, error } = await api.POST("/api/providers/discover-models", {
      body: { provider_id: titleProviderId },
    });
    if (error || !data) {
      throw new Error(await extractErrorMessage(error, "Failed to discover models"));
    }
    return data;
  }, [titleProviderId]);

  async function handleSaveThreadTitleSettings(e: React.FormEvent) {
    e.preventDefault();
    setTitleError(null);
    setTitleSavedMsg(null);
    if (!titleProviderId) {
      setTitleError("Select an enabled LLM provider first.");
      return;
    }
    if (!titleModel.trim()) {
      setTitleError("Select or enter a model ID for thread title generation.");
      return;
    }
    setTitleSaving(true);
    try {
      const { error } = await api.PUT("/api/workspace/settings", {
        body: {
          thread_title_provider_id: titleProviderId,
          thread_title_model: titleModel.trim(),
        },
      });
      if (error) {
        setTitleError(
          await extractErrorMessage(error, "Failed to save thread title generation model"),
        );
        return;
      }
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["auth", "status"] });
      setTitleSavedMsg("Thread title generation model updated.");
    } finally {
      setTitleSaving(false);
    }
  }

  function openCreateCompatible() {
    setEditingProvider(null);
    setFormName("");
    setFormBaseUrl("https://api.openai.com/v1");
    setFormApiMode("chat");
    setFormDefaultModel("gpt-4o-mini");
    setFormApiKey("");
    setClearApiKey(false);
    setHeaderRows([]);
    setReplaceHeaders(true);
    setClearCustomHeaders(false);
    setFormIsDefault(providers.length === 0);
    setFormEnabled(true);
    setFormError(null);
    setDialogOpen(true);
  }

  function openEditProvider(p: LlmProviderResponse) {
    setEditingProvider(p);
    setFormName(p.name);
    setFormBaseUrl(p.base_url ?? "https://api.openai.com/v1");
    setFormApiMode(p.api_mode ?? "chat");
    setFormDefaultModel(p.default_model ?? "");
    setFormApiKey("");
    setClearApiKey(false);
    setHeaderRows([]);
    setReplaceHeaders(false);
    setClearCustomHeaders(false);
    setFormIsDefault(p.is_default);
    setFormEnabled(p.enabled);
    setFormError(null);
    setDialogOpen(true);
  }

  const originChangedOnEdit = Boolean(
    editingProvider &&
      editingProvider.kind === "openai_compatible" &&
      editingProvider.base_url &&
      originOf(formBaseUrl) &&
      originOf(formBaseUrl) !== originOf(editingProvider.base_url),
  );

  const handleDiscoverInDialog = useCallback(async (): Promise<ProviderProbeResult | null> => {
    if (editingProvider?.kind === "openai_oauth") {
      const { data, error } = await api.POST("/api/providers/discover-models", {
        body: { provider_id: editingProvider.id },
      });
      if (error || !data) {
        throw new Error(await extractErrorMessage(error, "Failed to discover models"));
      }
      return data;
    }

    const headersRecord: Record<string, string> = {};
    for (const r of headerRows) {
      const k = r.key.trim();
      if (k) {
        headersRecord[k] = r.value;
      }
    }

    const { data, error } = await api.POST("/api/providers/discover-models", {
      body: {
        provider_id: editingProvider?.id ?? undefined,
        base_url: formBaseUrl.trim(),
        api_mode: formApiMode,
        api_key: formApiKey.trim() || undefined,
        custom_headers: replaceHeaders ? headersRecord : undefined,
        clear_api_key: clearApiKey,
        clear_custom_headers: clearCustomHeaders,
      },
    });
    if (error || !data) {
      throw new Error(await extractErrorMessage(error, "Failed to discover models"));
    }
    return data;
  }, [
    editingProvider,
    headerRows,
    formBaseUrl,
    formApiMode,
    formApiKey,
    replaceHeaders,
    clearApiKey,
    clearCustomHeaders,
  ]);

  const handleDiscoverConnectedOAuth = useCallback(async (): Promise<ProviderProbeResult | null> => {
    if (!deviceConnectedProvider) return null;
    const { data, error } = await api.POST("/api/providers/discover-models", {
      body: { provider_id: deviceConnectedProvider.id },
    });
    if (error || !data) {
      throw new Error(await extractErrorMessage(error, "Failed to discover models"));
    }
    return data;
  }, [deviceConnectedProvider]);

  async function handleSaveProvider(e: React.FormEvent) {
    e.preventDefault();
    setFormError(null);
    setSaving(true);
    try {
      const headersRecord: Record<string, string> = {};
      for (const r of headerRows) {
        const k = r.key.trim();
        if (k) {
          headersRecord[k] = r.value;
        }
      }

      if (editingProvider) {
        const isOAuth = editingProvider.kind === "openai_oauth";
        const { error } = await api.PUT("/api/providers/{id}", {
          params: { path: { id: editingProvider.id } },
          body: isOAuth
            ? {
                name: formName.trim(),
                default_model: formDefaultModel.trim(),
                is_default: formIsDefault,
                enabled: formEnabled,
              }
            : {
                name: formName.trim(),
                base_url: formBaseUrl.trim(),
                api_mode: formApiMode,
                default_model: formDefaultModel.trim(),
                api_key: formApiKey.trim() || undefined,
                custom_headers: replaceHeaders ? headersRecord : undefined,
                clear_api_key: clearApiKey,
                clear_custom_headers: clearCustomHeaders,
                is_default: formIsDefault,
                enabled: formEnabled,
              },
        });
        if (error) {
          setFormError(await extractErrorMessage(error, "Failed to update provider"));
          return;
        }
      } else {
        const { error } = await api.POST("/api/providers", {
          body: {
            kind: "openai_compatible",
            name: formName.trim(),
            base_url: formBaseUrl.trim(),
            api_mode: formApiMode,
            default_model: formDefaultModel.trim() || undefined,
            api_key: formApiKey.trim() || undefined,
            custom_headers: Object.keys(headersRecord).length > 0 ? headersRecord : undefined,
            is_default: formIsDefault,
            enabled: formEnabled,
          },
        });
        if (error) {
          setFormError(await extractErrorMessage(error, "Failed to create provider"));
          return;
        }
      }
      setDialogOpen(false);
      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
    } finally {
      setSaving(false);
    }
  }

  async function handleProbe(id: string) {
    setActionError(null);
    setProbingId(id);
    try {
      const { data, error } = await api.POST("/api/providers/{id}/probe", {
        params: { path: { id } },
      });
      if (error || !data) {
        setActionError(await extractErrorMessage(error, "Failed to probe provider"));
        return;
      }
      setProbeResults((prev) => ({ ...prev, [id]: data }));
    } finally {
      setProbingId(null);
    }
  }

  async function handleSetDefault(id: string) {
    setActionError(null);
    setBusyId(id);
    try {
      const { error } = await api.PUT("/api/providers/{id}", {
        params: { path: { id } },
        body: { is_default: true },
      });
      if (error) {
        setActionError(await extractErrorMessage(error, "Failed to set default provider"));
        return;
      }
      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(id: string) {
    setActionError(null);
    setBusyId(id);
    try {
      const { error } = await api.DELETE("/api/providers/{id}", {
        params: { path: { id } },
      });
      if (error) {
        setActionError(await extractErrorMessage(error, "Failed to delete provider"));
        return;
      }
      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
    } finally {
      setBusyId(null);
    }
  }

  async function handleDisconnect(id: string) {
    setActionError(null);
    setBusyId(id);
    try {
      const { error } = await api.POST("/api/providers/{id}/disconnect", {
        params: { path: { id } },
      });
      if (error) {
        setActionError(await extractErrorMessage(error, "Failed to disconnect OAuth account"));
        return;
      }
      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
    } finally {
      setBusyId(null);
    }
  }

  function openDeviceDialog(reconnectProvider?: LlmProviderResponse) {
    setDeviceTargetProviderId(reconnectProvider?.id ?? null);
    setDeviceName(reconnectProvider?.name ?? "OpenAI ChatGPT");
    setDeviceDefaultModel(reconnectProvider?.default_model ?? "");
    setDeviceIsDefault(reconnectProvider?.is_default ?? providers.length === 0);
    setDeviceSession(null);
    setDeviceConnectedProvider(null);
    setDeviceStatus("idle");
    setDeviceError(null);
    setCopiedCode(false);
    setDeviceDialogOpen(true);
    if (reconnectProvider) {
      void startDeviceFlow(
        reconnectProvider.id,
        reconnectProvider.name,
        reconnectProvider.default_model ?? "",
        reconnectProvider.is_default,
      );
    }
  }

  async function startDeviceFlow(
    providerId: string | null = deviceTargetProviderId,
    name: string = deviceName,
    defaultModel: string = deviceDefaultModel,
    isDefault: boolean = deviceIsDefault,
  ) {
    setDeviceError(null);
    setDeviceStarting(true);
    try {
      const { data, error } = await api.POST("/api/providers/openai-oauth/device/start", {
        body: {
          provider_id: providerId ?? undefined,
          name: name.trim() || undefined,
          default_model: defaultModel.trim() || undefined,
          is_default: isDefault,
        },
      });
      if (error || !data) {
        setDeviceStatus("error");
        setDeviceError(await extractErrorMessage(error, "Failed to start OpenAI Device Code flow"));
        return;
      }
      setDeviceSession(data);
      setDeviceStatus("pending");
    } finally {
      setDeviceStarting(false);
    }
  }

  // Countdown timer for active device code session
  useEffect(() => {
    if (!deviceDialogOpen || !deviceSession || deviceStatus !== "pending") return;
    const targetMs = Date.parse(deviceSession.expires_at);
    const updateCountdown = () => {
      const rem = Math.max(0, Math.floor((targetMs - Date.now()) / 1000));
      setCountdownSecs(rem);
      if (rem === 0) {
        setDeviceStatus("expired");
      }
    };
    updateCountdown();
    const timer = setInterval(updateCountdown, 1000);
    return () => clearInterval(timer);
  }, [deviceDialogOpen, deviceSession, deviceStatus]);

  // Automatic background polling for device authorization completion
  useEffect(() => {
    if (!deviceDialogOpen || !deviceSession || deviceStatus !== "pending") return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const schedulePoll = (delayMs: number) => {
      timer = setTimeout(async () => {
        if (cancelled) return;
        const { data, error } = await api.POST("/api/providers/openai-oauth/device/poll", {
          body: { session_id: deviceSession.session_id },
        });
        if (cancelled) return;
        if (error || !data) {
          setDeviceStatus("error");
          setDeviceError(await extractErrorMessage(error, "Device authorization polling failed"));
          return;
        }
        if (data.status === "connected") {
          setDeviceStatus("connected");
          if (data.provider) {
            setDeviceConnectedProvider(data.provider);
            setDeviceDefaultModel(data.provider.default_model ?? "");
          }
          await qc.invalidateQueries({ queryKey: ["providers"] });
          await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
          return;
        }
        if (data.status === "expired") {
          setDeviceStatus("expired");
          return;
        }
        const nextSecs = data.retry_after_secs ?? deviceSession.interval_secs ?? 5;
        schedulePoll(Math.max(1, nextSecs) * 1000);
      }, delayMs);
    };

    schedulePoll(Math.max(1, deviceSession.interval_secs ?? 5) * 1000);
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [deviceDialogOpen, deviceSession, deviceStatus, qc]);

  async function handleSaveDeviceModel() {
    if (!deviceConnectedProvider) {
      setDeviceDialogOpen(false);
      return;
    }
    setDeviceError(null);
    setDeviceSavingModel(true);
    try {
      const { error } = await api.PUT("/api/providers/{id}", {
        params: { path: { id: deviceConnectedProvider.id } },
        body: {
          default_model: deviceDefaultModel.trim(),
        },
      });
      if (error) {
        setDeviceError(await extractErrorMessage(error, "Failed to update default model"));
        return;
      }
      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
      setDeviceDialogOpen(false);
    } finally {
      setDeviceSavingModel(false);
    }
  }

  function handleCopyCode() {
    if (!deviceSession) return;
    void navigator.clipboard?.writeText(deviceSession.user_code);
    setCopiedCode(true);
    setTimeout(() => setCopiedCode(false), 1800);
  }

  return (
    <div className="space-y-4">
      <Card data-testid="llm-providers-section">
      <CardHeader className="flex flex-col sm:flex-row sm:items-start sm:justify-between gap-3 space-y-0">
        <div>
          <CardTitle className="flex items-center gap-2">
            <KeyRound className="h-4 w-4" />
            LLM Providers (Owner Only)
          </CardTitle>
          <CardDescription>
            Configure OpenAI-compatible HTTP endpoints (Chat Completions or Responses) or connect an
            OpenAI / ChatGPT subscription via OAuth Device Code.
          </CardDescription>
        </div>
        <div className="flex flex-wrap gap-2 shrink-0">
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={() => openDeviceDialog()}
            data-testid="connect-openai-oauth-btn"
          >
            <ShieldCheck className="h-3.5 w-3.5 mr-1.5" />
            Connect OpenAI OAuth
          </Button>
          <Button
            type="button"
            size="sm"
            onClick={openCreateCompatible}
            data-testid="add-openai-compatible-btn"
          >
            <Plus className="h-3.5 w-3.5 mr-1.5" />
            Add OpenAI-Compatible
          </Button>
        </div>
      </CardHeader>

      <CardContent className="space-y-3">
        {actionError ? (
          <p className="text-xs text-destructive rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2">
            {actionError}
          </p>
        ) : null}

        {providers.length === 0 ? (
          <div className="rounded-lg border border-dashed p-5 text-center space-y-1.5">
            <p className="text-sm font-medium">No LLM providers configured in this workspace</p>
            <p className="text-xs text-muted-foreground max-w-lg mx-auto">
              Add an OpenAI-compatible endpoint (OpenAI, OpenRouter, Ollama, vLLM, LiteLLM) or
              sign in with your ChatGPT subscription via Device Code. Unconfigured workspaces fall
              back to server environment variables (<code>KBOTS_LLM_BASE_URL</code> /{" "}
              <code>KBOTS_LLM_API_KEY</code>) if set.
            </p>
          </div>
        ) : (
          <div className="space-y-2.5" data-testid="llm-providers-list">
            {providers.map((p) => {
              const probe = probeResults[p.id];
              const isOAuth = p.kind === "openai_oauth";
              return (
                <div
                  key={p.id}
                  data-testid={`provider-card-${p.id}`}
                  className="rounded-lg border p-3.5 space-y-2"
                >
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="min-w-0 space-y-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-sm font-semibold truncate">{p.name}</span>
                        <Badge variant="outline" className="text-[10px]">
                          {isOAuth ? "OpenAI Subscription (OAuth)" : "OpenAI-Compatible"}
                        </Badge>
                        {!isOAuth && p.api_mode ? (
                          <Badge variant="secondary" className="text-[10px] font-mono">
                            {p.api_mode}
                          </Badge>
                        ) : null}
                        {p.is_default ? (
                          <Badge variant="success" className="text-[10px] gap-1">
                            <Star className="h-2.5 w-2.5" />
                            Default
                          </Badge>
                        ) : null}
                        {!p.enabled ? (
                          <Badge variant="secondary" className="text-[10px]">
                            Disabled
                          </Badge>
                        ) : null}
                      </div>

                      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
                        {p.base_url ? (
                          <span className="font-mono break-all">{p.base_url}</span>
                        ) : null}
                        {p.default_model ? (
                          <span>
                            Model: <code className="font-mono">{p.default_model}</code>
                          </span>
                        ) : null}
                        {!isOAuth ? (
                          <>
                            <span>
                              {p.has_api_key ? "API key stored" : "Keyless (no API key)"}
                            </span>
                            {p.has_custom_headers ? (
                              <span>
                                Headers: {p.custom_header_keys.join(", ")}
                              </span>
                            ) : null}
                          </>
                        ) : (
                          <>
                            <span
                              className={
                                p.oauth_connected ? "text-emerald-600 dark:text-emerald-400 font-medium" : "text-amber-600 dark:text-amber-400"
                              }
                            >
                              {p.oauth_connected ? "Connected" : "Disconnected"}
                            </span>
                            {p.oauth_email ? <span>{p.oauth_email}</span> : null}
                            {p.oauth_account_id ? (
                              <span className="font-mono text-[11px]">
                                acct: {p.oauth_account_id}
                              </span>
                            ) : null}
                            {p.oauth_plan_type ? (
                              <Badge variant="outline" className="text-[10px]">
                                {p.oauth_plan_type}
                              </Badge>
                            ) : null}
                          </>
                        )}
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5 shrink-0">
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={probingId === p.id || busyId === p.id}
                        onClick={() => void handleProbe(p.id)}
                        data-testid={`probe-provider-${p.id}`}
                      >
                        <RefreshCw
                          className={`h-3 w-3 mr-1 ${probingId === p.id ? "animate-spin" : ""}`}
                        />
                        {probingId === p.id ? "Probing..." : "Test"}
                      </Button>

                      {!p.is_default ? (
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          disabled={busyId === p.id}
                          onClick={() => void handleSetDefault(p.id)}
                        >
                          Set Default
                        </Button>
                      ) : null}

                      {isOAuth ? (
                        <>
                          <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            disabled={busyId === p.id}
                            onClick={() => openDeviceDialog(p)}
                          >
                            {p.oauth_connected ? "Reconnect" : "Sign In"}
                          </Button>
                          {p.oauth_connected ? (
                            <Button
                              type="button"
                              size="sm"
                              variant="outline"
                              disabled={busyId === p.id}
                              onClick={() => void handleDisconnect(p.id)}
                            >
                              <Unplug className="h-3 w-3 mr-1" />
                              Disconnect
                            </Button>
                          ) : null}
                        </>
                      ) : null}

                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        onClick={() => openEditProvider(p)}
                        data-testid={`edit-provider-${p.id}`}
                      >
                        <Edit3 className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        disabled={busyId === p.id}
                        onClick={() => void handleDelete(p.id)}
                        data-testid={`delete-provider-${p.id}`}
                      >
                        <Trash2 className="h-3.5 w-3.5 text-destructive" />
                      </Button>
                    </div>
                  </div>

                  {probe ? (
                    <div
                      className={`rounded-md border px-2.5 py-2 text-xs space-y-1.5 ${
                        probe.ok
                          ? "border-emerald-500/30 bg-emerald-500/5"
                          : "border-destructive/30 bg-destructive/10"
                      }`}
                      data-testid={`probe-result-${p.id}`}
                    >
                      <div className="flex items-center gap-1.5 font-medium">
                        {probe.ok ? (
                          <CheckCircle2 className="h-3.5 w-3.5 text-emerald-600 dark:text-emerald-400 shrink-0" />
                        ) : (
                          <AlertTriangle className="h-3.5 w-3.5 text-destructive shrink-0" />
                        )}
                        <span className="break-words">{probe.message}</span>
                      </div>
                      {probe.models.length > 0 ? (
                        <div className="flex flex-wrap gap-1">
                          {probe.models.slice(0, 8).map((m) => (
                            <Badge key={m} variant="outline" className="text-[10px] font-mono">
                              {m}
                            </Badge>
                          ))}
                          {probe.models.length > 8 ? (
                            <span className="text-[11px] text-muted-foreground self-center">
                              +{probe.models.length - 8} more
                            </span>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              );
            })}
          </div>
        )}
      </CardContent>

      {/* OpenAI-Compatible (or OAuth metadata edit) Dialog */}
      <Dialog open={dialogOpen} onOpenChange={setDialogOpen}>
        <DialogContent className="sm:max-w-lg max-h-[90vh] overflow-y-auto">
          <DialogHeader>
            <DialogTitle>
              {editingProvider ? `Edit Provider: ${editingProvider.name}` : "Add OpenAI-Compatible Provider"}
            </DialogTitle>
            <DialogDescription>
              {editingProvider?.kind === "openai_oauth"
                ? "Update provider label, default model, or default workspace selection."
                : "API keys and custom HTTP headers are encrypted at rest with ChaCha20Poly1305 and never returned after saving."}
            </DialogDescription>
          </DialogHeader>

          <form onSubmit={handleSaveProvider} className="space-y-3">
            {formError ? (
              <p className="text-xs text-destructive rounded-md border border-destructive/30 bg-destructive/10 p-2">
                {formError}
              </p>
            ) : null}

            <div className="space-y-1">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="provider-name">
                Name *
              </label>
              <Input
                id="provider-name"
                data-testid="provider-name-input"
                placeholder="OpenAI / OpenRouter / Local Ollama"
                value={formName}
                onChange={(e) => setFormName(e.target.value)}
                required
              />
            </div>

            {editingProvider?.kind !== "openai_oauth" ? (
              <>
                <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
                  <div className="sm:col-span-2 space-y-1">
                    <label
                      className="text-xs font-medium text-muted-foreground"
                      htmlFor="provider-base-url"
                    >
                      Base URL *
                    </label>
                    <Input
                      id="provider-base-url"
                      data-testid="provider-base-url-input"
                      placeholder="https://api.openai.com/v1"
                      value={formBaseUrl}
                      onChange={(e) => setFormBaseUrl(e.target.value)}
                      required
                    />
                  </div>
                  <div className="space-y-1">
                    <label
                      className="text-xs font-medium text-muted-foreground"
                      htmlFor="provider-api-mode"
                    >
                      API Mode
                    </label>
                    <Select
                      id="provider-api-mode"
                      data-testid="provider-api-mode-select"
                      value={formApiMode}
                      onChange={(e) => setFormApiMode(e.target.value as OpenAiApiMode)}
                    >
                      <option value="chat">Chat Completions</option>
                      <option value="responses">Responses API</option>
                    </Select>
                  </div>
                </div>

                {originChangedOnEdit ? (
                  <p className="text-[11px] text-amber-700 dark:text-amber-300 rounded border border-amber-500/30 bg-amber-500/10 p-2">
                    Changing the Base URL origin will clear saved API keys and custom headers unless
                    you enter new credentials below.
                  </p>
                ) : null}
              </>
            ) : null}

            <ModelSelectorField
              id="provider-default-model"
              label="Default Model (optional)"
              value={formDefaultModel}
              onChange={setFormDefaultModel}
              placeholder={editingProvider?.kind === "openai_oauth" ? "gpt-5.4" : "gpt-4o-mini"}
              onDiscover={handleDiscoverInDialog}
              discoverDisabled={
                editingProvider?.kind === "openai_oauth"
                  ? !editingProvider.oauth_connected
                  : !formBaseUrl.trim()
              }
              preferredDefault={editingProvider?.default_model ?? null}
              resetKey={`${dialogOpen ? "open" : "closed"}:${editingProvider?.id ?? "new"}:${formBaseUrl.trim()}`}
              inputTestId="provider-default-model-input"
              selectTestId="provider-default-model-select"
              discoverButtonTestId="provider-discover-models-btn"
            />

            {editingProvider?.kind !== "openai_oauth" ? (
              <>
                <div className="space-y-1">
                  <div className="flex items-center justify-between">
                    <label
                      className="text-xs font-medium text-muted-foreground"
                      htmlFor="provider-api-key"
                    >
                      API Key (optional)
                    </label>
                    {editingProvider?.has_api_key ? (
                      <label className="flex items-center gap-1.5 text-[11px] text-muted-foreground cursor-pointer">
                        <input
                          type="checkbox"
                          checked={clearApiKey}
                          onChange={(e) => setClearApiKey(e.target.checked)}
                        />
                        Clear saved key
                      </label>
                    ) : null}
                  </div>
                  <Input
                    id="provider-api-key"
                    data-testid="provider-api-key-input"
                    type="password"
                    disabled={clearApiKey}
                    placeholder={
                      editingProvider?.has_api_key
                        ? "Leave blank to keep stored API key"
                        : "sk-... (leave blank for keyless Ollama/vLLM)"
                    }
                    value={formApiKey}
                    onChange={(e) => setFormApiKey(e.target.value)}
                  />
                </div>

                <div className="space-y-1.5">
                  <div className="flex items-center justify-between">
                    <span className="text-xs font-medium text-muted-foreground">
                      Custom HTTP Headers (encrypted, optional)
                    </span>
                    <div className="flex items-center gap-2">
                      {editingProvider?.has_custom_headers && !replaceHeaders ? (
                        <>
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            className="h-6 px-2 text-xs"
                            onClick={() => setReplaceHeaders(true)}
                          >
                            Replace Headers
                          </Button>
                          <label className="flex items-center gap-1 text-[11px] text-muted-foreground cursor-pointer">
                            <input
                              type="checkbox"
                              checked={clearCustomHeaders}
                              onChange={(e) => setClearCustomHeaders(e.target.checked)}
                            />
                            Clear
                          </label>
                        </>
                      ) : (
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          className="h-6 px-2 text-xs"
                          data-testid="provider-add-header-btn"
                          onClick={() => {
                            setReplaceHeaders(true);
                            setHeaderRows((prev) => [
                              ...prev,
                              { id: Math.random().toString(36).slice(2), key: "", value: "" },
                            ]);
                          }}
                        >
                          <Plus className="h-3 w-3 mr-1" />
                          Add Header
                        </Button>
                      )}
                    </div>
                  </div>
                  {editingProvider?.has_custom_headers && !replaceHeaders && !clearCustomHeaders ? (
                    <p className="text-[11px] text-muted-foreground">
                      Keeping stored headers:{" "}
                      <span className="font-mono">
                        {editingProvider.custom_header_keys.join(", ")}
                      </span>
                    </p>
                  ) : null}
                  {replaceHeaders && headerRows.length > 0 ? (
                    <div className="space-y-1.5">
                      {headerRows.map((row) => (
                        <div key={row.id} className="flex items-center gap-1.5">
                          <Input
                            className="h-8 text-xs font-mono flex-1"
                            placeholder="Header-Name"
                            value={row.key}
                            onChange={(e) =>
                              setHeaderRows((prev) =>
                                prev.map((r) => (r.id === row.id ? { ...r, key: e.target.value } : r)),
                              )
                            }
                          />
                          <Input
                            type="password"
                            className="h-8 text-xs font-mono flex-1"
                            placeholder="secret value"
                            value={row.value}
                            onChange={(e) =>
                              setHeaderRows((prev) =>
                                prev.map((r) =>
                                  r.id === row.id ? { ...r, value: e.target.value } : r,
                                ),
                              )
                            }
                          />
                          <Button
                            type="button"
                            size="icon"
                            variant="ghost"
                            className="h-8 w-8 shrink-0"
                            onClick={() =>
                              setHeaderRows((prev) => prev.filter((r) => r.id !== row.id))
                            }
                          >
                            <Trash2 className="h-3.5 w-3.5 text-destructive" />
                          </Button>
                        </div>
                      ))}
                    </div>
                  ) : null}
                </div>
              </>
            ) : null}

            <div className="flex items-center justify-between pt-1">
              <label className="flex items-center gap-2 text-xs cursor-pointer">
                <Switch checked={formIsDefault} onCheckedChange={setFormIsDefault} />
                <span>Workspace Default Provider</span>
              </label>
              <label className="flex items-center gap-2 text-xs cursor-pointer">
                <Switch checked={formEnabled} onCheckedChange={setFormEnabled} />
                <span>Enabled</span>
              </label>
            </div>

            <div className="flex justify-end gap-2 pt-2">
              <Button type="button" variant="outline" onClick={() => setDialogOpen(false)}>
                Cancel
              </Button>
              <Button type="submit" disabled={saving} data-testid="save-provider-btn">
                {saving ? "Saving..." : editingProvider ? "Save Changes" : "Add Provider"}
              </Button>
            </div>
          </form>
        </DialogContent>
      </Dialog>

      {/* OpenAI Subscription (OAuth) Device-Code Sign-In Dialog */}
      <Dialog open={deviceDialogOpen} onOpenChange={setDeviceDialogOpen}>
        <DialogContent className="sm:max-w-md" data-testid="oauth-device-dialog">
          <DialogHeader>
            <DialogTitle>
              {deviceTargetProviderId ? "Reconnect OpenAI Subscription" : "Connect OpenAI Subscription"}
            </DialogTitle>
            <DialogDescription>
              Sign in with your ChatGPT Plus / Pro / Team / Enterprise subscription via OAuth 2.0
              Device Code — no local callback ports required.
            </DialogDescription>
          </DialogHeader>

          <div className="space-y-3">
            {deviceError ? (
              <p className="text-xs text-destructive rounded-md border border-destructive/30 bg-destructive/10 p-2.5">
                {deviceError}
              </p>
            ) : null}

            {deviceStatus === "idle" ? (
              <div className="space-y-3">
                <div className="space-y-1">
                  <label className="text-xs font-medium text-muted-foreground" htmlFor="oauth-name">
                    Provider Name
                  </label>
                  <Input
                    id="oauth-name"
                    value={deviceName}
                    onChange={(e) => setDeviceName(e.target.value)}
                    placeholder="OpenAI ChatGPT"
                  />
                </div>
                <div className="space-y-1">
                  <label
                    className="text-xs font-medium text-muted-foreground"
                    htmlFor="oauth-model"
                  >
                    Default Model (optional)
                  </label>
                  <Input
                    id="oauth-model"
                    value={deviceDefaultModel}
                    onChange={(e) => setDeviceDefaultModel(e.target.value)}
                    placeholder="Leave blank for Rig Codex default"
                  />
                </div>
                <label className="flex items-center gap-2 text-xs cursor-pointer">
                  <Switch checked={deviceIsDefault} onCheckedChange={setDeviceIsDefault} />
                  <span>Set as Workspace Default Provider</span>
                </label>
                <div className="flex justify-end gap-2 pt-1">
                  <Button type="button" variant="outline" onClick={() => setDeviceDialogOpen(false)}>
                    Cancel
                  </Button>
                  <Button
                    type="button"
                    disabled={deviceStarting}
                    onClick={() => void startDeviceFlow()}
                    data-testid="start-device-flow-btn"
                  >
                    {deviceStarting ? (
                      <>
                        <Loader2 className="h-3.5 w-3.5 mr-1.5 animate-spin" />
                        Starting...
                      </>
                    ) : (
                      "Generate Device Code"
                    )}
                  </Button>
                </div>
              </div>
            ) : deviceStatus === "pending" && deviceSession ? (
              <div className="space-y-3">
                <div className="rounded-lg border bg-muted/40 p-3.5 space-y-2.5 text-center">
                  <p className="text-xs text-muted-foreground">
                    1. Open the OpenAI verification page and enter this one-time code:
                  </p>
                  <div className="flex items-center justify-center gap-2">
                    <code
                      className="rounded-md border bg-background px-3 py-1.5 text-lg font-mono font-bold tracking-widest"
                      data-testid="oauth-user-code"
                    >
                      {deviceSession.user_code}
                    </code>
                    <Button
                      type="button"
                      size="icon"
                      variant="outline"
                      onClick={handleCopyCode}
                      aria-label="Copy device code"
                    >
                      {copiedCode ? <Check className="h-4 w-4 text-emerald-500" /> : <Copy className="h-4 w-4" />}
                    </Button>
                  </div>
                  <a
                    href={deviceSession.verification_uri}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex items-center gap-1.5 text-xs font-medium text-primary hover:underline"
                    data-testid="oauth-verify-link"
                  >
                    {deviceSession.verification_uri}
                    <ExternalLink className="h-3.5 w-3.5" />
                  </a>
                </div>
                <div className="flex items-center justify-between text-xs text-muted-foreground">
                  <span className="flex items-center gap-1.5">
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    Waiting for authorization...
                  </span>
                  <span>
                    Expires in {Math.floor(countdownSecs / 60)}:
                    {String(countdownSecs % 60).padStart(2, "0")}
                  </span>
                </div>
                <div className="flex justify-end">
                  <Button type="button" variant="outline" onClick={() => setDeviceDialogOpen(false)}>
                    Cancel
                  </Button>
                </div>
              </div>
            ) : deviceStatus === "connected" ? (
              <div className="space-y-3 py-1" data-testid="oauth-device-connected">
                <div className="text-center space-y-1">
                  <CheckCircle2 className="h-8 w-8 text-emerald-500 mx-auto" />
                  <p className="text-sm font-medium">OpenAI Subscription Connected</p>
                  <p className="text-xs text-muted-foreground">
                    OAuth credentials are encrypted in SQLite and ready for Rig agent turns.
                  </p>
                </div>
                {deviceConnectedProvider ? (
                  <ModelSelectorField
                    id="oauth-connected-model"
                    label="Default Model"
                    value={deviceDefaultModel}
                    onChange={setDeviceDefaultModel}
                    placeholder="gpt-5.4"
                    onDiscover={handleDiscoverConnectedOAuth}
                    preferredDefault={deviceConnectedProvider.default_model}
                    autoDiscoverKey={deviceConnectedProvider.id}
                    inputTestId="oauth-connected-model-input"
                    selectTestId="oauth-connected-model-select"
                    discoverButtonTestId="oauth-discover-models-btn"
                  />
                ) : null}
                <div className="flex justify-end gap-2 pt-1">
                  <Button
                    type="button"
                    disabled={deviceSavingModel}
                    onClick={() => void handleSaveDeviceModel()}
                    data-testid="oauth-connected-done-btn"
                  >
                    {deviceSavingModel ? "Saving..." : "Save & Done"}
                  </Button>
                </div>
              </div>
            ) : (
              <div className="space-y-3 text-center py-2">
                <AlertTriangle className="h-7 w-7 text-amber-500 mx-auto" />
                <p className="text-sm font-medium">
                  {deviceStatus === "expired"
                    ? "Device code session expired"
                    : "Device sign-in could not complete"}
                </p>
                <div className="flex justify-center gap-2">
                  <Button type="button" variant="outline" onClick={() => setDeviceDialogOpen(false)}>
                    Close
                  </Button>
                  <Button type="button" onClick={() => void startDeviceFlow()}>
                    Try Again
                  </Button>
                </div>
              </div>
            )}
          </div>
        </DialogContent>
      </Dialog>
      </Card>

      <Card data-testid="thread-title-settings-card">
        <CardHeader className="flex flex-col sm:flex-row sm:items-start sm:justify-between gap-2 space-y-0">
          <div>
            <CardTitle className="flex items-center gap-2 text-base">
              <Sparkles className="h-4 w-4" />
              Thread Title Generation
            </CardTitle>
            <CardDescription>
              Model used to automatically generate concise titles for new chat threads from the
              first user message.
            </CardDescription>
          </div>
          <Badge variant={hasValidTitleConfig ? "success" : "warning"} className="shrink-0">
            {hasValidTitleConfig ? "Configured" : "Selection Required"}
          </Badge>
        </CardHeader>

        <CardContent className="space-y-3">
          {hasValidTitleConfig && savedTitleProvider ? (
            <div
              className="rounded-md border bg-muted/30 px-3 py-2 text-xs text-muted-foreground flex flex-wrap items-center gap-2"
              data-testid="thread-title-current-config"
            >
              <span>Active:</span>
              <span className="font-medium text-foreground">{savedTitleProvider.name}</span>
              <code className="rounded bg-background border px-1.5 py-0.5 font-mono text-[11px] text-foreground">
                {savedTitleModel}
              </code>
            </div>
          ) : null}

          {usableProviders.length === 0 ? (
            <p className="text-xs text-muted-foreground">
              Add and enable at least one LLM provider above before selecting a thread title
              generation model.
            </p>
          ) : (
            <form
              onSubmit={handleSaveThreadTitleSettings}
              noValidate
              className="space-y-3"
              data-testid="thread-title-settings-form"
            >
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 items-start">
                <div className="space-y-1">
                  <label
                    className="text-xs font-medium text-muted-foreground"
                    htmlFor="thread-title-provider"
                  >
                    Provider *
                  </label>
                  <Select
                    id="thread-title-provider"
                    data-testid="thread-title-provider-select"
                    value={titleProviderId}
                    onChange={(e) => {
                      setTitleProviderId(e.target.value);
                      setTitleSavedMsg(null);
                      setTitleError(null);
                    }}
                    required
                  >
                    {usableProviders.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.name} (
                        {p.kind === "openai_oauth" ? "OpenAI OAuth" : "OpenAI-Compatible"})
                      </option>
                    ))}
                  </Select>
                </div>

                <ModelSelectorField
                  id="thread-title-model"
                  label="Model"
                  value={titleModel}
                  onChange={(v) => {
                    setTitleModel(v);
                    setTitleSavedMsg(null);
                    setTitleError(null);
                  }}
                  placeholder="gpt-4o-mini"
                  selectPlaceholder="Select a model for thread titles..."
                  required
                  autoSelectFirst={false}
                  onDiscover={handleDiscoverTitleModels}
                  discoverDisabled={!titleProviderId}
                  resetKey={titleProviderId}
                  inputTestId="thread-title-model-input"
                  selectTestId="thread-title-model-select"
                  discoverButtonTestId="thread-title-discover-btn"
                />
              </div>

              {titleError ? (
                <p className="text-xs text-destructive" role="alert">
                  {titleError}
                </p>
              ) : null}
              {titleSavedMsg ? (
                <p
                  className="text-xs text-emerald-600 dark:text-emerald-400"
                  data-testid="thread-title-saved-msg"
                >
                  {titleSavedMsg}
                </p>
              ) : null}

              <div className="flex justify-end">
                <Button
                  type="submit"
                  size="sm"
                  disabled={titleSaving}
                  data-testid="save-thread-title-model-btn"
                >
                  {titleSaving ? (
                    <>
                      <Loader2 className="h-3.5 w-3.5 mr-1.5 animate-spin" />
                      Saving...
                    </>
                  ) : (
                    "Save Thread Title Model"
                  )}
                </Button>
              </div>
            </form>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
