# 生态应用 OIDC 统一登录与组织目录接入指南

> 适用对象：希望公司同事**用平台账号登录自己的应用**，并（可选）**读取公司组织架构与人员目录**的第三方应用开发者。
> 本文只讲 HTTP 协议本身（原始报文 + `curl`），不假设你使用任何特定语言或框架；任何语言的通用 OIDC 客户端库都可以直接对接。
>
> **本文不绑定任何具体环境。** 文中出现的地址、`client_id`、人名等全部是示例值（`bbc.example.com`、`app.example.com`、`10.0.0.8:8080` 等）。
> 随环境变化的只有两样——`issuer` 与 `client_id`，均由平台管理员提供（§2）；其余端点地址都能从发现文档自动获得（§3.1），请勿写死。
> URL 路径部分（`/oauth2`、`/api/v1/directory/`）是固定的，各环境一致。
>
> 与 [生态应用 MCP 统一身份接入指南](生态应用MCP接入指南.md) 的区别：那条线是「你的应用给用户的智能体提供 MCP 工具」，
> 无需注册应用；本文是「人类用户用平台账号登录你的应用」，需要先登记应用。两条线彼此独立，可只接其一。

---

## 1. 能力一览（先读这张表）

| 能力 | 支持情况 | 说明 |
|---|---|---|
| 登录协议 | **OIDC 授权码模式 + PKCE（S256）** | 唯一支持的授权方式；`response_type=code` |
| 应用类型 | **公共客户端（public client）** | **没有 client_secret**，靠 PKCE 保护；`client_id` 由平台生成 |
| 令牌 | ID Token（JWT）、access token（JWT）、refresh token | 签名算法 **ES256**；有效期见 §3.7 |
| 单点登录 | 支持 | 用户在浏览器里登录过平台后 **7 天内**再登录其它接入应用免输密码 |
| 用户信息 | ID Token 内嵌 + UserInfo 接口 | 姓名、工号、邮箱；`org` scope 另带主部门 |
| 组织目录读取 | 支持（需 `directory.read` scope） | 三个只读接口：组织树、部门成员、人员搜索；**实时、全公司** |
| 后台定时同步组织目录 | 可行，但须借「某个已登录用户」的身份 | 需 `offline_access`；见 §6.4 |
| 单点登出 | 支持 | `end_session` 可结束当前浏览器上的平台登录态并回跳你的应用（`post_logout_redirect_uri` 须为已登记的回调地址），见 §3.9 |
| 无用户在场的机器凭证（client_credentials、服务账号） | **不支持** | SCIM、变更推送、增量同步接口均无 |
| 隐式模式、混合模式、设备码、JWT bearer | **不支持** | 发现文档里可能列出，请勿使用 |
| 令牌内省（introspection） | **不向应用开放** | 判断 access token 是否仍有效，请直接调用目录接口（见 §6.2） |

---

## 2. 接入前：向平台管理员申请

你需要向管理员提供三样东西：

| 你提供 | 说明 |
|---|---|
| 应用名称 | 显示给用户看，例如「报销系统」 |
| 回调地址（redirect URI） | 完整 URL，可多个，**逐字符精确匹配**；规则见 §4 |
| 需要的 scope | 见下表；读取组织目录必须包含 `directory.read` |

管理员在「管理后台 → 登录接入 → 新建接入」里登记后，会给你两样东西：

| 你拿到 | 说明 |
|---|---|
| `issuer` | 平台身份签发方地址，形如 `https://bbc.example.com/oauth2`（内网无 TLS 部署形如 `http://10.0.0.8:8080/oauth2`）。**末尾不带斜杠** |
| `client_id` | 平台生成的应用标识，形如 `bbc-3f9a1c7e2b4d`。**没有 client_secret** |

### 2.1 scope 一览

| scope | 作用 | 是否建议申请 |
|---|---|---|
| `openid` | OIDC 必需，恒包含 | 必选 |
| `profile` | 基础资料（姓名、工号） | 建议 |
| `email` | 邮箱 | 以邮箱建立账号时需要 |
| `offline_access` | 签发 refresh token，用于后台续期 | 需要「用户不在线也能调接口」时**必选** |
| `org` | ID Token / UserInfo 附带**当前用户本人**的工号与主部门 | 需要展示或判断用户部门归属时选 |
| `directory.read` | 允许应用后端调用组织目录接口（§6） | 需要读取组织架构时**必选** |

> **scope 必须先由管理员在应用白名单里放开。** 你在授权请求里申请了、但管理员没放开的 scope，会被平台**静默剔除**——不报错，只是最终令牌里没有它。
> 典型症状：以为申请到了 `directory.read`，调目录接口却返回 403。请核对令牌响应里的 `scope` 字段确认实际生效范围。

### 2.2 开发前自检：先确认平台可达

```bash
curl -s {issuer}/.well-known/openid-configuration
```

> `{issuer}` 代表管理员提供给你的地址，下同。

应返回一段 JSON，其中 `issuer` 必须与管理员给你的地址**完全一致**（协议、域名、端口、路径逐一相同）。若返回的是一段网页（HTML）而不是 JSON，多半是地址写错，或该环境的反向代理没有把 `/oauth2/` 路径转发到平台——请联系管理员。

---

## 3. 统一登录（认证）

### 3.1 端点

所有端点都可以从发现文档读取，推荐你的程序启动时自动获取，不要写死：

| 端点 | 地址 | 用途 |
|---|---|---|
| 发现文档 | `GET {issuer}/.well-known/openid-configuration` | 公开，取下面各端点地址与签名算法 |
| 授权 | `GET {issuer}/authorize` | 把用户浏览器重定向到这里 |
| 令牌 | `POST {issuer}/token` | 授权码换令牌、刷新令牌 |
| 用户信息 | `GET {issuer}/userinfo` | 凭 access token 取用户信息 |
| 公钥 | `GET {issuer}/keys` | JWKS，用于本地验签 |
| 撤销 | `POST {issuer}/revoke` | 主动吊销令牌（RFC 7009） |
| 登出 | `GET {issuer}/end_session` | 退出平台登录态，可回跳你的应用 |

> **注意**：组织目录接口**不在** `issuer` 路径下，而在站点根路径 `/api/v1/directory/...`（见 §6.2）。

### 3.2 整体流程

```
用户浏览器                你的应用                    平台
    │  点击「用平台账号登录」  │                          │
    │──────────────────────►│                          │
    │  302 跳转到授权端点     │  （生成 state、nonce、    │
    │◄──────────────────────│    PKCE verifier/challenge）│
    │  GET /oauth2/authorize?…                          │
    │──────────────────────────────────────────────────►│
    │                 用户在平台页面完成认证（§3.4）       │
    │  302 回调 redirect_uri?code=…&state=…             │
    │◄──────────────────────────────────────────────────│
    │  GET 你的回调地址       │                          │
    │──────────────────────►│  POST /oauth2/token      │
    │                       │─────────────────────────►│
    │                       │  access_token、id_token、 │
    │                       │  refresh_token、expires_in│
    │                       │◄─────────────────────────│
    │  本地验签 ID Token、    │                          │
    │  建立/更新本地会话      │                          │
    │◄──────────────────────│                          │
```

### 3.3 第一步：发起授权

把用户浏览器重定向到（建议同时记录 `state`、`nonce`、`code_verifier` 到当前会话）：

```
GET {issuer}/authorize
    ?response_type=code
    &client_id=bbc-3f9a1c7e2b4d
    &redirect_uri=https://app.example.com/callback
    &scope=openid%20profile%20email%20offline_access%20directory.read
    &state=af0ifjsldkj          （你生成的随机串，原样回传，用于防跨站请求伪造）
    &nonce=n-0S6_WzA2Mj        （你生成的随机串，会写入 ID Token，用于防重放）
    &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM
    &code_challenge_method=S256
```

| 参数 | 必填 | 说明 |
|---|---|---|
| `response_type` | 是 | 只能是 `code` |
| `client_id` | 是 | 管理员给你的应用标识 |
| `redirect_uri` | 是 | 必须与登记的某一条**逐字符一致** |
| `scope` | 是 | 空格分隔，见 §2.1 |
| `state` | 强烈建议 | 平台原样回传 |
| `nonce` | 强烈建议 | 平台写入 ID Token 的 `nonce`，换取后请核对 |
| `code_challenge` | **是** | PKCE，见下；缺失会被拒绝 |
| `code_challenge_method` | 是 | 固定 `S256` |

**PKCE 的生成方式**（与语言无关的算法描述；手工联调可用附录 A 的 `openssl` 命令）：

1. `code_verifier`：43～128 个字符的随机串，只含 `[A-Za-z0-9-._~]`；
2. `code_challenge` = `BASE64URL( SHA256( code_verifier ) )`，**去掉末尾的 `=` 填充**；
3. `code_verifier` 保存在你这一侧，第三步换令牌时才提交。

**不支持的参数**：`prompt=none`（静默登录）会得到 `login_required` 错误；`request` / `request_uri` 不支持。`prompt=login` 与 `max_age` 会被接受但**不会强制重新认证**（平台浏览器登录态有效期内仍免密）。

**授权请求有效期 5 分钟**：用户在平台页面停留超过 5 分钟未完成，页面会提示「请求已过期，请回到应用重新发起登录」。

### 3.4 用户在平台侧会经历什么

平台会显示一个「统一登录」页，写明你的应用名称。根据用户情况，有三种体验：

| 用户情况 | 体验 |
|---|---|
| **这台电脑装了平台桌面端并已登录** | 页面自动唤起桌面端，桌面端弹出确认卡；用户核对页面与卡片上的 6 位确认码一致后点头像确认，桌面端随即自动退到后台（macOS 整体隐藏、Windows 最小化），浏览器自动跳回你的应用 |
| **没装桌面端** | 浏览器可能弹出「是否打开某应用」的提示，**直接取消即可**；在页面上展开「桌面端不在身边？使用工号密码登录」，输入工号与密码，点「登录并授权」后跳回 |
| **这台浏览器 7 天内登录过平台** | 不需要任何操作，直接跳回你的应用（单点登录） |

> 请在你的登录入口旁给用户一句提示，例如「未安装桌面端的同事请在登录页展开『使用工号密码登录』」，可以显著减少求助。
>
> **共享电脑注意**：由于单点登录，若浏览器里残留着上一位同事的平台登录态，这次登录会**直接以上一位同事的身份**通过，且当前没有参数可以强制切换账号。对身份敏感的应用，请在登录页始终显示「当前登录人」，并提供「不是本人？重新登录」入口；用户可在平台桌面端「设置 → 登录与授权」的「浏览器登录会话」里下线这台浏览器上的登录态，也可由你的应用发起 `end_session`（§3.9）清除，或清除浏览器中平台域名的 Cookie 后重试。

### 3.5 第二步：处理回调

**成功**：平台以 302 把浏览器送回你的回调地址：

```
GET https://app.example.com/callback?code=…&state=af0ifjsldkj
```

**失败**：平台同样 302 回调，但带的是错误参数（常见错误码见 §7）：

```
GET https://app.example.com/callback?error=<错误码>&error_description=…&state=af0ifjsldkj
```

若用户一直未操作、请求超过 5 分钟过期，或在桌面端确认卡上连续输错确认码导致请求被作废，平台会停留在自己的页面给出提示，**不会**回调你的应用——你的应用侧应按 `state` 的创建时间自行判定超时（建议略长于 5 分钟）。

回调处理必须做到：

1. 核对 `state` 与第一步保存的一致，不一致直接拒绝；
2. 回调地址**不能要求用户在你的应用里已登录**（此时用户还没登录），也不能被缓存；
3. 授权码**只能使用一次**，且**10 分钟**内有效，收到后立即在**本次请求内**完成第三步；失败就整次重来，不要重试同一个 `code`；
4. 有 `error` 参数时不要继续，记录 `error` 与 `error_description` 并给用户可读的提示。

> 有一类错误**不会**跳回你的应用：当 `redirect_uri` 或 `client_id` 本身不合法时，平台无法确认该把你送到哪里，会直接在平台域名下显示一个 **400 文本错误页**。看到这种页面，先核对你的回调地址登记（§7）。

### 3.6 第三步：换取令牌

由**你的应用后端**发起（不要在浏览器端发起）：

```http
POST {issuer}/token
Content-Type: application/x-www-form-urlencoded

grant_type=authorization_code
&code=SplxlOBeZQQYbYS6WxSbIA
&redirect_uri=https%3A%2F%2Fapp.example.com%2Fcallback
&client_id=bbc-3f9a1c7e2b4d
&code_verifier=dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk
```

| 参数 | 说明 |
|---|---|
| `grant_type` | 固定 `authorization_code` |
| `code` | 回调拿到的授权码 |
| `redirect_uri` | 必须与第一步**逐字符相同** |
| `client_id` | 公共客户端没有 secret，用 `client_id` 标识自己；**不要发送 `client_secret`** |
| `code_verifier` | 第一步保存的原文 |

**成功响应**（HTTP 200）：

```json
{
  "access_token": "eyJhbGciOiJFUzI1NiIsImtpZCI6Ii4uLiIsInR5cCI6IkpXVCJ9…",
  "token_type": "Bearer",
  "expires_in": 900,
  "refresh_token": "kVy7cQ1…（仅当申请了 offline_access 时出现）",
  "id_token": "eyJhbGciOiJFUzI1NiIsImtpZCI6Ii4uLiIsInR5cCI6IkpXVCJ9…",
  "scope": "openid profile email offline_access directory.read"
}
```

**失败响应**为标准 OAuth 错误 JSON，常见：

| HTTP | `error` | `error_description` | 原因 |
|---|---|---|---|
| 400 | `invalid_request` | `PKCE required` | 第一步没带 `code_challenge` |
| 400 | `invalid_request` | `code_verifier required` | 第三步没带 `code_verifier` |
| 400 | `invalid_grant` | `invalid code_verifier` | `code_verifier` 与 `code_challenge` 不匹配 |
| 400 | `invalid_grant` | `redirect_uri does not correspond` | 两次 `redirect_uri` 不一致 |
| 400 | `invalid_grant` | `invalid code` | 授权码无效或已被使用 |
| 401 | `invalid_client` | — | 缺 `client_id` 或 `client_id` 错误 |
| 400 | `unsupported_grant_type` | … | 使用了不支持的授权类型 |

### 3.7 有效期一览

| 凭证 | 有效期 | 说明 |
|---|---|---|
| 授权请求（用户在平台页面的时间） | 5 分钟 | 超时需重新发起 |
| 授权码 | 一次性，**10 分钟** | 换取后立即失效；用户完成授权 10 分钟后未换取同样作废 |
| access token | **15 分钟** | 调用 UserInfo 与目录接口用 |
| ID Token | 1 小时 | 只用于登录时刻的身份确认，不要当会话凭证 |
| refresh token | **30 天，滚动续期** | 每次刷新都会签发新的，旧的同时作废；新的一张从刷新时刻重新计 30 天 |
| 平台浏览器登录态 | 7 天 | 从用户在平台页面登录那一刻起算 |

### 3.8 校验 ID Token

ID Token 是一个 ES256 签名的 JWT。**必须校验**，任何通用 JWT / OIDC 库都能完成；手写校验时的规则如下：

| # | 检查 | 失败含义 |
|---|---|---|
| ① | `header.alg` **等于** `ES256`（用白名单，不要信任令牌里声明的其它算法） | 伪造或算法混淆攻击 |
| ② | 用 `{issuer}/keys`（JWKS）中 `kid` 与 `header.kid` 相同的公钥验签；**`kid` 找不到时重新拉取一次 JWKS 再试** | 平台轮换了签名密钥 |
| ③ | `payload.iss` 与你的 `issuer` **精确相同** | 其它签发方签发的令牌 |
| ④ | `payload.aud` **包含**你的 `client_id` | 发给别的应用的令牌 |
| ⑤ | `payload.exp` 未过期（平台不给时钟容差；若你的库还校验 `iat`，请留 60 秒余量，避免服务器时钟略慢时误拒） | 过期令牌 |
| ⑥ | `payload.nonce` 与第一步生成的 `nonce` 相同 | 重放攻击 |
| ⑦ | （可选）`payload.azp` 等于你的 `client_id` | 同 ④ |

公钥格式（`GET {issuer}/keys`）：

```json
{
  "keys": [
    { "kty": "EC", "crv": "P-256", "x": "…", "y": "…", "kid": "…", "use": "sig", "alg": "ES256" }
  ]
}
```

校验通过后，**以 `sub` 作为该用户在你系统里的唯一键**（见 §3.10）。

### 3.9 续期、撤销与登出

**续期（refresh）**——仅当申请了 `offline_access`：

```http
POST {issuer}/token
Content-Type: application/x-www-form-urlencoded

grant_type=refresh_token
&refresh_token=kVy7cQ1…
&client_id=bbc-3f9a1c7e2b4d
```

响应结构与 §3.6 相同：**新的** access token、新的 ID Token、**新的** refresh token。

三条必须遵守的规则：

1. **旧的 refresh token 用一次就作废**，拿到响应后**立即原子地**保存新值；
2. **串行化刷新**：同一个 refresh token 并发发两次，第二次必然失败（`invalid_grant`）；
3. 可选的 `scope` 参数只能**收窄**范围（必须是原 scope 的子集），否则 `invalid_scope`。

**什么时候令牌会失效**：

| 触发 | 效果 |
|---|---|
| 用户在平台「设置 → 登录与授权 → 已授权应用」里撤销对你的授权 | 你的 refresh token 立即作废；已签发的 access token 立即全面失效——目录接口与 UserInfo 都做吊销校验，撤销后立即 401 |
| 用户修改平台密码，或被管理员禁用 | 该用户在**所有**接入应用的令牌与平台浏览器登录态全部作废 |
| 应用被管理员停用 | 新的授权请求被拒绝；已签发的令牌**立即全部作废**（refresh 续期被拒，access token 调目录接口与 UserInfo 立即 401） |
| 超过 30 天没有任何刷新 | refresh token 过期，需用户重新登录 |
| 你主动调用撤销接口 | 见下 |

收到 `invalid_grant` 时，一律视为「需要用户重新登录」，引导用户重走 §3.3。

**主动撤销**（可选，例如用户在你的应用里点了退出）：

```http
POST {issuer}/revoke
Content-Type: application/x-www-form-urlencoded

token=kVy7cQ1…
&token_type_hint=refresh_token
&client_id=bbc-3f9a1c7e2b4d
```

携带了正确 `client_id` 时始终返回 HTTP 200（即使令牌已失效）；缺失或不匹配的 `client_id` 返回 401。传 refresh token 会连带吊销由它签发的 access token；只传 access token 则仅吊销那一张。

**登出**：应用自己的登出只需**清理你本地的会话**（可顺带调用上面的撤销接口）。

平台另提供 `end_session`，可让用户在**这台浏览器**上退出平台登录态，并回到你的应用：

```
GET {issuer}/end_session
    ?client_id=bbc-3f9a1c7e2b4d
    &post_logout_redirect_uri=https%3A%2F%2Fapp.example.com%2Fcallback%3Flogout%3D1
    &state=xyz
```

规则与效果：

- 请求**至少带 `client_id` 或 `id_token_hint` 之一**（推荐两个都带，`id_token_hint` 用登录时拿到的 ID Token 原文），否则返回 400——不带参数的登出链接等于把「登出任何人」的能力暴露给任意页面；
- 效果一：清除当前浏览器的平台登录态（7 天单点登录的源头，即 §3.4「共享电脑注意」提到的那个登录态）；
- 效果二：吊销该用户在**你的应用**下的 refresh token。**注意只在带 `id_token_hint` 时生效**——只带 `client_id` 时平台不知道是哪个用户，只做效果一；
- **登出后回跳**：带了 `post_logout_redirect_uri` 就 302 回该地址，`state` 原样追加为查询参数。**回跳地址必须是你已登记的回调地址之一**（逐字符精确匹配，与 §4 同一套白名单，不另设登记项）；回跳地址是你回调页上能识别「这是登出回来」的地址即可，例如 `https://app.example.com/callback?logout=1`——登记时把带查询串的完整地址一并登记，回调页按 `logout` 参数分流到「已退出」页而不是去换令牌。未登记的回跳地址返回 400（此时效果一已生效）；
- 不带 `post_logout_redirect_uri` 则落到平台的「已退出登录」提示页；
- 用户在**其它接入应用**里的会话不受影响，所以它不是完整的单点登出。

### 3.10 在你系统里建立账号

- **唯一键用 `sub`**。它是平台内稳定不变的用户标识（一个 UUID 格式的字符串）。**不要**用邮箱或工号做唯一键：邮箱可能为空、可能变更，工号可能被回收重用。
- 用户首次登录时在你系统里按 `sub` 查找，找不到就创建（即时开户，JIT）；之后每次登录按 `sub` 更新姓名、部门等展示字段。
- 邮箱**可能缺失**：用户在平台里没有登记邮箱时，`email` 与 `email_verified` 两个字段都不会出现。如果你的系统必须有邮箱，请把这类用户引导到补录页，而不是直接拒绝登录。
- 权限判断用你自己系统里按 `sub` 存的角色/数据范围，不要依赖平台令牌里的 `scope`。

> 令牌里**没有**角色/权限点，平台 admin 登进你的应用只是一个普通 `sub`。管理员怎么定、SSO-only 还是双轨、本地账号怎么绑平台账号、会话与离职生效——见
> [生态应用对接说明-完整版](生态应用对接说明-完整版.md) §1.12（从 §1.12.1 一页纸起；应用侧设计建议，非契约）。

---

## 4. 回调地址（redirect URI）细则

| 规则 | 说明 |
|---|---|
| **逐字符精确匹配** | 协议、主机、端口、路径、查询串全部相同才算匹配；**不支持通配符** |
| **先登记后使用** | 每一条都要管理员在应用白名单里登记；多环境（开发/测试/生产）各自的地址分别登记 |
| **`http` 与 `https` 都接受** | 包括 `http://localhost:端口` 与内网 IP；生产环境请使用 `https` |
| **不支持自定义 scheme** | 如 `myapp://callback` 会被拒绝；移动端 / 桌面应用请改用回环地址（`http://127.0.0.1:端口/回调路径`，端口固定） |
| **两次必须一致** | 授权请求与换令牌时的 `redirect_uri` 必须完全相同 |
| **现有查询串会保留** | 若登记的地址自带查询参数，平台会把 `code`、`state` 追加进去 |
| **回调地址不要复用** | 不要把回调设为首页或任何需要登录的页面；它应当是一个轻量端点，收到后立即换令牌再跳转 |

回调地址变更（换域名、加环境）时联系管理员编辑应用登记，改动即时生效，`client_id` 不变。

---

## 5. 获取用户信息

### 5.1 ID Token 与 UserInfo 的内容

ID Token 的载荷（`payload`）示例如下，UserInfo 接口返回的字段与之基本相同（少了 `aud`、`nonce`、`at_hash` 等协议字段）：

```json
{
  "iss": "https://bbc.example.com/oauth2",
  "sub": "01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7a",
  "aud": ["bbc-3f9a1c7e2b4d"],
  "azp": "bbc-3f9a1c7e2b4d",
  "client_id": "bbc-3f9a1c7e2b4d",
  "exp": 1764490000, "iat": 1764486400, "auth_time": 1764486390,
  "nonce": "n-0S6_WzA2Mj",
  "amr": ["pwd"],
  "at_hash": "…", "c_hash": "…",
  "name": "张三",
  "preferred_username": "E10023",
  "email": "zhangsan@example.com",
  "email_verified": true,
  "employee_no": "E10023",
  "department_id": "7",
  "department_name": "平台组",
  "department_path": "研发中心/平台组"
}
```

| 字段 | 类型 | 何时出现 | 含义 |
|---|---|---|---|
| `sub` | 字符串 | 总是 | 用户唯一标识 |
| `name` | 字符串 | 总是 | 显示姓名 |
| `preferred_username` | 字符串 | 总是 | 工号 |
| `email` / `email_verified` | 字符串 / `true` | 用户邮箱非空时 | 邮箱及其已核实标记 |
| `employee_no` | 字符串 | 申请了 `org` 且工号非空 | 工号 |
| `department_id` | 字符串 | 申请了 `org` 且用户已挂部门 | **主部门** ID，与目录接口的部门 `id` 同一体系 |
| `department_name` | 字符串 | 同上 | 主部门名称 |
| `department_path` | 字符串 | 同上 | 主部门名称链，如 `研发中心/平台组` |
| `amr` | 字符串数组 | 总是 | 认证方式：`pwd`（工号密码）或 `desktop-confirm`（桌面端确认） |
| `auth_time` | 数字 | 总是 | 用户完成认证的时间戳 |

几点说明：

- `department_*` 只给**当前用户本人的主部门**（一人多部门时只出主部门），且是**签发时刻的快照**——用户调岗后，要等下次登录或刷新才更新。需要完整组织架构请用目录接口（§6）。
- 当前版本 `name`、`preferred_username`、`email` 不按 `profile` / `email` scope 区分下发：只要用户有值就会返回。
- `aud` 以**数组**形式出现（只有一个元素）。若你使用的库期望字符串，这属于标准允许的两种写法，主流库都能兼容。

### 5.2 UserInfo 接口

access token 未过期时，可随时重新获取用户信息（例如登录很久之后需要刷新展示字段）：

```bash
curl -s {issuer}/userinfo \
  -H "Authorization: Bearer <access_token>"
```

返回 §5.1 的字段（JSON）；缺少或无法验签的令牌返回 HTTP 401。

---

## 6. 组织目录读取与同步

### 6.1 先分清两种「组织信息」

| | `org` scope（§5） | `directory.read`（本章） |
|---|---|---|
| 给谁的信息 | **只有当前登录用户本人**的主部门 | **全公司**的组织树与全部人员 |
| 新鲜度 | 登录时刻的快照 | 每次调用都是实时数据 |
| 获取方式 | 随 ID Token / UserInfo 下发 | 应用后端持 access token 调接口 |
| 适用 | 「你是哪个部门的」展示、按部门做入口判断 | 通讯录、审批流选人、组织架构同步到本地 |

### 6.2 接口与鉴权

> **地址在站点根路径下，不在 `issuer` 下。** 站点根地址 = `issuer` 去掉末尾的 `/oauth2`。
> 例：`issuer` 为 `https://bbc.example.com/oauth2`，则目录接口为 `https://bbc.example.com/api/v1/directory/...`。

| 接口 | 返回 |
|---|---|
| `GET /api/v1/directory/depts` | **整棵组织树**（嵌套），一次返回全部 |
| `GET /api/v1/directory/depts/{部门id}/users` | 该部门的**直接成员**（不含下级部门），不分页 |
| `GET /api/v1/directory/users/search?q=关键词` | 按工号 / 姓名 / 邮箱模糊搜索，最多 20 条，附主部门 |

三个接口的鉴权方式相同：

```http
GET /api/v1/directory/depts
Authorization: Bearer <access_token>
```

要求这张 access token 签发时包含 `directory.read`（见 §2.1）。平台在服务端校验令牌签名、是否过期、是否被吊销——你**不需要**在调用前自行验签，但要负责在过期前刷新（§3.9）。

**成功响应**统一为 `{ "code": 0, "data": { "items": [...] }, "trace_id": "…" }`，数据在 `data.items`。

**失败响应**为 `{ "code": 非0, "message": "…", "trace_id": "…" }`：

| HTTP | `code` | 含义 | 处置 |
|---|---|---|---|
| 401 | 1004 | 没带令牌、令牌伪造、已吊销 | 重新登录 |
| 401 | 1003 | 令牌已过期 | 用 refresh token 续期后重试 |
| 403 | 2001 | 令牌有效但没有 `directory.read` | 找管理员放开 scope，再让用户重新登录 |
| 400 | 9001 | 部门 id 非法，或 `q` 为空 | 修正请求 |

### 6.3 三个接口的返回结构

**组织树** `GET /api/v1/directory/depts`（示例为示意数据，字段名以实际返回为准）：

```json
{
  "code": 0,
  "data": {
    "items": [
      {
        "id": "1", "name": "研发中心", "sort": 1, "path": "/1/", "name_path": "研发中心",
        "children": [
          {
            "id": "7", "parent_id": "1", "name": "平台组", "sort": 1,
            "path": "/1/7/", "name_path": "研发中心/平台组"
          }
        ]
      }
    ]
  },
  "trace_id": "…"
}
```

| 字段 | 说明 |
|---|---|
| `id` / `parent_id` | 部门 ID（字符串形式的数字，**稳定不变**，改名不改 ID）；根部门没有 `parent_id` |
| `name` | 部门名称 |
| `sort` | 同级排序号，按升序展示 |
| `path` | 物化路径，形如 `/1/7/23/`，由祖先 ID 依次拼接；判断「A 是否 B 的下级」只需看前缀 |
| `name_path` | 名称链，形如 `研发中心/平台组`，可直接用于展示 |
| `children` | 子部门数组，递归结构；没有子部门时不出现 |

**部门成员** `GET /api/v1/directory/depts/7/users`：

```json
{ "code": 0, "data": { "items": [
  { "uid": "01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7a", "name": "张三", "employee_no": "E10023", "email": "zhangsan@example.com", "is_primary": true },
  { "uid": "01952f6a-8d4e-7aa1-b2c3-4d5e6f708192", "name": "李四", "employee_no": "E10024", "email": "lisi@example.com", "is_primary": false }
] }, "trace_id": "…" }
```

`uid` 与 ID Token 里的 `sub` 是同一标识。`is_primary=true` 表示该部门是这个人的主部门；`employee_no`、`email` 为空时不出现。

**人员搜索** `GET /api/v1/directory/users/search?q=张`：

```json
{ "code": 0, "data": { "items": [
  { "uid": "01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7a", "name": "张三", "employee_no": "E10023", "email": "zhangsan@example.com",
    "dept_id": "7", "dept_name": "平台组", "dept_path": "研发中心/平台组" }
] }, "trace_id": "…" }
```

`q` 必填，匹配工号、姓名、邮箱三者的包含关系（**不匹配拼音**），按用户 ID 升序最多返回 20 条。`dept_*` 三项是该用户的主部门，未挂部门时不出现。

### 6.4 同步机制怎么做

平台**没有**「推送给应用」或「增量拉取」的机制，组织数据只能由你的应用**主动拉取**。按需选择下面两种方式之一或组合。

#### 方式 A：按需实时读取（默认推荐）

在「正需要」的时刻读取，不落库或只做短时缓存：

- 用户登录后，用他本次的 access token 调 `depts` 取组织树，渲染部门选择器；
- 选人场景调 `users/search` 实时反查。

要点：

- access token 只有 15 分钟有效，若用户会话超过 15 分钟且你还要调目录接口，必须先走 §3.9 的续期；
- 接口返回的是**全公司**数据，不随调用者而缩小；「谁能看到哪些部门」的控制要在你的应用里做；
- 建议对组织树做 5～15 分钟的短时缓存，避免每次页面刷新都拉全树。

#### 方式 B：后台定时全量同步（通讯录、审批流等需要本地库的场景）

本质是：**用「某个真实用户」的长期凭证，代替没有的机器凭证**，在后台定时把全量组织数据拉到本地。

**前提**

1. 应用申请了 `offline_access` 与 `directory.read`；
2. 至少有一名用户在你应用里登录过一次，并且你保存了他那次得到的 refresh token（加密存储）；
3. 该用户没有撤销授权、没有改密、未被禁用，且 30 天内至少刷新过一次。

**每次同步的步骤**

```
① 取出保存的 refresh token
       │  若已失效 → 中止本次同步，并提示「需要有人重新登录应用」
       ▼
② POST /oauth2/token（grant_type=refresh_token）
       │  → 新的 access_token、新的 refresh_token
       │  → 立刻原子保存新 refresh_token（旧的已作废）
       ▼
③ GET /api/v1/directory/depts
       │  → 组织树；递归展开，得到全部部门 ID 列表
       ▼
④ 对每个部门：GET /api/v1/directory/depts/{id}/users
       │  → 汇总得到完整的「人员 ↔ 部门」关系（含 is_primary）
       ▼
⑤ 在一个本地事务里整体替换：
       • 部门：按 id 新增/更新；本次未出现的 id 视为已删除
       • 人员：按 uid 新增/更新；未在任何部门出现的 uid 视为已离开
       • 关系：全量删除后重建
       ▼
⑥ 记录同步时间与结果；失败则保留上一份数据不动
```

**必须知道的限制与对策**

| 限制 | 影响 | 对策 |
|---|---|---|
| 同步身份是「某个具体用户」 | 该用户撤销授权、改密、被禁用，或 30 天未刷新，同步即中断 | 保存**多名**用户的 refresh token，择一可用者使用；中断时通知管理员让人重新登录一次应用 |
| **没有增量** | 每次都是全量：1 次取树 + N 次取成员（N=部门数） | 部门数不多时开销可接受；控制频率（如每 1～6 小时一次）并避开工作时间 |
| **没有变更通知** | 两次同步之间的调岗、入职不会体现 | 登录时顺带触发一次；对实时性敏感的场景改用方式 A |
| **停用账号被过滤** | 成员接口与人员搜索只返回**启用**账号，离职 / 禁用的人不再出现；全量同步会把他们从你的本地库清掉（方式 B 第⑤步「未出现的 uid 视为已离开」） | 应用需要保留离职人员历史归属的，本地不要硬删，改打「已停用」标记 |
| 未挂部门的用户拿不到 | 这类用户不属于任何部门，而搜索接口必须带关键词，无法枚举 | 与平台管理员确认是否有此类用户及其处理方式 |
| 成员接口不分页 | 大部门一次返回全部 | 一次读取即可，注意超时设置放宽 |
| 部门成员只含直接成员 | 下级部门的人不在其中 | 需要整棵子树的人，就遍历子树逐个取并集 |
| 部门改名不改 ID | 用 `name` 做键的本地数据会错位 | 本地一律以 `id`、`uid` 为键，名称只作展示 |

> 如果这些限制对你的场景不可接受（例如必须有不依赖任何具体用户的机器凭证，或必须实时感知组织变更），请先与平台管理员沟通，**不要**基于自行推测的接口形态开发。

---

## 7. 排障速查

**登录阶段**

| 现象 | 原因 | 处置 |
|---|---|---|
| 平台域名下显示 400 纯文本页，没有跳回应用 | `redirect_uri` 未登记或与登记值不一致；用了自定义 scheme；或 `client_id` 写错 | 逐字符核对回调地址（含末尾斜杠、端口、查询串）与 `client_id`；找管理员核对登记 |
| 回调收到 `error=server_error` | 应用已被管理员停用 | 找管理员确认应用状态并重新启用 |
| 回调收到 `error=login_required` | 使用了 `prompt=none` | 去掉该参数 |
| 回调收到 `error=unauthorized_client` | `response_type` 不是 `code` | 改为 `code` |
| 回调收到 `error=invalid_request`，描述提到 scope | 没带 `scope` | 补上，至少 `openid` |
| 换令牌返回 `invalid_client`（401） | 没带 `client_id` | 补上 `client_id` |
| 换令牌返回 `unsupported_grant_type` | 用了 `client_credentials` 等不支持的类型 | 改用授权码模式 |
| 页面提示「请求已过期」 | 用户在平台页面停留超过 5 分钟 | 让用户回到应用重新发起 |
| 登录后显示的是别人的账号 | 浏览器残留他人的平台登录态（共享电脑） | 见 §3.4「共享电脑注意」 |
| ID Token 验签失败 | 库不支持 ES256；`kid` 未命中；`iss` / `aud` 不符 | 确认库支持 ES256；重拉 JWKS；核对 issuer 与 `client_id` 配置 |
| ID Token 因 `iat` 被拒 | 你的服务器时钟偏慢，而平台不给时钟容差 | 校时，或给 `iat` 校验留 60 秒余量 |

**令牌阶段**

| 现象 | 原因 | 处置 |
|---|---|---|
| 响应里没有 `refresh_token` | 没申请 `offline_access`，或管理员未放开 | 找管理员放开后让用户重新登录 |
| 申请了 `directory.read` / `org`，但响应 `scope` 里没有 | 管理员未在应用白名单里放开 | 找管理员放开后让用户重新登录 |
| 刷新返回 `invalid_grant` | refresh token 已用过、已撤销、已过期，或用户改密 | 引导用户重新登录 |
| 刷新偶发失败 | 并发刷新，旧 token 已被另一次请求用掉 | 串行化刷新（§3.9） |
| UserInfo 返回 401 | access token 缺失、过期、签名不符，或已被吊销（撤销授权 / 改密 / 应用停用） | 过期就续期；被吊销则引导用户重新登录 |

**目录接口阶段**

| 现象 | 原因 | 处置 |
|---|---|---|
| 返回 HTML 或 404 | 地址拼错：目录接口在站点根 `/api/v1/...`，不在 `/oauth2/` 下 | 按 §6.2 拼接地址 |
| 403 / `code=2001` | 令牌有效但没有 `directory.read` | 见上方「scope 里没有」 |
| 401 / `code=1003` | access token 过期（超过 15 分钟） | 先续期再调用 |
| 401 / `code=1004` | 令牌被吊销（用户撤销授权 / 改密） | 重新登录 |
| 搜不到明明存在的人 | `q` 匹配工号 / 姓名 / 邮箱，不匹配拼音；或结果超过 20 条 | 换关键词；缩小范围 |
| 部门里找不到某同事 | 该同事挂在下级部门，或未挂任何部门 | 遍历子树；见 §6.4 限制表 |

---

## 8. 使用通用 OIDC 库时的配置清单

任何符合标准的 OIDC 客户端库都应能对接。配置时对照下表：

| 配置项 | 填什么 |
|---|---|
| issuer / base URL / authority | 管理员给的 `issuer`（不带末尾斜杠） |
| client ID | `client_id` |
| client secret | **留空**；选择「public client」「PKCE」「token endpoint auth method = none」之类的选项 |
| redirect URI | 你登记的回调地址之一 |
| scopes | `openid` 加上你需要的项（§2.1） |
| response type / mode | `code` / `query` |
| PKCE | 开启，方法 `S256`（必须） |
| 令牌签名算法 | 允许 `ES256` |
| 自动发现（discovery） | 开启，地址 `{issuer}/.well-known/openid-configuration` |
| 单点登出 / end session | 可开启：请求须带 `client_id` 或 `id_token_hint`；`post_logout_redirect_uri` 填你已登记的回调地址之一（见 §3.9） |

常见需要留意的库行为：

- **scope 校验**：有的库会拿发现文档里的 `scopes_supported` 校验你填的 scope。平台发现文档只列标准 scope，**不含 `org` 与 `directory.read`**，但它们确实可用——请关闭这类严格校验，或把这两个加进允许列表。
- **算法默认值**：不少库默认只接受 RS256，需要显式加入 `ES256`。
- **`aud` 形态**：平台输出为数组（§5.1）。
- **令牌端点认证**：库若默认发送 `client_secret` 或 Basic Auth，请改为「无认证 + 表单 `client_id`」。
- **隐式补 `prompt=consent`**：为 `offline_access` 自动附带 `prompt=consent` 的库可以正常工作，平台接受该值。

---

## 9. 安全清单

- [ ] `state` 每次随机生成并在回调核对
- [ ] `nonce` 每次随机生成并在 ID Token 中核对
- [ ] PKCE `code_verifier` 每次随机生成，与当前会话绑定
- [ ] ID Token 验签：算法白名单 `ES256`、`iss`、`aud`、`exp` 四项齐全
- [ ] 用户唯一键使用 `sub`
- [ ] 换令牌、续期只在后端进行；access token 与 refresh token 不暴露给浏览器端代码
- [ ] refresh token 加密存储；刷新串行化并原子替换
- [ ] 目录接口返回全公司数据，展示前在你的应用内做好可见范围控制
- [ ] 应用登出清理本地会话；如需一并结束平台登录态，调用 `end_session` 并带 `client_id` + `id_token_hint`（要回跳应用就带 `post_logout_redirect_uri`，须为已登记回调地址）
- [ ] JWKS 按 `kid` 缓存，未命中时重拉一次

**诚实说明安全边界**：ID Token 与 access token 都是离线可验的 JWT，你在本地只能验证「确实由平台签发且未过期」，**无法感知它是否已被吊销**。平台在目录接口与 UserInfo 上都做吊销校验——撤销授权或改密后，已签发的 access token 立即被拒；但这只在你实际调用平台接口时才暴露，本地验签通过的令牌无法提前感知吊销。而你应用自己的会话完全不受平台吊销影响——用户在平台撤销授权或改密后，他在你应用里已建立的会话仍然有效，直到你本地的会话过期或用户主动登出。对安全要求高的应用，请缩短本地会话时长。

---

## 附录 A：不经任何库，手工走通全流程

适用于快速验证环境与登记信息是否正确。需要一个终端和一台能打开浏览器的电脑。

```bash
# 以下均为示例值，请整体替换成管理员提供给你的信息
ISSUER=https://bbc.example.com/oauth2
CLIENT_ID=bbc-3f9a1c7e2b4d
REDIRECT_URI=https://app.example.com/callback     # 须已登记
SITE=https://bbc.example.com                       # 站点根地址 = $ISSUER 去掉末尾的 /oauth2

# 0. 平台可达性
curl -s "$ISSUER/.well-known/openid-configuration" | head -c 400

# 1. 生成 PKCE 与 state / nonce
VERIFIER=$(openssl rand -hex 32)                 # 64 个字符，满足 43~128 的要求
CHALLENGE=$(printf '%s' "$VERIFIER" | openssl dgst -sha256 -binary \
            | openssl base64 | tr '+/' '-_' | tr -d '=')
STATE=$(openssl rand -hex 16); NONCE=$(openssl rand -hex 16)

# 2. 在浏览器打开下面的地址，完成登录；登录后浏览器会跳到你的回调地址
#    （redirect_uri 须整体做 URL 编码：https://app.example.com/callback
#      → https%3A%2F%2Fapp.example.com%2Fcallback）
#    ⚠ 下面 echo 里的 redirect_uri 是手工编码后写死的：改了上面的 REDIRECT_URI 后，这里也要同步替换
#    若回调地址尚不可用，直接从浏览器地址栏复制 code 参数即可
echo "$ISSUER/authorize?response_type=code&client_id=$CLIENT_ID&redirect_uri=https%3A%2F%2Fapp.example.com%2Fcallback&scope=openid%20profile%20offline_access%20directory.read&state=$STATE&nonce=$NONCE&code_challenge=$CHALLENGE&code_challenge_method=S256"

# 3. 用 code 换令牌（把 CODE 换成上一步得到的值）
curl -s "$ISSUER/token" \
  -d grant_type=authorization_code \
  -d code=CODE \
  -d redirect_uri="$REDIRECT_URI" \
  -d client_id="$CLIENT_ID" \
  -d code_verifier="$VERIFIER"

# 4. 取用户信息
curl -s "$ISSUER/userinfo" -H "Authorization: Bearer <access_token>"

# 5. 读组织树（注意：在站点根地址下，不在 issuer 下）
curl -s "$SITE/api/v1/directory/depts" -H "Authorization: Bearer <access_token>"

# 6. 解开 ID Token 的载荷看一眼（不验签，仅调试用）
echo '<id_token>' | cut -d. -f2 | tr '_-' '/+' | awk '{ l=length($0)%4; if(l==2) print $0"=="; else if(l==3) print $0"="; else print $0 }' \
  | base64 -d 2>/dev/null; echo
```

第 2 步中若回调地址只是一个占位、没有真实端点接收，浏览器会显示「无法访问」，这没关系——地址栏里已经带着 `code` 与 `state`，复制出来用于第 3 步即可（请在 5 分钟内完成，且每个 `code` 只能用一次）。

---

## 附录 B：给平台管理员的备忘

- 应用登记入口：管理后台 → 登录接入。登记项为应用名称、回调地址（每行一个，精确匹配）、scope 白名单。编辑即时生效，`client_id` 恒定。
- 支持删除接入（不可恢复）：删除后该应用立即无法登录，全部用户对它的授权与已签发令牌一并清除；删除动作进平台管理审计。
- `issuer` 是部署时配置的对外地址（环境变量 `BBC_OIDC_ISSUER`），必须与用户浏览器实际访问平台的地址一致，否则用户无法完成登录。
- **反向代理必须把 `/oauth2/` 整个子路径转发到平台服务端**（与 `/api/` 同一后端）。只转发 `/api/` 的配置会让登录页、令牌、公钥全部落到别的服务上。
- 用户可在平台桌面端「设置 → 登录与授权」里查看与撤销对各应用的授权（「已授权应用」），并下线自己的浏览器登录态（「浏览器登录会话」）。
- 用户改密或被禁用时，其所有接入应用的令牌会全部失效。

---

相关阅读：若你的应用还想给用户的智能体提供 MCP 工具，见 [生态应用 MCP 统一身份接入指南](生态应用MCP接入指南.md)。

> 需要一份**可整篇转发给对接方**的自包含版本（SSO 登录 + MCP 验签合在一份、含现场参数与
> 框架示例）：[生态应用对接说明-完整版](生态应用对接说明-完整版.md)。契约同源，改一处须同步另一处。
