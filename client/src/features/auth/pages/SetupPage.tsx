/**
 * 初始化向导页（2026-12-31：管理员是身份不是账号）：
 * 首次部署（系统无任何用户）时创建负责人的「个人账号」并成为平台首位超级管理员——
 * 需要一次性初始化凭证（服务端启动日志打印的 XXXX-XXXX，或运维用 BBC_SETUP_TOKEN 指定），
 * 证明操作者是部署者而不是先到的人。工号/姓名必填（不再有默认 admin / 平台管理员）。
 * 成功后自动登录进系统；已初始化系统不出现本页（1014 兜底跳回）。
 */

import { useEffect, useState, type CSSProperties } from 'react';
import { Alert, Button, Card, Flex, Form, Input, Typography } from 'antd';
import { Navigate, useNavigate } from 'react-router-dom';
import { apiSetupBootstrap, apiSetupStatus } from '../api/auth';
import { getErrorText } from '../../../shared/api/http';
import { Logo } from '../../../shared/ui/Logo';
import { APP_NAME, COPYRIGHT } from '../../../shared/brand';
import { useAuthStore } from '../store/auth';

type SetupPhase = 'checking' | 'uninitialized' | 'initialized';

/** 认证页居中壳（与 LoginPage 同源）：height:100% + 自身滚动，卡片 margin:auto 居中 */
const AUTH_PAGE_STYLE: CSSProperties = { height: '100%', overflowY: 'auto', display: 'flex', padding: 16 };

interface SetupValues {
  token: string;
  employeeNo: string;
  displayName: string;
  password: string;
}

export function SetupPage() {
  const navigate = useNavigate();
  const token = useAuthStore((s) => s.token);
  const login = useAuthStore((s) => s.login);
  const [phase, setPhase] = useState<SetupPhase>('checking');
  const [submitting, setSubmitting] = useState(false);
  const [errorText, setErrorText] = useState<string | null>(null);

  // 状态探测：已初始化（或探测失败按已初始化处理，防误导向导）→ 回登录页
  useEffect(() => {
    let alive = true;
    apiSetupStatus()
      .then((s) => alive && setPhase(s.initialized ? 'initialized' : 'uninitialized'))
      .catch(() => alive && setPhase('initialized'));
    return () => {
      alive = false;
    };
  }, []);

  if (token) return <Navigate to="/im" replace />;
  if (phase === 'initialized') return <Navigate to="/auth" replace />;

  const onFinish = async (values: SetupValues) => {
    setSubmitting(true);
    setErrorText(null);
    try {
      await apiSetupBootstrap(values.token.trim(), values.employeeNo.trim(), values.displayName.trim(), values.password);
      // 建户即关向导；口令仍在内存——直接走登录链路进系统
      await login(values.employeeNo.trim(), values.password);
      navigate('/im', { replace: true });
    } catch (err) {
      const code = (err as { code?: number }).code ?? 9004;
      const serverMsg = (err as { message?: string }).message;
      setErrorText(code === 1014 ? '系统已初始化，请直接登录' : (serverMsg || getErrorText(code)));
      if (code === 1014) setPhase('initialized');
      setSubmitting(false);
    }
  };

  return (
    <div style={AUTH_PAGE_STYLE}>
      <Card style={{ width: 380, margin: 'auto' }}>
        <Flex vertical align="center" gap={4} style={{ textAlign: 'center', marginBottom: 20 }}>
          <Logo size={44} />
          <Typography.Title level={4} style={{ margin: '8px 0 0' }}>
            欢迎使用 {APP_NAME}
          </Typography.Title>
          <Typography.Text type="secondary">首次部署 · 创建您的个人账号并成为平台首位超级管理员</Typography.Text>
        </Flex>

        {phase === 'checking' ? null : (
          <Form
            layout="vertical"
            onFinish={(values) => void onFinish(values as SetupValues)}
            disabled={submitting}
          >
            <Form.Item
              name="token"
              label="初始化凭证"
              tooltip="服务端启动日志中打印的一次性凭证（XXXX-XXXX），或运维用环境变量 BBC_SETUP_TOKEN 指定"
              rules={[{ required: true, message: '请输入初始化凭证' }]}
            >
              <Input placeholder="XXXX-XXXX（见服务端启动日志）" autoComplete="off" size="large" data-testid="setup-token" />
            </Form.Item>
            <Form.Item name="employeeNo" label="个人登录账号" rules={[{ required: true, message: '请输入登录账号（建议用自己的工号）' }, { max: 64, message: '≤64 字' }]}>
              <Input placeholder="用自己的工号，例如 pengzuyu" autoComplete="username" size="large" data-testid="setup-empno" />
            </Form.Item>
            <Form.Item name="displayName" label="姓名" rules={[{ required: true, message: '请输入真实姓名' }, { max: 64, message: '≤64 字' }]}>
              <Input placeholder="对外展示的真实姓名" size="large" data-testid="setup-name" />
            </Form.Item>
            <Form.Item name="password" label="登录密码" rules={[{ required: true, message: '请输入密码' }, { min: 8, message: '至少 8 位' }]}>
              <Input.Password placeholder="至少 8 位" autoComplete="new-password" size="large" data-testid="setup-password" />
            </Form.Item>
            <Form.Item
              name="confirm"
              label="确认密码"
              dependencies={['password']}
              rules={[
                { required: true, message: '请再次输入密码' },
                ({ getFieldValue }) => ({
                  validator: (_, v: string) =>
                    !v || v === getFieldValue('password') ? Promise.resolve() : Promise.reject(new Error('两次密码不一致')),
                }),
              ]}
            >
              <Input.Password placeholder="再次输入密码" autoComplete="new-password" size="large" />
            </Form.Item>

            {errorText ? <Alert type="error" showIcon message={errorText} style={{ marginBottom: 16 }} /> : null}

            <Button block size="large" htmlType="submit" loading={submitting} data-testid="setup-submit">
              完成初始化并进入
            </Button>
          </Form>
        )}

        <Typography.Text type="secondary" style={{ display: 'block', textAlign: 'center', fontSize: 12, marginTop: 16 }}>
          初始化只创建一个属于您的个人账号（不建共享 admin 号）；
          <br />之后的管理员在「管理 → 管理员管理」里授权或交接
          <br />{COPYRIGHT}
        </Typography.Text>
      </Card>
    </div>
  );
}
