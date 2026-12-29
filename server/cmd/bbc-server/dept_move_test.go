package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	"github.com/baobaochat/server/internal/platform/httpx"
)

// TestHandleDeptMoveUser 换部门 handler（拖拽调整所属组织）：dept_id>0 调主部门、
// =0 移出全部部门、缺 dept_id 报 400、部门不存在报 400、用户不存在报 400
func TestHandleDeptMoveUser(t *testing.T) {
	ctx := context.Background()
	repo := orgrepo.NewMemory()
	u, err := repo.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "zhangsan", DisplayName: "张三", Status: orgapi.UserStatusActive,
	})
	if err != nil {
		t.Fatalf("CreateUser: %v", err)
	}
	d1, _ := repo.CreateDept(ctx, 1, 0, "研发部", 0)
	d2, _ := repo.CreateDept(ctx, 1, 0, "测试部", 0)
	if err := repo.AttachUser(ctx, 1, u.ID, d1.ID, true); err != nil {
		t.Fatal(err)
	}
	h := handleDeptMoveUser(repo, repo)
	do := func(uid, body string) (int, httpx.Body) {
		req := httptest.NewRequest(http.MethodPost, "/api/v1/admin/org/users/"+uid+"/dept", strings.NewReader(body))
		req.SetPathValue("uid", uid)
		req = req.WithContext(httpx.TenantIDContext(req.Context(), 1))
		w := httptest.NewRecorder()
		h(w, req)
		var resp httpx.Body
		_ = json.Unmarshal(w.Body.Bytes(), &resp)
		return w.Code, resp
	}
	primaryOf := func() int64 {
		rows, _ := repo.ListUserDepts(ctx, 1, u.ID)
		out := int64(0)
		for _, r := range rows {
			if r.IsPrimary {
				if out != 0 {
					t.Fatalf("出现多个主部门: %+v", rows)
				}
				out = r.DeptID
			}
		}
		return out
	}

	// 调到测试部：主部门变 d2，d1 挂靠移出
	if code, resp := do(u.ID, `{"dept_id":`+jsonInt(d2.ID)+`}`); code != http.StatusOK || resp.Code != 0 {
		t.Fatalf("move 应 200：%d %+v", code, resp)
	}
	if got := primaryOf(); got != d2.ID {
		t.Fatalf("主部门应为测试部 %d，实际 %d", d2.ID, got)
	}
	if rows, _ := repo.ListUserDepts(ctx, 1, u.ID); len(rows) != 1 {
		t.Fatalf("旧主部门应移出: %+v", rows)
	}
	// 缺 dept_id 拒（不能当 0 处理成移出全部）
	if code, _ := do(u.ID, `{}`); code != http.StatusBadRequest {
		t.Fatalf("缺 dept_id 应 400，实际 %d", code)
	}
	// 部门不存在拒
	if code, _ := do(u.ID, `{"dept_id":999999}`); code != http.StatusBadRequest {
		t.Fatalf("部门不存在应 400，实际 %d", code)
	}
	// 用户不存在拒
	if code, _ := do("11111111-1111-7111-8111-999999999999", `{"dept_id":`+jsonInt(d1.ID)+`}`); code != http.StatusBadRequest {
		t.Fatalf("用户不存在应 400，实际 %d", code)
	}
	// dept_id=0 移出全部部门
	if code, _ := do(u.ID, `{"dept_id":0}`); code != http.StatusOK {
		t.Fatalf("移出全部应 200，实际 %d", code)
	}
	if rows, _ := repo.ListUserDepts(ctx, 1, u.ID); len(rows) != 0 {
		t.Fatalf("移出后应空集: %+v", rows)
	}
}

func jsonInt(n int64) string {
	b, _ := json.Marshal(n)
	return string(b)
}
