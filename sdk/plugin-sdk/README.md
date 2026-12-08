# @baobaochat/plugin-sdk

BaobaoChat 插件界面 SDK：`connect()` 一行接上宿主桥，七项能力的友好封装 + hash 路由适配器。
零依赖 ES module（约 6KB），**由插件作者打包进自己的产物**——宿主不做运行时注入（CSP 只放行包内源）。

```html
<script type="module">
  import { connect, createHashHistory } from './vendor/bbc-app.js'; // 打包进产物后相对引用
  const bbc = await connect();
  bbc.applyStyles();

  const route = createHashHistory(bbc, (path) => render(path));
  await route.start();

  bbc.onThemeChange(() => {
    bbc.applyStyles();
    render(route.path);
  });
</script>
```

能力一览：

| API | 对应桥方法 | 说明 |
|---|---|---|
| `bbc.hostContext` / `bbc.bbc` | `ui/initialize` 结果 | 主题、样式变量、落位、插件信息（随通知就地更新） |
| `bbc.applyStyles()` | — | 官方变量 + `--bbc-*` 写回 `:root`；主题变化回调里调它 |
| `bbc.onThemeChange / onRoute / onConnection` | `ui/notifications/*` | 主题语言尺寸 / 宿主侧前进后退 / 连接状态 |
| `bbc.onTeardown` | `ui/resource-teardown` | 销毁前存状态（宿主最多等 2 秒） |
| `bbc.getContext()` | `bbc/getContext` | 当前用户展示字段（无令牌） |
| `bbc.request(method, path, {query,headers,body})` | `bbc/request` target=plugin | 走清单 `ui.api.baseUrl`；委托票由宿主附加，页面拿不到 |
| `bbc.bbc(method, path, …)` | `bbc/request` target=bbc | 主窗口带登录票直调 bbc 接口；只放行清单 `ui.bbcApi.allow` 前缀 |
| `bbc.storage.get/set/delete/keys` | `bbc/storage.*` | 插件级键值（≤64KB/值，按用户+插件隔离） |
| `bbc.navigate(path, replace?)` | `bbc/navigate` | 内部路由同步宿主（nav 改地址；dock 记在 tab 上） |
| `bbc.setTitle(title)` | `bbc/setTitle` | dock = tab 标题；nav = 页面标题条 |
| `bbc.openLink(url)` | `ui/open-link` | 仅 http(s)，经系统浏览器 |
| `bbc.toast(text, level?)` | `bbc/toast` | 宿主轻提示（info/success/warning/error） |
| `createHashHistory(bbc, onChange)` | — | 沙箱里 `pushState` 不可用，hash 赋值替代；自动还原 initialPath / 上次路由 |

已有 MCP Apps 作品迁移：直接用官方 `@modelcontextprotocol/ext-apps` 的 `App`，bbc 方法
经 `app.request({ method: 'bbc/…', params })` 调用即可——线上格式与官方 SDK 同线。
