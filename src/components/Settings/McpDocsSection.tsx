import { useState } from "react";
import { BookOpen, ChevronDown } from "lucide-react";
import { cn } from "../../utils/cn";
import { useGlassBg } from "../../hooks/useGlassBg";

interface McpDocsSectionProps {
  endpoint: string;
  hasToken: boolean;
}

const TOOL_DOCS: Array<{ name: string; title: string; description: string }> = [
  {
    name: "knowledge_base_search",
    title: "检索知识库",
    description: "向量 + BM25 混合检索知识库分块，返回所属笔记、内容与相关性分数。参数：query（必填）、top_k（默认 8，最大 50）。",
  },
  {
    name: "knowledge_base_list_notes",
    title: "列出笔记",
    description: "分页列出笔记及其索引状态、分块数与合集。参数：keyword、collection_id、only_indexed、limit（最大 100）、offset。",
  },
  {
    name: "knowledge_base_get_note",
    title: "获取笔记详情",
    description: "按 note_id 读取指定章节内容。参数：note_id（必填）、sections（默认 visual_summary / full_summary / detailed_reading / highlights / quick_notes）。",
  },
  {
    name: "knowledge_base_list_collections",
    title: "列出合集",
    description: "列出所有合集及其层级、描述与条目数量。无参数。",
  },
  {
    name: "knowledge_base_get_stats",
    title: "知识库统计",
    description: "返回笔记总数、已索引笔记数、含总结笔记数与知识分块总数。无参数。",
  },
  {
    name: "knowledge_base_chat",
    title: "知识库问答",
    description: "基于知识库证据调用 VNote 内置模型回答。支持标准模式与 Agent 模式，支持图片输入；不会写入或修改对话会话。",
  },
];

export function McpDocsSection({ endpoint, hasToken }: McpDocsSectionProps) {
  const glassCard = useGlassBg("card");
  const [open, setOpen] = useState(false);

  const curlExample = [
    `curl -X POST "${endpoint}" \\`,
    '  -H "Content-Type: application/json" \\',
    '  -H "Accept: application/json, text/event-stream" \\',
    ...(hasToken ? ['  -H "Authorization: Bearer <访问令牌>" \\'] : []),
    `  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"knowledge_base_chat","arguments":{"question":"如何确认突破成功？","mode":"agent","images":["D:/images/chart.png"]}}}'`,
  ].join("\n");

  const imageArgsExample = `{
  "question": "这张图里的形态如何用知识库解释？",
  "mode": "agent",
  "images": [
    "data:image/png;base64,iVBORw0KGgo...",
    "D:/images/chart.png"
  ]
}`;

  return (
    <div className={cn("rounded-2xl border border-slate-200/80 dark:border-vnote-border/80 shadow-soft", glassCard)}>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        className="w-full flex items-center gap-3 px-5 py-4 text-left cursor-pointer"
      >
        <div className="h-9 w-9 shrink-0 rounded-xl bg-blue-50 dark:bg-blue-500/10 border border-blue-100 dark:border-blue-500/20 flex items-center justify-center">
          <BookOpen size={16} className="text-blue-500 dark:text-blue-400" />
        </div>
        <div className="flex-1 min-w-0">
          <h3 className="text-sm font-semibold text-slate-900 dark:text-slate-100">使用文档</h3>
          <p className="text-xs text-slate-500 dark:text-slate-400 mt-0.5">
            工具说明、问答模式、图片输入与调用示例
          </p>
        </div>
        <ChevronDown
          size={16}
          className={cn(
            "shrink-0 text-slate-400 transition-transform",
            open && "rotate-180"
          )}
        />
      </button>

      {open && (
        <div className="px-5 pb-5 space-y-5 border-t border-slate-200/70 dark:border-vnote-border/70 pt-4">
          <section className="space-y-2">
            <h4 className="text-sm font-semibold text-slate-900 dark:text-slate-100">服务信息</h4>
            <ul className="text-sm text-slate-600 dark:text-slate-400 space-y-1 leading-relaxed list-disc pl-5">
              <li>协议：MCP Streamable HTTP，单端点 <code className="font-mono text-xs">{endpoint}</code>，请求方法为 POST /mcp。</li>
              <li>鉴权：配置访问令牌后，请求需携带 <code className="font-mono text-xs">Authorization: Bearer &lt;令牌&gt;</code>。</li>
              <li>安全：仅监听本机 127.0.0.1，并校验请求来源（Origin）；所有工具均为只读，不会修改知识库内容。</li>
            </ul>
          </section>

          <section className="space-y-2">
            <h4 className="text-sm font-semibold text-slate-900 dark:text-slate-100">工具一览（6 个）</h4>
            <div className="space-y-2">
              {TOOL_DOCS.map((tool) => (
                <div
                  key={tool.name}
                  className="rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/60 dark:bg-white/5 px-3 py-2.5"
                >
                  <div className="flex items-center gap-2 flex-wrap">
                    <code className="text-xs font-mono font-semibold text-blue-600 dark:text-blue-400">{tool.name}</code>
                    <span className="text-xs text-slate-500 dark:text-slate-400">{tool.title}</span>
                  </div>
                  <p className="text-xs text-slate-600 dark:text-slate-400 mt-1 leading-relaxed">{tool.description}</p>
                </div>
              ))}
            </div>
          </section>

          <section className="space-y-2">
            <h4 className="text-sm font-semibold text-slate-900 dark:text-slate-100">问答模式（knowledge_base_chat）</h4>
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <div className="rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/60 dark:bg-white/5 px-3 py-2.5">
                <div className="text-xs font-semibold text-slate-800 dark:text-slate-200">标准模式（mode: "standard"，默认）</div>
                <p className="text-xs text-slate-600 dark:text-slate-400 mt-1 leading-relaxed">
                  对问题做查询扩展与混合检索，基于标准 RAG 上下文生成带 <code className="font-mono">[证据N]</code> 引用的回答。返回中包含实际使用的 <code className="font-mono">queries</code>。
                </p>
              </div>
              <div className="rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/60 dark:bg-white/5 px-3 py-2.5">
                <div className="text-xs font-semibold text-slate-800 dark:text-slate-200">Agent 模式（mode: "agent"）</div>
                <p className="text-xs text-slate-600 dark:text-slate-400 mt-1 leading-relaxed">
                  先拆解问题生成计划，再执行多轮查询细化与检索（<code className="font-mono">step_budget</code> 取 2-4，默认 3），汇总证据后回答。返回中包含 <code className="font-mono">plan</code> 与每轮检索记录 <code className="font-mono">rounds</code>。
                </p>
              </div>
            </div>
            <p className="text-xs text-slate-500 dark:text-slate-400 leading-relaxed">
              两种模式均不创建会话、不写入聊天记录；其他可选参数：<code className="font-mono">model_id</code>、<code className="font-mono">system_prompt</code>、<code className="font-mono">top_k</code>。
            </p>
          </section>

          <section className="space-y-2">
            <h4 className="text-sm font-semibold text-slate-900 dark:text-slate-100">图片输入（images）</h4>
            <ul className="text-sm text-slate-600 dark:text-slate-400 space-y-1 leading-relaxed list-disc pl-5">
              <li>每项为字符串，支持 <strong className="font-medium text-slate-700 dark:text-slate-300">data URL</strong>（例如 <code className="font-mono text-xs">data:image/png;base64,...</code>）或<strong className="font-medium text-slate-700 dark:text-slate-300">本地图片绝对路径</strong>（例如 <code className="font-mono text-xs">D:/images/chart.png</code>）。</li>
              <li>最多 8 张，单张不超过 10 MB；支持 png、jpeg、gif、webp、bmp、tiff。</li>
              <li>需要所选模型具备视觉输入能力；Agent 模式下图片仅参与最终回答，规划与检索阶段仍基于文字问题。</li>
              <li>本地路径会在 VNote 进程权限内读取，请只传入可信的本机图片路径。</li>
            </ul>
            <pre className="p-3 rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/70 dark:bg-white/5 text-xs font-mono text-slate-700 dark:text-slate-300 overflow-x-auto leading-relaxed">
              {imageArgsExample}
            </pre>
          </section>

          <section className="space-y-2">
            <h4 className="text-sm font-semibold text-slate-900 dark:text-slate-100">调用示例</h4>
            <pre className="p-3 rounded-lg border border-slate-200/80 dark:border-vnote-border/80 bg-slate-50/70 dark:bg-white/5 text-xs font-mono text-slate-700 dark:text-slate-300 overflow-x-auto leading-relaxed whitespace-pre">
              {curlExample}
            </pre>
          </section>
        </div>
      )}
    </div>
  );
}
