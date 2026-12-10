/**
 * 多音字读音选择器（2026-12-24 注册/改名/单建共用）：姓名里每个多音字出一个下拉，
 * 单音字/ASCII 平铺文本；用户只选不改（工号/邮箱仍由服务端按所选读音拼回+查重递增）。
 * 候选来自服务端 PinyinCandidates（姓氏读音表优先于字典序），choices 与候选单元
 * 一一对应（单音字恒 0）。
 */
import { Flex, Select, Typography } from 'antd';

/** 姓名一个字（或复姓整词）的读音候选——服务端 pinyinutil.CharReading 镜像 */
export interface CharReading {
  char: string;
  readings: string[];
  /** 默认选中下标（姓氏表覆盖优先于字典序） */
  picked: number;
}

/** 候选里是否有多音字（没有就不渲染选择器，节省一行） */
export function hasMultiReading(chars: CharReading[] | null | undefined): boolean {
  return !!chars?.some((c) => c.readings.length > 1);
}

/** 按候选下标拼出 choices（单音字 0；多音字取用户当前选） */
export function defaultChoices(chars: CharReading[] | null | undefined): number[] {
  return (chars ?? []).map((c) => c.picked ?? 0);
}

/**
 * 读音选择行：`曾 [zeng▾] 毅`。onChange 回传完整 choices 数组（含单音字的 0），
 * 调用方原样回传服务端 readings。只在有多音字时渲染；无多音字返回 null。
 */
export function ReadingPicker({
  chars,
  choices,
  onChange,
}: {
  chars: CharReading[] | null | undefined;
  choices: number[] | null | undefined;
  onChange: (choices: number[]) => void;
}) {
  if (!hasMultiReading(chars)) return null;
  return (
    <Flex align="center" wrap gap={4} data-testid="reading-picker">
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        读音
      </Typography.Text>
      {(chars ?? []).map((c, i) =>
        c.readings.length > 1 ? (
          <Select
            key={`${c.char}-${i}`}
            size="small"
            value={choices?.[i] ?? c.picked}
            options={c.readings.map((r, ri) => ({ value: ri, label: `${c.char} ${r}` }))}
            onChange={(v) => {
              const next = [...(choices ?? defaultChoices(chars))];
              next[i] = v;
              onChange(next);
            }}
            style={{ minWidth: 96 }}
            data-testid={`reading-select-${i}`}
          />
        ) : (
          <Typography.Text key={`${c.char}-${i}`} style={{ fontSize: 13 }}>
            {c.char}
          </Typography.Text>
        ),
      )}
    </Flex>
  );
}
