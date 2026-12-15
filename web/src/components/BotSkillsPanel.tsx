import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import {
  BookOpen,
  ExternalLink,
  FolderOpen,
  Loader2,
  Plus,
  Sparkles,
} from "lucide-react";
import { api, extractErrorMessage, type SkillSummaryResponse } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";

interface BotSkillsPanelProps {
  botId: string;
  threadId?: string | null;
}

export function BotSkillsPanel({ botId, threadId }: BotSkillsPanelProps) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [busySkillId, setBusySkillId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const allSkillsQuery = useQuery({
    queryKey: ["skills"],
    queryFn: async () => {
      const { data, error: apiErr } = await api.GET("/api/skills");
      if (apiErr) throw apiErr;
      return data ?? [];
    },
  });

  const botSkillsQuery = useQuery({
    queryKey: ["bots", botId, "skills"],
    queryFn: async () => {
      const { data, error: apiErr } = await api.GET("/api/bots/{id}/skills", {
        params: { path: { id: botId } },
      });
      if (apiErr) throw apiErr;
      return data ?? [];
    },
  });

  const activeThreadSkillsQuery = useQuery({
    queryKey: ["threads", threadId, "skills"],
    enabled: Boolean(threadId),
    queryFn: async () => {
      const { data } = await api.GET("/api/threads/{id}/skills", {
        params: { path: { id: threadId! } },
      });
      return data ?? [];
    },
  });

  const allSkills = allSkillsQuery.data ?? [];
  const attachedIds = new Set((botSkillsQuery.data ?? []).map((s) => s.id));
  const activeInThread = new Set((activeThreadSkillsQuery.data ?? []).map((s) => s.skill_name));

  async function handleToggle(skill: SkillSummaryResponse, nextEnabled: boolean) {
    setError(null);
    setBusySkillId(skill.id);
    try {
      if (nextEnabled) {
        const { error: apiErr } = await api.PUT("/api/bots/{id}/skills/{skill_id}", {
          params: { path: { id: botId, skill_id: skill.id } },
        });
        if (apiErr) {
          setError(await extractErrorMessage(apiErr, "Failed to enable skill"));
          return;
        }
      } else {
        const { error: apiErr } = await api.DELETE("/api/bots/{id}/skills/{skill_id}", {
          params: { path: { id: botId, skill_id: skill.id } },
        });
        if (apiErr) {
          setError(await extractErrorMessage(apiErr, "Failed to disable skill"));
          return;
        }
      }
      await Promise.all([
        qc.invalidateQueries({ queryKey: ["bots", botId, "skills"] }),
        qc.invalidateQueries({ queryKey: ["skills"] }),
        threadId
          ? qc.invalidateQueries({ queryKey: ["threads", threadId, "skills"] })
          : Promise.resolve(),
      ]);
    } finally {
      setBusySkillId(null);
    }
  }

  function openSkillInEditor(skillId?: string) {
    void navigate({
      to: "/settings/skills",
      search: skillId ? { skill: skillId } : {},
    });
  }

  const loading = allSkillsQuery.isLoading || botSkillsQuery.isLoading;

  return (
    <div className="flex flex-col h-full min-h-0" data-testid="bot-skills-panel">
      <div className="border-b px-3 py-2 flex items-center justify-between gap-2 shrink-0">
        <div className="min-w-0">
          <p className="text-xs font-semibold flex items-center gap-1.5">
            <BookOpen className="h-3.5 w-3.5 text-muted-foreground" />
            Bot Skills ({attachedIds.size}/{allSkills.length})
          </p>
          <p className="text-[11px] text-muted-foreground truncate">
            Toggle platform skills to copy them into this bot&apos;s workspace.
          </p>
        </div>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="h-7 text-xs shrink-0"
          data-testid="bot-skills-manage-btn"
          onClick={() => openSkillInEditor()}
        >
          <Plus className="h-3.5 w-3.5 mr-1" />
          Manage
        </Button>
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-2">
        {error ? (
          <p className="text-xs text-destructive" role="alert">
            {error}
          </p>
        ) : null}

        {loading ? (
          <div className="flex items-center justify-center py-8 text-xs text-muted-foreground gap-2">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading skills...
          </div>
        ) : allSkills.length === 0 ? (
          <div className="text-center py-10 space-y-2.5">
            <BookOpen className="h-8 w-8 mx-auto text-muted-foreground/50" />
            <div className="space-y-1">
              <p className="text-xs font-medium">No platform skills yet</p>
              <p className="text-[11px] text-muted-foreground max-w-xs mx-auto">
                Create reusable skills in the Skills Library, then enable them here for this bot.
              </p>
            </div>
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => openSkillInEditor()}
            >
              <Plus className="h-3.5 w-3.5 mr-1" />
              Open Skills Library
            </Button>
          </div>
        ) : (
          allSkills.map((skill) => {
            const enabled = attachedIds.has(skill.id);
            const isActiveThread = enabled && activeInThread.has(skill.name);
            const busy = busySkillId === skill.id;
            return (
              <div
                key={skill.id}
                className={`rounded-lg border p-2.5 space-y-1.5 transition-colors ${
                  enabled ? "bg-card border-border" : "bg-muted/20 border-border/70 opacity-85"
                }`}
                data-testid={`bot-skill-row-${skill.name}`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0 flex-1 space-y-0.5">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-mono text-xs font-semibold truncate">
                        /{skill.name}
                      </span>
                      {isActiveThread ? (
                        <Badge
                          variant="default"
                          className="text-[9px] px-1.5 py-0"
                          data-testid={`bot-skill-active-${skill.name}`}
                        >
                          <Sparkles className="h-2.5 w-2.5 mr-0.5" />
                          Active in thread
                        </Badge>
                      ) : null}
                      {skill.file_count > 0 ? (
                        <Badge variant="outline" className="text-[9px] px-1.5 py-0">
                          <FolderOpen className="h-2.5 w-2.5 mr-0.5" />
                          {skill.file_count}
                        </Badge>
                      ) : null}
                    </div>
                    <p className="text-[11px] text-muted-foreground line-clamp-2 break-words">
                      {skill.description}
                    </p>
                  </div>

                  <div className="flex items-center gap-1.5 shrink-0 pt-0.5">
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="h-7 w-7 text-muted-foreground hover:text-foreground"
                      title={`Edit ${skill.name} in Skills Library`}
                      aria-label={`Edit ${skill.name} in Skills Library`}
                      data-testid={`bot-skill-edit-link-${skill.name}`}
                      onClick={() => openSkillInEditor(skill.id)}
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                    </Button>
                    <Switch
                      checked={enabled}
                      disabled={busy}
                      aria-label={`Toggle skill ${skill.name}`}
                      onCheckedChange={(checked) => void handleToggle(skill, checked)}
                    />
                  </div>
                </div>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
