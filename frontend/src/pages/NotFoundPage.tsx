import { EmptyState } from "../components/common/EmptyState";

export function NotFoundPage() {
  return (
    <div>
      <EmptyState
        message="找不到这个页面，可能是链接有误或内容已移动。"
        actionLabel="返回首页"
        actionTo="/"
      />
    </div>
  );
}
