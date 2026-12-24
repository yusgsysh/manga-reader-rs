import { Component, type ReactNode } from "react";
import { Button } from "@cloudflare/kumo";
import { ArrowsClockwise, WarningCircle } from "@phosphor-icons/react";

interface ErrorBoundaryProps {
  children: ReactNode;
}

interface ErrorBoundaryState {
  hasError: boolean;
}

export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  constructor(props: ErrorBoundaryProps) {
    super(props);
    this.state = { hasError: false };
  }

  static getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true };
  }

  handleReload = () => {
    window.location.reload();
  };

  render() {
    if (this.state.hasError) {
      return (
        <div
          role="alert"
          className="flex min-h-dvh flex-col items-center justify-center gap-3 bg-kumo-base p-6 text-center text-kumo-default"
        >
          <span className="flex size-12 items-center justify-center rounded-xl border border-kumo-danger/25 bg-kumo-danger/10 text-kumo-danger">
            <WarningCircle className="size-6" weight="fill" aria-hidden />
          </span>
          <h1 className="text-lg font-semibold tracking-tight">页面发生错误</h1>
          <p className="text-sm text-kumo-subtle">请尝试重新加载页面以恢复</p>
          <Button onClick={this.handleReload} variant="secondary">
            <ArrowsClockwise className="size-3.5" weight="bold" aria-hidden />
            重新加载
          </Button>
        </div>
      );
    }
    return this.props.children;
  }
}
