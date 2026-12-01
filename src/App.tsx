import type { ProxyMode } from "./types/ipc";

const DEFAULT_PROXY_MODE: ProxyMode = "system";

export default function App() {
  return (
    <main className="min-h-screen w-full flex items-center justify-center p-6 select-none">
      <section
        className="w-full max-w-md rounded-2xl border p-6 shadow-sm"
        style={{
          backgroundColor: "var(--bg-elevated)",
          borderColor: "var(--border-hairline)",
        }}
      >
        <div className="flex items-center justify-between gap-3">
          <h1 className="text-lg font-semibold tracking-tight">tg-archive</h1>
          <span
            className="rounded-full px-2.5 py-0.5 text-xs font-medium"
            style={{
              backgroundColor: "var(--bg-selected)",
              color: "var(--accent-text)",
            }}
          >
            基础框架已就绪
          </span>
        </div>
        <p
          className="mt-2 text-sm leading-relaxed"
          style={{ color: "var(--text-secondary)" }}
        >
          跨客户端、多账号 Telegram Desktop 本地归档与批量导出工作台。
        </p>
        <div
          className="mt-4 flex items-center justify-between rounded-xl border px-3.5 py-2.5 text-xs"
          style={{
            backgroundColor: "var(--bg-content)",
            borderColor: "var(--border-hairline)",
            color: "var(--text-secondary)",
          }}
        >
          <span>默认代理策略</span>
          <span style={{ color: "var(--text-primary)" }}>
            {DEFAULT_PROXY_MODE === "system" ? "跟随系统代理" : DEFAULT_PROXY_MODE}
          </span>
        </div>
      </section>
    </main>
  );
}
