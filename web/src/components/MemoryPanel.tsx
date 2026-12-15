import { useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertCircle,
  Brain,
  ChevronDown,
  ChevronRight,
  Layers,
  Loader2,
  Plus,
  RotateCcw,
  Search,
  Settings2,
  Trash2,
  X,
} from "lucide-react";
import {
  api,
  extractErrorMessage,
  type OptMemConfig,
  type OptMemConfigUpdate,
  type WakeItem,
  type ZoomResult,
} from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

const utf8Encoder = new TextEncoder();

function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).length;
}

interface SummaryNodeProps {
  botId: string;
  item: Extract<WakeItem, { kind: "summary" }>;
  depth: number;
  expanded: Record<string, boolean>;
  zoomCache: Record<string, ZoomResult>;
  loadingZoom: Record<string, boolean>;
  forgettingBlock: string | null;
  onToggleZoom: (blockId: string) => void;
  onForget: (blockId: string) => void;
}

function SummaryNode({
  botId,
  item,
  depth,
  expanded,
  zoomCache,
  loadingZoom,
  forgettingBlock,
  onToggleZoom,
  onForget,
}: SummaryNodeProps) {
  const isOpen = !!expanded[item.block_id];
  const isLoading = !!loadingZoom[item.block_id];
  const zoomed = zoomCache[item.block_id];

  return (
    <div
      className="rounded-lg border bg-muted/20"
      style={{ marginLeft: depth > 0 ? Math.min(depth * 12, 36) : 0 }}
      data-testid={`memory-summary-${item.block_id}`}
    >
      <div className="p-2.5 flex items-start gap-1.5 min-w-0">
        <Button
          type="button"
          size="icon"
          variant="ghost"
          className="h-6 w-6 shrink-0 mt-0.5"
          aria-label={isOpen ? `Collapse block ${item.block_id}` : `Zoom into block ${item.block_id}`}
          data-testid={`memory-zoom-${item.block_id}`}
          onClick={() => onToggleZoom(item.block_id)}
        >
          {isLoading ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : isOpen ? (
            <ChevronDown className="h-3.5 w-3.5" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5" />
          )}
        </Button>

        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <code className="text-[11px] font-semibold text-primary">#{item.block_id}</code>
            <Badge variant="outline" className="text-[10px] px-1.5 py-0">
              {item.size} memories
            </Badge>
            {item.pending ? (
              <Badge variant="secondary" className="text-[10px] px-1.5 py-0">
                pending compression
              </Badge>
            ) : null}
          </div>
          {item.summary ? (
            <p className="text-xs text-foreground/90 break-words">{item.summary}</p>
          ) : (
            <p className="text-xs italic text-muted-foreground break-words">
              Summary not built yet — will be compressed via memory_nap.
            </p>
          )}
        </div>

        {!item.pending ? (
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-6 w-6 shrink-0"
            disabled={forgettingBlock === item.block_id}
            aria-label={`Forget summary ${item.block_id}`}
            title="Forget this summary (and its ancestors) so memory_nap rebuilds it; raw memories are preserved."
            data-testid={`memory-forget-${item.block_id}`}
            onClick={() => onForget(item.block_id)}
          >
            {forgettingBlock === item.block_id ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Trash2 className="h-3.5 w-3.5 text-destructive" />
            )}
          </Button>
        ) : null}
      </div>

      {isOpen && zoomed ? (
        <div
          className="px-2.5 pb-2.5 pt-1 space-y-1.5 border-t border-border/60"
          data-testid={`memory-zoom-children-${item.block_id}`}
        >
          {zoomed.children.map((child) =>
            child.kind === "memory" ? (
              <div
                key={`mem-${child.id}`}
                className="rounded-md border bg-background px-2.5 py-1.5 text-xs space-y-0.5 min-w-0"
                data-testid={`memory-entry-${child.id}`}
              >
                <div className="flex items-center gap-2 text-[11px] text-muted-foreground">
                  <code className="font-semibold text-foreground">#{child.id}</code>
                  <span>{child.date}</span>
                </div>
                <p className="break-words text-foreground/90">{child.text}</p>
              </div>
            ) : (
              <SummaryNode
                key={`sum-${child.block_id}`}
                botId={botId}
                item={child}
                depth={depth + 1}
                expanded={expanded}
                zoomCache={zoomCache}
                loadingZoom={loadingZoom}
                forgettingBlock={forgettingBlock}
                onToggleZoom={onToggleZoom}
                onForget={onForget}
              />
            ),
          )}
        </div>
      ) : null}
    </div>
  );
}

export function MemoryPanel({ botId }: { botId: string }) {
  const qc = useQueryClient();
  const [searchInput, setSearchInput] = useState("");
  const [noteInput, setNoteInput] = useState("");
  const [savingNote, setSavingNote] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  // Interactive zoom state
  const [expandedBlocks, setExpandedBlocks] = useState<Record<string, boolean>>({});
  const [zoomCache, setZoomCache] = useState<Record<string, ZoomResult>>({});
  const [loadingZoom, setLoadingZoom] = useState<Record<string, boolean>>({});
  const [forgettingBlock, setForgettingBlock] = useState<string | null>(null);

  // Config editor state
  const [configOpen, setConfigOpen] = useState(false);
  const [wakeLinesInput, setWakeLinesInput] = useState("");
  const [entryCharsInput, setEntryCharsInput] = useState("");
  const [partCharsInput, setPartCharsInput] = useState("");
  const [partLinesInput, setPartLinesInput] = useState("");
  const [savingConfig, setSavingConfig] = useState(false);

  // Reset local inspector state when switching bots
  useEffect(() => {
    setSearchInput("");
    setNoteInput("");
    setActionError(null);
    setExpandedBlocks({});
    setZoomCache({});
    setLoadingZoom({});
    setForgettingBlock(null);
    setConfigOpen(false);
  }, [botId]);

  const wakeQuery = useQuery({
    queryKey: ["bots", botId, "memory", "wake"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/bots/{id}/memory", {
        params: { path: { id: botId } },
      });
      if (error || !data) {
        throw new Error(await extractErrorMessage(error, "Failed to load memory wake view"));
      }
      return data;
    },
  });

  const activeConfig: OptMemConfig | undefined = wakeQuery.data?.config;

  useEffect(() => {
    if (!activeConfig) return;
    setWakeLinesInput(String(activeConfig.wake_lines));
    setEntryCharsInput(String(activeConfig.entry_chars));
    setPartCharsInput(String(activeConfig.part_chars));
    setPartLinesInput(String(activeConfig.part_lines));
  }, [activeConfig]);

  const trimmedSearch = searchInput.trim();
  const recallQuery = useQuery({
    queryKey: ["bots", botId, "memory", "recall", trimmedSearch],
    enabled: trimmedSearch.length > 0,
    retry: false,
    queryFn: async () => {
      const { data, error } = await api.GET("/api/bots/{id}/memory/recall", {
        params: {
          path: { id: botId },
          query: { q: trimmedSearch },
        },
      });
      if (error || !data) {
        throw new Error(await extractErrorMessage(error, "Regex recall search failed"));
      }
      return data;
    },
  });

  const entryLimit = activeConfig?.entry_chars ?? 280;
  const noteTrimmed = noteInput.trim();
  const noteBytes = useMemo(() => utf8ByteLength(noteTrimmed), [noteTrimmed]);
  const noteHasNewline = noteInput.includes("\n") || noteInput.includes("\r");
  const noteOverLimit = noteBytes > entryLimit;

  async function handleAddNote(e: React.FormEvent) {
    e.preventDefault();
    if (!noteTrimmed || noteOverLimit || noteHasNewline) return;
    setSavingNote(true);
    setActionError(null);
    try {
      const { error } = await api.POST("/api/bots/{id}/memory/notes", {
        params: { path: { id: botId } },
        body: { text: noteTrimmed },
      });
      if (error) {
        setActionError(await extractErrorMessage(error, "Failed to save memory note"));
        return;
      }
      setNoteInput("");
      setZoomCache({});
      await qc.invalidateQueries({ queryKey: ["bots", botId, "memory"] });
    } finally {
      setSavingNote(false);
    }
  }

  async function handleToggleZoom(blockId: string) {
    if (expandedBlocks[blockId]) {
      setExpandedBlocks((prev) => ({ ...prev, [blockId]: false }));
      return;
    }
    setActionError(null);
    if (zoomCache[blockId]) {
      setExpandedBlocks((prev) => ({ ...prev, [blockId]: true }));
      return;
    }
    setLoadingZoom((prev) => ({ ...prev, [blockId]: true }));
    try {
      const { data, error } = await api.GET("/api/bots/{id}/memory/zoom/{block_id}", {
        params: { path: { id: botId, block_id: blockId } },
      });
      if (error || !data) {
        setActionError(await extractErrorMessage(error, `Failed to zoom block ${blockId}`));
        return;
      }
      setZoomCache((prev) => ({ ...prev, [blockId]: data }));
      setExpandedBlocks((prev) => ({ ...prev, [blockId]: true }));
    } finally {
      setLoadingZoom((prev) => ({ ...prev, [blockId]: false }));
    }
  }

  async function handleForget(blockId: string) {
    setForgettingBlock(blockId);
    setActionError(null);
    try {
      const { error } = await api.DELETE("/api/bots/{id}/memory/summaries/{block_id}", {
        params: { path: { id: botId, block_id: blockId } },
      });
      if (error) {
        setActionError(await extractErrorMessage(error, `Failed to forget summary ${blockId}`));
        return;
      }
      setZoomCache({});
      setExpandedBlocks({});
      await qc.invalidateQueries({ queryKey: ["bots", botId, "memory"] });
    } finally {
      setForgettingBlock(null);
    }
  }

  async function applyConfigPatch(patch: OptMemConfigUpdate) {
    setSavingConfig(true);
    setActionError(null);
    try {
      const { error } = await api.PUT("/api/bots/{id}/memory/config", {
        params: { path: { id: botId } },
        body: patch,
      });
      if (error) {
        setActionError(await extractErrorMessage(error, "Failed to update OptMem config"));
        return;
      }
      setZoomCache({});
      setExpandedBlocks({});
      await qc.invalidateQueries({ queryKey: ["bots", botId, "memory"] });
    } finally {
      setSavingConfig(false);
    }
  }

  async function handleSaveConfig(e: React.FormEvent) {
    e.preventDefault();
    if (!activeConfig) return;
    const parseVal = (raw: string) => {
      const n = Number.parseInt(raw.trim(), 10);
      return Number.isFinite(n) ? n : NaN;
    };
    const wakeVal = parseVal(wakeLinesInput);
    const entryVal = parseVal(entryCharsInput);
    const partCharsVal = parseVal(partCharsInput);
    const partLinesVal = parseVal(partLinesInput);

    if (
      !Number.isInteger(wakeVal) ||
      wakeVal < 1 ||
      !Number.isInteger(entryVal) ||
      entryVal < 1 ||
      entryVal > activeConfig.max_entry_chars ||
      !Number.isInteger(partCharsVal) ||
      partCharsVal < 1 ||
      !Number.isInteger(partLinesVal) ||
      partLinesVal < 1
    ) {
      setActionError(
        `Config values must be positive integers (ENTRY_CHARS <= ${activeConfig.max_entry_chars}).`,
      );
      return;
    }

    await applyConfigPatch({
      wake_lines: wakeVal === activeConfig.wake_lines_default ? null : wakeVal,
      entry_chars: entryVal === activeConfig.entry_chars_default ? null : entryVal,
      part_chars: partCharsVal === activeConfig.part_chars_default ? null : partCharsVal,
      part_lines: partLinesVal === activeConfig.part_lines_default ? null : partLinesVal,
    });
  }

  async function handleResetAllConfig() {
    await applyConfigPatch({
      wake_lines: null,
      entry_chars: null,
      part_chars: null,
      part_lines: null,
    });
  }

  const wake = wakeQuery.data;
  const overridesCount = activeConfig ? Object.keys(activeConfig.overrides).length : 0;

  return (
    <div className="p-3 space-y-3 overflow-y-auto h-full">
      {/* Status Header + Config Toggle */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 bg-muted/20"
        data-testid="memory-status-bar"
      >
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <span className="text-xs font-medium flex items-center gap-1.5">
            <Brain className="h-3.5 w-3.5 text-primary shrink-0" />
            OptMem
          </span>
          <Badge variant="outline" className="text-[11px]" data-testid="memory-total-count">
            {wake?.total_memories ?? 0} {(wake?.total_memories ?? 0) === 1 ? "memory" : "memories"}
          </Badge>
          <Badge
            variant={(wake?.pending_compressions ?? 0) > 0 ? "secondary" : "outline"}
            className="text-[11px]"
            data-testid="memory-pending-count"
          >
            <Layers className="h-3 w-3 mr-1" />
            {wake?.pending_compressions ?? 0} pending
          </Badge>
        </div>

        <Button
          type="button"
          size="sm"
          variant={configOpen ? "secondary" : "ghost"}
          className="h-7 px-2 text-xs gap-1"
          data-testid="memory-config-toggle"
          onClick={() => setConfigOpen((v) => !v)}
        >
          <Settings2 className="h-3.5 w-3.5" />
          Config
          {overridesCount > 0 ? (
            <Badge variant="default" className="text-[10px] px-1 py-0 ml-0.5">
              {overridesCount}
            </Badge>
          ) : null}
        </Button>
      </div>

      {/* Compact Per-Bot Config Panel */}
      {configOpen && activeConfig ? (
        <form
          onSubmit={handleSaveConfig}
          className="rounded-lg border p-3 space-y-2.5 bg-muted/10"
          data-testid="memory-config-panel"
        >
          <div className="flex items-center justify-between gap-2">
            <p className="text-xs font-medium">Per-Bot OptMem Settings</p>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px] gap-1"
              disabled={savingConfig || overridesCount === 0}
              data-testid="memory-config-reset-btn"
              onClick={() => void handleResetAllConfig()}
            >
              <RotateCcw className="h-3 w-3" />
              Reset defaults
            </Button>
          </div>

          <div className="grid grid-cols-2 gap-2">
            <label className="space-y-1 text-[11px]">
              <span className="text-muted-foreground flex items-center justify-between">
                <span>WAKE_LINES</span>
                <span className="text-[10px]">def {activeConfig.wake_lines_default}</span>
              </span>
              <Input
                type="number"
                min={1}
                value={wakeLinesInput}
                onChange={(e) => setWakeLinesInput(e.target.value)}
                className="h-7 text-xs"
                data-testid="memory-config-wake-lines"
              />
            </label>

            <label className="space-y-1 text-[11px]">
              <span className="text-muted-foreground flex items-center justify-between">
                <span>ENTRY_CHARS</span>
                <span className="text-[10px]">max {activeConfig.max_entry_chars}</span>
              </span>
              <Input
                type="number"
                min={1}
                max={activeConfig.max_entry_chars}
                value={entryCharsInput}
                onChange={(e) => setEntryCharsInput(e.target.value)}
                className="h-7 text-xs"
                data-testid="memory-config-entry-chars"
              />
            </label>

            <label className="space-y-1 text-[11px]">
              <span className="text-muted-foreground flex items-center justify-between">
                <span>PART_CHARS</span>
                <span className="text-[10px]">def {activeConfig.part_chars_default}</span>
              </span>
              <Input
                type="number"
                min={1}
                value={partCharsInput}
                onChange={(e) => setPartCharsInput(e.target.value)}
                className="h-7 text-xs"
                data-testid="memory-config-part-chars"
              />
            </label>

            <label className="space-y-1 text-[11px]">
              <span className="text-muted-foreground flex items-center justify-between">
                <span>PART_LINES</span>
                <span className="text-[10px]">def {activeConfig.part_lines_default}</span>
              </span>
              <Input
                type="number"
                min={1}
                value={partLinesInput}
                onChange={(e) => setPartLinesInput(e.target.value)}
                className="h-7 text-xs"
                data-testid="memory-config-part-lines"
              />
            </label>
          </div>

          <div className="flex justify-end">
            <Button
              type="submit"
              size="sm"
              className="h-7 text-xs"
              disabled={savingConfig}
              data-testid="memory-config-save-btn"
            >
              {savingConfig ? "Saving..." : "Save Config"}
            </Button>
          </div>
        </form>
      ) : null}

      {/* Regex Search (recall) */}
      <div className="flex items-center gap-2">
        <Search className="h-4 w-4 text-muted-foreground shrink-0" />
        <div className="relative flex-1 min-w-0">
          <Input
            placeholder="Recall memories (case-insensitive regex)..."
            value={searchInput}
            onChange={(e) => setSearchInput(e.target.value)}
            className="pr-8"
            data-testid="memory-search-input"
          />
          {searchInput ? (
            <Button
              type="button"
              size="icon"
              variant="ghost"
              className="h-6 w-6 absolute right-1 top-1/2 -translate-y-1/2"
              aria-label="Clear search"
              onClick={() => setSearchInput("")}
            >
              <X className="h-3.5 w-3.5" />
            </Button>
          ) : null}
        </div>
      </div>

      {/* Add Note Form */}
      <form
        onSubmit={handleAddNote}
        className="rounded-lg border p-3 space-y-2"
        data-testid="memory-form"
      >
        <div className="flex items-center justify-between gap-2">
          <p className="text-xs font-medium flex items-center gap-1.5">
            <Plus className="h-3.5 w-3.5" />
            Append Memory Note
          </p>
          <span
            className={`text-[11px] font-mono ${
              noteOverLimit || noteHasNewline ? "text-destructive font-semibold" : "text-muted-foreground"
            }`}
            data-testid="memory-byte-counter"
          >
            {noteBytes} / {entryLimit} B
          </span>
        </div>
        <div className="flex items-center gap-2">
          <Input
            placeholder="Single-line durable fact, decision, or preference..."
            value={noteInput}
            onChange={(e) => setNoteInput(e.target.value.replace(/[\r\n]+/g, " "))}
            data-testid="memory-note-input"
            required
          />
          <Button
            type="submit"
            size="sm"
            className="shrink-0"
            disabled={savingNote || !noteTrimmed || noteOverLimit || noteHasNewline}
            data-testid="memory-note-submit"
          >
            <Plus className="h-3.5 w-3.5" />
            Note
          </Button>
        </div>
        {noteOverLimit ? (
          <p className="text-[11px] text-destructive">
            Exceeds {entryLimit}-byte UTF-8 limit ({noteBytes} bytes). Compress the note further.
          </p>
        ) : null}
      </form>

      {actionError ? (
        <div
          className="rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive flex items-center gap-2"
          data-testid="memory-error-banner"
        >
          <AlertCircle className="h-4 w-4 shrink-0" />
          <span className="break-words">{actionError}</span>
        </div>
      ) : null}

      {/* Main Content: Recall Search Results OR Wake Context Tree */}
      <div className="space-y-2" data-testid="memory-list">
        {trimmedSearch ? (
          recallQuery.isLoading ? (
            <p className="text-xs text-muted-foreground text-center py-6">Searching log...</p>
          ) : recallQuery.isError ? (
            <div className="rounded-lg border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive">
              {recallQuery.error instanceof Error
                ? recallQuery.error.message
                : "Invalid regular expression"}
            </div>
          ) : recallQuery.data ? (
            <>
              <div
                className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground px-1"
                data-testid="memory-recall-meta"
              >
                <span>
                  {recallQuery.data.total_hits}{" "}
                  {recallQuery.data.total_hits === 1 ? "match" : "matches"} for{" "}
                  <code className="text-foreground">{recallQuery.data.query}</code>
                </span>
                {recallQuery.data.truncated ? (
                  <Badge variant="secondary" className="text-[10px]">
                    Showing newest {recallQuery.data.matches.length} of{" "}
                    {recallQuery.data.total_hits} — narrow regex
                  </Badge>
                ) : null}
              </div>

              {recallQuery.data.matches.length === 0 ? (
                <p className="text-xs text-muted-foreground text-center py-6">
                  No matching memories found.
                </p>
              ) : (
                recallQuery.data.matches.map((entry) => (
                  <div
                    key={entry.id}
                    className="rounded-lg border p-2.5 space-y-1 min-w-0"
                    data-testid={`memory-recall-entry-${entry.id}`}
                  >
                    <div className="flex items-center gap-2 text-[11px] text-muted-foreground">
                      <code className="font-semibold text-foreground">#{entry.id}</code>
                      <span>{entry.date}</span>
                    </div>
                    <p className="text-xs text-foreground/90 break-words">{entry.text}</p>
                  </div>
                ))
              )}
            </>
          ) : null
        ) : wakeQuery.isLoading ? (
          <p className="text-xs text-muted-foreground text-center py-6">Loading memory...</p>
        ) : wakeQuery.isError ? (
          <div className="rounded-lg border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive">
            {wakeQuery.error instanceof Error ? wakeQuery.error.message : "Failed to load memory"}
          </div>
        ) : !wake || wake.items.length === 0 ? (
          <p className="text-xs text-muted-foreground text-center py-6">
            No persistent memories recorded yet.
          </p>
        ) : (
          <>
            {wake.next_pending ? (
              <div
                className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-700 dark:text-amber-300"
                data-testid="memory-pending-banner"
              >
                Next pending compression: <code>#{wake.next_pending.block_id}</code> (
                {wake.pending_compressions} total). The bot will compress this inline via{" "}
                <code>memory_nap</code>.
              </div>
            ) : null}
            {wake.items.map((item) =>
              item.kind === "memory" ? (
                <div
                  key={`mem-${item.id}`}
                  className="rounded-lg border p-2.5 space-y-1 min-w-0"
                  data-testid={`memory-entry-${item.id}`}
                >
                  <div className="flex items-center gap-2 text-[11px] text-muted-foreground">
                    <code className="font-semibold text-foreground">#{item.id}</code>
                    <span>{item.date}</span>
                  </div>
                  <p className="text-xs text-foreground/90 break-words">{item.text}</p>
                </div>
              ) : (
                <SummaryNode
                  key={`sum-${item.block_id}`}
                  botId={botId}
                  item={item}
                  depth={0}
                  expanded={expandedBlocks}
                  zoomCache={zoomCache}
                  loadingZoom={loadingZoom}
                  forgettingBlock={forgettingBlock}
                  onToggleZoom={(bid) => void handleToggleZoom(bid)}
                  onForget={(bid) => void handleForget(bid)}
                />
              ),
            )}
          </>
        )}
      </div>
    </div>
  );
}
