import type { MentionKind, MentionMeta } from "@/lib/mentions";

function getMentionChipClasses(kind: MentionKind, onPrimaryBubble: boolean): string {
  const base =
    "inline-flex items-baseline rounded-full px-2 py-[1px] font-sans text-[0.88em] font-semibold leading-snug tracking-[-0.01em] whitespace-nowrap align-baseline ring-1 ring-inset no-underline";

  if (onPrimaryBubble) {
    switch (kind) {
      case "self":
      case "user":
        return `${base} bg-amber-200/25 text-primary-foreground ring-amber-200/50`;
      case "all":
        return `${base} bg-violet-200/25 text-primary-foreground ring-violet-200/50`;
      case "bot":
      case "unknown":
      default:
        return `${base} bg-primary-foreground/20 text-primary-foreground ring-primary-foreground/35`;
    }
  }

  switch (kind) {
    case "self":
      return `${base} bg-amber-500/15 text-amber-800 ring-amber-500/35 dark:bg-amber-400/15 dark:text-amber-300 dark:ring-amber-400/35`;
    case "user":
      return `${base} bg-emerald-500/12 text-emerald-700 ring-emerald-500/30 dark:bg-emerald-400/15 dark:text-emerald-300 dark:ring-emerald-400/30`;
    case "all":
      return `${base} bg-violet-500/12 text-violet-700 ring-violet-500/30 dark:bg-violet-400/15 dark:text-violet-300 dark:ring-violet-400/30`;
    case "bot":
      return `${base} bg-sky-500/12 text-sky-700 ring-sky-500/30 dark:bg-sky-400/15 dark:text-sky-300 dark:ring-sky-400/30`;
    case "unknown":
    default:
      return `${base} bg-primary/10 text-primary ring-primary/25 dark:bg-sky-400/10 dark:text-sky-200/90 dark:ring-sky-400/25`;
  }
}

function getMentionTooltip(meta: MentionMeta, displayHandle: string): string {
  switch (meta.kind) {
    case "all":
      return "All team bots (@all)";
    case "self":
      return `${meta.label ?? displayHandle} (@${meta.handle}) · You`;
    case "user":
      return `${meta.label ?? displayHandle} (@${meta.handle}) · Member`;
    case "bot":
      return `${meta.label ?? displayHandle} (@${meta.handle}) · Bot`;
    default:
      return `@${meta.handle}`;
  }
}

export function MentionChip({
  raw,
  meta,
  onPrimaryBubble = false,
}: {
  raw: string;
  meta: MentionMeta;
  onPrimaryBubble?: boolean;
}) {
  const displayHandle = raw.startsWith("@") ? raw.slice(1) : raw;

  return (
    <span
      className={getMentionChipClasses(meta.kind, onPrimaryBubble)}
      title={getMentionTooltip(meta, displayHandle)}
      data-testid="chat-mention"
      data-mention-handle={meta.handle}
      data-mention-kind={meta.kind}
    >
      <span className="opacity-70 font-normal">@</span>
      <span>{displayHandle}</span>
    </span>
  );
}
