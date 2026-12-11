/**
 * 语音提醒播放器：选定语音包的事件音 + 内置默认音（WebAudio 合成短提示音，
 * 不随包携带音频文件——默认音要的只是「有声音」，风格由语音包自定义）。
 *
 * 全链静默降级：总开关关 / 包清单没取到 / Audio 播放失败 → 不出声不报错
 * （语音是增益不是依赖）。同事件 800ms 内去重（IM 批量到达时只响一次）。
 *
 * playVoice 是普通函数（事件泵/ reducer 里调用），读模块级包快照；
 * 快照由 App 根挂的 useVoicePacksSync 维护（react-query + plugin://changed 失效）。
 */

import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';
import { useVoicePref } from './voicePref';
import { voiceUrlFor, type VoiceEvent } from './voicePack';
import { fetchLocalPluginsStrict, listenPluginChanged, type LocalPlugin } from '../../features/eco/api/plugins';

const PACKS_KEY = ['voice', 'packs'];

/** 模块级包快照（playVoice 用；useVoicePacksSync 写） */
let packsSnapshot: LocalPlugin[] = [];

/** 已装语音包（enabled 且清单带 bbc.ext.voice）；随 plugin://changed 失效 */
export function useVoicePacksSync(): LocalPlugin[] {
  const qc = useQueryClient();
  useEffect(() => {
    let disposed = false;
    let un: (() => void) | null = null;
    void listenPluginChanged(() => {
      void qc.invalidateQueries({ queryKey: PACKS_KEY });
    }).then((off) => {
      if (disposed) off();
      else un = off;
    });
    return () => {
      disposed = true;
      un?.();
    };
  }, [qc]);
  const packs = useQuery({
    queryKey: PACKS_KEY,
    queryFn: async () => {
      const list = await fetchLocalPluginsStrict();
      return list.filter((p) => p.enabled && p.manifest?.ext?.voice);
    },
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  }).data;
  packsSnapshot = packs ?? [];
  return packsSnapshot;
}

/** 合成默认音：短正弦、淡出，避免刺耳 */
function playDefaultTone(event: VoiceEvent): void {
  try {
    const Ctx = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctx) return;
    const ctx = new Ctx();
    const tones: Record<VoiceEvent, number[]> = {
      message: [880],
      permission: [988, 1319],
      clarify: [784, 988],
      done: [659, 880],
    };
    const step = 0.22;
    const volume = 0.5;
    tones[event].forEach((freq, i) => {
      const t0 = ctx.currentTime + i * step;
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.frequency.value = freq;
      osc.type = 'triangle';
      // 快起缓落（attack 5ms / decay 全步长）：比恒定音量响而不刺
      gain.gain.setValueAtTime(0, t0);
      gain.gain.linearRampToValueAtTime(volume, t0 + 0.005);
      gain.gain.exponentialRampToValueAtTime(0.001, t0 + step);
      osc.connect(gain).connect(ctx.destination);
      osc.start(t0);
      osc.stop(t0 + step);
    });
    setTimeout(() => void ctx.close(), tones[event].length * step * 1000 + 300);
  } catch {
    // 无声环境（自动化/策略禁自动播放）：静默
  }
}

/** 播一个事件音（接线点唯一入口）。包缺该事件的音 → 回落默认音 */
export function playVoice(event: VoiceEvent): void {
  const pref = useVoicePref.getState();
  if (!pref.enabled) return;
  const now = Date.now();
  if (now - (lastPlayed.get(event) ?? 0) < 800) return;
  lastPlayed.set(event, now);
  if (pref.pack !== 'default') {
    const pack = packsSnapshot.find((p) => p.pluginId === pref.pack);
    const url = pack ? voiceUrlFor(pack.manifest, pack.pluginId, pack.activeVersion, event) : null;
    if (url) {
      try {
        void new Audio(url).play().catch(() => playDefaultTone(event));
        return;
      } catch {
        // 落到默认音
      }
    }
  }
  playDefaultTone(event);
}

const lastPlayed = new Map<VoiceEvent, number>();
