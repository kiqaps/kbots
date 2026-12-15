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
import { useAuthStatus } from "@/hooks/useAuth";
import { LoginPage, SetupPage } from "@/pages/AuthPages";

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
      <div className="min-h-dvh flex items-center justify-center bg-background text-muted-foreground text-sm">
        Loading kbots...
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

function IntegrationsRouteComponent() {
  const { data: auth } = useAuthStatus();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} settingsView="integrations" />;
}

function SystemSettingsRouteComponent() {
  const { data: auth } = useAuthStatus();
  if (!auth?.authenticated || auth.needs_llm_setup) return null;
  return <WorkspaceShell auth={auth} settingsView="system" />;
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

const integrationsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/settings/integrations",
  component: IntegrationsRouteComponent,
});

const systemSettingsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/settings/system",
  component: SystemSettingsRouteComponent,
});

const routeTree = rootRoute.addChildren([
  indexRoute,
  setupRoute,
  loginRoute,
  botRoute,
  integrationsRoute,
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
