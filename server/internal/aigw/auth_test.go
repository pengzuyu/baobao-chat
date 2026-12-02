// AI 网关验票失败的错误码映射测试（2026-12-02：此前一律落兜底 9004「服务内部错误」，
// 客户端卡片只见「code=9004（鉴权失败）」无从排查，也无法据码触发续签）。
package aigw

import (
	"errors"
	"net/http"
	"strings"
	"testing"

	authjwt "github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
)

// 验票失败的错误码：过期 1003、其余无效 1004（此前一律落兜底 9004「服务内部错误」，
// 客户端卡片只见「code=9004（鉴权失败）」无从排查，也无法据码触发续签）；errx 包装保留原码
func TestAuthFailureCodes(t *testing.T) {
	if code, msg := authFailure(authjwt.ErrExpired); code != errx.CodeAuthTokenExpired || !strings.Contains(msg, "过期") {
		t.Fatalf("过期应 1003：%d %s", code, msg)
	}
	if code, msg := authFailure(authjwt.ErrInvalid); code != errx.CodeAuthTokenRevoked || !strings.Contains(msg, "无效") {
		t.Fatalf("无效应 1004：%d %s", code, msg)
	}
	if code, _ := authFailure(errors.New("未知验票错误")); code != errx.CodeAuthTokenRevoked {
		t.Fatalf("未知验票错误应 1004（不得落 9004）：%d", code)
	}
	if code, msg := authFailure(errx.New(errx.CodeAuthTokenRevoked, "缺少 Bearer 令牌")); code != errx.CodeAuthTokenRevoked || msg != "缺少 Bearer 令牌" {
		t.Fatalf("errx 包装应保留原码原文：%d %s", code, msg)
	}
}

// 处理器级：verify 返回过期 → HTTP 401 + 1003（客户端据此先续签再重试一次）
func TestHandleChatAuthExpiredMapsTo1003(t *testing.T) {
	gw := NewGateway(func(string) (*authjwt.Claims, error) { return nil, authjwt.ErrExpired },
		NewRouter(NewMockProvider(1, "mock-echo"), nil), NewLimiter(600, 600), NewQuota(0), NewMeter(nil), "", nil)
	rec := postChat(gw, `{"model":"bbc-default","messages":[{"role":"user","content":"hi"}]}`, "stale")
	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("应 401：%d", rec.Code)
	}
	if !strings.Contains(rec.Body.String(), `"code":1003`) {
		t.Fatalf("过期令牌应回 1003：%s", rec.Body.String())
	}
}
