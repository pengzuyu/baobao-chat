// adminservice 单元测试（内存仓储；D10 阶段一务实版）：
// 覆盖：管理员判定两口径（scope/白名单）/ 用户禁用踢线+吊销+审计幂等 /
// 敏感词 CRUD 冲突与热更源 / 用量三维护度聚合 / 审计时间线。
package adminservice

import (
	"context"
	"fmt"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/admin/api"
	adminrepo "github.com/baobaochat/server/internal/admin/repo"
	"github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	errx "github.com/baobaochat/server/internal/platform/errors"
)

// effectCounter 写副作用记录（断言禁用即踢线/吊销语义；uid 均 uuid 串）
type effectCounter struct {
	aliceID, bobID string
	notified       map[string]string // perm.changed 单播记录（NotifyUser 闭包写入）
	kicked         []string
	revoked        []string
	oidcRevoked    []string
	stateChanged   []string
	leftConvs      map[string]int // uid → 退群数（LeaveAllConvs 闭包写入）
	ownedConvs     map[string][]orgapi.OwnedConv
}

func (c *effectCounter) kick(uid string) int { c.kicked = append(c.kicked, uid); return 1 }

func (c *effectCounter) notify(_ int64, uid string, event string, _ map[string]any) {
	if c.notified == nil {
		c.notified = map[string]string{}
	}
	c.notified[uid] = event
}
func (c *effectCounter) revoke(_ context.Context, uid string) error {
	c.revoked = append(c.revoked, uid)
	return nil
}

// newFixture 内存夹具：alice（admin scope）+ bob（普通）+ 管理服务（含副作用计数）
func newFixture(adminAccounts []string) (*Service, *orgrepo.Memory, adminrepo.Repo, *effectCounter) {
	orgRepo := orgrepo.NewMemory()
	ctx := context.Background()
	alice, _ := orgRepo.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "alice", DisplayName: "Alice",
		Status: orgapi.UserStatusActive,
		Scopes: []string{"im:message:send", "admin", "admin:user:manage"},
	})
	bob, _ := orgRepo.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "bob", DisplayName: "Bob",
		Status: orgapi.UserStatusActive, Scopes: []string{"im:message:send"},
	})
	store := adminrepo.NewMemory()
	fx := &effectCounter{aliceID: alice.ID, bobID: bob.ID}
	roles := adminrepo.NewMemoryRoles()
	_, _ = roles.InsertRole(ctx, adminrepo.Role{TenantID: 1, Name: "管理员", IsBuiltin: true, Permissions: []string{"admin"}})
	svc := New(orgRepo, orgRepo, store, roles, adminrepo.NewMemoryNotices(), adminrepo.NewToolPolicyMemory(), Options{
		ScopesOf: roles.PermissionPointsOf, // RBAC 阶段二：与 main 装配同口径（角色聚合）
		CreateUser: func(ctx context.Context, u orgapi.User) (orgapi.User, error) {
			return orgRepo.CreateUser(ctx, u)
		},
		AttachDeptMember: func(ctx context.Context, tenantID int64, userID string, deptID int64, isPrimary bool) error {
			return orgRepo.AttachUser(ctx, tenantID, userID, deptID, isPrimary)
		},
		// 批量导入目标组织预检（与 main 装配同口径：ListTree 全量树走查）
		DeptExists: func(ctx context.Context, tenantID, deptID int64) (bool, error) {
			tree, err := orgRepo.ListTree(ctx, tenantID)
			if err != nil {
				return false, err
			}
			var walk func(nodes []orgapi.DeptNode) bool
			walk = func(nodes []orgapi.DeptNode) bool {
				for _, n := range nodes {
					if n.ID == deptID || walk(n.Children) {
						return true
					}
				}
				return false
			}
			return walk(tree), nil
		},
		MailDomain: "corp.io", // 生成邮箱断言域（区分默认 bbc.io）
		HashPassword: func(p string) (string, error) { return "pbkdf2$test$" + p, nil },
		UsersTotal:       func(context.Context, int64) (int64, error) { return 2, nil },
		OnlineNow:        func() int64 { return 2 },
		ConvsActiveSince: func(context.Context, int64, time.Time) (int64, error) { return 1, nil },
		MsgsSince:        func(context.Context, int64, time.Time) (int64, error) { return 5, nil },
		KBDocs:           func(context.Context, int64) (int64, error) { return 3, nil },
		FileBytes:        func(context.Context, int64) (int64, error) { return 1024, nil },
		KickUser:         fx.kick,
		RevokeSessions:   fx.revoke,
		RevokeOIDC: func(ctx context.Context, uid string) {
			fx.oidcRevoked = append(fx.oidcRevoked, uid)
		},
		OwnedConvs: func(ctx context.Context, uid string) ([]orgapi.OwnedConv, error) {
			return fx.ownedConvs[uid], nil
		},
		LeaveAllConvs: func(ctx context.Context, uid string) (int, error) {
			n := fx.leftConvs[uid]
			if fx.leftConvs == nil {
				fx.leftConvs = map[string]int{}
			}
			fx.leftConvs[uid] = 0 // 消费后清零
			return n, nil
		},
		OnUserStateChange: func(uid string) {
			fx.stateChanged = append(fx.stateChanged, uid)
		},
		AdminAccounts: adminAccounts,
		NotifyUser:    fx.notify,
	})
	return svc, orgRepo, store, fx
}

func TestIsAdmin(t *testing.T) {
	svc, _, _, fx := newFixture(nil)
	ctx := context.Background()
	if !svc.IsAdmin(ctx, 1, fx.aliceID) {
		t.Fatal("alice（admin scope）应为管理员")
	}
	if svc.IsAdmin(ctx, 1, fx.bobID) {
		t.Fatal("bob（无 admin scope）不应为管理员")
	}
	// 白名单口径：无 scope 但 empno 命中
	svc2, _, _, fx2 := newFixture([]string{"bob"})
	if !svc2.IsAdmin(ctx, 1, fx2.bobID) {
		t.Fatal("empno 白名单命中应为管理员")
	}
	if svc2.IsAdmin(ctx, 1, "00000000-0000-0000-0000-00000000000f") {
		t.Fatal("不存在用户不应判管理员")
	}
}

func TestDashboard(t *testing.T) {
	svc, _, _, _ := newFixture(nil)
	d, err := svc.Dashboard(context.Background(), 1)
	if err != nil {
		t.Fatalf("Dashboard: %v", err)
	}
	if d.UsersTotal != 2 || d.OnlineNow != 2 || d.SessionsToday != 1 || d.MsgsToday != 5 || d.KBDocs != 3 || d.FileStorageBytes != 1024 {
		t.Fatalf("指标不符: %+v", d)
	}
}

func TestSetUserStatusDisableFlow(t *testing.T) {
	svc, _, _, fx := newFixture(nil)
	ctx := context.Background()

	// 自我禁用拒绝（防自锁）
	if _, err := svc.SetUserStatus(ctx, 1, fx.aliceID, fx.aliceID, orgapi.UserStatusDisabled); err == nil {
		t.Fatal("自我禁用应拒绝")
	}
	// 禁用 bob：状态落库 + 踢线 + 吊销 + 审计
	u, err := svc.SetUserStatus(ctx, 1, fx.aliceID, fx.bobID, orgapi.UserStatusDisabled)
	if err != nil {
		t.Fatalf("禁用失败: %v", err)
	}
	if u.Status != orgapi.UserStatusDisabled {
		t.Fatalf("状态应 disabled, got %d", u.Status)
	}
	if len(fx.kicked) != 1 || fx.kicked[0] != fx.bobID {
		t.Fatalf("应踢线 bob, got %v", fx.kicked)
	}
	if len(fx.revoked) != 1 || fx.revoked[0] != fx.bobID {
		t.Fatalf("应吊销 bob refresh, got %v", fx.revoked)
	}
	page, err := svc.ListAudit(ctx, 1, 0, 20)
	if err != nil || len(page.Items) != 1 {
		t.Fatalf("审计应 1 条: %v %d", err, len(page.Items))
	}
	if page.Items[0].Action != "user.disable" || page.Items[0].OperatorName != "Alice" {
		t.Fatalf("审计行不符: %+v", page.Items[0])
	}
	// 重复禁用（幂等）：无新副作用/审计
	if _, err := svc.SetUserStatus(ctx, 1, fx.aliceID, fx.bobID, orgapi.UserStatusDisabled); err != nil {
		t.Fatalf("重复禁用应幂等: %v", err)
	}
	if len(fx.kicked) != 1 || len(fx.revoked) != 1 {
		t.Fatal("幂等禁用不应重复踢线/吊销")
	}
	// 启用恢复：审计 user.enable（时间线最前）
	if _, err := svc.SetUserStatus(ctx, 1, fx.aliceID, fx.bobID, orgapi.UserStatusActive); err != nil {
		t.Fatalf("启用失败: %v", err)
	}
	page2, _ := svc.ListAudit(ctx, 1, 0, 20)
	if len(page2.Items) != 2 || page2.Items[0].Action != "user.enable" {
		t.Fatalf("启用应记审计: %+v", page2.Items)
	}
}

func TestListUsersFilterAndPaging(t *testing.T) {
	svc, _, _, fx := newFixture(nil)
	ctx := context.Background()
	// keyword 命中（工号/姓名/邮箱）
	page, err := svc.ListUsers(ctx, 1, "bo", 0, "", 20)
	if err != nil || len(page.Items) != 1 || page.Items[0].EmployeeNo != "bob" {
		t.Fatalf("keyword=bo 应仅 bob: %v %+v", err, page.Items)
	}
	// status 过滤
	if _, err := svc.SetUserStatus(ctx, 1, fx.aliceID, fx.bobID, orgapi.UserStatusDisabled); err != nil {
		t.Fatal(err)
	}
	page, _ = svc.ListUsers(ctx, 1, "", orgapi.UserStatusDisabled, "", 20)
	if len(page.Items) != 1 || page.Items[0].EmployeeNo != "bob" {
		t.Fatalf("status=2 应仅 bob: %+v", page.Items)
	}
	// limit=1 翻页：两页取全（id 升序 cursor；uuid 串直通）
	p1, _ := svc.ListUsers(ctx, 1, "", 0, "", 1)
	if !p1.HasMore || len(p1.Items) != 1 {
		t.Fatalf("首页应 1 条 + has_more: %+v", p1)
	}
	p2, err := svc.ListUsers(ctx, 1, "", 0, p1.NextCursor, 1)
	if err != nil || len(p2.Items) != 1 || p2.HasMore {
		t.Fatalf("次页应 1 条到底: %v %+v", err, p2)
	}
}

func TestSensitiveWordCRUDAndHotSource(t *testing.T) {
	svc, _, store, fx := newFixture(nil)
	ctx := context.Background()

	w, err := svc.AddSensitiveWord(ctx, 1, fx.aliceID, "测试词", "e2e")
	if err != nil {
		t.Fatalf("新增敏感词: %v", err)
	}
	if w.Mode != 1 || !w.Enabled {
		t.Fatalf("默认应 mode=1 拦截启用: %+v", w)
	}
	// UK 冲突拒绝
	if _, err := svc.AddSensitiveWord(ctx, 1, fx.aliceID, "测试词", ""); err == nil {
		t.Fatal("重复词应拒绝")
	}
	// 热更源即时可见（message 域 3005 校验数据源）
	words, err := store.EnabledSensitiveWords(ctx, 1)
	if err != nil || len(words) != 1 || words[0] != "测试词" {
		t.Fatalf("热更源应含 测试词: %v %v", err, words)
	}
	// 列表 + 全量计数
	page, err := svc.ListSensitiveWords(ctx, 1, 0, 20)
	if err != nil || page.Total != 1 || len(page.Items) != 1 {
		t.Fatalf("列表不符: %v %+v", err, page)
	}
	// 删除后热更源清空
	id, _ := strconv.ParseInt(w.ID, 10, 64)
	if err := svc.DeleteSensitiveWord(ctx, 1, fx.aliceID, id); err != nil {
		t.Fatalf("删除: %v", err)
	}
	words, _ = store.EnabledSensitiveWords(ctx, 1)
	if len(words) != 0 {
		t.Fatalf("删除后热更源应为空: %v", words)
	}
	if err := svc.DeleteSensitiveWord(ctx, 1, fx.aliceID, 999); err == nil {
		t.Fatal("删不存在词应报错")
	}
	// 审计：add + delete 两条
	audit, _ := svc.ListAudit(ctx, 1, 0, 20)
	if len(audit.Items) != 2 {
		t.Fatalf("词库写操作应记 2 条审计: %d", len(audit.Items))
	}
}

func TestAgentPolicySnapshot(t *testing.T) {
	svc, _, _, _ := newFixture(nil)
	p, err := svc.AgentPolicy(context.Background(), 1)
	if err != nil {
		t.Fatalf("AgentPolicy: %v", err)
	}
	if p.Source != "default" || p.Policy["tool_mode"] != "allowlist" {
		t.Fatalf("默认快照不符: %+v", p)
	}
}

func TestRoleEditorCRUDAndGrants(t *testing.T) {
	svc, _, _, fx := newFixture([]string{"alice"})
	ctx := context.Background()
	aliceID := fx.aliceID // operator（uuid 串；授权目标用夹具真实用户，GrantRole 存在性校验）

	// 创建（权限点格式校验）
	bad, err := svc.CreateRole(ctx, 1, aliceID, "开发", "", []string{"非法点"})
	if err == nil || bad != nil {
		t.Fatal("非法权限点应拒")
	}
	r1, err := svc.CreateRole(ctx, 1, aliceID, "开发者", "自定义", []string{"im:message:send", "kb:query:use"})
	if err != nil || r1.ID == 0 {
		t.Fatalf("create: %v", err)
	}
	// 同名冲突
	if _, err := svc.CreateRole(ctx, 1, aliceID, "开发者", "", nil); err == nil {
		t.Fatal("同名应拒")
	}
	// 更新
	if err := svc.UpdateRole(ctx, 1, aliceID, r1.ID, "开发者2", "", []string{"im:message:send"}); err != nil {
		t.Fatalf("update: %v", err)
	}
	// 授权/重复授权/列表
	if err := svc.GrantRole(ctx, 1, aliceID, fx.bobID, r1.ID, 4, 0); err != nil {
		t.Fatalf("grant: %v", err)
	}
	if err := svc.GrantRole(ctx, 1, aliceID, fx.bobID, r1.ID, 4, 0); err == nil {
		t.Fatal("重复授权应拒")
	}
	grants, err := svc.ListUserGrants(ctx, 1, fx.bobID)
	if err != nil || len(grants) != 1 {
		t.Fatalf("grants: %v %+v", err, grants)
	}
	// 角色列表含授权计数 + 内置种子
	roles, err := svc.ListRoles(ctx, 1)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	var mine *adminapi.RoleDTO
	builtin := 0
	for i := range roles {
		if roles[i].ID == r1.ID {
			mine = &roles[i]
		}
		if roles[i].IsBuiltin {
			builtin++
		}
	}
	if mine == nil || mine.UserCount != 1 || mine.Name != "开发者2" {
		t.Fatalf("角色行: %+v", mine)
	}
	if builtin == 0 {
		t.Fatal("内置角色种子缺失（测试夹具需灌）")
	}
	// 收回 + 删除（级联）
	if err := svc.RevokeRole(ctx, 1, aliceID, grants[0].ID); err != nil {
		t.Fatalf("revoke: %v", err)
	}
	if err := svc.DeleteRole(ctx, 1, aliceID, r1.ID); err != nil {
		t.Fatalf("delete: %v", err)
	}
	// 内置角色不可删
	for _, r := range roles {
		if r.IsBuiltin {
			if err := svc.DeleteRole(ctx, 1, aliceID, r.ID); err == nil {
				t.Fatal("内置角色应拒删")
			}
			break
		}
	}
}

func TestPublishNotice(t *testing.T) {
	svc, orgRepo, store, _ := newFixture([]string{"alice"})
	ctx := context.Background()
	// 广播闭包观测（重建 service 注入闭包——opts 为值语义）
	var gotTitle, gotDigest string
	withBC := New(orgRepo, orgRepo, store, adminrepo.NewMemoryRoles(), adminrepo.NewMemoryNotices(), adminrepo.NewToolPolicyMemory(), Options{
		BroadcastNotice: func(_ context.Context, _ int64, title, digest string) int {
			gotTitle, gotDigest = title, digest
			return 2
		},
	})
	svc = withBC
	// 校验
	if _, err := svc.PublishNotice(ctx, 1, "10001", "", "正文"); err == nil {
		t.Fatal("空标题应拒")
	}
	if _, err := svc.PublishNotice(ctx, 1, "10001", strings.Repeat("长", 101), "正文"); err == nil {
		t.Fatal("超长标题应拒")
	}
	n, err := svc.PublishNotice(ctx, 1, "10001", "停机维护公告", "今晚 22:00-24:00 停机\n影响：全部服务")
	if err != nil || n.ID == 0 {
		t.Fatalf("publish: %v", err)
	}
	if n.Reach != 2 {
		t.Fatalf("触达快照: %+v", n)
	}
	if gotTitle != "停机维护公告" || gotDigest != "今晚 22:00-24:00 停机" {
		t.Fatalf("广播参数: %q %q", gotTitle, gotDigest)
	}
	items, more, err := svc.ListNotices(ctx, 1, 0, 10)
	if err != nil || more || len(items) != 1 || items[0].Title != "停机维护公告" {
		t.Fatalf("list: %v %+v", err, items)
	}
}

func TestBatchImportUsers(t *testing.T) {
	svc, orgRepo, _, _ := newFixture([]string{"alice"})
	ctx := context.Background()
	// 2026-11-18 起：仅姓名列——工号拼音自动生成（批内同名自动 zhangsan→zhangsan02）、
	// 邮箱=工号@fixture 域 corp.io、可选统一挂组织
	res, err := svc.BatchImportUsers(ctx, 1, "10001", 0, []adminapi.ImportUserRow{
		{Name: "张三"},                                // OK → zhangsan
		{Name: "张三"},                                // 批内同名 → zhangsan02 自动递增
		{Name: "  "},                                  // 空姓名（trim 后非法）
		{Name: strings.Repeat("超", 51)},             // 姓名超长
		{Name: "爱丽"},                                // 与 alice 种子无碰撞（pinyin=aili）→ OK
	})
	if err != nil {
		t.Fatalf("import: %v", err)
	}
	if res.Created != 3 || res.Failed != 2 || len(res.Rows) != 5 {
		t.Fatalf("结果: %+v", res)
	}
	if res.Rows[0].Empno != "zhangsan" || res.Rows[0].Email != "zhangsan@corp.io" || !res.Rows[0].OK {
		t.Fatalf("行1 工号/邮箱生成: %+v", res.Rows[0])
	}
	if res.Rows[1].Empno != "zhangsan02" || res.Rows[1].Email != "zhangsan02@corp.io" {
		t.Fatalf("行2 批内同名递增: %+v", res.Rows[1])
	}
	if res.Rows[2].OK || res.Rows[2].Reason == "" || res.Rows[3].OK || res.Rows[3].Reason == "" {
		t.Fatalf("非法行应失败并带原因: %+v %+v", res.Rows[2], res.Rows[3])
	}
	// 创建可登录（工号命中）+ 首登强制改密置位（D11）+ 生成邮箱落库
	u1, u1err := orgRepo.GetUserByLogin(ctx, 1, "zhangsan")
	if u1err != nil || u1 == nil || u1.DisplayName != "张三" {
		t.Fatalf("zhangsan: %v %+v", u1err, u1)
	}
	if !u1.MustChangePassword {
		t.Fatalf("导入用户应置首登强制改密: %+v", u1)
	}
	if u1.Email != "zhangsan@corp.io" {
		t.Fatalf("生成邮箱应落库: %+v", u1)
	}
	// 目标组织：正路（建成即挂+主部门）+ 假 deptID 整批拒
	dept, derr := orgRepo.CreateDept(ctx, 1, 0, "研发部", 0)
	if derr != nil || dept == nil {
		t.Fatalf("建部门: %v %+v", derr, dept)
	}
	dres, ierr := svc.BatchImportUsers(ctx, 1, "10001", dept.ID, []adminapi.ImportUserRow{{Name: "王五"}})
	if ierr != nil || dres.Created != 1 {
		t.Fatalf("挂组织导入: %v %+v", ierr, dres)
	}
	members, merr := orgRepo.ListDeptUsers(ctx, 1, dept.ID)
	if merr != nil || len(members) != 1 || !members[0].IsPrimary {
		t.Fatalf("挂靠应标主部门: %v %+v", merr, members)
	}
	if _, err := svc.BatchImportUsers(ctx, 1, "10001", 99999, []adminapi.ImportUserRow{{Name: "赵六"}}); err == nil {
		t.Fatal("假 deptID 应整批拒")
	} else if u, _ := orgRepo.GetUserByLogin(ctx, 1, "zhaoliu"); u != nil {
		t.Fatal("整批拒不应落任何用户")
	}
	// 超量拒绝
	big := make([]adminapi.ImportUserRow, 101)
	for i := range big {
		big[i] = adminapi.ImportUserRow{Name: fmt.Sprintf("名%d", i)}
	}
	if _, err := svc.BatchImportUsers(ctx, 1, "10001", 0, big); err == nil {
		t.Fatal("超 100 行应拒")
	}
}

func TestAgentGovernance(t *testing.T) {
	// 2026-12-06 模型直连：活跃用户列表与按人撤销通道随服务端 AI 网关退役，
	// 本域只剩平台总闸——查询态（空串 operator）不改；写态切换+审计
	svc, _, _, _ := newFixture([]string{"alice"})
	ctx := context.Background()
	on, err := svc.AgentKillswitch(ctx, 1, "", true)
	if err != nil || on {
		t.Fatalf("查询态不应翻转: %v %v", on, err)
	}
	on, err = svc.AgentKillswitch(ctx, 1, "10001", true)
	if err != nil || !on || !svc.AgentKillOn() {
		t.Fatalf("写态应开启: %v", on)
	}
	on, _ = svc.AgentKillswitch(ctx, 1, "10001", false)
	if on {
		t.Fatal("应可关闭")
	}
}

// TestRBACPermAggregation RBAC 阶段二：角色授权→权限聚合→IsAdmin/HasPerm/推送（03 篇 §4）
func TestRBACPermAggregation(t *testing.T) {
	svc, orgRepo, _, fx := newFixture(nil)
	ctx := context.Background()

	// bob（无行内 admin 权限）建「HR 专员」角色：仅用户生命周期
	hr, err := svc.CreateRole(ctx, 1, fx.aliceID, "HR 专员", "", []string{"admin:user:manage"})
	if err != nil {
		t.Fatalf("create hr: %v", err)
	}
	// 字典外权限点拒绝（D12 §2.4 收口）
	if _, err := svc.CreateRole(ctx, 1, fx.aliceID, "坏角色", "", []string{"admin:not:a:point"}); err == nil {
		t.Fatal("字典外权限点应拒")
	}
	if _, err := svc.CreateRole(ctx, 1, fx.aliceID, "越权角色", "", []string{"platform:tenant:manage"}); err == nil {
		t.Fatal("自定义角色含 platform:* 应拒")
	}

	// 授权前：bob 非管理员、无 admin:user:manage
	if svc.IsAdmin(ctx, 1, fx.bobID) {
		t.Fatal("授权前 bob 不应为管理员")
	}
	if svc.HasPerm(ctx, 1, fx.bobID, "admin:user:manage") {
		t.Fatal("授权前 bob 不应持有 admin:user:manage")
	}

	// 授权 → 聚合生效 + perm.changed 单播（fixture NotifyUser 记录到 fx.notified）
	if err := svc.GrantRole(ctx, 1, fx.aliceID, fx.bobID, hr.ID, 4, 0); err != nil {
		t.Fatalf("grant: %v", err)
	}
	if fx.notified[fx.bobID] != "perm.changed" {
		t.Fatalf("授权应推 perm.changed 给 bob: %v", fx.notified)
	}
	if !svc.HasPerm(ctx, 1, fx.bobID, "admin:user:manage") {
		t.Fatal("授权后 bob 应持有 admin:user:manage（角色聚合）")
	}
	if !svc.IsAdmin(ctx, 1, fx.bobID) {
		t.Fatal("授权后 bob 应为管理员（admin:* 聚合命中）")
	}
	if svc.HasPerm(ctx, 1, fx.bobID, "admin:role:manage") {
		t.Fatal("HR 专员不应溢出到未授予的权限点")
	}

	// MyPermPoints = 行内 ∪ 角色聚合
	perms, err := svc.MyPermPoints(ctx, 1, fx.bobID)
	if err != nil {
		t.Fatalf("my perms: %v", err)
	}
	joined := map[string]bool{}
	for _, p := range perms {
		joined[p] = true
	}
	if !joined["im:message:send"] || !joined["admin:user:manage"] {
		t.Fatalf("聚合应含行内+角色: %v", perms)
	}

	// ListUsers 行内角色引用（2026-11-18 角色列）：bob 带「HR 专员」，无角色行兜空切片非 null
	page, err := svc.ListUsers(ctx, 1, "", 0, "", 50)
	if err != nil {
		t.Fatalf("list users: %v", err)
	}
	var bobRoles []string
	for _, u := range page.Items {
		if u.ID == fx.bobID {
			bobRoles = make([]string, 0, len(u.Roles))
			for _, r := range u.Roles {
				bobRoles = append(bobRoles, r.RoleName)
			}
		}
		if u.Roles == nil {
			t.Fatalf("roles 应兜非 nil 空切片: %s", u.ID)
		}
	}
	if len(bobRoles) != 1 || bobRoles[0] != "HR 专员" {
		t.Fatalf("bob 行应含 HR 专员角色: %v", bobRoles)
	}

	// 收回 → 即时失效 + 推送
	grants, _ := svc.ListUserGrants(ctx, 1, fx.bobID)
	if len(grants) != 1 {
		t.Fatalf("grants: %+v", grants)
	}
	if err := svc.RevokeRole(ctx, 1, fx.aliceID, grants[0].ID); err != nil {
		t.Fatalf("revoke: %v", err)
	}
	if svc.HasPerm(ctx, 1, fx.bobID, "admin:user:manage") || svc.IsAdmin(ctx, 1, fx.bobID) {
		t.Fatal("收回后 bob 应立即失去权限（查库口径）")
	}

	// 角色权限点变更 → 持有者收推送（UpdateRole 路径）
	_ = orgRepo // 夹具用户与角色共存
	perm2, _ := svc.CreateRole(ctx, 1, fx.aliceID, "临时角色", "", []string{"admin:audit:read"})
	_ = svc.GrantRole(ctx, 1, fx.aliceID, fx.bobID, perm2.ID, 4, 0)
	delete(fx.notified, fx.bobID)
	if err := svc.UpdateRole(ctx, 1, fx.aliceID, perm2.ID, "临时角色", "", []string{"admin:usage:read"}); err != nil {
		t.Fatalf("update: %v", err)
	}
	if fx.notified[fx.bobID] != "perm.changed" {
		t.Fatalf("角色变更应推 perm.changed 给持有者: %v", fx.notified)
	}
	if !svc.HasPerm(ctx, 1, fx.bobID, "admin:usage:read") || svc.HasPerm(ctx, 1, fx.bobID, "admin:audit:read") {
		t.Fatal("角色变更后权限应随新权限集")
	}
}

// TestGrantRoleScope D10：scope 四档透传 + 非法值拒
func TestGrantRoleScope(t *testing.T) {
	orgRepo := orgrepo.NewMemory()
	store := adminrepo.NewMemory()
	roles := adminrepo.NewMemoryRoles()
	svc := New(orgRepo, orgRepo, store, roles, adminrepo.NewMemoryNotices(), adminrepo.NewToolPolicyMemory(), Options{})
	ctx := context.Background()

	uid, _ := orgRepo.CreateUser(context.Background(), orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u-scope", DisplayName: "Scope"})
	role, _ := roles.InsertRole(context.Background(), adminrepo.Role{TenantID: 1, Name: "scope-role", IsBuiltin: false})

	// 2 档缺部门 → 9001
	if err := svc.GrantRole(ctx, 1, "", uid.ID, role.ID, 2, 0); errx.From(err).Code != errx.CodeBadRequest {
		t.Fatalf("2 档缺部门应 9001: %v", err)
	}
	// 3 档带部门 → 行 scope 落库
	if err := svc.GrantRole(ctx, 1, "", uid.ID, role.ID, 3, 77); err != nil {
		t.Fatalf("3 档授权: %v", err)
	}
	grants, _ := roles.ListUserRoles(ctx, 1, uid.ID)
	if len(grants) != 1 || grants[0].ScopeType != 3 || grants[0].ScopeDeptID != 77 {
		t.Fatalf("scope 落库不符: %+v", grants)
	}
	// 缺省 → 4 全租户
	uid2, _ := orgRepo.CreateUser(context.Background(), orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u-scope2", DisplayName: "S2"})
	if err := svc.GrantRole(ctx, 1, "", uid2.ID, role.ID, 0, 0); err != nil {
		t.Fatal(err)
	}
	g2, _ := roles.ListUserRoles(ctx, 1, uid2.ID)
	if g2[0].ScopeType != 4 {
		t.Fatalf("缺省应 4: %+v", g2[0])
	}
}

// TestPinyinBase 工号基名：中文全拼小写/ASCII 归一/符号跳过（2026-11-12 通讯录工号方案）
func TestPinyinBase(t *testing.T) {
	cases := map[string]string{
		"张三":   "zhangsan",
		"李四":   "lisi",
		"Jack张": "jackzhang",
		"王-五.":  "wangwu",
		"O'Neil": "oneil",
		"···":    "",
	}
	for in, want := range cases {
		if got := pinyinBase(in, nil); got != want {
			t.Fatalf("pinyinBase(%q)=%q want %q", in, got, want)
		}
	}
}

// TestSuggestEmpno 工号建议递增：首号无后缀，重名两位补零 zhangsan02/03（用户拍板口径）
func TestSuggestEmpno(t *testing.T) {
	svc, orgRepo, _, _ := newFixture(nil)
	ctx := context.Background()
	first, err := svc.SuggestEmpno(ctx, 1, "张三")
	if err != nil || first != "zhangsan" {
		t.Fatalf("首号应 zhangsan: %q err=%v", first, err)
	}
	if _, err := orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "zhangsan", DisplayName: "张三", Status: 1}); err != nil {
		t.Fatal(err)
	}
	second, err := svc.SuggestEmpno(ctx, 1, "张三")
	if err != nil || second != "zhangsan02" {
		t.Fatalf("重名应 zhangsan02: %q err=%v", second, err)
	}
	if _, err := orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "zhangsan02", DisplayName: "张三", Status: 1}); err != nil {
		t.Fatal(err)
	}
	third, err := svc.SuggestEmpno(ctx, 1, "张三")
	if err != nil || third != "zhangsan03" {
		t.Fatalf("再重名应 zhangsan03: %q err=%v", third, err)
	}
	if _, err := svc.SuggestEmpno(ctx, 1, "···"); err == nil {
		t.Fatal("纯符号应报错请手填")
	}
}

// TestCreateUser 单建全链：工号自动生成+挂部门主部门+授权+首登强制改密+审计
func TestCreateUser(t *testing.T) {
	svc, orgRepo, _, _ := newFixture(nil)
	ctx := context.Background()
	dept, err := orgRepo.CreateDept(ctx, 1, 0, "技术部", 0)
	if err != nil {
		t.Fatal(err)
	}
	// 角色取非管理员级（含 admin 通配的角色只允许超管授/收），经 CreateRole 建一条业务角色
	role, err := svc.CreateRole(ctx, 1, "op", "运营", "业务角色", []string{"admin:user:manage"})
	if err != nil {
		t.Fatalf("建业务角色失败: %v", err)
	}
	u, err := svc.CreateUser(ctx, 1, "", adminapi.CreateUserReq{DisplayName: "王五", DeptID: dept.ID, RoleID: role.ID})
	if err != nil {
		t.Fatal(err)
	}
	if u.EmployeeNo != "wangwu" || u.Status != orgapi.UserStatusActive {
		t.Fatalf("工号应自动 wangwu: %+v", u)
	}
	full, err := orgRepo.GetUser(ctx, u.ID)
	if err != nil {
		t.Fatal(err)
	}
	if !full.MustChangePassword || full.PasswordHash != "pbkdf2$test$wangwu!BBC" {
		t.Fatalf("初始口令应 工号+!BBC 且首登强制改密: %+v", full)
	}
	depts, err := orgRepo.ListUserDepts(ctx, 1, u.ID)
	if err != nil || len(depts) != 1 || depts[0].DeptID != dept.ID || !depts[0].IsPrimary {
		t.Fatalf("应挂技术部并标主部门: %+v err=%v", depts, err)
	}
	grants, err := svc.ListUserGrants(ctx, 1, u.ID)
	if err != nil || len(grants) != 1 || grants[0].RoleID != role.ID {
		t.Fatalf("应授予指定角色: %+v err=%v", grants, err)
	}
	// 显式工号撞号
	if _, err := svc.CreateUser(ctx, 1, "", adminapi.CreateUserReq{EmployeeNo: "wangwu", DisplayName: "王五2"}); err == nil {
		t.Fatal("撞号应拒绝")
	}
}

// TestRenameUser 改名自动重置登录账号（2026-12-02）：工号=新姓名全拼（重名递增、
// 本人旧工号不阻塞候选=同名保号）、邮箱=工号@MailDomain；审计 user.rename；
// 不踢线不吊销（票据走 uid）；旧工号释放、新工号可登录。
func TestRenameUser(t *testing.T) {
	svc, orgRepo, _, fx := newFixture(nil)
	ctx := context.Background()

	// bob（英文注册名 Bob）改中文名 → 工号/邮箱按全拼重生成
	u, err := svc.RenameUser(ctx, 1, fx.aliceID, fx.bobID, "鲍博", nil)
	if err != nil {
		t.Fatalf("改名失败: %v", err)
	}
	if u.DisplayName != "鲍博" || u.EmployeeNo != "baobo" || u.Email != "baobo@corp.io" {
		t.Fatalf("应重置 baobo/baobo@corp.io: %+v", u)
	}
	if _, err := orgRepo.GetUserByLogin(ctx, 1, "bob"); err == nil {
		t.Fatal("旧工号应已释放")
	}
	if got, err := orgRepo.GetUserByLogin(ctx, 1, "baobo"); err != nil || got == nil || got.ID != fx.bobID {
		t.Fatalf("新工号应可登录命中本人: %v %+v", err, got)
	}
	if len(fx.kicked) != 0 || len(fx.revoked) != 0 {
		t.Fatal("改名不应踢线/吊销会话")
	}

	// 重名递增：bob 再改名 Alice → alice 被 alice 用户占用 → alice02
	u2, err := svc.RenameUser(ctx, 1, fx.aliceID, fx.bobID, "Alice", nil)
	if err != nil {
		t.Fatal(err)
	}
	if u2.EmployeeNo != "alice02" || u2.Email != "alice02@corp.io" {
		t.Fatalf("重名应递增 alice02: %+v", u2)
	}

	// 同名保号：本人旧工号不阻塞候选（占用者即本人视为可用）
	jack, err := orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "zhangsan", DisplayName: "Jack", Status: 1})
	if err != nil {
		t.Fatal(err)
	}
	u3, err := svc.RenameUser(ctx, 1, fx.aliceID, jack.ID, "张三", nil)
	if err != nil {
		t.Fatal(err)
	}
	if u3.EmployeeNo != "zhangsan" {
		t.Fatalf("同名改名应保号 zhangsan: %+v", u3)
	}

	// 审计 user.rename（时间线最新在前）
	page, err := svc.ListAudit(ctx, 1, 0, 20)
	if err != nil || len(page.Items) != 3 || page.Items[0].Action != "user.rename" {
		t.Fatalf("应 3 条审计且最新为 rename: %v %+v", err, page.Items)
	}

	// 非法输入：空名 / 生僻字纯符号 / 用户不存在
	if _, err := svc.RenameUser(ctx, 1, fx.aliceID, fx.bobID, "  ", nil); err == nil {
		t.Fatal("空名应拒绝")
	}
	if _, err := svc.RenameUser(ctx, 1, fx.aliceID, fx.bobID, "···", nil); err == nil {
		t.Fatal("无法生成拼音工号应拒绝")
	}
	if _, err := svc.RenameUser(ctx, 1, fx.aliceID, "no-such-uid", "张三", nil); err == nil {
		t.Fatal("用户不存在应拒绝")
	}
}

// TestSuggestEmpnoReading 多音字读音候选（2026-12-24）：默认读音=姓氏表优先
//（曾→zeng 而非字典 ceng）；候选列出每个字的全部读音；choices 选字典读音时按所选拼回并查重递增
func TestSuggestEmpnoReading(t *testing.T) {
	svc, _, _, _ := newFixture(nil)
	ctx := context.Background()

	sug, err := svc.SuggestEmpnoReading(ctx, 1, "曾毅", nil, "")
	if err != nil {
		t.Fatal(err)
	}
	if sug.Empno != "zengyi" {
		t.Fatalf("默认应姓氏读音 zengyi: %+v", sug)
	}
	if len(sug.Chars) != 2 || sug.Chars[0].Char != "曾" || sug.Chars[0].Readings[0] != "zeng" {
		t.Fatalf("曾 候选首项应 zeng: %+v", sug.Chars)
	}
	// 选字典读音 ceng（候选第二项）→ cengyi
	cengIdx := -1
	for i, p := range sug.Chars[0].Readings {
		if p == "ceng" {
			cengIdx = i
		}
	}
	if cengIdx < 0 {
		t.Fatalf("曾 候选应含 ceng: %+v", sug.Chars[0].Readings)
	}
	sug2, err := svc.SuggestEmpnoReading(ctx, 1, "曾毅", []int{cengIdx}, "")
	if err != nil || sug2.Empno != "cengyi" {
		t.Fatalf("选 ceng 应 cengyi: %+v err=%v", sug2, err)
	}
}

// TestSuggestEmpnoExcludeSelf 改名预览排除本人（2026-12-24 用户报修）：原工号与
// 新名拼音相同（pengzuyu 改中文名「彭祖宇」基名仍 pengzuyu）时，excludeUID=本人
// 预览即保号 pengzuyu（=RenameUser 落库值）；不带 exclude 则递增 pengzuyu02
func TestSuggestEmpnoExcludeSelf(t *testing.T) {
	svc, orgRepo, _, _ := newFixture(nil)
	ctx := context.Background()
	self, err := orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "pengzuyu", DisplayName: "pengzuyu", Status: 1})
	if err != nil {
		t.Fatal(err)
	}
	// 不带 exclude：撞上本人旧工号 → 递增
	prev, err := svc.SuggestEmpno(ctx, 1, "彭祖宇")
	if err != nil || prev != "pengzuyu02" {
		t.Fatalf("无 exclude 应 pengzuyu02: %q err=%v", prev, err)
	}
	// 带 exclude=本人：保号（与 RenameUser 落库一致）
	sug, err := svc.SuggestEmpnoReading(ctx, 1, "彭祖宇", nil, self.ID)
	if err != nil || sug.Empno != "pengzuyu" {
		t.Fatalf("exclude 本人应保号 pengzuyu: %+v err=%v", sug, err)
	}
	// 落库一致性：RenameUser 同场景保号
	u, err := svc.RenameUser(ctx, 1, "", self.ID, "彭祖宇", nil)
	if err != nil || u.EmployeeNo != "pengzuyu" {
		t.Fatalf("RenameUser 应保号 pengzuyu: %+v err=%v", u, err)
	}
}

// TestRenameUserReading 改名带读音选择：多音字姓氏按用户所选读音重生成工号
func TestRenameUserReading(t *testing.T) {
	svc, orgRepo, _, fx := newFixture(nil)
	ctx := context.Background()
	// 默认：姓氏表 zeng
	u, err := svc.RenameUser(ctx, 1, fx.aliceID, fx.bobID, "曾毅", nil)
	if err != nil || u.EmployeeNo != "zengyi" {
		t.Fatalf("默认应 zengyi: %+v err=%v", u, err)
	}
	// 选字典读音 ceng → cengyi
	u2, err := svc.RenameUser(ctx, 1, fx.aliceID, fx.bobID, "曾毅", []int{1})
	if err != nil || u2.EmployeeNo != "cengyi" || u2.Email != "cengyi@corp.io" {
		t.Fatalf("选 ceng 应 cengyi: %+v err=%v", u2, err)
	}
	if got, err := orgRepo.GetUserByLogin(ctx, 1, "cengyi"); err != nil || got == nil || got.ID != fx.bobID {
		t.Fatalf("新工号 cengyi 应可登录命中本人: %v %+v", err, got)
	}
	if _, err := orgRepo.GetUserByLogin(ctx, 1, "zengyi"); err == nil {
		t.Fatal("旧工号 zengyi 应已释放")
	}
}

// ── 用户删除/恢复（2026-12-19 拍板：active→disabled→满7天→deleted 终态；可恢复）──

// disableForDelete 走既有禁用链把 bob 置 disabled，disabled_at 按 daysAgo 拨回
// （CreateUser 带 DisabledAt 落库，语义=「导入即禁用」同源；再经 SetUserStatus 置态）
func disableForDelete(t *testing.T, orgRepo *orgrepo.Memory, uid string, daysAgo int) {
	t.Helper()
	ctx := context.Background()
	u, err := orgRepo.GetUser(ctx, uid)
	if err != nil {
		t.Fatal(err)
	}
	at := time.Now().Add(-time.Duration(daysAgo) * 24 * time.Hour)
	if _, err := orgRepo.CreateUser(ctx, orgapi.User{
		ID: u.ID, TenantID: u.TenantID, Type: u.Type, EmployeeNo: u.EmployeeNo,
		DisplayName: u.DisplayName, Status: orgapi.UserStatusDisabled, DisabledAt: at,
	}); err != nil {
		t.Fatal(err)
	}
}

func TestDeleteUserFlow(t *testing.T) {
	svc, orgRepo, _, fx := newFixture(nil)
	ctx := context.Background()

	// 未禁用直接删 → 2009
	if _, err := svc.DeleteUser(ctx, 1, fx.aliceID, fx.bobID, ""); errx.From(err).Code != errx.CodeUserDeletePreflight {
		t.Fatalf("未禁用应拒 2009: %v", err)
	}
	// 禁用但不满 7 天 → 2009（含等待提示）
	disableForDelete(t, orgRepo, fx.bobID, 3)
	if _, err := svc.DeleteUser(ctx, 1, fx.aliceID, fx.bobID, ""); errx.From(err).Code != errx.CodeUserDeletePreflight {
		t.Fatalf("禁用不满 7 天应拒 2009: %v", err)
	}
	// 名下仍有群主群 → 2009 且 details 带群清单
	disableForDelete(t, orgRepo, fx.bobID, 8)
	fx.ownedConvs = map[string][]orgapi.OwnedConv{fx.bobID: {{ID: 42, Name: "项目群"}}}
	_, err := svc.DeleteUser(ctx, 1, fx.aliceID, fx.bobID, "离职")
	if errx.From(err).Code != errx.CodeUserDeletePreflight {
		t.Fatalf("群主未清零应拒 2009: %v", err)
	}
	if d, ok := errx.From(err).Details.(map[string]any); !ok || d["owned_convs"] == nil {
		t.Fatalf("应带群主群清单: %+v", errx.From(err).Details)
	}
	// 清零后删除成功：终态 + 断链三件套 + 退群 + 审计
	fx.ownedConvs = map[string][]orgapi.OwnedConv{}
	fx.leftConvs = map[string]int{fx.bobID: 3}
	out, err := svc.DeleteUser(ctx, 1, fx.aliceID, fx.bobID, "离职")
	if err != nil {
		t.Fatalf("删除失败: %v", err)
	}
	if out.Status != orgapi.UserStatusDeleted {
		t.Fatalf("应终态 3: %+v", out)
	}
	if len(fx.kicked) != 1 || fx.kicked[0] != fx.bobID {
		t.Fatalf("应踢线: %v", fx.kicked)
	}
	if len(fx.revoked) != 1 || len(fx.oidcRevoked) != 1 {
		t.Fatalf("应双通道吊销: internal=%v oidc=%v", fx.revoked, fx.oidcRevoked)
	}
	if fx.leftConvs[fx.bobID] != 0 {
		t.Fatalf("应退群 3 个: %v", fx.leftConvs)
	}
	page, _ := svc.ListAudit(ctx, 1, 0, 20)
	if len(page.Items) == 0 || page.Items[0].Action != "user.delete" {
		t.Fatalf("应审计 user.delete: %+v", page.Items)
	}

	// 幂等：重复删除成功且无新副作用/审计
	n1 := len(fx.kicked)
	if _, err := svc.DeleteUser(ctx, 1, fx.aliceID, fx.bobID, ""); err != nil {
		t.Fatalf("重复删除应幂等: %v", err)
	}
	if len(fx.kicked) != n1 {
		t.Fatal("幂等删除不应重复踢线")
	}

	// 防自锁
	if _, err := svc.DeleteUser(ctx, 1, fx.aliceID, fx.aliceID, ""); err == nil {
		t.Fatal("不能删除自己")
	}
	// 工号释放：注销后 GetUserByLogin 查不到（可被注册/建户复用）
	if u, err := orgRepo.GetUserByLogin(ctx, 1, "bob"); err == nil && u != nil {
		t.Fatal("已注销用户不应可按登录名查到（工号应释放）")
	}
	// 恢复：回禁用态 + 审计 user.restore；再启用回 active
	if _, err := svc.RestoreUser(ctx, 1, fx.aliceID, fx.bobID); err != nil {
		t.Fatalf("恢复失败: %v", err)
	}
	u, _ := orgRepo.GetUser(ctx, fx.bobID)
	if u.Status != orgapi.UserStatusDisabled {
		t.Fatalf("恢复应回禁用态: %d", u.Status)
	}
	if _, err := svc.RestoreUser(ctx, 1, fx.aliceID, fx.bobID); err == nil {
		t.Fatal("非终态恢复应拒绝")
	}
	if _, err := svc.SetUserStatus(ctx, 1, fx.aliceID, fx.bobID, orgapi.UserStatusActive); err != nil {
		t.Fatal(err)
	}
	page2, _ := svc.ListAudit(ctx, 1, 0, 20)
	if page2.Items[0].Action != "user.enable" || page2.Items[1].Action != "user.restore" {
		t.Fatalf("审计序应 enable→restore: %s / %s", page2.Items[0].Action, page2.Items[1].Action)
	}
}
