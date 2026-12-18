/**
 * 走查夹具（2026-12-03，左栏「消息」徽标常驻未读 + 任务栏角标接线）：挂**真实** MainLayout
 * （初始路由 /agent——正是报修场景「用户停在 Agent 工作台收到新消息」），window.fetch 换桩
 * （/convs 返回 2 个会话：A 未读 2 / B 未读 1；其余端点空壳）、harness-fake-tauri 记录
 * win_set_badge 调用。断言写进 #log（✅/❌）。
 *   S1 MainLayout 常驻灌水：不进聊天页 convs 也有数据、徽标显示 3（修复前=恒 0）
 *   S2 停在 /agent 收到 B 会话新消息：徽标 3→4 即时更新（appendIncoming = wsEvents
 *      msg.new 处理器的 store 入口）
 *   S3 角标接线：fake IPC 收到 win_set_badge 序列 [0,3,4]（挂载 0 → 灌水 3 → 新消息 4）
 *   S4 99+ 封顶显示（antd overflowCount）+ 活跃会话不计数回归
 *   S5 通知未读并入角标（2026-12-28 口径「消息与通知都算」）：消息 4 + 通知 2 → 角标 6
 */
import './harness-fake-tauri';
import { installFakeTauri, calls } from './harness-fake-tauri';
installFakeTauri();

import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { MainLayout } from './app/MainLayout';
import { useImStore } from './features/im/store/im';
import { useAuthStore } from './features/auth/store/auth';
import type { AuthUser } from './features/auth/api/auth';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** 按条件轮询（后台页定时器节流，不用固定 sleep 硬等） */
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(50);
  return cond();
};
const ok = (c: boolean) => (c ? '✅' : '❌');

/* ── fetch 桩：/convs 两会话（A 未读 2 / B 未读 1）+ 其余端点空壳 ── */
const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
const conv = (id: string, name: string, unread: number, latestSeq: number) => ({
  id,
  type: 1,
  name,
  latestSeq,
  lastMsgDigest: `会话 ${name} 的最新消息`,
  lastMsgTs: Date.now() - 60_000,
  memberCount: 2,
  status: 1,
  my: { pinned: false, mute: false, draft: '', readSeq: latestSeq - unread, unreadBadge: unread, mentionUnread: false },
});
const SRV_CONV_A = conv('conv-a', '张三', 2, 10);
const SRV_CONV_B = conv('conv-b', '李四', 1, 5);
/** 服务端未读通知数（S5 改值后失效 query 验证角标并入） */
let srvNotifCount = 0;
window.fetch = (async (input: RequestInfo | URL) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  const path = u.pathname;
  if (path.endsWith('/api/v1/convs')) {
    return envelope({ items: [SRV_CONV_A, SRV_CONV_B], has_more: false });
  }
  if (path.endsWith('/api/v1/presences')) return envelope({ items: [{ uid: 'u-me', status: 'online' }] });
  if (path.endsWith('/api/v1/notifications/unread_count')) return envelope({ count: srvNotifCount });
  // 其余（updater 检查等）一律空壳成功
  return envelope(null);
}) as typeof window.fetch;

/* ── 探针 ── */
const navBadge = (menuId: string): string | null => {
  // rc-menu 会给 data-menu-id 加 uuid 前缀（rc-menu-uuid-…-/im），用后缀匹配
  const li = document.querySelector(`li[data-menu-id$="-${menuId}"]`);
  return li?.querySelector('.ant-badge-count')?.textContent ?? null;
};
const badgeCalls = () => calls.filter((c) => c.cmd === 'win_set_badge').map((c) => c.args.count as number);
let seq = 100;
/** 模拟服务端 msg.new 推送到达（wsEvents msg.new 处理器的 store 入口） */
const incoming = (convId: string) => {
  useImStore.getState().appendIncoming({
    msgId: 'm' + ++seq,
    convId,
    seq,
    clientMsgId: 'c' + seq,
    senderId: 'peer',
    senderName: '对方',
    type: 'text',
    body: { text: `推送消息 ${seq}` },
    status: 1,
    ts: Date.now(),
  });
};

async function runAll() {
  // 登录态（MainLayout 读 user 渲染头像/管理项）
  const me: AuthUser = { uid: 'u-me', name: '走查员', perms: [] };
  useAuthStore.setState({ user: me, token: 'harness-token' });

  // S1 常驻灌水：不进聊天页，convs 也应从 /convs 查询落 store、徽标显示 3
  const hydrated = await until(() => useImStore.getState().convs.length === 2);
  const s1Badge = await until(() => navBadge('/im') === '3');
  log(`S1 常驻灌水：convs=${useImStore.getState().convs.length} ${ok(hydrated)} · 停在 /agent 徽标显示 3 ${ok(s1Badge)}（实际=${navBadge('/im')}）`);

  // S2 停在 /agent 收到 B 会话新消息：3→4 即时
  incoming('conv-b');
  const s2 = await until(() => navBadge('/im') === '4');
  log(`S2 非活跃会话新消息：徽标 3→4 ${ok(s2)}（实际=${navBadge('/im')}）`);

  // S3 角标接线：fake IPC win_set_badge 序列（挂载 0 → 灌水 3 → 新消息 4）
  const seq3 = badgeCalls();
  log(`S3 角标接线：win_set_badge 调用序列 [${seq3.join(',')}] ${ok(seq3.join(',') === '0,3,4')} · 最后=4 ${ok(seq3[seq3.length - 1] === 4)}`);

  // S5 通知未读并入角标（口径：消息未读 + 通知未读，含待处理邀请）
  srvNotifCount = 2;
  void queryClient.invalidateQueries({ queryKey: ['im', 'notifications', 'badge'] });
  const s5 = await until(() => badgeCalls().at(-1) === 6);
  log(`S5 通知计入角标：消息 4 + 通知 2 → ${badgeCalls().at(-1)} ${ok(s5)}`);

  // S4 活跃会话不计数（store 既有语义回归）+ antd 99+ 封顶显示
  useImStore.getState().setActiveConv('conv-a');
  incoming('conv-a');
  await sleep(300);
  const stillFour = navBadge('/im') === '4';
  // 抬到 100+：导航徽标显 99+（antd overflowCount）
  useImStore.getState().setConvs([
    { ...SRV_CONV_A, my: { ...SRV_CONV_A.my, unreadBadge: 60 } } as never,
    { ...SRV_CONV_B, my: { ...SRV_CONV_B.my, unreadBadge: 50 } } as never,
  ]);
  const capped = await until(() => navBadge('/im') === '99+');
  log(`S4 回归：活跃会话来消息不计未读 ${ok(stillFour)} · 110 未读显 99+ ${ok(capped)}（实际=${navBadge('/im')}）`);

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void sleep(400).then(runAll);
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter initialEntries={['/agent']}>
            <Routes>
              <Route element={<MainLayout />}>
                <Route path="/agent" element={<div style={{ padding: 24 }}>Agent 工作台占位（走查：徽标在非消息页也应更新）</div>} />
                <Route path="/im" element={<div style={{ padding: 24 }}>消息页占位</div>} />
              </Route>
            </Routes>
          </MemoryRouter>
        </QueryClientProvider>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

const root = createRoot(document.getElementById('root')!);
root.render(<AutoRun />);
