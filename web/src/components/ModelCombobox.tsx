import { useMemo, useState } from "react";
import { Autocomplete } from "@base-ui/react/autocomplete";
import { Check, ChevronDown, Loader2, RefreshCw, X } from "lucide-react";
import { cn } from "@/lib/utils";

export interface ModelComboboxProps {
  id: string;
  label?: string;
  hideHeader?: boolean;
  value: string;
  onChange: (value: string) => void;
  onUserEdit?: () => void;
  models: string[];
  loading?: boolean;
  placeholder?: string;
  emptyMessage?: string;
  required?: boolean;
  disabled?: boolean;
  onRefresh?: () => void;
  refreshDisabled?: boolean;
  discoverError?: string | null;
  discoverOk?: boolean | null;
  discoverMessage?: string | null;
  inputTestId?: string;
  listboxTestId?: string;
  triggerTestId?: string;
  clearButtonTestId?: string;
  optionTestIdPrefix?: string;
  countTestId?: string;
  noteTestId?: string;
  refreshButtonTestId?: string;
}

export function ModelCombobox({
  id,
  label = "Model",
  hideHeader = false,
  value,
  onChange,
  onUserEdit,
  models,
  loading = false,
  placeholder = "Search or enter model ID...",
  emptyMessage,
  required = false,
  disabled = false,
  onRefresh,
  refreshDisabled = false,
  discoverError = null,
  discoverOk = null,
  discoverMessage = null,
  inputTestId = "bot-model-combobox",
  listboxTestId = "bot-model-listbox",
  triggerTestId = "bot-model-trigger",
  clearButtonTestId = "bot-model-clear-btn",
  optionTestIdPrefix = "bot-model-option",
  countTestId = "bot-model-count",
  noteTestId = "bot-model-discovery-note",
  refreshButtonTestId = "bot-model-refresh-btn",
}: ModelComboboxProps) {
  const [open, setOpen] = useState(false);
  const [isFiltering, setIsFiltering] = useState(false);

  const normalizedQuery = value.trim().toLowerCase();

  const visibleModels = useMemo(() => {
    if (!isFiltering || !normalizedQuery) {
      return models;
    }
    return models.filter((m) => m.toLowerCase().includes(normalizedQuery));
  }, [models, isFiltering, normalizedQuery]);

  const handleOpenChange = (nextOpen: boolean) => {
    setOpen(nextOpen);
    if (!nextOpen) {
      setIsFiltering(false);
    }
  };

  const handleValueChange = (
    nextValue: string,
    details: { reason: string },
  ) => {
    onUserEdit?.();
    onChange(nextValue);
    if (details.reason === "item-press") {
      setIsFiltering(false);
    } else if (details.reason === "clear-press") {
      setIsFiltering(false);
      setOpen(true);
    } else {
      setIsFiltering(true);
      if (!open) {
        setOpen(true);
      }
    }
  };

  const handleClear = () => {
    onUserEdit?.();
    onChange("");
    setIsFiltering(false);
    setOpen(true);
  };

  const statusText = discoverError ?? (discoverOk === false ? discoverMessage : null);

  return (
    <div className="space-y-1">
      {!hideHeader ? (
        <div className="flex items-center justify-between gap-2">
          <label className="text-[11px] font-medium text-muted-foreground" htmlFor={id}>
            {label}
            {required ? " *" : ""}
          </label>
          <div className="flex items-center gap-1.5">
            {!loading && models.length > 0 ? (
              <span className="text-[10px] text-muted-foreground" data-testid={countTestId}>
                {models.length} {models.length === 1 ? "model" : "models"}
              </span>
            ) : null}
            {onRefresh ? (
              <button
                type="button"
                className="inline-flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer disabled:cursor-not-allowed"
                disabled={loading || refreshDisabled || disabled}
                onClick={onRefresh}
                data-testid={refreshButtonTestId}
                title="Discover models from selected provider"
              >
                <RefreshCw className={cn("h-3 w-3", loading && "animate-spin")} />
                <span>{loading ? "Discovering..." : "Refresh"}</span>
              </button>
            ) : null}
          </div>
        </div>
      ) : null}

      <Autocomplete.Root
        items={models}
        filteredItems={visibleModels}
        filter={null}
        value={value}
        onValueChange={handleValueChange}
        open={open}
        onOpenChange={handleOpenChange}
        openOnInputClick
        disabled={disabled}
      >
        <div className="relative flex items-center">
          <Autocomplete.Input
            id={id}
            data-testid={inputTestId}
            placeholder={loading && !value ? "Discovering models..." : placeholder}
            required={required}
            autoComplete="off"
            spellCheck={false}
            className={cn(
              "flex h-9 w-full rounded-md border border-input bg-card/80 pl-3 pr-14 py-1 text-sm shadow-xs transition-colors placeholder:text-muted-foreground focus-visible:outline-none focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/35 disabled:cursor-not-allowed disabled:opacity-50",
            )}
          />
          <div className="absolute right-1.5 flex items-center gap-0.5">
            {loading ? (
              <span
                className="inline-flex h-6 w-6 items-center justify-center text-muted-foreground"
                aria-label="Discovering models"
              >
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              </span>
            ) : value && !disabled ? (
              <button
                type="button"
                tabIndex={-1}
                aria-label="Clear model"
                data-testid={clearButtonTestId}
                onClick={handleClear}
                className="inline-flex h-6 w-6 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground hover:bg-muted cursor-pointer"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            ) : null}
            <Autocomplete.Trigger
              aria-label="Toggle model list"
              data-testid={triggerTestId}
              className="inline-flex h-6 w-6 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground hover:bg-muted cursor-pointer disabled:opacity-50"
            >
              <ChevronDown
                className={cn("h-3.5 w-3.5 transition-transform", open && "rotate-180")}
              />
            </Autocomplete.Trigger>
          </div>
        </div>

        <Autocomplete.Portal>
          <Autocomplete.Positioner
            sideOffset={4}
            align="start"
            className="z-[60] w-[var(--anchor-width)] max-w-[calc(100vw-2rem)]"
          >
            <Autocomplete.Popup
              data-testid={listboxTestId}
              className="rounded-md border bg-popover text-popover-foreground shadow-lg outline-none overflow-hidden"
            >
              {loading && models.length === 0 ? (
                <div className="flex items-center gap-2 px-3 py-2.5 text-xs text-muted-foreground">
                  <Loader2 className="h-3.5 w-3.5 animate-spin shrink-0" />
                  <span>Discovering models...</span>
                </div>
              ) : (
                <>
                  <Autocomplete.List className="max-h-56 overflow-y-auto p-1">
                    {(model: string) => {
                      const selected = value.trim() === model;
                      return (
                        <Autocomplete.Item
                          key={model}
                          value={model}
                          data-testid={`${optionTestIdPrefix}-${model}`}
                          className="flex items-center gap-2 rounded-sm px-2 py-1.5 text-xs font-mono cursor-pointer select-none outline-none data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground"
                        >
                          <Check
                            className={cn(
                              "h-3.5 w-3.5 shrink-0",
                              selected ? "opacity-100 text-primary" : "opacity-0",
                            )}
                          />
                          <span className="truncate">{model}</span>
                        </Autocomplete.Item>
                      );
                    }}
                  </Autocomplete.List>
                  <Autocomplete.Empty className="px-3 py-2.5 text-xs text-muted-foreground empty:hidden">
                    {models.length > 0 && value.trim() ? (
                      <span>
                        No discovered models match{" "}
                        <code className="font-mono text-foreground">{value.trim()}</code>. You can
                        still use it as a custom model ID.
                      </span>
                    ) : (
                      <span>
                        {emptyMessage ??
                          "No models discovered for this provider. Enter a model ID directly."}
                      </span>
                    )}
                  </Autocomplete.Empty>
                </>
              )}
            </Autocomplete.Popup>
          </Autocomplete.Positioner>
        </Autocomplete.Portal>
      </Autocomplete.Root>

      {statusText ? (
        <p
          className="text-[11px] text-amber-700 dark:text-amber-300 break-words"
          data-testid={noteTestId}
        >
          {statusText}
        </p>
      ) : null}
    </div>
  );
}
