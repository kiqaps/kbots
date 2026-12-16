const MAX_HANDLE_LEN = 48;

export type MentionKind = "self" | "user" | "bot" | "all" | "unknown";

export interface MentionMeta {
  kind: MentionKind;
  handle: string;
  label?: string;
}

export type MentionSegment =
  | { type: "text"; value: string }
  | { type: "mention"; raw: string; handle: string };

function isAsciiAlnum(code: number): boolean {
  return (
    (code >= 48 && code <= 57) || // 0-9
    (code >= 65 && code <= 90) || // A-Z
    (code >= 97 && code <= 122) // a-z
  );
}

function isIdentChar(code: number): boolean {
  return isAsciiAlnum(code) || code === 95 /* _ */ || code === 45 /* - */;
}

/**
 * Splits plain text into alternating plain text and `@handle` mention segments.
 * Mirrors backend mention rules (`crates/kbots-server/src/mentions.rs`) while
 * avoiding false positives on email addresses (`user@example.com`), scoped
 * packages (`@scope/pkg`), domain-like tokens (`@example.com`), and optionally
 * inline/fenced backtick code spans.
 */
export function splitTextWithMentions(
  text: string,
  options?: { ignoreBackticks?: boolean },
): MentionSegment[] {
  if (!text.includes("@")) {
    return text ? [{ type: "text", value: text }] : [];
  }

  const ignoreBackticks = options?.ignoreBackticks ?? false;
  const segments: MentionSegment[] = [];
  let lastIndex = 0;
  let i = 0;

  while (i < text.length) {
    if (ignoreBackticks && text.charCodeAt(i) === 96 /* ` */) {
      const tickStart = i;
      while (i < text.length && text.charCodeAt(i) === 96) {
        i += 1;
      }
      const tickLen = i - tickStart;
      const closeFence = "`".repeat(tickLen);
      let searchFrom = i;
      let closeIdx = -1;
      while (searchFrom < text.length) {
        const candidate = text.indexOf(closeFence, searchFrom);
        if (candidate === -1) break;
        // Require exact backtick run length
        const beforeOk = candidate === 0 || text.charCodeAt(candidate - 1) !== 96;
        const afterEnd = candidate + tickLen;
        const afterOk = afterEnd >= text.length || text.charCodeAt(afterEnd) !== 96;
        if (beforeOk && afterOk) {
          closeIdx = afterEnd;
          break;
        }
        searchFrom = candidate + 1;
      }
      if (closeIdx !== -1) {
        i = closeIdx;
      }
      continue;
    }

    if (text.charCodeAt(i) === 64 /* @ */) {
      const precededByIdent = i > 0 && isIdentChar(text.charCodeAt(i - 1));
      if (!precededByIdent && i + 1 < text.length && isAsciiAlnum(text.charCodeAt(i + 1))) {
        const start = i + 1;
        let end = start;
        while (
          end < text.length &&
          end - start < MAX_HANDLE_LEN &&
          isIdentChar(text.charCodeAt(end))
        ) {
          end += 1;
        }

        // Trim trailing punctuation-like separators (`-` / `_`)
        let trimmedEnd = end;
        while (
          trimmedEnd > start &&
          (text.charCodeAt(trimmedEnd - 1) === 45 || text.charCodeAt(trimmedEnd - 1) === 95)
        ) {
          trimmedEnd -= 1;
        }

        // Skip scoped packages (`@scope/pkg`) or domain-like tokens (`@example.com`)
        const nextChar = trimmedEnd < text.length ? text.charCodeAt(trimmedEnd) : -1;
        const afterNext = trimmedEnd + 1 < text.length ? text.charCodeAt(trimmedEnd + 1) : -1;
        const looksLikeScopedOrDomain =
          (nextChar === 47 /* / */ || nextChar === 46 /* . */) && isAsciiAlnum(afterNext);

        if (trimmedEnd > start && !looksLikeScopedOrDomain) {
          if (i > lastIndex) {
            segments.push({ type: "text", value: text.slice(lastIndex, i) });
          }
          const raw = text.slice(i, trimmedEnd);
          const handle = text.slice(start, trimmedEnd).toLowerCase();
          segments.push({ type: "mention", raw, handle });
          lastIndex = trimmedEnd;
          i = trimmedEnd;
          continue;
        }
      }
    }
    i += 1;
  }

  if (lastIndex < text.length) {
    segments.push({ type: "text", value: text.slice(lastIndex) });
  }

  return segments;
}

interface HastNode {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
}

const SKIP_HAST_TAGS = new Set(["code", "pre", "a", "script", "style", "kbd", "samp"]);

function transformHastNode(node: HastNode): void {
  if (!node.children || node.children.length === 0) return;
  if (node.type === "element" && node.tagName && SKIP_HAST_TAGS.has(node.tagName)) {
    return;
  }

  const nextChildren: HastNode[] = [];
  let changed = false;

  for (const child of node.children) {
    if (child.type === "text" && typeof child.value === "string" && child.value.includes("@")) {
      const segments = splitTextWithMentions(child.value);
      if (segments.some((s) => s.type === "mention")) {
        changed = true;
        for (const seg of segments) {
          if (seg.type === "mention") {
            nextChildren.push({
              type: "element",
              tagName: "span",
              properties: {
                dataMention: seg.handle,
                dataMentionRaw: seg.raw,
              },
              children: [{ type: "text", value: seg.raw }],
            });
          } else {
            nextChildren.push({ type: "text", value: seg.value });
          }
        }
        continue;
      }
    } else if (child.children) {
      transformHastNode(child);
    }
    nextChildren.push(child);
  }

  if (changed) {
    node.children = nextChildren;
  }
}

/**
 * Lightweight rehype plugin that wraps `@handle` mentions in Markdown HAST text nodes
 * while skipping code spans, fenced code blocks, and links.
 */
export function rehypeChatMentions() {
  return (tree: HastNode) => {
    transformHastNode(tree);
  };
}
