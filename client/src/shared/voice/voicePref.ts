/**
 * 语音提醒偏好（设备级 UI 偏好，localStorage——与 shared/store/transfer 同口径，
 * 不属「业务数据禁 localStorage」红线）。enabled 关 = 全静默；pack='default' 用
 * 内置默认音，装了语音包后可切换。
 */

import { create } from 'zustand';

const STORAGE_KEY = 'bbc-voice-pref';

export interface VoicePref {
  /** 语音提醒总开关（默认开） */
  enabled: boolean;
  /** 语音包插件 id；'default'=内置默认音 */
  pack: string;
}

const DEFAULT_PREF: VoicePref = { enabled: true, pack: 'default' };

function readInitial(): VoicePref {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return DEFAULT_PREF;
    const p = JSON.parse(raw) as Partial<VoicePref>;
    return { enabled: p.enabled !== false, pack: typeof p.pack === 'string' && p.pack ? p.pack : 'default' };
  } catch {
    return DEFAULT_PREF;
  }
}

interface VoicePrefStore extends VoicePref {
  setEnabled: (v: boolean) => void;
  setPack: (pack: string) => void;
}

function persist(p: VoicePref): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(p));
  } catch {
    // 存储满/被禁：偏好留在内存即可
  }
}

export const useVoicePref = create<VoicePrefStore>((set, get) => ({
  ...readInitial(),
  setEnabled: (enabled) => {
    set({ enabled });
    persist({ enabled, pack: get().pack });
  },
  setPack: (pack) => {
    set({ pack });
    persist({ enabled: get().enabled, pack });
  },
}));
