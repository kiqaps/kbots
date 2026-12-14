import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Bell, Check } from "lucide-react";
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

export function NotificationsPopover() {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);

  const query = useQuery({
    queryKey: ["notifications"],
    queryFn: async () => (await api.GET("/api/notifications")).data ?? [],
  });

  useEffect(() => {
    const es = new EventSource("/api/events");
    const onNotif = () => {
      void qc.invalidateQueries({ queryKey: ["notifications"] });
    };
    es.addEventListener("notification", onNotif);
    return () => {
      es.removeEventListener("notification", onNotif);
      es.close();
    };
  }, [qc]);

  const items: NotificationRow[] = query.data ?? [];
  const unreadCount = items.filter((n) => !n.read_at).length;

  async function markRead(id: string) {
    await api.POST("/api/notifications/{id}/read", { params: { path: { id } } });
    await qc.invalidateQueries({ queryKey: ["notifications"] });
  }

  return (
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
          <DialogTitle>Notifications</DialogTitle>
          <DialogDescription>Alerts sent by bots via internal kbots MCP</DialogDescription>
        </DialogHeader>
        <div className="space-y-2 max-h-80 overflow-y-auto">
          {items.length === 0 ? (
            <p className="text-sm text-muted-foreground py-4 text-center">No notifications yet.</p>
          ) : (
            items.map((n) => (
              <div
                key={n.id}
                className="rounded-lg border p-3 flex items-start justify-between gap-2"
              >
                <div className="min-w-0 space-y-1">
                  <div className="flex items-center gap-2">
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
                  <p className="text-xs text-muted-foreground break-words">{n.body}</p>
                </div>
                {!n.read_at ? (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => markRead(n.id)}
                    aria-label="Mark read"
                  >
                    <Check className="h-3.5 w-3.5" />
                  </Button>
                ) : (
                  <Badge variant="outline">Read</Badge>
                )}
              </div>
            ))
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
