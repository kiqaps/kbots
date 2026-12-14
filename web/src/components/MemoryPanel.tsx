import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Brain, Plus, Search, Trash2 } from "lucide-react";
import { api } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

export function MemoryPanel({ botId }: { botId: string }) {
  const qc = useQueryClient();
  const [searchQ, setSearchQ] = useState("");
  const [keyInput, setKeyInput] = useState("");
  const [contentInput, setContentInput] = useState("");
  const [tagsInput, setTagsInput] = useState("");
  const [saving, setSaving] = useState(false);

  const query = useQuery({
    queryKey: ["bots", botId, "memories", searchQ],
    queryFn: async () => {
      const qs = searchQ.trim() ? `?q=${encodeURIComponent(searchQ.trim())}` : "";
      const resp = await fetch(`/api/bots/${botId}/memories${qs}`, { credentials: "include" });
      if (!resp.ok) return [];
      return (await resp.json()) as Array<{
        id: string;
        key: string;
        content: string;
        tags_json: string;
        updated_at: string;
      }>;
    },
  });

  async function handleSave(e: React.FormEvent) {
    e.preventDefault();
    if (!keyInput.trim() || !contentInput.trim()) return;
    setSaving(true);
    try {
      const tags = tagsInput
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      await api.PUT("/api/bots/{id}/memories/{key}", {
        params: { path: { id: botId, key: keyInput.trim() } },
        body: { content: contentInput.trim(), tags },
      });
      setKeyInput("");
      setContentInput("");
      setTagsInput("");
      await qc.invalidateQueries({ queryKey: ["bots", botId, "memories"] });
    } finally {
      setSaving(false);
    }
  }

  async function handleDelete(key: string) {
    await api.DELETE("/api/bots/{id}/memories/{key}", {
      params: { path: { id: botId, key } },
    });
    await qc.invalidateQueries({ queryKey: ["bots", botId, "memories"] });
  }

  return (
    <div className="p-3 space-y-4 overflow-y-auto h-full">
      <div className="flex items-center gap-2">
        <Search className="h-4 w-4 text-muted-foreground shrink-0" />
        <Input
          placeholder="Search bot memories (FTS5)..."
          value={searchQ}
          onChange={(e) => setSearchQ(e.target.value)}
          data-testid="memory-search-input"
        />
      </div>

      <form onSubmit={handleSave} className="rounded-lg border p-3 space-y-2" data-testid="memory-form">
        <p className="text-xs font-medium flex items-center gap-1.5">
          <Brain className="h-3.5 w-3.5" />
          Add or Update Memory
        </p>
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <Input
            placeholder="Key (e.g. deploy_notes)"
            value={keyInput}
            onChange={(e) => setKeyInput(e.target.value)}
            required
          />
          <Input
            placeholder="Tags (comma-separated)"
            value={tagsInput}
            onChange={(e) => setTagsInput(e.target.value)}
          />
        </div>
        <Textarea
          rows={2}
          placeholder="Durable fact or preference..."
          value={contentInput}
          onChange={(e) => setContentInput(e.target.value)}
          required
        />
        <Button type="submit" size="sm" disabled={saving}>
          <Plus className="h-3.5 w-3.5" />
          Save Memory
        </Button>
      </form>

      <div className="space-y-2" data-testid="memory-list">
        {(query.data ?? []).length === 0 ? (
          <p className="text-xs text-muted-foreground text-center py-6">
            No persistent memories found.
          </p>
        ) : (
          (query.data ?? []).map((m) => {
            let tags: string[] = [];
            try {
              tags = JSON.parse(m.tags_json || "[]");
            } catch {
              tags = [];
            }
            return (
              <div key={m.id} className="rounded-lg border p-3 space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                  <code className="text-xs font-semibold">{m.key}</code>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="h-7 w-7"
                    aria-label={`Delete memory ${m.key}`}
                    onClick={() => void handleDelete(m.key)}
                  >
                    <Trash2 className="h-3.5 w-3.5 text-destructive" />
                  </Button>
                </div>
                <p className="text-xs text-muted-foreground whitespace-pre-wrap break-words">
                  {m.content}
                </p>
                {tags.length > 0 ? (
                  <div className="flex flex-wrap gap-1">
                    {tags.map((t) => (
                      <Badge key={t} variant="outline" className="text-[10px]">
                        {t}
                      </Badge>
                    ))}
                  </div>
                ) : null}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
