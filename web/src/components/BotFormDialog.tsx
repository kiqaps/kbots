import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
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
}

export function BotFormDialog({
  open,
  onOpenChange,
  editingBot,
  emulatorMode,
  onSaved,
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
          <div className="space-y-1">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="bot-sandbox">
              Sandbox Provider
            </label>
            <Select
              id="bot-sandbox"
              value={sandboxProvider}
              onChange={(e) => setSandboxProvider(e.target.value)}
            >
              <option value="emulator_cua">Emulator Cua (local, no Docker)</option>
              <option value="docker_cua">Docker Cua (ghcr.io/trycua/linux:24.04)</option>
            </Select>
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
