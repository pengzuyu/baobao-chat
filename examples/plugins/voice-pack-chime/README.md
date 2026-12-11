# voice-pack-chime（铃声语音包示例）

语音包 = 一个声明了 `bbc.ext.voice` 的普通插件。服务端只透传 ext 块（不解析语义），
播放、试听、事件映射全部由客户端 `shared/voice/` 消费。

## 清单要点

```json
"bbc": {
  "ext": {
    "voice": {
      "title": "下拉里显示的名字（缺省用 displayName/name）",
      "assets": true,
      "events": {
        "message":    "ui/sounds/message.mp3",
        "permission": "ui/sounds/permission.mp3",
        "clarify":    "ui/sounds/clarify.mp3",
        "done":       "ui/sounds/done.mp3"
      }
    }
  }
}
```

- `assets: true`：声明「包里带大资源」，服务端按放宽档收包（32MB 包 / 16MB 单文件）。
- `events` 的 key 固定四种（`message / permission / clarify / done`），缺哪个 key
  客户端播放时回落内置默认提示音。
- 音频文件必须放 `ui/` 下——只有这个目录经 `bbc-plugin://` 协议对 webview 可见。

## 本目录的音频

真实 mp3 未随仓库分发（二进制不入库）：`ui/sounds/` 下放了占位说明，实际试听时
把任意四个短 mp3 按上面文件名放进来即可；缺文件时试听/播放静默回落默认音，
不影响功能走查（走查重点是「选包 → 换包 → 缺 key 回落」的链路）。
