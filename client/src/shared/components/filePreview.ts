/**
 * 文件预览面板状态（2026-12-28 对话文件展示）：右坞「文件预览」页签订阅 target；
 * 点击文件芯片经 openFileTarget 进面板——没有面板的页面（IM 等，attached=false）与
 * 目录回落为系统默认应用打开。focusId 每次点击自增：同一文件再点同一行也要重新定位
 */

import { create } from 'zustand';
import { openPathDefault } from './fileActions';
import type { LineRange } from './pathToken';

export interface FilePreviewTarget {
  path: string;
  line?: LineRange;
  focusId: number;
}

interface FilePreviewState {
  target: FilePreviewTarget | null;
  /** 右坞面板挂载时置位——决定点击是进预览还是回落系统打开 */
  attached: boolean;
  attach: () => void;
  detach: () => void;
  close: () => void;
}

export const useFilePreview = create<FilePreviewState>((set) => ({
  target: null,
  attached: false,
  attach: () => set({ attached: true }),
  detach: () => set({ attached: false }),
  close: () => set({ target: null }),
}));

let focusSeq = 0;

export async function openFileTarget(t: { path: string; line?: LineRange; dir?: boolean }): Promise<void> {
  if (t.dir || !useFilePreview.getState().attached) return openPathDefault(t.path);
  useFilePreview.setState({ target: { path: t.path, line: t.line, focusId: ++focusSeq } });
}
