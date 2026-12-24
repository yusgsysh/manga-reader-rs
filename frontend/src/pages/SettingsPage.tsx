import { useMemo, useState, type ReactNode } from "react";
import { useSearchParams } from "react-router";
import {
  ArrowsClockwise,
  CaretLeft,
  CaretRight,
  CircleNotch,
  Cookie,
  Monitor,
  Moon,
  Palette,
  Sun,
} from "@phosphor-icons/react";
import { Button, Input, Select, cn } from "@cloudflare/kumo";
import { HexColorPicker, HexColorInput } from "react-colorful";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { fetchUpstreamDown, setUpstreamDown } from "../api/dev";
import {
  SYNC_KEY_MASK,
  fetchSyncConfig,
  fetchSyncStatus,
  saveSyncConfig,
  startFullSync,
  type SyncConfig,
  type SyncConfigUpdate,
} from "../api/sync";
import { ApiRequestError } from "../api/client";
import {
  clearCookie,
  fetchCookie,
  saveCookie,
  verifyCookie,
  type CookieSummary,
  type ExhentaiSite,
} from "../api/settings";
import { useTheme, type ThemeMode } from "../context/theme";
import { useTagTranslation } from "../hooks/tag/useTagTranslation";
import { SETTINGS_STALE_TIME } from "../lib/cacheConfig";
import { ACCENT_PRESETS, DEFAULT_ACCENT, isPresetAccent } from "../lib/accent";
import { formatDateTime } from "../lib/time";
import {
  ConfirmDialog,
  Section,
  ToggleSwitch,
  useToast,
} from "../components/ui";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { useLastListRoute } from "../hooks/useLastListRoute";
import { useAuth } from "../context/auth";
import { useMediaQuery } from "../hooks/useMediaQuery";
import { TagRulesSection } from "../components/settings/TagRulesSection";
import { UserManagementSection } from "../components/settings/UserManagementSection";
import { ApiKeySection } from "../components/settings/ApiKeySection";
import { PasskeySection } from "../components/settings/PasskeySection";
import { SettingsSidebar } from "../components/settings/SettingsSidebar";
import { TotpSection } from "../components/settings/TotpSection";

const THEME_OPTIONS: { mode: ThemeMode; label: string; icon: typeof Sun }[] = [
  { mode: "light", label: "浅色", icon: Sun },
  { mode: "dark", label: "深色", icon: Moon },
  { mode: "system", label: "跟随系统", icon: Monitor },
];

const CUSTOM_ACCENT_SEED = "#6366f1";

const COOKIE_STATUS_LABELS: Record<CookieSummary["status"], string> = {
  unset: "未配置",
  unverified: "待验证",
  valid: "有效",
  invalid: "无效或已过期",
};

interface CookieField {
  id: "ipb_member_id" | "ipb_pass_hash" | "igneous" | "sk";
  label: string;
  required: boolean;
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
}

function CookieSection() {
  const toast = useToast();
  const queryClient = useQueryClient();
  const query = useQuery({
    queryKey: ["settings", "cookie"],
    queryFn: fetchCookie,
    retry: false,
    staleTime: 0,
  });
  const [ipbMemberId, setIpbMemberId] = useState("");
  const [ipbPassHash, setIpbPassHash] = useState("");
  const [igneous, setIgneous] = useState("");
  const [sk, setSk] = useState("");
  const [site, setSite] = useState<ExhentaiSite>("e-hentai");
  const [applied, setApplied] = useState<CookieSummary | null>(null);
  const current = query.data;
  if (current && current !== applied) {
    setApplied(current);
    setSite(current.site);
  }

  const configured = current?.configured ?? false;
  const hasMemberId = ipbMemberId.trim() !== "";
  const hasPassHash = ipbPassHash.trim() !== "";
  const credentialsComplete = hasMemberId && hasPassHash;
  const credentialsPartial = hasMemberId !== hasPassHash;
  const hasOptional = igneous.trim() !== "" || sk.trim() !== "";
  const siteChanged = site !== (current?.site ?? "e-hentai");
  // E-Hentai serves public galleries anonymously, so a cookie is optional
  // there; ExHentai still needs a session.
  const credentialsRequired = site === "exhentai" && !configured;

  const save = useMutation({
    mutationFn: () =>
      saveCookie({
        ipb_member_id: ipbMemberId.trim(),
        ipb_pass_hash: ipbPassHash.trim(),
        igneous: igneous.trim(),
        sk: sk.trim(),
        site,
      }),
    onSuccess: (data) => {
      queryClient.setQueryData(["settings", "cookie"], data);
      setIpbMemberId("");
      setIpbPassHash("");
      setIgneous("");
      setSk("");
      toast.success("Cookie 设置已保存");
    },
    onError: (error) => toast.error("保存 Cookie 失败", error),
  });

  const verify = useMutation({
    mutationFn: verifyCookie,
    onSuccess: (data) => {
      queryClient.setQueryData(["settings", "cookie"], data);
      toast.show({
        title:
          data.status === "valid"
            ? "Cookie 验证通过"
            : "Cookie 验证失败，请重新复制",
        variant: data.status === "valid" ? "success" : "info",
      });
    },
    onError: (error) => toast.error("验证 Cookie 失败", error),
  });

  const clear = useMutation({
    mutationFn: clearCookie,
    onSuccess: (data) => {
      queryClient.setQueryData(["settings", "cookie"], data);
      setIpbMemberId("");
      setIpbPassHash("");
      setIgneous("");
      setSk("");
      toast.success("已清除 ExHentai Cookie");
    },
    onError: (error) => toast.error("清除 Cookie 失败", error),
  });

  const summary = current;
  const canSave =
    !save.isPending &&
    !credentialsPartial &&
    !(credentialsRequired && !credentialsComplete) &&
    (siteChanged || credentialsComplete || (configured && hasOptional));

  const fields: CookieField[] = [
    {
      id: "ipb_member_id",
      label: "ipb_member_id",
      required: site === "exhentai",
      value: ipbMemberId,
      onChange: setIpbMemberId,
      placeholder: "例如 12345678",
    },
    {
      id: "ipb_pass_hash",
      label: "ipb_pass_hash",
      required: site === "exhentai",
      value: ipbPassHash,
      onChange: setIpbPassHash,
      placeholder: "32 位哈希",
    },
    {
      id: "igneous",
      label: "igneous",
      required: false,
      value: igneous,
      onChange: setIgneous,
      placeholder: "可选，例如 a1b2c3d4e5",
    },
    {
      id: "sk",
      label: "sk",
      required: false,
      value: sk,
      onChange: setSk,
      placeholder: "可选，部分账号需要",
    },
  ];

  return (
    <Section
      title="账号"
      description="配置用于访问 ExHentai / E-Hentai 的账号 Cookie。"
    >
      <div className="card-surface space-y-4 p-4 text-sm">
        {query.isLoading ? (
          <div className="flex items-center gap-2 text-kumo-subtle">
            <CircleNotch className="size-4 animate-spin" />
            正在读取…
          </div>
        ) : query.isError ? (
          <p className="text-kumo-subtle">无法读取 Cookie 状态。</p>
        ) : (
          <>
            <div className="flex flex-wrap items-center gap-2">
              <Cookie className="size-5 text-kumo-subtle" />
              <span className="font-medium">
                {configured
                  ? COOKIE_STATUS_LABELS[summary?.status ?? "unset"]
                  : site === "e-hentai"
                    ? "未配置（匿名浏览 E-Hentai）"
                    : "未配置"}
              </span>
              {configured && (
                <span className="text-xs text-kumo-subtle">
                  igneous {summary?.has_igneous ? "已提供" : "缺失"} · sk{" "}
                  {summary?.has_sk ? "已提供" : "缺失"}
                </span>
              )}
            </div>
            <p className="text-xs text-kumo-subtle">
              只属于当前账号。服务端加密保存，不会回传到浏览器，也不会被其他用户使用。
            </p>

            <div>
              <label htmlFor="cookie-site" className="field-label">
                浏览站点
              </label>
              <Select
                id="cookie-site"
                aria-label="浏览站点"
                value={site}
                onValueChange={(next) =>
                  setSite((next ?? "e-hentai") as ExhentaiSite)
                }
                items={[
                  { value: "exhentai", label: "ExHentai (exhentai.org)" },
                  { value: "e-hentai", label: "E-Hentai (e-hentai.org)" },
                ]}
                className="w-full"
              />
              <p className="mt-1.5 text-xs text-kumo-subtle">
                {site === "e-hentai"
                  ? "E-Hentai 可匿名浏览，Cookie 可留空；登录后可访问受限画廊。"
                  : "ExHentai 需要登录，请填写 ipb_member_id 与 ipb_pass_hash。"}
              </p>
            </div>

            <div className="space-y-3">
              {fields.map((field) => (
                <div key={field.id}>
                  <div className="mb-1.5 flex items-baseline gap-2">
                    <label
                      htmlFor={`cookie-${field.id}`}
                      className="font-mono text-xs font-medium text-kumo-default"
                    >
                      {field.label}
                    </label>
                    <span className="text-xs text-kumo-subtle">
                      {field.required ? "必填" : "可选"}
                    </span>
                  </div>
                  <Input
                    id={`cookie-${field.id}`}
                    aria-label={field.label}
                    type="text"
                    spellCheck={false}
                    autoComplete="off"
                    placeholder={field.placeholder}
                    value={field.value}
                    onChange={(event) => field.onChange(event.target.value)}
                    disabled={save.isPending}
                    className="font-mono text-xs"
                  />
                </div>
              ))}
              {configured && (
                <p className="text-xs text-kumo-subtle">
                  已保存；留空保持不变，输入新值可替换对应字段。
                </p>
              )}
              {credentialsPartial && (
                <p className="text-xs text-kumo-warning">
                  ipb_member_id 与 ipb_pass_hash 需要同时填写。
                </p>
              )}
            </div>

            <div className="flex flex-wrap gap-2">
              <Button  onClick={() => save.mutate()} disabled={!canSave}>
                {save.isPending && (
                  <CircleNotch className="mr-1 size-4 animate-spin" />
                )}
                保存
              </Button>
              <Button
                
                variant="secondary"
                onClick={() => verify.mutate()}
                disabled={!configured || verify.isPending}
              >
                {verify.isPending && (
                  <CircleNotch className="mr-1 size-4 animate-spin" />
                )}
                验证
              </Button>
              <Button
                
                variant="secondary"
                onClick={() => clear.mutate()}
                disabled={!configured || clear.isPending}
              >
                清除
              </Button>
            </div>
          </>
        )}
      </div>
    </Section>
  );
}

const CUSTOM_SWATCH_GRADIENT =
  "conic-gradient(from 0deg, #ef4444, #eab308, #22c55e, #06b6d4, #3b82f6, #a855f7, #ef4444)";

function AccentSwatch({
  label,
  color,
  active,
  onClick,
}: {
  label: string;
  color: string;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      aria-pressed={active}
      onClick={onClick}
      className={cn(
        "size-10 rounded-full border border-kumo-hairline transition-transform hover:scale-105",
        active &&
          "ring-2 ring-[var(--app-accent)] ring-offset-2 ring-offset-[var(--color-kumo-base)]",
      )}
      style={{ backgroundColor: color }}
    />
  );
}

function AppearanceSection() {
  const { mode, setMode, accent, setAccent } = useTheme();
  const [showCustom, setShowCustom] = useState(false);

  const isCustom = accent !== null && !isPresetAccent(accent);
  const showPicker = showCustom && isCustom && accent !== null;

  const handleSelectCustom = () => {
    setShowCustom(true);
    if (!isCustom) setAccent(CUSTOM_ACCENT_SEED);
  };

  return (
    <Section title="外观" description="选择明暗主题与主题色。">
      <div className="space-y-6">
        <div>
          <div className="mb-2 text-sm font-medium">主题模式</div>
          <div className="flex flex-wrap gap-2">
            {THEME_OPTIONS.map((option) => {
              const Icon = option.icon;
              const active = mode === option.mode;
              return (
                <button
                  key={option.mode}
                  type="button"
                  onClick={() => setMode(option.mode)}
                  aria-pressed={active}
                  className={cn(
                    "flex items-center gap-2 rounded-xl border px-4 py-3 text-sm font-medium transition-colors",
                    active
                      ? "border-[var(--app-accent)] bg-[var(--app-accent-soft)] text-[var(--app-accent)]"
                      : "border-kumo-hairline text-kumo-subtle hover:bg-kumo-tint hover:text-kumo-default",
                  )}
                >
                  <Icon
                    className="size-5"
                    weight={active ? "fill" : "regular"}
                  />
                  {option.label}
                </button>
              );
            })}
          </div>
        </div>

        <div>
          <div className="mb-2 text-sm font-medium">主题色</div>
          <div className="flex flex-wrap items-center gap-3">
            <AccentSwatch
              label="默认"
              color={DEFAULT_ACCENT}
              active={accent === null}
              onClick={() => {
                setShowCustom(false);
                setAccent(null);
              }}
            />
            {ACCENT_PRESETS.map((preset) => (
              <AccentSwatch
                key={preset.id}
                label={preset.label}
                color={preset.color}
                active={accent === preset.color}
                onClick={() => {
                  setShowCustom(false);
                  setAccent(preset.color);
                }}
              />
            ))}
            <button
              type="button"
              title="自定义"
              aria-label="自定义主题色"
              aria-pressed={isCustom}
              onClick={handleSelectCustom}
              className={cn(
                "flex size-10 items-center justify-center rounded-full border border-kumo-hairline text-white transition-transform hover:scale-105",
                isCustom &&
                  "ring-2 ring-[var(--app-accent)] ring-offset-2 ring-offset-[var(--color-kumo-base)]",
              )}
              style={{ backgroundImage: CUSTOM_SWATCH_GRADIENT }}
            >
              <Palette className="size-4 drop-shadow" weight="fill" />
            </button>
          </div>

          {showPicker && (
            <div className="mt-3 max-w-[16rem] space-y-3 rounded-xl border border-kumo-hairline bg-kumo-elevated p-3">
              <HexColorPicker
                color={accent}
                onChange={setAccent}
                style={{ width: "100%" }}
              />
              <HexColorInput
                color={accent}
                onChange={setAccent}
                prefixed
                aria-label="自定义主题色十六进制值"
                className="h-9 w-full rounded-lg border border-kumo-hairline bg-kumo-base px-2 font-mono text-xs text-kumo-default uppercase focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--app-accent)]"
              />
            </div>
          )}
        </div>
      </div>
    </Section>
  );
}

function TagDatabaseSection() {
  const { info, updateStatus, update } = useTagTranslation();
  const toast = useToast();
  const updating = updateStatus === "loading";

  const handleUpdate = async () => {
    if (updating) return;
    try {
      const result = await update();
      toast.show({
        title: result.changed ? "标签翻译数据库已更新" : "翻译数据库已是最新",
        description: info?.sha ? `版本 ${info.sha.slice(0, 7)}` : undefined,
        variant: result.changed ? "success" : "info",
      });
    } catch (error) {
      toast.error("更新标签翻译数据库失败", error);
    }
  };

  return (
    <Section
      title="标签翻译数据库"
      action={
        <Button variant="secondary"  onClick={handleUpdate} disabled={updating}>
          {updating ? (
            <CircleNotch className="mr-1 size-4 animate-spin" />
          ) : (
            <ArrowsClockwise className="mr-1 size-4" weight="bold" />
          )}
          检查更新
        </Button>
      }
    >
      <div className="card-surface p-4 text-sm">
        {info?.sha ? (
          <dl className="space-y-1.5">
            <div className="flex justify-between gap-4">
              <dt className="text-kumo-subtle">版本</dt>
              <dd className="tnum">{info.version ?? "—"}</dd>
            </div>
            <div className="flex justify-between gap-4">
              <dt className="text-kumo-subtle">提交</dt>
              <dd className="font-mono text-xs">{info.sha.slice(0, 7)}</dd>
            </div>
            <div className="flex justify-between gap-4">
              <dt className="text-kumo-subtle">加载时间</dt>
              <dd>{formatDateTime(info.loadedAt)}</dd>
            </div>
          </dl>
        ) : (
          <p className="text-kumo-subtle">标签翻译数据库未加载</p>
        )}
      </div>
    </Section>
  );
}

function DevToolsSection() {
  const toast = useToast();
  const queryClient = useQueryClient();

  const stateQuery = useQuery({
    queryKey: ["dev-upstream-down"],
    queryFn: fetchUpstreamDown,
    retry: false,
    staleTime: SETTINGS_STALE_TIME,
  });

  const mutation = useMutation({
    mutationFn: (down: boolean) => setUpstreamDown(down),
    onMutate: async (down) => {
      await queryClient.cancelQueries({ queryKey: ["dev-upstream-down"] });
      const previous = queryClient.getQueryData<{ down: boolean }>([
        "dev-upstream-down",
      ]);
      queryClient.setQueryData<{ down: boolean }>(
        ["dev-upstream-down"],
        (old) => (old ? { ...old, down } : { down }),
      );
      return { previous };
    },
    onSuccess: (data) => {
      queryClient.setQueryData(["dev-upstream-down"], data);
      toast.show({
        title: data.down ? "已模拟 ExHentai 不可用" : "已恢复正常",
        variant: data.down ? "info" : "success",
      });
    },
    onError: (
      error,
      _down,
      context: { previous?: { down: boolean } } | undefined,
    ) => {
      if (context?.previous !== undefined) {
        queryClient.setQueryData(["dev-upstream-down"], context.previous);
      } else {
        queryClient.removeQueries({
          queryKey: ["dev-upstream-down"],
          exact: true,
        });
      }
      toast.error("切换失败", error);
    },
  });

  const notEnabled =
    stateQuery.error instanceof ApiRequestError &&
    stateQuery.error.status === 404;

  return (
    <Section title="调试工具" description="仅在开发环境启用的模拟开关。">
      <div className="card-surface p-4 text-sm">
        {notEnabled ? (
          <p className="text-kumo-subtle">
            调试接口未开启。设置{" "}
            <code className="rounded bg-kumo-recessed px-1 py-0.5 font-mono text-xs">
              MANGA_READER_DEV_TOOLS=true
            </code>{" "}
            并重启后端后可用。
          </p>
        ) : stateQuery.isLoading ? (
          <div className="flex items-center gap-2 text-kumo-subtle">
            <CircleNotch className="size-4 animate-spin" />
            正在读取…
          </div>
        ) : stateQuery.isError ? (
          <p className="text-kumo-subtle">无法读取调试接口状态。</p>
        ) : (
          <div className="space-y-3">
            <div className="flex items-center justify-between gap-3">
              <span className="text-sm font-medium">模拟 ExHentai 不可用</span>
              <ToggleSwitch
                label="模拟 ExHentai 不可用"
                checked={stateQuery.data?.down ?? false}
                disabled={mutation.isPending}
                onCheckedChange={(checked) => mutation.mutate(checked)}
              />
            </div>
            <p className="text-xs text-kumo-subtle">
              仅用于验证离线回退：开启后所有在线端点返回 502，缓存与本地数据端点不受影响。
            </p>
          </div>
        )}
      </div>
    </Section>
  );
}

function SyncSection() {
  const toast = useToast();
  const queryClient = useQueryClient();

  const configQuery = useQuery({
    queryKey: ["sync-config"],
    queryFn: fetchSyncConfig,
    retry: false,
    staleTime: SETTINGS_STALE_TIME,
  });
  const statusQuery = useQuery({
    queryKey: ["sync-status"],
    queryFn: fetchSyncStatus,
    retry: false,
    staleTime: 0,
    refetchInterval: 5000,
  });

  const [serverURL, setServerURL] = useState("");
  const [token, setToken] = useState("");
  const [enabled, setEnabled] = useState(false);
  const [tokenStored, setTokenStored] = useState(false);
  // Adopt loaded config during render (React's "adjust state when a prop
  // changes" pattern); structural sharing keeps the reference stable so
  // typing is not clobbered by unrelated refetches.
  const [appliedConfig, setAppliedConfig] = useState<SyncConfig | null>(null);
  const config = configQuery.data;
  if (config && config !== appliedConfig) {
    setAppliedConfig(config);
    setServerURL(config.server_url);
    setEnabled(config.enabled);
    setTokenStored(config.token === SYNC_KEY_MASK);
  }

  const saveMutation = useMutation({
    mutationFn: (update: SyncConfigUpdate) => saveSyncConfig(update),
    onSuccess: (cfg) => {
      queryClient.setQueryData(["sync-config"], cfg);
      setTokenStored(cfg.token === SYNC_KEY_MASK);
      setToken("");
      void statusQuery.refetch();
      toast.success("同步配置已保存");
    },
    onError: (error) => {
      toast.error("保存同步配置失败", error);
    },
  });

  const handleSave = () => {
    const update: SyncConfigUpdate = { enabled, server_url: serverURL.trim() };
    const trimmedToken = token.trim();
    if (trimmedToken !== "") update.token = trimmedToken;
    saveMutation.mutate(update);
  };

  const handleClearToken = () => {
    setToken("");
    saveMutation.mutate({ token: "" });
  };

  const [resyncOpen, setResyncOpen] = useState(false);
  const resyncMutation = useMutation({
    mutationFn: startFullSync,
    onSuccess: () => {
      setResyncOpen(false);
      void statusQuery.refetch();
      // A resync can change any synced row, so drop every cached list.
      for (const queryKey of [
        ["reading-progress"],
        ["bookshelf"],
        ["recently-read"],
        ["gallery-cache"],
      ]) {
        void queryClient.invalidateQueries({ queryKey });
      }
      toast.success("已开始全量同步");
    },
    onError: (error) => {
      toast.error("全量同步失败", error);
    },
  });

  const status = statusQuery.data;

  return (
    <Section title="数据同步" description="在多个实例之间同步阅读进度与书架。">
      <div className="space-y-4">
        <div className="card-surface space-y-4 p-4 text-sm">
          {configQuery.isLoading ? (
            <div className="flex items-center gap-2 text-kumo-subtle">
              <CircleNotch className="size-4 animate-spin" />
              正在读取…
            </div>
          ) : configQuery.isError ? (
            <p className="text-kumo-subtle">无法读取同步配置。</p>
          ) : (
            <>
              <div className="flex items-center justify-between gap-3">
                <span className="text-sm font-medium">启用数据同步</span>
                <ToggleSwitch
                  label="启用数据同步"
                  checked={enabled}
                  disabled={saveMutation.isPending}
                  onCheckedChange={setEnabled}
                />
              </div>
              <div>
                <label htmlFor="sync-server-url" className="field-label">
                  服务端地址
                </label>
                <Input
                  id="sync-server-url"
                  type="url"
                  placeholder="https://your-server.example.com"
                  aria-label="同步服务端地址"
                  value={serverURL}
                  onChange={(e) => setServerURL(e.target.value)}
                  disabled={saveMutation.isPending}
                />
              </div>
              <div>
                <label htmlFor="sync-key" className="field-label">
                  同步 Key
                  {tokenStored && (
                    <span className="ml-2 text-xs font-normal text-kumo-subtle">
                      已保存
                    </span>
                  )}
                </label>
                <div className="flex gap-2">
                  <Input
                    id="sync-key"
                    type="password"
                    autoComplete="off"
                    placeholder={
                      tokenStored ? "留空保持现有 Key" : "在「API Key」页创建的同步 Key"
                    }
                    aria-label="同步 Key"
                    value={token}
                    onChange={(e) => setToken(e.target.value)}
                    disabled={saveMutation.isPending}
                  />
                  {tokenStored && (
                    <Button
                      variant="secondary"
                      
                      onClick={handleClearToken}
                      disabled={saveMutation.isPending}
                    >
                      清除
                    </Button>
                  )}
                </div>
              </div>
              <div className="flex items-center gap-2">
                <Button onClick={handleSave} disabled={saveMutation.isPending}>
                  {saveMutation.isPending && (
                    <CircleNotch className="mr-1 size-4 animate-spin" />
                  )}
                  保存
                </Button>
                <p className="text-xs text-kumo-subtle">
                  双向同步阅读进度与书架；Key 在「API Key」页创建后填入。
                </p>
              </div>
              {config?.username && (
                <p className="text-xs text-kumo-subtle">
                  同步账号：{config.username}
                </p>
              )}
            </>
          )}
        </div>

        <div className="card-surface p-4 text-sm">
          <dl className="space-y-1.5">
            <div className="flex justify-between gap-4">
              <dt className="text-kumo-subtle">连接状态</dt>
              <dd className="tnum">
                {!status?.configured
                  ? "未配置"
                  : status.sse_connected
                    ? "实时连接"
                    : "未连接"}
              </dd>
            </div>
            <div className="flex justify-between gap-4">
              <dt className="text-kumo-subtle">待推送变更</dt>
              <dd className="tnum">{status?.pending ?? "—"}</dd>
            </div>
            <div className="flex justify-between gap-4">
              <dt className="text-kumo-subtle">最近同步</dt>
              <dd className="tnum">
                {status?.last_sync_at ? formatDateTime(status.last_sync_at) : "—"}
              </dd>
            </div>
            {status?.last_error && (
              <div className="flex justify-between gap-4">
                <dt className="text-kumo-subtle">最近错误</dt>
                <dd className="min-w-0 text-right text-xs break-words text-kumo-danger">
                  {status.last_error}
                </dd>
              </div>
            )}
          </dl>
          <div className="mt-3 flex items-start justify-between gap-3 border-t border-kumo-hairline pt-3">
            <div>
              <div className="font-medium">全量同步</div>
              <p className="mt-0.5 text-xs text-kumo-subtle">
                重新交换两端全量数据，修复不一致。
              </p>
            </div>
            <Button
              variant="secondary"
              
              onClick={() => setResyncOpen(true)}
              disabled={!status?.configured || resyncMutation.isPending}
            >
              {resyncMutation.isPending ? (
                <CircleNotch className="mr-1 size-4 animate-spin" />
              ) : (
                <ArrowsClockwise className="mr-1 size-4" weight="bold" />
              )}
              全量同步
            </Button>
          </div>
        </div>

      </div>

      <ConfirmDialog
        open={resyncOpen}
        onOpenChange={setResyncOpen}
        title="开始全量同步？"
        description="将重新交换两端完整数据，按更新时间合并。"
        confirmLabel="开始同步"
        loading={resyncMutation.isPending}
        onConfirm={() => resyncMutation.mutate()}
      />
    </Section>
  );
}

type SectionShow = "always" | "global" | "admin";

interface SectionDef {
  id: string;
  label: string;
  group: "general" | "tags" | "sync" | "debug" | "admin";
  show: SectionShow;
  element: ReactNode;
}

const SECTION_DEFS: SectionDef[] = [
  {
    id: "appearance",
    label: "外观",
    group: "general",
    show: "always",
    element: <AppearanceSection />,
  },
  {
    id: "cookie",
    label: "账号",
    group: "general",
    show: "always",
    element: <CookieSection />,
  },
  {
    id: "passkeys",
    label: "通行密钥",
    group: "general",
    show: "always",
    element: <PasskeySection />,
  },
  {
    id: "totp",
    label: "两步验证",
    group: "general",
    show: "always",
    element: <TotpSection />,
  },
  {
    id: "tag-rules",
    label: "标签规则",
    group: "tags",
    show: "always",
    element: <TagRulesSection />,
  },
  {
    id: "tag-database",
    label: "标签翻译数据库",
    group: "tags",
    show: "always",
    element: <TagDatabaseSection />,
  },
  {
    id: "sync",
    label: "数据同步",
    group: "sync",
    show: "global",
    element: <SyncSection />,
  },
  {
    id: "users",
    label: "用户管理",
    group: "admin",
    show: "admin",
    element: <UserManagementSection />,
  },
  {
    id: "api-keys",
    label: "API Key",
    group: "admin",
    show: "admin",
    element: <ApiKeySection />,
  },
  {
    id: "dev-tools",
    label: "调试工具",
    group: "debug",
    show: "global",
    element: <DevToolsSection />,
  },
];

const GROUP_ORDER = ["general", "tags", "sync", "admin", "debug"] as const;

const GROUP_LABELS: Record<(typeof GROUP_ORDER)[number], string> = {
  general: "通用",
  tags: "标签",
  sync: "同步",
  debug: "调试",
  admin: "管理",
};

export function SettingsPage() {
  useLastListRoute("/settings");
  useDocumentTitle("设置");
  const { isAdmin } = useAuth();
  const canManageGlobal = isAdmin;

  const { sections, groups } = useMemo(() => {
    const visible = SECTION_DEFS.filter(
      (d) =>
        d.show === "always" ||
        (d.show === "global" && canManageGlobal) ||
        (d.show === "admin" && isAdmin),
    );
    const groups = GROUP_ORDER.map((groupId) => ({
      id: groupId,
      label: GROUP_LABELS[groupId],
      items: visible
        .filter((d) => d.group === groupId)
        .map((d) => ({ id: d.id, label: d.label })),
    })).filter((group) => group.items.length > 0);
    return { sections: visible, groups };
  }, [canManageGlobal, isAdmin]);

  const isDesktop = useMediaQuery("(min-width: 1024px)");
  // The selected settings section lives in the URL so browser back/forward,
  // deep links and the mobile "返回设置" step behave like real navigation.
  const [searchParams, setSearchParams] = useSearchParams();
  const sectionId = searchParams.get("section");
  const activeSection =
    sections.find((d) => d.id === sectionId) ?? sections[0];
  const selectedSection = sectionId
    ? sections.find((d) => d.id === sectionId)
    : undefined;

  const selectSection = (id: string | null) => {
    const next = new URLSearchParams(searchParams);
    if (id) next.set("section", id);
    else next.delete("section");
    setSearchParams(next);
    window.scrollTo(0, 0);
  };

  const navigateTo = (id: string) => selectSection(id);
  const openMobileSection = (id: string) => selectSection(id);
  const closeMobileSection = () => selectSection(null);

  return (
    <div className="mx-auto max-w-6xl">
      {isDesktop ? (
        <div className="grid grid-cols-[15rem_minmax(0,1fr)] gap-10">
          <aside>
            <div className="sticky top-[calc(var(--app-header-height)+1.5rem)]">
              <SettingsSidebar
                groups={groups}
                activeId={activeSection?.id ?? ""}
                onNavigate={navigateTo}
              />
            </div>
          </aside>

          <div className="min-w-0">
            {activeSection && (
              <div key={activeSection.id} className="settings-section-in">
                {activeSection.element}
              </div>
            )}
          </div>
        </div>
      ) : selectedSection ? (
        <div>
          <button
            type="button"
            onClick={closeMobileSection}
            className="mb-3 inline-flex min-h-9 items-center gap-1 rounded-lg px-2 text-sm font-medium text-kumo-subtle transition-colors hover:bg-kumo-tint hover:text-kumo-default"
          >
            <CaretLeft className="size-4" weight="bold" aria-hidden />
            返回设置
          </button>
          <div key={selectedSection.id} className="settings-section-slide">
            {selectedSection.element}
          </div>
        </div>
      ) : (
        <nav aria-label="设置导航">
          {groups.map((group) => (
            <div key={group.id} className="mb-5">
              <h2 className="mb-1.5 px-1 text-xs font-medium text-kumo-subtle">
                {group.label}
              </h2>
              <ul className="space-y-0.5">
                {group.items.map((item) => (
                  <li key={item.id}>
                    <button
                      type="button"
                      onClick={() => openMobileSection(item.id)}
                      className="flex w-full items-center justify-between rounded-xl px-3 py-2.5 text-sm text-kumo-default transition-colors hover:bg-kumo-tint"
                    >
                      {item.label}
                      <CaretRight className="size-4 text-kumo-subtle" />
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </nav>
      )}
    </div>
  );
}
