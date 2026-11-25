import { autoUpdate, computePosition, flip, offset, shift, size } from "@floating-ui/dom";
import { lazy, Suspense, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { updateStore, useUpdateStore } from "../shared/store/updateStore";
import controls from "../shared/ui/Controls.module.scss";
import styles from "./UpdateButton.module.scss";

const ReleaseNotes = lazy(() =>
  import("../shared/ui/ReleaseNotes").then((m) => ({ default: m.ReleaseNotes })),
);

// The pointer crosses the gap between the button and the notes, so closing waits for it.
const SHOW_DELAY_MS = 150;
const HIDE_DELAY_MS = 200;
// Distance from the button kept in sync with the offset middleware below.
const GAP = 6;

/** The update button in the window header. Resting the pointer on it shows what
 * the new version changes; clicking it asks whether to install. */
export function UpdateButton() {
  const { availableVersion, notes, dialogOpen } = useUpdateStore();
  const trigger = useRef<HTMLButtonElement>(null);
  const card = useRef<HTMLDivElement>(null);
  const notesId = useId();
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({ left: 0, top: 0 });
  const [maxHeight, setMaxHeight] = useState<number | null>(null);
  const timer = useRef<ReturnType<typeof window.setTimeout> | null>(null);

  const clearTimer = () => {
    if (timer.current !== null) {
      window.clearTimeout(timer.current);
      timer.current = null;
    }
  };
  const showLater = () => {
    clearTimer();
    timer.current = window.setTimeout(() => setOpen(true), SHOW_DELAY_MS);
  };
  const hideLater = () => {
    clearTimer();
    timer.current = window.setTimeout(() => setOpen(false), HIDE_DELAY_MS);
  };
  const hide = () => {
    clearTimer();
    setOpen(false);
  };

  useLayoutEffect(() => {
    if (!open || !trigger.current || !card.current) return;
    return autoUpdate(trigger.current, card.current, () =>
      void computePosition(trigger.current!, card.current!, {
        placement: "bottom-end",
        middleware: [
          offset(GAP),
          flip({ padding: 8 }),
          shift({ padding: 8 }),
          size({
            padding: 8,
            apply({ availableHeight }) {
              setMaxHeight(Math.max(availableHeight - GAP, 0));
            },
          }),
        ],
      }).then(({ x, y }) => setPosition({ left: x, top: y })));
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!trigger.current?.contains(event.target as Node) && !card.current?.contains(event.target as Node)) hide();
    };
    const keydown = (event: KeyboardEvent) => {
      if (event.key === "Escape") hide();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", keydown);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", keydown);
    };
  }, [open]);

  // The dialog takes over from the notes.
  useEffect(() => {
    if (dialogOpen) hide();
  }, [dialogOpen]);
  useEffect(() => () => clearTimer(), []);

  if (!availableVersion) return null;

  return <>
    <button
      ref={trigger}
      type="button"
      className={`${controls.primary} ${controls.small} ${styles.button}`}
      aria-haspopup="dialog"
      aria-describedby={open ? notesId : undefined}
      onPointerEnter={(event) => {
        if (event.pointerType !== "touch") showLater();
      }}
      onPointerLeave={hideLater}
      onFocus={(event) => {
        if (event.currentTarget.matches(":focus-visible")) showLater();
        else hide();
      }}
      onBlur={hideLater}
      onClick={() => {
        hide();
        updateStore.openDialog();
      }}
    >
      {t("更新")}
    </button>
    {open && createPortal(
      <div
        id={notesId}
        ref={card}
        role="tooltip"
        className={styles.notes}
        style={{
          left: position.left,
          top: position.top,
          maxHeight: maxHeight !== null ? `${maxHeight}px` : undefined,
        }}
        onPointerEnter={clearTimer}
        onPointerLeave={hideLater}
      >
        <Suspense fallback={null}>
          <ReleaseNotes>{notes}</ReleaseNotes>
        </Suspense>
      </div>,
      document.body,
    )}
  </>;
}
