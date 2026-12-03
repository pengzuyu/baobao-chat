/**
 * 传输偏好全局态（D01 §12.2-5 设备偏好归 shared/store / EXECUTION-PLAN D13）：
 * - 上/下载限速：**设备级配置**（跨端不同设备各异），localStorage
 *   持久化（主题同款口径——UI/设备偏好不受"业务数据禁 localStorage"红线约束）
 * - 限速消费方：Rust 传输引擎（02 篇壳持有传输；fetch/XHR 无原生限速，
 *   分块节流随引擎落地）——v0.1 存储接线+页面真下发，引擎消费登记
 * - 下载目录不在此配置（2026-12-03）：聊天文件下载落盘跟随当前账号的工作空间
 *   （<根工作空间>/u-{uid}/workspace/downloads，按账号隔离、迁移时整体搬走），位置由
 *   壳侧按登录用户解析（sys_downloads_dir）；要改位置=改工作空间根。原「默认下载目录」
 *   设备级选项（~/Downloads/<APP_NAME>）与之冲突且从未被消费，已退役——存量
 *   localStorage 里的 downloadDir 键读取时自然忽略
 */

import { create } from 'zustand';

export type SpeedLimit = 'none' | '1' | '4' | '10'; // MB/s

const STORAGE_KEY = 'bbc-transfer';

export interface TransferPref {
  upLimit: SpeedLimit;
  downLimit: SpeedLimit;
}

const DEFAULT_PREF: TransferPref = { upLimit: 'none', downLimit: 'none' };

function readInitial(): TransferPref {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return DEFAULT_PREF;
    const p = JSON.parse(raw) as Partial<TransferPref>;
    const limitOk = (v: unknown): v is SpeedLimit => v === 'none' || v === '1' || v === '4' || v === '10';
    return {
      upLimit: limitOk(p.upLimit) ? p.upLimit : 'none',
      downLimit: limitOk(p.downLimit) ? p.downLimit : 'none',
    };
  } catch {
    return DEFAULT_PREF;
  }
}

interface TransferState {
  pref: TransferPref;
  setUpLimit: (v: SpeedLimit) => void;
  setDownLimit: (v: SpeedLimit) => void;
}

function persist(pref: TransferPref): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(pref));
  } catch {
    // 隐私模式：静默（会话内生效）
  }
}

export const useTransferStore = create<TransferState>((set, get) => ({
  pref: readInitial(),
  setUpLimit: (v) => {
    const pref = { ...get().pref, upLimit: v };
    persist(pref);
    set({ pref });
  },
  setDownLimit: (v) => {
    const pref = { ...get().pref, downLimit: v };
    persist(pref);
    set({ pref });
  },
}));
