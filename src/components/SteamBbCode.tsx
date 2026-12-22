import { Fragment, useMemo, useState, type ReactNode } from "react";

interface SteamBbCodeProps {
  text: string;
  onImageClick?: (url: string) => void;
}

function isSafeHttpUrl(raw: string, httpsOnly = false): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (httpsOnly) {
      return parsed.protocol === "https:" ? parsed.toString() : null;
    }
    return parsed.protocol === "http:" || parsed.protocol === "https:"
      ? parsed.toString()
      : null;
  } catch {
    return null;
  }
}

function SpoilerSpan({ children }: { children: ReactNode }) {
  const [revealed, setRevealed] = useState(false);
  return (
    <button
      type="button"
      onClick={() => setRevealed((v) => !v)}
      className="mx-0.5 inline rounded px-1.5 py-0.5 text-left transition-colors"
      style={{
        backgroundColor: revealed ? "var(--bg-surface-hover)" : "var(--text-primary)",
        color: revealed ? "var(--text-primary)" : "var(--text-primary)",
      }}
      title={revealed ? "点击隐藏剧透内容" : "点击显示剧透内容"}
    >
      <span className={revealed ? "" : "opacity-0 select-none"}>{children}</span>
    </button>
  );
}

function findMatchingClose(
  input: string,
  tagName: string,
  startIndex: number
): { closeStart: number; closeEnd: number } | null {
  const openRe = new RegExp(`\\[${tagName}(?:=[^\\]]*)?\\]`, "gi");
  const closeRe = new RegExp(`\\[\\/${tagName}\\]`, "gi");
  let depth = 1;
  let cursor = startIndex;

  while (cursor < input.length) {
    openRe.lastIndex = cursor;
    closeRe.lastIndex = cursor;
    const nextOpen = openRe.exec(input);
    const nextClose = closeRe.exec(input);
    if (!nextClose) return null;

    if (nextOpen && nextOpen.index < nextClose.index) {
      depth += 1;
      cursor = nextOpen.index + nextOpen[0].length;
    } else {
      depth -= 1;
      if (depth === 0) {
        return {
          closeStart: nextClose.index,
          closeEnd: nextClose.index + nextClose[0].length,
        };
      }
      cursor = nextClose.index + nextClose[0].length;
    }
  }
  return null;
}

function renderListItems(
  content: string,
  ordered: boolean,
  keyPrefix: string,
  onImageClick?: (url: string) => void
): ReactNode {
  const rawParts = content.split(/\[\*\]/g);
  const items = rawParts
    .map((part) => part.replace(/^\s+|\s+$/g, ""))
    .filter((part) => part.length > 0);

  if (items.length === 0) {
    return parseBbCode(content, `${keyPrefix}-flat`, onImageClick);
  }

  const Tag = ordered ? "ol" : "ul";
  return (
    <Tag
      key={keyPrefix}
      className={`my-2 space-y-1 pl-5 ${ordered ? "list-decimal" : "list-disc"}`}
    >
      {items.map((item, idx) => (
        <li key={`${keyPrefix}-li-${idx}`} className="leading-relaxed">
          {parseBbCode(item, `${keyPrefix}-li-${idx}`, onImageClick)}
        </li>
      ))}
    </Tag>
  );
}

function parsePlainLines(text: string, keyPrefix: string): ReactNode[] {
  const lines = text.split(/\r?\n/);
  const nodes: ReactNode[] = [];
  lines.forEach((line, idx) => {
    if (idx > 0) nodes.push(<br key={`${keyPrefix}-br-${idx}`} />);
    if (line.length > 0) nodes.push(line);
  });
  return nodes;
}

function parseBbCode(
  input: string,
  keyPrefix: string,
  onImageClick?: (url: string) => void
): ReactNode[] {
  const out: ReactNode[] = [];
  let cursor = 0;
  let seq = 0;
  const tagRe = /\[(\/)?([a-zA-Z0-9*]+)(?:=([^\]]*))?\]/g;

  while (cursor < input.length) {
    tagRe.lastIndex = cursor;
    const match = tagRe.exec(input);
    if (!match) {
      out.push(...parsePlainLines(input.slice(cursor), `${keyPrefix}-t-${seq++}`));
      break;
    }

    if (match.index > cursor) {
      out.push(
        ...parsePlainLines(input.slice(cursor, match.index), `${keyPrefix}-t-${seq++}`)
      );
    }

    const fullTag = match[0];
    const isClosing = Boolean(match[1]);
    const tag = match[2].toLowerCase();
    const attr = match[3] ?? "";
    const afterOpen = match.index + fullTag.length;
    const nodeKey = `${keyPrefix}-n-${seq++}`;

    if (isClosing) {
      cursor = afterOpen;
      continue;
    }

    if (tag === "hr") {
      out.push(
        <hr
          key={nodeKey}
          className="my-2.5 border-0 border-t"
          style={{ borderColor: "var(--border-subtle)" }}
        />
      );
      cursor = afterOpen;
      continue;
    }

    if (tag === "*") {
      cursor = afterOpen;
      continue;
    }

    // Raw / unparsed body tags
    if (tag === "noparse" || tag === "code") {
      const closeRe = new RegExp(`\\[\\/${tag}\\]`, "i");
      const rest = input.slice(afterOpen);
      const closeMatch = closeRe.exec(rest);
      if (!closeMatch) {
        out.push(fullTag);
        cursor = afterOpen;
        continue;
      }
      const rawBody = rest.slice(0, closeMatch.index);
      if (tag === "code") {
        out.push(
          <pre
            key={nodeKey}
            className="code-block my-2 overflow-x-auto rounded-lg p-2.5 text-[11.5px] leading-relaxed whitespace-pre-wrap"
          >
            {rawBody}
          </pre>
        );
      } else {
        out.push(<Fragment key={nodeKey}>{rawBody}</Fragment>);
      }
      cursor = afterOpen + closeMatch.index + closeMatch[0].length;
      continue;
    }

    const matchedClose = findMatchingClose(input, tag, afterOpen);
    if (!matchedClose) {
      out.push(fullTag);
      cursor = afterOpen;
      continue;
    }

    const inner = input.slice(afterOpen, matchedClose.closeStart);
    cursor = matchedClose.closeEnd;

    switch (tag) {
      case "b":
        out.push(
          <strong key={nodeKey} className="font-semibold" style={{ color: "var(--text-primary)" }}>
            {parseBbCode(inner, nodeKey, onImageClick)}
          </strong>
        );
        break;
      case "i":
        out.push(<em key={nodeKey}>{parseBbCode(inner, nodeKey, onImageClick)}</em>);
        break;
      case "u":
        out.push(
          <span key={nodeKey} className="underline underline-offset-2">
            {parseBbCode(inner, nodeKey, onImageClick)}
          </span>
        );
        break;
      case "s":
      case "strike":
        out.push(
          <del key={nodeKey} className="opacity-80">
            {parseBbCode(inner, nodeKey, onImageClick)}
          </del>
        );
        break;
      case "h1":
        out.push(
          <h3
            key={nodeKey}
            className="mt-3 mb-1.5 text-[15px] font-semibold"
            style={{ color: "var(--text-primary)" }}
          >
            {parseBbCode(inner.trim(), nodeKey, onImageClick)}
          </h3>
        );
        break;
      case "h2":
        out.push(
          <h4
            key={nodeKey}
            className="mt-2.5 mb-1 text-[14px] font-semibold"
            style={{ color: "var(--text-primary)" }}
          >
            {parseBbCode(inner.trim(), nodeKey, onImageClick)}
          </h4>
        );
        break;
      case "h3":
        out.push(
          <h5
            key={nodeKey}
            className="mt-2 mb-1 text-[13px] font-semibold"
            style={{ color: "var(--text-primary)" }}
          >
            {parseBbCode(inner.trim(), nodeKey, onImageClick)}
          </h5>
        );
        break;
      case "list":
        out.push(renderListItems(inner, false, nodeKey, onImageClick));
        break;
      case "olist":
        out.push(renderListItems(inner, true, nodeKey, onImageClick));
        break;
      case "quote":
        out.push(
          <blockquote
            key={nodeKey}
            className="my-2 rounded-r-lg border-l-2 py-1.5 pr-2 pl-3 text-[12px]"
            style={{
              borderColor: "var(--accent-primary)",
              backgroundColor: "var(--bg-surface-hover)",
              color: "var(--text-secondary)",
            }}
          >
            {attr.trim() && (
              <div className="mb-1 text-[11px] font-medium" style={{ color: "var(--text-muted)" }}>
                {attr.trim()}
              </div>
            )}
            {parseBbCode(inner.trim(), nodeKey, onImageClick)}
          </blockquote>
        );
        break;
      case "spoiler":
        out.push(
          <SpoilerSpan key={nodeKey}>{parseBbCode(inner, nodeKey, onImageClick)}</SpoilerSpan>
        );
        break;
      case "url": {
        const candidate = attr.trim() || inner.trim();
        const safeUrl = isSafeHttpUrl(candidate, false);
        if (safeUrl) {
          out.push(
            <a
              key={nodeKey}
              href={safeUrl}
              target="_blank"
              rel="noopener noreferrer"
              className="underline decoration-dotted underline-offset-2 transition-opacity hover:opacity-80"
              style={{ color: "var(--accent-primary)" }}
            >
              {attr.trim() ? parseBbCode(inner, nodeKey, onImageClick) : safeUrl}
            </a>
          );
        } else {
          out.push(<Fragment key={nodeKey}>{parseBbCode(inner, nodeKey, onImageClick)}</Fragment>);
        }
        break;
      }
      case "img": {
        const safeImg = isSafeHttpUrl(inner, true);
        if (safeImg) {
          if (onImageClick) {
            out.push(
              <button
                key={nodeKey}
                type="button"
                onClick={() => onImageClick(safeImg)}
                className="my-2 block max-w-full cursor-zoom-in overflow-hidden rounded-lg border text-left transition-all hover:border-[var(--accent-primary)] hover:shadow-md focus:outline-none focus:ring-2 focus:ring-[var(--accent-primary)]"
                style={{ borderColor: "var(--border-subtle)" }}
                title="点击放大查看图片"
              >
                <img
                  src={safeImg}
                  alt=""
                  loading="lazy"
                  referrerPolicy="no-referrer"
                  className="block max-h-72 max-w-full object-contain"
                />
              </button>
            );
          } else {
            out.push(
              <img
                key={nodeKey}
                src={safeImg}
                alt=""
                loading="lazy"
                referrerPolicy="no-referrer"
                className="my-2 max-h-72 max-w-full rounded-lg border object-contain"
                style={{ borderColor: "var(--border-subtle)" }}
              />
            );
          }
        }
        break;
      }
      default:
        // Strip unknown container tags cleanly while preserving inner readable text
        out.push(<Fragment key={nodeKey}>{parseBbCode(inner, nodeKey, onImageClick)}</Fragment>);
        break;
    }
  }

  return out;
}

export function SteamBbCode({ text, onImageClick }: SteamBbCodeProps) {
  const rendered = useMemo(() => parseBbCode(text, "bb", onImageClick), [text, onImageClick]);
  return <div className="space-y-0.5 text-[12.5px] leading-relaxed break-words">{rendered}</div>;
}
