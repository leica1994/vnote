import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertCircle, Check, Copy, Eye, EyeOff, Loader2, Plug } from "lucide-react";
import { cn } from "../../utils/cn";
import { message } from "../../utils/message";
import { copyText } from "../../utils/clipboard";
import { useGlassBg } from "../../hooks/useGlassBg";
import { McpDocsSection } from "./McpDocsSection";

interface McpServerStatus {
  enabled: boolean;
  running: boolean;
  host: string;
  port: number;
  endpoint: string;
  token: string;
  last_error: string | null;
}

export function McpSettingsSection() {
  const glassCard = useGlassBg("card");
  const glassInput = useGlassBg("input");

  const [status, setStatus] = useState<McpServerStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [toggling, setToggling] = useState(false);
  const [saving, setSaving] = useState(false);
  const [portInput, setPortInput] = useState("");
  const [tokenInput, setTokenInput] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [copied, setCopied] = useState<"endpoint" | "config" | null>(null);

  const applyStatus = useCallback((next: McpServerStatus) => {
    setStatus(next);
    setPortInput(String(next.port));
    setTokenInput(next.token);
  }, []);

  const refreshStatus = useCallback(async () => {
    try {
      const next = await invoke<McpServerStatus>("knowledge_base_mcp_get_status");
      applyStatus(next);
    } catch (error) {
      console.error("Failed to load MCP status:", error);
    }
  }, [applyStatus]);

  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      try {
        const next = await invoke<McpServerStatus>("knowledge_base_mcp_get_status");
        if (!cancelled) {
          applyStatus(next);
        }
      } catch (error) {
        console.error("Failed to load MCP status:", error);
      } finally {
        if (!cancelled) {
          setLoading(false);
        }
      }
    };
    load();
    return () => {
      cancelled = true;
    };
  }, [applyStatus]);

  const handleToggle = useCallback(async () => {
    if (!status || toggling) return;
    setToggling(true);
    try {
      const next = await invoke<McpServerStatus>("knowledge_base_mcp_set_enabled", {
        enabled: !status.enabled,
      });
      applyStatus(next);
    } catch (error) {
      message.error(String(error));
      await refreshStatus();
    } finally {
      setToggling(false);
    }
  }, [status, toggling, applyStatus, refreshStatus]);

  const handleSave = useCallback(async () => {
    if (!status || saving) return;
    const port = Number(portInput);
    if (!Number.isInteger(port) || port < 1024 || port > 65535) {
      message.error("端口需为 1024-65535 之间的整数");
      return;
    }
    setSaving(true);
    try {
      const next = await invoke<McpServerStatus>("knowledge_base_mcp_update_config", {
        port,
        token: tokenInput.trim(),
      });
      applyStatus(next);
      message.success("MCP 服务配置已保存");
    } catch (error) {
      message.error(String(error));
      await refreshStatus();
    } finally {
      setSaving(false);
    }
  }, [status, saving, portInput, tokenInput, applyStatus, refreshStatus]);

  const handleCopy = useCallback(async (value: string, type: "endpoint" | "config") => {
    try {
      await copyText(value);
      setCopied(type);
      window.setTimeout(() => {
        setCopied((current) => (current === type ? null : current));
      }, 2000);
    } catch (error) {
      console.error("Failed to copy MCP info:", error);
      message.error("复制失败");
    }
  }, []);

  const endpoint = status?.endpoint ?? `http://127.0.0.1:${portInput || "8765"}/mcp`;

  const configSnippet = useMemo(() => {
    const server: Record<string, unknown> = {
      type: "http",
      url: endpoint,
    };
    const trimmedToken = tokenInput.trim();
    if (trimmedToken) {
      server.headers = { Authorization: `Bearer ${trimmedToken}` };
    }
    return JSON.stringify(
      { mcpServers: { "vnote-knowledge-base": server } },
      null,
      2
    );
  }, [endpoint, tokenInput]);

  if (loading) {
    return (
      <div className={cn("rounded-2xl border border-slate-200/80 dark:border-vnote-border/80 p-8 flex items-center justify-center text-sm text-slate-600 dark:text-slate-400", glassCard)}>
        <Loader2 size={16} className="animate-spin mr-2" />
        加载中...
      </div>
    );
  }

  const running = Boolean(status?.running);
  const enabled = Boolean(status?.enabled);
  const statusLabel = running ? "运行中" : enabled ? "启动失败" : "已停止";

  return (
    <div className="space-y-6">
      {/* Service switch */}
      <div className={cn("rounded-2xl border border-slate-200/80 dark:border-vnote-border/80 p-5 shadow-soft", glassCard)}>
        <div className="flex items-start gap-4">
          <div className="h-10 w-10 shrink-0 rounded-xl bg-blue-50 dark:bg-blue-500/10 border border-blue-100 dark:border-blue-500/20 flex items-center justify-center shadow-sm">
            <Plug size={18} className="text-blue-500 dark:text-blue-400" />
          </div>
          <div className="flex-1 min-w-0">
            <div className="flex items-center gap-2 flex-wrap">
              <h3 className="text-sm font-semibold text-slate-900 dark:text-slate-100">
                知识库 MCP 服务
              </h3>
              <span
                className={cn(
                  "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full text-[11px] font-medium border",
                  running
                    ? "bg-emerald-50 dark:bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 border-emerald-200/70 dark:border-emerald-500/20"
                    : enabled
                      ? "bg-red-50 dark:bg-red-500/10 text-red-600 dark:text-red-400 border-red-200/70 dark:border-red-500/20"
                      : "bg-slate-100 dark:bg-white/5 text-slate-500 dark:text-slate-400 border-slate-200 dark:border-vnote-border"
                )}
              >
                <span
                  className={cn(
                    "h-1.5 w-1.5 rounded-full",
                    running ? "bg-emerald-500" : enabled ? "bg-red-500" : "bg-slate-400"
                  )}
                />
                {statusLabel}
              </span>
            </div>
            <p className="text-sm text-slate-600 dark:text-slate-400 mt-1.5 leading-relaxed">
              开启后，VNote 会在本机启动 MCP（Streamable HTTP）服务，外部 AI 客户端可检索、浏览与问答本地知识库。
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={enabled}
            aria-label="启用知识库 MCP 服务"
            onClick={handleToggle}
            disabled={!status || toggling}
            className={cn(
              "relative inline-flex h-6 w-11 shrink-0 items-center rounded-full transition-colors cursor-pointer",
              enabled ? "bg-blue-600" : "bg-slate-300 dark:bg-slate-600",
              (!status || toggling) && "opacity-60 cursor-not-allowed"
            )}
          >
            <span
              className={cn(
                "inline-block h-4 w-4 transform rounded-full bg-white shadow-sm transition-transform",
                enabled ? "translate-x-6" : "translate-x-1"
              )}
            />
          </button>
        </div>

        {status?.last_error && (
          <div className="mt-4 flex items-start gap-2 rounded-lg border border-red-200/70 dark:border-red-500/20 bg-red-50/70 dark:bg-red-500/10 px-3 py-2.5 text-xs text-red-600 dark:text-red-400">
            <AlertCircle size={14} className="mt-0.5 shrink-0" />
            <span className="break-all">{status.last_error}</span>
          </div>
        )}
      </div>

      {/* Configuration */}
      <div className={cn("rounded-2xl border border-slate-200/80 dark:border-vnote-border/80 p-5 space-y-4 shadow-soft", glassCard)}>
        <div>
          <h3 className="text-sm font-semibold text-slate-900 dark:text-slate-100">服务配置</h3>
          <p className="text-sm text-slate-600 dark:text-slate-400 mt-1">
            仅监听本机 127.0.0.1；运行中修改端口会自动重启服务。
          </p>
        </div>

        <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
          <div className="space-y-2">
            <label
              htmlFor="mcp-port-input"
              className="block text-sm font-medium text-slate-700 dark:text-slate-300"
            >
              监听端口
            </label>
            <input
              id="mcp-port-input"
              type="number"
              min={1024}
              max={65535}
              value={portInput}
              onChange={(event) => setPortInput(event.target.value)}
              className={cn(
                "w-full px-3 py-2 rounded-lg border border-slate-200 dark:border-slate-600 text-sm text-slate-800 dark:text-slate-200 focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-400",
                glassInput
              )}
            />
            <p className="text-xs text-slate-500 dark:text-slate-400">
              范围 1024-65535，默认 8765
            </p>
          </div>

          <div className="space-y-2">
            <label
              htmlFor="mcp-token-input"
              className="block text-sm font-medium text-slate-700 dark:text-slate-300"
            >
              访问令牌（可选）
            </label>
            <div className="relative">
              <input
                id="mcp-token-input"
                type={showToken ? "text" : "password"}
                value={tokenInput}
                onChange={(event) => setTokenInput(event.target.value)}
                placeholder="留空表示不校验"
                autoComplete="off"
                className={cn(
                  "w-full pl-3 pr-10 py-2 rounded-lg border border-slate-200 dark:border-slate-600 text-sm text-slate-800 dark:text-slate-200 focus:outline-none focus:ring-2 focus:ring-blue-500/30 focus:border-blue-400",
                  glassInput
                )}
              />
              <button
                type="button"
                onClick={() => setShowToken((visible) => !visible)}
                className="absolute right-2 top-1/2 -translate-y-1/2 p-1 rounded text-slate-400 hover:text-slate-600 dark:hover:text-slate-200 transition-colors cursor-pointer"
                title={showToken ? "隐藏令牌" : "显示令牌"}
              >
                {showToken ? <EyeOff size={15} /> : <Eye size={15} />}
              </button>
            </div>
            <p className="text-xs text-slate-500 dark:text-slate-400">
              配置后客户端需携带 Authorization: Bearer &lt;令牌&gt;
            </p>
          </div>
        </div>

        <div className="flex justify-end">
          <button
            type="button"
            onClick={handleSave}
            disabled={!status || saving}
            className={cn(
              "inline-flex items-center gap-2 px-4 py-2 text-sm font-medium bg-blue-600 text-white rounded-lg hover:bg-blue-700 transition-colors cursor-pointer",
              (!status || saving) && "opacity-60 cursor-not-allowed"
            )}
          >
            {saving && <Loader2 size={14} className="animate-spin" />}
            {status?.running ? "保存并重启" : "保存配置"}
          </button>
        </div>
      </div>

      {/* Client integration */}
      <div className={cn("rounded-2xl border border-slate-200/80 dark:border-vnote-border/80 p-5 space-y-4 shadow-soft", glassCard)}>
        <div>
          <h3 className="text-sm font-semibold text-slate-900 dark:text-slate-100">客户端接入</h3>
          <p className="text-sm text-slate-600 dark:text-slate-400 mt-1">
            支持 Streamable HTTP 的 MCP 客户端（如 Claude Code、Cursor、Cherry Studio 等）均可接入。
          </p>
        </div>

        <div className="space-y-2">
          <div className="text-xs font-medium text-slate-500 dark:text-slate-400">Endpoint</div>
          <div className="flex items-center gap-2">
            <code className="flex-1 px-3 py-2 rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/70 dark:bg-white/5 text-xs font-mono text-slate-700 dark:text-slate-300 truncate">
              {endpoint}
            </code>
            <button
              type="button"
              onClick={() => handleCopy(endpoint, "endpoint")}
              className="p-2 rounded-lg border border-slate-200/80 dark:border-vnote-border/80 text-slate-500 dark:text-slate-400 hover:text-blue-500 hover:border-blue-300 dark:hover:border-blue-500/40 transition-colors cursor-pointer"
              title="复制 Endpoint"
            >
              {copied === "endpoint" ? <Check size={14} className="text-emerald-500" /> : <Copy size={14} />}
            </button>
          </div>
        </div>

        <div className="space-y-2">
          <div className="flex items-center justify-between">
            <div className="text-xs font-medium text-slate-500 dark:text-slate-400">JSON 配置示例</div>
            <button
              type="button"
              onClick={() => handleCopy(configSnippet, "config")}
              className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md text-xs font-medium text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/10 transition-colors cursor-pointer"
            >
              {copied === "config" ? (
                <>
                  <Check size={13} className="text-emerald-500" />
                  已复制
                </>
              ) : (
                <>
                  <Copy size={13} />
                  复制配置
                </>
              )}
            </button>
          </div>
          <pre className="p-3 rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/70 dark:bg-white/5 text-xs font-mono text-slate-700 dark:text-slate-300 overflow-x-auto leading-relaxed">
            {configSnippet}
          </pre>
        </div>
      </div>

      <McpDocsSection endpoint={endpoint} hasToken={Boolean(tokenInput.trim())} />
    </div>
  );
}
