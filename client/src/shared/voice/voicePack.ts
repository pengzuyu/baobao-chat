/**
 * 语音提醒（2026-12-24 拍板「市场只管最关键的，其余客户端自己来」）：
 * 语音包 = 插件清单声明 `bbc.ext.voice` 块（事件 → ui/ 下音频相对路径），纯客户端消费；
 * 服务端只透传（快照 ext / components.ext 计数 / 目录检索 component=voice）。
 *
 * 事件 key 固定清单（包缺哪个 key 回落内置默认音）：
 *   message    收到新 IM 消息（非当前会话）
 *   permission Agent 请求审批
 *   clarify    Agent 提问
 *   done       Agent 回合完成（没在看收口）
 */

import { pluginUiUrl } from '../../features/eco/ui/pluginUiUrl';
import type { PluginManifest } from '../../features/eco/api/plugins';

export type VoiceEvent = 'message' | 'permission' | 'clarify' | 'done';

/** 固定事件清单（顺序即设置页说明顺序） */
export const VOICE_EVENTS: VoiceEvent[] = ['message', 'permission', 'clarify', 'done'];

export const VOICE_EVENT_LABELS: Record<VoiceEvent, string> = {
  message: '新消息',
  permission: '需要审批',
  clarify: 'Agent 提问',
  done: '会话完成',
};

/** 清单里的语音包声明（bbc.ext.voice） */
export interface VoicePackDecl {
  /** 事件 → ui/ 下音频路径；缺 key 回落内置默认音 */
  events?: Partial<Record<VoiceEvent, string>>;
  /** 声明块可选标题（设置页下拉显示名；缺省用插件 displayName/name） */
  title?: string;
}

/** 从清单快照取语音包声明（服务端/本机清单同口径：manifest.ext.voice） */
export function voiceDeclOf(manifest: PluginManifest | undefined): VoicePackDecl | undefined {
  const ext = manifest?.ext as Record<string, unknown> | undefined;
  const voice = ext?.voice;
  return voice && typeof voice === 'object' ? (voice as VoicePackDecl) : undefined;
}

/** 解析出某个事件的音频地址；无声明/无该 key → null（调用方回落默认音） */
export function voiceUrlFor(
  manifest: PluginManifest | undefined,
  pluginId: string,
  activeVersion: string,
  event: VoiceEvent,
): string | null {
  const decl = voiceDeclOf(manifest);
  const rel = decl?.events?.[event];
  if (!rel) return null;
  return pluginUiUrl(pluginId, activeVersion, rel);
}
