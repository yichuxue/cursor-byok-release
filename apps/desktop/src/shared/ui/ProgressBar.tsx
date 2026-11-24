import styles from "./ProgressBar.module.scss";

/** How far a download has got. Without a percentage, because the total is not
 * known, it runs as an endless stripe. */
export function ProgressBar({ percent, label }: { percent: number | null; label: string }) {
  return (
    <div
      className={styles.bar}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent ?? undefined}
    >
      <div className={styles.fill} style={{ width: `${percent ?? 100}%` }} />
    </div>
  );
}
