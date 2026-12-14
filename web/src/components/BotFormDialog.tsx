import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Download,
  ExternalLink,
  Eye,
  EyeOff,
  Loader2,
  PlugZap,
  Plus,
  Terminal,
  Trash2,
  XCircle,
} from "lucide-react";
import {
  api,
  type BotResponse,
  type HarnessAvailability,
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
import { Textarea } from "@/components/ui/textarea";
import {
  ACP_PRESETS,
  type AcpPresetId,
  type EnvVarRow,
  buildAcpHarnessConfig,
  envRowsToRecord,
  findPresetProbe,
  formatArgsString,
  getPresetMeta,
  hydrateAcpFormState,
  isSensitiveEnvKey,
  nextEnvRowId,
  parseArgsString,
} from "@/lib/acpConfig";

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

interface BotFormDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editingBot?: BotResponse | null;
  emulatorMode?: boolean;
  onSaved?: (bot: BotResponse) => void;
  onOpenSystemSettings?: () => void;
}

export function BotFormDialog({
  open,
  onOpenChange,
  editingBot,
  emulatorMode,
  onSaved,
  onOpenSystemSettings,
}: BotFormDialogProps) {
  const qc = useQueryClient();
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [systemPrompt, setSystemPrompt] = useState("");
  const [harnessType, setHarnessType] = useState(emulatorMode ? "emulator" : "acp");
  const [harnessModel, setHarnessModel] = useState("");
  const [sandboxProvider, setSandboxProvider] = useState(
    emulatorMode ? "emulator_cua" : "none",
  );
  const [sandboxIdleTimeout, setSandboxIdleTimeout] = useState("");
  const [selectedIntIds, setSelectedIntIds] = useState<string[]>([]);

  // ACP configuration state
  const [acpPreset, setAcpPreset] = useState<AcpPresetId>("omp");
  const [acpCommand, setAcpCommand] = useState("omp");
  const [acpArgsText, setAcpArgsText] = useState("acp");
  const [acpEnvRows, setAcpEnvRows] = useState<EnvVarRow[]>([]);
  const [acpConfigExpanded, setAcpConfigExpanded] = useState(false);

  // On-demand ACP probe state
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

  const harnessesQuery = useQuery({
    queryKey: ["system", "harnesses"],
    enabled: open,
    queryFn: async () => {
      const { data } = await api.GET("/api/system/harnesses");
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
    queryFn: async () => {
      const { data } = await api.GET("/api/bots/{id}/integrations", {
        params: { path: { id: editingBot!.id } },
      });
      return data ?? [];
    },
  });

  useEffect(() => {
    if (!open) {
      initializedKeyRef.current = null;
      userTouchedDefaultsRef.current = false;
      return;
    }
    const initKey = editingBot ? `edit:${editingBot.id}` : "new";
    if (initializedKeyRef.current === initKey) {
      // If health query resolves after the dialog opens and the user hasn't picked a
      // harness/sandbox yet, apply emulator defaults without wiping any typed fields.
      if (!editingBot && emulatorMode && !userTouchedDefaultsRef.current) {
        setHarnessType("emulator");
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

    if (editingBot) {
      setName(editingBot.name);
      setDescription(editingBot.description);
      setSystemPrompt(editingBot.system_prompt);
      setHarnessType(editingBot.harness_type);
      setHarnessModel(editingBot.harness_model ?? "");
      setSandboxProvider(editingBot.sandbox_provider);
      const rawIdle =
        editingBot.sandbox_config &&
        typeof editingBot.sandbox_config === "object" &&
        !Array.isArray(editingBot.sandbox_config)
          ? (editingBot.sandbox_config as Record<string, unknown>).idle_timeout_secs
          : undefined;
      setSandboxIdleTimeout(typeof rawIdle === "number" ? String(rawIdle) : "");
      if (editingBot.harness_type === "acp") {
        const hydrated = hydrateAcpFormState(editingBot.harness_config);
        setAcpPreset(hydrated.preset);
        setAcpCommand(hydrated.command);
        setAcpArgsText(hydrated.argsText);
        setAcpEnvRows(hydrated.envRows);
        setAcpConfigExpanded(hydrated.expanded);
      } else {
        setAcpPreset("omp");
        setAcpCommand("omp");
        setAcpArgsText("acp");
        setAcpEnvRows([]);
        setAcpConfigExpanded(false);
      }
    } else {
      setName("");
      setDescription("");
      setSystemPrompt(
        emulatorMode ? DEFAULT_PROMPT_WITH_COMPUTER : DEFAULT_PROMPT_WITHOUT_COMPUTER,
      );
      setHarnessType(emulatorMode ? "emulator" : "acp");
      setHarnessModel("");
      setSandboxProvider(emulatorMode ? "emulator_cua" : "none");
      setSandboxIdleTimeout("");
      setSelectedIntIds([]);
      setAcpPreset("omp");
      setAcpCommand("omp");
      setAcpArgsText("acp");
      setAcpEnvRows([]);
      setAcpConfigExpanded(false);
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

  function clearProbe() {
    setProbeResult(null);
    setProbeError(null);
  }

  function selectAcpPreset(next: AcpPresetId) {
    setAcpPreset(next);
    clearProbe();
    if (next === "omp" || next === "opencode") {
      const meta = getPresetMeta(next);
      setAcpCommand(meta.defaultCommand);
      setAcpArgsText(formatArgsString(meta.defaultArgs));
    } else if (next === "custom") {
      setAcpConfigExpanded(true);
      // Clear built-in preset defaults if switching straight from omp/opencode
      if (acpPreset === "omp" || acpPreset === "opencode" || acpPreset === "default") {
        setAcpCommand("");
        setAcpArgsText("");
      }
    } else {
      // Server Default
      setAcpCommand("");
      setAcpArgsText("");
    }
  }

  function addEnvRow() {
    setAcpEnvRows((prev) => [
      ...prev,
      { id: nextEnvRowId(), key: "", value: "", masked: false },
    ]);
    clearProbe();
  }

  function updateEnvRow(id: string, patch: Partial<EnvVarRow>) {
    setAcpEnvRows((prev) => prev.map((row) => (row.id === id ? { ...row, ...patch } : row)));
    clearProbe();
  }

  function removeEnvRow(id: string) {
    setAcpEnvRows((prev) => prev.filter((row) => row.id !== id));
    clearProbe();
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

  async function handleTestConnection() {
    setProbing(true);
    setProbeResult(null);
    setProbeError(null);
    try {
      const trimmedCmd = acpCommand.trim();
      const parsedArgs = parseArgsString(acpArgsText);
      const env = envRowsToRecord(acpEnvRows);

      const body =
        acpPreset === "default"
          ? {
              preset: null,
              command: trimmedCmd || null,
              args: acpArgsText.trim() ? parsedArgs : null,
              env,
            }
          : {
              preset: acpPreset,
              command: trimmedCmd || null,
              args: parsedArgs,
              env,
            };

      const { data, error: apiErr } = await api.POST("/api/system/harnesses/probe", {
        body,
      });
      if (apiErr || !data) {
        setProbeError(await extractErrorMessage(apiErr, "ACP connection probe failed"));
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

    if (harnessType === "acp" && acpPreset === "custom" && !acpCommand.trim()) {
      setError("Command is required when using a Custom ACP Agent.");
      return;
    }

    const harnessConfig =
      harnessType === "acp"
        ? buildAcpHarnessConfig(acpPreset, acpCommand, acpArgsText, acpEnvRows)
        : {};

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
        const { data, error: apiErr } = await api.PATCH("/api/bots/{id}", {
          params: { path: { id: editingBot.id } },
          body: {
            name,
            description,
            system_prompt: systemPrompt,
            harness_type: harnessType,
            harness_model: harnessModel.trim() || null,
            harness_config: harnessConfig,
            sandbox_provider: sandboxProvider,
            sandbox_config: baseSandboxConfig,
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
            description,
            system_prompt: systemPrompt,
            harness_type: harnessType,
            harness_model: harnessModel.trim() || undefined,
            harness_config: harnessConfig,
            sandbox_provider: sandboxProvider,
            sandbox_config: baseSandboxConfig,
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

      await qc.invalidateQueries({ queryKey: ["bots"] });
      onOpenChange(false);
      if (saved && onSaved) {
        onSaved(saved);
      }
    } finally {
      setSaving(false);
    }
  }

  const harnesses = harnessesQuery.data ?? [];
  const emulatorProbe = harnesses.find((h) => h.kind === "emulator");
  const showEmulatorOption =
    harnessesQuery.isLoading ||
    Boolean(emulatorProbe) ||
    Boolean(emulatorMode) ||
    editingBot?.harness_type === "emulator" ||
    harnessType === "emulator";
  const anyAcpAvailable = harnesses.some((h) => h.kind === "acp" && h.available);
  const selectedPresetProbe = findPresetProbe(harnesses, acpPreset);
  const selectedPresetMeta = getPresetMeta(acpPreset);
  const showExpandedConfig = acpPreset === "custom" || acpConfigExpanded;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-xl">
        <DialogHeader>
          <DialogTitle>{editingBot ? `Edit ${editingBot.name}` : "Create New Bot"}</DialogTitle>
          <DialogDescription>
            Configure persona, BYOS ACP harness, optional sandbox Computer, and attached integrations.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={handleSubmit} className="space-y-3" data-testid="bot-form">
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
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div className="space-y-1">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-harness">
                Agent Harness
              </label>
              <Select
                id="bot-harness"
                value={harnessType}
                onChange={(e) => {
                  userTouchedDefaultsRef.current = true;
                  setHarnessType(e.target.value);
                  clearProbe();
                }}
              >
                {showEmulatorOption ? (
                  <option value="emulator">
                    Emulator ACP (emulator) {emulatorProbe?.available !== false ? "✓" : ""}
                  </option>
                ) : null}
                <option value="acp">
                  Native ACP v1 (acp) {anyAcpAvailable ? "✓" : ""}
                </option>
              </Select>
            </div>
            <div className="space-y-1">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-model">
                Model (optional)
              </label>
              <Input
                id="bot-model"
                placeholder="CLI default"
                value={harnessModel}
                onChange={(e) => setHarnessModel(e.target.value)}
              />
              {harnessType === "acp" ? (
                <p className="text-[11px] text-muted-foreground leading-snug">
                  Forwarded when the ACP agent supports model selection; otherwise managed by the
                  CLI&apos;s own config.
                </p>
              ) : null}
            </div>
          </div>

          {harnessType === "acp" ? (
            <div
              className="rounded-lg border bg-muted/20 p-3 space-y-3"
              data-testid="acp-config-section"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-1.5">
                  <Terminal className="h-3.5 w-3.5 text-muted-foreground" />
                  <span className="text-xs font-medium">ACP CLI Preset</span>
                </div>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 text-xs"
                  disabled={probing || (acpPreset === "custom" && !acpCommand.trim())}
                  onClick={() => void handleTestConnection()}
                  data-testid="acp-test-connection-btn"
                >
                  {probing ? (
                    <Loader2 className="h-3.5 w-3.5 mr-1 animate-spin" />
                  ) : (
                    <PlugZap className="h-3.5 w-3.5 mr-1" />
                  )}
                  {probing ? "Testing..." : "Test Connection"}
                </Button>
              </div>

              {/* Preset Grid */}
              <div
                className="grid grid-cols-1 sm:grid-cols-2 gap-2"
                role="radiogroup"
                aria-label="ACP CLI Preset"
              >
                {ACP_PRESETS.map((preset) => {
                  const selected = acpPreset === preset.id;
                  const probe = findPresetProbe(harnesses, preset.id);
                  const defaultCmdLabel =
                    preset.id === "default"
                      ? probe?.default_command
                        ? `${probe.default_command}${probe.default_args?.length ? ` ${probe.default_args.join(" ")}` : ""}`
                        : "KBOTS_ACP_COMMAND"
                      : preset.defaultCommand
                        ? `${preset.defaultCommand} ${preset.defaultArgs.join(" ")}`.trim()
                        : "Custom command";

                  return (
                    <button
                      key={preset.id}
                      type="button"
                      role="radio"
                      aria-checked={selected}
                      data-testid={`acp-preset-${preset.id}`}
                      onClick={() => selectAcpPreset(preset.id)}
                      className={`text-left rounded-md border p-2 transition-colors cursor-pointer min-w-0 ${
                        selected
                          ? "border-primary bg-primary/5 ring-1 ring-primary/30"
                          : "border-border bg-background hover:bg-muted/40"
                      }`}
                    >
                      <div className="flex items-center justify-between gap-1.5">
                        <span className="text-xs font-medium truncate">{preset.shortLabel}</span>
                        {preset.id === "custom" ? (
                          <Badge variant="outline" className="text-[10px] px-1.5 py-0 shrink-0">
                            Custom
                          </Badge>
                        ) : probe?.version_warning ? (
                          <Badge variant="warning" className="text-[10px] px-1.5 py-0 shrink-0">
                            Upgrade
                          </Badge>
                        ) : probe?.available ? (
                          <Badge variant="success" className="text-[10px] px-1.5 py-0 shrink-0">
                            Ready
                          </Badge>
                        ) : probe ? (
                          <Badge variant="secondary" className="text-[10px] px-1.5 py-0 shrink-0">
                            Missing
                          </Badge>
                        ) : null}
                      </div>
                      <p className="text-[11px] font-mono text-muted-foreground truncate mt-0.5">
                        {defaultCmdLabel}
                      </p>
                    </button>
                  );
                })}
              </div>

              {/* Host Probe Status for Selected Preset */}
              {selectedPresetProbe && !probeResult && !probeError ? (
                selectedPresetProbe.version_warning ? (
                  <div
                    className="rounded-md border border-amber-500/40 bg-amber-500/10 p-2 text-xs space-y-1"
                    data-testid="acp-preset-warning"
                  >
                    <div className="flex items-start gap-2">
                      <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400 mt-0.5" />
                      <div className="min-w-0 space-y-0.5">
                        <p className="font-medium text-amber-900 dark:text-amber-200">
                          {selectedPresetMeta.label} needs an upgrade
                        </p>
                        <p className="text-muted-foreground break-words">
                          {selectedPresetProbe.version_warning}
                        </p>
                      </div>
                    </div>
                    {selectedPresetProbe.docs_url ? (
                      <a
                        href={selectedPresetProbe.docs_url}
                        target="_blank"
                        rel="noreferrer"
                        className="inline-flex items-center gap-1 text-[11px] font-medium text-primary hover:underline"
                      >
                        Upgrade guide ({selectedPresetProbe.docs_url})
                        <ExternalLink className="h-3 w-3" />
                      </a>
                    ) : null}
                  </div>
                ) : selectedPresetProbe.available ? (
                  <p
                    className="flex items-center gap-1.5 text-xs text-emerald-700 dark:text-emerald-400"
                    data-testid="acp-preset-ready"
                  >
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                    <span className="truncate">
                      {selectedPresetProbe.agent_name ?? selectedPresetMeta.label}
                      {selectedPresetProbe.version ? ` v${selectedPresetProbe.version}` : ""}
                      {selectedPresetProbe.protocol_version
                        ? ` · ACP v${selectedPresetProbe.protocol_version}`
                        : ""}
                      {selectedPresetProbe.binary_path ? ` (${selectedPresetProbe.binary_path})` : ""}
                    </span>
                  </p>
                ) : (
                  <div
                    className="rounded-md border border-border bg-background/70 p-2 text-xs flex items-start justify-between gap-2"
                    data-testid="acp-preset-missing"
                  >
                    <p className="text-muted-foreground break-words min-w-0">
                      {selectedPresetProbe.message ??
                        `${selectedPresetMeta.label} is not currently detected on PATH.`}
                    </p>
                    {selectedPresetProbe.docs_url ? (
                      <a
                        href={selectedPresetProbe.docs_url}
                        target="_blank"
                        rel="noreferrer"
                        className="inline-flex items-center gap-1 text-[11px] font-medium text-primary hover:underline shrink-0"
                      >
                        Docs
                        <ExternalLink className="h-3 w-3" />
                      </a>
                    ) : null}
                  </div>
                )
              ) : null}

              {/* On-Demand Test Connection Result */}
              {probeResult ? (
                <div
                  className={`rounded-md border p-2.5 text-xs space-y-1 ${
                    probeResult.available
                      ? "border-emerald-500/40 bg-emerald-500/10"
                      : probeResult.version_warning
                        ? "border-amber-500/40 bg-amber-500/10"
                        : "border-destructive/40 bg-destructive/10"
                  }`}
                  data-testid="acp-probe-result"
                >
                  <div className="flex items-start gap-2">
                    {probeResult.available ? (
                      <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-600 dark:text-emerald-400 mt-0.5" />
                    ) : probeResult.version_warning ? (
                      <AlertTriangle className="h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400 mt-0.5" />
                    ) : (
                      <XCircle className="h-4 w-4 shrink-0 text-destructive mt-0.5" />
                    )}
                    <div className="min-w-0 space-y-0.5">
                      <p className="font-medium">
                        {probeResult.available
                          ? `Connected to ${probeResult.agent_name ?? probeResult.display_name ?? probeResult.name}`
                          : probeResult.version_warning
                            ? "Version requirement not met"
                            : "ACP connection probe failed"}
                        {probeResult.version ? ` v${probeResult.version}` : ""}
                        {probeResult.protocol_version
                          ? ` · ACP v${probeResult.protocol_version}`
                          : ""}
                      </p>
                      {probeResult.binary_path ? (
                        <p className="text-[11px] font-mono text-muted-foreground break-all">
                          {probeResult.binary_path}
                        </p>
                      ) : null}
                      {probeResult.message ? (
                        <p className="text-muted-foreground break-words">{probeResult.message}</p>
                      ) : null}
                    </div>
                  </div>
                </div>
              ) : null}

              {probeError ? (
                <div
                  className="rounded-md border border-destructive/40 bg-destructive/10 p-2.5 text-xs flex items-start gap-2"
                  data-testid="acp-probe-result"
                  role="alert"
                >
                  <XCircle className="h-4 w-4 shrink-0 text-destructive mt-0.5" />
                  <span className="break-words min-w-0">{probeError}</span>
                </div>
              ) : null}

              {/* Command, Arguments & Environment Variables Section */}
              <div className="space-y-2 pt-1 border-t">
                {acpPreset !== "custom" ? (
                  <button
                    type="button"
                    className="flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                    data-testid="acp-advanced-toggle"
                    onClick={() => setAcpConfigExpanded((v) => !v)}
                  >
                    {showExpandedConfig ? (
                      <ChevronDown className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronRight className="h-3.5 w-3.5" />
                    )}
                    <span>Command, Arguments &amp; Environment Variables</span>
                    {acpEnvRows.length > 0 ? (
                      <Badge variant="secondary" className="text-[10px] px-1.5 py-0 ml-1">
                        {acpEnvRows.length} env
                      </Badge>
                    ) : null}
                  </button>
                ) : (
                  <p className="text-xs font-medium text-muted-foreground">
                    Custom Command, Arguments &amp; Environment Variables
                  </p>
                )}

                {showExpandedConfig ? (
                  <div className="space-y-2.5 pt-1" data-testid="acp-advanced-fields">
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                      <div className="space-y-1">
                        <label
                          className="text-[11px] font-medium text-muted-foreground"
                          htmlFor="bot-acp-command"
                        >
                          Command{acpPreset === "custom" ? " *" : ""}
                        </label>
                        <Input
                          id="bot-acp-command"
                          data-testid="acp-command-input"
                          className="h-8 text-xs font-mono"
                          placeholder={
                            acpPreset === "default"
                              ? selectedPresetProbe?.default_command ?? "Server default"
                              : selectedPresetMeta.defaultCommand || "/usr/local/bin/my-acp-agent"
                          }
                          value={acpCommand}
                          onChange={(e) => {
                            setAcpCommand(e.target.value);
                            clearProbe();
                          }}
                          required={acpPreset === "custom"}
                        />
                      </div>
                      <div className="space-y-1">
                        <label
                          className="text-[11px] font-medium text-muted-foreground"
                          htmlFor="bot-acp-args"
                        >
                          Arguments
                        </label>
                        <Input
                          id="bot-acp-args"
                          data-testid="acp-args-input"
                          className="h-8 text-xs font-mono"
                          placeholder={
                            selectedPresetMeta.defaultArgs.length > 0
                              ? selectedPresetMeta.defaultArgs.join(" ")
                              : "e.g. acp --verbose"
                          }
                          value={acpArgsText}
                          onChange={(e) => {
                            setAcpArgsText(e.target.value);
                            clearProbe();
                          }}
                        />
                      </div>
                    </div>

                    <div className="space-y-1.5" data-testid="acp-env-list">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[11px] font-medium text-muted-foreground">
                          Environment Variables
                        </span>
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          className="h-6 px-2 text-xs"
                          onClick={addEnvRow}
                          data-testid="acp-add-env-btn"
                        >
                          <Plus className="h-3 w-3 mr-1" />
                          Add Variable
                        </Button>
                      </div>
                      <p className="text-[11px] text-muted-foreground">
                        Injected into the sandboxed ACP process alongside the host allowlist.
                      </p>

                      {acpEnvRows.length > 0 ? (
                        <div className="space-y-1.5">
                          {acpEnvRows.map((row) => {
                            const sensitive = isSensitiveEnvKey(row.key);
                            return (
                              <div
                                key={row.id}
                                className="flex items-center gap-1.5"
                                data-testid="acp-env-row"
                              >
                                <Input
                                  className="h-8 text-xs font-mono flex-1 min-w-0"
                                  placeholder="ENV_KEY"
                                  aria-label="Environment variable key"
                                  value={row.key}
                                  onChange={(e) =>
                                    updateEnvRow(row.id, { key: e.target.value })
                                  }
                                />
                                <Input
                                  type={row.masked ? "password" : "text"}
                                  className="h-8 text-xs font-mono flex-1 min-w-0"
                                  placeholder={sensitive ? "secret value" : "value"}
                                  aria-label="Environment variable value"
                                  value={row.value}
                                  onChange={(e) =>
                                    updateEnvRow(row.id, { value: e.target.value })
                                  }
                                />
                                <Button
                                  type="button"
                                  size="icon"
                                  variant="ghost"
                                  className="h-8 w-8 shrink-0"
                                  aria-label={row.masked ? "Show value" : "Hide value"}
                                  title={
                                    row.masked
                                      ? "Show value"
                                      : sensitive
                                        ? "Mask sensitive value"
                                        : "Hide value"
                                  }
                                  onClick={() =>
                                    updateEnvRow(row.id, { masked: !row.masked })
                                  }
                                >
                                  {row.masked ? (
                                    <Eye className="h-3.5 w-3.5" />
                                  ) : (
                                    <EyeOff className="h-3.5 w-3.5" />
                                  )}
                                </Button>
                                <Button
                                  type="button"
                                  size="icon"
                                  variant="ghost"
                                  className="h-8 w-8 shrink-0"
                                  aria-label="Remove variable"
                                  onClick={() => removeEnvRow(row.id)}
                                >
                                  <Trash2 className="h-3.5 w-3.5 text-destructive" />
                                </Button>
                              </div>
                            );
                          })}
                        </div>
                      ) : null}
                    </div>
                  </div>
                ) : null}
              </div>
            </div>
          ) : null}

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
              <option value="emulator_cua">Emulator Cua (local, no Docker)</option>
              <option value="docker_cua">
                {sandboxesQuery.data
                  ? !sandboxesQuery.data.docker_available
                    ? "Docker Cua (Docker unavailable)"
                    : sandboxesQuery.data.pull_in_progress
                      ? "Docker Cua (pulling image...)"
                      : !sandboxesQuery.data.cua_image_present
                        ? "Docker Cua (ghcr.io/trycua/linux:24.04 — auto-pulls on first start)"
                        : "Docker Cua (ghcr.io/trycua/linux:24.04) ✓"
                  : "Docker Cua (ghcr.io/trycua/linux:24.04)"}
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
                          "Start Docker, check socket permissions or DOCKER_HOST, disable Bot Computer, or switch to Emulator Cua."}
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
                    {onOpenSystemSettings ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-xs"
                        data-testid="sandbox-warning-system-settings-btn"
                        onClick={() => {
                          onOpenChange(false);
                          onOpenSystemSettings();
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
                    {onOpenSystemSettings ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-xs"
                        data-testid="sandbox-warning-system-settings-btn"
                        onClick={() => {
                          onOpenChange(false);
                          onOpenSystemSettings();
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

          {error ? (
            <p className="text-xs text-destructive" role="alert">
              {error}
            </p>
          ) : null}

          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={saving}>
              {saving ? "Saving..." : editingBot ? "Save Changes" : "Create Bot"}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
