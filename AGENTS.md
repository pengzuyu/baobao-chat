# AGENTS.md —— BaobaoChat 项目工作约定

给 AI agent（与本仓协作者）的项目级工作说明。全局约定见 `~/.zcode/AGENTS.md`（TAPD 流程等），本文件只放 BaobaoChat 特有的纪律。

## 发版 · Windows 包补签规范（2026-12-08 内网事故后立规，勿再犯）

GitHub Actions（`windows-client.yml`）出的 Windows 包**无签名**（`BBC_ALLOW_UNSIGNED=1`），artifact 下载回 mac 后本地补签。**补签必须带 `--app-version <版本号>`**：

```bash
cd client && source ~/.tauri/bbc-updater.env
TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$BBC_UPDATER_PASSWORD" \
  ./node_modules/.bin/tauri signer sign -f ~/.tauri/bbc-updater.key \
  --app-version <版本号> <setup.exe 路径>
```

- **为什么必带**：客户端开了 `requireSignedVersion: true`（`scripts/release/build-desktop.ps1`；mac 侧 tauri.release.conf.json 同）——tauri updater 验签时要求签名 trusted comment 里的 `version:` 字段等于更新清单的版本。缺该字段时主签名**数学上仍然有效、手动双击安装也不受影响**，但**应用内更新（OTA）验签必失败**——本地验签发现不了，只有内网真机更新才炸（0.1.22 当日事故）。
- **签后必查**：.sig 的 trusted comment 必须含 `version:<版本号>`：

  ```bash
  base64 -D <exe>.sig | grep '^trusted comment'   # mac BSD 用 -D；期望形如：… file:… version:0.1.22
  ```

  注意 `.sig`/`.pub` 文件本身是 base64(minisign 文本) 的**单行二次封装**，直接 cat 看到的是外层 base64。
- **exe 本体不会被签名改动**（补签只产出/替换 `.sig`）；验证 exe 完整性对 SHA256 前后一致即可。
- **mac 包无此坑**：`build-desktop.sh` 构建期自动签、自动带 version 字段；但若手动签 mac 的 `.app.tar.gz`，同样必带 `--app-version`。
- 验签手法（python/pynacl，按 minisign-verify 语义：算法头 `ED` = prehashed，即对 `BLAKE2b-512(文件)` 做 Ed25519；签名块 = 2B 算法头 + 8B keyid + 64B 签名；公钥以 `client/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey` 为准，keyid `21B5376DE2EE2E15`）。
