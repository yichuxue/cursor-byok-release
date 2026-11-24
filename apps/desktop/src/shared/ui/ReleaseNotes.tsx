import Markdown from "react-markdown";
import { api } from "../api";
import styles from "./ReleaseNotes.module.scss";

/** Release notes in Markdown, as the update manifest carries them. Links open in
 * the system browser, like every other external link in the app. */
export function ReleaseNotes({ children }: { children: string }) {
  return (
    <div className={styles.root}>
      <Markdown
        components={{
          a: ({ href, children }) => (
            <a
              href={href}
              onClick={(event) => {
                event.preventDefault();
                if (href) void api.openExternalUrl(href).catch(() => {});
              }}
            >
              {children}
            </a>
          ),
        }}
      >
        {children}
      </Markdown>
    </div>
  );
}
