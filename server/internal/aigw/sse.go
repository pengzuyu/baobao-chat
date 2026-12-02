// AI 网关 SSE 回传的同步写出器与首帧等待/心跳/候选首字超时参数（2026-12-02 回合韧性）。
//
// 真机事故：长回合在第 N 步被客户端判「AI 网关不可达」终止。机制=此前「TTFB 无超时
// （上游 hang=请求挂起，客户端超时兜底）」且收到上游首帧才写响应头——客户端 60s 读
// 超时成了整条链路唯一兜底：上游首字慢、或候选逐个拖死累计超过 60s，客户端就把
// 「慢」判成「不可达」。现：候选级 TTFB 超时取消并降级；首帧等待超过宽限期即先写
// 响应头并按固定间隔发 SSE 注释行保活（规范：`:` 开头被客户端忽略；bbrt-aigw 把它
// 产出为 KeepAlive 事件，会话循环借此在等待期获得可被用户中断的检查点）——客户端
// 的空闲超时由「首字计时器」变回「存活检测」。
package aigw

import (
	"encoding/json"
	"fmt"
	"net/http"
	"sync"
	"time"
)

// 首帧等待宽限期 / 心跳间隔 / 单候选等首帧上限。测试缩短（包级变量：测试不得并行修改）。
//
// sseLead 之内首帧到达或全部候选失败 → 走原路径：错误仍是 HTTP 4xx/5xx + JSON
// （网关其它调用方契约不变）；超过才切「已发响应头」形态，此后失败只能以流中错误帧
// 收束。candTTFB 须小于服务端对上游的单次请求超时（provider.go 300s），否则永远
// 轮不到它生效。
var (
	sseLead      = 5 * time.Second
	sseHeartbeat = 15 * time.Second
	candTTFB     = 120 * time.Second
)

// sseWriter 数据帧（handler goroutine）与心跳注释行（心跳 goroutine）共用：
// http.ResponseWriter 非并发安全，所有写入经同一把锁
type sseWriter struct {
	mu        sync.Mutex
	w         http.ResponseWriter
	requestId string
	started   bool
	// 心跳间隔在处理器入口自包级变量快照：心跳 goroutine 不触碰包级变量
	// （生产环境这些值从不写入；快照让 -race 下的参数注入测试也不产生读写竞争）
	every time.Duration
}

// start 写响应头并刷出（幂等）；返回是否由本次调用完成启动
func (s *sseWriter) start() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.started {
		return false
	}
	s.started = true
	s.w.Header().Set("Content-Type", "text/event-stream")
	s.w.Header().Set("Cache-Control", "no-cache")
	s.w.Header().Set("X-BBC-Request-Id", s.requestId)
	s.w.WriteHeader(http.StatusOK)
	s.flushLocked()
	return true
}

func (s *sseWriter) hasStarted() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.started
}

// heartbeat 等首帧/流空闲期间按 sseHeartbeat 发注释行，直到 stop 关闭
func (s *sseWriter) heartbeat(stop <-chan struct{}) {
	t := time.NewTicker(s.every)
	defer t.Stop()
	for {
		select {
		case <-stop:
			return
		case <-t.C:
			s.mu.Lock()
			fmt.Fprint(s.w, ": ping\n\n")
			s.flushLocked()
			s.mu.Unlock()
		}
	}
}

// frame 一条 data: 事件
func (s *sseWriter) frame(data string) {
	s.raw("data: " + data + "\n\n")
}

// errorFrame 流中错误帧（docs/19 §6.2 流中失败形态；bbrt-aigw 识别为 code 可重试判定）
func (s *sseWriter) errorFrame(code int, msg string) {
	b, _ := json.Marshal(map[string]any{
		"error": map[string]any{"code": code, "message": msg, "type": "bbc_ai_gateway"},
	})
	s.frame(string(b))
}

func (s *sseWriter) raw(text string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	fmt.Fprint(s.w, text)
	s.flushLocked()
}

func (s *sseWriter) flushLocked() {
	if f, ok := s.w.(http.Flusher); ok {
		f.Flush()
	}
}

// drain 丢弃候选被取消后仍可能产出的帧（其 goroutine 不致阻塞在已满的帧缓冲上）
func drain(ch <-chan string) {
	for range ch {
	}
}
