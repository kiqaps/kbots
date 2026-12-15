import { useEffect, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import {
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
  useLocation,
  useNavigate,
} from "@tanstack/react-router";
import { WorkspaceShell } from "@/components/AppShell";
import { BrandIcon } from "@/components/BrandIcon";
import { useAuthStatus } from "@/hooks/useAuth";
import { LoginPage, SetupPage } from "@/pages/AuthPages";
import { isSystemSettingsTab, type SystemSettingsTab } from "@/pages/SystemSettingsPage";

function RootLayout() {
  const location = useLocation();
  const navigate = useNavigate();
  const authQuery = useAuthStatus();
  const auth = authQuery.data;

  useEffect(() => {
    if (!auth) return;
    const p = location.pathname;
    if (auth.needs_setup && p !== "/setup") {
      void navigate({ to: "/setup", replace: true });
    } else if (!auth.needs_setup && !auth.authenticated && p !== "/login") {
      void navigate({ to: "/login", replace: true });
    } else if (auth.authenticated && auth.needs_llm_setup && p !== "/setup") {
      void navigate({ to: "/setup", replace: true });
    } else if (auth.authenticated && !auth.needs_llm_setup && p === "/login") {
      void navigate({ to: "/", replace: true });
    }
  }, [auth, location.pathname, navigate]);

  if (authQuery.isLoading) {
    return (
      <div className="min-h-dvh flex flex-col items-center justify-center gap-3 bg-background text-muted-foreground text-sm">
        <BrandIcon className="h-10 w-10" />
        <span>Loading kbots...</span>
      </div>
    );
  }

  if (authQuery.isError || !auth) {
    return (
      <div className="min-h-dvh flex items-center justify-center bg-background text-destructive text-sm p-4">
        Failed to connect to kbots API. Please check that the server is running.
      </div>
    );
  }

  return <Outlet />;
}

function SetupRouteComponent() {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const { data: auth } = useAuthStatus();
  const [holdRedirect, setHoldRedirect] = useState(false);

  useEffect(() => {
    if (!auth) return;
    if (!auth.needs_setup && !auth.needs_llm_setup && auth.authenticated && !holdRedirect) {
      void navigate({ to: "/", replace: true });
    }
  }, [auth, holdRedirect, navigate]);

  if (!auth) return null;
  if (!auth.needs_setup && !auth.authenticated) return null;

  return (
    <SetupPage
      auth={auth}
      onHoldRedirectChange={setHoldRedirect}
      onComplete={async () => {
        setHoldRedirect(false);
        await qc.refetchQueries({ queryKey: ["auth", "status"] });
        void navigate({ to: "/", replace: true });
      }}
    />
  );
}

function LoginRouteComponent() {
  const qc = useQueryClient();
  const navigate = useNavigate();
  return (
    <LoginPage
      onComplete={async () => {
        await qc.refetchQueries({ queryKey: ["auth", "status"] });
        const status = qc.getQueryData<{ needs_llm_setup?: boolean }>(["auth", "status"]);
        void navigate({ to: status?.needs_llm_setup ? "/setup" : "/", replace: true });
      }}
    />
  );
}

function HomeRouteComponent() {
  const { data: auth } = useAuthStatus();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} />;
}

function BotRouteComponent() {
  const { data: auth } = useAuthStatus();
  const { botId } = botRoute.useParams();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} routeBotId={botId} />;
}

function BotThreadRouteComponent() {
  const { data: auth } = useAuthStatus();
  const { botId, threadId } = botThreadRoute.useParams();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} routeBotId={botId} routeThreadId={threadId} />;
}

function TeamRouteComponent() {
  const { data: auth } = useAuthStatus();
  const { teamId } = teamRoute.useParams();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} routeTeamId={teamId} />;
}

function TeamThreadRouteComponent() {
  const { data: auth } = useAuthStatus();
  const { teamId, threadId } = teamThreadRoute.useParams();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} routeTeamId={teamId} routeThreadId={threadId} />;
}

function IntegrationsRouteComponent() {
  const { data: auth } = useAuthStatus();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} settingsView="integrations" />;
}

function SkillsRouteComponent() {
  const { data: auth } = useAuthStatus();
  const { skill } = skillsRoute.useSearch();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} settingsView="skills" initialSkillId={skill} />;
}

function SystemSettingsRouteComponent() {
  const { data: auth } = useAuthStatus();
  const { tab } = systemSettingsRoute.useSearch();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} settingsView="system" systemSettingsTab={tab} />;
}

const rootRoute = createRootRoute({
  component: RootLayout,
});

const setupRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/setup",
  component: SetupRouteComponent,
});

const loginRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/login",
  component: LoginRouteComponent,
});

const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/",
  component: HomeRouteComponent,
});

const botRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/bots/$botId",
  component: BotRouteComponent,
});

const botThreadRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/bots/$botId/threads/$threadId",
  component: BotThreadRouteComponent,
});

const teamRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/teams/$teamId",
  component: TeamRouteComponent,
});

const teamThreadRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/teams/$teamId/threads/$threadId",
  component: TeamThreadRouteComponent,
});

const integrationsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/settings/integrations",
  component: IntegrationsRouteComponent,
});

const skillsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/settings/skills",
  validateSearch: (search: Record<string, unknown>): { skill?: string } => {
    const skill = typeof search.skill === "string" && search.skill.trim() ? search.skill : undefined;
    return skill ? { skill } : {};
  },
  component: SkillsRouteComponent,
});

const systemSettingsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/settings/system",
  validateSearch: (search: Record<string, unknown>): { tab?: SystemSettingsTab } => {
    const tab =
      typeof search.tab === "string" && isSystemSettingsTab(search.tab) ? search.tab : undefined;
    return tab ? { tab } : {};
  },
  component: SystemSettingsRouteComponent,
});

const routeTree = rootRoute.addChildren([
  indexRoute,
  setupRoute,
  loginRoute,
  botRoute,
  botThreadRoute,
  teamRoute,
  teamThreadRoute,
  integrationsRoute,
  skillsRoute,
  systemSettingsRoute,
]);

const router = createRouter({
  routeTree,
  defaultNotFoundComponent: HomeRouteComponent,
});

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}

export function App() {
  return <RouterProvider router={router} />;
}
