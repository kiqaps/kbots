import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Bot, Check, Lock, ShieldCheck } from "lucide-react";
import { api, type AuthStatusResponse, extractErrorMessage } from "@/api/client";
import { OnboardingLlmStep } from "@/components/OnboardingLlmStep";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";

export function SetupPage({
  auth,
  onHoldRedirectChange,
  onComplete,
}: {
  auth: AuthStatusResponse;
  onHoldRedirectChange: (hold: boolean) => void;
  onComplete: () => Promise<void> | void;
}) {
  const qc = useQueryClient();
  const [workspaceName, setWorkspaceName] = useState("My Workspace");
  const [displayName, setDisplayName] = useState("Owner");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const isLlmStep = !auth.needs_setup && auth.authenticated;

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    setSubmitting(true);
    try {
      const { error: apiErr } = await api.POST("/api/auth/setup", {
        body: {
          workspace_name: workspaceName,
          display_name: displayName,
          email,
          password,
        },
      });
      if (apiErr) {
        setError(await extractErrorMessage(apiErr, "Setup failed"));
        return;
      }
      await qc.refetchQueries({ queryKey: ["auth", "status"] });
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className="min-h-dvh flex items-center justify-center p-4 bg-background">
      <Card className="w-full max-w-lg">
        <CardHeader className="space-y-3">
          <div className="flex items-center gap-2.5">
            <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-primary text-primary-foreground shrink-0">
              <Bot className="h-5 w-5" />
            </div>
            <div className="min-w-0">
              <CardTitle>
                {isLlmStep ? "Configure Your First LLM" : "Initialize kbots"}
              </CardTitle>
              <CardDescription>
                {isLlmStep
                  ? "Connect an OpenAI-compatible provider or OpenAI OAuth account before entering your workspace"
                  : "Create your default workspace and admin account"}
              </CardDescription>
            </div>
          </div>

          {/* Two-step onboarding progress indicator */}
          <div
            className="grid grid-cols-2 gap-2 pt-1"
            aria-label="Onboarding steps"
            data-testid="onboarding-steps"
          >
            <div
              className={`flex items-center gap-2 rounded-md border px-2.5 py-1.5 text-xs ${
                isLlmStep
                  ? "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                  : "border-primary bg-primary/10 text-foreground font-medium"
              }`}
            >
              <span
                className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-[10px] font-bold ${
                  isLlmStep
                    ? "bg-emerald-500 text-white"
                    : "bg-primary text-primary-foreground"
                }`}
              >
                {isLlmStep ? <Check className="h-2.5 w-2.5" /> : "1"}
              </span>
              <span className="truncate">Admin Account</span>
            </div>
            <div
              className={`flex items-center gap-2 rounded-md border px-2.5 py-1.5 text-xs ${
                isLlmStep
                  ? "border-primary bg-primary/10 text-foreground font-medium"
                  : "border-border bg-muted/30 text-muted-foreground"
              }`}
            >
              <span
                className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-[10px] font-bold ${
                  isLlmStep
                    ? "bg-primary text-primary-foreground"
                    : "bg-muted text-muted-foreground"
                }`}
              >
                2
              </span>
              <span className="truncate">First LLM</span>
            </div>
          </div>
        </CardHeader>
        <CardContent>
          {isLlmStep ? (
            <OnboardingLlmStep
              auth={auth}
              onHoldRedirectChange={onHoldRedirectChange}
              onComplete={onComplete}
            />
          ) : (
            <form onSubmit={handleSubmit} className="space-y-4" data-testid="setup-form">
              <div className="space-y-1.5">
                <label className="text-xs font-medium text-muted-foreground" htmlFor="setup-ws">
                  Workspace Name
                </label>
                <Input
                  id="setup-ws"
                  value={workspaceName}
                  onChange={(e) => setWorkspaceName(e.target.value)}
                  required
                />
              </div>
              <div className="space-y-1.5">
                <label className="text-xs font-medium text-muted-foreground" htmlFor="setup-name">
                  Display Name
                </label>
                <Input
                  id="setup-name"
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  required
                />
              </div>
              <div className="space-y-1.5">
                <label
                  className="text-xs font-medium text-muted-foreground"
                  htmlFor="setup-email"
                >
                  Owner Email
                </label>
                <Input
                  id="setup-email"
                  type="email"
                  placeholder="owner@example.com"
                  value={email}
                  onChange={(e) => setEmail(e.target.value)}
                  required
                />
              </div>
              <div className="space-y-1.5">
                <label className="text-xs font-medium text-muted-foreground" htmlFor="setup-pw">
                  Password (min 8 chars)
                </label>
                <Input
                  id="setup-pw"
                  type="password"
                  minLength={8}
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  required
                />
              </div>
              {error ? (
                <p className="text-xs text-destructive" role="alert">
                  {error}
                </p>
              ) : null}
              <Button type="submit" className="w-full" disabled={submitting}>
                <ShieldCheck className="h-4 w-4" />
                {submitting ? "Creating Owner..." : "Continue to LLM Setup"}
              </Button>
            </form>
          )}
        </CardContent>
      </Card>
    </div>
  );
}

export function LoginPage({ onComplete }: { onComplete: () => Promise<void> | void }) {
  const qc = useQueryClient();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    setSubmitting(true);
    try {
      const { error: apiErr } = await api.POST("/api/auth/login", {
        body: { email, password },
      });
      if (apiErr) {
        setError(await extractErrorMessage(apiErr, "Invalid credentials"));
        return;
      }
      await qc.invalidateQueries({ queryKey: ["auth", "status"] });
      await onComplete();
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className="min-h-dvh flex items-center justify-center p-4 bg-background">
      <Card className="w-full max-w-md">
        <CardHeader className="space-y-2">
          <div className="flex items-center gap-2.5">
            <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-primary text-primary-foreground">
              <Bot className="h-5 w-5" />
            </div>
            <div>
              <CardTitle>Sign in to kbots</CardTitle>
              <CardDescription>Self-hosted multi-bot AI workspace</CardDescription>
            </div>
          </div>
        </CardHeader>
        <CardContent>
          <form onSubmit={handleSubmit} className="space-y-4" data-testid="login-form">
            <div className="space-y-1.5">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="login-email">
                Email
              </label>
              <Input
                id="login-email"
                type="email"
                placeholder="you@example.com"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                required
              />
            </div>
            <div className="space-y-1.5">
              <label className="text-xs font-medium text-muted-foreground" htmlFor="login-pw">
                Password
              </label>
              <Input
                id="login-pw"
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                required
              />
            </div>
            {error ? (
              <p className="text-xs text-destructive" role="alert">
                {error}
              </p>
            ) : null}
            <Button type="submit" className="w-full" disabled={submitting}>
              <Lock className="h-4 w-4" />
              {submitting ? "Signing in..." : "Sign In"}
            </Button>
          </form>
        </CardContent>
      </Card>
    </div>
  );
}
