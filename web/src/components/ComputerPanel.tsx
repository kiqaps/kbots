import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { FitAddon } from "@xterm/addon-fit";
import { Terminal as XTerm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import {
  Clock,
  Download,
  FileText,
  Folder,
  Loader2,
  Monitor,
  MonitorOff,
  Play,
  Plus,
  Power,
  RefreshCw,
  RotateCcw,
  Save,
  Settings2,
  Square,
  Terminal as TerminalIcon,
  Trash2,
} from "lucide-react";
import { api, buildWsUrl, type FileEntry } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Textarea } from "@/components/ui/textarea";

function formatIdleDuration(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins} min`;
  const hrs = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem > 0 ? `${hrs}h ${rem}m` : `${hrs} hr`;
}

function formatShutdownEta(iso: string): string {
  const diffMs = Date.parse(iso) - Date.now();
  if (!Number.isFinite(diffMs) || diffMs <= 30_000) return "soon";
  const mins = Math.ceil(diffMs / 60_000);
  if (mins < 60) return `in ~${mins}m`;
  const hrs = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem > 0 ? `in ~${hrs}h ${rem}m` : `in ~${hrs}h`;
}

function ScreenView({
  botId,
  agentTurnActive,
  suspended = false,
  onStreamClosed,
}: {
  botId: string;
  agentTurnActive: boolean;
  suspended?: boolean;
  onStreamClosed?: () => void;
}) {
  const [imgUrl, setImgUrl] = useState<string | null>(null);
  const [connected, setConnected] = useState(false);
  const [typeText, setTypeText] = useState("");
  const [inputErr, setInputErr] = useState<string | null>(null);
  const urlRef = useRef<string | null>(null);
  const onClosedRef = useRef(onStreamClosed);
  onClosedRef.current = onStreamClosed;

  useEffect(() => {
    if (suspended) {
      setConnected(false);
      return;
    }
    let ws: WebSocket | null = null;
    let closed = false;

    function connect() {
      if (closed) return;
      ws = new WebSocket(buildWsUrl(`/api/bots/${botId}/sandbox/screen/stream`));
      ws.binaryType = "blob";
      ws.onopen = () => setConnected(true);
      ws.onmessage = (ev) => {
        if (ev.data instanceof Blob) {
          const nextUrl = URL.createObjectURL(ev.data);
          if (urlRef.current) URL.revokeObjectURL(urlRef.current);
          urlRef.current = nextUrl;
          setImgUrl(nextUrl);
        }
      };
      ws.onclose = () => {
        setConnected(false);
        if (!closed) {
          // Refresh sandbox status instead of blindly reconnecting and waking a stopped sandbox.
          onClosedRef.current?.();
        }
      };
    }

    connect();
    return () => {
      closed = true;
      ws?.close();
      if (urlRef.current) {
        URL.revokeObjectURL(urlRef.current);
        urlRef.current = null;
      }
    };
  }, [botId, suspended]);

  async function sendInput(payload: Record<string, unknown>) {
    setInputErr(null);
    const resp = await fetch(`/api/bots/${botId}/sandbox/screen/input`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      credentials: "include",
      body: JSON.stringify(payload),
    });
    if (!resp.ok) {
      const body = (await resp.json().catch(() => ({}))) as { error?: string };
      setInputErr(body.error ?? `Input rejected (${resp.status})`);
    }
  }

  function handleImageClick(e: React.MouseEvent<HTMLImageElement>) {
    if (agentTurnActive) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = Math.round(((e.clientX - rect.left) / rect.width) * 1280);
    const y = Math.round(((e.clientY - rect.top) / rect.height) * 800);
    void sendInput({ type: "click", x, y });
  }

  async function handleTypeSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!typeText) return;
    await sendInput({ type: "type_text", text: typeText });
    setTypeText("");
  }

  return (
    <div className="space-y-3">
      <div className="relative rounded-lg border bg-slate-950 overflow-hidden aspect-[16/10] flex items-center justify-center">
        {imgUrl ? (
          <img
            src={imgUrl}
            alt="Bot Computer live desktop"
            onClick={handleImageClick}
            className={`w-full h-full object-contain ${agentTurnActive ? "cursor-not-allowed" : "cursor-crosshair"}`}
            data-testid="computer-screen-img"
          />
        ) : (
          <p className="text-xs text-slate-400">
            {connected ? "Waiting for desktop frame..." : "Connecting to Bot Computer stream..."}
          </p>
        )}
        {agentTurnActive ? (
          <div className="absolute top-2 right-2 rounded-md bg-amber-500/90 px-2 py-0.5 text-[11px] font-medium text-slate-950">
            Agent controlling Computer
          </div>
        ) : null}
      </div>

      <form onSubmit={handleTypeSubmit} className="flex gap-2">
        <Input
          placeholder={
            agentTurnActive
              ? "Input locked while agent turn is active..."
              : "Type text into Bot Computer..."
          }
          value={typeText}
          onChange={(e) => setTypeText(e.target.value)}
          disabled={agentTurnActive}
          data-testid="screen-type-input"
        />
        <Button type="submit" size="sm" disabled={agentTurnActive || !typeText}>
          Send
        </Button>
      </form>
      {inputErr ? <p className="text-xs text-destructive">{inputErr}</p> : null}
    </div>
  );
}

function TerminalView({ botId }: { botId: string }) {
  const containerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const term = new XTerm({
      cursorBlink: true,
      fontSize: 13,
      theme: {
        background: "#0b1120",
        foreground: "#e2e8f0",
      },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    try {
      fit.fit();
    } catch {
      // ignore initial layout fit error
    }

    const ws = new WebSocket(
      buildWsUrl(`/api/bots/${botId}/sandbox/terminal?cols=${term.cols}&rows=${term.rows}`),
    );
    ws.binaryType = "arraybuffer";

    ws.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        term.write(new Uint8Array(ev.data));
      } else if (typeof ev.data === "string") {
        term.write(ev.data);
      }
    };

    const disp = term.onData((data) => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: "input", data }));
      }
    });

    const ro = new ResizeObserver(() => {
      try {
        fit.fit();
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
        }
      } catch {
        // ignore hidden container resize
      }
    });
    ro.observe(el);

    return () => {
      ro.disconnect();
      disp.dispose();
      ws.close();
      term.dispose();
    };
  }, [botId]);

  return (
    <div
      ref={containerRef}
      className="h-72 sm:h-80 w-full rounded-lg border bg-[#0b1120] overflow-hidden p-1"
      data-testid="computer-terminal"
    />
  );
}

function FilesView({ botId }: { botId: string }) {
  const qc = useQueryClient();
  const [cwd, setCwd] = useState("");
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [fileContent, setFileContent] = useState("");
  const [newFileName, setNewFileName] = useState("");
  const [saving, setSaving] = useState(false);

  const filesQuery = useQuery({
    queryKey: ["bots", botId, "files", cwd],
    queryFn: async () => {
      const { data } = await api.GET("/api/bots/{id}/sandbox/files", {
        params: { path: { id: botId }, query: { path: cwd } },
      });
      return data ?? [];
    },
  });

  async function openFile(entry: FileEntry) {
    if (entry.is_dir) {
      setCwd(entry.path);
      setSelectedPath(null);
      return;
    }
    const resp = await fetch(
      `/api/bots/${botId}/sandbox/files/content?path=${encodeURIComponent(entry.path)}`,
      { credentials: "include" },
    );
    if (resp.ok) {
      setSelectedPath(entry.path);
      setFileContent(await resp.text());
    }
  }

  async function handleSaveFile() {
    if (!selectedPath) return;
    setSaving(true);
    try {
      await fetch(
        `/api/bots/${botId}/sandbox/files/content?path=${encodeURIComponent(selectedPath)}`,
        {
          method: "PUT",
          credentials: "include",
          body: fileContent,
        },
      );
      await qc.invalidateQueries({ queryKey: ["bots", botId, "files"] });
    } finally {
      setSaving(false);
    }
  }

  async function handleCreateFile(e: React.FormEvent) {
    e.preventDefault();
    const name = newFileName.trim();
    if (!name) return;
    const full = cwd ? `${cwd}/${name}` : name;
    await fetch(
      `/api/bots/${botId}/sandbox/files/content?path=${encodeURIComponent(full)}`,
      {
        method: "PUT",
        credentials: "include",
        body: "",
      },
    );
    setNewFileName("");
    setSelectedPath(full);
    setFileContent("");
    await qc.invalidateQueries({ queryKey: ["bots", botId, "files"] });
  }

  async function handleDelete(path: string) {
    await api.DELETE("/api/bots/{id}/sandbox/files", {
      params: { path: { id: botId }, query: { path } },
    });
    if (selectedPath === path) {
      setSelectedPath(null);
      setFileContent("");
    }
    await qc.invalidateQueries({ queryKey: ["bots", botId, "files"] });
  }

  const breadcrumbs = cwd ? cwd.split("/").filter(Boolean) : [];

  return (
    <div className="space-y-3" data-testid="computer-files">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1 text-xs font-mono overflow-x-auto">
          <button
            type="button"
            className="hover:underline text-primary cursor-pointer"
            onClick={() => setCwd("")}
          >
            /home/cua/workspace
          </button>
          {breadcrumbs.map((seg, idx) => (
            <span key={seg + idx} className="flex items-center gap-1">
              <span>/</span>
              <button
                type="button"
                className="hover:underline cursor-pointer"
                onClick={() => setCwd(breadcrumbs.slice(0, idx + 1).join("/"))}
              >
                {seg}
              </button>
            </span>
          ))}
        </div>
        <Button
          size="sm"
          variant="ghost"
          onClick={() => void qc.invalidateQueries({ queryKey: ["bots", botId, "files"] })}
          aria-label="Refresh files"
        >
          <RefreshCw className="h-3.5 w-3.5" />
        </Button>
      </div>

      <form onSubmit={handleCreateFile} className="flex gap-2">
        <Input
          placeholder="New file name (e.g. notes.txt)"
          value={newFileName}
          onChange={(e) => setNewFileName(e.target.value)}
          data-testid="new-file-input"
        />
        <Button type="submit" size="sm">
          <Plus className="h-3.5 w-3.5" />
          New File
        </Button>
      </form>

      <div className="divide-y rounded-lg border max-h-48 overflow-y-auto">
        {(filesQuery.data ?? []).length === 0 ? (
          <p className="p-3 text-xs text-muted-foreground text-center">Empty directory</p>
        ) : (
          (filesQuery.data ?? []).map((entry) => (
            <div
              key={entry.path}
              className="flex items-center justify-between gap-2 px-3 py-2 text-xs hover:bg-accent/40"
            >
              <button
                type="button"
                className="flex items-center gap-2 min-w-0 flex-1 text-left cursor-pointer"
                onClick={() => void openFile(entry)}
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
                    href={`/api/bots/${botId}/sandbox/files/content?path=${encodeURIComponent(entry.path)}`}
                    download={entry.name}
                    className="p-1 hover:text-primary"
                    aria-label={`Download ${entry.name}`}
                  >
                    <Download className="h-3.5 w-3.5" />
                  </a>
                ) : null}
                <Button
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
        <div className="rounded-lg border p-3 space-y-2">
          <div className="flex items-center justify-between gap-2">
            <code className="text-xs font-medium truncate">{selectedPath}</code>
            <Button size="sm" onClick={() => void handleSaveFile()} disabled={saving}>
              <Save className="h-3.5 w-3.5" />
              {saving ? "Saving..." : "Save"}
            </Button>
          </div>
          <Textarea
            rows={5}
            className="font-mono text-xs"
            value={fileContent}
            onChange={(e) => setFileContent(e.target.value)}
            data-testid="file-editor-textarea"
          />
        </div>
      ) : null}
    </div>
  );
}

export function ComputerPanel({
  botId,
  suspendLive = false,
  onOpenSystemSettings,
  onEditBot,
}: {
  botId: string;
  suspendLive?: boolean;
  onOpenSystemSettings?: () => void;
  onEditBot?: () => void;
}) {
  const qc = useQueryClient();
  const [busy, setBusy] = useState(false);

  const statusQuery = useQuery({
    queryKey: ["bots", botId, "sandbox"],
    enabled: !suspendLive,
    refetchInterval: suspendLive ? false : 4000,
    queryFn: async ({ signal }) => {
      const { data } = await api.GET("/api/bots/{id}/sandbox", {
        params: { path: { id: botId } },
        signal,
      });
      return data;
    },
  });

  async function runAction(action: "start" | "stop" | "restart") {
    setBusy(true);
    try {
      if (action === "start") {
        await api.POST("/api/bots/{id}/sandbox/start", { params: { path: { id: botId } } });
      } else if (action === "stop") {
        await api.POST("/api/bots/{id}/sandbox/stop", { params: { path: { id: botId } } });
      } else {
        await api.POST("/api/bots/{id}/sandbox/restart", { params: { path: { id: botId } } });
      }
      await qc.invalidateQueries({ queryKey: ["bots", botId, "sandbox"] });
      await qc.invalidateQueries({ queryKey: ["bots"] });
    } finally {
      setBusy(false);
    }
  }

  const st = statusQuery.data;
  const isDisabled = st?.provider === "none" || st?.state === "disabled";
  const isErrored = st?.state === "error";
  const isCreating = st?.state === "creating";
  const isSleeping =
    !isDisabled &&
    !isErrored &&
    !isCreating &&
    Boolean(st) &&
    st?.state !== "running";

  const providerLabel =
    st?.provider === "none"
      ? "Disabled"
      : st?.provider === "docker_cua"
        ? "Docker Cua"
        : "Emulator Cua";

  const sandboxProbeQuery = useQuery({
    queryKey: ["system", "sandboxes"],
    enabled: st?.provider === "docker_cua" && st?.state === "creating",
    refetchInterval: 2000,
    queryFn: async () => (await api.GET("/api/system/sandboxes")).data ?? null,
  });

  const idleStatusLabel =
    st?.state === "running"
      ? st.agent_turn_active || (st.active_leases ?? 0) > 0
        ? "Active"
        : st.idle_shutdown_at
          ? `Auto-stops ${formatShutdownEta(st.idle_shutdown_at)}`
          : typeof st.idle_timeout_secs === "number"
            ? `Auto-stops after ${formatIdleDuration(st.idle_timeout_secs)}`
            : "Always on"
      : null;

  return (
    <div className="p-3 space-y-3 h-full overflow-y-auto">
      {/* Sandbox Status Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border p-2.5 bg-card">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <Badge
            variant={
              st?.state === "running"
                ? "success"
                : st?.state === "error"
                  ? "destructive"
                  : "secondary"
            }
            data-testid="sandbox-state-badge"
          >
            {st?.state ?? "loading"}
          </Badge>
          <Badge variant="outline">{providerLabel}</Badge>
          {idleStatusLabel ? (
            <span
              className="inline-flex items-center gap-1 text-[11px] text-muted-foreground"
              data-testid="sandbox-idle-indicator"
            >
              <Clock className="h-3 w-3 shrink-0" />
              {idleStatusLabel}
            </span>
          ) : null}
        </div>
        {!isDisabled ? (
          <div className="flex items-center gap-1">
            <Button
              size="sm"
              variant="outline"
              disabled={busy || !st}
              onClick={() => void runAction("start")}
            >
              <Play className="h-3.5 w-3.5" />
              Start
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={busy || !st || isSleeping}
              onClick={() => void runAction("stop")}
            >
              <Square className="h-3.5 w-3.5" />
              Stop
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={busy || !st}
              onClick={() => void runAction("restart")}
            >
              <RotateCcw className="h-3.5 w-3.5" />
            </Button>
          </div>
        ) : null}
      </div>

      {!isDisabled && isCreating ? (
        <div
          className="rounded-lg border border-sky-500/40 bg-sky-500/10 p-2.5 text-xs space-y-1.5"
          data-testid="sandbox-creating-banner"
        >
          <div className="flex items-center gap-2 font-medium text-sky-900 dark:text-sky-200">
            <Loader2 className="h-3.5 w-3.5 animate-spin shrink-0" />
            <span>
              {sandboxProbeQuery.data?.pull_in_progress
                ? "Pulling Cua sandbox image..."
                : "Starting Bot Computer sandbox..."}
            </span>
          </div>
          <p className="text-muted-foreground break-words">
            {sandboxProbeQuery.data?.pull_in_progress
              ? (sandboxProbeQuery.data.pull_status ??
                "Downloading image layers. This only happens once.")
              : "First start automatically pulls the Cua image if it is not present locally."}
          </p>
          {sandboxProbeQuery.data?.pull_in_progress &&
          typeof sandboxProbeQuery.data.pull_progress_pct === "number" ? (
            <div className="h-1.5 w-full rounded-full bg-sky-950/15 dark:bg-sky-200/15 overflow-hidden">
              <div
                className="h-full bg-sky-600 dark:bg-sky-400 transition-all duration-300"
                style={{ width: `${sandboxProbeQuery.data.pull_progress_pct}%` }}
              />
            </div>
          ) : null}
        </div>
      ) : null}

      {isDisabled ? (
        <div
          className="rounded-lg border border-dashed bg-muted/20 p-6 text-center space-y-3"
          data-testid="computer-disabled-state"
        >
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-xl bg-muted text-muted-foreground">
            <MonitorOff className="h-5 w-5" />
          </div>
          <div className="space-y-1">
            <p className="text-sm font-medium">Bot Computer is not enabled</p>
            <p className="text-xs text-muted-foreground">
              Computer is an optional capability. Chat, memory, routines, and integrations work
              without it. Enable Docker Cua or Emulator Cua in Bot Settings whenever you need a
              Linux desktop, terminal, or workspace files.
            </p>
          </div>
          {onEditBot ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={onEditBot}
              data-testid="computer-enable-bot-settings-btn"
            >
              <Settings2 className="h-3.5 w-3.5 mr-1.5" />
              Configure in Bot Settings
            </Button>
          ) : null}
        </div>
      ) : isErrored ? (
        <div
          className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-xs space-y-2.5 break-words"
          data-testid="sandbox-error-banner"
        >
          <div className="space-y-1">
            <p className="font-medium text-amber-900 dark:text-amber-200">
              Bot Computer is currently unavailable
            </p>
            <p className="text-destructive font-medium">
              {st?.error_message ?? "Failed to start the sandbox container."}
            </p>
            <p className="text-muted-foreground">
              Chat, memory, routines, and integrations continue working without the Computer.
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant="secondary"
              className="h-7 px-2.5 text-xs"
              disabled={busy}
              onClick={() => void runAction("start")}
            >
              <Play className="h-3 w-3 mr-1" />
              Retry Start
            </Button>
            {onEditBot ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2.5 text-xs"
                onClick={onEditBot}
              >
                <Settings2 className="h-3 w-3 mr-1" />
                Bot Settings
              </Button>
            ) : null}
            {onOpenSystemSettings ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2.5 text-xs"
                onClick={onOpenSystemSettings}
              >
                Open System Settings
              </Button>
            ) : null}
          </div>
        </div>
      ) : !st ? (
        <p className="p-4 text-xs text-muted-foreground text-center">
          Checking Bot Computer status...
        </p>
      ) : isCreating ? null : isSleeping ? (
        <div
          className="rounded-lg border border-dashed bg-muted/20 p-6 text-center space-y-3"
          data-testid="computer-sleeping-state"
        >
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-xl bg-muted text-muted-foreground">
            <Power className="h-5 w-5" />
          </div>
          <div className="space-y-1">
            <p className="text-sm font-medium">Bot Computer is powered off</p>
            <p className="text-xs text-muted-foreground">
              To save resources, the Computer shuts down when idle and wakes automatically whenever
              the bot needs desktop, terminal, or workspace file tools. Your workspace files stay
              preserved.
            </p>
            <p
              className="text-[11px] text-muted-foreground pt-0.5"
              data-testid="computer-idle-policy"
            >
              {typeof st.idle_timeout_secs === "number"
                ? `Auto-shutdown after ${formatIdleDuration(st.idle_timeout_secs)} of inactivity`
                : "Auto-shutdown disabled (stays running once started)"}
            </p>
          </div>
          <div className="flex flex-wrap items-center justify-center gap-2">
            <Button
              type="button"
              size="sm"
              disabled={busy}
              onClick={() => void runAction("start")}
              data-testid="computer-wake-btn"
            >
              {busy ? (
                <Loader2 className="h-3.5 w-3.5 mr-1.5 animate-spin" />
              ) : (
                <Play className="h-3.5 w-3.5 mr-1.5" />
              )}
              {busy ? "Starting..." : "Start Computer"}
            </Button>
            {onEditBot ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={onEditBot}
                data-testid="computer-idle-settings-btn"
              >
                <Settings2 className="h-3.5 w-3.5 mr-1.5" />
                Idle Settings
              </Button>
            ) : null}
          </div>
        </div>
      ) : (
        <Tabs defaultValue="screen">
          <TabsList className="w-full grid grid-cols-3">
            <TabsTrigger value="screen" data-testid="computer-tab-screen">
              <Monitor className="h-3.5 w-3.5 mr-1.5" />
              Screen
            </TabsTrigger>
            <TabsTrigger value="terminal" data-testid="computer-tab-terminal">
              <TerminalIcon className="h-3.5 w-3.5 mr-1.5" />
              Terminal
            </TabsTrigger>
            <TabsTrigger value="files" data-testid="computer-tab-files">
              <Folder className="h-3.5 w-3.5 mr-1.5" />
              Files
            </TabsTrigger>
          </TabsList>

          <TabsContent value="screen">
            <ScreenView
              botId={botId}
              agentTurnActive={Boolean(st.agent_turn_active)}
              suspended={suspendLive}
              onStreamClosed={() => {
                if (suspendLive) return;
                void qc.invalidateQueries({ queryKey: ["bots", botId, "sandbox"] });
                void qc.invalidateQueries({ queryKey: ["bots"] });
              }}
            />
          </TabsContent>
          <TabsContent value="terminal">
            {suspendLive ? null : <TerminalView botId={botId} />}
          </TabsContent>
          <TabsContent value="files">
            <FilesView botId={botId} />
          </TabsContent>
        </Tabs>
      )}
    </div>
  );
}
