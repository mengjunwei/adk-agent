/** 四方格品牌母题（empty-ornament，数值同源消息区空态） */
function Ornament() {
  return (
    <div className="empty-ornament" aria-hidden="true">
      <svg width="44" height="44" viewBox="0 0 28 28" fill="none">
        <rect x="2" y="2" width="10" height="10" rx="2.5" fill="#7dd3fc" />
        <rect x="16" y="2" width="10" height="10" rx="2.5" fill="#38bdf8" opacity="0.72" />
        <rect x="2" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.5" />
        <rect x="16" y="16" width="10" height="10" rx="2.5" fill="#0ea5e9" opacity="0.28" />
      </svg>
    </div>
  );
}

/**
 * 首页空态主区（/#/）：本页仅承载引导落点——从左侧菜单「会话」入口进列表页
 * （路由保留 / 直达；新建会话由会话页弹窗承担，侧栏主操作钮已随 owner 终验裁定移除）。
 */
export function HomePage() {
  return (
    <div className="flex h-full flex-col">
      {/* 页面顶栏（main-header 语言：方块刻度 + 发丝线） */}
      <header className="main-header">
        <div className="flex flex-1 items-center gap-2.5">
          <span className="title-accent" aria-hidden="true" />
          <h2>会话</h2>
        </div>
      </header>
      <main className="flex flex-1 items-center justify-center px-6 py-5">
        <div className="flex flex-col items-center gap-3.5 text-center">
          <Ornament />
          <div className="empty-title">adk-agent</div>
          <div className="empty-desc">从左侧菜单进入「会话」列表，或新建会话开始交流</div>
        </div>
      </main>
    </div>
  );
}
