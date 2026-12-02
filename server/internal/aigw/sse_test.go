// AI 网关 SSE 首帧等待/心跳/候选首字超时与验票错误码测试（2026-12-02 回合韧性，见 sse.go）。
// 包级时间参数在用例内缩短并 defer 还原——不得 t.Parallel()。
package aigw

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// scriptedProvider 可编程假供应商：首帧延迟 / 上游 hang（直到被取消）/ 立即失败
type scriptedProvider struct {
	id        int64
	delay     time.Duration
	hang      bool
	err       error
	frames    []string
	calls     atomic.Int32
	cancelled atomic.Bool
}

func (p *scriptedProvider) ID() int64    { return p.id }
func (p *scriptedProvider) Name() string { return "scripted" }
func (p *scriptedProvider) Kind() string { return "scripted" }

func (p *scriptedProvider) StreamChat(ctx context.Context, _ *ChatRequest) *ProviderResult {
	frames := make(chan string, 32)
	res := &ProviderResult{Frames: frames}
	p.calls.Add(1)
	go func() {
		defer close(frames) // 先置 Err 再 close（happens-before，与真实实现同约定）
		wait := p.delay
		if p.hang {
			wait = time.Hour // 直到候选级 TTFB 超时取消
		}
		if wait > 0 {
			select {
			case <-time.After(wait):
			case <-ctx.Done():
				p.cancelled.Store(true)
				res.Err = ctx.Err()
				return
			}
		}
		if p.err != nil {
			res.Err = p.err
			return
		}
		for _, f := range p.frames {
			frames <- f
		}
	}()
	return res
}

func (p *scriptedProvider) Embed(context.Context, string, []string) ([][]float32, *UsageOpenAI, error) {
	return nil, nil, errors.New("unused")
}

func (p *scriptedProvider) Rerank(context.Context, string, string, []string, int) ([]RerankHit, *UsageOpenAI, error) {
	return nil, nil, errors.New("unused")
}

// shorten 缩短三个时间参数并还原
func shorten(t *testing.T, lead, heartbeat, ttfb time.Duration) {
	t.Helper()
	oLead, oHb, oTtfb := sseLead, sseHeartbeat, candTTFB
	sseLead, sseHeartbeat, candTTFB = lead, heartbeat, ttfb
	t.Cleanup(func() { sseLead, sseHeartbeat, candTTFB = oLead, oHb, oTtfb })
}

func gatewayWith(cands ...Candidate) *Gateway {
	router := &Router{
		tier:      map[string][]Candidate{TierDefault: cands},
		providers: map[int64]*providerEntry{},
	}
	return NewGateway(nil, router, NewLimiter(600, 600), NewQuota(0), NewMeter(nil), "dev-tok", nil)
}

const chunk = `{"choices":[{"index":0,"delta":{"content":"来了"},"finish_reason":"stop"}]}`

// 慢路径：首帧超过宽限期才到 → 先发响应头 + 心跳注释行（先于任何 data:），正文随后
func TestSSESlowFirstFrameSendsHeadersAndHeartbeat(t *testing.T) {
	shorten(t, 60*time.Millisecond, 40*time.Millisecond, 5*time.Second)
	slow := &scriptedProvider{id: 1, delay: 150 * time.Millisecond, frames: []string{chunk}}
	gw := gatewayWith(Candidate{Provider: slow, Priority: 1})

	rec := postChat(gw, `{"model":"bbc-default","messages":[{"role":"user","content":"hi"}]}`, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("code=%d body=%s", rec.Code, rec.Body.String())
	}
	if ct := rec.Header().Get("Content-Type"); !strings.Contains(ct, "text/event-stream") {
		t.Fatalf("Content-Type=%s", ct)
	}
	body := rec.Body.String()
	firstPing, firstData := strings.Index(body, ": ping\n\n"), strings.Index(body, "data: ")
	if firstPing < 0 || firstData < 0 || firstPing > firstData {
		t.Fatalf("心跳注释行应先于任何数据帧：ping=%d data=%d\n%s", firstPing, firstData, body)
	}
	frames := sseFrames(rec)
	if len(frames) != 3 { // 正文 + usage 终帧 + [DONE]
		t.Fatalf("帧数=%d：%v", len(frames), frames)
	}
	if !strings.Contains(frames[0], "来了") || frames[2] != "[DONE]" {
		t.Fatalf("帧序不符：%v", frames)
	}
}

// 快路径不变：首帧在宽限期内到达 → 无心跳注释行（逐字节形态与改造前一致）
func TestSSEFastFirstFrameKeepsPlainStream(t *testing.T) {
	shorten(t, 60*time.Millisecond, 40*time.Millisecond, 5*time.Second)
	fast := &scriptedProvider{id: 1, frames: []string{chunk}}
	gw := gatewayWith(Candidate{Provider: fast, Priority: 1})

	rec := postChat(gw, `{"model":"bbc-default","messages":[{"role":"user","content":"hi"}]}`, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("code=%d body=%s", rec.Code, rec.Body.String())
	}
	if strings.Contains(rec.Body.String(), ": ping") {
		t.Fatalf("宽限期内首帧到达不应发心跳：%s", rec.Body.String())
	}
	if len(sseFrames(rec)) != 3 {
		t.Fatalf("帧数不符：%v", sseFrames(rec))
	}
}

// 候选级 TTFB：首候选 hang 住 → 到上限取消并降级到下一候选（此前无 TTFB 超时，
// 整条降级链被一个 hang 死的上游卡到客户端超时）
func TestCandidateTTFBTimeoutFailsOver(t *testing.T) {
	shorten(t, 5*time.Second, 15*time.Second, 100*time.Millisecond)
	hang := &scriptedProvider{id: 1, hang: true}
	good := &scriptedProvider{id: 2, frames: []string{chunk}}
	gw := gatewayWith(Candidate{Provider: hang, Priority: 1}, Candidate{Provider: good, Priority: 2})

	rec := postChat(gw, `{"model":"bbc-default","messages":[{"role":"user","content":"hi"}]}`, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("code=%d body=%s", rec.Code, rec.Body.String())
	}
	frames := sseFrames(rec)
	if len(frames) != 3 || !strings.Contains(frames[0], "来了") {
		t.Fatalf("应由第二候选产出正文：%v", frames)
	}
	if !hang.cancelled.Load() {
		t.Fatal("hang 的候选应被取消（上游请求随 ctx 取消释放）")
	}
	if good.calls.Load() != 1 || hang.calls.Load() != 1 {
		t.Fatalf("调用次数不符：hang=%d good=%d", hang.calls.Load(), good.calls.Load())
	}
}

// 全部候选 hang：响应头已由宽限期发出 → 只能以流中错误帧收束（8051，bbrt-aigw 识别
// 为可重试），状态码仍是 200
func TestAllCandidatesHangAfterHeadersSendErrorFrame(t *testing.T) {
	shorten(t, 60*time.Millisecond, 15*time.Second, 100*time.Millisecond)
	gw := gatewayWith(Candidate{Provider: &scriptedProvider{id: 1, hang: true}, Priority: 1},
		Candidate{Provider: &scriptedProvider{id: 2, hang: true}, Priority: 2})

	rec := postChat(gw, `{"model":"bbc-default","messages":[{"role":"user","content":"hi"}]}`, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("响应头已发，状态码应 200：%d", rec.Code)
	}
	frames := sseFrames(rec)
	if len(frames) < 2 || frames[len(frames)-1] != "[DONE]" {
		t.Fatalf("应以错误帧 + [DONE] 收束：%v", frames)
	}
	var e struct {
		Error struct {
			Code    int    `json:"code"`
			Message string `json:"message"`
		} `json:"error"`
	}
	if err := json.Unmarshal([]byte(frames[0]), &e); err != nil {
		t.Fatalf("首帧应为错误帧：%v", frames)
	}
	if e.Error.Code != 8051 || !strings.Contains(e.Error.Message, "全部候选失败") {
		t.Fatalf("错误帧不符：%+v", e.Error)
	}
}

// 快失败路径契约不变：候选在宽限期内全部失败 → 仍是 HTTP 503 + JSON（非 SSE）
func TestAllCandidatesFailFastKeepsJSONError(t *testing.T) {
	shorten(t, 5*time.Second, 15*time.Second, 100*time.Millisecond)
	gw := gatewayWith(
		Candidate{Provider: &scriptedProvider{id: 1, err: errors.New("上游 5xx")}, Priority: 1},
		Candidate{Provider: &scriptedProvider{id: 2, err: errors.New("连接失败")}, Priority: 2},
	)
	rec := postChat(gw, `{"model":"bbc-default","messages":[{"role":"user","content":"hi"}]}`, "dev-tok")
	if rec.Code != http.StatusServiceUnavailable {
		t.Fatalf("应 503：%d %s", rec.Code, rec.Body.String())
	}
	if ct := rec.Header().Get("Content-Type"); !strings.Contains(ct, "application/json") {
		t.Fatalf("快失败应保持 JSON 错误体：Content-Type=%s", ct)
	}
	if !strings.Contains(rec.Body.String(), `"code":8051`) {
		t.Fatalf("错误体应含 8051：%s", rec.Body.String())
	}
}
