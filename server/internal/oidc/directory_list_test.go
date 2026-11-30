// directory_list_test.go：全员列表（GET /api/v1/directory/users）主体单测（2026-11-30）。
// 鉴权段（验票+行核对）依赖 PG 不在本文件；这里直接调 directoryUserList，用内存 orgRepo
// 覆盖：含未挂部门用户 / 不含停用账号 / 补主部门三件 / 游标分页与 next_cursor。
package oidc

import (
	"context"
	"net/url"
	"strconv"
	"testing"

	"github.com/baobaochat/server/internal/org/api"
)
// 必须含未挂部门的用户（此前只能按部门取成员或带关键词搜索，这类人无法枚举），
// 不含停用账号；已挂部门的补主部门三件，未挂的不补。
func TestDirectoryUserListIncludesUsersWithoutDept(t *testing.T) {
	f := newDirFixture(t)
	ctx := context.Background()
	bob, err := f.orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "10002", DisplayName: "李四", Status: orgapi.UserStatusActive})
	if err != nil {
		t.Fatal(err)
	}
	carol, err := f.orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "10003", DisplayName: "王五（已停用）", Status: orgapi.UserStatusDisabled})
	if err != nil {
		t.Fatal(err)
	}
	if err := f.orgRepo.AttachUser(ctx, 1, carol.ID, f.deptID, true); err != nil {
		t.Fatal(err)
	}
	m := &Module{storage: f.st}

	resp, err := m.directoryUserList(ctx, url.Values{})
	if err != nil {
		t.Fatalf("全员列表失败: %v", err)
	}
	items, ok := resp["items"].([]dirUser)
	if !ok {
		t.Fatalf("items 类型应为 []dirUser, got %T", resp["items"])
	}
	if len(items) != 2 || items[0].UID != f.aliceUID || items[1].UID != bob.ID {
		t.Fatalf("应返回张三与未挂部门的李四、不含已停用的王五, got %+v", items)
	}
	if _, has := resp["next_cursor"]; has {
		t.Fatalf("没有下一页时不应带 next_cursor, got %v", resp["next_cursor"])
	}
	if items[0].DeptID != f.deptID || items[0].DeptPath != "研发中心/平台组" {
		t.Errorf("已挂部门的用户应带主部门三件, got %+v", items[0])
	}
	if items[1].DeptID != 0 || items[1].DeptName != "" || items[1].DeptPath != "" {
		t.Errorf("未挂部门的用户不应臆造部门, got %+v", items[1])
	}
}

// 游标分页：按 uid 升序，next_cursor=本页末条 uid；用它在下一次请求里续读直到没有 next_cursor。
func TestDirectoryUserListCursorPagination(t *testing.T) {
	f := newDirFixture(t)
	ctx := context.Background()
	var ids []string
	for i, name := range []string{"赵六", "孙七", "周八"} {
		u, err := f.orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "2000" + strconv.Itoa(i), DisplayName: name, Status: orgapi.UserStatusActive})
		if err != nil {
			t.Fatal(err)
		}
		ids = append(ids, u.ID)
	}
	all := append([]string{f.aliceUID}, ids...)
	m := &Module{storage: f.st}

	var got []string
	pages := 0
	q := url.Values{"limit": {"2"}}
	for {
		resp, err := m.directoryUserList(ctx, q)
		if err != nil {
			t.Fatalf("第 %d 页失败: %v", pages+1, err)
		}
		pages++
		items := resp["items"].([]dirUser)
		for _, it := range items {
			got = append(got, it.UID)
		}
		next, has := resp["next_cursor"].(string)
		if !has {
			break
		}
		if len(items) != 2 || next != items[1].UID {
			t.Fatalf("第 %d 页应满 2 条且 next_cursor=末条 uid, items=%+v next=%q", pages, items, next)
		}
		q = url.Values{"limit": {"2"}, "cursor": {next}}
		if pages > 5 {
			t.Fatal("分页未终止")
		}
	}
	if pages != 2 || len(got) != len(all) {
		t.Fatalf("4 人每页 2 条应恰好 2 页共 4 条, pages=%d got=%v", pages, got)
	}
	for i := range all {
		if got[i] != all[i] {
			t.Fatalf("应按 uid 升序返回, want %v got %v", all, got)
		}
	}
}

// 入参归一：limit 缺省/非法取 100、超过上限截到 100；cursor 缺省/非法/非 uuid 串
// 从头开始（uuid 直通改型后非法串归空——防 DB ::uuid cast 报错）。
func TestParseDirListParams(t *testing.T) {
	const cur = "00000000-0000-0000-0000-000000000042" // 合法 uuid 形态游标
	cases := []struct {
		name       string
		q          url.Values
		wantCursor string
		wantLimit  int
	}{
		{"全缺省", url.Values{}, "", 100},
		{"limit 合法", url.Values{"limit": {"50"}}, "", 50},
		{"limit 超上限截断", url.Values{"limit": {"100000"}}, "", 100},
		{"limit 为 0", url.Values{"limit": {"0"}}, "", 100},
		{"limit 为负", url.Values{"limit": {"-5"}}, "", 100},
		{"limit 非数字", url.Values{"limit": {"abc"}}, "", 100},
		{"cursor 合法", url.Values{"cursor": {cur}}, cur, 100},
		{"cursor 非数字", url.Values{"cursor": {"abc"}}, "", 100},
		{"cursor 为负数旧形态", url.Values{"cursor": {"-7"}}, "", 100},
		{"cursor 与 limit 同时给", url.Values{"cursor": {cur}, "limit": {"30"}}, cur, 30},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			cursor, limit := parseDirListParams(c.q)
			if cursor != c.wantCursor || limit != c.wantLimit {
				t.Fatalf("got cursor=%q limit=%d, want %q/%d", cursor, limit, c.wantCursor, c.wantLimit)
			}
		})
	}
}
