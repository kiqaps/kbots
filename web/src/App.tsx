import { useQuery } from "@tanstack/react-query";
import {
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { Bot, Cpu, ShieldCheck, Terminal } from "lucide-react";
import { api } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";

function HomePage() {
  const healthQuery = useQuery({
    queryKey: ["health"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/health");
      if (error || !data) {
        throw new Error("Failed to fetch /api/health");
      }
      return data;
    },
  });

  return (
    <div className="min-h-dvh bg-background text-foreground">
      <header className="border-b px-4 py-3 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2.5 min-w-0">
          <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-primary text-primary-foreground">
            <Bot className="h-4 w-4" />
          </div>
          <span className="font-semibold tracking-tight truncate">kbots</span>
          {healthQuery.data?.emulator_mode ? (
            <Badge variant="warning">Emulator Mode</Badge>
          ) : null}
        </div>
        <div className="flex items-center gap-2">
          <Badge variant={healthQuery.isSuccess ? "success" : "secondary"}>
            {healthQuery.isSuccess ? "API Online" : "Connecting..."}
          </Badge>
        </div>
      </header>

      <main className="mx-auto max-w-4xl p-4 sm:p-6 space-y-6">
        <Card>
          <CardHeader>
            <CardTitle>Self-Hosted Multi-Bot Workspace</CardTitle>
            <CardDescription>
              Rust/Tokio core + React 19 + shadcn v4 (@base-ui/react) + Tailwind CSS v4
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
              <div className="rounded-lg border p-3 space-y-1">
                <div className="flex items-center gap-2 text-xs text-muted-foreground">
                  <ShieldCheck className="h-3.5 w-3.5" />
                  <span>Status</span>
                </div>
                <p className="font-medium text-sm" data-testid="health-status">
                  {healthQuery.data?.status ?? "loading"}
                </p>
              </div>
              <div className="rounded-lg border p-3 space-y-1">
                <div className="flex items-center gap-2 text-xs text-muted-foreground">
                  <Terminal className="h-3.5 w-3.5" />
                  <span>ACP / MCP</span>
                </div>
                <p className="font-medium text-sm">
                  ACP v{healthQuery.data?.acp_protocol_version ?? 1} /{" "}
                  {healthQuery.data?.mcp_protocol_version ?? "2025-06-18"}
                </p>
              </div>
              <div className="rounded-lg border p-3 space-y-1">
                <div className="flex items-center gap-2 text-xs text-muted-foreground">
                  <Cpu className="h-3.5 w-3.5" />
                  <span>Version</span>
                </div>
                <p className="font-medium text-sm">
                  {healthQuery.data?.version ?? "0.1.0"}
                </p>
              </div>
            </div>

            <Tabs defaultValue="overview">
              <TabsList>
                <TabsTrigger value="overview">Overview</TabsTrigger>
                <TabsTrigger value="emulators">Emulators</TabsTrigger>
              </TabsList>
              <TabsContent value="overview">
                <p className="text-sm text-muted-foreground">
                  Workspace foundation initialized with OpenAPI TypeScript codegen and Base UI primitives.
                </p>
              </TabsContent>
              <TabsContent value="emulators">
                <p className="text-sm text-muted-foreground">
                  Local stateful emulators power offline verification across Desktop and Mobile viewports.
                </p>
              </TabsContent>
            </Tabs>

            <div className="flex flex-wrap items-center gap-2">
              <Dialog>
                <DialogTrigger
                  render={
                    <Button variant="outline" size="sm">
                      Test Base UI Dialog
                    </Button>
                  }
                />
                <DialogContent>
                  <DialogHeader>
                    <DialogTitle>kbots Workspace Ready</DialogTitle>
                    <DialogDescription>
                      Rendered with @base-ui/react Dialog and Tailwind CSS v4 tokens.
                    </DialogDescription>
                  </DialogHeader>
                  <Input placeholder="Bot name..." aria-label="Bot name" />
                </DialogContent>
              </Dialog>
            </div>
          </CardContent>
        </Card>
      </main>
    </div>
  );
}

const rootRoute = createRootRoute({
  component: () => <Outlet />,
});

const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/",
  component: HomePage,
});

const routeTree = rootRoute.addChildren([indexRoute]);
const router = createRouter({ routeTree });

export function App() {
  return <RouterProvider router={router} />;
}
