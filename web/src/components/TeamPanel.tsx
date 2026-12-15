import { useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AtSign,
  Download,
  ExternalLink,
  FileText,
  Folder,
  FolderPlus,
  Pencil,
  Plus,
  RefreshCw,
  Save,
  Trash2,
  Upload,
  UserMinus,
  UserPlus,
} from "lucide-react";
import {
  api,
  extractErrorMessage,
  type BotResponse,
  type FileEntry,
  type TeamResponse,
} from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";

function StatusDot({ status, provider }: { status?: string; provider?: string }) {
  const isDisabled = provider === "none" || status === "disabled";
  const color = isDisabled
    ? "bg-sky-500/60"
    : status === "running"
      ? "bg-emerald-500"
      : status === "creating" || status === "starting"
        ? "bg-amber-500 animate-pulse"
        : status === "error"
          ? "bg-amber-500"
          : "bg-muted-foreground/40";
  return <span className={`inline-block h-2 w-2 rounded-full shrink-0 ${color}`} />;
}

export function TeamMembersPanel({
  team,
  allBots,
  onMentionHandle,
  onOpenBot,
  onEditTeam,
}: {
  team: TeamResponse;
  allBots: BotResponse[];
  onMentionHandle: (handle: string) => void;
  onOpenBot: (botId: string) => void;
  onEditTeam: (team: TeamResponse) => void;
}) {
  const qc = useQueryClient();
  const [addBotId, setAddBotId] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const memberIds = new Set(team.bot_ids);
  const availableBots = allBots.filter((b) => !memberIds.has(b.id));

  async function handleAddMember() {
    if (!addBotId || busy) return;
    setBusy(true);
    setErr(null);
    try {
      const { error } = await api.POST("/api/teams/{id}/members", {
        params: { path: { id: team.id } },
        body: { bot_id: addBotId },
      });
      if (error) {
        setErr(await extractErrorMessage(error, "Failed to add member"));
        return;
      }
      setAddBotId("");
      await qc.invalidateQueries({ queryKey: ["teams"] });
    } finally {
      setBusy(false);
    }
  }

  async function handleRemoveMember(botId: string) {
    if (busy) return;
    setBusy(true);
    setErr(null);
    try {
      const { error } = await api.DELETE("/api/teams/{id}/members/{bot_id}", {
        params: { path: { id: team.id, bot_id: botId } },
      });
      if (error) {
        setErr(await extractErrorMessage(error, "Failed to remove member"));
        return;
      }
      await qc.invalidateQueries({ queryKey: ["teams"] });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="p-3 space-y-3 h-full overflow-y-auto" data-testid="team-members-panel">
      {/* Team Summary Card */}
      <div className="rounded-lg border p-3 bg-card space-y-2">
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0">
            <h3 className="text-sm font-semibold truncate">{team.name}</h3>
            {team.description ? (
              <p className="text-xs text-muted-foreground mt-0.5 break-words">{team.description}</p>
            ) : null}
          </div>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs shrink-0"
            onClick={() => onEditTeam(team)}
            data-testid="team-panel-edit-btn"
          >
            <Pencil className="h-3 w-3 mr-1" />
            Edit
          </Button>
        </div>
        {team.system_prompt.trim() ? (
          <details className="rounded-md border bg-muted/30 px-2.5 py-1.5 text-xs">
            <summary className="cursor-pointer font-medium text-muted-foreground select-none">
              Shared team instructions
            </summary>
            <p className="mt-1.5 whitespace-pre-wrap text-[11px] text-muted-foreground">
              {team.system_prompt}
            </p>
          </details>
        ) : null}
        <div className="flex items-center gap-1.5 pt-0.5">
          <Button
            type="button"
            size="sm"
            variant="secondary"
            className="h-7 text-xs"
            onClick={() => onMentionHandle("all")}
            data-testid="mention-all-btn"
          >
            <AtSign className="h-3 w-3 mr-1" />
            Mention @all
          </Button>
          <span className="text-[11px] text-muted-foreground">
            {team.bots.length} {team.bots.length === 1 ? "bot" : "bots"}
          </span>
        </div>
      </div>

      {/* Add Member */}
      {availableBots.length > 0 ? (
        <div className="flex items-center gap-1.5">
          <Select
            value={addBotId}
            onChange={(e) => setAddBotId(e.target.value)}
            className="flex-1 h-8 text-xs"
            data-testid="add-team-member-select"
          >
            <option value="">Add a bot to this team...</option>
            {availableBots.map((b) => (
              <option key={b.id} value={b.id}>
                {b.name} (@{b.slug})
              </option>
            ))}
          </Select>
          <Button
            type="button"
            size="sm"
            className="h-8 text-xs shrink-0"
            disabled={!addBotId || busy}
            onClick={() => void handleAddMember()}
            data-testid="add-team-member-btn"
          >
            <UserPlus className="h-3.5 w-3.5 mr-1" />
            Add
          </Button>
        </div>
      ) : null}

      {err ? <p className="text-xs text-destructive">{err}</p> : null}

      {/* Member List */}
      <div className="space-y-2">
        {team.bots.length === 0 ? (
          <p className="text-xs text-muted-foreground text-center py-6 rounded-lg border">
            No bots in this team. Add a bot above to start collaborating.
          </p>
        ) : (
          team.bots.map((bot) => (
            <div
              key={bot.id}
              className="rounded-lg border p-2.5 bg-card/60 space-y-2"
              data-testid={`team-member-card-${bot.id}`}
            >
              <div className="flex items-start justify-between gap-2">
                <div className="min-w-0 space-y-0.5">
                  <div className="flex items-center gap-1.5 min-w-0">
                    <StatusDot status={bot.sandbox_state} provider={bot.sandbox_provider} />
                    <span className="text-xs font-semibold truncate">{bot.name}</span>
                    <Badge variant="outline" className="font-mono text-[10px] px-1.5 py-0">
                      @{bot.slug}
                    </Badge>
                  </div>
                  {bot.description ? (
                    <p className="text-[11px] text-muted-foreground break-words">
                      {bot.description}
                    </p>
                  ) : null}
                  <p className="text-[10px] text-muted-foreground">
                    {bot.harness_model || bot.harness_type}
                    {bot.sandbox_provider !== "none" ? ` · Computer: ${bot.sandbox_state}` : ""}
                  </p>
                </div>
              </div>
              <div className="flex items-center gap-1.5">
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  className="h-6 px-2 text-[11px]"
                  onClick={() => onMentionHandle(bot.slug)}
                  data-testid={`mention-bot-btn-${bot.slug}`}
                >
                  <AtSign className="h-3 w-3 mr-0.5" />
                  Mention
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-6 px-2 text-[11px]"
                  onClick={() => onOpenBot(bot.id)}
                  data-testid={`open-member-bot-btn-${bot.id}`}
                >
                  <ExternalLink className="h-3 w-3 mr-1" />
                  Open Bot
                </Button>
                <div className="flex-1" />
                <Button
                  type="button"
                  size="icon"
                  variant="ghost"
                  className="h-6 w-6 text-muted-foreground hover:text-destructive"
                  aria-label={`Remove ${bot.name} from team`}
                  title={`Remove ${bot.name} from team`}
                  disabled={busy}
                  onClick={() => void handleRemoveMember(bot.id)}
                  data-testid={`remove-member-btn-${bot.id}`}
                >
                  <UserMinus className="h-3 w-3" />
                </Button>
              </div>
            </div>
          ))
        )}
      </div>
    </div>
  );
}

export function TeamFilesPanel({ teamId }: { teamId: string }) {
  const qc = useQueryClient();
  const [cwd, setCwd] = useState("");
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [fileContent, setFileContent] = useState("");
  const [newName, setNewName] = useState("");
  const [saving, setSaving] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const uploadInputRef = useRef<HTMLInputElement>(null);

  const filesQuery = useQuery({
    queryKey: ["teams", teamId, "files", cwd],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/teams/{id}/files", {
        params: { path: { id: teamId }, query: { path: cwd || undefined } },
      });
      if (error) throw new Error(await extractErrorMessage(error, "Failed to list team files"));
      return (data ?? []) as FileEntry[];
    },
    refetchInterval: 6000,
  });

  async function openEntry(entry: FileEntry) {
    setErr(null);
    if (entry.is_dir) {
      setCwd(entry.path);
      setSelectedPath(null);
      return;
    }
    const resp = await fetch(
      `/api/teams/${teamId}/files/content?path=${encodeURIComponent(entry.path)}`,
      { credentials: "include" },
    );
    if (!resp.ok) {
      setErr("Failed to read file.");
      return;
    }
    const txt = await resp.text();
    setSelectedPath(entry.path);
    setFileContent(txt);
  }

  async function handleSaveFile() {
    if (!selectedPath) return;
    setSaving(true);
    setErr(null);
    try {
      const resp = await fetch(
        `/api/teams/${teamId}/files/content?path=${encodeURIComponent(selectedPath)}`,
        {
          method: "PUT",
          credentials: "include",
          headers: { "Content-Type": "application/octet-stream" },
          body: fileContent,
        },
      );
      if (!resp.ok) {
        setErr("Failed to save file.");
        return;
      }
      await qc.invalidateQueries({ queryKey: ["teams", teamId, "files"] });
    } finally {
      setSaving(false);
    }
  }

  async function handleCreateFile(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = newName.trim().replace(/^\/+/, "");
    if (!trimmed) return;
    setErr(null);
    const fullPath = cwd ? `${cwd}/${trimmed}` : trimmed;
    const resp = await fetch(
      `/api/teams/${teamId}/files/content?path=${encodeURIComponent(fullPath)}`,
      {
        method: "PUT",
        credentials: "include",
        headers: { "Content-Type": "application/octet-stream" },
        body: "",
      },
    );
    if (!resp.ok) {
      setErr("Failed to create file.");
      return;
    }
    setNewName("");
    setSelectedPath(fullPath);
    setFileContent("");
    await qc.invalidateQueries({ queryKey: ["teams", teamId, "files"] });
  }

  async function handleCreateFolder() {
    const trimmed = newName.trim().replace(/^\/+/, "");
    if (!trimmed) return;
    setErr(null);
    const fullPath = cwd ? `${cwd}/${trimmed}` : trimmed;
    const { error } = await api.POST("/api/teams/{id}/files/mkdir", {
      params: { path: { id: teamId } },
      body: { path: fullPath },
    });
    if (error) {
      setErr(await extractErrorMessage(error, "Failed to create folder"));
      return;
    }
    setNewName("");
    await qc.invalidateQueries({ queryKey: ["teams", teamId, "files"] });
  }

  async function handleUploadFiles(e: React.ChangeEvent<HTMLInputElement>) {
    const files = e.target.files;
    if (!files || files.length === 0) return;
    setUploading(true);
    setErr(null);
    try {
      for (const file of Array.from(files)) {
        const fullPath = cwd ? `${cwd}/${file.name}` : file.name;
        const resp = await fetch(
          `/api/teams/${teamId}/files/content?path=${encodeURIComponent(fullPath)}`,
          {
            method: "PUT",
            credentials: "include",
            headers: { "Content-Type": "application/octet-stream" },
            body: await file.arrayBuffer(),
          },
        );
        if (!resp.ok) {
          setErr(`Failed to upload ${file.name}`);
          break;
        }
      }
      await qc.invalidateQueries({ queryKey: ["teams", teamId, "files"] });
    } finally {
      setUploading(false);
      e.target.value = "";
    }
  }

  async function handleDelete(path: string) {
    setErr(null);
    const { error } = await api.DELETE("/api/teams/{id}/files", {
      params: { path: { id: teamId }, query: { path } },
    });
    if (error) {
      setErr(await extractErrorMessage(error, "Failed to delete"));
      return;
    }
    if (selectedPath === path) {
      setSelectedPath(null);
      setFileContent("");
    }
    await qc.invalidateQueries({ queryKey: ["teams", teamId, "files"] });
  }

  const breadcrumbs = cwd ? cwd.split("/").filter(Boolean) : [];
  const entries = filesQuery.data ?? [];

  return (
    <div className="p-3 space-y-3 h-full overflow-y-auto" data-testid="team-files-panel">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1 text-xs font-mono text-muted-foreground min-w-0 overflow-x-auto">
          <button
            type="button"
            className="hover:underline cursor-pointer shrink-0 font-medium text-foreground"
            onClick={() => {
              setCwd("");
              setSelectedPath(null);
            }}
          >
            shared/
          </button>
          {breadcrumbs.map((seg, idx) => (
            <span key={`${seg}-${idx}`} className="flex items-center gap-1 shrink-0">
              <span>/</span>
              <button
                type="button"
                className="hover:underline cursor-pointer"
                onClick={() => {
                  setCwd(breadcrumbs.slice(0, idx + 1).join("/"));
                  setSelectedPath(null);
                }}
              >
                {seg}
              </button>
            </span>
          ))}
        </div>
        <div className="flex items-center gap-1 shrink-0">
          <input
            ref={uploadInputRef}
            type="file"
            multiple
            className="hidden"
            onChange={(e) => void handleUploadFiles(e)}
          />
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 px-2 text-xs"
            disabled={uploading}
            onClick={() => uploadInputRef.current?.click()}
            data-testid="team-file-upload-btn"
          >
            <Upload className="h-3 w-3 mr-1" />
            {uploading ? "Uploading..." : "Upload"}
          </Button>
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7"
            onClick={() => void qc.invalidateQueries({ queryKey: ["teams", teamId, "files"] })}
            aria-label="Refresh team files"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </Button>
        </div>
      </div>

      <p className="text-[11px] text-muted-foreground">
        Shared workspace accessible by every bot in this team via{" "}
        <code className="rounded bg-muted px-1 py-0.5">team_file_*</code> tools.
      </p>

      <form onSubmit={handleCreateFile} className="flex gap-1.5">
        <Input
          placeholder="New file or folder (e.g. spec.md)"
          value={newName}
          onChange={(e) => setNewName(e.target.value)}
          className="h-8 text-xs"
          data-testid="team-new-file-input"
        />
        <Button type="submit" size="sm" className="h-8 text-xs shrink-0" data-testid="team-new-file-btn">
          <Plus className="h-3.5 w-3.5 mr-0.5" />
          File
        </Button>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="h-8 text-xs shrink-0"
          onClick={() => void handleCreateFolder()}
          data-testid="team-new-folder-btn"
        >
          <FolderPlus className="h-3.5 w-3.5" />
        </Button>
      </form>

      {err ? <p className="text-xs text-destructive">{err}</p> : null}

      <div className="divide-y rounded-lg border max-h-56 overflow-y-auto" data-testid="team-files-list">
        {entries.length === 0 ? (
          <p className="p-4 text-xs text-muted-foreground text-center">
            No shared files yet. Bots or users can create or upload files here.
          </p>
        ) : (
          entries.map((entry) => (
            <div
              key={entry.path}
              className={`flex items-center justify-between gap-2 px-3 py-2 text-xs hover:bg-accent/40 ${
                selectedPath === entry.path ? "bg-accent/60" : ""
              }`}
            >
              <button
                type="button"
                className="flex items-center gap-2 min-w-0 flex-1 text-left cursor-pointer"
                onClick={() => void openEntry(entry)}
                data-testid={`team-file-item-${entry.path}`}
              >
                {entry.is_dir ? (
                  <Folder className="h-3.5 w-3.5 shrink-0 text-amber-500" />
                ) : (
                  <FileText className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                )}
                <span className="truncate font-mono">{entry.name}</span>
                {!entry.is_dir ? (
                  <span className="text-muted-foreground shrink-0">{entry.size} B</span>
                ) : null}
              </button>
              <div className="flex items-center gap-1 shrink-0">
                {!entry.is_dir ? (
                  <a
                    href={`/api/teams/${teamId}/files/content?path=${encodeURIComponent(entry.path)}`}
                    download={entry.name}
                    className="p-1 hover:text-primary"
                    aria-label={`Download ${entry.name}`}
                  >
                    <Download className="h-3.5 w-3.5" />
                  </a>
                ) : null}
                <Button
                  type="button"
                  size="icon"
                  variant="ghost"
                  className="h-6 w-6"
                  aria-label={`Delete ${entry.name}`}
                  onClick={() => void handleDelete(entry.path)}
                >
                  <Trash2 className="h-3.5 w-3.5 text-destructive" />
                </Button>
              </div>
            </div>
          ))
        )}
      </div>

      {selectedPath ? (
        <div className="rounded-lg border p-3 space-y-2 bg-card">
          <div className="flex items-center justify-between gap-2">
            <code className="text-xs font-medium truncate">{selectedPath}</code>
            <Button
              type="button"
              size="sm"
              className="h-7 text-xs"
              onClick={() => void handleSaveFile()}
              disabled={saving}
              data-testid="team-file-save-btn"
            >
              <Save className="h-3.5 w-3.5 mr-1" />
              {saving ? "Saving..." : "Save"}
            </Button>
          </div>
          <Textarea
            rows={8}
            className="font-mono text-xs"
            value={fileContent}
            onChange={(e) => setFileContent(e.target.value)}
            data-testid="team-file-editor-textarea"
          />
        </div>
      ) : null}
    </div>
  );
}
