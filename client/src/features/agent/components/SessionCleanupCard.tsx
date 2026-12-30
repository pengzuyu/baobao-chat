/**
 * Agent · 会话清理（2026-12-28「会话清理推荐」）：本地会话越攒越多——很久没活动的
 * 会话基本不会再打开，却一直占着 runtime.db 里的事件正文。本卡片给「清理推荐」：
 * - 候选判据：超过 N 天未活动（7/14/30 天可切）+ 非运行态（只 idle/ended/error）+
 *   用户会话（origin 有值的项目进化内部会话不进推荐：删了会断「看过程」与调度映射）
 * - 每行：勾选 + 标题（点开可先看再删）+ 最后活动 + 占用（事件条数/字节）；默认全选
 * - 删除走 store.cleanupSessions → 壳 session_cleanup_delete：RT 逐个 session.delete
 *   + VACUUM 把删掉的事件占的页当场还给文件系统，回执带库文件前后大小
 */

import { useCallback, useEffect, useMemo, useState } from 'react';
import { Checkbox, Flex, Modal, Segmented, Tag, Typography, message, theme } from 'antd';
import { Card } from 'antd';
import { RefreshCw, Trash2 } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { Button } from '../../../shared/ui/Button';
import { formatBytes } from '../../../shared/utils/format';
import { getAgentBridge } from '../bridge';
import type { SessionStorageItem } from '../bridge/types';
import { useAgentStore } from '../store/agent';

/** 阈值选项（天）：超过这么久没活动的会话进推荐 */
const DAY_OPTIONS = [7, 14, 30] as const;
const DEFAULT_DAYS = 14;

interface Candidate {
  id: string;
  title: string;
  updatedAt: number;
  events: number;
  bytes: number;
  workspace: string;
}

/** 相对时间（推荐列表只到「天/月/年」粒度，最近一天统一「今天」） */
function agoText(ts: number): string {
  const days = Math.floor((Date.now() - ts) / 86_400_000);
  if (days >= 365) return `${Math.floor(days / 365)} 年前`;
  if (days >= 30) return `${Math.floor(days / 30)} 个月前`;
  if (days >= 1) return `${days} 天前`;
  return '今天';
}

export function SessionCleanupCard() {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const sessions = useAgentStore((s) => s.sessions);
  const cleanupSessions = useAgentStore((s) => s.cleanupSessions);
  const [stats, setStats] = useState<Map<string, SessionStorageItem> | null>(null);
  const [statsErr, setStatsErr] = useState('');
  const [loading, setLoading] = useState(false);
  const [days, setDays] = useState<number>(DEFAULT_DAYS);
  // 默认全选推荐项：只记「被取消勾选」的 id（切阈值/重扫后自然回到全选）
  const [unchecked, setUnchecked] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);

  const scan = useCallback(async () => {
    setLoading(true);
    setStatsErr('');
    try {
      const items = await getAgentBridge().sessionStorage();
      setStats(new Map(items.map((it) => [it.id, it])));
    } catch (err) {
      setStatsErr(err instanceof Error ? err.message : String(err));
      setStats(new Map());
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void scan();
  }, [scan]);

  /** 本机用户会话（不含项目进化内部会话） */
  const userSessions = useMemo(() => sessions.filter((s) => !s.origin), [sessions]);
  const totalBytes = useMemo(() => {
    if (!stats) return 0;
    let sum = 0;
    for (const s of userSessions) sum += stats.get(s.id)?.bytes ?? 0;
    return sum;
  }, [stats, userSessions]);

  const candidates = useMemo<Candidate[]>(() => {
    if (!stats) return [];
    const cutoff = Date.now() - days * 86_400_000;
    const rows: Candidate[] = [];
    for (const s of userSessions) {
      // 运行态不推荐（回合进行中删不掉；刚活动过的也过不了时间线）
      if (!(s.status === 'idle' || s.status === 'ended' || s.status === 'error')) continue;
      if (s.updatedAt >= cutoff) continue;
      const st = stats.get(s.id);
      rows.push({
        id: s.id,
        title: s.title,
        updatedAt: s.updatedAt,
        events: st?.events ?? 0,
        bytes: st?.bytes ?? 0,
        workspace: s.workspace,
      });
    }
    // 最久没动的排前面
    rows.sort((a, b) => a.updatedAt - b.updatedAt);
    return rows;
  }, [userSessions, stats, days]);

  const selected = useMemo(() => candidates.filter((c) => !unchecked.has(c.id)), [candidates, unchecked]);
  const selectedBytes = useMemo(() => selected.reduce((n, c) => n + c.bytes, 0), [selected]);
  const allSelected = candidates.length > 0 && selected.length === candidates.length;

  const toggle = (id: string, on: boolean) =>
    setUnchecked((prev) => {
      const next = new Set(prev);
      if (on) next.delete(id);
      else next.add(id);
      return next;
    });

  const doDelete = async () => {
    if (selected.length === 0) return;
    setBusy(true);
    try {
      const res = await cleanupSessions(selected.map((c) => c.id));
      if (res.deleted.length > 0) {
        const vac = res.vacuum
          ? `，本地数据库 ${formatBytes(res.vacuum.beforeBytes)} → ${formatBytes(res.vacuum.afterBytes)}`
          : '';
        message.success(`已清理 ${res.deleted.length} 个会话${vac}`);
      }
      if (res.failed.length > 0) {
        message.warning(`有 ${res.failed.length} 个会话未能删除（回合可能正在运行）：${res.failed[0].message}`);
      }
      // 没删掉的「取消勾选」记性保留（用户特意留下的行不该删完一轮又变回勾选）
      const gone = new Set(res.deleted);
      setUnchecked((prev) => new Set([...prev].filter((id) => !gone.has(id))));
      await scan();
    } catch (err) {
      message.error(`清理失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  const confirmDelete = () => {
    if (selected.length === 0) return;
    Modal.confirm({
      title: `删除这 ${selected.length} 个会话？`,
      content: `共约 ${formatBytes(selectedBytes)} 聊天记录，删除后不可恢复；删完会压缩本地数据库回收磁盘空间。`,
      okText: '删除',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: doDelete,
    });
  };

  return (
    <Card
      size="small"
      title="会话清理"
      data-testid="session-cleanup-card"
      extra={
        <Button
          variant="text"
          size="small"
          icon={<RefreshCw size={13} aria-hidden />}
          loading={loading}
          onClick={() => void scan()}
        >
          重新扫描
        </Button>
      }
    >
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        很久没有活动的会话基本不会再打开，却一直占着本地数据库。下面列出超过所选天数未活动的会话——勾选确认后从本地删除，
        并把空出的磁盘空间还给文件系统。删除不可恢复；赛博包工头的内部会话不在此列。
      </Typography.Text>

      <Flex align="center" justify="space-between" wrap gap={8} style={{ marginTop: 10 }}>
        <Flex align="center" gap={8}>
          <Typography.Text style={{ fontSize: 12 }}>超过</Typography.Text>
          <Segmented
            size="small"
            value={days}
            options={DAY_OPTIONS.map((d) => ({ label: `${d} 天`, value: d }))}
            onChange={(v) => setDays(Number(v))}
          />
          <Typography.Text style={{ fontSize: 12 }}>未活动</Typography.Text>
        </Flex>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {statsErr
            ? `占用统计读取失败：${statsErr}`
            : stats
              ? `本机共 ${userSessions.length} 个会话 · 事件数据 ${formatBytes(totalBytes)}`
              : '正在统计本地会话占用…'}
        </Typography.Text>
      </Flex>

      {candidates.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 12 }}>
          {loading ? '正在扫描…' : `没有超过 ${days} 天未活动的会话——本地很干净。`}
        </Typography.Text>
      ) : (
        <>
          <Flex align="center" gap={8} style={{ marginTop: 10 }}>
            <Checkbox
              checked={allSelected}
              indeterminate={selected.length > 0 && !allSelected}
              onChange={(e) => setUnchecked(e.target.checked ? new Set() : new Set(candidates.map((c) => c.id)))}
            >
              <Typography.Text style={{ fontSize: 12 }}>全选（{candidates.length} 个）</Typography.Text>
            </Checkbox>
          </Flex>
          <div
            data-testid="cleanup-candidates"
            style={{
              marginTop: 6,
              maxHeight: 320,
              overflowY: 'auto',
              border: `1px solid ${token.colorBorderSecondary}`,
              borderRadius: token.borderRadius,
            }}
          >
            {candidates.map((c, i) => (
              <Flex
                key={c.id}
                data-testid="cleanup-row"
                data-id={c.id}
                align="center"
                gap={8}
                style={{
                  padding: '6px 10px',
                  borderTop: i === 0 ? undefined : `1px solid ${token.colorBorderSecondary}`,
                }}
              >
                <Checkbox checked={!unchecked.has(c.id)} onChange={(e) => toggle(c.id, e.target.checked)} />
                <div style={{ flex: 1, minWidth: 0 }}>
                  <Typography.Link
                    style={{ fontSize: 13, display: 'block', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
                    title={`打开会话看看：${c.title}`}
                    onClick={() => navigate(`/agent/s/${c.id}`)}
                  >
                    {c.title || '（无标题）'}
                  </Typography.Link>
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    最后活动 {agoText(c.updatedAt)}
                    {c.events > 0 ? ` · ${c.events} 条事件` : ' · 空会话'}
                    {c.workspace ? (
                      <>
                        {' · '}
                        <Tag style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '16px' }} bordered={false}>
                          {c.workspace.split(/[\\/]/).filter(Boolean).pop() ?? c.workspace}
                        </Tag>
                      </>
                    ) : null}
                  </Typography.Text>
                </div>
                <Typography.Text type="secondary" style={{ fontSize: 12, flexShrink: 0 }}>
                  {formatBytes(c.bytes)}
                </Typography.Text>
              </Flex>
            ))}
          </div>
          <Flex align="center" justify="space-between" gap={8} style={{ marginTop: 10 }}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              已选 {selected.length} 个 · 约 {formatBytes(selectedBytes)}
            </Typography.Text>
            <Button
              variant="danger"
              size="small"
              icon={<Trash2 size={13} aria-hidden />}
              disabled={selected.length === 0}
              loading={busy}
              onClick={confirmDelete}
            >
              删除所选{selected.length > 0 ? `（${selected.length}）` : ''}
            </Button>
          </Flex>
        </>
      )}
    </Card>
  );
}
