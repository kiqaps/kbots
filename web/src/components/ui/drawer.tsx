import * as React from "react";
import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import { X } from "lucide-react";
import { cn } from "@/lib/utils";

export const Drawer = BaseDialog.Root;
export const DrawerTrigger = BaseDialog.Trigger;
export const DrawerClose = BaseDialog.Close;

export interface DrawerContentProps
  extends React.ComponentPropsWithoutRef<typeof BaseDialog.Popup> {
  side?: "left" | "right";
}

export function DrawerContent({
  side = "left",
  className,
  children,
  ...props
}: DrawerContentProps) {
  return (
    <BaseDialog.Portal>
      <BaseDialog.Backdrop className="fixed inset-0 z-50 bg-slate-950/55 backdrop-blur-xs" />
      <BaseDialog.Popup
        className={cn(
          "fixed top-0 bottom-0 z-50 flex w-[85vw] max-w-80 flex-col border border-sidebar-border bg-sidebar text-sidebar-foreground p-4 shadow-xl focus:outline-none overflow-y-auto",
          side === "left" ? "left-0 border-r" : "right-0 border-l",
          className,
        )}
        {...props}
      >
        <div className="flex items-center justify-end pb-2">
          <BaseDialog.Close
            aria-label="Close drawer"
            className="rounded-md p-1.5 text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer"
          >
            <X className="h-4 w-4" />
          </BaseDialog.Close>
        </div>
        {children}
      </BaseDialog.Popup>
    </BaseDialog.Portal>
  );
}

export const DrawerTitle = BaseDialog.Title;
