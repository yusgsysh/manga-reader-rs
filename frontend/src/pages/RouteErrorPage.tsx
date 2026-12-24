import { ErrorState } from "../components/common/ErrorState";

export function RouteErrorPage() {
  return (
    <main
      id="main-content"
      className="flex min-h-dvh items-center justify-center bg-kumo-base px-4"
    >
      <ErrorState
        message="页面加载失败"
        retryLabel="返回首页"
        onRetry={() => window.location.assign("/")}
      />
    </main>
  );
}
