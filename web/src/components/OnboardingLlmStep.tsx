import { useCallback, useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  ArrowRight,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  KeyRound,
  Loader2,
  LogOut,
  Plus,
  ShieldCheck,
  Sparkles,
  Trash2,
} from "lucide-react";
import {
  api,
  type AuthStatusResponse,
  type LlmProviderResponse,
  type OpenAiApiMode,
  type ProviderProbeResult,
  type StartDeviceAuthResponse,
  extractErrorMessage,
} from "@/api/client";
import { ModelSelectorField } from "@/components/ModelSelectorField";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";

interface HeaderRow {
  id: string;
  key: string;
  value: string;
}

const COMPATIBLE_PRESETS: Array<{
  label: string;
  name: string;
  baseUrl: string;
  apiMode: OpenAiApiMode;
}> = [
  {
    label: "OpenAI",
    name: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    apiMode: "chat",
  },
  {
    label: "OpenRouter",
    name: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    apiMode: "chat",
  },
  {
    label: "Ollama (Local)",
    name: "Local Ollama",
    baseUrl: "http://127.0.0.1:11434/v1",
    apiMode: "chat",
  },
];

interface OnboardingLlmStepProps {
  auth: AuthStatusResponse;
  onHoldRedirectChange: (hold: boolean) => void;
  onComplete: () => Promise<void> | void;
}

export function OnboardingLlmStep({
  auth,
  onHoldRedirectChange,
  onComplete,
}: OnboardingLlmStepProps) {
  const qc = useQueryClient();

  const providersQuery = useQuery({
    queryKey: ["providers"],
    queryFn: async () => (await api.GET("/api/providers")).data ?? [],
  });

  const usableProviders = useMemo(
    () =>
      (providersQuery.data ?? []).filter(
        (p) => p.enabled && (p.kind === "openai_compatible" || p.oauth_connected),
      ),
    [providersQuery.data],
  );

  const [providerTab, setProviderTab] = useState<"existing" | "compatible" | "oauth">("compatible");
  const [userPickedTab, setUserPickedTab] = useState(false);

  // Existing-provider recovery state (when owner already added/connected a provider before selecting a thread title model)
  const [existingProviderId, setExistingProviderId] = useState("");
  const [existingTitleModel, setExistingTitleModel] = useState("");
  const [existingError, setExistingError] = useState<string | null>(null);
  const [existingSaving, setExistingSaving] = useState(false);

  // OpenAI-Compatible state
  const [compatName, setCompatName] = useState("OpenAI");
  const [compatBaseUrl, setCompatBaseUrl] = useState("https://api.openai.com/v1");
  const [compatApiMode, setCompatApiMode] = useState<OpenAiApiMode>("chat");
  const [compatApiKey, setCompatApiKey] = useState("");
  const [compatModel, setCompatModel] = useState("");
  const [compatTitleModel, setCompatTitleModel] = useState("");
  const [compatProbeResult, setCompatProbeResult] = useState<ProviderProbeResult | null>(null);
  const [compatDiscovering, setCompatDiscovering] = useState(false);
  const [createdCompatProviderId, setCreatedCompatProviderId] = useState<string | null>(null);
  const [headersExpanded, setHeadersExpanded] = useState(false);
  const [headerRows, setHeaderRows] = useState<HeaderRow[]>([]);
  const [compatError, setCompatError] = useState<string | null>(null);
  const [compatSaving, setCompatSaving] = useState(false);

  // OpenAI OAuth Device-Code state
  const [oauthName, setOauthName] = useState("OpenAI ChatGPT");
  const [oauthModel, setOauthModel] = useState("");
  const [oauthTitleModel, setOauthTitleModel] = useState("");
  const [oauthProbeResult, setOauthProbeResult] = useState<ProviderProbeResult | null>(null);
  const [oauthDiscovering, setOauthDiscovering] = useState(false);
  const [oauthStarting, setOauthStarting] = useState(false);
  const [oauthSession, setOauthSession] = useState<StartDeviceAuthResponse | null>(null);
  const [oauthStatus, setOauthStatus] = useState<
    "idle" | "pending" | "connected" | "expired" | "error"
  >("idle");
  const [oauthError, setOauthError] = useState<string | null>(null);
  const [connectedProvider, setConnectedProvider] = useState<LlmProviderResponse | null>(null);
  const [copiedCode, setCopiedCode] = useState(false);
  const [countdownSecs, setCountdownSecs] = useState(0);
  const [oauthSaving, setOauthSaving] = useState(false);

  useEffect(() => {
    if (
      usableProviders.length > 0 &&
      !userPickedTab &&
      oauthStatus === "idle" &&
      !createdCompatProviderId
    ) {
      setProviderTab("existing");
    }
  }, [usableProviders.length, userPickedTab, oauthStatus, createdCompatProviderId]);

  useEffect(() => {
    if (usableProviders.length > 0 && !usableProviders.some((p) => p.id === existingProviderId)) {
      const preferred =
        usableProviders.find((p) => p.id === auth.workspace?.thread_title_provider_id) ??
        usableProviders.find((p) => p.is_default) ??
        usableProviders[0];
      if (preferred) {
        setExistingProviderId(preferred.id);
      }
    }
  }, [usableProviders, existingProviderId, auth.workspace?.thread_title_provider_id]);

  function buildHeadersRecord(): Record<string, string> {
    const rec: Record<string, string> = {};
    for (const r of headerRows) {
      const k = r.key.trim();
      if (k) {
        rec[k] = r.value;
      }
    }
    return rec;
  }

  const handleDiscoverExisting = useCallback(async (): Promise<ProviderProbeResult | null> => {
    if (!existingProviderId) return null;
    const { data, error } = await api.POST("/api/providers/discover-models", {
      body: {
        provider_id: existingProviderId,
      },
    });
    if (error || !data) {
      throw new Error(await extractErrorMessage(error, "Failed to discover models"));
    }
    return data;
  }, [existingProviderId]);

  const handleDiscoverCompatible = useCallback(async (): Promise<ProviderProbeResult | null> => {
    const headersRecord = buildHeadersRecord();
    const { data, error } = await api.POST("/api/providers/discover-models", {
      body: {
        base_url: compatBaseUrl.trim(),
        api_mode: compatApiMode,
        api_key: compatApiKey.trim() || undefined,
        custom_headers: Object.keys(headersRecord).length > 0 ? headersRecord : undefined,
      },
    });
    if (error || !data) {
      throw new Error(await extractErrorMessage(error, "Failed to discover models"));
    }
    return data;
  }, [compatBaseUrl, compatApiMode, compatApiKey, headerRows]);

  const handleDiscoverOAuth = useCallback(async (): Promise<ProviderProbeResult | null> => {
    if (!connectedProvider) return null;
    const { data, error } = await api.POST("/api/providers/discover-models", {
      body: {
        provider_id: connectedProvider.id,
      },
    });
    if (error || !data) {
      throw new Error(await extractErrorMessage(error, "Failed to discover OpenAI OAuth models"));
    }
    return data;
  }, [connectedProvider]);

  async function handleSaveExistingTitleModel(e: React.FormEvent) {
    e.preventDefault();
    setExistingError(null);
    if (!existingProviderId) {
      setExistingError("Select an enabled LLM provider to continue.");
      return;
    }
    if (!existingTitleModel.trim()) {
      setExistingError("Select at least one model to generate thread titles.");
      return;
    }
    setExistingSaving(true);
    try {
      const { error } = await api.PUT("/api/workspace/settings", {
        body: {
          thread_title_provider_id: existingProviderId,
          thread_title_model: existingTitleModel.trim(),
        },
      });
      if (error) {
        setExistingError(
          await extractErrorMessage(error, "Failed to save thread title generation model"),
        );
        return;
      }
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
      onHoldRedirectChange(false);
      await onComplete();
    } finally {
      setExistingSaving(false);
    }
  }

  async function handleSaveCompatible(e: React.FormEvent) {
    e.preventDefault();
    setCompatError(null);
    if (!compatName.trim()) {
      setCompatError("Provider name is required.");
      return;
    }
    if (!compatBaseUrl.trim()) {
      setCompatError("Base URL is required.");
      return;
    }
    if (!compatModel.trim()) {
      setCompatError("Select a discovered model or enter a default model ID to continue.");
      return;
    }
    if (!compatTitleModel.trim()) {
      setCompatError("Select at least one model to generate thread titles.");
      return;
    }
    setCompatSaving(true);
    onHoldRedirectChange(true);
    try {
      let providerId = createdCompatProviderId;
      if (!providerId) {
        const headersRecord = buildHeadersRecord();
        const { data, error } = await api.POST("/api/providers", {
          body: {
            kind: "openai_compatible",
            name: compatName.trim(),
            base_url: compatBaseUrl.trim(),
            api_mode: compatApiMode,
            default_model: compatModel.trim(),
            api_key: compatApiKey.trim() || undefined,
            custom_headers: Object.keys(headersRecord).length > 0 ? headersRecord : undefined,
            is_default: true,
            enabled: true,
          },
        });
        if (error || !data) {
          setCompatError(await extractErrorMessage(error, "Failed to save LLM provider"));
          return;
        }
        providerId = data.id;
        setCreatedCompatProviderId(data.id);
      }

      const { error: settingsError } = await api.PUT("/api/workspace/settings", {
        body: {
          thread_title_provider_id: providerId,
          thread_title_model: compatTitleModel.trim(),
        },
      });
      if (settingsError) {
        setCompatError(
          await extractErrorMessage(settingsError, "Failed to save thread title generation model"),
        );
        return;
      }

      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
      onHoldRedirectChange(false);
      await onComplete();
    } finally {
      setCompatSaving(false);
    }
  }

  async function startOAuthDeviceFlow() {
    setOauthError(null);
    setOauthStarting(true);
    try {
      const { data, error } = await api.POST("/api/providers/openai-oauth/device/start", {
        body: {
          name: oauthName.trim() || undefined,
          is_default: true,
        },
      });
      if (error || !data) {
        setOauthStatus("error");
        setOauthError(await extractErrorMessage(error, "Failed to start OpenAI Device Code flow"));
        return;
      }
      setOauthSession(data);
      setOauthStatus("pending");
    } finally {
      setOauthStarting(false);
    }
  }

  // Countdown timer for active device code session
  useEffect(() => {
    if (!oauthSession || oauthStatus !== "pending") return;
    const targetMs = Date.parse(oauthSession.expires_at);
    const updateCountdown = () => {
      const rem = Math.max(0, Math.floor((targetMs - Date.now()) / 1000));
      setCountdownSecs(rem);
      if (rem === 0) {
        setOauthStatus("expired");
      }
    };
    updateCountdown();
    const timer = setInterval(updateCountdown, 1000);
    return () => clearInterval(timer);
  }, [oauthSession, oauthStatus]);

  // Automatic polling for device authorization completion
  useEffect(() => {
    if (!oauthSession || oauthStatus !== "pending") return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const schedulePoll = (delayMs: number) => {
      timer = setTimeout(async () => {
        if (cancelled) return;
        const { data, error } = await api.POST("/api/providers/openai-oauth/device/poll", {
          body: { session_id: oauthSession.session_id },
        });
        if (cancelled) return;
        if (error || !data) {
          setOauthStatus("error");
          setOauthError(await extractErrorMessage(error, "Device authorization polling failed"));
          return;
        }
        if (data.status === "connected" && data.provider) {
          // Hold automatic redirect while the user discovers and picks their models.
          onHoldRedirectChange(true);
          setConnectedProvider(data.provider);
          setOauthName(data.provider.name);
          setOauthModel(data.provider.default_model ?? "");
          setOauthTitleModel("");
          setOauthProbeResult(null);
          setOauthStatus("connected");
          await qc.invalidateQueries({ queryKey: ["providers"] });
          await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
          return;
        }
        if (data.status === "expired") {
          setOauthStatus("expired");
          return;
        }
        const nextSecs = data.retry_after_secs ?? oauthSession.interval_secs ?? 5;
        schedulePoll(Math.max(1, nextSecs) * 1000);
      }, delayMs);
    };

    schedulePoll(Math.max(1, oauthSession.interval_secs ?? 5) * 1000);
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [oauthSession, oauthStatus, onHoldRedirectChange, qc]);

  async function handleFinishOAuth(e: React.FormEvent) {
    e.preventDefault();
    if (!connectedProvider) return;
    setOauthError(null);
    if (!oauthModel.trim()) {
      setOauthError("Select a discovered model or enter a default model ID to continue.");
      return;
    }
    if (!oauthTitleModel.trim()) {
      setOauthError("Select at least one model to generate thread titles.");
      return;
    }
    setOauthSaving(true);
    try {
      const { error } = await api.PUT("/api/providers/{id}", {
        params: { path: { id: connectedProvider.id } },
        body: {
          name: oauthName.trim() || connectedProvider.name,
          default_model: oauthModel.trim(),
          is_default: true,
          enabled: true,
        },
      });
      if (error) {
        setOauthError(await extractErrorMessage(error, "Failed to save default model"));
        return;
      }

      const { error: settingsError } = await api.PUT("/api/workspace/settings", {
        body: {
          thread_title_provider_id: connectedProvider.id,
          thread_title_model: oauthTitleModel.trim(),
        },
      });
      if (settingsError) {
        setOauthError(
          await extractErrorMessage(settingsError, "Failed to save thread title generation model"),
        );
        return;
      }

      await qc.invalidateQueries({ queryKey: ["providers"] });
      await qc.invalidateQueries({ queryKey: ["workspace", "settings"] });
      await qc.invalidateQueries({ queryKey: ["system", "harnesses"] });
      onHoldRedirectChange(false);
      await onComplete();
    } finally {
      setOauthSaving(false);
    }
  }

  async function handleSignOut() {
    onHoldRedirectChange(false);
    await api.POST("/api/auth/logout");
    await qc.invalidateQueries({ queryKey: ["auth", "status"] });
  }

  function handleCopyCode() {
    if (!oauthSession) return;
    void navigator.clipboard?.writeText(oauthSession.user_code);
    setCopiedCode(true);
    setTimeout(() => setCopiedCode(false), 1800);
  }

  const showExistingTab = usableProviders.length > 0 && oauthStatus !== "connected";
  const selectedExistingProvider = usableProviders.find((p) => p.id === existingProviderId) ?? null;

  return (
    <div className="space-y-4" data-testid="onboarding-llm-step">
      {/* Provider kind switcher (locked once OAuth connects so user finishes picking models) */}
      <div
        className={`grid gap-2 ${showExistingTab ? "grid-cols-3" : "grid-cols-2"}`}
        role="tablist"
        aria-label="LLM provider method"
      >
        {showExistingTab ? (
          <button
            type="button"
            role="tab"
            aria-selected={providerTab === "existing"}
            data-testid="onboarding-tab-existing"
            onClick={() => {
              setUserPickedTab(true);
              setProviderTab("existing");
            }}
            className={`flex items-center justify-center gap-1.5 rounded-lg border px-2.5 py-2 text-xs font-medium transition-colors cursor-pointer ${
              providerTab === "existing"
                ? "border-primary bg-primary/10 text-foreground"
                : "border-border bg-muted/30 text-muted-foreground hover:text-foreground"
            }`}
          >
            <Sparkles className="h-3.5 w-3.5 shrink-0" />
            <span className="truncate">Existing Provider</span>
          </button>
        ) : null}
        <button
          type="button"
          role="tab"
          aria-selected={providerTab === "compatible"}
          disabled={oauthStatus === "connected"}
          data-testid="onboarding-tab-compatible"
          onClick={() => {
            setUserPickedTab(true);
            setProviderTab("compatible");
          }}
          className={`flex items-center justify-center gap-1.5 rounded-lg border px-2.5 py-2 text-xs font-medium transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed ${
            providerTab === "compatible"
              ? "border-primary bg-primary/10 text-foreground"
              : "border-border bg-muted/30 text-muted-foreground hover:text-foreground"
          }`}
        >
          <KeyRound className="h-3.5 w-3.5 shrink-0" />
          <span className="truncate">OpenAI-Compatible</span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={providerTab === "oauth"}
          data-testid="onboarding-tab-oauth"
          onClick={() => {
            setUserPickedTab(true);
            setProviderTab("oauth");
          }}
          className={`flex items-center justify-center gap-1.5 rounded-lg border px-2.5 py-2 text-xs font-medium transition-colors cursor-pointer ${
            providerTab === "oauth"
              ? "border-primary bg-primary/10 text-foreground"
              : "border-border bg-muted/30 text-muted-foreground hover:text-foreground"
          }`}
        >
          <ShieldCheck className="h-3.5 w-3.5 shrink-0" />
          <span className="truncate">OpenAI OAuth</span>
        </button>
      </div>

      {providerTab === "existing" && showExistingTab ? (
        <form
          onSubmit={handleSaveExistingTitleModel}
          noValidate
          className="space-y-3.5"
          data-testid="onboarding-existing-provider-form"
        >
          <div className="rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-200 space-y-1">
            <p className="font-medium">Select a model to generate thread titles</p>
            <p className="text-muted-foreground">
              Your workspace already has an LLM provider configured. Choose which model should be
              used to automatically generate titles for new chat threads to complete onboarding.
            </p>
          </div>

          <div className="space-y-1">
            <label
              className="text-xs font-medium text-muted-foreground"
              htmlFor="onboarding-existing-provider"
            >
              LLM Provider *
            </label>
            <Select
              id="onboarding-existing-provider"
              data-testid="onboarding-existing-provider-select"
              value={existingProviderId}
              onChange={(e) => {
                setExistingProviderId(e.target.value);
                setExistingTitleModel("");
              }}
              required
            >
              {usableProviders.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} ({p.kind === "openai_oauth" ? "OpenAI OAuth" : "OpenAI-Compatible"})
                </option>
              ))}
            </Select>
          </div>

          <ModelSelectorField
            id="onboarding-existing-title-model"
            label="Thread Title Generation Model"
            helperText="Required. Used to automatically generate concise titles for new chat threads."
            value={existingTitleModel}
            onChange={setExistingTitleModel}
            placeholder="Search or enter a model ID (e.g. gpt-4o-mini)"
            selectPlaceholder="Search or select a model for thread titles..."
            required
            autoSelectFirst={false}
            onDiscover={handleDiscoverExisting}
            discoverDisabled={!existingProviderId}
            autoDiscoverKey={existingProviderId || null}
            resetKey={existingProviderId}
            actionSlot={
              selectedExistingProvider?.default_model &&
              existingTitleModel.trim() !== selectedExistingProvider.default_model ? (
                <button
                  type="button"
                  className="text-[11px] text-primary hover:underline cursor-pointer"
                  data-testid="use-default-for-title-btn"
                  onClick={() => setExistingTitleModel(selectedExistingProvider.default_model ?? "")}
                >
                  Use default ({selectedExistingProvider.default_model})
                </button>
              ) : null
            }
            inputTestId="onboarding-title-model-combobox"
            discoverButtonTestId="discover-title-models-btn"
          />

          {existingError ? (
            <p className="text-xs text-destructive" role="alert" data-testid="onboarding-form-error">
              {existingError}
            </p>
          ) : null}

          <Button
            type="submit"
            className="w-full"
            disabled={existingSaving}
            data-testid="onboarding-complete-btn"
          >
            {existingSaving ? (
              <>
                <Loader2 className="h-4 w-4 animate-spin" />
                Saving Model...
              </>
            ) : (
              <>
                Save Model &amp; Enter Workspace
                <ArrowRight className="h-4 w-4" />
              </>
            )}
          </Button>
        </form>
      ) : providerTab === "compatible" ? (
        <form
          onSubmit={handleSaveCompatible}
          noValidate
          className="space-y-3.5"
          data-testid="onboarding-compatible-form"
        >
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-[11px] text-muted-foreground mr-1">Presets:</span>
            {COMPATIBLE_PRESETS.map((preset) => (
              <Button
                key={preset.label}
                type="button"
                size="sm"
                variant="outline"
                className="h-6 px-2 text-[11px]"
                onClick={() => {
                  setCompatName(preset.name);
                  setCompatBaseUrl(preset.baseUrl);
                  setCompatApiMode(preset.apiMode);
                  setCompatProbeResult(null);
                  setCreatedCompatProviderId(null);
                }}
              >
                {preset.label}
              </Button>
            ))}
          </div>

          <div className="space-y-1">
            <label
              className="text-xs font-medium text-muted-foreground"
              htmlFor="onboarding-provider-name"
            >
              Provider Name *
            </label>
            <Input
              id="onboarding-provider-name"
              data-testid="onboarding-provider-name"
              placeholder="OpenAI / OpenRouter / Local Ollama"
              value={compatName}
              onChange={(e) => setCompatName(e.target.value)}
              required
            />
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-5 gap-2.5">
            <div className="sm:col-span-3 space-y-1">
              <label
                className="text-xs font-medium text-muted-foreground"
                htmlFor="onboarding-base-url"
              >
                Base URL *
              </label>
              <Input
                id="onboarding-base-url"
                data-testid="onboarding-base-url"
                placeholder="https://api.openai.com/v1"
                value={compatBaseUrl}
                onChange={(e) => {
                  setCompatBaseUrl(e.target.value);
                  setCreatedCompatProviderId(null);
                }}
                required
              />
            </div>
            <div className="sm:col-span-2 space-y-1">
              <label
                className="text-xs font-medium text-muted-foreground"
                htmlFor="onboarding-api-mode"
              >
                API Mode
              </label>
              <Select
                id="onboarding-api-mode"
                data-testid="onboarding-api-mode"
                value={compatApiMode}
                onChange={(e) => setCompatApiMode(e.target.value as OpenAiApiMode)}
              >
                <option value="chat">Chat Completions</option>
                <option value="responses">Responses API</option>
              </Select>
            </div>
          </div>

          <div className="space-y-1">
            <label
              className="text-xs font-medium text-muted-foreground"
              htmlFor="onboarding-api-key"
            >
              API Key (optional for local Ollama / vLLM)
            </label>
            <Input
              id="onboarding-api-key"
              data-testid="onboarding-api-key"
              type="password"
              placeholder="sk-... (encrypted at rest)"
              value={compatApiKey}
              onChange={(e) => setCompatApiKey(e.target.value)}
            />
          </div>

          <div className="space-y-1.5">
            <button
              type="button"
              className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground cursor-pointer"
              onClick={() => setHeadersExpanded((prev) => !prev)}
            >
              {headersExpanded ? (
                <ChevronDown className="h-3.5 w-3.5" />
              ) : (
                <ChevronRight className="h-3.5 w-3.5" />
              )}
              <span>Custom HTTP Headers (optional)</span>
            </button>
            {headersExpanded ? (
              <div className="space-y-1.5 rounded-md border bg-muted/20 p-2.5">
                {headerRows.map((row) => (
                  <div key={row.id} className="flex items-center gap-1.5">
                    <Input
                      className="h-8 text-xs font-mono flex-1 min-w-0"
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
                      className="h-8 text-xs font-mono flex-1 min-w-0"
                      placeholder="Value"
                      value={row.value}
                      onChange={(e) =>
                        setHeaderRows((prev) =>
                          prev.map((r) => (r.id === row.id ? { ...r, value: e.target.value } : r)),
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
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 text-xs"
                  onClick={() =>
                    setHeaderRows((prev) => [
                      ...prev,
                      { id: Math.random().toString(36).slice(2), key: "", value: "" },
                    ])
                  }
                >
                  <Plus className="h-3 w-3 mr-1" />
                  Add Header
                </Button>
              </div>
            ) : null}
          </div>

          <ModelSelectorField
            id="onboarding-compatible-model"
            label="Default Model"
            value={compatModel}
            onChange={setCompatModel}
            placeholder="Click Discover Models or enter a model ID (e.g. gpt-4o)"
            selectPlaceholder="Search or select a default model..."
            required
            onDiscover={handleDiscoverCompatible}
            onProbeResult={setCompatProbeResult}
            onLoadingChange={setCompatDiscovering}
            discoverDisabled={!compatBaseUrl.trim()}
            resetKey={compatBaseUrl.trim()}
            inputTestId="onboarding-model-combobox"
            discoverButtonTestId="discover-models-btn"
          />

          <div className="rounded-lg border bg-muted/20 p-3 space-y-1.5">
            <ModelSelectorField
              id="onboarding-compatible-title-model"
              label="Thread Title Generation Model"
              helperText="Required. Used to automatically generate concise titles for new chat threads (a fast, lightweight model works best)."
              value={compatTitleModel}
              onChange={setCompatTitleModel}
              placeholder="Search or enter a model ID (e.g. gpt-4o-mini)"
              selectPlaceholder="Search or select a model for thread titles..."
              required
              autoSelectFirst={false}
              onDiscover={handleDiscoverCompatible}
              externalProbeResult={compatProbeResult}
              onProbeResult={setCompatProbeResult}
              externalLoading={compatDiscovering}
              hideDiscoverButton={Boolean(
                compatProbeResult?.ok && compatProbeResult.models.length > 0,
              )}
              hideStatusBanner={Boolean(compatProbeResult)}
              discoverDisabled={!compatBaseUrl.trim()}
              resetKey={compatBaseUrl.trim()}
              actionSlot={
                compatModel.trim() && compatTitleModel.trim() !== compatModel.trim() ? (
                  <button
                    type="button"
                    className="text-[11px] text-primary hover:underline cursor-pointer"
                    data-testid="use-default-for-title-btn"
                    onClick={() => setCompatTitleModel(compatModel.trim())}
                  >
                    Use default ({compatModel.trim()})
                  </button>
                ) : null
              }
              inputTestId="onboarding-title-model-combobox"
              discoverButtonTestId="discover-title-models-btn"
            />
          </div>

          {compatError ? (
            <p className="text-xs text-destructive" role="alert" data-testid="onboarding-form-error">
              {compatError}
            </p>
          ) : null}

          <Button
            type="submit"
            className="w-full"
            disabled={compatSaving}
            data-testid="onboarding-complete-btn"
          >
            {compatSaving ? (
              <>
                <Loader2 className="h-4 w-4 animate-spin" />
                Saving Provider...
              </>
            ) : (
              <>
                Save Provider &amp; Enter Workspace
                <ArrowRight className="h-4 w-4" />
              </>
            )}
          </Button>
        </form>
      ) : (
        <div className="space-y-3.5" data-testid="onboarding-oauth-panel">
          {oauthError ? (
            <p
              className="text-xs text-destructive rounded-md border border-destructive/30 bg-destructive/10 p-2.5"
              role="alert"
              data-testid="onboarding-form-error"
            >
              {oauthError}
            </p>
          ) : null}

          {oauthStatus === "idle" ? (
            <div className="space-y-3.5">
              <p className="text-xs text-muted-foreground">
                Sign in with your ChatGPT Plus / Pro / Team / Enterprise subscription via OAuth 2.0
                Device Code — works seamlessly on remote and headless servers. Once connected, you
                can discover and select your default model and thread title generation model.
              </p>
              <div className="space-y-1">
                <label
                  className="text-xs font-medium text-muted-foreground"
                  htmlFor="onboarding-oauth-name"
                >
                  Provider Name
                </label>
                <Input
                  id="onboarding-oauth-name"
                  data-testid="onboarding-oauth-name"
                  value={oauthName}
                  onChange={(e) => setOauthName(e.target.value)}
                  placeholder="OpenAI ChatGPT"
                />
              </div>
              <Button
                type="button"
                className="w-full"
                disabled={oauthStarting}
                onClick={() => void startOAuthDeviceFlow()}
                data-testid="onboarding-oauth-start-btn"
              >
                {oauthStarting ? (
                  <>
                    <Loader2 className="h-4 w-4 animate-spin" />
                    Generating Device Code...
                  </>
                ) : (
                  <>
                    <ShieldCheck className="h-4 w-4" />
                    Sign in with OpenAI (Device Code)
                  </>
                )}
              </Button>
            </div>
          ) : oauthStatus === "pending" && oauthSession ? (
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
                    {oauthSession.user_code}
                  </code>
                  <Button
                    type="button"
                    size="icon"
                    variant="outline"
                    onClick={handleCopyCode}
                    aria-label="Copy device code"
                  >
                    {copiedCode ? (
                      <Check className="h-4 w-4 text-emerald-500" />
                    ) : (
                      <Copy className="h-4 w-4" />
                    )}
                  </Button>
                </div>
                <a
                  href={oauthSession.verification_uri}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex items-center gap-1.5 text-xs font-medium text-primary hover:underline break-all"
                  data-testid="oauth-verify-link"
                >
                  {oauthSession.verification_uri}
                  <ExternalLink className="h-3.5 w-3.5 shrink-0" />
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
              <Button
                type="button"
                variant="outline"
                className="w-full"
                onClick={() => {
                  setOauthSession(null);
                  setOauthStatus("idle");
                }}
              >
                Cancel
              </Button>
            </div>
          ) : oauthStatus === "connected" && connectedProvider ? (
            <form
              onSubmit={handleFinishOAuth}
              noValidate
              className="space-y-3.5"
              data-testid="onboarding-oauth-connected-form"
            >
              <div className="rounded-lg border border-emerald-500/30 bg-emerald-500/10 p-3 space-y-1">
                <div className="flex items-center gap-2 text-xs font-medium text-emerald-700 dark:text-emerald-300">
                  <CheckCircle2 className="h-4 w-4 shrink-0" />
                  <span>OpenAI Subscription Connected</span>
                </div>
                <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                  {connectedProvider.oauth_email ? (
                    <span>{connectedProvider.oauth_email}</span>
                  ) : null}
                  {connectedProvider.oauth_plan_type ? (
                    <Badge variant="outline" className="text-[10px]">
                      {connectedProvider.oauth_plan_type}
                    </Badge>
                  ) : null}
                </div>
              </div>

              <ModelSelectorField
                id="onboarding-oauth-model"
                label="Default Model"
                value={oauthModel}
                onChange={setOauthModel}
                placeholder="gpt-5.4"
                selectPlaceholder="Search or select a default model..."
                required
                onDiscover={handleDiscoverOAuth}
                onProbeResult={setOauthProbeResult}
                onLoadingChange={setOauthDiscovering}
                preferredDefault={connectedProvider.default_model}
                autoDiscoverKey={connectedProvider.id}
                inputTestId="onboarding-model-combobox"
                discoverButtonTestId="discover-models-btn"
              />

              <div className="rounded-lg border bg-muted/20 p-3 space-y-1.5">
                <ModelSelectorField
                  id="onboarding-oauth-title-model"
                  label="Thread Title Generation Model"
                  helperText="Required. Used to automatically generate concise titles for new chat threads."
                  value={oauthTitleModel}
                  onChange={setOauthTitleModel}
                  placeholder="Search or enter a model ID (e.g. gpt-5.4-mini)"
                  selectPlaceholder="Search or select a model for thread titles..."
                  required
                  autoSelectFirst={false}
                  onDiscover={handleDiscoverOAuth}
                  externalProbeResult={oauthProbeResult}
                  onProbeResult={setOauthProbeResult}
                  externalLoading={oauthDiscovering}
                  hideDiscoverButton={Boolean(
                    oauthProbeResult?.ok && oauthProbeResult.models.length > 0,
                  )}
                  hideStatusBanner={Boolean(oauthProbeResult)}
                  actionSlot={
                    oauthModel.trim() && oauthTitleModel.trim() !== oauthModel.trim() ? (
                      <button
                        type="button"
                        className="text-[11px] text-primary hover:underline cursor-pointer"
                        data-testid="oauth-use-default-for-title-btn"
                        onClick={() => setOauthTitleModel(oauthModel.trim())}
                      >
                        Use default ({oauthModel.trim()})
                      </button>
                    ) : null
                  }
                  inputTestId="onboarding-title-model-combobox"
                  discoverButtonTestId="discover-title-models-btn"
                />
              </div>

              <Button
                type="submit"
                className="w-full"
                disabled={oauthSaving}
                data-testid="onboarding-complete-btn"
              >
                {oauthSaving ? (
                  <>
                    <Loader2 className="h-4 w-4 animate-spin" />
                    Saving Models...
                  </>
                ) : (
                  <>
                    Save Models &amp; Enter Workspace
                    <ArrowRight className="h-4 w-4" />
                  </>
                )}
              </Button>
            </form>
          ) : (
            <div className="space-y-3 text-center py-2">
              <AlertTriangle className="h-7 w-7 text-amber-500 mx-auto" />
              <p className="text-sm font-medium">
                {oauthStatus === "expired"
                  ? "Device code session expired"
                  : "Device sign-in could not complete"}
              </p>
              <Button type="button" onClick={() => void startOAuthDeviceFlow()}>
                Try Again
              </Button>
            </div>
          )}
        </div>
      )}

      <div className="flex items-center justify-between gap-2 border-t pt-3 text-xs text-muted-foreground">
        <span className="truncate">
          Signed in as <span className="font-medium text-foreground">{auth.user?.email}</span>
        </span>
        <button
          type="button"
          className="inline-flex items-center gap-1 text-muted-foreground hover:text-foreground cursor-pointer shrink-0"
          data-testid="onboarding-logout-btn"
          onClick={() => void handleSignOut()}
        >
          <LogOut className="h-3 w-3" />
          Sign out
        </button>
      </div>
    </div>
  );
}
