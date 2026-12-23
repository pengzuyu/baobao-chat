#!/usr/bin/env bash
# =============================================================================
# gen-k8s-package.sh —— K8s 部署包组装（2026-11-23；CI 与本地通用）
#
# 与 gen-deploy-package.sh（compose 档）并列：
#   compose 档 = 单 VM，栈内 pg/redis/rustfs + nginx-lb 单入口
#   K8s 档     = 集群，helm chart 管 app + deps 清单管依赖 + web 镜像做唯一入口
#
# 产物：<OUT>/baobaochat-k8s-v<ver>.tar.gz
#   ├── INSTALL-K8S.md           从零到跑通的分步操作（含预生成凭据）
#   ├── images/bbc-app-<ver>.tar.gz   服务端镜像（load 后推私服）
#   ├── images/web-<ver>.tar.gz       接入层镜像（官网+更新源+入口代理）
#   ├── chart/bbc-<chartver>.tgz      helm chart
#   ├── deps/*.yaml                   命名空间/PG/RustFS/建桶/web 入口
#   └── values-k8s.example.yaml       helm values（预填私服地址与随机凭据）
#
# 用法：
#   BBC_K8S_VERSION=0.1.4 bash scripts/release/gen-k8s-package.sh
# 环境变量：
#   BBC_K8S_VERSION   必填，版本标签（镜像 tag 与 values.imageTag）
#   BBC_REGISTRY      可选，私服前缀（默认读 scripts/release/.registry.local，缺省为示例占位）
#   BBC_NODE_IP       可选，节点对外 IP 占位（默认 <NODE_IP>，部署时替换）
#   BBC_DEPLOY_OUT    可选，产物目录（默认 dist）
#
# 前置（CI/本地约定）：
#   dist/images/bbc-app-<ver>.tar.gz   服务端镜像
#   dist/images/web-<ver>.tar.gz       接入层镜像（见 deploy/k8s/baobao-chat/web-image）
#   website/dist/                       官网构建产物
#   helm 命令可用
# =============================================================================
set -euo pipefail

VER="${BBC_K8S_VERSION:?BBC_K8S_VERSION 必填（如 0.1.4）}"

# 私服前缀：优先环境变量 BBC_REGISTRY；其次本地文件 scripts/release/.registry.local
# （不入库，.gitignore 的 *.local 已覆盖）；最后用示例占位。
# 内部构建只需把真实私服前缀写进本地文件，无需改本脚本。
REGISTRY_LOCAL="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/.registry.local"
if [ -z "${BBC_REGISTRY:-}" ] && [ -f "$REGISTRY_LOCAL" ]; then
  BBC_REGISTRY="$(tr -d '[:space:]' < "$REGISTRY_LOCAL")"
fi
REGISTRY="${BBC_REGISTRY:-registry.example.internal/baobaochat}"
NODE_IP="${BBC_NODE_IP:-<NODE_IP>}"
BUNDLE="${BBC_BUNDLE_IMAGES:-0}"
OUT="${BBC_DEPLOY_OUT:-dist}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PKG="$OUT/baobaochat-k8s-v$VER"

for f in "$OUT/images/bbc-app-$VER.tar.gz" "$OUT/images/web-$VER.tar.gz"; do
  [ -f "$f" ] || { echo "[gen-k8s-package] 缺镜像包 $f" >&2; exit 1; }
done
command -v helm >/dev/null 2>&1 || { echo "[gen-k8s-package] 缺 helm 命令（打 chart 包用）" >&2; exit 1; }

rm -rf "$PKG"
mkdir -p "$PKG/images" "$PKG/chart" "$PKG/deps"

cp "$OUT/images/bbc-app-$VER.tar.gz" "$OUT/images/web-$VER.tar.gz" "$PKG/images/"

# ---- 镜像指纹（防「私服没收到镜像、节点从别处拿到坏镜像」的白屏复发；2026-12-21 教训）----
# config digest 直接从 tar 的 manifest.json 取，不依赖本机 docker 里是否还留着镜像。
img_digest() {
  tar -xzOf "$1" manifest.json | node -e '
    let s = ""; process.stdin.on("data", d => s += d).on("end", () => {
      const m = JSON.parse(s)[0] || {};
      process.stdout.write(String(m.Config || "").replace(/^blobs\/sha256\//, "sha256:"));
    });'
}
{
  echo "# 本包镜像指纹（config digest = 推私服后 \`docker image inspect --format '{{.Id}}'\` 的值）"
  echo "# 升级时逐项核对：对不上说明私服/节点拿到的不是这份包里的镜像——2026-12-21 内网白屏"
  echo "# 就是推送没落库、节点从缓存源拿到坏镜像，而 pod 状态与探针全绿。"
  echo "bbc-app:$VER  $(img_digest "$OUT/images/bbc-app-$VER.tar.gz")"
  echo "web:$VER      $(img_digest "$OUT/images/web-$VER.tar.gz")"
} > "$PKG/EXPECTED-IMAGES.txt"
# OIDC 密钥生成脚本随包（INSTALL 的「后续启用 OIDC」段直接 bash gen-oidc-key.sh）
cp "$ROOT/scripts/release/gen-oidc-key.sh" "$PKG/"
chmod +x "$PKG/gen-oidc-key.sh"

# ---- helm chart 打包 ----
helm package "$ROOT/deploy/helm/bbc" -d "$PKG/chart" >/dev/null
CHART_TGZ=$(ls "$PKG/chart"/*.tgz | head -1)
CHART_NAME=$(basename "$CHART_TGZ" .tgz)

# ---- 依赖清单（deploy/k8s/baobao-chat 的 yaml + web 入口）----
cp "$ROOT/deploy/k8s/baobao-chat/"*.yaml "$PKG/deps/"
cp "$ROOT/deploy/k8s/baobao-chat/web.yaml" "$PKG/deps/web.yaml"
# 依赖清单镜像名统一指向本次目标私服（源 yaml 里是旧 Harbor registry.example.internal/baobaochat）
for f in "$PKG/deps/"*.yaml; do
  sed -i.bak "s|registry\.example\.internal/baobaochat|$REGISTRY|g" "$f" && rm -f "$f.bak"
done
# 全量离线：基础镜像 tar 随包（K8s 节点不能 docker load 直用，仍需推私服一次）
if [ "$BUNDLE" = "1" ]; then
  [ -f "$OUT/images/base-images.tar.gz" ] || {
    echo "[gen-k8s-package] BBC_BUNDLE_IMAGES=1 但缺 $OUT/images/base-images.tar.gz" >&2
    exit 1
  }
  cp "$OUT/images/base-images.tar.gz" "$PKG/images/"
fi

# ---- 预生成凭据（values 与 Secret 命令同值，减少手工）----
PG_PW=$(openssl rand -hex 16)
JWT=$(openssl rand -hex 32)
S3AK=$(openssl rand -hex 8)
S3SK=$(openssl rand -hex 16)
# updater 公钥：客户端安装包登记时服务端强制验签用（与客户端内置公钥同一把；公开信息）。
# 单源=client/src-tauri/tauri.conf.json 的 plugins.updater.pubkey（brand.json 的生成期产物）。
# 此前要打包后手工补这一行再重算 SHA256SUMS，漏补=chart 默认空=服务端登记不验签。
UPDATER_PUBKEY=$(node -e 'const c=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8"));process.stdout.write(c.plugins.updater.pubkey)' "$ROOT/client/src-tauri/tauri.conf.json")
[ -n "$UPDATER_PUBKEY" ] || { echo "[gen-k8s-package] 读不到 updater 公钥（client/src-tauri/tauri.conf.json 的 plugins.updater.pubkey）" >&2; exit 1; }

cat > "$PKG/values-k8s.example.yaml" <<EOF
# BaobaoChat helm values（K8s 部署包 v$VER 预生成）
# 部署前只需确认 global.domain / externalServices.s3.publicEndpoint 里的节点 IP
global:
  domain: $NODE_IP:30808
  imageRegistry: $REGISTRY
  imageTag: $VER
  timezone: Asia/Shanghai
  imagePullSecrets: []        # 私服需登录时填 [{ name: regcred }]（见 INSTALL 步骤 1）

app:
  replicaCount: 1             # WS/presence 为进程内状态：先单副本，多实例需补事件总线
  service:
    type: ClusterIP           # 入口统一走 bbc-web（NodePort 30808），不自曝
  autoscaling:
    enabled: false
  pdb:
    enabled: false

gateway:
  enabled: false              # bbc-gateway 镜像未交付
ingress:
  enabled: false              # 裸 HTTP 形态；有 ingress controller 时可改 true 走域名

migrateJob:
  enabled: true               # 首次安装自动跑 schema 迁移（62 表）

config:
  logLevel: info
  seedDemo: "0"
  updaterPubkey: "$UPDATER_PUBKEY"   # 客户端更新包登记时强制验签（与客户端内置公钥同一把）
  publicBaseUrl: "http://$NODE_IP:30808"   # 对外可达基址（2026-12-01）：im_history 附件票据绝对化
                                           # （Agent 凭 URL 直接下载）；S3 模式预签名本就是绝对地址，此项兜底

externalServices:
  s3:
    endpoint: http://bbc-rustfs.baobao-chat.svc.cluster.local:9000
    publicEndpoint: http://$NODE_IP:30900
    bucket: bbc-data
    backupBucket: bbc-backup
    usePathStyle: true
  # redis 段不填：服务端代码无 Redis 依赖（2026-11-23 核实），compose 侧 redis 为历史预留

secrets:
  # 生态应用 OIDC 登录（可选；包根 bash gen-oidc-key.sh 生成后填入）
  # oidcSigningKey: "<base64 单行>"   # 对应 config.oidcIssuer: "http://NODE_IP:30808"
  dbDsn: postgres://bbc:$PG_PW@bbc-pg.baobao-chat.svc.cluster.local:5432/bbc?sslmode=disable
  jwtSecret: $JWT
  s3AccessKey: $S3AK
  s3SecretKey: $S3SK
EOF

# ---- INSTALL-K8S.md（分步操作，含与上面同值的 Secret 命令）----
cat > "$PKG/INSTALL-K8S.md" <<EOF
# BaobaoChat K8s 部署指南 v$VER

从零到可用共 7 步。全程在内网一台能 \`kubectl\`/\`helm\`/\`docker\` 的机器（如 master）执行。

## 0. 前置检查

\`\`\`bash
kubectl version --short | head -2      # 集群可达
helm version --short                    # helm ≥ 3.12
kubectl get storageclass                # 有默认 StorageClass（web 更新源 PVC 用）
\`\`\`

$( if [ "$BUNDLE" = "1" ]; then echo "全量离线包：依赖镜像随包提供，节点无需 registry-mirrors（仍需 insecure-registries 允许 8182 http）。"; else echo "节点需配 Docker 私服（内部 Registry）——每台可能调度到的节点 \`/etc/docker/daemon.json\`："; fi )

\`\`\`json
{
  "insecure-registries": ["registry-mirror.example.internal", "registry.example.internal"],
  "registry-mirrors": ["http://registry-mirror.example.internal"]
}
\`\`\`
\`\`\`bash
systemctl daemon-reload && systemctl restart docker
\`\`\`

> 说明：app 镜像由本包 load 后推入 8182；pgvector/rustfs/aws-cli 走 8181 mirror 回源
> （首次拉取较慢，多试几次即进缓存）。

## 1. 镜像入私服

\`\`\`bash
docker load -i images/bbc-app-$VER.tar.gz
docker load -i images/web-$VER.tar.gz
docker tag baobaochat/bbc-app:$VER $REGISTRY/bbc-app:$VER
docker tag baobaochat/web:$VER     $REGISTRY/web:$VER
docker login registry.example.internal      # 凭据向运维获取
docker push $REGISTRY/bbc-app:$VER
docker push $REGISTRY/web:$VER
\`\`\`

$( if [ "$BUNDLE" = "1" ]; then cat <<'BUNDLE_STEP'
**全量离线模式**：本包另含 3 个依赖镜像（pgvector/rustfs/aws-cli），一并入私服：

```bash
docker load -i images/base-images.tar.gz
docker tag pgvector/pgvector:pg16  __REG__/pgvector:pg16
docker tag rustfs/rustfs:1.0.5     __REG__/rustfs:1.0.5
docker tag amazon/aws-cli:2.31.4   __REG__/aws-cli:2.31.4
docker push __REG__/pgvector:pg16
docker push __REG__/rustfs:1.0.5
docker push __REG__/aws-cli:2.31.4
```

> deps/ 下清单的镜像名已由打包脚本替换为本包私服前缀（${REGISTRY}），无需再改。

BUNDLE_STEP
fi )
> 私服需认证时，再建拉取凭据（否则跳过）：
> \`kubectl -n baobao-chat create secret docker-registry regcred --docker-server=registry.example.internal --docker-username=*** --docker-password=***\`
> 并在 \`values-k8s.example.yaml\` 的 \`global.imagePullSecrets\` 填 \`[{ name: regcred }]\`。

## 2. 命名空间与凭据

\`\`\`bash
kubectl apply -f deps/namespace.yaml
kubectl -n baobao-chat create secret generic bbc-pg-cred \\
  --from-literal=password='$PG_PW'
kubectl -n baobao-chat create secret generic bbc-s3-cred \\
  --from-literal=accessKey='$S3AK' \\
  --from-literal=secretKey='$S3SK'
\`\`\`

> 以上三组值与 \`values-k8s.example.yaml\` 的 \`secrets\` 段一致，直接沿用即可。

## 3. 部署依赖（PG + pgvector、RustFS、建桶）

\`\`\`bash
kubectl apply -f deps/postgres.yaml
kubectl apply -f deps/rustfs.yaml
kubectl -n baobao-chat rollout status statefulset/bbc-pg --timeout=300s
kubectl -n baobao-chat rollout status deploy/bbc-rustfs --timeout=180s
kubectl apply -f deps/rustfs-init.yaml
kubectl -n baobao-chat wait --for=condition=complete job/bbc-rustfs-init --timeout=180s
\`\`\`

## 4. 安装应用（helm；自动跑迁移）

\`\`\`bash
helm install bbc chart/$CHART_NAME.tgz -n baobao-chat -f values-k8s.example.yaml
# 等 schema 迁移完成（首次 ~30-60s，62 张表）
kubectl -n baobao-chat wait --for=condition=complete \\
  job -l app.kubernetes.io/component=migrate --timeout=300s
kubectl -n baobao-chat rollout status deploy/bbc-app --timeout=300s
\`\`\`

## 5. 部署唯一入口（官网 + 更新源 + /api /ws 分流）

\`\`\`bash
sed "s|__IMAGE__|$REGISTRY/web:$VER|" deps/web.yaml | kubectl apply -f -
kubectl -n baobao-chat rollout status deploy/bbc-web --timeout=180s
\`\`\`

> 端口说明：\`bbc-web\` Service 固定 NodePort **30808**（客户端 BBC_PUBLIC_URL 的端口）。
> helm 侧 app 已设为 ClusterIP，不会抢占该端口。

## 6. 验证与首次初始化

\`\`\`bash
curl -s http://$NODE_IP:30808/healthz          # → ok
curl -s http://$NODE_IP:30808/api/v1/setup/status
\`\`\`

浏览器打开 \`http://$NODE_IP:30808/\` → 自动进 \`/setup\` 向导 → 创建首超管 →
填写 AI 供应商（如智谱 API Key）与模型 → 完成。

## 7. 发布客户端更新包（有客户端安装包时）

把 mac/CI 汇出的更新清单与安装包灌进更新源 PVC（\`/usr/share/nginx/updates\`）：

\`\`\`bash
POD=\$(kubectl -n baobao-chat get pod -l app.kubernetes.io/name=bbc-web -o jsonpath='{.items[0].metadata.name}')
kubectl -n baobao-chat cp latest.json      \$POD:/usr/share/nginx/updates/
kubectl -n baobao-chat cp release-info.json \$POD:/usr/share/nginx/updates/
kubectl -n baobao-chat cp -r releases       \$POD:/usr/share/nginx/updates/
\`\`\`

客户端安装包须用 \`BBC_PUBLIC_URL=http://$NODE_IP:30808\` 构建，
之后在关于页「检查更新」即可验证升级链。

## 后续启用 OIDC（生态应用用 BaobaoChat 账号登录；首次可跳过）

不启用=零影响（服务端走临时密钥，普通账号登录不受影响）。

\`\`\`bash
# 1. 生成密钥（mac 或任意有 openssl 的机器）
bash gen-oidc-key.sh    # 取输出里的 BBC_OIDC_SIGNING_KEY=<base64> 值
# 2. helm upgrade 时注入两值
helm -n baobao-chat upgrade bbc chart/$CHART_NAME.tgz \\
  --reuse-values \\
  --set secrets.oidcSigningKey='<base64 串>' \\
  --set config.oidcIssuer='http://$NODE_IP:30808/oauth2'
# 3. 等 app 滚动完成
kubectl -n baobao-chat rollout status deploy/bbc-app
\`\`\`

验证：\`curl http://$NODE_IP:30808/oauth2/.well-known/openid-configuration\` 的 issuer 应为
\`http://$NODE_IP:30808/oauth2\`（须与 config.oidcIssuer 完全一致，末尾不带斜杠）。
> OIDC 端点挂在 \`/oauth2/\` 路径下，issuer 必须带 \`/oauth2\` 后缀——少写的话发现文档给出的
> 授权/令牌地址会缺这一段路径，生态应用登录走不通。接入层（bbc-web）须把 \`/oauth2/\` 转发给 app
>（接入层镜像 ≥ 修复版本已含该规则；旧镜像升级后需重新 set image）。

## 升级（后续版本）

数据与凭据全部保留；迁移由 migrateJob（helm hook）自动重跑，幂等。**三步都要做完**，
其中第 1、3 步是 2026-12-21 内网白屏（官网打不开、pod 却全绿）的补丁。

### 1. 镜像入私服 —— 必须核对「私服真的收下了」

\`\`\`bash
docker load -i images/bbc-app-$VER.tar.gz
docker load -i images/web-$VER.tar.gz
docker tag baobaochat/bbc-app:$VER $REGISTRY/bbc-app:$VER
docker tag baobaochat/web:$VER     $REGISTRY/web:$VER
docker push $REGISTRY/bbc-app:$VER
docker push $REGISTRY/web:$VER
\`\`\`

⚠ 推送成功不等于落库。上次就是这步静默失败（私服里没有 manifest/blobs），节点从镜像
加速缓存拿到一份 assets 缺失的坏镜像——pod Running、探针全绿、/api 正常，只有打开网页白屏。
所以推完立刻回读核对指纹（\`EXPECTED-IMAGES.txt\` 是打包时从 tar 里取的 config digest）：

\`\`\`bash
docker pull $REGISTRY/bbc-app:$VER
docker pull $REGISTRY/web:$VER
docker image inspect --format '{{.Id}}' $REGISTRY/bbc-app:$VER   # 须 = EXPECTED-IMAGES.txt 的 bbc-app:$VER
docker image inspect --format '{{.Id}}' $REGISTRY/web:$VER       # 须 = EXPECTED-IMAGES.txt 的 web:$VER
\`\`\`

对不上就停下排查（是否 login 到 8182、是否推去了别的私服、磁盘是否满），不要继续 rollout。

### 2. 应用与接入层滚动

\`\`\`bash
# ⚠ 保数据升级必须 --reuse-values：包内 values 每次打包都重新随机生成 PG/JWT/S3 凭据，
#   带 -f values-k8s.example.yaml 升级会把线上凭据覆盖掉（应用连不上库）。
#   包内 values 只用于「从零重装」；需要新增配置项时用 --set 逐项追加。
helm -n baobao-chat upgrade bbc chart/$CHART_NAME.tgz \\
  --reuse-values \\
  --set global.imageTag=$VER
kubectl -n baobao-chat rollout status deploy/bbc-app

# 接入层（官网 + 入口代理 + 更新源）：本次版本有接入层改动，必做
kubectl -n baobao-chat set image deploy/bbc-web web=$REGISTRY/web:$VER
kubectl -n baobao-chat rollout status deploy/bbc-web
\`\`\`

> 每个版本镜像 tag 唯一，正常会拉新；万一某次复用了旧 tag，节点因
> \`imagePullPolicy: IfNotPresent\` 会用旧层，须 \`kubectl -n baobao-chat rollout restart deploy/bbc-web\` 强拉。

### 3. 升级后三项验证（缺一项都可能白屏而不自知）

\`\`\`bash
# ① pod 跑的真是这份镜像：imageID 的 config digest 与 EXPECTED-IMAGES.txt 一致
kubectl -n baobao-chat get pod -l app.kubernetes.io/name=bbc-app -o jsonpath='{.items[0].status.containerStatuses[0].imageID}{"\\n"}'
kubectl -n baobao-chat get pod -l app.kubernetes.io/name=bbc-web  -o jsonpath='{.items[0].status.containerStatuses[0].imageID}{"\\n"}'

# ② 接入层静态资源真的在里面
POD=\$(kubectl -n baobao-chat get pod -l app.kubernetes.io/name=bbc-web -o jsonpath='{.items[0].metadata.name}')
kubectl -n baobao-chat exec \$POD -- ls /usr/share/nginx/html/assets

# ③ 按浏览器视角自测一次：须 200 + application/javascript（回 404 或 text/html 都是静态资源不对）
JS=\$(kubectl -n baobao-chat exec \$POD -- sh -c 'grep -o "/assets/[^\\"]*\\.js" /usr/share/nginx/html/index.html | head -1')
echo "自测资源：\$JS"
curl -sI "http://$NODE_IP:30808\$JS" | head -5
curl -s  "http://$NODE_IP:30808\$JS" | head -c 80; echo
\`\`\`

> 本版（≥0.1.74）接入层 nginx 把 \`/assets/\` 单独摘出、缺文件直接回 404（旧镜像会 SPA
> fallback 成 200 text/html 的假白屏）。因此「/assets/*.js 回 404」= 镜像内容不对，
> 不是路由问题。
> \`curl /healthz\` 只证明 app 活着，**不证明官网可用**；上面第 ③ 步才是官网可用的判据。

> migrateJob 是 helm hook：升级时自动重跑（迁移脚本幂等）。
> 回滚：\`helm -n baobao-chat rollback bbc\`（超出迁移窗口需恢复数据备份）。
EOF

# INSTALL 内私服前缀占位替换（BUNDLE 段用的 __REG__，此处落实际值）
sed -i.bak "s|__REG__|$REGISTRY|g" "$PKG/INSTALL-K8S.md" && rm -f "$PKG/INSTALL-K8S.md.bak"

# ---- 校验和 ----
( cd "$PKG" && find . -type f ! -name SHA256SUMS -print0 | xargs -0 sha256sum > SHA256SUMS )

# ---- 最终 tar ----
( cd "$OUT" && tar czf "baobaochat-k8s-v$VER.tar.gz" "baobaochat-k8s-v$VER" )
echo "[gen-k8s-package] 完成：$OUT/baobaochat-k8s-v$VER.tar.gz（镜像模式：$([ "$BUNDLE" = "1" ] && echo 全量离线 || echo 依赖内网 mirror)）"
( cd "$PKG" && find . -type f | sort )