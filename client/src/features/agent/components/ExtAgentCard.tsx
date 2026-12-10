/**
 * 外部智能体接入授权卡（D30 批4，Agent 设置页；2026-11-25 随页迁入 agent 工作台域）：
 * 本机回环 A2A/MCP 面的状态、token 展示/复制/重发（=撤销），接入指引。
 * 知识检索按当前登录用户权限；会话与审批卡都在本 App 内——面随 App 生命周期。
 */

import { useEffect, useState } from 'react';
import { Alert, Card, List, Popconfirm, Space, Typography } from 'antd';
import { Check, Copy, Eye, EyeOff, RefreshCw } from 'lucide-react';
import { Button } from '../../../shared/ui/Button';
import { fetchExtAgentStatus, isExtAgentUiAvailable, regenExtAgentToken, type ExtAgentStatus } from '../../settings/api/extAgent';
import { APP_NAME } from '../../../shared/brand';

export function ExtAgentCard() {
  const [status, setStatus] = useState<ExtAgentStatus | null>(null);
  const [revealed, setRevealed] = useState(false);
  const [copied, setCopied] = useState(false);
  const [regenning, setRegen] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    if (!isExtAgentUiAvailable()) return;
    fetchExtAgentStatus().then(setStatus).catch((e) => setError(String(e)));
  }, []);

  if (!isExtAgentUiAvailable()) {
    return (
      <Card size="small" title="外部 Agent 接入">
        <Typography.Text type="secondary">桌面端功能——Web 预览不可用</Typography.Text>
      </Card>
    );
  }

  const token = status?.token ?? '';
  const masked = token ? `${token.slice(0, 8)}…${token.slice(-4)}` : '—';
  const port = status?.port ?? 0;

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      /* 剪贴板被拒（焦点策略）：手动选 copy */
    }
  };

  const regen = async () => {
    setRegen(true);
    setError('');
    try {
      await regenExtAgentToken();
      setStatus(await fetchExtAgentStatus());
    } catch (e) {
      setError(String(e));
    } finally {
      setRegen(false);
    }
  };

  return (
    <Card size="small" data-testid="agent-ext-agent" title="外部 Agent 接入（A2A / MCP）">
      <List
        size="small"
        dataSource={[
          {
            key: 'state',
            name: '接入面状态',
            desc: `127.0.0.1 本机回环，随 ${APP_NAME} 打开而在线；关闭 App 即下线`,
            control: status?.online ? (
              <Typography.Text type="success" style={{ fontSize: 12 }}>
                在线 · 127.0.0.1:{port}
              </Typography.Text>
            ) : (
              <Typography.Text type="secondary">未启动</Typography.Text>
            ),
          },
          {
            key: 'token',
            name: '本机 token',
            desc: '外部 Agent（Claude Code / zcode / bbc CLI）接入凭证；仅本机有效',
            control: (
              <Space size={4}>
                <Typography.Text code style={{ fontSize: 12 }}>
                  {revealed ? token : masked}
                </Typography.Text>
                <Button variant="secondary" size="small" onClick={() => setRevealed((v) => !v)}>
                  {revealed ? <EyeOff size={12} /> : <Eye size={12} />}
                </Button>
                <Button variant="secondary" size="small" onClick={() => void copy(token)}>
                  {copied ? <Check size={12} /> : <Copy size={12} />} 复制
                </Button>
                <Popconfirm
                  title="重新生成 token？"
                  description="既有外部接入立即失效（旧 token 401），需重新配置"
                  okText="重新生成"
                  cancelText="取消"
                  onConfirm={() => void regen()}
                >
                  <Button variant="secondary" size="small" loading={regenning}>
                    <RefreshCw size={12} /> 撤销并重发
                  </Button>
                </Popconfirm>
              </Space>
            ),
          },
        ]}
        renderItem={(row) => (
          <List.Item actions={[row.control]}>
            <div>
              <div>{row.name}</div>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                {row.desc}
              </Typography.Text>
            </div>
          </List.Item>
        )}
      />
      <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 4 }}>
        把 {APP_NAME} agent 当子智能体调用——知识检索/记忆/专家/公司工具按你的权限执行；审批卡会在本窗口弹出，请留意确认。
      </Typography.Paragraph>
      <Typography.Paragraph style={{ fontSize: 12, marginBottom: 2 }}>
        Claude Code 挂载步骤：
      </Typography.Paragraph>
      <Typography.Paragraph type="secondary" style={{ fontSize: 11, marginBottom: 2 }}>
        ① 调超时到 10 分钟（agent 一次任务常超 Claude Code 缺省 1 分钟首字节超时，须先调）——把下面的 env 块合并进 ~/.claude/settings.json（Windows 为 %USERPROFILE%\.claude\settings.json；已有 env 块则只加这两行），重开 claude 生效：
      </Typography.Paragraph>
      <Typography.Paragraph code copyable style={{ fontSize: 11, whiteSpace: 'pre-wrap', marginBottom: 6 }}>
        {`{\n  "env": {\n    "MCP_TOOL_TIMEOUT": "600000",\n    "CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT": "600000"\n  }\n}`}
      </Typography.Paragraph>
      <Typography.Paragraph type="secondary" style={{ fontSize: 11, marginBottom: 2 }}>
        ② 挂载（-s user 全局，任意目录可用）：
      </Typography.Paragraph>
      <Typography.Paragraph code copyable style={{ fontSize: 11, whiteSpace: 'pre-wrap', marginBottom: 6 }}>
        {`claude mcp add -s user --transport http bbc http://127.0.0.1:${port}/mcp \\\n  --header "Authorization: Bearer ${token}"`}
      </Typography.Paragraph>
      <Typography.Paragraph type="secondary" style={{ fontSize: 11, marginBottom: 2 }}>
        ③ 卸载（撤销并重发 token 后也需先卸载再重新挂载）：
      </Typography.Paragraph>
      <Typography.Paragraph code copyable style={{ fontSize: 11, whiteSpace: 'pre-wrap', marginBottom: 6 }}>
        {`claude mcp remove bbc -s user`}
      </Typography.Paragraph>
      <Typography.Paragraph style={{ fontSize: 12, marginBottom: 2 }}>
        CLI（bbc ask）：
      </Typography.Paragraph>
      <Typography.Paragraph code copyable style={{ fontSize: 11, whiteSpace: 'pre-wrap' }}>
        {`bbc ask "帮我查一下…"        # 新会话\nbbc ask --session <id> "续问"  # 续聊`}
      </Typography.Paragraph>
      {error ? <Alert type="error" showIcon message={error} /> : null}
    </Card>
  );
}
