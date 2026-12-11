package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	adminapi "github.com/baobaochat/server/internal/admin/api"
	"github.com/baobaochat/server/internal/platform/pinyinutil"
)

// empnoPreviewStub 只实现 SuggestEmpnoReading（嵌入接口其余方法 nil——handler 不调）：
// 锁定 handler 层 JSON 契约（响应形状 chars/employee_no/email、readings 查询串解析），
// 业务逻辑由 service 测试覆盖
type empnoPreviewStub struct {
	adminapi.AdminService
	gotChoices []int
}

func (s *empnoPreviewStub) SuggestEmpnoReading(_ context.Context, _ int64, _ string, choices []int, _ string) (*adminapi.EmpnoSuggestion, error) {
	s.gotChoices = choices
	return &adminapi.EmpnoSuggestion{
		Chars: []pinyinutil.CharReading{
			{Char: "曾", Readings: []string{"zeng", "ceng"}, Picked: 0},
			{Char: "毅", Readings: []string{"yi"}, Picked: 0},
		},
		Empno: "zengyi",
	}, nil
}

// TestHandleAuthEmpnoPreviewContract 多音字预览端点契约（2026-12-24）：响应带 chars 候选、
// readings 查询串逐个解析成下标数组透传 service
func TestHandleAuthEmpnoPreviewContract(t *testing.T) {
	stub := &empnoPreviewStub{}
	h := handleAuthEmpnoPreview(stub, "corp.io")

	req := httptest.NewRequest(http.MethodGet, "/api/v1/auth/empno-preview?name=%E6%9B%BE%E6%AF%85&readings=1&readings=0", nil)
	rec := httptest.NewRecorder()
	h(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", rec.Code, rec.Body.String())
	}
	// httpx.OK 信封 {code,message,data}——解包 data
	var resp struct {
		Data struct {
			EmployeeNo string                   `json:"employee_no"`
			Email      string                   `json:"email"`
			Chars      []pinyinutil.CharReading `json:"chars"`
		} `json:"data"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil {
		t.Fatalf("json: %v", err)
	}
	if resp.Data.EmployeeNo != "zengyi" || resp.Data.Email != "zengyi@corp.io" {
		t.Fatalf("empno/email: %+v", resp.Data)
	}
	if len(resp.Data.Chars) != 2 || resp.Data.Chars[0].Char != "曾" || len(resp.Data.Chars[0].Readings) != 2 {
		t.Fatalf("chars 候选应透出: %+v", resp.Data.Chars)
	}
	if len(stub.gotChoices) != 2 || stub.gotChoices[0] != 1 || stub.gotChoices[1] != 0 {
		t.Fatalf("readings 应解析为 [1 0] 透传: %v", stub.gotChoices)
	}

	// 不带 readings → nil 透传（service 走默认读音）
	stub.gotChoices = []int{-9}
	req = httptest.NewRequest(http.MethodGet, "/api/v1/auth/empno-preview?name=%E6%9B%BE%E6%AF%85", nil)
	rec = httptest.NewRecorder()
	h(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status=%d", rec.Code)
	}
	if stub.gotChoices != nil {
		t.Fatalf("无 readings 应 nil: %v", stub.gotChoices)
	}
}

// TestParseReadings 查询串 readings 多值解析：逐个 Atoi、非数字跳过、负数跳过
func TestParseReadings(t *testing.T) {
	got := parseReadings([]string{"1", "0", "abc", "-3", "2"})
	want := []int{1, 0, 2}
	if len(got) != len(want) {
		t.Fatalf("parseReadings=%v want %v", got, want)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("parseReadings=%v want %v", got, want)
		}
	}
	if parseReadings(nil) != nil {
		t.Fatal("空输入应 nil")
	}
}
