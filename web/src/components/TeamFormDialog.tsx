import { useEffect, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Check, Trash2, Users } from "lucide-react";
import {
  api,
  extractErrorMessage,
  type BotResponse,
  type TeamResponse,
} from "@/api/client";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

interface TeamFormDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  bots: BotResponse[];
  editingTeam?: TeamResponse | null;
  onSaved?: (team: TeamResponse) => void;
  onDeleteTeam?: (team: TeamResponse) => void;
}

export function TeamFormDialog({
  open,
  onOpenChange,
  bots,
  editingTeam,
  onSaved,
  onDeleteTeam,
}: TeamFormDialogProps) {
  const qc = useQueryClient();
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [systemPrompt, setSystemPrompt] = useState("");
  const [selectedBotIds, setSelectedBotIds] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!open) return;
    if (editingTeam) {
      setName(editingTeam.name);
      setDescription(editingTeam.description);
      setSystemPrompt(editingTeam.system_prompt);
      setSelectedBotIds(editingTeam.bot_ids);
    } else {
      setName("");
      setDescription("");
      setSystemPrompt("");
      setSelectedBotIds(bots.length > 0 ? [bots[0].id] : []);
    }
    setError(null);
  }, [open, editingTeam, bots]);

  function toggleBot(botId: string) {
    setSelectedBotIds((prev) =>
      prev.includes(botId) ? prev.filter((id) => id !== botId) : [...prev, botId],
    );
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);

    if (!name.trim()) {
      setError("Team name is required.");
      return;
    }
    if (selectedBotIds.length === 0) {
      setError("Select at least one bot for the team.");
      return;
    }

    setSaving(true);
    try {
      let saved: TeamResponse | undefined;
      if (editingTeam) {
        const { data, error: apiErr } = await api.PATCH("/api/teams/{id}", {
          params: { path: { id: editingTeam.id } },
          body: {
            name: name.trim(),
            description: description.trim(),
            system_prompt: systemPrompt,
            bot_ids: selectedBotIds,
          },
        });
        if (apiErr || !data) {
          setError(await extractErrorMessage(apiErr, "Failed to update team"));
          return;
        }
        saved = data;
      } else {
        const { data, error: apiErr } = await api.POST("/api/teams", {
          body: {
            name: name.trim(),
            description: description.trim(),
            system_prompt: systemPrompt,
            bot_ids: selectedBotIds,
          },
        });
        if (apiErr || !data) {
          setError(await extractErrorMessage(apiErr, "Failed to create team"));
          return;
        }
        saved = data;
      }

      await qc.invalidateQueries({ queryKey: ["teams"] });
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
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Users className="h-4 w-4" />
            {editingTeam ? `Edit ${editingTeam.name}` : "Create Bot Team"}
          </DialogTitle>
          <DialogDescription>
            Group bots into a team with shared threads, @mention collaboration, and a shared file
            workspace.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={handleSubmit} className="space-y-3" data-testid="team-form">
          <div className="space-y-1">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="team-name">
              Team Name
            </label>
            <Input
              id="team-name"
              placeholder="e.g. Engineering Squad"
              value={name}
              onChange={(e) => setName(e.target.value)}
              data-testid="team-name-input"
              required
            />
          </div>

          <div className="space-y-1">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="team-desc">
              Description
            </label>
            <Input
              id="team-desc"
              placeholder="What does this team work on together?"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              data-testid="team-desc-input"
            />
          </div>

          <div className="space-y-1">
            <label className="text-xs font-medium text-muted-foreground" htmlFor="team-prompt">
              Shared Team Instructions (optional)
            </label>
            <Textarea
              id="team-prompt"
              rows={3}
              placeholder="Guidelines, collaboration norms, or shared goals injected into every bot on this team..."
              value={systemPrompt}
              onChange={(e) => setSystemPrompt(e.target.value)}
              data-testid="team-prompt-input"
            />
          </div>

          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <label className="text-xs font-medium text-muted-foreground">
                Team Bots ({selectedBotIds.length} selected)
              </label>
            </div>
            {bots.length === 0 ? (
              <p className="text-xs text-muted-foreground rounded-lg border p-3">
                Create at least one bot before creating a team.
              </p>
            ) : (
              <div
                className="max-h-48 overflow-y-auto rounded-lg border divide-y"
                data-testid="team-bots-picker"
              >
                {bots.map((bot) => {
                  const checked = selectedBotIds.includes(bot.id);
                  return (
                    <button
                      key={bot.id}
                      type="button"
                      onClick={() => toggleBot(bot.id)}
                      data-testid={`team-bot-option-${bot.id}`}
                      className={`w-full flex items-center justify-between gap-2 px-3 py-2 text-left text-xs transition-colors cursor-pointer ${
                        checked ? "bg-primary/10" : "hover:bg-accent/50"
                      }`}
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-1.5">
                          <span className="font-medium truncate">{bot.name}</span>
                          <span className="font-mono text-[11px] text-muted-foreground">
                            @{bot.slug}
                          </span>
                        </div>
                        {bot.description ? (
                          <p className="text-[11px] text-muted-foreground truncate">
                            {bot.description}
                          </p>
                        ) : null}
                      </div>
                      <span
                        className={`flex h-4 w-4 items-center justify-center rounded border shrink-0 ${
                          checked
                            ? "border-primary bg-primary text-primary-foreground"
                            : "border-muted-foreground/40"
                        }`}
                      >
                        {checked ? <Check className="h-3 w-3" /> : null}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          {error ? (
            <p className="text-xs text-destructive" role="alert">
              {error}
            </p>
          ) : null}

          <div className="flex items-center justify-between gap-2 pt-2">
            {editingTeam && onDeleteTeam ? (
              <Button
                type="button"
                variant="destructive"
                size="sm"
                onClick={() => {
                  onOpenChange(false);
                  onDeleteTeam(editingTeam);
                }}
              >
                <Trash2 className="h-3.5 w-3.5 mr-1" />
                Delete Team
              </Button>
            ) : (
              <div />
            )}
            <div className="flex items-center gap-2">
              <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
                Cancel
              </Button>
              <Button
                type="submit"
                disabled={saving || bots.length === 0}
                data-testid="team-submit-btn"
              >
                {saving ? "Saving..." : editingTeam ? "Save Changes" : "Create Team"}
              </Button>
            </div>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
