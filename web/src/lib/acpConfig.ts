import type { BotResponse, HarnessAvailability } from "@/api/client";

export type AcpPresetId = "omp" | "opencode" | "custom" | "default";

export interface AcpPresetMeta {
  id: AcpPresetId;
  label: string;
  shortLabel: string;
  description: string;
  defaultCommand: string;
  defaultArgs: string[];
  docsUrl?: string;
  minVersion?: string;
}

export const ACP_PRESETS: readonly AcpPresetMeta[] = [
  {
    id: "omp",
    label: "Oh My Pi (omp.sh)",
    shortLabel: "omp (omp.sh)",
    description: "Native `omp acp` harness",
    defaultCommand: "omp",
    defaultArgs: ["acp"],
    docsUrl: "https://omp.sh",
  },
  {
    id: "opencode",
    label: "OpenCode (v2+)",
    shortLabel: "opencode (v2+)",
    description: "Native `opencode acp` (requires v2.0.0+)",
    defaultCommand: "opencode",
    defaultArgs: ["acp"],
    docsUrl: "https://opencode.ai",
    minVersion: "2.0.0",
  },
  {
    id: "custom",
    label: "Custom ACP Agent",
    shortLabel: "Custom",
    description: "Any ACP v1 stdio binary",
    defaultCommand: "",
    defaultArgs: [],
  },
  {
    id: "default",
    label: "Server Default",
    shortLabel: "Server Default",
    description: "Use KBOTS_ACP_COMMAND / host default",
    defaultCommand: "",
    defaultArgs: [],
  },
] as const;

export function getPresetMeta(id: AcpPresetId): AcpPresetMeta {
  return ACP_PRESETS.find((p) => p.id === id) ?? ACP_PRESETS[0]!;
}

export interface EnvVarRow {
  id: string;
  key: string;
  value: string;
  masked: boolean;
}

const SENSITIVE_KEY_RE = /(key|token|secret|pass|pwd|auth|cred|cookie|bearer|private)/i;

export function isSensitiveEnvKey(key: string): boolean {
  return SENSITIVE_KEY_RE.test(key);
}

/**
 * Splits a command-line arguments string into an array of arguments, preserving
 * single- and double-quoted segments and backslash escapes.
 */
export function parseArgsString(raw: string): string[] {
  const args: string[] = [];
  let current = "";
  let quote: "'" | '"' | null = null;
  let escape = false;
  let hasToken = false;

  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i]!;
    if (escape) {
      current += ch;
      escape = false;
      hasToken = true;
      continue;
    }
    if (ch === "\\" && quote !== "'") {
      escape = true;
      hasToken = true;
      continue;
    }
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        current += ch;
      }
      hasToken = true;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      hasToken = true;
      continue;
    }
    if (/\s/.test(ch)) {
      if (hasToken) {
        args.push(current);
        current = "";
        hasToken = false;
      }
      continue;
    }
    current += ch;
    hasToken = true;
  }
  if (hasToken) {
    args.push(current);
  }
  return args;
}

/**
 * Formats an array of CLI arguments back into a readable single-line string,
 * quoting arguments that contain whitespace or quotes.
 */
export function formatArgsString(args: string[]): string {
  return args
    .map((arg) => {
      if (arg === "" || /[\s"'\\]/.test(arg)) {
        return `"${arg.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
      }
      return arg;
    })
    .join(" ");
}

export interface HydratedAcpFormState {
  preset: AcpPresetId;
  command: string;
  argsText: string;
  envRows: EnvVarRow[];
  expanded: boolean;
}

let envRowSeq = 0;
export function nextEnvRowId(): string {
  envRowSeq += 1;
  return `env_${envRowSeq}`;
}

export function hydrateAcpFormState(harnessConfig: unknown): HydratedAcpFormState {
  const obj =
    harnessConfig && typeof harnessConfig === "object" && !Array.isArray(harnessConfig)
      ? (harnessConfig as Record<string, unknown>)
      : {};

  const rawPreset = typeof obj.preset === "string" ? obj.preset.trim() : "";
  const rawCommand = typeof obj.command === "string" ? obj.command : "";
  const rawArgs = Array.isArray(obj.args)
    ? obj.args.filter((item): item is string => typeof item === "string")
    : null;
  const rawEnv =
    obj.env && typeof obj.env === "object" && !Array.isArray(obj.env)
      ? (obj.env as Record<string, unknown>)
      : {};

  const envRows: EnvVarRow[] = Object.entries(rawEnv)
    .filter(([k, v]) => k.trim().length > 0 && typeof v === "string")
    .map(([k, v]) => ({
      id: nextEnvRowId(),
      key: k,
      value: v as string,
      masked: true,
    }));

  if (rawPreset === "omp" || rawPreset === "opencode") {
    const meta = getPresetMeta(rawPreset);
    const command = rawCommand.trim() || meta.defaultCommand;
    const args = rawArgs ?? meta.defaultArgs;
    const differsFromDefaults =
      command !== meta.defaultCommand ||
      args.length !== meta.defaultArgs.length ||
      args.some((a, idx) => a !== meta.defaultArgs[idx]);
    return {
      preset: rawPreset,
      command,
      argsText: formatArgsString(args),
      envRows,
      expanded: differsFromDefaults || envRows.length > 0,
    };
  }

  if (rawPreset === "custom") {
    return {
      preset: "custom",
      command: rawCommand,
      argsText: formatArgsString(rawArgs ?? []),
      envRows,
      expanded: true,
    };
  }

  // Legacy bots without `preset`:
  // - If command/args/env are specified, treat as custom so nothing is lost on save.
  // - If completely empty `{}`, treat as Server Default.
  const hasExplicitOverrides =
    rawCommand.trim().length > 0 || (rawArgs !== null && rawArgs.length > 0) || envRows.length > 0;
  if (hasExplicitOverrides) {
    return {
      preset: "custom",
      command: rawCommand,
      argsText: formatArgsString(rawArgs ?? []),
      envRows,
      expanded: true,
    };
  }

  return {
    preset: "default",
    command: "",
    argsText: "",
    envRows: [],
    expanded: false,
  };
}

export function envRowsToRecord(rows: EnvVarRow[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const row of rows) {
    const key = row.key.trim();
    if (key.length > 0) {
      out[key] = row.value;
    }
  }
  return out;
}

export function buildAcpHarnessConfig(
  preset: AcpPresetId,
  command: string,
  argsText: string,
  envRows: EnvVarRow[],
): Record<string, unknown> {
  const trimmedCmd = command.trim();
  const parsedArgs = parseArgsString(argsText);
  const env = envRowsToRecord(envRows);

  if (preset === "default") {
    if (!trimmedCmd && parsedArgs.length === 0 && Object.keys(env).length === 0) {
      return {};
    }
    const cfg: Record<string, unknown> = {};
    if (trimmedCmd) cfg.command = trimmedCmd;
    if (parsedArgs.length > 0) cfg.args = parsedArgs;
    if (Object.keys(env).length > 0) cfg.env = env;
    return cfg;
  }

  if (preset === "omp" || preset === "opencode") {
    const meta = getPresetMeta(preset);
    return {
      preset,
      command: trimmedCmd || meta.defaultCommand,
      args: parsedArgs,
      env,
    };
  }

  return {
    preset: "custom",
    command: trimmedCmd,
    args: parsedArgs,
    env,
  };
}

export function findPresetProbe(
  harnesses: HarnessAvailability[] | undefined,
  preset: AcpPresetId,
): HarnessAvailability | undefined {
  if (!harnesses) return undefined;
  if (preset === "default") {
    return harnesses.find((h) => h.kind === "acp" && !h.preset);
  }
  if (preset === "custom") {
    return undefined;
  }
  return harnesses.find((h) => h.kind === "acp" && h.preset === preset);
}

export function formatBotHarnessLabel(bot: BotResponse): string {
  if (bot.harness_type !== "acp") {
    return bot.harness_type;
  }
  const cfg =
    bot.harness_config && typeof bot.harness_config === "object"
      ? (bot.harness_config as Record<string, unknown>)
      : null;
  const preset = typeof cfg?.preset === "string" ? cfg.preset.trim() : "";
  const command = typeof cfg?.command === "string" ? cfg.command.trim() : "";
  if (preset && preset !== "default") {
    return `acp · ${preset}`;
  }
  if (command) {
    return `acp · ${command}`;
  }
  return "acp";
}
