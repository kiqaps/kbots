import type { ImgHTMLAttributes } from "react";
import { cn } from "@/lib/utils";

export interface BrandIconProps
  extends Omit<ImgHTMLAttributes<HTMLImageElement>, "src" | "alt"> {
  alt?: string;
}

export function BrandIcon({ className, alt = "kbots", ...props }: BrandIconProps) {
  return (
    <img
      src="/icon.svg"
      alt={alt}
      draggable={false}
      className={cn("shrink-0 select-none object-contain drop-shadow-xs", className)}
      {...props}
    />
  );
}
