import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { api, packagedDesktop } from "../../shared/api";
import { VirtualList } from "../virtual/VirtualList";
import styles from "./JsonEditor.module.scss";

const AUTO_FORMAT_MAX_BYTES = 512 * 1024;
const TOKENIZE_LINE_MAX_CHARS = 4096;
const INDENT = "  ";

// The desktop app owns the system clipboard through Tauri; a page opened in a
// browser only has the web clipboard.
const copyText: (text: string) => Promise<void> = packagedDesktop
  ? api.copyCursorText
  : (text) => navigator.clipboard.writeText(text);

type CodeLine = {
  index: number;
  text: string;
};

const JSON_TOKEN_RE = /("(?:\\u[\da-fA-F]{4}|\\[^u]|[^\\"])*")(\s*:)?|\b(true|false|null)\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|[{}[\],:]/g;

function json(value: string) {
  try {
    return JSON.stringify(JSON.parse(value), null, 2);
  } catch {
    return null;
  }
}

export function formatStructuredText(value: string) {
  const whole = json(value);
  if (whole !== null) return whole;

  let changed = false;
  const formatted = value.split("\n").map((line) => {
    const match = /^(\s*data:\s*)(.*)$/.exec(line);
    if (!match || match[2] === "[DONE]") return line;
    const payload = json(match[2]);
    if (payload === null) return line;
    changed = true;
    return `${match[1]}${payload}`;
  }).join("\n");
  return changed ? formatted : value;
}

/** What saving accepts: an empty field means `{}`, and anything else must be an object. */
function isJsonObjectOrEmpty(text: string) {
  if (!text.trim()) return true;
  const parsed = json(text);
  return parsed !== null && typeof parsed === "object" && !Array.isArray(parsed);
}

/**
 * Indents or outdents every line the selection touches and reports where the
 * selection ends up.
 */
function reindentSelectedLines(text: string, start: number, end: number, outdent: boolean) {
  const blockStart = start === 0 ? 0 : text.lastIndexOf("\n", start - 1) + 1;
  // A selection that ends right after a line break does not reach the next line.
  const blockEnd = text[end - 1] === "\n" ? end - 1 : end;
  let firstShift = 0;
  let totalShift = 0;
  const lines = text.slice(blockStart, blockEnd).split("\n").map((line, index) => {
    const removed = outdent && line.startsWith(INDENT)
      ? INDENT.length
      : outdent && line.startsWith("\t") ? 1 : 0;
    // Indenting leaves empty lines empty.
    const shift = outdent ? -removed : line ? INDENT.length : 0;
    if (index === 0) firstShift = shift;
    totalShift += shift;
    return shift > 0 ? INDENT + line : line.slice(removed);
  });
  const nextStart = Math.max(blockStart, start + firstShift);
  return {
    text: text.slice(0, blockStart) + lines.join("\n") + text.slice(blockEnd),
    start: nextStart,
    end: Math.max(nextStart, end + totalShift),
  };
}

function renderHighlightedLine(line: string): ReactNode {
  if (!line || line.length > TOKENIZE_LINE_MAX_CHARS) {
    return line || " ";
  }
  const nodes: ReactNode[] = [];
  let cursor = 0;
  let tokenIndex = 0;

  let prefix = "";
  const sseMatch = /^(\s*data:\s*)/.exec(line);
  if (sseMatch) {
    prefix = sseMatch[1];
    nodes.push(<span key="sse" className={styles.tokPunct}>{prefix}</span>);
    cursor = prefix.length;
  }

  JSON_TOKEN_RE.lastIndex = cursor;
  let match: RegExpExecArray | null;
  while ((match = JSON_TOKEN_RE.exec(line)) !== null) {
    if (match.index > cursor) {
      nodes.push(line.slice(cursor, match.index));
    }
    const [raw, strLiteral, keyColon, keyword] = match;
    if (strLiteral !== undefined) {
      if (keyColon !== undefined) {
        nodes.push(
          <span key={tokenIndex++} className={styles.tokKey}>{strLiteral}</span>,
          <span key={tokenIndex++} className={styles.tokPunct}>{keyColon}</span>,
        );
      } else {
        nodes.push(<span key={tokenIndex++} className={styles.tokString}>{raw}</span>);
      }
    } else if (keyword !== undefined) {
      nodes.push(
        <span
          key={tokenIndex++}
          className={keyword === "null" ? styles.tokNull : styles.tokBool}
        >
          {raw}
        </span>,
      );
    } else if (raw.length === 1 && "{}[],:".includes(raw)) {
      nodes.push(<span key={tokenIndex++} className={styles.tokPunct}>{raw}</span>);
    } else {
      nodes.push(<span key={tokenIndex++} className={styles.tokNumber}>{raw}</span>);
    }
    cursor = match.index + raw.length;
  }

  if (cursor === 0) return line;
  if (cursor < line.length) {
    nodes.push(line.slice(cursor));
  }
  return nodes;
}

export function JsonEditor({
  value,
  onChange,
  readOnly = false,
  autoFormat = true,
  detail = false,
  ariaLabel,
}: {
  value: string;
  onChange?: (value: string) => void;
  readOnly?: boolean;
  autoFormat?: boolean;
  detail?: boolean;
  ariaLabel: string;
}) {
  if (readOnly) {
    return (
      <ReadOnlyJsonViewer
        value={value}
        autoFormat={autoFormat}
        detail={detail}
        ariaLabel={ariaLabel}
      />
    );
  }

  return (
    <EditableJsonInput
      value={value}
      onChange={onChange}
      autoFormat={autoFormat}
      detail={detail}
      ariaLabel={ariaLabel}
    />
  );
}

function ReadOnlyJsonViewer({
  value,
  autoFormat,
  detail,
  ariaLabel,
}: {
  value: string;
  autoFormat: boolean;
  detail: boolean;
  ariaLabel: string;
}) {
  const [forceFormatted, setForceFormatted] = useState(false);

  useEffect(() => {
    setForceFormatted(false);
  }, [value]);

  const shouldFormat = forceFormatted || (autoFormat && value.length <= AUTO_FORMAT_MAX_BYTES);
  const displayText = useMemo(
    () => (shouldFormat ? formatStructuredText(value) : value),
    [shouldFormat, value],
  );

  const lines = useMemo<CodeLine[]>(
    () => displayText.split("\n").map((text, index) => ({ index, text })),
    [displayText],
  );
  const gutterChars = Math.max(3, String(lines.length).length);

  return (
    <div
      className={[styles.root, detail && styles.detail].filter(Boolean).join(" ")}
      style={{ "--json-gutter-chars": gutterChars } as React.CSSProperties}
    >
      <div className={styles.toolbar}>
        {!shouldFormat && (
          <button
            type="button"
            className={styles.toolbarButton}
            onClick={() => setForceFormatted(true)}
          >
            {t("格式化")}
          </button>
        )}
        {/* A virtual list only mounts the visible rows, so select-all cannot reach the whole body. */}
        <button
          type="button"
          className={styles.toolbarButton}
          onClick={() => void copyText(displayText).catch(() => undefined)}
        >
          {t("复制")}
        </button>
      </div>
      <div className={styles.viewerWrap} role="region" aria-label={ariaLabel} tabIndex={0}>
        <VirtualList
          items={lines}
          itemKey="index"
          estimatedItemHeight={19}
          overscan={12}
          className={styles.viewerList}
          contentClassName={styles.viewerContent}
        >
          {(line) => (
            <div className={styles.lineRow}>
              <span className={styles.lineNumber} aria-hidden="true">{line.index + 1}</span>
              <span className={styles.lineCode}>{renderHighlightedLine(line.text)}</span>
            </div>
          )}
        </VirtualList>
      </div>
    </div>
  );
}

function EditableJsonInput({
  value,
  onChange,
  autoFormat,
  detail,
  ariaLabel,
}: {
  value: string;
  onChange?: (value: string) => void;
  autoFormat: boolean;
  detail: boolean;
  ariaLabel: string;
}) {
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const gutterRef = useRef<HTMLDivElement>(null);
  const [draft, setDraft] = useState(() => (autoFormat ? formatStructuredText(value) : value));
  const lastEmittedRef = useRef(value);

  useEffect(() => {
    if (value === lastEmittedRef.current) return;
    lastEmittedRef.current = value;
    setDraft(autoFormat ? formatStructuredText(value) : value);
  }, [autoFormat, value]);

  const commitText = (next: string) => {
    setDraft(next);
    lastEmittedRef.current = next;
    onChange?.(next);
  };

  const format = () => {
    const formatted = formatStructuredText(draft);
    if (formatted === draft) return;
    commitText(formatted);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    const { selectionStart: start, selectionEnd: end } = event.currentTarget;
    // Tab and Shift+Tab reindent a selection that spans lines. In every other case
    // the key keeps its meaning, so the keyboard can always leave the field.
    if (start === end || !draft.slice(start, end).includes("\n")) return;
    event.preventDefault();
    const next = reindentSelectedLines(draft, start, end, event.shiftKey);
    commitText(next.text);
    requestAnimationFrame(() => {
      const node = textareaRef.current;
      if (!node) return;
      node.selectionStart = next.start;
      node.selectionEnd = next.end;
    });
  };

  const lineCount = useMemo(() => Math.max(1, draft.split("\n").length), [draft]);
  const valid = useMemo(() => isJsonObjectOrEmpty(draft), [draft]);
  const gutterChars = Math.max(3, String(lineCount).length);

  return (
    <div
      className={[styles.root, detail && styles.detail].filter(Boolean).join(" ")}
      style={{ "--json-gutter-chars": gutterChars } as React.CSSProperties}
    >
      <div className={styles.toolbar}>
        {!valid && (
          <span className={styles.invalid} role="status">{t("JSON 格式无效")}</span>
        )}
        <button type="button" className={styles.toolbarButton} onClick={format}>
          {t("格式化")}
        </button>
      </div>
      <div className={styles.editorWrap}>
        <div ref={gutterRef} className={styles.editorGutter} aria-hidden="true">
          {Array.from({ length: lineCount }, (_, index) => (
            <div key={index} className={styles.gutterNumber}>{index + 1}</div>
          ))}
        </div>
        <textarea
          ref={textareaRef}
          aria-label={ariaLabel}
          className={styles.textarea}
          value={draft}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          wrap="off"
          onScroll={(event) => {
            if (gutterRef.current) {
              gutterRef.current.scrollTop = event.currentTarget.scrollTop;
            }
          }}
          onChange={(event) => commitText(event.target.value)}
          onKeyDown={handleKeyDown}
          onBlur={() => {
            if (autoFormat) format();
          }}
        />
      </div>
    </div>
  );
}
