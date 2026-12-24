import { useState, type FormEvent } from "react";
import { Navigate, useNavigate } from "react-router";
import { Input } from "@cloudflare/kumo";
import { CircleNotch } from "@phosphor-icons/react";
import { ApiRequestError } from "../api/client";
import { ErrorBanner } from "../components/common/ErrorBanner";
import { LoadingScreen } from "../components/common/LoadingScreen";
import { AuthShell } from "../components/auth/AuthShell";
import { PasswordInput } from "../components/auth/PasswordInput";
import { useAuth } from "../context/auth";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

function errorMessage(error: unknown): string {
  if (error instanceof ApiRequestError) {
    if (error.status === 409) return "实例已完成初始化，请直接登录";
    if (error.status === 429) return "尝试次数过多，请稍后再试";
    if (error.status === 400) return error.message;
    if (error.status >= 500) return "服务器暂时无法处理请求，请稍后再试";
    return error.message;
  }
  return "无法连接服务器，请检查网络或后端服务是否已启动";
}

/**
 * First-run setup: creates the instance's first administrator. It is only
 * reachable while `/api/auth/status` reports `initialized: false`; once any
 * account exists the backend rejects further registrations and this page
 * redirects to the login page.
 */
export function SetupPage() {
  const { session, isAuthenticated, isLoading, isRegistering, register } =
    useAuth();
  const navigate = useNavigate();

  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [error, setError] = useState<string | null>(null);

  useDocumentTitle("初始化");

  if (isLoading) {
    return <LoadingScreen />;
  }

  if (isAuthenticated || session?.initialized) return <Navigate to="/" replace />;

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (isRegistering) return;
    if (!username.trim() || !password) {
      setError("请输入用户名和密码");
      return;
    }
    if (password.length < 8) {
      setError("密码至少需要 8 位");
      return;
    }
    if (password !== confirmPassword) {
      setError("两次输入的密码不一致");
      return;
    }

    setError(null);
    try {
      await register(username.trim(), password);
      navigate("/", { replace: true });
    } catch (cause) {
      setError(errorMessage(cause));
    }
  };

  return (
    <AuthShell
      title="创建管理员账户"
      description="首次启动需要创建一个管理员账户来完成初始化。"
    >
      <form noValidate onSubmit={handleSubmit} className="mt-7 flex flex-col">
        <div className="space-y-4">
          <div>
            <label htmlFor="username" className="field-label">
              用户名
            </label>
            <Input
              id="username"
              name="username"
              autoComplete="username"
              autoFocus
              spellCheck={false}
              size="lg"
              placeholder="输入管理员用户名"
              className="h-12 w-full rounded-xl px-4 text-[0.9375rem] focus:!ring-[var(--app-accent)] disabled:text-kumo-default"
              value={username}
              onChange={(event) => setUsername(event.target.value)}
              disabled={isRegistering}
            />
          </div>

          <PasswordInput
            id="password"
            name="password"
            label="密码"
            value={password}
            onChange={setPassword}
            autoComplete="new-password"
            placeholder="至少 8 位"
            hint="密码至少需要 8 位。"
            disabled={isRegistering}
          />

          <PasswordInput
            id="confirm-password"
            name="confirm-password"
            label="确认密码"
            value={confirmPassword}
            onChange={setConfirmPassword}
            autoComplete="new-password"
            placeholder="再次输入密码"
            disabled={isRegistering}
          />

          {error && <ErrorBanner message={error} />}
        </div>

        <button
          type="submit"
          className="auth-submit mt-5 flex h-12 w-full items-center justify-center rounded-xl text-[0.9375rem] font-medium disabled:cursor-not-allowed disabled:opacity-60"
          disabled={isRegistering}
          aria-busy={isRegistering}
        >
          {isRegistering ? (
            <>
              <CircleNotch className="mr-2 size-4 animate-spin" aria-hidden />
              正在创建…
            </>
          ) : (
            "创建管理员"
          )}
        </button>
      </form>
    </AuthShell>
  );
}
