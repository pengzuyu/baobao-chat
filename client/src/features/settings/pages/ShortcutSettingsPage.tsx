/**
 * 设置 · 快捷键（D01 §9 总表渲染 / EXECUTION-PLAN D14）：
 * v0.1 =权威速查表（只读，仅列已生效键位）——键位为 D01 §9 全局冻结约定，
 * 自定义键位映射随全局快捷键框架阶段二（当前各组件 onKeyDown 硬编码消费；
 * 框架化后本页开放改键+冲突检测，登记）。
 * D26-O3：速查表→antd Table（键位→Typography.Text keyboard；settings-* 退役）。
 * 2026-12-09：截图快捷键先行可改（全局热键唯一已框架化的一条，壳侧 global-shortcut
 * 注册；其它键位仍为 onKeyDown 硬编码——冲突检测=注册失败即报「已被占用」）。
 */

import { useEffect, useState, type ReactNode } from 'react';
import { Card, Flex, Switch, Table, Tooltip, Typography, message } from 'antd';
import { RotateCcw } from 'lucide-react';
import { isTauriHost } from '../../im/utils/fileDownload';
import {
  displayShotHotkey,
  getShotHideApp,
  getShotHotkey,
  isMacHost,
  resetShotHotkey,
  setShotHideApp,
  setShotHotkey,
} from '../../im/utils/screenshot';

const MOD = isMacHost ? '⌘' : 'Ctrl';
/** 与壳侧 DEFAULT_HOTKEY 对应的展示串（重置钮判断「是否已自定义」用） */
const DEFAULT_HOTKEY = 'Ctrl+Alt+A';

/** 键盘事件 → 壳侧键位串（修饰键在前、主键末尾；与 global-hotcut 的 serde 名对齐） */
function hotkeyFromEvent(e: React.KeyboardEvent): string | null {
  const mods: string[] = [];
  if (e.ctrlKey) mods.push('Ctrl');
  if (e.altKey) mods.push('Alt');
  if (e.shiftKey) mods.push('Shift');
  // macOS：Meta 是 ⌘（壳侧 Super）；Windows：Meta 也是 Super（Win 键，少用但允许）
  if (e.metaKey) mods.push('Super');
  const k = e.key;
  if (['Control', 'Alt', 'Shift', 'Meta'].includes(k)) return null; // 只按修饰键不成键位
  let code: string;
  if (/^[a-zA-Z]$/.test(k)) code = `Key${k.toUpperCase()}`;
  else if (/^[0-9]$/.test(k)) code = `Digit${k}`;
  else if (/^F([1-9]|1[0-2])$/.test(k)) code = k;
  else {
    const map: Record<string, string> = {
      ',': 'Comma', '.': 'Period', '/': 'Slash', ';': 'Semicolon', "'": 'Quote',
      '[': 'BracketLeft', ']': 'BracketRight', '\\': 'Backslash', '`': 'Backquote',
      '-': 'Minus', '=': 'Equal', ' ': 'Space', ArrowUp: 'ArrowUp', ArrowDown: 'ArrowDown',
      ArrowLeft: 'ArrowLeft', ArrowRight: 'ArrowRight',
    };
    code = map[k] ?? '';
    if (!code) return null;
  }
  // 至少一个修饰键 + 主键（避免单字母占掉正常输入）
  if (mods.length === 0) return null;
  return [...mods, code].join('+');
}

/** 可录制的键位框：点击进入录制态，下一次合法组合即保存（Esc 取消录制）；已自定义时出「重置」钮 */
function HotkeyRecorder() {
  const [hotkey, setHotkey] = useState('');
  const [recording, setRecording] = useState(false);
  const customized = !!hotkey && hotkey !== DEFAULT_HOTKEY;
  useEffect(() => {
    if (!isTauriHost()) return;
    void getShotHotkey().then(setHotkey);
  }, []);

  const onSave = async (next: string) => {
    const err = await setShotHotkey(next);
    if (err) {
      message.warning(err);
      return;
    }
    setHotkey(next);
    message.success(`截图快捷键已设为 ${displayShotHotkey(next)}`);
  };

  const onReset = async () => {
    const err = await resetShotHotkey();
    if (err) {
      message.warning(err);
      return;
    }
    setHotkey(DEFAULT_HOTKEY);
    message.success(`截图快捷键已重置为 ${displayShotHotkey(DEFAULT_HOTKEY)}`);
  };

  const style: React.CSSProperties = {
    display: 'inline-flex',
    alignItems: 'center',
    gap: 6,
    height: 30,
    padding: '0 10px',
    borderRadius: 6,
    border: `1.5px solid ${recording ? '#2F7CE6' : 'transparent'}`,
    background: recording ? 'rgba(47,124,230,0.08)' : 'rgba(127,127,127,0.08)',
    fontFamily: 'inherit',
    fontSize: 13,
    cursor: 'pointer',
    outline: 'none',
    minWidth: 120,
  };

  return (
    <Flex align="center" gap={10} wrap="wrap">
      <div
        role="button"
        tabIndex={0}
        data-testid="shot-hotkey"
        style={style}
        onClick={() => setRecording(true)}
        onKeyDown={(e) => {
          if (!recording) return;
          if (e.key === 'Escape') {
            e.preventDefault();
            setRecording(false);
            return;
          }
          const next = hotkeyFromEvent(e);
          if (!next) return;
          e.preventDefault();
          e.stopPropagation();
          setRecording(false);
          void onSave(next);
        }}
        onBlur={() => setRecording(false)}
      >
        {recording ? (
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>按下新的快捷键…（Esc 取消）</Typography.Text>
        ) : (
          <>
            <Typography.Text keyboard>{displayShotHotkey(hotkey || '…')}</Typography.Text>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>点击修改</Typography.Text>
          </>
        )}
      </div>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        全局生效（应用在后台也可唤醒）；与微信 ⌥⌘A / QQ ⌃⌘A 等同占一个组合时后注册者失效，被占用会提示
      </Typography.Text>
      {customized && (
        <Typography.Link
          data-testid="shot-hotkey-reset"
          onClick={() => void onReset()}
          style={{ fontSize: 12, display: 'inline-flex', alignItems: 'center', gap: 4, whiteSpace: 'nowrap' }}
        >
          <RotateCcw size={12} /> 重置为默认
        </Typography.Link>
      )}
    </Flex>
  );
}

/** 「截图时隐藏本应用」开关：开=截图画面里没有本窗口（截不到自身界面）；关=可截本应用界面（默认） */
function HideAppSwitch() {
  const [hide, setHide] = useState(false);
  const [loaded, setLoaded] = useState(false);
  useEffect(() => {
    if (!isTauriHost()) return;
    void getShotHideApp().then((v) => {
      setHide(v);
      setLoaded(true);
    });
  }, []);

  const onChange = async (next: boolean) => {
    const err = await setShotHideApp(next);
    if (err) {
      message.warning(err);
      return;
    }
    setHide(next);
    message.success(next ? '截图时将隐藏本应用（画面里没有它）' : '截图时将保留本应用窗口（可以截到它）');
  };

  return (
    <Tooltip
      title={
        hide
          ? '截图画面里没有 BaobaoChat 窗口，截不到自身界面'
          : '截图画面保留 BaobaoChat 窗口，可以截取本应用界面（微信 / 系统截图同款）'
      }
    >
      <Flex align="center" gap={6}>
        <Switch
          size="small"
          data-testid="shot-hide-app"
          aria-label="截图时隐藏本应用"
          checked={hide}
          disabled={isTauriHost() && !loaded}
          onChange={(v) => void onChange(v)}
        />
        <Typography.Text style={{ fontSize: 12 }}>截图时隐藏本应用</Typography.Text>
      </Flex>
    </Tooltip>
  );
}

/** D01 §9 权威总表（已生效子集；⌥↑↓ 切会话未实现暂不列） */
const SHORTCUTS: Array<{ keys: string; label: string; scope: string; custom?: ReactNode }> = [
  { keys: `${MOD} + K`, label: '全局搜索（跨消息/知识库/联系人）', scope: '全局' },
  { keys: `${MOD} + F`, label: '当前会话内搜索', scope: '会话' },
  { keys: `${MOD} + ,`, label: '打开设置', scope: '全局' },
  { keys: `Esc`, label: '逐层关闭浮层（弹窗→抽屉→搜索）', scope: '全局' },
  { keys: `${MOD} + ⇧ + .`, label: 'Agent 紧急停止（全局生效）', scope: '全局' },
  { keys: `${MOD} + ⇧ + D`, label: '开发者面板（全局开关）', scope: '全局' },
  {
    keys: `截图键`,
    label: '截图（选区/形状/文字标注，双击完成进剪贴板并插入输入框；Esc 退出）',
    scope: '全局',
    custom: (
      <Flex align="center" gap={16} wrap="wrap">
        <HotkeyRecorder />
        <HideAppSwitch />
      </Flex>
    ),
  },
  { keys: `Enter / ⇧+Enter`, label: '发送 / 换行（会话输入框）', scope: '输入框' },
];

export function ShortcutSettingsPage() {
  const columns = [
    {
      title: '键位',
      dataIndex: 'keys',
      width: 170,
      render: (v: string, row: (typeof SHORTCUTS)[number]) => (row.custom ?? <Typography.Text keyboard>{v}</Typography.Text>),
    },
    { title: '作用', dataIndex: 'label' },
    { title: '作用域', dataIndex: 'scope', width: 90 },
  ];

  return (
    <div data-testid="settings-shortcuts">
      <Typography.Title level={5} style={{ margin: 0, marginBottom: 16 }}>
        快捷键
      </Typography.Title>

      <Card size="small">
        <Typography.Paragraph type="secondary" style={{ marginBottom: 12, fontSize: 12 }}>
          以下为 D01 §9 全局冻结键位；截图快捷键已可自定义（点键位后按新组合）。
          其余键位随全局快捷键框架开放改键+冲突检测。
        </Typography.Paragraph>
        <Table
          rowKey="keys"
          size="small"
          columns={columns}
          dataSource={SHORTCUTS}
          pagination={false}
          data-testid="shortcut-table"
          onRow={() => ({ 'data-testid': 'shortcut-row' } as React.HTMLAttributes<HTMLTableRowElement>)}
        />
      </Card>
    </div>
  );
}
