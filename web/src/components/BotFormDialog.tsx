import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, CheckCircle2 } from "lucide-react";
import { api, type BotResponse, extractErrorMessage } from "@/api/client";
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
    emulatorMode ? "emulator_cua" : "docker_cua",
  );
  const [selectedIntIds, setSelectedIntIds] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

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
    if (!open) return;
    if (editingBot) {
      setName(editingBot.name);
      setDescription(editingBot.description);
      setSystemPrompt(editingBot.system_prompt);
      setHarnessType(editingBot.harness_type);
      setHarnessModel(editingBot.harness_model ?? "");
      setSandboxProvider(editingBot.sandbox_provider);
    } else {
      setName("");
      setDescription("");
      setSystemPrompt("You are a capable autonomous assistant with a dedicated Linux Computer.");
      setHarnessType(emulatorMode ? "emulator" : "acp");
      setHarnessModel("");
      setSandboxProvider(emulatorMode ? "emulator_cua" : "docker_cua");
      setSelectedIntIds([]);
    }
    setError(null);
  }, [open, editingBot, emulatorMode]);

  useEffect(() => {
    if (editingBot && botIntegrationsQuery.data) {
      setSelectedIntIds(botIntegrationsQuery.data.map((i) => i.id));
    }
  }, [editingBot, botIntegrationsQuery.data]);

  function toggleInt(id: string) {
    setSelectedIntIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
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
            sandbox_provider: sandboxProvider,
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
            sandbox_provider: sandboxProvider,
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

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{editingBot ? `Edit ${editingBot.name}` : "Create New Bot"}</DialogTitle>
          <DialogDescription>
            Configure persona, BYOS ACP harness, sandbox Computer, and attached integrations.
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
                onChange={(e) => setHarnessType(e.target.value)}
              >
                {harnessesQuery.data && harnessesQuery.data.length > 0 ? (
                  harnessesQuery.data.map((h) => (
                    <option key={h.kind} value={h.kind}>
                      {h.name} ({h.kind}) {h.available ? "✓" : "(unavailable)"}
                    </option>
                  ))
                ) : (
                  <>
                    <option value="emulator">Emulator ACP (emulator)</option>
                    <option value="acp">Native ACP v1 (acp)</option>
                  </>
                )}
              </Select>
            </div>
            <div className="space-y-1">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-model">
                Model (optional)
              </label>
              <Input
                id="bot-model"
                placeholder="default"
                value={harnessModel}
                onChange={(e) => setHarnessModel(e.target.value)}
              />
            </div>
          </div>
          <div className="space-y-1.5">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-sandbox">
              Sandbox Provider
            </label>
            <Select
              id="bot-sandbox"
              value={sandboxProvider}
              onChange={(e) => setSandboxProvider(e.target.value)}
            >
              <option value="emulator_cua">Emulator Cua (local, no Docker)</option>
              <option value="docker_cua">
                {sandboxesQuery.data
                  ? !sandboxesQuery.data.docker_available
                    ? "Docker Cua (Docker unavailable)"
                    : !sandboxesQuery.data.cua_image_present
                      ? "Docker Cua (ghcr.io/trycua/linux:24.04 — image not pulled)"
                      : "Docker Cua (ghcr.io/trycua/linux:24.04) ✓"
                  : "Docker Cua (ghcr.io/trycua/linux:24.04)"}
              </option>
            </Select>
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
                          "Start Docker, check socket permissions or DOCKER_HOST, or switch to Emulator Cua."}
                      </p>
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      className="h-7 text-xs"
                      data-testid="switch-emulator-sandbox-btn"
                      onClick={() => setSandboxProvider("emulator_cua")}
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
                  className="rounded-md border border-amber-500/40 bg-amber-500/10 p-2.5 text-xs space-y-2"
                  data-testid="sandbox-readiness-warning"
                >
                  <div className="flex items-start gap-2">
                    <AlertTriangle className="h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400 mt-0.5" />
                    <div className="space-y-1 min-w-0">
                      <p className="font-medium text-amber-900 dark:text-amber-200">
                        Cua sandbox image is not pulled yet
                      </p>
                      <p className="text-muted-foreground break-words">
                        {sandboxesQuery.data.message ??
                          "Pull ghcr.io/trycua/linux:24.04 before chatting, or switch to Emulator Cua."}
                      </p>
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      className="h-7 text-xs"
                      data-testid="switch-emulator-sandbox-btn"
                      onClick={() => setSandboxProvider("emulator_cua")}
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
