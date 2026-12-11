#!/usr/bin/env bash
# =============================================================================
# build-desktop.sh —— macOS/Linux 桌面发布出包（D21）
#
# 单变量 BBC_PUBLIC_URL 决定全局后台地址（v0.1 统一 http，D21 口径）：
#   前端   VITE_API_BASE = $BBC_PUBLIC_URL/api/v1（临时 .env.production，WS 自动推导）
#   壳/Rust BBC_RT_GATEWAY 编译期缺省 = ${BBC_PUBLIC_URL}（build.rs 注入两级缺省链）
#   更新器 endpoints = $BBC_PUBLIC_URL/update/{{target}}/{{arch}}/latest.json（--config 覆盖，域名不进库；
#            按平台清单：各平台线上版本独立。服务端路由 /update/<target>/<arch>/latest.json
#            自服务端 v0.1.11 起提供——旧服务端/旧接入层没有这条路由，更新检查会 404）
#
# 用法（各平台对应系统机上执行）：
#   BBC_PUBLIC_URL=http://bbc.example.internal \
#     bash scripts/release/build-desktop.sh
# 环境变量：
#   BBC_PUBLIC_URL               必填，http(s)://域名（不带尾斜杠、不带 /api 前缀）
#   TAURI_SIGNING_PRIVATE_KEY    updater minisign 私钥（内容或路径）
#                                + 口令 TAURI_SIGNING_PRIVATE_KEY_PASSWORD（TAURI_SIGNING_PASSWORD 亦认）
#                                缺失时须 BBC_ALLOW_UNSIGNED=1（试包可、发布不可）
#   BBC_TRIPLES                  覆盖目标：macOS 默认 "x86_64-apple-darwin
#                                aarch64-apple-darwin"，Linux 默认 "x86_64-unknown-linux-gnu"
# 产物：out/release/v<ver>/<platform>/（platform= updater 清单键，如 darwin-x86_64），
#       随后 scripts/release/gen-manifest.mjs + publish.sh 汇总发布。
# Linux 前置：libwebkit2gtk-4.1-dev build-essential libssl-dev 等（Tauri v2 官方依赖）
#              + libdbus-1-dev（钥匙串 Secret Service 后端，Cargo.toml 文末 target 段）。
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TRIPLES_STR="${BBC_TRIPLES:-}"

# ---- 0. 环境校验 ----
URL="${BBC_PUBLIC_URL:-}"
[[ "$URL" =~ ^https?://[^/]+/?$ ]] || {
  echo "[build-desktop] BBC_PUBLIC_URL 必填且形如 http://bbc.example.internal（不带路径）" >&2
  exit 1
}
URL="${URL%/}"

if [ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then
  if [ "${BBC_ALLOW_UNSIGNED:-0}" = 1 ]; then
    echo "[build-desktop] ⚠ 无签名私钥（BBC_ALLOW_UNSIGNED=1）：出包无 .sig，仅可本地试装、不可发布" >&2
  else
    echo "[build-desktop] 缺 TAURI_SIGNING_PRIVATE_KEY（+TAURI_SIGNING_PRIVATE_KEY_PASSWORD）——updater 签名必需；本地试包可 BBC_ALLOW_UNSIGNED=1" >&2
    exit 1
  fi
fi

# 口令变量名兼容：Tauri v2 CLI 实际认 TAURI_SIGNING_PRIVATE_KEY_PASSWORD；
# 本脚本早期文档口径写的是 TAURI_SIGNING_PASSWORD——两者任传其一，这里统一导出
# （否则 tauri build 报 "assuming an empty password" → "Wrong password for that key"）
if [ -n "${TAURI_SIGNING_PASSWORD:-}" ] && [ -z "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" ]; then
  export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$TAURI_SIGNING_PASSWORD"
fi

case "$(uname -s)" in
  Darwin) [ -n "$TRIPLES_STR" ] || TRIPLES_STR="x86_64-apple-darwin aarch64-apple-darwin" ;;
  Linux)  [ -n "$TRIPLES_STR" ] || TRIPLES_STR="x86_64-unknown-linux-gnu" ;;
  *) echo "[build-desktop] 本脚本跑 macOS/Linux；Windows 用 scripts/release/build-desktop.ps1" >&2; exit 1 ;;
esac

VERSION="$(python3 -c "import json;print(json.load(open('$ROOT/client/src-tauri/tauri.conf.json'))['version'])")"
OUT_BASE="$ROOT/out/release/v$VERSION"

[ -d "$ROOT/client/node_modules" ] || { echo "[build-desktop] 先装依赖：npm --prefix client install" >&2; exit 1; }

# 品牌产物一致性门禁（D31）：brand/brand.json 改动未跑生成器则拒绝出包
node "$ROOT/scripts/brand/gen.mjs" --check

# ---- 1. 编译期注入的临时文件（trap 保证清理，域名不进 git）----
ENV_PROD="$ROOT/client/.env.production"
REL_CONF="$ROOT/client/src-tauri/tauri.release.conf.json"
INSECURE=$([[ "$URL" == http://* ]] && echo true || echo false)
# .env.local 隔离（0.1.6 修）：vite build 也会读 .env.local——本机联调遗留键（如
# VITE_WS_BASE=ws://localhost）会渗进出包产物（vite env 优先级 .env.[mode] 高于
# .env.local，但未在 .env.production 显式声明的键不受压制）。构建期挪走，结束恢复
ENV_LOCAL="$ROOT/client/.env.local"
ENV_LOCAL_BAK=""
if [ -f "$ENV_LOCAL" ]; then
  ENV_LOCAL_BAK="$ENV_LOCAL.buildbak"
  mv "$ENV_LOCAL" "$ENV_LOCAL_BAK"
  echo "[build-desktop] ⚠ 检测到 client/.env.local（本机联调遗留），构建期已隔离防键渗透，结束后恢复"
fi
cleanup() {
  rm -f "$ENV_PROD" "$REL_CONF"
  if [ -n "$ENV_LOCAL_BAK" ] && [ ! -f "$ENV_LOCAL" ]; then mv "$ENV_LOCAL_BAK" "$ENV_LOCAL"; fi
}
trap cleanup EXIT

cat > "$ENV_PROD" <<EOF
# build-desktop.sh 生成（临时，勿提交）：v0.1 统一 http（D21）
VITE_API_BASE=$URL/api/v1
VITE_WS_BASE=${URL/http:/ws:}/ws/connect
EOF

cat > "$REL_CONF" <<EOF
{
  "plugins": {
    "updater": {
      "endpoints": ["$URL/update/{{target}}/{{arch}}/latest.json"],
      "dangerousInsecureTransportProtocol": $INSECURE,
      "requireSignedVersion": true
    }
  }
}
EOF
echo "[build-desktop] v$VERSION · 网关=$URL · insecureTransport=$INSECURE"

# ---- 2. 逐 triple：sidecar → tauri build → 收集产物 ----
platkey() {
  case "$1" in
    x86_64-apple-darwin)        echo darwin-x86_64 ;;
    aarch64-apple-darwin)       echo darwin-aarch64 ;;
    x86_64-unknown-linux-gnu)   echo linux-x86_64 ;;
    *) echo ""; return 1 ;;
  esac
}

for TRIPLE in $TRIPLES_STR; do
  PLAT="$(platkey "$TRIPLE")" || { echo "[build-desktop] 不认识的 triple: $TRIPLE" >&2; exit 1; }
  OUT="$OUT_BASE/$PLAT"
  echo
  echo "===== [$TRIPLE → $PLAT] ====="

  BBC_BBRT_TRIPLE="$TRIPLE" bash "$ROOT/scripts/prepare-bbrt-sidecar.sh"

  # 无签名私钥时必须显式 --no-sign：updater pubkey 已配且 createUpdaterArtifacts=true
  # 时，缺 TAURI_SIGNING_PRIVATE_KEY 对 tauri build 是硬错误（不是警告）
  NO_SIGN=""
  [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || NO_SIGN="--no-sign"

  (cd "$ROOT/client" && ./node_modules/.bin/tauri build \
      --target "$TRIPLE" --config "$REL_CONF" $NO_SIGN)

  # 收集 bundle 产物（tauri build --target 落 target/<triple>/release/bundle/）。
  # 精准按文件模式收（整目录 cp 会卷入 icon.icns/bundle_dmg.sh 等中间产物）；
  # .app 目录不收——updater 走 .app.tar.gz、官网直链给 .dmg。
  BUNDLE="$ROOT/client/src-tauri/target/$TRIPLE/release/bundle"
  mkdir -p "$OUT"

  # macOS ad-hoc 重签（2026-12-11 截图 TCC 重复授权）：链接器自带的 ad-hoc 签名
  # Identifier 是「crate 名-哈希」且 Info.plist=not bound，TCC 只能按 cdhash 识别 app——
  # 每次出包二进制变（版本号串）cdhash 就变，系统视为新 app、屏幕录制权限每次重弹，
  # 授权框里显示的还是可执行文件名 baobaochat-client。重签指定 bundle id 并绑定
  # Info.plist 后，TCC 按 identifier 记、显示名取 CFBundleName=「BaobaoChat」。
  # tauri.macos.conf.json 已配 signingIdentity="-"（Tauri 在 bundle 阶段 ad-hoc 签），
  # 这里只在 Tauri 签出的 identifier 不是 bundle id 时补一刀（幂等；已是则跳过）
  # 注意：这不能 100% 根治（无 Apple Developer ID 时 TCC 仍可能按 cdhash 回退），要根治
  # 须 Developer ID 签名——有证书后换成 codesign --sign "Developer ID Application: …"
  case "$(uname -s)" in
    Darwin)
      APP_BUNDLE="$BUNDLE/macos/BaobaoChat.app"
      CUR_ID="$(codesign -dv "$APP_BUNDLE" 2>&1 | sed -n 's/^Identifier=//p')"
      if [ -d "$APP_BUNDLE" ] && [ "$CUR_ID" != "com.baobaochat.client" ]; then
        echo "[build-desktop] macOS ad-hoc 重签（当前 identifier=$CUR_ID → com.baobaochat.client）"
        codesign --force --deep --sign - --identifier com.baobaochat.client "$APP_BUNDLE" 2>&1 \
          | grep -v "replacing existing signature" || true
        RESIGN_NEEDED=1
      else
        RESIGN_NEEDED=0
      fi
      if [ "$RESIGN_NEEDED" = 1 ]; then
        # 重签后 .app 变了：updater 用的 .app.tar.gz 要重打并重签、dmg 要重打（原 dmg 里是重签前的 app）
        (cd "$BUNDLE/macos" && rm -f BaobaoChat.app.tar.gz BaobaoChat.app.tar.gz.sig \
           && tar -czf BaobaoChat.app.tar.gz BaobaoChat.app)
        # tauri signer 的 -f 与 TAURI_SIGNING_PRIVATE_KEY 环境变量互斥（二者只能给其一）；
        # 变量值既可能是私钥内容也可能是路径——是文件就用 -f，否则靠环境变量
        if [ -f "$TAURI_SIGNING_PRIVATE_KEY" ]; then
          SIGN_ENV=(env -u TAURI_SIGNING_PRIVATE_KEY)
          SIGN_ARGS=(-f "$TAURI_SIGNING_PRIVATE_KEY")
        else
          SIGN_ENV=(env)
          SIGN_ARGS=()
        fi
        if [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then
          (cd "$ROOT/client" && "${SIGN_ENV[@]}" ./node_modules/.bin/tauri signer sign "${SIGN_ARGS[@]}" \
             --app-version "$VERSION" "$BUNDLE/macos/BaobaoChat.app.tar.gz" >/dev/null 2>&1) \
             && echo "[build-desktop] 重签后已重打并重签 BaobaoChat.app.tar.gz" \
             || echo "[build-desktop] ⚠ updater 产物重签失败（本地试装不受影响）" >&2
        else
          rm -f "$BUNDLE/macos/BaobaoChat.app.tar.gz.sig"
        fi
        # dmg 重打走 Tauri 自己的 bundle_dmg.sh（保留「拖入 Applications」背景与快捷方式；
        # hdiutil 糙打只有裸 .app）。参数对齐 Tauri bundler 的调用形态
        DMG_DIR="$BUNDLE/dmg"
        DMG_NAME="BaobaoChat_${VERSION}_aarch64.dmg"
        [ -f "$DMG_DIR/$DMG_NAME" ] || DMG_NAME="BaobaoChat_${VERSION}_x64.dmg"
        if [ -f "$DMG_DIR/bundle_dmg.sh" ] && [ -f "$DMG_DIR/$DMG_NAME" ]; then
          rm -f "$DMG_DIR/$DMG_NAME"
          (cd "$DMG_DIR" && bash bundle_dmg.sh \
             --volname "BaobaoChat" --icon "BaobaoChat.app" 180 170 --app-drop-link 320 170 \
             --window-size 500 350 --hide-extension BaobaoChat.app \
             --volicon "$DMG_DIR/icon.icns" \
             "$DMG_NAME" "$BUNDLE/macos" >/dev/null 2>&1) \
            && echo "[build-desktop] 重签后已用 bundle_dmg.sh 重打 dmg（含拖入 Applications）" \
            || echo "[build-desktop] ⚠ dmg 重打失败（裸 .app 无拖入样式，功能不受影响）" >&2
        fi
      fi
      ;;
  esac
  shopt -s nullglob
  for f in "$BUNDLE/macos/"*.app.tar.gz "$BUNDLE/macos/"*.app.tar.gz.sig \
           "$BUNDLE/dmg/"*.dmg \
           "$BUNDLE/appimage/"*.AppImage "$BUNDLE/appimage/"*.AppImage.sig \
           "$BUNDLE/deb/"*.deb; do
    cp "$f" "$OUT/"
  done
  shopt -u nullglob
  echo "[build-desktop] 产物已收至 ${OUT}："
  (cd "$OUT" && ls -lh | awk 'NR>1 {printf "    %10s  %s\n", $5, $9}')
done

echo
echo "[build-desktop] 完成：$OUT_BASE"
echo "[build-desktop] 下一步（任一机器）：node scripts/release/gen-manifest.mjs && bash scripts/release/publish.sh"
