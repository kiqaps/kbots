import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Loader2,
  RefreshCw,
  Search,
  Sparkles,
} from "lucide-react";
import type { ProviderProbeResult } from "@/api/client";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";

export interface ModelSelectorFieldProps {
  id: string;
  label?: string;
  helperText?: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  selectPlaceholder?: string;
  required?: boolean;
  onDiscover: () => Promise<ProviderProbeResult | null>;
  discoverDisabled?: boolean;
  preferredDefault?: string | null;
  /** When false, discovering models populates the dropdown without auto-selecting the first item. */
  autoSelectFirst?: boolean;
  /** Optional shared discovery result supplied by a parent form. */
  externalProbeResult?: ProviderProbeResult | null;
  /** Callback fired when this field discovers models or resets discovery state. */
  onProbeResult?: (result: ProviderProbeResult | null) => void;
  /** Hide the Discover button (useful when another field in the same form owns discovery). */
  hideDiscoverButton?: boolean;
  /** Hide the probe status alert banner (useful when another field displays it). */
  hideStatusBanner?: boolean;
  /** Optional extra control rendered in the field label row. */
  actionSlot?: ReactNode;
  /** When this changes to a non-empty value, discovery triggers automatically once. */
  autoDiscoverKey?: string | null;
  /** When this changes, stale discovery results are cleared without wiping the typed value. */
  resetKey?: string;
  inputTestId?: string;
  selectTestId?: string;
  discoverButtonTestId?: string;
}

export function ModelSelectorField({
  id,
  label = "Default Model",
  helperText,
  value,
  onChange,
  placeholder = "gpt-4o-mini",
  selectPlaceholder = "Select a model...",
  required = false,
  onDiscover,
  discoverDisabled = false,
  preferredDefault = null,
  autoSelectFirst = true,
  externalProbeResult = null,
  onProbeResult,
  hideDiscoverButton = false,
  hideStatusBanner = false,
  actionSlot,
  autoDiscoverKey = null,
  resetKey,
  inputTestId = "model-custom-input",
  selectTestId = "discovered-model-select",
  discoverButtonTestId = "discover-models-btn",
}: ModelSelectorFieldProps) {
  const [discovering, setDiscovering] = useState(false);
  const [localProbeResult, setLocalProbeResult] = useState<ProviderProbeResult | null>(null);
  const [discoverError, setDiscoverError] = useState<string | null>(null);
  const [customMode, setCustomMode] = useState(false);
  const [filterText, setFilterText] = useState("");

  const probeResult = externalProbeResult ?? localProbeResult;

  const valueRef = useRef(value);
  valueRef.current = value;
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const onDiscoverRef = useRef(onDiscover);
  onDiscoverRef.current = onDiscover;
  const preferredDefaultRef = useRef(preferredDefault);
  preferredDefaultRef.current = preferredDefault;
  const autoSelectFirstRef = useRef(autoSelectFirst);
  autoSelectFirstRef.current = autoSelectFirst;
  const onProbeResultRef = useRef(onProbeResult);
  onProbeResultRef.current = onProbeResult;

  const prevResetKeyRef = useRef(resetKey);
  useEffect(() => {
    if (prevResetKeyRef.current !== resetKey) {
      prevResetKeyRef.current = resetKey;
      setLocalProbeResult(null);
      onProbeResultRef.current?.(null);
      setDiscoverError(null);
      setCustomMode(false);
      setFilterText("");
    }
  }, [resetKey]);

  const runDiscovery = useCallback(async () => {
    setDiscovering(true);
    setDiscoverError(null);
    try {
      const result = await onDiscoverRef.current();
      if (!result) {
        return;
      }
      setLocalProbeResult(result);
      onProbeResultRef.current?.(result);
      setFilterText("");
      if (result.ok && result.models.length > 0) {
        setCustomMode(false);
        const current = valueRef.current.trim();
        if (autoSelectFirstRef.current && (!current || !result.models.includes(current))) {
          const preferred = preferredDefaultRef.current?.trim();
          const nextModel =
            preferred && result.models.includes(preferred)
              ? preferred
              : result.models[0];
          if (nextModel) {
            onChangeRef.current(nextModel);
          }
        }
      }
    } catch (err) {
      setDiscoverError(err instanceof Error ? err.message : "Model discovery failed");
    } finally {
      setDiscovering(false);
    }
  }, []);

  const lastAutoKeyRef = useRef<string | null>(null);
  useEffect(() => {
    if (!autoDiscoverKey) {
      lastAutoKeyRef.current = null;
      return;
    }
    if (lastAutoKeyRef.current === autoDiscoverKey) {
      return;
    }
    lastAutoKeyRef.current = autoDiscoverKey;
    void runDiscovery();
  }, [autoDiscoverKey, runDiscovery]);

  const models = useMemo(() => probeResult?.models ?? [], [probeResult]);
  const hasModels = Boolean(probeResult?.ok && models.length > 0);
  const showDropdown = hasModels && !customMode;

  const filteredModels = useMemo(() => {
    const q = filterText.trim().toLowerCase();
    if (!q) return models;
    return models.filter((m) => m.toLowerCase().includes(q));
  }, [models, filterText]);

  const dropdownOptions = useMemo(() => {
    const cur = value.trim();
    if (cur && models.includes(cur) && !filteredModels.includes(cur)) {
      return [cur, ...filteredModels];
    }
    return filteredModels;
  }, [filteredModels, models, value]);

  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <label className="text-xs font-medium text-muted-foreground" htmlFor={id}>
          {label}
          {required ? " *" : ""}
        </label>
        <div className="flex flex-wrap items-center gap-2">
          {actionSlot}
          {hasModels ? (
            <button
              type="button"
              className="text-[11px] text-primary hover:underline cursor-pointer"
              data-testid="toggle-custom-model-btn"
              onClick={() => setCustomMode((prev) => !prev)}
            >
              {customMode
                ? `Choose from list (${models.length})`
                : "Enter custom model ID"}
            </button>
          ) : null}
          {!hideDiscoverButton ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2.5 text-xs"
              disabled={discovering || discoverDisabled}
              onClick={() => void runDiscovery()}
              data-testid={discoverButtonTestId}
            >
              {discovering ? (
                <>
                  <Loader2 className="h-3 w-3 mr-1.5 animate-spin" />
                  Discovering...
                </>
              ) : hasModels ? (
                <>
                  <RefreshCw className="h-3 w-3 mr-1.5" />
                  Refresh Models
                </>
              ) : (
                <>
                  <Sparkles className="h-3 w-3 mr-1.5" />
                  Discover Models
                </>
              )}
            </Button>
          ) : null}
        </div>
      </div>

      {helperText ? (
        <p className="text-[11px] text-muted-foreground leading-snug">{helperText}</p>
      ) : null}

      {showDropdown ? (
        <div className="space-y-1.5">
          {models.length > 10 ? (
            <div className="relative">
              <Search className="h-3.5 w-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
              <Input
                type="text"
                value={filterText}
                onChange={(e) => setFilterText(e.target.value)}
                placeholder={`Filter ${models.length} discovered models...`}
                className="h-8 pl-8 text-xs"
                data-testid="model-filter-input"
              />
            </div>
          ) : null}
          <Select
            id={id}
            data-testid={selectTestId}
            value={models.includes(value) ? value : ""}
            onChange={(e) => onChange(e.target.value)}
            required={required}
          >
            {(!value || !models.includes(value)) && (
              <option value="" disabled>
                {selectPlaceholder}
              </option>
            )}
            {dropdownOptions.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </Select>
        </div>
      ) : (
        <Input
          id={id}
          data-testid={inputTestId}
          placeholder={placeholder}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          required={required}
        />
      )}

      {discoverError ? (
        <div
          className="rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-xs text-destructive flex items-start gap-1.5"
          role="alert"
          data-testid="model-discovery-error"
        >
          <AlertTriangle className="h-3.5 w-3.5 shrink-0 mt-0.5" />
          <span className="min-w-0 break-words">{discoverError}</span>
        </div>
      ) : !hideStatusBanner && probeResult ? (
        <div
          className={`rounded-md border px-2.5 py-2 text-xs flex items-start gap-1.5 ${
            probeResult.ok
              ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
              : "border-destructive/30 bg-destructive/10 text-destructive"
          }`}
          data-testid="model-discovery-status"
        >
          {probeResult.ok ? (
            <CheckCircle2 className="h-3.5 w-3.5 shrink-0 mt-0.5" />
          ) : (
            <AlertTriangle className="h-3.5 w-3.5 shrink-0 mt-0.5" />
          )}
          <span className="min-w-0 break-words">{probeResult.message}</span>
        </div>
      ) : null}
    </div>
  );
}
