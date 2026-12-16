/**
 * BaobaoChat 官网单页（D21）：产品介绍 / 功能特性 / 路线图 / 下载区。
 * 下载区数据运行时拉取 /update/release-info.json（发布脚本产物）——
 * 发新版自动跟进；文案初稿源=README/docs 00/EXECUTION-PLAN，业务方终审后可改。
 */

import { useEffect, useState, type ReactNode } from 'react';
import {
  loadReleaseInfo,
  groupDownloads,
  formatSize,
  formatDate,
  type PlatformHistoryEntry,
  type ReleaseInfo,
} from './release';

// ── 功能特性（现状已落地能力；口径与 docs/00 一致）──
const FEATURES: { title: string; desc: string; tag: string }[] = [
  {
    title: 'IM 即时通讯',
    desc: '单聊 / 群聊、消息编辑撤回与转发、已读回执、收藏、表情包、通知中心与多端同步。',
    tag: '协作',
  },
  {
    title: 'AI Agent 工作台',
    desc: '项目 / 日常双区管理；完整过程透明（思考 · 工具 · 结论）；三档权限模式与审批卡、提问卡；子代理探查/专家与终端后台任务；A2A / MCP 开放被外部智能体调用。',
    tag: 'Agent',
  },
  {
    title: 'IM 内嵌 Agent 卡',
    desc: '聊天会话里直接发起 Agent：过程实时落流、跨端审批同步、结论沉淀为消息记录。',
    tag: 'Agent',
  },
  {
    title: 'Agent 记忆与日报',
    desc: '用户级 / 项目级分级记忆，工具教训与会话提炼自动沉淀；活动日志生成确定性日报。',
    tag: 'Agent',
  },
  {
    title: '知识库',
    desc: '个人 / 部门 / 公司三级空间，文档摄入管线与权限过滤检索，为 Agent 提供可信上下文。',
    tag: '知识',
  },
  {
    title: '企业邮箱',
    desc: '私有化邮件栈与统一身份对接，收发信、写信与设置一体（持续完善中）。',
    tag: '办公',
  },
  {
    title: '生态应用与技能',
    desc: '应用商店与技能分发：生态应用注册上架、技能安装，Agent 专家库的供给通道。',
    tag: '生态',
  },
  {
    title: '管理后台',
    desc: '组织 / 用户 / 角色 / 策略 / 审计 / 用量一体化治理；AI 供应商与模型路由统一管理。',
    tag: '治理',
  },
  {
    title: '安全内建',
    desc: '端侧沙箱（Seatbelt / bwrap 分层防御）、工具权限分级、AI 网关作为模型流量唯一出入口。',
    tag: '安全',
  },
];

// ── 路线图（不挂已裁决关闭项：移动端 / 外网接入 / 音视频会议）──
const ROADMAP: { phase: string; title: string; items: string[] }[] = [
  {
    phase: '近期',
    title: '发布链路与真机验收',
    items: [
      '官网与三平台自动更新上线（macOS 双架构 / Linux / Windows）',
      '首版真机走查收尾：更新升级、生产网关链路、双端体验',
      'Windows 平台安装包联调验证',
    ],
  },
  {
    phase: '中期',
    title: '发布工程化',
    items: [
      '发布流水线 CI 化：三平台矩阵构建、产物签名与发布一键化',
      '灰度发布与版本回退演练',
      '更新源高可用与分发带宽优化',
    ],
  },
  {
    phase: '远期',
    title: 'Agent 能力深化',
    items: [
      '专家库与个人 MCP 面板完善',
      '知识库检索与摄入管线增强',
      '邮箱体验与办公协同场景打磨',
    ],
  },
];

function Header() {
  return (
    <header className="site-header">
      <div className="container header-inner">
        <div className="brand">
          <span className="brand-mark">B</span>
          <span className="brand-name">BaobaoChat</span>
        </div>
        <nav className="site-nav">
          <a href="#features">功能特性</a>
          <a href="#roadmap">路线图</a>
          <a href="#integrate">接入</a>
          <a href="#download" className="nav-cta">
            下载
          </a>
        </nav>
      </div>
    </header>
  );
}

function Hero() {
  return (
    <section className="hero">
      <div className="container">
        <h1>
          让协作更简单
          <br />
          <span className="hero-accent">企业级多 Agent 协作工作台</span>
        </h1>
        <p className="hero-sub">
          聊天 · 文件 · 邮件 · 知识库 · 专家 Agent · Agent 插件 —— 私有化部署，数据留在公司内网。
        </p>
        <div className="hero-actions">
          <a className="btn btn-primary" href="#download">
            下载桌面客户端
          </a>
          <a className="btn btn-ghost" href="#features">
            了解功能
          </a>
        </div>
        <p className="hero-note">桌面端：macOS（双架构）· Linux · Windows ｜ 应用内自动更新</p>
      </div>
    </section>
  );
}

function Features() {
  return (
    <section id="features" className="section">
      <div className="container">
        <h2 className="section-title">功能特性</h2>
        <p className="section-sub">当前版本已落地的核心能力</p>
        <div className="feature-grid">
          {FEATURES.map((f) => (
            <div key={f.title} className="feature-card">
              <span className="feature-tag">{f.tag}</span>
              <h3>{f.title}</h3>
              <p>{f.desc}</p>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}

function Roadmap() {
  return (
    <section id="roadmap" className="section section-alt">
      <div className="container">
        <h2 className="section-title">路线图</h2>
        <p className="section-sub">我们正在建设的方向</p>
        <div className="roadmap-grid">
          {ROADMAP.map((r) => (
            <div key={r.title} className="roadmap-card">
              <span className="roadmap-phase">{r.phase}</span>
              <h3>{r.title}</h3>
              <ul>
                {r.items.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}

/** 单个平台卡片内的历史版本（该平台自己的版本线；可回退下载） */
function PlatformHistory({ history }: { history: PlatformHistoryEntry[] }) {
  if (history.length === 0) return null;
  return (
    <details className="release-notes card-notes">
      <summary>历史版本（{history.length} 个，可回退下载）</summary>
      <div className="history-list">
        {history.map((h) => (
          <div key={h.version} className="history-item">
            <div className="history-head">
              <strong>v{h.version}</strong>
              <span>{formatDate(h.date)}</span>
            </div>
            <ul>
              {h.items.map((d) => (
                <li key={d.file}>
                  {/* 新 tab 下载：安装包直链跨端口/跨域时 download 属性不生效，留在当前页跳转等于跳出官网 */}
                  <a href={d.url} download target="_blank" rel="noopener noreferrer">
                    {d.file}
                  </a>
                  <span className="download-meta"> · {formatSize(d.size)}</span>
                </li>
              ))}
            </ul>
          </div>
        ))}
      </div>
    </details>
  );
}

function DownloadSection() {
  const [info, setInfo] = useState<ReleaseInfo | null | 'loading'>('loading');

  useEffect(() => {
    let alive = true;
    void loadReleaseInfo().then((r) => {
      if (alive) setInfo(r);
    });
    return () => {
      alive = false;
    };
  }, []);

  const groups = info && info !== 'loading' ? groupDownloads(info) : [];
  const published = groups.filter((g) => g.version);
  // 各平台线上版本一致时给一句总的「最新版本」；不一致（各平台独立发版的常态）则卡片各看各的
  const uniform = published.length > 0 && published.every((g) => g.version === published[0].version);

  return (
    <section id="download" className="section">
      <div className="container">
        <h2 className="section-title">下载</h2>
        <p className="section-sub">
          {info && info !== 'loading' && published.length > 0 ? (
            uniform ? (
              <>
                最新版本 <strong>v{published[0].version}</strong>
                {published[0].date ? ` · ${formatDate(published[0].date)} 发布` : ''}
              </>
            ) : (
              '各平台独立发布，以下为各平台当前最新版本'
            )
          ) : (
            '获取各平台安装包'
          )}
        </p>

        {info === 'loading' ? (
          <div className="download-placeholder">正在获取版本信息…</div>
        ) : info === null ? (
          <div className="download-placeholder">
            暂未发布安装包 —— 版本发布后此处将自动展示各平台下载入口。
          </div>
        ) : (
          <>
            <div className="download-grid">
              {groups.map((g) => (
                <div key={g.key} className={`download-card${g.current ? ' download-card--current' : ''}`}>
                  <div className="download-card__head">
                    <h3>{g.title}</h3>
                    {g.current ? <span className="download-badge">推荐</span> : null}
                  </div>
                  {g.version ? (
                    <>
                      <p className="download-card__version">
                        <strong>v{g.version}</strong>
                        {g.date ? <span> · {formatDate(g.date)} 发布</span> : null}
                      </p>
                      <p className="download-hint">{g.hint}</p>
                      <ul className="download-files">
                        {g.items.map((d) => (
                          <li key={d.file}>
                            {/* 同上：新 tab 下载，不把用户带离官网 */}
                            <a href={d.url} download target="_blank" rel="noopener noreferrer">
                              {d.file}
                            </a>
                            <span className="download-meta">
                              {formatSize(d.size)}
                              {d.autoUpdate ? ' · 支持应用内更新' : ' · 手动升级'}
                            </span>
                          </li>
                        ))}
                      </ul>
                      {g.notes ? (
                        <details className="release-notes card-notes">
                          <summary>v{g.version} 更新说明</summary>
                          <pre>{g.notes}</pre>
                        </details>
                      ) : null}
                      <PlatformHistory history={g.history} />
                    </>
                  ) : (
                    <>
                      <p className="download-card__version">
                        <span>暂未发布</span>
                      </p>
                      <p className="download-hint">{g.hint}</p>
                    </>
                  )}
                </div>
              ))}
            </div>
            <p className="download-verify">
              安装包均附 minisign 签名（客户端自动校验）；校验和见各文件 sha256，
              可在下载后自行核对。旧版本安装后启动即提示自动更新，无需手动重装。
            </p>
          </>
        )}
      </div>
    </section>
  );
}

// ── 接入外部智能体（口径=设置·Agent·外部 Agent 接入授权卡，D30）──
const INTEGRATE_STEPS: { title: string; body: ReactNode }[] = [
  {
    title: '安装并登录桌面端',
    body: (
      <>
        外部接入面运行在 <strong>127.0.0.1 本机回环</strong>，随 App 打开自动在线、关闭即下线——
        不暴露到网络，无需部署任何额外服务。
      </>
    ),
  },
  {
    title: '调超时并复制挂载命令',
    body: (
      <>
        在 App 内打开 <strong>设置 → Agent → 外部 Agent 接入</strong>，按三步操作：先把 Claude Code 的 MCP 工具超时调到 10 分钟（agent 一次任务常超其缺省 1 分钟首字节超时），再复制现成挂载命令（token 已带好）。
        手动配置形态如下：
        <code className="step-code">
          # ① 超时 10 分钟：把 env 块合并进 ~/.claude/settings.json，重开 claude 生效
          <br/>&#123;"env": &#123;"MCP_TOOL_TIMEOUT": "600000", "CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT": "600000"&#125;&#125;
          <br /># ② 挂载（全局）
          <br />claude mcp add -s user --transport http bbc http://127.0.0.1:8791/mcp \
          <br /> &nbsp;--header "Authorization: Bearer &lt;本机 token&gt;"
          <br /># ③ 卸载
          <br />claude mcp remove bbc -s user
        </code>
      </>
    ),
  },
  {
    title: '在 Claude Code 里直接用',
    body: (
      <>
        BaobaoChat 的 agent 成为你的子智能体：知识检索、记忆、公司工具
        <strong>按你的账号权限</strong>执行；涉及写操作时审批卡会弹在 App 窗口，确认后继续。
      </>
    ),
  },
];

function IntegrateSection() {
  return (
    <section id="integrate" className="section section-alt">
      <div className="container">
        <h2 className="section-title">接入 Claude Code</h2>
        <p className="section-sub">把 BaobaoChat agent 挂成外部智能体的子智能体 · 三步即用</p>
        <div className="integrate-grid">
          {INTEGRATE_STEPS.map((s, i) => (
            <div key={s.title} className="step-card">
              <span className="step-num">{i + 1}</span>
              <h3>{s.title}</h3>
              <p>{s.body}</p>
            </div>
          ))}
        </div>
        <p className="integrate-note">
          同样支持 zcode 与 bbc CLI（<code>bbc ask "帮我查一下…"</code>）；在 App 内「撤销并重发」token
          可即刻吊销既有接入。会话与审批都在本 App 内完成，外部智能体拿不到你的登录凭证。
        </p>
      </div>
    </section>
  );
}

function Footer() {
  return (
    <footer className="site-footer">
      <div className="container">
        <div className="footer-inner">
          <span>© {new Date().getFullYear()} BaobaoChat · 企业协作工作台</span>
          <span>Baobao 读作「包包」（bāo bāo）· 取自《喜羊羊与灰太狼》里的「包包大人」</span>
          <span>私有化部署 · 数据留在内网 · 内部使用</span>
        </div>
      </div>
    </footer>
  );
}

export function App() {
  return (
    <>
      <Header />
      <main>
        <Hero />
        <Features />
        <Roadmap />
        <DownloadSection />
        <IntegrateSection />
      </main>
      <Footer />
    </>
  );
}
