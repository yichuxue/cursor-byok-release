import { Component, type ErrorInfo, type ReactNode } from "react";
import controls from "../shared/ui/Controls.module.scss";

type Props = {
  children: ReactNode;
  className: string;
  /** Changes when another page is opened, which gives that page a fresh start. */
  resetKey: string;
};

type State = { message: string | null };

/**
 * Keeps the window usable when a page fails to render. React unmounts the whole
 * tree for an error that nobody catches, which leaves an empty window.
 */
export class PageErrorBoundary extends Component<Props, State> {
  state: State = { message: null };

  static getDerivedStateFromError(error: unknown): State {
    return { message: error instanceof Error ? error.message : String(error) };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error("page failed to render", error, info.componentStack);
  }

  componentDidUpdate(previous: Props) {
    if (this.state.message !== null && previous.resetKey !== this.props.resetKey) {
      this.setState({ message: null });
    }
  }

  render() {
    if (this.state.message === null) return this.props.children;
    return (
      <div className={this.props.className} role="alert">
        <p>{t("这个页面没有渲染出来。")}</p>
        <code>{this.state.message}</code>
        <button type="button" className={controls.primary} onClick={() => window.location.reload()}>
          {t("重新加载")}
        </button>
      </div>
    );
  }
}
