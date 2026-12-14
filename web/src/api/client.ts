import createClient from "openapi-fetch";
import type { components, paths } from "./schema";

export const api = createClient<paths>({
  baseUrl: "",
  credentials: "include",
});

export type AuthStatusResponse = components["schemas"]["AuthStatusResponse"];
export type PublicUser = components["schemas"]["PublicUser"];
export type WorkspaceRow = components["schemas"]["WorkspaceRow"];
export type ApiTokenRow = components["schemas"]["ApiTokenRow"];
export type BotResponse = components["schemas"]["BotResponse"];
export type ThreadRow = components["schemas"]["ThreadRow"];
export type MessageRow = components["schemas"]["MessageRow"];
export type BotMemoryRow = components["schemas"]["BotMemoryRow"];
export type NotificationRow = components["schemas"]["NotificationRow"];
export type HarnessAvailability = components["schemas"]["HarnessAvailability"];
export type ProbeHarnessRequest = components["schemas"]["ProbeHarnessRequest"];
export type LlmProviderKind = components["schemas"]["LlmProviderKind"];
export type OpenAiApiMode = components["schemas"]["OpenAiApiMode"];
export type RigBotHarnessConfig = components["schemas"]["RigBotHarnessConfig"];
export type LlmProviderResponse = components["schemas"]["LlmProviderResponse"];
export type ProviderProbeResult = components["schemas"]["ProviderProbeResult"];
export type StartDeviceAuthResponse = components["schemas"]["StartDeviceAuthResponse"];
export type PollDeviceAuthResponse = components["schemas"]["PollDeviceAuthResponse"];
export type DisconnectProviderResponse = components["schemas"]["DisconnectProviderResponse"];
export type SandboxSystemProbe = components["schemas"]["SandboxSystemProbe"];
export type SandboxStatusSummary = components["schemas"]["SandboxStatusSummary"];
export type FileEntry = components["schemas"]["FileEntry"];
export type RoutineResponse = components["schemas"]["RoutineResponse"];
export type RoutineRunRow = components["schemas"]["RoutineRunRow"];
export type IntegrationResponse = components["schemas"]["IntegrationResponse"];
export type IntegrationTestResult = components["schemas"]["IntegrationTestResult"];
export type RoutineEventSubscriptionRow = components["schemas"]["RoutineEventSubscriptionRow"];
export type EmulatorEndpointsResponse = components["schemas"]["EmulatorEndpointsResponse"];
export type LogEntry = components["schemas"]["LogEntry"];
export type LogStats = components["schemas"]["LogStats"];
export type SystemLogsResponse = components["schemas"]["SystemLogsResponse"];

export function buildWsUrl(path: string): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${window.location.host}${path}`;
}

export async function extractErrorMessage(err: unknown, fallback: string): Promise<string> {
  if (err && typeof err === "object" && "error" in err && typeof (err as { error?: unknown }).error === "string") {
    return (err as { error: string }).error;
  }
  if (err instanceof Error) return err.message;
  return fallback;
}
