import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Cpu,
  Download,
  Loader2,
  PlugZap,
  Shield,
  Trash2,
  XCircle,
} from "lucide-react";
import {
  api,
  type BotResponse,
  type HarnessAvailability,
  type OpenAiApiMode,
  extractErrorMessage,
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
import {
  buildRigHarnessConfig,
  hydrateRigFormState,
} from "@/lib/harnessConfig";
import { ModelCombobox } from "@/components/ModelCombobox";

const DEFAULT_PROMPT_WITH_COMPUTER =
  "You are a capable autonomous assistant with a dedicated Linux Computer.";
const DEFAULT_PROMPT_WITHOUT_COMPUTER = "You are a capable autonomous assistant.";

const IDLE_TIMEOUT_PRESETS: Array<{ value: string; label: string }> = [
  { value: "300", label: "5 minutes" },
  { value: "900", label: "15 minutes" },
  { value: "1800", label: "30 minutes" },
  { value: "3600", label: "1 hour" },
  { value: "0", label: "Never (keep running)" },
];

function formatIdleTimeoutLabel(secs: number): string {
  if (secs === 0) return "disabled";
  if (secs < 60) return `${secs}s`;
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins} min`;
  const hrs = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem > 0 ? `${hrs}h ${rem}m` : `${hrs} hr`;
}

import type { SystemSettingsTab } from "@/pages/SystemSettingsPage";

interface BotFormDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editingBot?: BotResponse | null;
  emulatorMode?: boolean;
  isOwner?: boolean;
  onSaved?: (bot: BotResponse) => void;
  onDeleteBot?: (bot: BotResponse) => void;
  onOpenSystemSettings?: (tab?: SystemSettingsTab) => void;
}

export function BotFormDialog({
  open,
  onOpenChange,
  editingBot,
  emulatorMode,
  isOwner = true,
  onSaved,
  onDeleteBot,
  onOpenSystemSettings,
}: BotFormDialogProps) {
  const qc = useQueryClient();
  const [name, setName] = useState("");
  const [slug, setSlug] = useState("");
  const [description, setDescription] = useState("");
  const [systemPrompt, setSystemPrompt] = useState("");
  const [harnessModel, setHarnessModel] = useState("");
  const [sandboxProvider, setSandboxProvider] = useState(
    emulatorMode ? "emulator_cua" : "none",
  );
  const [sandboxIdleTimeout, setSandboxIdleTimeout] = useState("");
  const [managesEnvironment, setManagesEnvironment] = useState(false);
  const [selectedIntIds, setSelectedIntIds] = useState<string[]>([]);
  const [selectedSkillIds, setSelectedSkillIds] = useState<string[]>([]);

  // Rig runtime & provider configuration state
  const [providerId, setProviderId] = useState("");
  const [apiMode, setApiMode] = useState<"" | OpenAiApiMode>("");
  const [temperature, setTemperature] = useState("");
  const [maxTokens, setMaxTokens] = useState("");
  const [reasoningEffort, setReasoningEffort] = useState("");
  const [maxTurns, setMaxTurns] = useState("");
  const [rigConfigExpanded, setRigConfigExpanded] = useState(false);

  // On-demand Rig runtime probe state
  const [probing, setProbing] = useState(false);
  const [probeResult, setProbeResult] = useState<HarnessAvailability | null>(null);
  const [probeError, setProbeError] = useState<string | null>(null);

  // On-demand Cua image pull trigger state
  const [triggeringPull, setTriggeringPull] = useState(false);
  const [pullTriggerError, setPullTriggerError] = useState<string | null>(null);

  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const initializedKeyRef = useRef<string | null>(null);
  const userTouchedDefaultsRef = useRef(false);
  const userEditedModelRef = useRef(false);
  const lastDiscoveryTargetRef = useRef<string | null>(null);

  const providersQuery = useQuery({
    queryKey: ["providers"],
    enabled: open,
    queryFn: async () => {
      const { data } = await api.GET("/api/providers");
      return data ?? [];
    },
  });

  const sandboxesQuery = useQuery({
    queryKey: ["system", "sandboxes"],
    enabled: open,
    refetchInterval: (query) => (query.state.data?.pull_in_progress ? 1500 : false),
    queryFn: async () => {
      const { data } = await api.GET("/api/system/sandboxes");
      return data ?? null;
    },
  });

  const integrationsQuery = useQuery({
    queryKey: ["integrations"],
    enabled: open,
    queryFn: async () => {
      const { data } = await api.GET("/api/integrations");
      return data ?? [];
    },
  });

  const botIntegrationsQuery = useQuery({
    queryKey: ["bots", editingBot?.id, "integrations"],
    enabled: open && Boolean(editingBot?.id),
    queryFn: async ({ signal }) => {
      const { data } = await api.GET("/api/bots/{id}/integrations", {
        params: { path: { id: editingBot!.id } },
        signal,
      });
      return data ?? [];
    },
  });

  const skillsQuery = useQuery({
    queryKey: ["skills"],
    enabled: open,
    queryFn: async () => {
      const { data } = await api.GET("/api/skills");
      return data ?? [];
    },
  });

  const botSkillsQuery = useQuery({
    queryKey: ["bots", editingBot?.id, "skills"],
    enabled: open && Boolean(editingBot?.id),
    queryFn: async () => {
      const { data } = await api.GET("/api/bots/{id}/skills", {
        params: { path: { id: editingBot!.id } },
      });
      return data ?? [];
    },
  });

  useEffect(() => {
    if (!open) {
      initializedKeyRef.current = null;
      userTouchedDefaultsRef.current = false;
      userEditedModelRef.current = false;
      lastDiscoveryTargetRef.current = null;
      return;
    }
    const initKey = editingBot ? `edit:${editingBot.id}` : "new";
    if (initializedKeyRef.current === initKey) {
      // If health query resolves after the dialog opens and the user hasn't picked a
      // sandbox yet, apply emulator defaults without wiping any typed fields.
      if (!editingBot && emulatorMode && !userTouchedDefaultsRef.current) {
        setSandboxProvider("emulator_cua");
        setSystemPrompt((prev) =>
          prev === DEFAULT_PROMPT_WITHOUT_COMPUTER || prev === ""
            ? DEFAULT_PROMPT_WITH_COMPUTER
            : prev,
        );
      }
      return;
    }
    initializedKeyRef.current = initKey;
    userTouchedDefaultsRef.current = false;
    userEditedModelRef.current = Boolean(editingBot?.harness_model?.trim());
    lastDiscoveryTargetRef.current = null;

    if (editingBot) {
      setName(editingBot.name);
      setSlug(editingBot.slug);
      setDescription(editingBot.description);
      setSystemPrompt(editingBot.system_prompt);
      setHarnessModel(editingBot.harness_model ?? "");
      setSandboxProvider(editingBot.sandbox_provider);
      const rawIdle =
        editingBot.sandbox_config &&
        typeof editingBot.sandbox_config === "object" &&
        !Array.isArray(editingBot.sandbox_config)
          ? (editingBot.sandbox_config as Record<string, unknown>).idle_timeout_secs
          : undefined;
      setSandboxIdleTimeout(typeof rawIdle === "number" ? String(rawIdle) : "");
      setManagesEnvironment(Boolean(editingBot.manages_environment));
      const hydrated = hydrateRigFormState(editingBot.harness_config);
      setProviderId(hydrated.providerId);
      setApiMode(hydrated.apiMode);
      setTemperature(hydrated.temperature);
      setMaxTokens(hydrated.maxTokens);
      setReasoningEffort(hydrated.reasoningEffort);
      setMaxTurns(hydrated.maxTurns);
      setRigConfigExpanded(hydrated.advancedExpanded);
    } else {
      setName("");
      setSlug("");
      setDescription("");
      setSystemPrompt(
        emulatorMode ? DEFAULT_PROMPT_WITH_COMPUTER : DEFAULT_PROMPT_WITHOUT_COMPUTER,
      );
      setHarnessModel("");
      setSandboxProvider(emulatorMode ? "emulator_cua" : "none");
      setSandboxIdleTimeout("");
      setManagesEnvironment(false);
      setSelectedIntIds([]);
      setSelectedSkillIds([]);
      setProviderId("");
      setApiMode("");
      setTemperature("");
      setMaxTokens("");
      setReasoningEffort("");
      setMaxTurns("");
      setRigConfigExpanded(false);
    }
    setProbeResult(null);
    setProbeError(null);
    setPullTriggerError(null);
    setError(null);
  }, [open, editingBot, emulatorMode]);

  async function handlePullCuaImage() {
    setTriggeringPull(true);
    setPullTriggerError(null);
    try {
      const { data, error: apiErr } = await api.POST("/api/system/sandboxes/pull");
      if (apiErr || !data) {
        setPullTriggerError(await extractErrorMessage(apiErr, "Failed to start Cua image pull"));
      } else {
        qc.setQueryData(["system", "sandboxes"], data);
      }
    } finally {
      setTriggeringPull(false);
    }
  }

  useEffect(() => {
    if (editingBot && botIntegrationsQuery.data) {
      setSelectedIntIds(botIntegrationsQuery.data.map((i) => i.id));
    }
  }, [editingBot, botIntegrationsQuery.data]);

  useEffect(() => {
    if (editingBot && botSkillsQuery.data) {
      setSelectedSkillIds(botSkillsQuery.data.map((s) => s.id));
    }
  }, [editingBot, botSkillsQuery.data]);

  function clearProbe() {
    setProbeResult(null);
    setProbeError(null);
  }

  function handleSandboxProviderChange(next: string) {
    userTouchedDefaultsRef.current = true;
    setSandboxProvider(next);
    if (!editingBot) {
      setSystemPrompt((prev) => {
        if (next === "none" && prev === DEFAULT_PROMPT_WITH_COMPUTER) {
          return DEFAULT_PROMPT_WITHOUT_COMPUTER;
        }
        if (next !== "none" && prev === DEFAULT_PROMPT_WITHOUT_COMPUTER) {
          return DEFAULT_PROMPT_WITH_COMPUTER;
        }
        return prev;
      });
    }
  }

  function toggleInt(id: string) {
    setSelectedIntIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  }

  function toggleSkill(id: string) {
    setSelectedSkillIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  }

  async function handleTestConnection() {
    setProbing(true);
    setProbeResult(null);
    setProbeError(null);
    try {
      const { data, error: apiErr } = await api.POST("/api/system/harnesses/probe", {
        body: {
          provider_id: providerId.trim() || null,
          model: harnessModel.trim() || null,
        },
      });
      if (apiErr || !data) {
        setProbeError(await extractErrorMessage(apiErr, "Rig runtime probe failed"));
        return;
      }
      setProbeResult(data);
    } finally {
      setProbing(false);
    }
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);

    const trimmedModel = harnessModel.trim();
    if (!trimmedModel) {
      setError("Model is required. Select a discovered model or enter a model ID.");
      return;
    }

    const harnessConfig = buildRigHarnessConfig(
      {
        providerId,
        apiMode,
        temperature,
        maxTokens,
        reasoningEffort,
        maxTurns,
        advancedExpanded: rigConfigExpanded,
      },
      !isOAuthProvider,
    );

    const baseSandboxConfig: Record<string, unknown> =
      editingBot?.sandbox_config &&
      typeof editingBot.sandbox_config === "object" &&
      !Array.isArray(editingBot.sandbox_config)
        ? { ...(editingBot.sandbox_config as Record<string, unknown>) }
        : {};
    if (sandboxProvider !== "none" && sandboxIdleTimeout !== "") {
      const parsed = Number.parseInt(sandboxIdleTimeout, 10);
      if (Number.isFinite(parsed) && parsed >= 0) {
        baseSandboxConfig.idle_timeout_secs = parsed;
      }
    } else {
      delete baseSandboxConfig.idle_timeout_secs;
    }

    setSaving(true);
    try {
      let saved: BotResponse | undefined;
      if (editingBot) {
        const submitHarnessType =
          editingBot.harness_type === "emulator" ? undefined : "rig";
        const { data, error: apiErr } = await api.PATCH("/api/bots/{id}", {
          params: { path: { id: editingBot.id } },
          body: {
            name,
            slug: slug.trim() || undefined,
            description,
            system_prompt: systemPrompt,
            harness_type: submitHarnessType,
            harness_model: trimmedModel,
            harness_config: harnessConfig,
            sandbox_provider: sandboxProvider,
            sandbox_config: baseSandboxConfig,
            ...(isOwner ? { manages_environment: managesEnvironment } : {}),
          },
        });
        if (apiErr || !data) {
          setError(await extractErrorMessage(apiErr, "Failed to update bot"));
          return;
        }
        saved = data;
      } else {
        const { data, error: apiErr } = await api.POST("/api/bots", {
          body: {
            name,
            slug: slug.trim() || undefined,
            description,
            system_prompt: systemPrompt,
            harness_model: trimmedModel,
            harness_config: harnessConfig,
            sandbox_provider: sandboxProvider,
            sandbox_config: baseSandboxConfig,
            manages_environment: isOwner ? managesEnvironment : false,
          },
        });
        if (apiErr || !data) {
          setError(await extractErrorMessage(apiErr, "Failed to create bot"));
          return;
        }
        saved = data;
      }

      if (saved && (integrationsQuery.data?.length ?? 0) > 0) {
        await api.PUT("/api/bots/{id}/integrations", {
          params: { path: { id: saved.id } },
          body: { integration_ids: selectedIntIds },
        });
      }

      if (saved && (skillsQuery.data?.length ?? 0) > 0) {
        await api.PUT("/api/bots/{id}/skills", {
          params: { path: { id: saved.id } },
          body: { skill_ids: selectedSkillIds },
        });
        await qc.invalidateQueries({ queryKey: ["bots", saved.id, "skills"] });
        await qc.invalidateQueries({ queryKey: ["skills"] });
      }

      void qc.invalidateQueries({ queryKey: ["teams"] });
      await qc.invalidateQueries({ queryKey: ["bots"] });
      onOpenChange(false);
      if (saved && onSaved) {
        onSaved(saved);
      }
    } finally {
      setSaving(false);
    }
  }

  const providers = providersQuery.data ?? [];
  const enabledProviders = providers.filter((p) => p.enabled);
  const defaultProvider =
    enabledProviders.find((p) => p.is_default) ?? enabledProviders[0];
  const effectiveProvider = providerId
    ? providers.find((p) => p.id === providerId)
    : defaultProvider;
  const isOAuthProvider = effectiveProvider?.kind === "openai_oauth";

  const discoveryTargetKey = effectiveProvider?.id
    ? `provider:${effectiveProvider.id}`
    : "workspace-default";

  const modelsDiscoveryQuery = useQuery({
    queryKey: ["providers", "discover-models", discoveryTargetKey],
    enabled: open && providersQuery.isFetched,
    staleTime: 60_000,
    retry: false,
    queryFn: async () => {
      const body = effectiveProvider?.id
        ? { provider_id: effectiveProvider.id }
        : { use_default: true };
      const { data, error: apiErr } = await api.POST("/api/providers/discover-models", {
        body,
      });
      if (apiErr || !data) {
        throw new Error(await extractErrorMessage(apiErr, "Failed to discover models"));
      }
      return data;
    },
  });

  const discoveredModels = modelsDiscoveryQuery.data?.ok
    ? modelsDiscoveryQuery.data.models
    : [];

  useEffect(() => {
    if (!open || !providersQuery.isFetched) return;
    if (userEditedModelRef.current) return;
    if (modelsDiscoveryQuery.isFetching) return;

    const current = harnessModel.trim();

    if (discoveredModels.length > 0) {
      lastDiscoveryTargetRef.current = discoveryTargetKey;
      if (!current || !discoveredModels.includes(current)) {
        const nextModel = discoveredModels[0];
        if (nextModel) {
          setHarnessModel(nextModel);
        }
      }
      return;
    }

    if (lastDiscoveryTargetRef.current !== discoveryTargetKey) {
      lastDiscoveryTargetRef.current = discoveryTargetKey;
    }
  }, [
    open,
    providerId,
    providersQuery.isFetched,
    modelsDiscoveryQuery.isFetching,
    discoveryTargetKey,
    discoveredModels,
    harnessModel,
  ]);

  const showEmulatorSandbox =
    Boolean(emulatorMode) ||
    Boolean(sandboxesQuery.data?.emulator_available) ||
    editingBot?.sandbox_provider === "emulator_cua" ||
    sandboxProvider === "emulator_cua";

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-xl">
        <DialogHeader>
          <DialogTitle>{editingBot ? `Edit ${editingBot.name}` : "Create New Bot"}</DialogTitle>
          <DialogDescription>
            Configure persona, embedded Rig LLM runtime, optional sandbox Computer, and attached integrations.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={handleSubmit} className="space-y-3" data-testid="bot-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <div className="space-y-1">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-name">
                Bot Name
              </label>
              <Input
                id="bot-name"
                placeholder="e.g. Ops Assistant"
                value={name}
                onChange={(e) => setName(e.target.value)}
                required
              />
            </div>
            <div className="space-y-1">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-slug">
                Mention Handle (@)
              </label>
              <div className="relative">
                <span className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-xs text-muted-foreground font-mono">
                  @
                </span>
                <Input
                  id="bot-slug"
                  placeholder="auto-generated"
                  className="pl-6 font-mono text-xs"
                  value={slug}
                  onChange={(e) => setSlug(e.target.value.replace(/^@+/, ""))}
                  data-testid="bot-handle-input"
                />
              </div>
            </div>
          </div>
          <div className="space-y-1">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-desc">
              Description
            </label>
            <Input
              id="bot-desc"
              placeholder="What does this bot specialize in?"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
          </div>
          <div className="space-y-1">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-prompt">
              System Prompt
            </label>
            <Textarea
              id="bot-prompt"
              rows={3}
              value={systemPrompt}
              onChange={(e) => setSystemPrompt(e.target.value)}
            />
          </div>
          <div
            className="rounded-lg border bg-muted/20 p-3 space-y-3"
            data-testid="rig-config-section"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <Cpu className="h-3.5 w-3.5 text-muted-foreground" />
                <span className="text-xs font-medium">LLM Provider &amp; Runtime</span>
              </div>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                disabled={probing}
                onClick={() => void handleTestConnection()}
                data-testid="rig-test-connection-btn"
              >
                {probing ? (
                  <Loader2 className="h-3.5 w-3.5 mr-1 animate-spin" />
                ) : (
                  <PlugZap className="h-3.5 w-3.5 mr-1" />
                )}
                {probing ? "Testing..." : "Test Connection"}
              </Button>
            </div>

            <div className="space-y-1.5">
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <label className="text-[11px] font-medium text-muted-foreground" htmlFor="bot-provider">
                    Provider
                  </label>
                  <Select
                    id="bot-provider"
                    data-testid="bot-provider-select"
                    value={providerId}
                    onChange={(e) => {
                      setProviderId(e.target.value);
                      userEditedModelRef.current = false;
                      lastDiscoveryTargetRef.current = null;
                      clearProbe();
                    }}
                  >
                    <option value="">
                      Workspace Default
                      {defaultProvider ? ` (${defaultProvider.name})` : ""}
                    </option>
                    {enabledProviders.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.name} ({p.kind === "openai_oauth" ? "OpenAI OAuth" : `OpenAI-Compatible · ${p.api_mode ?? "chat"}`})
                        {p.is_default ? " ★" : ""}
                      </option>
                    ))}
                  </Select>
                </div>
                <ModelCombobox
                  id="bot-model"
                  value={harnessModel}
                  onChange={(next) => {
                    setHarnessModel(next);
                    if (error) setError(null);
                  }}
                  onUserEdit={() => {
                    userEditedModelRef.current = true;
                  }}
                  models={discoveredModels}
                  loading={modelsDiscoveryQuery.isFetching}
                  required
                  placeholder="Search or enter model ID..."
                  onRefresh={() => {
                    void modelsDiscoveryQuery.refetch();
                  }}
                  refreshDisabled={!providersQuery.isFetched}
                  discoverError={
                    modelsDiscoveryQuery.isError
                      ? modelsDiscoveryQuery.error instanceof Error
                        ? modelsDiscoveryQuery.error.message
                        : "Failed to discover models"
                      : null
                  }
                  discoverOk={
                    effectiveProvider ? (modelsDiscoveryQuery.data?.ok ?? null) : null
                  }
                  discoverMessage={
                    effectiveProvider ? (modelsDiscoveryQuery.data?.message ?? null) : null
                  }
                />
              </div>
              {providers.length === 0 ? (
                <p className="text-[11px] text-muted-foreground flex flex-wrap items-center gap-1.5">
                  <span>No workspace providers saved yet (falls back to KBOTS_LLM_* env if set).</span>
                  {onOpenSystemSettings ? (
                    <button
                      type="button"
                      className="text-primary underline font-medium"
                      onClick={() => {
                        onOpenChange(false);
                        onOpenSystemSettings("providers");
                      }}
                    >
                      Configure in System Settings
                    </button>
                  ) : null}
                </p>
              ) : null}
            </div>

              {probeResult ? (
                <div
                  className={`rounded-md border p-2 text-xs space-y-1 ${
                    probeResult.available
                      ? "border-emerald-500/40 bg-emerald-500/10"
                      : "border-destructive/40 bg-destructive/10"
                  }`}
                  data-testid="rig-probe-result"
                >
                  <div className="flex items-start gap-2">
                    {probeResult.available ? (
                      <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-600 dark:text-emerald-400 mt-0.5" />
                    ) : (
                      <XCircle className="h-3.5 w-3.5 shrink-0 text-destructive mt-0.5" />
                    )}
                    <p className="min-w-0 break-words">
                      {probeResult.message ?? (probeResult.available ? "Ready" : "Unavailable")}
                    </p>
                  </div>
                </div>
              ) : null}

              {probeError ? (
                <p className="text-xs text-destructive rounded-md border border-destructive/30 bg-destructive/10 p-2">
                  {probeError}
                </p>
              ) : null}

              <div className="border-t pt-2">
                <button
                  type="button"
                  className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground transition-colors w-full py-1"
                  data-testid="rig-advanced-toggle"
                  onClick={() => setRigConfigExpanded((v) => !v)}
                >
                  {rigConfigExpanded ? (
                    <ChevronDown className="h-3.5 w-3.5" />
                  ) : (
                    <ChevronRight className="h-3.5 w-3.5" />
                  )}
                  <span>Generation &amp; Reasoning Options</span>
                </button>

                {rigConfigExpanded ? (
                  <div className="space-y-2.5 pt-2" data-testid="rig-advanced-fields">
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                      <div className="space-y-1">
                        <label className="text-[11px] font-medium text-muted-foreground" htmlFor="bot-reasoning-effort">
                          Reasoning Effort
                        </label>
                        <Select
                          id="bot-reasoning-effort"
                          data-testid="bot-reasoning-effort-select"
                          value={reasoningEffort}
                          onChange={(e) => setReasoningEffort(e.target.value)}
                        >
                          <option value="">Provider default</option>
                          <option value="minimal">minimal</option>
                          <option value="low">low</option>
                          <option value="medium">medium</option>
                          <option value="high">high</option>
                          <option value="xhigh">xhigh</option>
                          <option value="max">max</option>
                        </Select>
                      </div>
                      <div className="space-y-1">
                        <label className="text-[11px] font-medium text-muted-foreground" htmlFor="bot-max-turns">
                          Max Tool Turns
                        </label>
                        <Input
                          id="bot-max-turns"
                          type="number"
                          min={1}
                          max={100}
                          placeholder="20"
                          value={maxTurns}
                          onChange={(e) => setMaxTurns(e.target.value)}
                        />
                      </div>
                    </div>

                    {isOAuthProvider ? (
                      <p className="text-[11px] text-muted-foreground" data-testid="oauth-sampling-hidden-note">
                        OpenAI OAuth Codex subscription models manage API mode and sampling automatically
                        (temperature and max_tokens are omitted).
                      </p>
                    ) : (
                      <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5" data-testid="compatible-sampling-fields">
                        <div className="space-y-1">
                          <label className="text-[11px] font-medium text-muted-foreground" htmlFor="bot-api-mode">
                            API Mode Override
                          </label>
                          <Select
                            id="bot-api-mode"
                            data-testid="bot-api-mode-select"
                            value={apiMode}
                            onChange={(e) => setApiMode(e.target.value as "" | OpenAiApiMode)}
                          >
                            <option value="">Provider default</option>
                            <option value="chat">chat</option>
                            <option value="responses">responses</option>
                          </Select>
                        </div>
                        <div className="space-y-1">
                          <label className="text-[11px] font-medium text-muted-foreground" htmlFor="bot-temperature">
                            Temperature
                          </label>
                          <Input
                            id="bot-temperature"
                            data-testid="bot-temperature-input"
                            type="number"
                            step="0.1"
                            min={0}
                            max={2}
                            placeholder="default"
                            value={temperature}
                            onChange={(e) => setTemperature(e.target.value)}
                          />
                        </div>
                        <div className="space-y-1">
                          <label className="text-[11px] font-medium text-muted-foreground" htmlFor="bot-max-tokens">
                            Max Tokens
                          </label>
                          <Input
                            id="bot-max-tokens"
                            data-testid="bot-max-tokens-input"
                            type="number"
                            min={1}
                            placeholder="default"
                            value={maxTokens}
                            onChange={(e) => setMaxTokens(e.target.value)}
                          />
                        </div>
                      </div>
                    )}
                  </div>
                ) : null}
              </div>
            </div>
          <div className="space-y-1.5">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-sandbox">
              Bot Computer (Optional)
            </label>
            <Select
              id="bot-sandbox"
              value={sandboxProvider}
              onChange={(e) => handleSandboxProviderChange(e.target.value)}
            >
              <option value="none">None (No Computer — chat, memory, routines &amp; integrations)</option>
              {showEmulatorSandbox ? (
                <option value="emulator_cua">Emulator Cua (local, no Docker)</option>
              ) : null}
              <option value="docker_cua">
                {sandboxesQuery.data
                  ? !sandboxesQuery.data.docker_available
                    ? "Docker (unavailable)"
                    : sandboxesQuery.data.pull_in_progress
                      ? "Docker (pulling image...)"
                      : !sandboxesQuery.data.cua_image_present
                        ? "Docker (ghcr.io/trycua/linux:24.04 — auto-pulls on first start)"
                        : "Docker (ghcr.io/trycua/linux:24.04) ✓"
                  : "Docker (ghcr.io/trycua/linux:24.04)"}
              </option>
            </Select>
            {sandboxProvider === "none" ? (
              <p
                className="text-xs text-muted-foreground"
                data-testid="sandbox-disabled-info"
              >
                Computer is optional. This bot can chat, use memory, run routines, and call
                integrations without Docker.
              </p>
            ) : (
              <div className="space-y-1 pt-1">
                <label
                  className="text-xs font-medium text-muted-foreground"
                  htmlFor="bot-sandbox-idle-timeout"
                >
                  Auto-Shutdown When Idle
                </label>
                <Select
                  id="bot-sandbox-idle-timeout"
                  data-testid="bot-sandbox-idle-timeout"
                  value={sandboxIdleTimeout}
                  onChange={(e) => setSandboxIdleTimeout(e.target.value)}
                >
                  <option value="">
                    Server default (
                    {formatIdleTimeoutLabel(sandboxesQuery.data?.default_idle_timeout_secs ?? 900)})
                  </option>
                  {IDLE_TIMEOUT_PRESETS.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                  {sandboxIdleTimeout !== "" &&
                  !IDLE_TIMEOUT_PRESETS.some((p) => p.value === sandboxIdleTimeout) ? (
                    <option value={sandboxIdleTimeout}>
                      Custom ({formatIdleTimeoutLabel(Number(sandboxIdleTimeout) || 0)})
                    </option>
                  ) : null}
                </Select>
                <p className="text-[11px] text-muted-foreground">
                  The Computer stays off until needed and powers off automatically after inactivity.
                  Workspace files are preserved.
                </p>
              </div>
            )}
            {sandboxProvider === "docker_cua" && sandboxesQuery.data ? (
              !sandboxesQuery.data.docker_available ? (
                <div
                  className="rounded-md border border-amber-500/40 bg-amber-500/10 p-2.5 text-xs space-y-2"
                  data-testid="sandbox-readiness-warning"
                >
                  <div className="flex items-start gap-2">
                    <AlertTriangle className="h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400 mt-0.5" />
                    <div className="space-y-1 min-w-0">
                      <p className="font-medium text-amber-900 dark:text-amber-200">
                        Docker daemon is not reachable
                      </p>
                      <p className="text-muted-foreground break-words">
                        {sandboxesQuery.data.message ??
                          (showEmulatorSandbox
                            ? "Start Docker, check socket permissions or DOCKER_HOST, disable Bot Computer, or switch to Emulator Cua."
                            : "Start Docker, check socket permissions or DOCKER_HOST, or disable Bot Computer.")}
                      </p>
                      <p className="text-muted-foreground">
                        Chat, memory, routines, and integrations will still work even while the
                        Computer is unavailable.
                      </p>
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      className="h-7 text-xs"
                      data-testid="disable-computer-sandbox-btn"
                      onClick={() => handleSandboxProviderChange("none")}
                    >
                      Disable Computer
                    </Button>
                    {showEmulatorSandbox ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="secondary"
                        className="h-7 text-xs"
                        data-testid="switch-emulator-sandbox-btn"
                        onClick={() => handleSandboxProviderChange("emulator_cua")}
                      >
                        Use Emulator Cua
                      </Button>
                    ) : null}
                    {onOpenSystemSettings ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-xs"
                        data-testid="sandbox-warning-system-settings-btn"
                        onClick={() => {
                          onOpenChange(false);
                          onOpenSystemSettings("runtime");
                        }}
                      >
                        System Settings
                      </Button>
                    ) : null}
                  </div>
                </div>
              ) : !sandboxesQuery.data.cua_image_present ? (
                <div
                  className={`rounded-md border p-2.5 text-xs space-y-2 ${
                    sandboxesQuery.data.pull_error || pullTriggerError
                      ? "border-amber-500/40 bg-amber-500/10"
                      : "border-sky-500/40 bg-sky-500/10"
                  }`}
                  data-testid="sandbox-readiness-warning"
                >
                  <div className="flex items-start gap-2">
                    {sandboxesQuery.data.pull_in_progress ? (
                      <Loader2 className="h-4 w-4 shrink-0 animate-spin text-sky-600 dark:text-sky-400 mt-0.5" />
                    ) : sandboxesQuery.data.pull_error || pullTriggerError ? (
                      <AlertTriangle className="h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400 mt-0.5" />
                    ) : (
                      <Download className="h-4 w-4 shrink-0 text-sky-600 dark:text-sky-400 mt-0.5" />
                    )}
                    <div className="space-y-1 min-w-0 flex-1">
                      <p
                        className={`font-medium ${
                          sandboxesQuery.data.pull_error || pullTriggerError
                            ? "text-amber-900 dark:text-amber-200"
                            : "text-sky-900 dark:text-sky-200"
                        }`}
                      >
                        {sandboxesQuery.data.pull_in_progress
                          ? "Pulling Cua sandbox image..."
                          : sandboxesQuery.data.pull_error || pullTriggerError
                            ? "Cua sandbox image pull failed"
                            : "Cua sandbox image will be pulled automatically"}
                      </p>
                      <p className="text-muted-foreground break-words">
                        {pullTriggerError ??
                          sandboxesQuery.data.pull_status ??
                          sandboxesQuery.data.message ??
                          "ghcr.io/trycua/linux:24.04 will be downloaded automatically on first sandbox start."}
                      </p>
                      <p className="text-muted-foreground">
                        Chat, memory, routines, and integrations will still work even while the
                        Computer is unavailable.
                      </p>
                      {sandboxesQuery.data.pull_in_progress &&
                      typeof sandboxesQuery.data.pull_progress_pct === "number" ? (
                        <div className="space-y-1 pt-0.5">
                          <div className="h-1.5 w-full rounded-full bg-sky-950/15 dark:bg-sky-200/15 overflow-hidden">
                            <div
                              className="h-full bg-sky-600 dark:bg-sky-400 transition-all duration-300"
                              style={{ width: `${sandboxesQuery.data.pull_progress_pct}%` }}
                            />
                          </div>
                          <p className="text-[11px] text-muted-foreground">
                            {sandboxesQuery.data.pull_progress_pct}% complete
                          </p>
                        </div>
                      ) : null}
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    {!sandboxesQuery.data.pull_in_progress ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="secondary"
                        className="h-7 text-xs"
                        data-testid="pull-cua-image-btn"
                        disabled={triggeringPull}
                        onClick={() => void handlePullCuaImage()}
                      >
                        {triggeringPull ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <Download className="h-3.5 w-3.5" />
                        )}
                        {triggeringPull ? "Starting Pull..." : "Pull Image Now"}
                      </Button>
                    ) : null}
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-7 text-xs"
                      data-testid="disable-computer-sandbox-btn"
                      onClick={() => handleSandboxProviderChange("none")}
                    >
                      Disable Computer
                    </Button>
                    {showEmulatorSandbox ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-xs"
                        data-testid="switch-emulator-sandbox-btn"
                        onClick={() => handleSandboxProviderChange("emulator_cua")}
                      >
                        Use Emulator Cua
                      </Button>
                    ) : null}
                    {onOpenSystemSettings ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-xs"
                        data-testid="sandbox-warning-system-settings-btn"
                        onClick={() => {
                          onOpenChange(false);
                          onOpenSystemSettings("runtime");
                        }}
                      >
                        System Settings
                      </Button>
                    ) : null}
                  </div>
                </div>
              ) : (
                <p
                  className="flex items-center gap-1.5 text-xs text-emerald-700 dark:text-emerald-400"
                  data-testid="sandbox-readiness-ready"
                >
                  <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                  <span className="truncate">
                    Docker
                    {sandboxesQuery.data.docker_version
                      ? ` v${sandboxesQuery.data.docker_version}`
                      : ""}{" "}
                    and Cua image ready
                  </span>
                </p>
              )
            ) : null}
          </div>

          <div
            className={`rounded-lg border p-3 space-y-1.5 transition-colors ${
              managesEnvironment ? "border-amber-500/40 bg-amber-500/5" : "bg-muted/20"
            }`}
            data-testid="bot-env-management-section"
          >
            <div className="flex items-start justify-between gap-3">
              <div className="flex items-start gap-2 min-w-0">
                <Shield
                  className={`h-4 w-4 shrink-0 mt-0.5 ${
                    managesEnvironment
                      ? "text-amber-600 dark:text-amber-400"
                      : "text-muted-foreground"
                  }`}
                />
                <div className="min-w-0">
                  <div className="flex items-center gap-1.5 flex-wrap">
                    <label
                      htmlFor="bot-manages-env"
                      className="text-xs font-medium cursor-pointer"
                    >
                      Manage kbots Environment
                    </label>
                    {managesEnvironment ? (
                      <Badge variant="warning" className="text-[10px] px-1.5 py-0">
                        Full Admin Access
                      </Badge>
                    ) : null}
                  </div>
                  <p className="text-[11px] text-muted-foreground mt-0.5">
                    Allows this bot to create and manage bots &amp; teams, configure LLM providers
                    &amp; integrations, manage skills, adjust all workspace settings, and interact
                    with other bots (including any future kbots APIs).
                  </p>
                </div>
              </div>
              <Switch
                id="bot-manages-env"
                data-testid="bot-manages-environment-switch"
                aria-label="Manage kbots Environment"
                checked={managesEnvironment}
                disabled={!isOwner}
                onCheckedChange={setManagesEnvironment}
              />
            </div>
            {!isOwner ? (
              <p className="text-[11px] text-muted-foreground pt-0.5">
                Only workspace owners can grant or modify environment management permissions.
              </p>
            ) : null}
          </div>

          {(integrationsQuery.data?.length ?? 0) > 0 ? (
            <div className="space-y-1.5 pt-1">
              <p className="text-xs font-medium text-muted-foreground">Attached Integrations</p>
              <div className="space-y-1 max-h-32 overflow-y-auto rounded-md border p-2">
                {integrationsQuery.data!.map((item) => (
                  <label
                    key={item.id}
                    className="flex items-center gap-2 text-sm cursor-pointer select-none"
                  >
                    <input
                      type="checkbox"
                      checked={selectedIntIds.includes(item.id)}
                      onChange={() => toggleInt(item.id)}
                    />
                    <span className="truncate">{item.name}</span>
                    <span className="text-xs text-muted-foreground">({item.kind})</span>
                  </label>
                ))}
              </div>
            </div>
          ) : null}

          {(skillsQuery.data?.length ?? 0) > 0 ? (
            <div className="space-y-1.5 pt-1" data-testid="bot-form-skills-section">
              <p className="text-xs font-medium text-muted-foreground">
                Attached Skills (copied to bot workspace)
              </p>
              <div className="space-y-1.5 max-h-36 overflow-y-auto rounded-md border p-2">
                {skillsQuery.data!.map((skill) => (
                  <label
                    key={skill.id}
                    className="flex items-start gap-2 text-xs cursor-pointer select-none"
                    data-testid={`bot-form-skill-option-${skill.name}`}
                  >
                    <input
                      type="checkbox"
                      className="mt-0.5"
                      checked={selectedSkillIds.includes(skill.id)}
                      onChange={() => toggleSkill(skill.id)}
                    />
                    <div className="min-w-0 flex-1">
                      <span className="font-mono font-medium">{skill.name}</span>
                      <p className="text-[11px] text-muted-foreground line-clamp-1">
                        {skill.description}
                      </p>
                    </div>
                  </label>
                ))}
              </div>
            </div>
          ) : null}

          {error ? (
            <p className="text-xs text-destructive" role="alert">
              {error}
            </p>
          ) : null}

          <div className="flex items-center justify-between gap-2 pt-2">
            {editingBot && onDeleteBot ? (
              <Button
                type="button"
                variant="destructive"
                disabled={saving}
                data-testid="bot-form-delete-btn"
                onClick={() => {
                  onOpenChange(false);
                  onDeleteBot(editingBot);
                }}
              >
                <Trash2 className="h-3.5 w-3.5 mr-1.5" />
                Delete Bot
              </Button>
            ) : (
              <div />
            )}
            <div className="flex justify-end gap-2">
              <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
                Cancel
              </Button>
              <Button type="submit" disabled={saving}>
                {saving ? "Saving..." : editingBot ? "Save Changes" : "Create Bot"}
              </Button>
            </div>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
