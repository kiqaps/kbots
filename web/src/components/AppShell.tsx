import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useLocation, useNavigate } from "@tanstack/react-router";
import {
  BookOpen,
  Brain,
  Clock,
  FolderOpen,
  LogOut,
  Menu,
  MessageSquare,
  Monitor,
  Moon,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Plug,
  Plus,
  Settings,
  Shield,
  Sun,
  Trash2,
  Users,
} from "lucide-react";
import {
  api,
  extractErrorMessage,
  type AuthStatusResponse,
  type BotResponse,
  type TeamResponse,
  type ThreadRow,
} from "@/api/client";
import { BotFormDialog } from "@/components/BotFormDialog";
import { BotSkillsPanel } from "@/components/BotSkillsPanel";
import { BrandIcon } from "@/components/BrandIcon";
import { ChatPanel } from "@/components/ChatPanel";
import { ComputerPanel } from "@/components/ComputerPanel";
import { MemoryPanel } from "@/components/MemoryPanel";
import { NotificationsPopover } from "@/components/NotificationsPopover";
import { RoutinesPanel } from "@/components/RoutinesPanel";
import { TeamFormDialog } from "@/components/TeamFormDialog";
import { TeamFilesPanel, TeamMembersPanel } from "@/components/TeamPanel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer";
import { useTheme } from "@/hooks/useTheme";
import { formatBotHarnessLabel } from "@/lib/harnessConfig";
import { IntegrationsPage } from "@/pages/IntegrationsPage";
import { SkillsPage } from "@/pages/SkillsPage";
import { SystemSettingsPage, type SystemSettingsTab } from "@/pages/SystemSettingsPage";

type RightTab = "computer" | "routines" | "memory" | "skills";
type TeamRightTab = "members" | "files";
type MobileTab = "chat" | "computer" | "routines" | "settings";

function SandboxDot({ status, provider }: { status?: string; provider?: string }) {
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
  const title = isDisabled
    ? "Bot ready (Computer disabled)"
    : status === "running"
      ? "Computer running"
      : status === "error"
        ? "Computer unavailable (chat still works)"
        : status === "creating" || status === "starting"
          ? "Computer starting..."
          : "Computer powered off (wakes on demand)";
  return (
    <span
      title={title}
      className={`inline-block h-2 w-2 rounded-full shrink-0 ${color}`}
    />
  );
}

interface WorkspaceShellProps {
  auth: AuthStatusResponse;
  routeBotId?: string;
  routeTeamId?: string;
  routeThreadId?: string;
  settingsView?: "integrations" | "skills" | "system" | null;
  systemSettingsTab?: SystemSettingsTab;
  initialSkillId?: string;
}

function useIsDesktop(): boolean {
  const [isDesktop, setIsDesktop] = useState(() =>
    typeof window !== "undefined" ? window.matchMedia("(min-width: 1024px)").matches : true,
  );
  useEffect(() => {
    const mq = window.matchMedia("(min-width: 1024px)");
    const onChange = (e: MediaQueryListEvent) => setIsDesktop(e.matches);
    setIsDesktop(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);
  return isDesktop;
}

export function WorkspaceShell({
  auth,
  routeBotId,
  routeTeamId,
  routeThreadId,
  settingsView = null,
  systemSettingsTab,
  initialSkillId,
}: WorkspaceShellProps) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const location = useLocation();
  const { theme, toggle: toggleTheme } = useTheme();
  const isDesktop = useIsDesktop();

  const [railCollapsed, setRailCollapsed] = useState(false);
  const [rightOpen, setRightOpen] = useState(true);
  const [rightTab, setRightTab] = useState<RightTab>("computer");
  const [teamRightTab, setTeamRightTab] = useState<TeamRightTab>("members");
  const [mobileTab, setMobileTab] = useState<MobileTab>(settingsView ? "settings" : "chat");
  const [mobileRoutinesSubtab, setMobileRoutinesSubtab] = useState<"routines" | "memory" | "skills">(
    "routines",
  );
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(routeThreadId ?? null);
  const [botDialogOpen, setBotDialogOpen] = useState(false);
  const [editingBot, setEditingBot] = useState<BotResponse | null>(null);
  const [confirmDeleteBot, setConfirmDeleteBot] = useState<BotResponse | null>(null);
  const [deletingBotId, setDeletingBotId] = useState<string | null>(null);
  const [deleteBotError, setDeleteBotError] = useState<string | null>(null);
  const [teamDialogOpen, setTeamDialogOpen] = useState(false);
  const [editingTeam, setEditingTeam] = useState<TeamResponse | null>(null);
  const [confirmDeleteTeam, setConfirmDeleteTeam] = useState<TeamResponse | null>(null);
  const [deletingTeamId, setDeletingTeamId] = useState<string | null>(null);
  const [deleteTeamError, setDeleteTeamError] = useState<string | null>(null);
  const [confirmDeleteThread, setConfirmDeleteThread] = useState<ThreadRow | null>(null);
  const [deletingThreadId, setDeletingThreadId] = useState<string | null>(null);
  const [deleteThreadError, setDeleteThreadError] = useState<string | null>(null);
  const [mentionInsertion, setMentionInsertion] = useState<{
    handle: string;
    nonce: number;
  } | null>(null);

  const healthQuery = useQuery({
    queryKey: ["health"],
    queryFn: async () => {
      const { data } = await api.GET("/api/health");
      return data ?? null;
    },
  });

  const botsQuery = useQuery({
    queryKey: ["bots"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/bots");
      if (error) throw error;
      return data ?? [];
    },
    refetchInterval: 5000,
  });

  const teamsQuery = useQuery({
    queryKey: ["teams"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/teams");
      if (error) throw error;
      return data ?? [];
    },
    refetchInterval: 5000,
  });

  const workspaceMembersQuery = useQuery({
    queryKey: ["workspace", "members"],
    queryFn: async () => {
      const { data } = await api.GET("/api/workspace/members");
      return data ?? [];
    },
  });

  const bots = botsQuery.data ?? [];
  const teams = teamsQuery.data ?? [];
  const workspaceMembers = workspaceMembersQuery.data ?? [];

  const isTeamView = Boolean(routeTeamId);
  const activeTeam: TeamResponse | null = routeTeamId
    ? teams.find((t) => t.id === routeTeamId) ?? null
    : null;
  const activeBot: BotResponse | null = isTeamView
    ? null
    : (routeBotId ? bots.find((b) => b.id === routeBotId) : null) ?? bots[0] ?? null;

  // Sync selectedThreadId when navigating directly to a thread URL (e.g. via notification deep-link)
  useEffect(() => {
    if (routeThreadId) {
      setSelectedThreadId(routeThreadId);
    }
  }, [routeThreadId]);

  // Sync mobileTab when route changes to settings vs bot/team
  useEffect(() => {
    if (settingsView) {
      setMobileTab("settings");
    } else if (
      location.pathname.startsWith("/bots/") ||
      location.pathname.startsWith("/teams/") ||
      location.pathname === "/"
    ) {
      setMobileTab((prev) => (prev === "settings" ? "chat" : prev));
    }
  }, [settingsView, location.pathname]);

  const botThreadsQuery = useQuery({
    queryKey: ["threads", activeBot?.id],
    enabled: Boolean(activeBot?.id) && deletingBotId !== activeBot?.id,
    queryFn: async ({ signal }) => {
      const { data, error } = await api.GET("/api/bots/{id}/threads", {
        params: { path: { id: activeBot!.id } },
        signal,
      });
      if (error) throw error;
      return data ?? [];
    },
    refetchInterval: 5000,
  });

  const teamThreadsQuery = useQuery({
    queryKey: ["team-threads", activeTeam?.id],
    enabled: Boolean(activeTeam?.id) && deletingTeamId !== activeTeam?.id,
    queryFn: async ({ signal }) => {
      const { data, error } = await api.GET("/api/teams/{id}/threads", {
        params: { path: { id: activeTeam!.id } },
        signal,
      });
      if (error) throw error;
      return data ?? [];
    },
    refetchInterval: 5000,
  });

  const threads = activeTeam ? (teamThreadsQuery.data ?? []) : (botThreadsQuery.data ?? []);

  // Select first thread when switching bots/teams or when threads load (respecting routeThreadId)
  useEffect(() => {
    if (!activeBot && !activeTeam) {
      setSelectedThreadId(null);
      return;
    }
    if (routeThreadId && threads.some((t) => t.id === routeThreadId)) {
      if (selectedThreadId !== routeThreadId) {
        setSelectedThreadId(routeThreadId);
      }
      return;
    }
    if (selectedThreadId && threads.some((t) => t.id === selectedThreadId)) {
      return;
    }
    if (!routeThreadId) {
      setSelectedThreadId(threads[0]?.id ?? null);
    }
  }, [activeBot?.id, activeTeam?.id, threads, selectedThreadId, routeThreadId]);

  const activeThread: ThreadRow | null =
    threads.find((t) => t.id === selectedThreadId) ??
    (routeThreadId ? threads.find((t) => t.id === routeThreadId) : null) ??
    threads[0] ??
    null;

  async function handleCreateThread(): Promise<ThreadRow | null> {
    if (activeTeam) {
      const { data, error } = await api.POST("/api/teams/{id}/threads", {
        params: { path: { id: activeTeam.id } },
        body: { title: "New Chat" },
      });
      if (error || !data) return null;
      qc.setQueryData<ThreadRow[]>(["team-threads", activeTeam.id], (prev) => [
        data,
        ...(prev ?? []).filter((t) => t.id !== data.id),
      ]);
      setSelectedThreadId(data.id);
      void navigate({
        to: "/teams/$teamId/threads/$threadId",
        params: { teamId: activeTeam.id, threadId: data.id },
      });
      setMobileTab("chat");
      setDrawerOpen(false);
      void qc.invalidateQueries({ queryKey: ["team-threads", activeTeam.id] });
      return data;
    }
    if (!activeBot) return null;
    const { data, error } = await api.POST("/api/bots/{id}/threads", {
      params: { path: { id: activeBot.id } },
      body: { title: "New Chat" },
    });
    if (error || !data) return null;
    qc.setQueryData<ThreadRow[]>(["threads", activeBot.id], (prev) => [
      data,
      ...(prev ?? []).filter((t) => t.id !== data.id),
    ]);
    setSelectedThreadId(data.id);
    if (settingsView) {
      void navigate({
        to: "/bots/$botId/threads/$threadId",
        params: { botId: activeBot.id, threadId: data.id },
      });
    }
    setMobileTab("chat");
    setDrawerOpen(false);
    void qc.invalidateQueries({ queryKey: ["threads", activeBot.id] });
    return data;
  }

  function handleSelectBot(bot: BotResponse) {
    setSelectedThreadId(null);
    setMobileTab("chat");
    setDrawerOpen(false);
    void navigate({ to: "/bots/$botId", params: { botId: bot.id } });
  }

  function handleSelectTeam(team: TeamResponse) {
    setSelectedThreadId(null);
    setMobileTab("chat");
    setDrawerOpen(false);
    void navigate({ to: "/teams/$teamId", params: { teamId: team.id } });
  }

  function handleSelectThread(threadId: string) {
    setSelectedThreadId(threadId);
    setMobileTab("chat");
    setDrawerOpen(false);
    if (activeTeam) {
      void navigate({
        to: "/teams/$teamId/threads/$threadId",
        params: { teamId: activeTeam.id, threadId },
      });
    } else if (activeBot) {
      void navigate({
        to: "/bots/$botId/threads/$threadId",
        params: { botId: activeBot.id, threadId },
      });
    }
  }

  function handleMentionHandle(handle: string) {
    setMentionInsertion({ handle, nonce: Date.now() });
    setMobileTab("chat");
  }

  function openNewTeam() {
    setEditingTeam(null);
    setTeamDialogOpen(true);
    setDrawerOpen(false);
  }

  function openEditTeam(team: TeamResponse) {
    setEditingTeam(team);
    setTeamDialogOpen(true);
    setDrawerOpen(false);
  }

  function requestDeleteTeam(team: TeamResponse) {
    setDeleteTeamError(null);
    setConfirmDeleteTeam(team);
    setDrawerOpen(false);
  }

  async function handleLogout() {
    await api.POST("/api/auth/logout");
    await qc.invalidateQueries({ queryKey: ["auth", "status"] });
    void navigate({ to: "/login" });
  }

  function openNewBot() {
    setEditingBot(null);
    setBotDialogOpen(true);
    setDrawerOpen(false);
  }

  function openEditBot(bot: BotResponse) {
    setEditingBot(bot);
    setBotDialogOpen(true);
    setDrawerOpen(false);
  }

  function requestDeleteBot(bot: BotResponse) {
    setDeleteBotError(null);
    setConfirmDeleteBot(bot);
    setDrawerOpen(false);
  }

  function requestDeleteThread(thread: ThreadRow) {
    setDeleteThreadError(null);
    setConfirmDeleteThread(thread);
    setDrawerOpen(false);
  }

  async function handleConfirmDeleteBot() {
    if (!confirmDeleteBot || deletingBotId) return;
    const target = confirmDeleteBot;
    setDeleteBotError(null);
    setDeletingBotId(target.id);
    try {
      await Promise.all([
        qc.cancelQueries({ queryKey: ["bots", target.id] }),
        qc.cancelQueries({ queryKey: ["threads", target.id] }),
        qc.cancelQueries({ queryKey: ["routines", target.id] }),
      ]);
      const cachedThreads = qc.getQueryData<ThreadRow[]>(["threads", target.id]) ?? [];
      for (const t of cachedThreads) {
        await qc.cancelQueries({ queryKey: ["threads", t.id] });
      }

      const { error } = await api.DELETE("/api/bots/{id}", {
        params: { path: { id: target.id } },
      });
      if (error) {
        setDeleteBotError(await extractErrorMessage(error, "Failed to delete bot"));
        return;
      }

      const remainingBots = (qc.getQueryData<BotResponse[]>(["bots"]) ?? bots).filter(
        (b) => b.id !== target.id,
      );
      qc.setQueryData<BotResponse[]>(["bots"], remainingBots);
      qc.removeQueries({ queryKey: ["bots", target.id] });
      qc.removeQueries({ queryKey: ["threads", target.id] });
      qc.removeQueries({ queryKey: ["routines", target.id] });
      for (const t of cachedThreads) {
        qc.removeQueries({ queryKey: ["threads", t.id] });
      }

      if (editingBot?.id === target.id) {
        setBotDialogOpen(false);
        setEditingBot(null);
      }
      if (activeBot?.id === target.id || routeBotId === target.id) {
        setSelectedThreadId(null);
        if (!settingsView) {
          if (remainingBots.length > 0) {
            void navigate({
              to: "/bots/$botId",
              params: { botId: remainingBots[0].id },
              replace: true,
            });
          } else {
            void navigate({ to: "/", replace: true });
          }
        }
      }
      setConfirmDeleteBot(null);
      void qc.invalidateQueries({ queryKey: ["bots"] });
      void qc.invalidateQueries({ queryKey: ["notifications"] });
    } finally {
      setDeletingBotId(null);
    }
  }

  async function handleConfirmDeleteTeam() {
    if (!confirmDeleteTeam || deletingTeamId) return;
    const target = confirmDeleteTeam;
    setDeleteTeamError(null);
    setDeletingTeamId(target.id);
    try {
      await qc.cancelQueries({ queryKey: ["team-threads", target.id] });
      const cachedThreads = qc.getQueryData<ThreadRow[]>(["team-threads", target.id]) ?? [];
      for (const t of cachedThreads) {
        await qc.cancelQueries({ queryKey: ["threads", t.id] });
      }
      const { error } = await api.DELETE("/api/teams/{id}", {
        params: { path: { id: target.id } },
      });
      if (error) {
        setDeleteTeamError(await extractErrorMessage(error, "Failed to delete team"));
        return;
      }
      const remainingTeams = (qc.getQueryData<TeamResponse[]>(["teams"]) ?? teams).filter(
        (t) => t.id !== target.id,
      );
      qc.setQueryData<TeamResponse[]>(["teams"], remainingTeams);
      qc.removeQueries({ queryKey: ["team-threads", target.id] });
      qc.removeQueries({ queryKey: ["teams", target.id] });
      for (const t of cachedThreads) {
        qc.removeQueries({ queryKey: ["threads", t.id] });
      }
      if (editingTeam?.id === target.id) {
        setTeamDialogOpen(false);
        setEditingTeam(null);
      }
      if (activeTeam?.id === target.id || routeTeamId === target.id) {
        setSelectedThreadId(null);
        if (!settingsView) {
          if (remainingTeams.length > 0) {
            void navigate({
              to: "/teams/$teamId",
              params: { teamId: remainingTeams[0].id },
              replace: true,
            });
          } else if (bots.length > 0) {
            void navigate({
              to: "/bots/$botId",
              params: { botId: bots[0].id },
              replace: true,
            });
          } else {
            void navigate({ to: "/", replace: true });
          }
        }
      }
      setConfirmDeleteTeam(null);
      void qc.invalidateQueries({ queryKey: ["teams"] });
      void qc.invalidateQueries({ queryKey: ["notifications"] });
    } finally {
      setDeletingTeamId(null);
    }
  }

  async function handleConfirmDeleteThread() {
    if (!confirmDeleteThread || deletingThreadId) return;
    const target = confirmDeleteThread;
    const botId = target.bot_id;
    const teamId = target.team_id;
    setDeleteThreadError(null);
    setDeletingThreadId(target.id);
    try {
      await qc.cancelQueries({ queryKey: ["threads", target.id] });

      const { error } = await api.DELETE("/api/threads/{id}", {
        params: { path: { id: target.id } },
      });
      if (error) {
        setDeleteThreadError(await extractErrorMessage(error, "Failed to delete thread"));
        return;
      }

      const listKey = teamId ? ["team-threads", teamId] : ["threads", botId];
      const remainingThreads = (
        qc.getQueryData<ThreadRow[]>(listKey) ?? threads
      ).filter((t) => t.id !== target.id);
      qc.setQueryData<ThreadRow[]>(listKey, remainingThreads);
      qc.removeQueries({ queryKey: ["threads", target.id] });

      if (selectedThreadId === target.id) {
        const nextThreadId = remainingThreads[0]?.id ?? null;
        setSelectedThreadId(nextThreadId);
        if (teamId) {
          if (nextThreadId) {
            void navigate({
              to: "/teams/$teamId/threads/$threadId",
              params: { teamId, threadId: nextThreadId },
              replace: true,
            });
          } else {
            void navigate({ to: "/teams/$teamId", params: { teamId }, replace: true });
          }
        } else if (botId && routeThreadId === target.id) {
          void navigate({ to: "/bots/$botId", params: { botId }, replace: true });
        }
      }
      setConfirmDeleteThread(null);
      void qc.invalidateQueries({ queryKey: listKey });
      void qc.invalidateQueries({ queryKey: ["notifications"] });
    } finally {
      setDeletingThreadId(null);
    }
  }

  function openSystemSettings(tab?: SystemSettingsTab) {
    void navigate({
      to: "/settings/system",
      search: tab && tab !== "runtime" ? { tab } : {},
    });
  }

  const emulatorMode = Boolean(healthQuery.data?.emulator_mode);
  const isOwner = Boolean(auth.dev_no_auth || auth.user?.role === "owner");

  const sidebarContent = (isDrawer: boolean) => {
    const isCollapsed = railCollapsed && !isDrawer;
    return (
      <div className="flex flex-col h-full min-h-0 gap-3">
        {/* Workspace Header */}
        <div
          className={`flex items-center gap-2 ${
            isCollapsed ? "justify-center" : "justify-between px-1"
          }`}
        >
          <div className={`flex items-center gap-2 ${isCollapsed ? "shrink-0" : "min-w-0"}`}>
            <BrandIcon
              className="h-7 w-7"
              data-testid={isDrawer ? "drawer-app-icon" : "sidebar-app-icon"}
            />
            {!isCollapsed ? (
              <div className="min-w-0">
                <p className="text-sm font-semibold leading-tight truncate">
                  {auth.workspace?.name ?? "kbots"}
                </p>
                {emulatorMode ? (
                  <Badge variant="warning" className="text-[10px] px-1.5 py-0">
                    Emulator
                  </Badge>
                ) : null}
              </div>
            ) : null}
          </div>
          {!isDrawer && !isCollapsed ? (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="h-7 w-7 shrink-0"
              onClick={() => setRailCollapsed(true)}
              aria-label="Collapse sidebar"
              title="Collapse sidebar"
              data-testid="sidebar-toggle-btn"
            >
              <PanelLeftClose className="h-4 w-4" />
            </Button>
          ) : null}
        </div>

        {/* Bots Section */}
        <div className="space-y-1.5">
          {!isCollapsed ? (
            <div className="flex items-center justify-between px-1">
              <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                Bots
              </span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 px-1.5 text-xs"
                data-testid={isDrawer ? "drawer-new-bot-btn" : "new-bot-btn"}
                onClick={openNewBot}
              >
                <Plus className="h-3.5 w-3.5 mr-0.5" />
                New
              </Button>
            </div>
          ) : (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="w-full h-8"
              onClick={openNewBot}
              title="New Bot"
            >
              <Plus className="h-4 w-4" />
            </Button>
          )}

          <div className="space-y-0.5 max-h-44 overflow-y-auto">
            {bots.map((b) => {
              const isActive = !settingsView && activeBot?.id === b.id;
              return (
                <div
                  key={b.id}
                  className={`group flex items-center gap-1.5 rounded-md py-1.5 text-sm transition-colors ${
                    isCollapsed ? "justify-center px-1" : "px-2"
                  } ${
                    isActive
                      ? "bg-accent text-accent-foreground font-medium"
                      : "hover:bg-accent/60 text-foreground"
                  }`}
                >
                  <button
                    type="button"
                    className={`flex flex-1 items-center gap-2 min-w-0 cursor-pointer ${
                      isCollapsed ? "justify-center" : "text-left"
                    }`}
                    onClick={() => handleSelectBot(b)}
                    title={isCollapsed ? b.name : undefined}
                    data-testid={`bot-item-${b.id}`}
                  >
                    <SandboxDot status={b.sandbox_state} provider={b.sandbox_provider} />
                    {!isCollapsed ? (
                      <>
                        <span className="truncate">{b.name}</span>
                        {b.manages_environment ? (
                          <span
                            title="Manages kbots environment"
                            data-testid={`bot-env-badge-${b.id}`}
                            className="shrink-0 text-amber-600 dark:text-amber-400"
                          >
                            <Shield className="h-3 w-3" />
                          </span>
                        ) : null}
                      </>
                    ) : null}
                  </button>
                  {!isCollapsed ? (
                    <div className="flex items-center gap-0.5 shrink-0">
                      <button
                        type="button"
                        aria-label={`Edit ${b.name}`}
                        title={`Edit ${b.name}`}
                        data-testid={isDrawer ? `drawer-edit-bot-btn-${b.id}` : `edit-bot-btn-${b.id}`}
                        className="opacity-60 hover:opacity-100 p-0.5 rounded hover:bg-background/60 cursor-pointer"
                        onClick={() => openEditBot(b)}
                      >
                        <Pencil className="h-3 w-3" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Delete ${b.name}`}
                        title={`Delete ${b.name}`}
                        data-testid={
                          isDrawer ? `drawer-delete-bot-btn-${b.id}` : `delete-bot-btn-${b.id}`
                        }
                        className="opacity-60 hover:opacity-100 hover:text-destructive p-0.5 rounded hover:bg-background/60 cursor-pointer"
                        onClick={() => requestDeleteBot(b)}
                      >
                        <Trash2 className="h-3 w-3" />
                      </button>
                    </div>
                  ) : null}
                </div>
              );
            })}
            {bots.length === 0 && !isCollapsed ? (
              <p className="px-2 py-1 text-xs text-muted-foreground">No bots yet.</p>
            ) : null}
          </div>
        </div>

        {/* Teams Section */}
        <div className="space-y-1.5 border-t pt-2.5">
          {!isCollapsed ? (
            <div className="flex items-center justify-between px-1">
              <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                Teams
              </span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 px-1.5 text-xs"
                data-testid={isDrawer ? "drawer-new-team-btn" : "new-team-btn"}
                onClick={openNewTeam}
                disabled={bots.length === 0}
                title={bots.length === 0 ? "Create a bot first" : "Create a new team"}
              >
                <Plus className="h-3.5 w-3.5 mr-0.5" />
                New
              </Button>
            </div>
          ) : (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="w-full h-8"
              onClick={openNewTeam}
              disabled={bots.length === 0}
              title="New Team"
            >
              <Users className="h-4 w-4" />
            </Button>
          )}

          <div className="space-y-0.5 max-h-36 overflow-y-auto">
            {teams.map((t) => {
              const isActive = !settingsView && activeTeam?.id === t.id;
              return (
                <div
                  key={t.id}
                  className={`group flex items-center gap-1.5 rounded-md py-1.5 text-sm transition-colors ${
                    isCollapsed ? "justify-center px-1" : "px-2"
                  } ${
                    isActive
                      ? "bg-accent text-accent-foreground font-medium"
                      : "hover:bg-accent/60 text-foreground"
                  }`}
                >
                  <button
                    type="button"
                    className={`flex flex-1 items-center gap-2 min-w-0 cursor-pointer ${
                      isCollapsed ? "justify-center" : "text-left"
                    }`}
                    onClick={() => handleSelectTeam(t)}
                    title={isCollapsed ? t.name : undefined}
                    data-testid={`team-item-${t.id}`}
                  >
                    <Users className="h-3.5 w-3.5 shrink-0 text-primary" />
                    {!isCollapsed ? (
                      <>
                        <span className="truncate">{t.name}</span>
                        <Badge variant="outline" className="text-[9px] px-1 py-0 shrink-0">
                          {t.bots.length}
                        </Badge>
                      </>
                    ) : null}
                  </button>
                  {!isCollapsed ? (
                    <div className="flex items-center gap-0.5 shrink-0">
                      <button
                        type="button"
                        aria-label={`Edit ${t.name}`}
                        title={`Edit ${t.name}`}
                        data-testid={
                          isDrawer ? `drawer-edit-team-btn-${t.id}` : `edit-team-btn-${t.id}`
                        }
                        className="opacity-60 hover:opacity-100 p-0.5 rounded hover:bg-background/60 cursor-pointer"
                        onClick={() => openEditTeam(t)}
                      >
                        <Pencil className="h-3 w-3" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Delete ${t.name}`}
                        title={`Delete ${t.name}`}
                        data-testid={
                          isDrawer ? `drawer-delete-team-btn-${t.id}` : `delete-team-btn-${t.id}`
                        }
                        className="opacity-60 hover:opacity-100 hover:text-destructive p-0.5 rounded hover:bg-background/60 cursor-pointer"
                        onClick={() => requestDeleteTeam(t)}
                      >
                        <Trash2 className="h-3 w-3" />
                      </button>
                    </div>
                  ) : null}
                </div>
              );
            })}
            {teams.length === 0 && !isCollapsed ? (
              <p className="px-2 py-1 text-xs text-muted-foreground">No teams yet.</p>
            ) : null}
          </div>
        </div>

        {/* Threads Section */}
        {(activeBot || activeTeam) && !isCollapsed ? (
          <div className="flex-1 min-h-0 flex flex-col space-y-1.5 border-t pt-2.5">
            <div className="flex items-center justify-between px-1">
              <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                Threads
              </span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 px-1.5 text-xs"
                data-testid={isDrawer ? "drawer-new-thread-btn" : "new-thread-btn"}
                onClick={() => void handleCreateThread()}
              >
                <Plus className="h-3.5 w-3.5 mr-0.5" />
                New
              </Button>
            </div>
            <div className="flex-1 overflow-y-auto space-y-0.5 pr-0.5">
              {threads.map((t) => {
                const isSelected = !settingsView && activeThread?.id === t.id;
                const threadLabel = t.title || "Untitled Thread";
                return (
                  <div
                    key={t.id}
                    className={`group flex items-center gap-1 rounded-md px-2 py-1.5 text-xs transition-colors ${
                      isSelected
                        ? "bg-primary/10 text-foreground font-medium"
                        : "text-muted-foreground hover:bg-accent/60 hover:text-foreground"
                    }`}
                  >
                    <button
                      type="button"
                      onClick={() => handleSelectThread(t.id)}
                      data-testid={`thread-item-${t.id}`}
                      className="flex flex-1 items-center justify-between gap-1.5 min-w-0 text-left cursor-pointer"
                    >
                      <span className="truncate">{threadLabel}</span>
                      {t.origin && t.origin !== "chat" ? (
                        <Badge variant="outline" className="text-[9px] px-1 py-0 shrink-0">
                          {t.origin}
                        </Badge>
                      ) : null}
                    </button>
                    <button
                      type="button"
                      aria-label={`Delete thread ${threadLabel}`}
                      title="Delete thread"
                      data-testid={
                        isDrawer
                          ? `drawer-delete-thread-btn-${t.id}`
                          : `delete-thread-btn-${t.id}`
                      }
                      className="opacity-60 hover:opacity-100 hover:text-destructive p-0.5 rounded hover:bg-background/60 shrink-0 cursor-pointer"
                      onClick={() => requestDeleteThread(t)}
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  </div>
                );
              })}
              {threads.length === 0 ? (
                <p className="px-2 py-1 text-xs text-muted-foreground">
                  Start chatting to create a thread.
                </p>
              ) : null}
            </div>
          </div>
        ) : (
          <div className="flex-1" />
        )}

        {/* Footer Nav */}
        <div className="border-t pt-2.5 space-y-1 shrink-0">
          <button
            type="button"
            onClick={() => {
              setDrawerOpen(false);
              void navigate({ to: "/settings/integrations" });
            }}
            title={isCollapsed ? "Integrations" : undefined}
            data-testid={isDrawer ? "drawer-nav-integrations" : "nav-integrations"}
            className={`w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-xs transition-colors cursor-pointer ${
              isCollapsed ? "justify-center" : ""
            } ${
              settingsView === "integrations"
                ? "bg-accent text-accent-foreground font-medium"
                : "text-muted-foreground hover:bg-accent/60 hover:text-foreground"
            }`}
          >
            <Plug className="h-4 w-4 shrink-0" />
            {!isCollapsed ? <span>Integrations</span> : null}
          </button>

          <button
            type="button"
            onClick={() => {
              setDrawerOpen(false);
              void navigate({ to: "/settings/skills", search: {} });
            }}
            title={isCollapsed ? "Skills" : undefined}
            data-testid={isDrawer ? "drawer-nav-skills" : "nav-skills"}
            className={`w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-xs transition-colors cursor-pointer ${
              isCollapsed ? "justify-center" : ""
            } ${
              settingsView === "skills"
                ? "bg-accent text-accent-foreground font-medium"
                : "text-muted-foreground hover:bg-accent/60 hover:text-foreground"
            }`}
          >
            <BookOpen className="h-4 w-4 shrink-0" />
            {!isCollapsed ? <span>Skills</span> : null}
          </button>

          <button
            type="button"
            onClick={() => {
              setDrawerOpen(false);
              void navigate({ to: "/settings/system" });
            }}
            title={isCollapsed ? "System Settings" : undefined}
            data-testid={isDrawer ? "drawer-nav-system" : "nav-system"}
            className={`w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-xs transition-colors cursor-pointer ${
              isCollapsed ? "justify-center" : ""
            } ${
              settingsView === "system"
                ? "bg-accent text-accent-foreground font-medium"
                : "text-muted-foreground hover:bg-accent/60 hover:text-foreground"
            }`}
          >
            <Settings className="h-4 w-4 shrink-0" />
            {!isCollapsed ? <span>System Settings</span> : null}
          </button>

          {!auth.dev_no_auth && auth.user ? (
            <button
              type="button"
              onClick={() => void handleLogout()}
              title={isCollapsed ? `Sign out (${auth.user.display_name || auth.user.email})` : undefined}
              data-testid={isDrawer ? "drawer-logout-btn" : "logout-btn"}
              className={`w-full flex items-center gap-2 rounded-md px-2 py-1.5 text-xs text-muted-foreground hover:bg-accent/60 hover:text-foreground cursor-pointer ${
                isCollapsed ? "justify-center" : ""
              }`}
            >
              <LogOut className="h-4 w-4 shrink-0" />
              {!isCollapsed ? (
                <span className="truncate">Sign out ({auth.user.display_name || auth.user.email})</span>
              ) : null}
            </button>
          ) : null}
        </div>
      </div>
    );
  };

  const emptyBotCard = (
    <div className="flex flex-1 items-center justify-center p-6">
      <div className="max-w-sm text-center space-y-4">
        <BrandIcon className="mx-auto h-14 w-14" />
        <div className="space-y-1">
          <h2 className="text-lg font-semibold">Create your first Bot</h2>
          <p className="text-sm text-muted-foreground">
            Each bot gets an embedded Rig AI runtime, persistent memory, routines, integrations, and an optional Linux Computer sandbox.
          </p>
        </div>
        <Button onClick={openNewBot} data-testid="empty-create-bot-btn">
          <Plus className="h-4 w-4 mr-1.5" />
          Create Bot
        </Button>
      </div>
    </div>
  );

  return (
    <div className="h-dvh w-full max-w-full overflow-hidden bg-background text-foreground flex flex-col lg:flex-row">
      {/* Desktop Left Rail (>= 1024px) */}
      {isDesktop ? (
      <aside
        className={`flex flex-col border-r border-sidebar-border bg-sidebar text-sidebar-foreground p-2.5 shrink-0 transition-[width] ${
          railCollapsed ? "w-14" : "w-64"
        }`}
        data-testid="desktop-sidebar"
      >
        {sidebarContent(false)}
      </aside>
      ) : null}

      {/* Main Column */}
      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">
        {/* Top Bar */}
        <header
          className="h-12 border-b px-3 flex items-center justify-between gap-2 shrink-0 bg-card/85 backdrop-blur-xs"
          data-testid="workspace-topbar"
        >
          <div className="flex items-center gap-2 min-w-0">
            {/* Desktop Collapsed Sidebar Expand Trigger */}
            {isDesktop && railCollapsed ? (
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="h-8 w-8 shrink-0"
                onClick={() => setRailCollapsed(false)}
                aria-label="Expand sidebar"
                title="Expand sidebar"
                data-testid="sidebar-toggle-btn"
              >
                <PanelLeftOpen className="h-4 w-4" />
              </Button>
            ) : null}

            {/* Mobile Drawer Trigger */}
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="lg:hidden h-8 w-8 shrink-0"
              aria-label="Open navigation drawer"
              data-testid="mobile-menu-btn"
              onClick={() => setDrawerOpen(true)}
            >
              <Menu className="h-4 w-4" />
            </Button>

            {settingsView ? (
              <span className="font-semibold text-sm truncate">
                {settingsView === "integrations"
                  ? "Integrations"
                  : settingsView === "skills"
                    ? "Skills"
                    : "System Settings"}
              </span>
            ) : activeTeam ? (
              <div className="flex items-center gap-2 min-w-0">
                <Users className="h-4 w-4 text-primary shrink-0" />
                <span className="font-semibold text-sm truncate" data-testid="active-team-name">
                  {activeTeam.name}
                </span>
                <Badge variant="outline" className="hidden sm:inline-flex text-[10px]">
                  {activeTeam.bots.length} {activeTeam.bots.length === 1 ? "bot" : "bots"}
                </Badge>
              </div>
            ) : activeBot ? (
              <div className="flex items-center gap-2 min-w-0">
                <SandboxDot status={activeBot.sandbox_state} provider={activeBot.sandbox_provider} />
                <span className="font-semibold text-sm truncate" data-testid="active-bot-name">
                  {activeBot.name}
                </span>
                {activeBot.manages_environment ? (
                  <Badge
                    variant="warning"
                    className="hidden sm:inline-flex items-center gap-1 text-[10px]"
                    data-testid="active-bot-env-manager-badge"
                  >
                    <Shield className="h-3 w-3" />
                    Env Manager
                  </Badge>
                ) : null}
                <Badge variant="outline" className="hidden sm:inline-flex text-[10px]">
                  {formatBotHarnessLabel(activeBot)}
                </Badge>
              </div>
            ) : (
              <span className="font-semibold text-sm truncate">kbots</span>
            )}
          </div>

          <div className="flex items-center gap-1.5 shrink-0">
            {!settingsView && (activeBot || activeTeam) ? (
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="hidden lg:inline-flex h-8 text-xs"
                onClick={() => setRightOpen((v) => !v)}
                data-testid="toggle-right-pane-btn"
              >
                {rightOpen ? (
                  <>
                    <PanelRightClose className="h-3.5 w-3.5 mr-1" />
                    Hide Panel
                  </>
                ) : (
                  <>
                    <PanelRightOpen className="h-3.5 w-3.5 mr-1" />
                    {activeTeam ? "Members & Files" : "Computer & Tools"}
                  </>
                )}
              </Button>
            ) : null}

            <NotificationsPopover />

            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="h-8 w-8"
              onClick={toggleTheme}
              aria-label="Toggle theme"
              data-testid="theme-toggle-btn"
            >
              {theme === "dark" ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />}
            </Button>
          </div>
        </header>

        {/* Desktop Content (>= 1024px) */}
        {isDesktop ? (
        <div className="flex flex-1 min-h-0 min-w-0 overflow-hidden">
          {settingsView === "integrations" ? (
            <div className="flex-1 overflow-y-auto">
              <IntegrationsPage auth={auth} />
            </div>
          ) : settingsView === "skills" ? (
            <div className="flex-1 overflow-y-auto">
              <SkillsPage auth={auth} initialSkillId={initialSkillId} />
            </div>
          ) : settingsView === "system" ? (
            <div className="flex-1 overflow-y-auto">
              <SystemSettingsPage auth={auth} tab={systemSettingsTab} />
            </div>
          ) : activeTeam ? (
            <>
              <div className="flex-1 min-w-0 min-h-0 flex flex-col">
                <ChatPanel
                  team={activeTeam}
                  allBots={bots}
                  workspaceMembers={workspaceMembers}
                  currentUserHandle={auth.user?.handle}
                  thread={activeThread}
                  onCreateThread={handleCreateThread}
                  onDeleteThread={requestDeleteThread}
                  suspendStream={
                    deletingTeamId === activeTeam.id ||
                    (Boolean(activeThread?.id) && deletingThreadId === activeThread?.id)
                  }
                  onOpenSystemSettings={openSystemSettings}
                  mentionInsertion={mentionInsertion}
                />
              </div>

              {rightOpen ? (
                <section
                  className="w-[40%] max-w-[560px] min-w-[340px] border-l flex flex-col min-h-0 bg-card/20"
                  data-testid="desktop-team-right-pane"
                >
                  <div className="border-b px-2 py-1.5 flex items-center gap-1 shrink-0">
                    <Button
                      type="button"
                      size="sm"
                      variant={teamRightTab === "members" ? "secondary" : "ghost"}
                      className="h-7 text-xs flex-1"
                      data-testid="right-tab-members"
                      onClick={() => setTeamRightTab("members")}
                    >
                      <Users className="h-3.5 w-3.5 mr-1" />
                      Members ({activeTeam.bots.length})
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant={teamRightTab === "files" ? "secondary" : "ghost"}
                      className="h-7 text-xs flex-1"
                      data-testid="right-tab-files"
                      onClick={() => setTeamRightTab("files")}
                    >
                      <FolderOpen className="h-3.5 w-3.5 mr-1" />
                      Files
                    </Button>
                  </div>
                  <div className="flex-1 min-h-0 overflow-hidden">
                    {teamRightTab === "members" ? (
                      <TeamMembersPanel
                        team={activeTeam}
                        allBots={bots}
                        onMentionHandle={handleMentionHandle}
                        onOpenBot={(botId) =>
                          void navigate({ to: "/bots/$botId", params: { botId } })
                        }
                        onEditTeam={openEditTeam}
                      />
                    ) : (
                      <TeamFilesPanel teamId={activeTeam.id} />
                    )}
                  </div>
                </section>
              ) : null}
            </>
          ) : !activeBot ? (
            emptyBotCard
          ) : (
            <>
              <div className="flex-1 min-w-0 min-h-0 flex flex-col">
                <ChatPanel
                  bot={activeBot}
                  thread={activeThread}
                  onCreateThread={handleCreateThread}
                  onDeleteThread={requestDeleteThread}
                  suspendStream={
                    deletingBotId === activeBot.id ||
                    (Boolean(activeThread?.id) && deletingThreadId === activeThread?.id)
                  }
                  onOpenSystemSettings={openSystemSettings}
                />
              </div>

              {rightOpen ? (
                <section
                  className="w-[46%] max-w-[680px] min-w-[380px] border-l flex flex-col min-h-0 bg-card/20"
                  data-testid="desktop-right-pane"
                >
                  <div className="border-b px-2 py-1.5 flex items-center gap-1 shrink-0">
                    <Button
                      type="button"
                      size="sm"
                      variant={rightTab === "computer" ? "secondary" : "ghost"}
                      className="h-7 text-xs flex-1"
                      data-testid="right-tab-computer"
                      onClick={() => setRightTab("computer")}
                    >
                      <Monitor className="h-3.5 w-3.5 mr-1" />
                      Computer
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant={rightTab === "routines" ? "secondary" : "ghost"}
                      className="h-7 text-xs flex-1"
                      data-testid="right-tab-routines"
                      onClick={() => setRightTab("routines")}
                    >
                      <Clock className="h-3.5 w-3.5 mr-1" />
                      Routines
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant={rightTab === "memory" ? "secondary" : "ghost"}
                      className="h-7 text-xs flex-1"
                      data-testid="right-tab-memory"
                      onClick={() => setRightTab("memory")}
                    >
                      <Brain className="h-3.5 w-3.5 mr-1" />
                      Memory
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant={rightTab === "skills" ? "secondary" : "ghost"}
                      className="h-7 text-xs flex-1"
                      data-testid="right-tab-skills"
                      onClick={() => setRightTab("skills")}
                    >
                      <BookOpen className="h-3.5 w-3.5 mr-1" />
                      Skills
                    </Button>
                  </div>
                  <div className="flex-1 min-h-0 overflow-hidden">
                    {rightTab === "computer" ? (
                      <ComputerPanel
                        botId={activeBot.id}
                        suspendLive={deletingBotId === activeBot.id}
                        onOpenSystemSettings={() => openSystemSettings("runtime")}
                        onEditBot={() => openEditBot(activeBot)}
                      />
                    ) : rightTab === "routines" ? (
                      <RoutinesPanel
                        botId={activeBot.id}
                        onSelectThread={handleSelectThread}
                      />
                    ) : rightTab === "memory" ? (
                      <MemoryPanel botId={activeBot.id} />
                    ) : (
                      <BotSkillsPanel
                        botId={activeBot.id}
                        threadId={activeThread?.id ?? null}
                      />
                    )}
                  </div>
                </section>
              ) : null}
            </>
          )}
        </div>
        ) : (
        /* Mobile / Tablet Content (< 1024px) */
        <div className="flex flex-1 min-h-0 min-w-0 flex-col overflow-hidden pb-14">
          {mobileTab === "settings" || settingsView ? (
            <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
              <div className="border-b px-3 py-2 flex items-center gap-2 shrink-0 bg-muted/20">
                <Button
                  type="button"
                  size="sm"
                  variant={settingsView === "integrations" || !settingsView ? "secondary" : "ghost"}
                  className="h-7 text-xs flex-1"
                  data-testid="mobile-settings-integrations"
                  onClick={() => void navigate({ to: "/settings/integrations" })}
                >
                  <Plug className="h-3.5 w-3.5 mr-1" />
                  Integrations
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={settingsView === "skills" ? "secondary" : "ghost"}
                  className="h-7 text-xs flex-1"
                  data-testid="mobile-settings-skills"
                  onClick={() => void navigate({ to: "/settings/skills", search: {} })}
                >
                  <BookOpen className="h-3.5 w-3.5 mr-1" />
                  Skills
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={settingsView === "system" ? "secondary" : "ghost"}
                  className="h-7 text-xs flex-1"
                  data-testid="mobile-settings-system"
                  onClick={() => void navigate({ to: "/settings/system" })}
                >
                  <Settings className="h-3.5 w-3.5 mr-1" />
                  System
                </Button>
              </div>
              <div className="flex-1 overflow-y-auto">
                {settingsView === "system" ? (
                  <SystemSettingsPage auth={auth} tab={systemSettingsTab} />
                ) : settingsView === "skills" ? (
                  <SkillsPage auth={auth} initialSkillId={initialSkillId} />
                ) : (
                  <IntegrationsPage auth={auth} />
                )}
              </div>
            </div>
          ) : activeTeam ? (
            mobileTab === "chat" ? (
              <ChatPanel
                team={activeTeam}
                allBots={bots}
                workspaceMembers={workspaceMembers}
                currentUserHandle={auth.user?.handle}
                thread={activeThread}
                onCreateThread={handleCreateThread}
                onDeleteThread={requestDeleteThread}
                suspendStream={
                  deletingTeamId === activeTeam.id ||
                  (Boolean(activeThread?.id) && deletingThreadId === activeThread?.id)
                }
                onOpenSystemSettings={openSystemSettings}
                mentionInsertion={mentionInsertion}
              />
            ) : mobileTab === "computer" ? (
              <TeamMembersPanel
                team={activeTeam}
                allBots={bots}
                onMentionHandle={handleMentionHandle}
                onOpenBot={(botId) => void navigate({ to: "/bots/$botId", params: { botId } })}
                onEditTeam={openEditTeam}
              />
            ) : (
              <TeamFilesPanel teamId={activeTeam.id} />
            )
          ) : !activeBot ? (
            emptyBotCard
          ) : mobileTab === "chat" ? (
            <ChatPanel
              bot={activeBot}
              thread={activeThread}
              onCreateThread={handleCreateThread}
              onDeleteThread={requestDeleteThread}
              suspendStream={
                deletingBotId === activeBot.id ||
                (Boolean(activeThread?.id) && deletingThreadId === activeThread?.id)
              }
              onOpenSystemSettings={openSystemSettings}
            />
          ) : mobileTab === "computer" ? (
            <ComputerPanel
              botId={activeBot.id}
              suspendLive={deletingBotId === activeBot.id}
              onOpenSystemSettings={() => openSystemSettings("runtime")}
              onEditBot={() => openEditBot(activeBot)}
            />
          ) : (
            <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
              <div className="border-b px-3 py-1.5 flex items-center gap-2 shrink-0 bg-muted/20">
                <Button
                  type="button"
                  size="sm"
                  variant={mobileRoutinesSubtab === "routines" ? "secondary" : "ghost"}
                  className="h-7 text-xs flex-1"
                  data-testid="mobile-subtab-routines"
                  onClick={() => setMobileRoutinesSubtab("routines")}
                >
                  <Clock className="h-3.5 w-3.5 mr-1" />
                  Routines
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={mobileRoutinesSubtab === "memory" ? "secondary" : "ghost"}
                  className="h-7 text-xs flex-1"
                  data-testid="mobile-subtab-memory"
                  onClick={() => setMobileRoutinesSubtab("memory")}
                >
                  <Brain className="h-3.5 w-3.5 mr-1" />
                  Memory
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={mobileRoutinesSubtab === "skills" ? "secondary" : "ghost"}
                  className="h-7 text-xs flex-1"
                  data-testid="mobile-subtab-skills"
                  onClick={() => setMobileRoutinesSubtab("skills")}
                >
                  <BookOpen className="h-3.5 w-3.5 mr-1" />
                  Skills
                </Button>
              </div>
              <div className="flex-1 min-h-0 overflow-hidden">
                {mobileRoutinesSubtab === "routines" ? (
                  <RoutinesPanel
                    botId={activeBot.id}
                    onSelectThread={handleSelectThread}
                  />
                ) : mobileRoutinesSubtab === "memory" ? (
                  <MemoryPanel botId={activeBot.id} />
                ) : (
                  <BotSkillsPanel
                    botId={activeBot.id}
                    threadId={activeThread?.id ?? null}
                  />
                )}
              </div>
            </div>
          )}
        </div>
        )}

        {/* Mobile Fixed Bottom Tab Bar (< 1024px) */}
        <nav
          className="lg:hidden fixed bottom-0 inset-x-0 h-14 border-t bg-background/95 backdrop-blur grid grid-cols-4 z-40"
          aria-label="Primary mobile navigation"
          data-testid="mobile-bottom-nav"
        >
          <button
            type="button"
            data-testid="mobile-tab-chat"
            onClick={() => {
              setMobileTab("chat");
              if (settingsView) {
                if (activeTeam) {
                  void navigate({ to: "/teams/$teamId", params: { teamId: activeTeam.id } });
                } else if (activeBot) {
                  void navigate({ to: "/bots/$botId", params: { botId: activeBot.id } });
                } else {
                  void navigate({ to: "/" });
                }
              }
            }}
            className={`flex flex-col items-center justify-center gap-0.5 text-[11px] cursor-pointer ${
              mobileTab === "chat" && !settingsView
                ? "text-primary font-medium"
                : "text-muted-foreground"
            }`}
          >
            <MessageSquare className="h-4 w-4" />
            <span>Chat</span>
          </button>

          <button
            type="button"
            data-testid="mobile-tab-computer"
            onClick={() => {
              setMobileTab("computer");
              if (settingsView) {
                if (activeTeam) {
                  void navigate({ to: "/teams/$teamId", params: { teamId: activeTeam.id } });
                } else if (activeBot) {
                  void navigate({ to: "/bots/$botId", params: { botId: activeBot.id } });
                } else {
                  void navigate({ to: "/" });
                }
              }
            }}
            className={`flex flex-col items-center justify-center gap-0.5 text-[11px] cursor-pointer ${
              mobileTab === "computer" && !settingsView
                ? "text-primary font-medium"
                : "text-muted-foreground"
            }`}
          >
            {activeTeam ? (
              <>
                <Users className="h-4 w-4" />
                <span>Members</span>
              </>
            ) : (
              <>
                <Monitor className="h-4 w-4" />
                <span>Computer</span>
              </>
            )}
          </button>

          <button
            type="button"
            data-testid="mobile-tab-routines"
            onClick={() => {
              setMobileTab("routines");
              if (settingsView) {
                if (activeTeam) {
                  void navigate({ to: "/teams/$teamId", params: { teamId: activeTeam.id } });
                } else if (activeBot) {
                  void navigate({ to: "/bots/$botId", params: { botId: activeBot.id } });
                } else {
                  void navigate({ to: "/" });
                }
              }
            }}
            className={`flex flex-col items-center justify-center gap-0.5 text-[11px] cursor-pointer ${
              mobileTab === "routines" && !settingsView
                ? "text-primary font-medium"
                : "text-muted-foreground"
            }`}
          >
            {activeTeam ? (
              <>
                <FolderOpen className="h-4 w-4" />
                <span>Files</span>
              </>
            ) : (
              <>
                <Clock className="h-4 w-4" />
                <span>Routines</span>
              </>
            )}
          </button>

          <button
            type="button"
            data-testid="mobile-tab-settings"
            onClick={() => {
              setMobileTab("settings");
              if (!settingsView) {
                void navigate({ to: "/settings/system" });
              }
            }}
            className={`flex flex-col items-center justify-center gap-0.5 text-[11px] cursor-pointer ${
              mobileTab === "settings" || Boolean(settingsView)
                ? "text-primary font-medium"
                : "text-muted-foreground"
            }`}
          >
            <Settings className="h-4 w-4" />
            <span>Settings</span>
          </button>
        </nav>
      </div>

      {/* Mobile Navigation Drawer (Base UI Dialog) */}
      <Drawer open={drawerOpen} onOpenChange={setDrawerOpen}>
        <DrawerContent side="left">
          <DrawerTitle className="sr-only">Workspace Navigation</DrawerTitle>
          {sidebarContent(true)}
        </DrawerContent>
      </Drawer>

      {/* Bot Create / Edit Modal */}
      <BotFormDialog
        open={botDialogOpen}
        onOpenChange={setBotDialogOpen}
        editingBot={editingBot}
        emulatorMode={emulatorMode}
        isOwner={isOwner}
        onDeleteBot={requestDeleteBot}
        onOpenSystemSettings={openSystemSettings}
        onSaved={(saved) => {
          void navigate({ to: "/bots/$botId", params: { botId: saved.id } });
          setMobileTab("chat");
        }}
      />

      {/* Team Create / Edit Modal */}
      <TeamFormDialog
        open={teamDialogOpen}
        onOpenChange={setTeamDialogOpen}
        bots={bots}
        editingTeam={editingTeam}
        onDeleteTeam={requestDeleteTeam}
        onSaved={(saved) => {
          void navigate({ to: "/teams/$teamId", params: { teamId: saved.id } });
          setMobileTab("chat");
        }}
      />

      {/* Confirm Delete Team Modal */}
      <Dialog
        open={Boolean(confirmDeleteTeam)}
        onOpenChange={(nextOpen) => {
          if (!nextOpen && !deletingTeamId) {
            setConfirmDeleteTeam(null);
            setDeleteTeamError(null);
          }
        }}
      >
        <DialogContent className="max-w-md" data-testid="delete-team-dialog">
          <DialogHeader>
            <DialogTitle>Delete team &ldquo;{confirmDeleteTeam?.name}&rdquo;?</DialogTitle>
            <DialogDescription>
              This permanently deletes the team, all of its shared threads and messages, and the
              team&apos;s shared file workspace. Member bots themselves are not deleted.
            </DialogDescription>
          </DialogHeader>
          {deleteTeamError ? (
            <p className="text-xs text-destructive mb-3" role="alert">
              {deleteTeamError}
            </p>
          ) : null}
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={Boolean(deletingTeamId)}
              onClick={() => {
                setConfirmDeleteTeam(null);
                setDeleteTeamError(null);
              }}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={Boolean(deletingTeamId)}
              data-testid="confirm-delete-team-btn"
              onClick={() => void handleConfirmDeleteTeam()}
            >
              {deletingTeamId ? "Deleting..." : "Delete Team"}
            </Button>
          </div>
        </DialogContent>
      </Dialog>

      {/* Confirm Delete Bot Modal */}
      <Dialog
        open={Boolean(confirmDeleteBot)}
        onOpenChange={(nextOpen) => {
          if (!nextOpen && !deletingBotId) {
            setConfirmDeleteBot(null);
            setDeleteBotError(null);
          }
        }}
      >
        <DialogContent className="max-w-md" data-testid="delete-bot-dialog">
          <DialogHeader>
            <DialogTitle>Delete bot &ldquo;{confirmDeleteBot?.name}&rdquo;?</DialogTitle>
            <DialogDescription>
              This permanently deletes the bot, all of its threads and messages, OptMem memory,
              routines, and any associated Computer sandbox. This action cannot be undone.
            </DialogDescription>
          </DialogHeader>
          {deleteBotError ? (
            <p className="text-xs text-destructive mb-3" role="alert">
              {deleteBotError}
            </p>
          ) : null}
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={Boolean(deletingBotId)}
              onClick={() => {
                setConfirmDeleteBot(null);
                setDeleteBotError(null);
              }}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={Boolean(deletingBotId)}
              data-testid="confirm-delete-bot-btn"
              onClick={() => void handleConfirmDeleteBot()}
            >
              {deletingBotId ? "Deleting..." : "Delete Bot"}
            </Button>
          </div>
        </DialogContent>
      </Dialog>

      {/* Confirm Delete Thread Modal */}
      <Dialog
        open={Boolean(confirmDeleteThread)}
        onOpenChange={(nextOpen) => {
          if (!nextOpen && !deletingThreadId) {
            setConfirmDeleteThread(null);
            setDeleteThreadError(null);
          }
        }}
      >
        <DialogContent className="max-w-md" data-testid="delete-thread-dialog">
          <DialogHeader>
            <DialogTitle>
              Delete thread &ldquo;{confirmDeleteThread?.title || "Untitled Thread"}&rdquo;?
            </DialogTitle>
            <DialogDescription>
              This permanently deletes this thread and all of its messages. This action cannot be
              undone.
            </DialogDescription>
          </DialogHeader>
          {deleteThreadError ? (
            <p className="text-xs text-destructive mb-3" role="alert">
              {deleteThreadError}
            </p>
          ) : null}
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={Boolean(deletingThreadId)}
              onClick={() => {
                setConfirmDeleteThread(null);
                setDeleteThreadError(null);
              }}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={Boolean(deletingThreadId)}
              data-testid="confirm-delete-thread-btn"
              onClick={() => void handleConfirmDeleteThread()}
            >
              {deletingThreadId ? "Deleting..." : "Delete Thread"}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}
