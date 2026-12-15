import { useCallback, useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { ArrowRight, Bell, BellRing, Check, X } from "lucide-react";
import { api, type NotificationRow } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";

const BROWSER_NOTIF_PREF_KEY = "kbots_browser_notifications_enabled";

function getNotificationLink(n: NotificationRow): { to: string; params?: Record<string, string> } | null {
  if (n.team_id && n.thread_id) {
    return {
      to: "/teams/$teamId/threads/$threadId",
      params: { teamId: n.team_id, threadId: n.thread_id },
    };
  }
  if (n.bot_id && n.thread_id) {
    return {
      to: "/bots/$botId/threads/$threadId",
      params: { botId: n.bot_id, threadId: n.thread_id },
    };
  }
  if (n.team_id) {
    return { to: "/teams/$teamId", params: { teamId: n.team_id } };
  }
  if (n.bot_id) {
    return { to: "/bots/$botId", params: { botId: n.bot_id } };
  }
  return null;
}

export function NotificationsPopover() {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const [toasts, setToasts] = useState<NotificationRow[]>([]);
  const [browserEnabled, setBrowserEnabled] = useState<boolean>(() => {
    if (typeof window === "undefined" || !("Notification" in window)) return false;
    return (
      window.localStorage.getItem(BROWSER_NOTIF_PREF_KEY) === "1" &&
      Notification.permission === "granted"
    );
  });
  const browserEnabledRef = useRef(browserEnabled);
  browserEnabledRef.current = browserEnabled;

  const query = useQuery({
    queryKey: ["notifications"],
    queryFn: async () => (await api.GET("/api/notifications")).data ?? [],
  });

  const markRead = useCallback(
    async (id: string) => {
      await api.POST("/api/notifications/{id}/read", { params: { path: { id } } });
      await qc.invalidateQueries({ queryKey: ["notifications"] });
    },
    [qc],
  );

  const openNotificationTarget = useCallback(
    (n: NotificationRow) => {
      const link = getNotificationLink(n);
      if (!n.read_at) {
        void markRead(n.id);
      }
      setToasts((prev) => prev.filter((item) => item.id !== n.id));
      setOpen(false);
      if (link) {
        void navigate(link as Parameters<typeof navigate>[0]);
      }
    },
    [markRead, navigate],
  );

  useEffect(() => {
    const es = new EventSource("/api/events");
    const onNotif = (ev: MessageEvent<string>) => {
      void qc.invalidateQueries({ queryKey: ["notifications"] });
      let parsed: NotificationRow | null = null;
      try {
        parsed = JSON.parse(ev.data) as NotificationRow;
      } catch {
        parsed = null;
      }
      if (!parsed) return;

      // Show clickable in-app toast
      const item = parsed;
      setToasts((prev) => [item, ...prev.filter((t) => t.id !== item.id)].slice(0, 3));
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== item.id));
      }, 8000);

      // Fire native browser notification if enabled and tab is backgrounded
      if (
        browserEnabledRef.current &&
        typeof window !== "undefined" &&
        "Notification" in window &&
        Notification.permission === "granted" &&
        document.visibilityState !== "visible"
      ) {
        try {
          const nativeNotif = new Notification(item.title, {
            body: item.body,
            tag: item.id,
          });
          nativeNotif.onclick = () => {
            window.focus();
            openNotificationTarget(item);
            nativeNotif.close();
          };
        } catch {
          // Ignore browser notification errors in restricted environments
        }
      }
    };
    es.addEventListener("notification", onNotif);
    return () => {
      es.removeEventListener("notification", onNotif);
      es.close();
    };
  }, [qc, openNotificationTarget]);

  async function toggleBrowserNotifications() {
    if (typeof window === "undefined" || !("Notification" in window)) return;
    if (browserEnabled) {
      window.localStorage.setItem(BROWSER_NOTIF_PREF_KEY, "0");
      setBrowserEnabled(false);
      return;
    }
    const perm =
      Notification.permission === "granted"
        ? "granted"
        : await Notification.requestPermission();
    if (perm === "granted") {
      window.localStorage.setItem(BROWSER_NOTIF_PREF_KEY, "1");
      setBrowserEnabled(true);
    }
  }

  const items: NotificationRow[] = query.data ?? [];
  const unreadCount = items.filter((n) => !n.read_at).length;
  const supportsBrowserNotif = typeof window !== "undefined" && "Notification" in window;

  return (
    <>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogTrigger
          render={
            <Button
              variant="ghost"
              size="icon"
              className="relative"
              aria-label="Notifications"
              data-testid="notifications-trigger"
            >
              <Bell className="h-4 w-4" />
              {unreadCount > 0 ? (
                <span className="absolute -right-0.5 -top-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-destructive px-1 text-[10px] font-bold text-destructive-foreground">
                  {unreadCount}
                </span>
              ) : null}
            </Button>
          }
        />
        <DialogContent>
          <DialogHeader>
            <div className="flex items-center justify-between gap-2 pr-6">
              <div>
                <DialogTitle>Notifications</DialogTitle>
                <DialogDescription>
                  Mentions and alerts from bots and teams
                </DialogDescription>
              </div>
              {supportsBrowserNotif ? (
                <Button
                  type="button"
                  size="sm"
                  variant={browserEnabled ? "secondary" : "outline"}
                  className="h-7 text-xs shrink-0"
                  onClick={() => void toggleBrowserNotifications()}
                  data-testid="toggle-browser-notifications-btn"
                >
                  <BellRing className="h-3.5 w-3.5 mr-1" />
                  {browserEnabled ? "Browser Alerts On" : "Enable Browser Alerts"}
                </Button>
              ) : null}
            </div>
          </DialogHeader>
          <div className="space-y-2 max-h-96 overflow-y-auto" data-testid="notifications-list">
            {items.length === 0 ? (
              <p className="text-sm text-muted-foreground py-4 text-center">No notifications yet.</p>
            ) : (
              items.map((n) => {
                const link = getNotificationLink(n);
                return (
                  <div
                    key={n.id}
                    className={`rounded-lg border p-3 flex items-start justify-between gap-2 transition-colors ${
                      n.read_at ? "opacity-75" : "bg-accent/25 border-primary/20"
                    }`}
                    data-testid={`notification-item-${n.id}`}
                  >
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex items-center gap-2 flex-wrap">
                        <span className="text-sm font-medium">{n.title}</span>
                        <Badge
                          variant={
                            n.level === "error"
                              ? "destructive"
                              : n.level === "warning"
                                ? "warning"
                                : "secondary"
                          }
                        >
                          {n.level}
                        </Badge>
                      </div>
                      {n.body ? (
                        <p className="text-xs text-muted-foreground break-words">{n.body}</p>
                      ) : null}
                      {link ? (
                        <button
                          type="button"
                          onClick={() => openNotificationTarget(n)}
                          className="inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline pt-0.5 cursor-pointer"
                          data-testid={`notification-open-thread-${n.id}`}
                        >
                          Open thread
                          <ArrowRight className="h-3 w-3" />
                        </button>
                      ) : null}
                    </div>
                    {!n.read_at ? (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => void markRead(n.id)}
                        aria-label="Mark read"
                      >
                        <Check className="h-3.5 w-3.5" />
                      </Button>
                    ) : (
                      <Badge variant="outline">Read</Badge>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </DialogContent>
      </Dialog>

      {/* Live Clickable In-App Toast Stack */}
      {toasts.length > 0 ? (
        <div
          className="fixed bottom-16 lg:bottom-4 right-4 z-50 flex flex-col gap-2 w-80 max-w-[calc(100vw-2rem)]"
          data-testid="notification-toast-stack"
        >
          {toasts.map((t) => {
            const link = getNotificationLink(t);
            return (
              <div
                key={t.id}
                className="rounded-lg border bg-card text-card-foreground shadow-lg p-3 flex items-start gap-2.5 animate-in fade-in slide-in-from-bottom-2"
                data-testid={`notification-toast-${t.id}`}
              >
                <BellRing className="h-4 w-4 text-primary shrink-0 mt-0.5" />
                <div className="min-w-0 flex-1 space-y-1">
                  <p className="text-xs font-semibold leading-snug">{t.title}</p>
                  {t.body ? (
                    <p className="text-[11px] text-muted-foreground line-clamp-2 break-words">
                      {t.body}
                    </p>
                  ) : null}
                  {link ? (
                    <button
                      type="button"
                      onClick={() => openNotificationTarget(t)}
                      className="inline-flex items-center gap-1 text-[11px] font-medium text-primary hover:underline cursor-pointer"
                    >
                      Open thread
                      <ArrowRight className="h-3 w-3" />
                    </button>
                  ) : null}
                </div>
                <button
                  type="button"
                  aria-label="Dismiss notification"
                  onClick={() => setToasts((prev) => prev.filter((x) => x.id !== t.id))}
                  className="text-muted-foreground hover:text-foreground cursor-pointer p-0.5"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </div>
            );
          })}
        </div>
      ) : null}
    </>
  );
}
