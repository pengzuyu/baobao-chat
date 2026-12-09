/**
 * 群成员侧栏（2026-12-18 用户需求：消息流左侧常驻群员列表，可展开/收起）：
 * - 只读列表：头像+在线点+展示名（我标注）+角色徽标（群主/管理员，同详情栏成员 tab 口径）
 * - 管理（owner/admin）：顶部「邀请成员」入口（PersonPickerModal，排除已有成员）
 * - 数据：fetchConvMembers 直拉；conv.updated 推送经 ChatPage 的 mergeConvDetail 变更
 *   （memberCount 变化）触发重拉——面板自身只在 convId/计数变化时请求
 * - 收展：ChatPage 持 SplitCollapseTab（可拖宽+点击收起，bbc:split:im-members 持久化），
 *   收起后仅剩 24px 把手竖条；XL/L 显示，M/S 档不占位（详情栏成员 tab 兜底）
 */

import { useEffect, useState } from 'react';
import { Alert, Tag, Typography, theme } from 'antd';
import { UserPlus } from 'lucide-react';
import { Avatar } from '../../../shared/ui/Avatar';
import { PresenceBadge, toPresenceStatus } from '../../../shared/ui/PresenceDot';
import { Button } from '../../../shared/ui/Button';
import { fetchConvMembers } from '../api/im';
import { PersonPickerModal } from './PersonPicker';
import { memberAdd } from '../api/im';
import { useImStore } from '../store/im';
import type { ConversationMember, MemberRole } from '../model/types';

const ROLE_LABEL: Record<number, string> = { 1: '群主', 2: '管理员', 3: '成员', 4: '发布者' };

function roleTagColor(role: number): string | undefined {
  if (role === 1) return 'geekblue';
  if (role === 2) return 'orange';
  return undefined;
}

interface GroupMembersPanelProps {
  convId: string;
  /** 成员数（conv 摘要变化触发重拉；invite 后由 memberAdd 成功回灌） */
  memberCount: number;
  myUid: string;
  myRole?: MemberRole;
  /** 活跃会话才可邀人（已解散只读） */
  active: boolean;
}

export function GroupMembersPanel({ convId, memberCount, myUid, myRole, active }: GroupMembersPanelProps) {
  const { token } = theme.useToken();
  const presence = useImStore((s) => s.presence);
  const [members, setMembers] = useState<ConversationMember[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [inviteOpen, setInviteOpen] = useState(false);
  const isMgr = myRole === 1 || myRole === 2;

  useEffect(() => {
    let stale = false;
    setError(null);
    fetchConvMembers(convId)
      .then((items) => {
        if (!stale) setMembers(items);
      })
      .catch(() => {
        if (!stale) setError('成员加载失败');
      });
    return () => {
      stale = true;
    };
  }, [convId, memberCount]);

  return (
    <div style={{ height: '100%', display: 'flex', flexDirection: 'column', background: 'var(--bbc-bg-chrome)' }} data-testid="group-members-panel">
      <div
        style={{
          flexShrink: 0,
          height: 52,
          padding: '0 12px',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
        }}
      >
        <Typography.Text strong style={{ fontSize: 14 }}>
          群成员 {members.length || memberCount}
        </Typography.Text>
        {isMgr && active ? (
          <Button variant="text" size="small" icon={<UserPlus size={15} />} onClick={() => setInviteOpen(true)} title="邀请成员" data-testid="members-invite" />
        ) : null}
      </div>
      <div style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: '4px 12px' }}>
        {error ? <Alert type="error" showIcon message={error} /> : null}
        {members.map((m) => (
          <div key={m.uid} style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '6px 0' }}>
            <PresenceBadge status={toPresenceStatus(presence[m.uid])}>
              <Avatar name={m.displayName} size={28} />
            </PresenceBadge>
            <Typography.Text ellipsis style={{ fontSize: 13, flex: 1, minWidth: 0 }} title={`${m.displayName}（${m.uid}）`}>
              {m.uid === myUid ? `${m.displayName}（我）` : m.displayName}
            </Typography.Text>
            {m.role !== 3 ? (
              <Tag color={roleTagColor(m.role)} style={{ fontSize: 10, lineHeight: '16px', paddingInline: 5, marginInlineEnd: 0 }}>
                {ROLE_LABEL[m.role]}
              </Tag>
            ) : null}
          </div>
        ))}
      </div>
      <PersonPickerModal
        open={inviteOpen}
        title="邀请成员加入群聊"
        multiple
        excludeUids={members.map((m) => m.uid)}
        onClose={() => setInviteOpen(false)}
        onConfirm={(picked) => {
          if (picked.length === 0) return;
          void memberAdd(convId, picked.map((p) => p.uid)).then(() => {
            setInviteOpen(false);
            fetchConvMembers(convId).then((items) => setMembers(items));
          });
        }}
      />
    </div>
  );
}
