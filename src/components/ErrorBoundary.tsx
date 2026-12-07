// Author: Liz
import { Component, type ErrorInfo, type ReactNode } from "react";

interface ErrorBoundaryProps {
  children: ReactNode;
  fallbackTitle?: string;
}

interface ErrorBoundaryState {
  error: Error | null;
}

export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  override state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  override componentDidCatch(_error: Error, _info: ErrorInfo) {
    // Error is surfaced through the boundary fallback UI so the rest of the workspace stays usable.
  }

  private readonly handleReset = () => {
    this.setState({ error: null });
  };

  override render() {
    if (this.state.error) {
      return (
        <div
          role="alert"
          style={{
            display: "flex",
            flexDirection: "column",
            alignItems: "center",
            justifyContent: "center",
            gap: "10px",
            height: "100%",
            width: "100%",
            padding: "20px",
            color: "var(--zt-text-primary)",
            background: "var(--zt-bg-panel)",
            boxSizing: "border-box",
          }}
        >
          <div style={{ fontWeight: 600 }}>{this.props.fallbackTitle ?? "视图渲染异常"}</div>
          <div
            style={{
              color: "var(--zt-text-secondary)",
              fontSize: "12px",
              maxWidth: "460px",
              textAlign: "center",
              wordBreak: "break-word",
            }}
          >
            {this.state.error.message || "发生未知渲染错误"}
          </div>
          <button
            type="button"
            className="zt-button zt-button-secondary"
            onClick={this.handleReset}
          >
            重试渲染
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}
