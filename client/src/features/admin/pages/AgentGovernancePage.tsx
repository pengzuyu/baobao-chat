/**
 * Agent 治理（D10 PAD-14）：平台总闸 killswitch（紧急停止）。
 * 2026-12-06 模型直连：模型请求不再经公司网关，服务端没有计量数据——「活跃 Agent
 * 用户」列表（请求/tokens/会话数）与按人「撤销通道」入口随网关退役（没有数据源后
 * 恒空）；总闸保留，拦的是新票签发。要停用某人的 Agent，走组织用户页的「禁用用户」
 * （令牌一并吊销并强制下线）。
 * 会话明细在端侧 SQLite（D08）——服务端不掌握，登记。
 * D26-O2：Alert/Modal.confirm 化。
 */

import { useCallback, useEffect, useState } from 'react';
import { Alert, Flex, Modal, Typography } from 'antd';
import { Power } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { agentKillswitch } from '../api/admin';

export function AgentGovernancePage() {
  const [kill, setKill] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setError(null);
    try {
      setKill(await agentKillswitch());
    } catch (e) {
      setError(e instanceof Error ? e.message : '加载失败');
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const toggleKill = () => {
    const next = !kill;
    if (next) {
      Modal.confirm({
        title: '开启 Agent 平台总闸？',
        content: '开启后 Agent 票的签发即刻拒绝（1013）——所有人的公司 MCP、插件通道随之中断，直到关闭总闸。用户自配的模型供应商不经服务端，不受总闸约束。',
        okText: '开启总闸',
        okButtonProps: { danger: true },
        cancelText: '取消',
        onOk: () => runKillswitch(next),
      });
      return;
    }
    void runKillswitch(next);
  };

  const runKillswitch = async (next: boolean) => {
    setBusy(true);
    setError(null);
    try {
      setKill(await agentKillswitch(next));
    } catch (e) {
      setError(errText(e, '操作失败'));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div data-testid="admin-agent">
      <Flex align="center" gap={8} style={{ marginBottom: 16 }}>
        <Typography.Title level={5} style={{ margin: 0 }}>
          Agent 治理
        </Typography.Title>
        <span style={{ flex: 1 }} />
        <Button
          variant={kill ? 'danger' : 'primary'}
          disabled={busy}
          onClick={() => toggleKill()}
          data-testid="agent-killswitch-btn"
        >
          <Power size={14} /> 总闸：{kill ? '已拉起（紧急停止：Agent 票签发拒 1013）' : '运行中'}
        </Button>
      </Flex>
      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 8 }} /> : null}
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        模型请求由用户本机直连各自配置的供应商，不经过公司服务器，平台侧没有用量统计；总闸只约束公司签发的 Agent 票。
      </Typography.Text>
    </div>
  );
}
