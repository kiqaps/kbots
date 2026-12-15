import { useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import {
  Activity,
  Cpu,
  Download,
  KeyRound,
  Loader2,
  Plus,
  RefreshCw,
  Shield,
  Sparkles,
  Trash2,
  UserPlus,
  Users,
  type LucideIcon,
} from "lucide-react";
import { api, type AuthStatusResponse, extractErrorMessage } from "@/api/client";
import { LlmProvidersPanel } from "@/components/LlmProvidersPanel";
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";

export type SystemSettingsTab =
  | "runtime"
  | "providers"
  | "logs"
  | "members"
  | "password"
  | "tokens";

interface TabDefinition {
  id: SystemSettingsTab;
  label: string;
  icon: LucideIcon;
  ownerOnly?: boolean;
}

const SYSTEM_SETTINGS_TABS: readonly TabDefinition[] = [
  { id: "runtime", label: "Runtime & Probes", icon: Cpu },
  { id: "providers", label: "LLM Providers", icon: Sparkles, ownerOnly: true },
  { id: "logs", label: "System Logs", icon: Activity, ownerOnly: true },
  { id: "members", label: "Workspace Members", icon: Users, ownerOnly: true },
  { id: "password", label: "Password", icon: Shield },
  { id: "tokens", label: "Access Tokens", icon: KeyRound },
];

export function isSystemSettingsTab(value: string): value is SystemSettingsTab {
  return SYSTEM_SETTINGS_TABS.some((t) => t.id === value);
}

interface SystemSettingsPageProps {
  auth: AuthStatusResponse;
  tab?: SystemSettingsTab;
}

export function SystemSettingsPage({ auth, tab }: SystemSettingsPageProps) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const isOwner = auth.user?.role === "owner";

  const visibleTabs = useMemo(
    () => SYSTEM_SETTINGS_TABS.filter((item) => !item.ownerOnly || isOwner),
    [isOwner],
  );

  const activeTab: SystemSettingsTab =
    tab && visibleTabs.some((item) => item.id === tab) ? tab : "runtime";

  function handleTabChange(nextValue: unknown) {
    if (typeof nextValue !== "string" || !isSystemSettingsTab(nextValue)) return;
    if (!visibleTabs.some((item) => item.id === nextValue)) return;
    void navigate({
      to: "/settings/system",
      search: nextValue === "runtime" ? {} : { tab: nextValue },
      replace: true,
    });
  }

  // Probes
  const harnessesQuery = useQuery({
    queryKey: ["system", "harnesses"],
    enabled: activeTab === "runtime",
    queryFn: async () => (await api.GET("/api/system/harnesses")).data ?? [],
  });
  const sandboxesQuery = useQuery({
    queryKey: ["system", "sandboxes"],
    enabled: activeTab === "runtime",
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
    enabled: activeTab === "tokens",
    queryFn: async () => (await api.GET("/api/auth/tokens")).data ?? [],
  });
  const [tokenName, setTokenName] = useState("");
  const [createdToken, setCreatedToken] = useState<string | null>(null);

  // Profile & handle state
  const [profileName, setProfileName] = useState(auth.user?.display_name ?? "");
  const [profileHandle, setProfileHandle] = useState(auth.user?.handle ?? "");
  const [profileMsg, setProfileMsg] = useState<string | null>(null);
  const [profileErr, setProfileErr] = useState<string | null>(null);
  const [savingProfile, setSavingProfile] = useState(false);

  // Change Password
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [pwMsg, setPwMsg] = useState<string | null>(null);
  const [pwErr, setPwErr] = useState<string | null>(null);

  // Owner-only Users
  const usersQuery = useQuery({
    queryKey: ["workspace", "users"],
    enabled: isOwner && activeTab === "members",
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

  async function handleSaveProfile(e: React.FormEvent) {
    e.preventDefault();
    setProfileMsg(null);
    setProfileErr(null);
    setSavingProfile(true);
    try {
      const { data, error } = await api.PATCH("/api/auth/me", {
        body: {
          display_name: profileName.trim() || undefined,
          handle: profileHandle.trim() || undefined,
        },
      });
      if (error || !data) {
        setProfileErr(await extractErrorMessage(error, "Failed to update profile"));
        return;
      }
      setProfileName(data.display_name);
      setProfileHandle(data.handle);
      setProfileMsg(`Saved profile (@${data.handle}).`);
      await qc.invalidateQueries({ queryKey: ["auth", "status"] });
      await qc.invalidateQueries({ queryKey: ["workspace", "members"] });
    } finally {
      setSavingProfile(false);
    }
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
    <div className="mx-auto max-w-6xl p-4 sm:p-6 space-y-6">
      <div className="border-b pb-4">
        <h1 className="text-xl font-semibold">System &amp; Workspace Settings</h1>
        <p className="text-sm text-muted-foreground mt-1">
          Signed in as <span className="font-medium text-foreground">{auth.user?.email}</span>{" "}
          <Badge variant="secondary">{auth.user?.role}</Badge>
        </p>
      </div>

      <Tabs
        value={activeTab}
        onValueChange={handleTabChange}
        orientation="vertical"
        className="flex flex-col md:flex-row gap-6 items-start"
        data-testid="system-settings-tabs"
      >
        <TabsList
          aria-label="System settings sections"
          data-testid="system-settings-tablist"
          className="flex flex-wrap md:flex-col h-auto w-full md:w-56 shrink-0 items-stretch justify-start gap-1 rounded-lg border bg-muted/30 p-1.5 md:rounded-none md:border-0 md:bg-transparent md:p-0 md:sticky md:top-6"
        >
          {visibleTabs.map((item) => {
            const Icon = item.icon;
            return (
              <TabsTrigger
                key={item.id}
                value={item.id}
                data-testid={`system-settings-tab-${item.id}`}
                className="justify-start gap-2.5 px-3 py-2 text-xs sm:text-sm font-normal rounded-md text-muted-foreground hover:bg-accent/60 hover:text-foreground data-[active]:bg-accent data-[active]:text-accent-foreground data-[active]:font-medium data-[active]:shadow-none data-[selected]:bg-accent data-[selected]:text-accent-foreground data-[selected]:font-medium data-[selected]:shadow-none"
              >
                <Icon className="h-4 w-4 shrink-0" />
                <span className="truncate">{item.label}</span>
              </TabsTrigger>
            );
          })}
        </TabsList>

        <div className="flex-1 min-w-0 w-full">
          {/* Runtime Probes */}
          <TabsContent value="runtime" className="mt-0" data-testid="system-settings-panel-runtime">
            <Card>
              <CardHeader className="flex flex-row items-start justify-between gap-2 space-y-0">
                <div className="space-y-1">
                  <CardTitle className="flex items-center gap-2">
                    <Cpu className="h-4 w-4" />
                    Host Runtime &amp; System Probes
                  </CardTitle>
                  <CardDescription>
                    Embedded Rig agent runtime status and Docker sandbox status
                  </CardDescription>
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
                    Agent Runtimes
                  </p>
                  <div
                    className="grid grid-cols-1 sm:grid-cols-2 gap-2.5"
                    data-testid="harness-probes-grid"
                  >
                    {(harnessesQuery.data ?? []).map((h) => {
                      const cardKey = `${h.kind}:${h.name}`;
                      return (
                        <div
                          key={cardKey}
                          data-testid={`harness-probe-card-${h.kind}`}
                          className="rounded-lg border p-3 flex flex-col justify-between gap-2"
                        >
                          <div className="flex items-start justify-between gap-2">
                            <div className="min-w-0">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <p className="text-sm font-medium truncate">
                                  {h.display_name ?? h.name}
                                </p>
                                <Badge variant="outline" className="text-[10px] px-1.5 py-0 font-mono">
                                  {h.kind}
                                </Badge>
                              </div>
                            </div>
                            {h.available ? (
                              <Badge variant="success" className="shrink-0">
                                Ready
                              </Badge>
                            ) : (
                              <Badge variant="secondary" className="shrink-0">
                                Unconfigured
                              </Badge>
                            )}
                          </div>

                          <div className="space-y-1 text-xs">
                            {h.version ? <p className="text-muted-foreground">v{h.version}</p> : null}
                            {(h.configured_providers?.length ?? 0) > 0 ? (
                              <div className="flex flex-wrap gap-1 pt-0.5">
                                {h.configured_providers!.map((name) => (
                                  <Badge key={name} variant="secondary" className="text-[10px]">
                                    {name}
                                  </Badge>
                                ))}
                              </div>
                            ) : null}
                            {h.message ? (
                              <p className="text-muted-foreground break-words">{h.message}</p>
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
                          Docker{" "}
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
                          Optional: bots still work for chat, memory, routines, and integrations without
                          Docker.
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
                        <Badge
                          variant={sandboxesQuery.data?.docker_available ? "success" : "secondary"}
                        >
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
          </TabsContent>

          {/* Owner-Only LLM Providers */}
          {isOwner ? (
            <TabsContent
              value="providers"
              className="mt-0"
              data-testid="system-settings-panel-providers"
            >
              <LlmProvidersPanel />
            </TabsContent>
          ) : null}

          {/* Owner-Only Live Logs & Observability */}
          {isOwner ? (
            <TabsContent value="logs" className="mt-0" data-testid="system-settings-panel-logs">
              <SystemLogsPanel />
            </TabsContent>
          ) : null}

          {/* Owner-Only Workspace Members */}
          {isOwner ? (
            <TabsContent
              value="members"
              className="mt-0"
              data-testid="system-settings-panel-members"
            >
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
                  <form
                    onSubmit={handleCreateMember}
                    className="grid grid-cols-1 sm:grid-cols-3 gap-2"
                  >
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
                        <code
                          className="font-mono font-semibold text-foreground"
                          data-testid="member-initial-password"
                        >
                          {createdMemberPw.password}
                        </code>
                      </p>
                    </div>
                  ) : null}

                  <div className="divide-y rounded-lg border">
                    {(usersQuery.data ?? []).map((u) => (
                      <div key={u.id} className="p-3 flex items-center justify-between gap-2 text-sm">
                        <div className="min-w-0">
                          <div className="flex items-center gap-1.5">
                            <p className="font-medium truncate">{u.display_name}</p>
                            <Badge variant="outline" className="font-mono text-[10px] px-1.5 py-0">
                              @{u.handle}
                            </Badge>
                          </div>
                          <p className="text-xs text-muted-foreground truncate">{u.email}</p>
                        </div>
                        <Badge variant={u.role === "owner" ? "default" : "secondary"}>
                          {u.role}
                        </Badge>
                      </div>
                    ))}
                  </div>
                </CardContent>
              </Card>
            </TabsContent>
          ) : null}

          {/* Profile, Handle & Password */}
          <TabsContent
            value="password"
            className="mt-0 space-y-4"
            data-testid="system-settings-panel-password"
          >
            <Card>
              <CardHeader>
                <CardTitle className="flex items-center gap-2">
                  <Users className="h-4 w-4" />
                  Your Profile &amp; @Handle
                </CardTitle>
                <CardDescription>
                  Bots and teammates mention you using <code>@{profileHandle || auth.user?.handle || "user"}</code> in team threads to trigger notifications.
                </CardDescription>
              </CardHeader>
              <CardContent>
                <form
                  onSubmit={handleSaveProfile}
                  className="grid grid-cols-1 sm:grid-cols-3 gap-2"
                  data-testid="profile-handle-form"
                >
                  <Input
                    placeholder="Display name"
                    value={profileName}
                    onChange={(e) => setProfileName(e.target.value)}
                    required
                    data-testid="profile-display-name-input"
                  />
                  <div className="relative">
                    <span className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-xs text-muted-foreground font-mono">
                      @
                    </span>
                    <Input
                      placeholder="handle"
                      className="pl-6 font-mono text-xs"
                      value={profileHandle}
                      onChange={(e) => setProfileHandle(e.target.value.replace(/^@+/, ""))}
                      required
                      data-testid="profile-handle-input"
                    />
                  </div>
                  <Button type="submit" disabled={savingProfile} data-testid="profile-save-btn">
                    {savingProfile ? "Saving..." : "Save Profile"}
                  </Button>
                </form>
                {profileMsg ? (
                  <p className="text-xs text-emerald-500 mt-2" data-testid="profile-save-success">
                    {profileMsg}
                  </p>
                ) : null}
                {profileErr ? <p className="text-xs text-destructive mt-2">{profileErr}</p> : null}
              </CardContent>
            </Card>

            <Card>
              <CardHeader>
                <CardTitle className="flex items-center gap-2">
                  <Shield className="h-4 w-4" />
                  Change Password
                </CardTitle>
              </CardHeader>
              <CardContent>
                <form
                  onSubmit={handleChangePassword}
                  className="grid grid-cols-1 sm:grid-cols-3 gap-2"
                  data-testid="change-password-form"
                >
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
          </TabsContent>

          {/* Personal API Tokens */}
          <TabsContent value="tokens" className="mt-0" data-testid="system-settings-panel-tokens">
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
          </TabsContent>
        </div>
      </Tabs>
    </div>
  );
}
