package oidc

import (
	"testing"
	"time"
)

// 授权码时效（withinCodeTTL）边界回归：OIDC Core 3.1.3.7 建议授权码有效期不超过 10 分钟。
// 此前 AuthRequestByCode 只按 code_hash 查行、不校验时间，签发后一直不来换取的授权码
// 永久有效，仅靠「换取一次后删行」保护。
func TestWithinCodeTTL(t *testing.T) {
	now := time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC)
	ago := func(d time.Duration) *time.Time {
		ts := now.Add(-d)
		return &ts
	}
	cases := []struct {
		name       string
		approvedAt *time.Time
		want       bool
	}{
		{"刚认领", ago(time.Second), true},
		{"恰好 10 分钟（边界含）", ago(codeTTL), true},
		{"超过 10 分钟 1 纳秒", ago(codeTTL + 1), false},
		{"远超有效期", ago(time.Hour), false},
		{"approved_at 为空（有 code 却未认领，不应出现）", nil, false},
		{"认领时刻略在未来（库时钟略快）", ago(-time.Second), true},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := withinCodeTTL(c.approvedAt, now); got != c.want {
				t.Fatalf("withinCodeTTL=%v, want %v", got, c.want)
			}
		})
	}
}
