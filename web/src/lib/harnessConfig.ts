import type { BotResponse, OpenAiApiMode, RigBotHarnessConfig } from "@/api/client";

export interface HydratedRigFormState {
  providerId: string;
  apiMode: "" | OpenAiApiMode;
  temperature: string;
  maxTokens: string;
  reasoningEffort: string;
  maxTurns: string;
  advancedExpanded: boolean;
}

export function hydrateRigFormState(harnessConfig: unknown): HydratedRigFormState {
  if (!harnessConfig || typeof harnessConfig !== "object" || Array.isArray(harnessConfig)) {
    return {
      providerId: "",
      apiMode: "",
      temperature: "",
      maxTokens: "",
      reasoningEffort: "",
      maxTurns: "",
      advancedExpanded: false,
    };
  }
  const obj = harnessConfig as Record<string, unknown>;
  const providerId = typeof obj.provider_id === "string" ? obj.provider_id.trim() : "";
  const apiMode =
    obj.api_mode === "chat" || obj.api_mode === "responses" ? obj.api_mode : "";
  const temperature =
    typeof obj.temperature === "number" && Number.isFinite(obj.temperature)
      ? String(obj.temperature)
      : "";
  const maxTokens =
    typeof obj.max_tokens === "number" && Number.isFinite(obj.max_tokens)
      ? String(obj.max_tokens)
      : "";
  const reasoningEffort =
    typeof obj.reasoning_effort === "string" ? obj.reasoning_effort.trim() : "";
  const maxTurns =
    typeof obj.max_turns === "number" && Number.isFinite(obj.max_turns)
      ? String(obj.max_turns)
      : "";

  const advancedExpanded = Boolean(apiMode || temperature || maxTokens || reasoningEffort || maxTurns);

  return {
    providerId,
    apiMode,
    temperature,
    maxTokens,
    reasoningEffort,
    maxTurns,
    advancedExpanded,
  };
}

export function buildRigHarnessConfig(
  state: HydratedRigFormState,
  supportsSamplingAndModeOverride: boolean,
): RigBotHarnessConfig {
  const out: RigBotHarnessConfig = {};
  const pid = state.providerId.trim();
  if (pid) {
    out.provider_id = pid;
  }
  if (supportsSamplingAndModeOverride) {
    if (state.apiMode === "chat" || state.apiMode === "responses") {
      out.api_mode = state.apiMode;
    }
    const temp = Number.parseFloat(state.temperature);
    if (state.temperature.trim() !== "" && Number.isFinite(temp)) {
      out.temperature = temp;
    }
    const maxTok = Number.parseInt(state.maxTokens, 10);
    if (state.maxTokens.trim() !== "" && Number.isFinite(maxTok) && maxTok > 0) {
      out.max_tokens = maxTok;
    }
  }
  if (state.reasoningEffort.trim()) {
    out.reasoning_effort = state.reasoningEffort.trim();
  }
  const maxTurns = Number.parseInt(state.maxTurns, 10);
  if (state.maxTurns.trim() !== "" && Number.isFinite(maxTurns) && maxTurns > 0) {
    out.max_turns = maxTurns;
  }
  return out;
}

export function formatBotHarnessLabel(bot: BotResponse): string {
  if (bot.harness_type === "emulator") {
    return "emulator";
  }
  const model = bot.harness_model?.trim();
  if (model) {
    return `rig · ${model}`;
  }
  return "rig";
}
