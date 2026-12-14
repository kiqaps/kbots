import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertTriangle,
  Cpu,
  Download,
  ExternalLink,
  KeyRound,
  Loader2,
  Plus,
  RefreshCw,
  Shield,
  Trash2,
  UserPlus,
  Users,
} from "lucide-react";
import { api, type AuthStatusResponse, extractErrorMessage } from "@/api/client";
import { SystemLogsPanel } from "@/components/SystemLogsPanel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";

export function SystemSettingsPage({ auth }: { auth: AuthStatusResponse }) {
  const qc = useQueryClient();
  const isOwner = auth.user?.role === "owner";

  // Probes
  const harnessesQuery = useQuery({
    queryKey: ["system", "harnesses"],
    queryFn: async () => (await api.GET("/api/system/harnesses")).data ?? [],
  });
  const sandboxesQuery = useQuery({
    queryKey: ["system", "sandboxes"],
    refetchInterval: (query) => (query.state.data?.pull_in_progress ? 1500 : false),
    queryFn: async () => (await api.GET("/api/system/sandboxes")).data,
  });
  const [pullingImage, setPullingImage] = useState(false);
  const [pullErr, setPullErr] = useState<string | null>(null);

  async function handlePullCuaImage() {
    setPullingImage(true);
    setPullErr(null);
    try {
      const { data, error } = await api.POST("/api/system/sandboxes/pull");
      if (error || !data) {
        setPullErr(await extractErrorMessage(error, "Failed to start Cua image pull"));
      } else {
        qc.setQueryData(["system", "sandboxes"], data);
      }
    } finally {
      setPullingImage(false);
    }
  }

  // Personal API Tokens
  const tokensQuery = useQuery({
    queryKey: ["auth", "tokens"],
    queryFn: async () => (await api.GET("/api/auth/tokens")).data ?? [],
  });
  const [tokenName, setTokenName] = useState("");
  const [createdToken, setCreatedToken] = useState<string | null>(null);

  // Change Password
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [pwMsg, setPwMsg] = useState<string | null>(null);
  const [pwErr, setPwErr] = useState<string | null>(null);

  // Owner-only Users
  const usersQuery = useQuery({
    queryKey: ["workspace", "users"],
    enabled: isOwner,
    queryFn: async () => (await api.GET("/api/workspace/users")).data ?? [],
  });
  const [memberEmail, setMemberEmail] = useState("");
  const [memberName, setMemberName] = useState("");
  const [createdMemberPw, setCreatedMemberPw] = useState<{ email: string; password: string } | null>(
    null,
  );
  const [userErr, setUserErr] = useState<string | null>(null);

  async function handleCreateToken(e: React.FormEvent) {
    e.preventDefault();
    if (!tokenName.trim()) return;
    const { data } = await api.POST("/api/auth/tokens", {
      body: { name: tokenName.trim() },
    });
    if (data) {
      setCreatedToken(data.plaintext_token);
      setTokenName("");
      await qc.invalidateQueries({ queryKey: ["auth", "tokens"] });
    }
  }

  async function handleDeleteToken(id: string) {
    await api.DELETE("/api/auth/tokens/{id}", { params: { path: { id } } });
    await qc.invalidateQueries({ queryKey: ["auth", "tokens"] });
  }

  async function handleChangePassword(e: React.FormEvent) {
    e.preventDefault();
    setPwMsg(null);
    setPwErr(null);
    const { error } = await api.POST("/api/auth/change-password", {
      body: { current_password: curPw, new_password: newPw },
    });
    if (error) {
      setPwErr(await extractErrorMessage(error, "Password change failed"));
    } else {
      setPwMsg("Password updated successfully.");
      setCurPw("");
      setNewPw("");
    }
  }

  async function handleCreateMember(e: React.FormEvent) {
    e.preventDefault();
    setUserErr(null);
    const { data, error } = await api.POST("/api/workspace/users", {
      body: { email: memberEmail, display_name: memberName, role: "member" },
    });
    if (error || !data) {
      setUserErr(await extractErrorMessage(error, "Failed to create member"));
      return;
    }
    setCreatedMemberPw({ email: data.user.email, password: data.initial_password });
    setMemberEmail("");
    setMemberName("");
    await qc.invalidateQueries({ queryKey: ["workspace", "users"] });
  }

  return (
    <div className="mx-auto max-w-4xl p-4 sm:p-6 space-y-6">
      <div>
        <h1 className="text-xl font-semibold">System & Workspace Settings</h1>
        <p className="text-sm text-muted-foreground">
          Signed in as <span className="font-medium text-foreground">{auth.user?.email}</span>{" "}
          <Badge variant="secondary">{auth.user?.role}</Badge>
        </p>
      </div>

      {/* Runtime Probes */}
      <Card>
        <CardHeader className="flex flex-row items-start justify-between gap-2 space-y-0">
          <div className="space-y-1">
            <CardTitle className="flex items-center gap-2">
              <Cpu className="h-4 w-4" />
              Host Runtime Probes
            </CardTitle>
            <CardDescription>Live BYOS ACP agent harnesses and Docker Cua sandbox status</CardDescription>
          </div>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs shrink-0"
            disabled={harnessesQuery.isFetching || sandboxesQuery.isFetching}
            onClick={() => {
              void harnessesQuery.refetch();
              void sandboxesQuery.refetch();
            }}
            data-testid="refresh-probes-btn"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 mr-1 ${
                harnessesQuery.isFetching || sandboxesQuery.isFetching ? "animate-spin" : ""
              }`}
            />
            Re-probe
          </Button>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="space-y-2">
            <p className="text-xs font-medium text-muted-foreground uppercase tracking-wide">
              Agent Harnesses &amp; ACP Presets
            </p>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5" data-testid="harness-probes-grid">
              {(harnessesQuery.data ?? []).map((h) => {
                const cardKey = `${h.kind}:${h.preset ?? "default"}`;
                const testIdKey = h.preset ?? h.kind;
                const cmdPreview = h.default_command
                  ? `${h.default_command}${h.default_args?.length ? ` ${h.default_args.join(" ")}` : ""}`
                  : null;
                return (
                  <div
                    key={cardKey}
                    data-testid={`harness-probe-card-${testIdKey}`}
                    className={`rounded-lg border p-3 flex flex-col justify-between gap-2 ${
                      h.version_warning ? "border-amber-500/40 bg-amber-500/5" : ""
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <p className="text-sm font-medium truncate">
                            {h.display_name ?? h.name}
                          </p>
                          {h.preset ? (
                            <Badge variant="outline" className="text-[10px] px-1.5 py-0 font-mono">
                              {h.preset}
                            </Badge>
                          ) : (
                            <Badge variant="outline" className="text-[10px] px-1.5 py-0">
                              {h.kind}
                            </Badge>
                          )}
                        </div>
                        {cmdPreview ? (
                          <p className="text-[11px] font-mono text-muted-foreground truncate mt-0.5">
                            $ {cmdPreview}
                          </p>
                        ) : null}
                      </div>
                      {h.version_warning ? (
                        <Badge variant="warning" className="shrink-0">
                          Upgrade Required
                        </Badge>
                      ) : h.available ? (
                        <Badge variant="success" className="shrink-0">
                          Available
                        </Badge>
                      ) : (
                        <Badge variant="secondary" className="shrink-0">
                          Missing
                        </Badge>
                      )}
                    </div>

                    <div className="space-y-1 text-xs">
                      {h.version || h.protocol_version ? (
                        <p className="text-muted-foreground">
                          {h.version ? `v${h.version}` : "version unknown"}
                          {h.min_version ? ` (min v${h.min_version})` : ""}
                          {h.protocol_version ? ` · ACP v${h.protocol_version}` : ""}
                        </p>
                      ) : null}
                      {h.binary_path ? (
                        <p className="text-[11px] font-mono text-muted-foreground break-all">
                          {h.binary_path}
                        </p>
                      ) : null}
                      {h.version_warning ? (
                        <p className="flex items-start gap-1.5 text-amber-800 dark:text-amber-300 break-words">
                          <AlertTriangle className="h-3.5 w-3.5 shrink-0 mt-0.5" />
                          <span>{h.version_warning}</span>
                        </p>
                      ) : h.message ? (
                        <p className="text-muted-foreground break-words">{h.message}</p>
                      ) : null}
                      {(!h.available || h.version_warning) && h.docs_url ? (
                        <a
                          href={h.docs_url}
                          target="_blank"
                          rel="noreferrer"
                          className="inline-flex items-center gap-1 text-[11px] font-medium text-primary hover:underline pt-0.5"
                        >
                          {h.version_warning ? "Upgrade" : "Install"} ({h.docs_url})
                          <ExternalLink className="h-3 w-3" />
                        </a>
                      ) : null}
                    </div>
                  </div>
                );
              })}
            </div>
          </div>

          <div className="space-y-2">
            <p className="text-xs font-medium text-muted-foreground uppercase tracking-wide">
              Bot Computer Sandbox (Optional)
            </p>
            <div className="rounded-lg border p-3 space-y-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="min-w-0 flex-1">
                  <p className="text-sm font-medium">
                    Docker Cua{" "}
                    {sandboxesQuery.data?.docker_version
                      ? `(v${sandboxesQuery.data.docker_version})`
                      : ""}
                  </p>
                  {sandboxesQuery.data?.docker_endpoint ? (
                    <p className="text-[11px] font-mono text-muted-foreground break-all">
                      Endpoint: {sandboxesQuery.data.docker_endpoint}
                    </p>
                  ) : null}
                  <p className="text-xs text-muted-foreground break-words">
                    {sandboxesQuery.data?.message ?? "Checking Docker daemon..."}
                  </p>
                  <p className="text-[11px] text-muted-foreground mt-1">
                    Optional: bots still work for chat, memory, routines, and integrations without Docker.
                  </p>
                  <p
                    className="text-[11px] text-muted-foreground mt-0.5"
                    data-testid="system-idle-timeout-info"
                  >
                    Default idle auto-shutdown:{" "}
                    {typeof sandboxesQuery.data?.default_idle_timeout_secs === "number"
                      ? sandboxesQuery.data.default_idle_timeout_secs === 0
                        ? "Disabled"
                        : sandboxesQuery.data.default_idle_timeout_secs < 60
                          ? `${sandboxesQuery.data.default_idle_timeout_secs}s`
                          : `${Math.round(sandboxesQuery.data.default_idle_timeout_secs / 60)} min`
                      : "15 min"}{" "}
                    (override per bot in Bot Settings or via{" "}
                    <code className="font-mono">KBOTS_SANDBOX_IDLE_TIMEOUT_SECS</code>)
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <Badge variant={sandboxesQuery.data?.docker_available ? "success" : "secondary"}>
                    {sandboxesQuery.data?.docker_available ? "Docker Ready" : "No Docker"}
                  </Badge>
                  <Badge
                    variant={
                      sandboxesQuery.data?.cua_image_present
                        ? "success"
                        : sandboxesQuery.data?.pull_in_progress
                          ? "secondary"
                          : sandboxesQuery.data?.pull_error
                            ? "warning"
                            : "outline"
                    }
                  >
                    {sandboxesQuery.data?.cua_image_present
                      ? "Cua Image Present"
                      : sandboxesQuery.data?.pull_in_progress
                        ? typeof sandboxesQuery.data.pull_progress_pct === "number"
                          ? `Pulling (${sandboxesQuery.data.pull_progress_pct}%)`
                          : "Pulling..."
                        : sandboxesQuery.data?.pull_error
                          ? "Pull Failed"
                          : "Auto-Pull Ready"}
                  </Badge>
                  {sandboxesQuery.data?.docker_available &&
                  !sandboxesQuery.data?.cua_image_present &&
                  !sandboxesQuery.data?.pull_in_progress ? (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-7 text-xs"
                      data-testid="system-pull-cua-image-btn"
                      disabled={pullingImage}
                      onClick={() => void handlePullCuaImage()}
                    >
                      {pullingImage ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <Download className="h-3.5 w-3.5" />
                      )}
                      {pullingImage ? "Starting..." : "Pull Image"}
                    </Button>
                  ) : null}
                </div>
              </div>
              {sandboxesQuery.data?.pull_in_progress ? (
                <div className="space-y-1">
                  {typeof sandboxesQuery.data.pull_progress_pct === "number" ? (
                    <div className="h-1.5 w-full rounded-full bg-muted overflow-hidden">
                      <div
                        className="h-full bg-primary transition-all duration-300"
                        style={{ width: `${sandboxesQuery.data.pull_progress_pct}%` }}
                      />
                    </div>
                  ) : null}
                  {sandboxesQuery.data.pull_status ? (
                    <p className="text-[11px] font-mono text-muted-foreground truncate">
                      {sandboxesQuery.data.pull_status}
                    </p>
                  ) : null}
                </div>
              ) : null}
              {pullErr ? <p className="text-xs text-destructive">{pullErr}</p> : null}
            </div>
          </div>
        </CardContent>
      </Card>

      {/* Owner-Only Live Logs & Observability */}
      {isOwner ? <SystemLogsPanel /> : null}

      {/* Owner-Only Workspace Users */}
      {isOwner ? (
        <Card data-testid="workspace-users-section">
          <CardHeader>
            <CardTitle className="flex items-center gap-2">
              <Users className="h-4 w-4" />
              Workspace Members (Owner Only)
            </CardTitle>
            <CardDescription>
              Create member accounts and share their one-time generated initial password.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            <form onSubmit={handleCreateMember} className="grid grid-cols-1 sm:grid-cols-3 gap-2">
              <Input
                placeholder="teammate@example.com"
                type="email"
                value={memberEmail}
                onChange={(e) => setMemberEmail(e.target.value)}
                required
              />
              <Input
                placeholder="Display Name"
                value={memberName}
                onChange={(e) => setMemberName(e.target.value)}
                required
              />
              <Button type="submit">
                <UserPlus className="h-4 w-4" />
                Add Member
              </Button>
            </form>

            {userErr ? <p className="text-xs text-destructive">{userErr}</p> : null}

            {createdMemberPw ? (
              <div
                className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-sm space-y-1"
                data-testid="member-initial-password-banner"
              >
                <p className="font-medium">
                  Member created: <code>{createdMemberPw.email}</code>
                </p>
                <p className="text-xs text-muted-foreground">
                  Initial password (shown once):{" "}
                  <code className="font-mono font-semibold text-foreground" data-testid="member-initial-password">
                    {createdMemberPw.password}
                  </code>
                </p>
              </div>
            ) : null}

            <div className="divide-y rounded-lg border">
              {(usersQuery.data ?? []).map((u) => (
                <div key={u.id} className="p-3 flex items-center justify-between gap-2 text-sm">
                  <div className="min-w-0">
                    <p className="font-medium truncate">{u.display_name}</p>
                    <p className="text-xs text-muted-foreground truncate">{u.email}</p>
                  </div>
                  <Badge variant={u.role === "owner" ? "default" : "secondary"}>{u.role}</Badge>
                </div>
              ))}
            </div>
          </CardContent>
        </Card>
      ) : null}

      {/* Change Password */}
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <Shield className="h-4 w-4" />
            Change Password
          </CardTitle>
        </CardHeader>
        <CardContent>
          <form onSubmit={handleChangePassword} className="grid grid-cols-1 sm:grid-cols-3 gap-2" data-testid="change-password-form">
            <Input
              type="password"
              placeholder="Current password"
              value={curPw}
              onChange={(e) => setCurPw(e.target.value)}
              required
            />
            <Input
              type="password"
              placeholder="New password (min 8 chars)"
              minLength={8}
              value={newPw}
              onChange={(e) => setNewPw(e.target.value)}
              required
            />
            <Button type="submit" variant="secondary">
              Update Password
            </Button>
          </form>
          {pwMsg ? (
            <p className="text-xs text-emerald-500 mt-2" data-testid="change-password-success">
              {pwMsg}
            </p>
          ) : null}
          {pwErr ? <p className="text-xs text-destructive mt-2">{pwErr}</p> : null}
        </CardContent>
      </Card>

      {/* Personal API Tokens */}
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <KeyRound className="h-4 w-4" />
            Personal Access Tokens
          </CardTitle>
          <CardDescription>
            Bearer tokens (<code>kb_...</code>) for CLI scripts and future native clients.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <form onSubmit={handleCreateToken} className="flex flex-col sm:flex-row gap-2">
            <Input
              placeholder="Token name (e.g. laptop-cli)"
              value={tokenName}
              onChange={(e) => setTokenName(e.target.value)}
              required
            />
            <Button type="submit">
              <Plus className="h-4 w-4" />
              Create Token
            </Button>
          </form>

          {createdToken ? (
            <div className="rounded-lg border border-emerald-500/40 bg-emerald-500/10 p-3 text-xs space-y-1">
              <p className="font-medium">Copy your new token now (shown once):</p>
              <code className="block break-all font-mono" data-testid="new-api-token">
                {createdToken}
              </code>
            </div>
          ) : null}

          <div className="divide-y rounded-lg border">
            {(tokensQuery.data ?? []).length === 0 ? (
              <p className="p-3 text-xs text-muted-foreground">No API tokens created yet.</p>
            ) : (
              (tokensQuery.data ?? []).map((t) => (
                <div key={t.id} className="p-3 flex items-center justify-between gap-2 text-sm">
                  <div className="min-w-0">
                    <p className="font-medium truncate">{t.name}</p>
                    <p className="text-xs text-muted-foreground">
                      Created {new Date(t.created_at).toLocaleDateString()}
                    </p>
                  </div>
                  <Button
                    size="icon"
                    variant="ghost"
                    aria-label={`Revoke ${t.name}`}
                    onClick={() => handleDeleteToken(t.id)}
                  >
                    <Trash2 className="h-4 w-4 text-destructive" />
                  </Button>
                </div>
              ))
            )}
          </div>
        </CardContent>
      </Card>
    </div>
  );
}
