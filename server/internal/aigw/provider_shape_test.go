package aigw

// 接缝形态测试（2026-12-05）：Runtime（bbrt-aigw，D11 §2.7 camelCase + 扁平
// toolCalls）的消息经网关到上游的适配——此前两半各自测试都绿、接缝上丢字段
// （服务端测试手写 snake_case，Runtime 测试的假网关读原始请求体）。

import (
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
)

// captureUpstream 假上游：记录每个请求体。两种相反的脾气：
//   - rejectRR=true：带了 reasoning_content 就 400（OpenAI 官方系拒收未声明字段）
//   - requireRR=true：任一 assistant 消息缺 reasoning_content 就 400（DeepSeek 新模型
//     带工具时要求每条 assistant 消息都带）
type captureUpstream struct {
	mu        sync.Mutex
	bodies    []string
	rejectRR  bool
	requireRR bool
}

// assistantMissingReasoning 请求体里是否有 assistant 消息没带 reasoning_content
func assistantMissingReasoning(body []byte) bool {
	var req struct {
		Messages []map[string]any `json:"messages"`
	}
	if json.Unmarshal(body, &req) != nil {
		return false
	}
	for _, m := range req.Messages {
		if m["role"] == "assistant" {
			if v, ok := m["reasoning_content"]; !ok || v == nil {
				return true
			}
		}
	}
	return false
}

func (c *captureUpstream) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	b, _ := io.ReadAll(r.Body)
	c.mu.Lock()
	c.bodies = append(c.bodies, string(b))
	c.mu.Unlock()
	if c.rejectRR && strings.Contains(string(b), `"reasoning_content"`) {
		w.WriteHeader(http.StatusBadRequest)
		_, _ = w.Write([]byte(`{"error":{"message":"Invalid 'messages[1]': additional properties 'reasoning_content' not allowed","type":"invalid_request_error"}}`))
		return
	}
	if c.requireRR && assistantMissingReasoning(b) {
		w.WriteHeader(http.StatusBadRequest)
		_, _ = w.Write([]byte(`{"error":{"message":"The reasoning_content in the thinking mode must be passed back to the API: missing on an assistant message"}}`))
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	_, _ = w.Write([]byte("data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n" +
		"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":1,\"total_tokens\":11}}\n\n"))
}

func (c *captureUpstream) recorded() []string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return append([]string(nil), c.bodies...)
}

// newShapeGateway 网关 + 假上游：bbc-default 首选候选=假上游（模型 glm-x）
func newShapeGateway(t *testing.T, rejectReasoning bool) (*Gateway, *captureUpstream) {
	t.Helper()
	up := &captureUpstream{rejectRR: rejectReasoning}
	srv := httptest.NewServer(up)
	t.Cleanup(srv.Close)
	provider := &OpenAICompatProvider{IDOf: 2, NameOf: "up",
		Cfg: OpenAICompatConfig{BaseURL: srv.URL, APIKey: "k", Models: map[string]string{"default": "glm-x"}}}
	router := NewRouter(NewMockProvider(1, "mock-echo"), provider)
	gw := NewGateway(nil, router, NewLimiter(600, 600), NewQuota(0), NewMeter(nil), "dev-tok", nil)
	return gw, up
}

// camelCase 键解码：toolCalls/toolCallId/reasoningContent 落到对应字段，扁平
// name/arguments 补进 function 壳
func TestChatMessage_DecodeRuntimeShape(t *testing.T) {
	var req ChatRequest
	body := `{"model":"bbc-default","messages":[
	 {"role":"user","content":"看下 foo.txt"},
	 {"role":"assistant","content":"","reasoning_content":"先读文件","toolCalls":[{"id":"call-1","name":"read_file","arguments":"{\"path\":\"foo.txt\"}"}]},
	 {"role":"tool","content":"hello","toolCallId":"read_file:call-1"}]}`
	if err := json.Unmarshal([]byte(body), &req); err != nil {
		t.Fatalf("decode: %v", err)
	}
	if len(req.Messages) != 3 {
		t.Fatalf("messages=%d", len(req.Messages))
	}
	asst := req.Messages[1]
	if len(asst.ToolCalls) != 1 {
		t.Fatalf("toolCalls 应解码到 ToolCalls，实得 %d", len(asst.ToolCalls))
	}
	tc := asst.ToolCalls[0]
	if tc.ID != "call-1" || tc.Function.Name != "read_file" || tc.Function.Arguments != `{"path":"foo.txt"}` {
		t.Fatalf("扁平 name/arguments 未补进 function 壳: %+v", tc)
	}
	if tc.Type != "function" {
		t.Fatalf("type 缺省应补 function，实得 %q", tc.Type)
	}
	if asst.ReasoningContent == nil || *asst.ReasoningContent != "先读文件" {
		t.Fatalf("reasoning_content 未解码: %+v", asst.ReasoningContent)
	}
	if req.Messages[2].ToolCallID != "read_file:call-1" {
		t.Fatalf("toolCallId 未解码: %q", req.Messages[2].ToolCallID)
	}
	// 标准键在场时以标准键为准（不被同名 camelCase 覆盖）
	var std ChatRequest
	if err := json.Unmarshal([]byte(`{"model":"m","messages":[{"role":"tool","content":"x","tool_call_id":"c-std","toolCallId":"c-camel"}]}`), &std); err != nil {
		t.Fatalf("decode std: %v", err)
	}
	if std.Messages[0].ToolCallID != "c-std" {
		t.Fatalf("标准键应优先，实得 %q", std.Messages[0].ToolCallID)
	}
}

// 归属 id 归一：带工具名前缀（旧客户端两种写法）改写成已声明的裸 id；标准形态不动
func TestNormalizeToolCallIDs(t *testing.T) {
	decl := []ToolCallMsg{{ID: "call-1", Type: "function"}, {ID: "run-9", Type: "function"}}
	msgs := []ChatMessage{
		{Role: "assistant", ToolCalls: decl},
		{Role: "tool", Content: "a", ToolCallID: "read_file:call-1"},      // 旧主循环：name:id
		{Role: "tool", Content: "b", ToolCallID: "run-9:spawn_subagents"}, // 旧子窗口：id:name
		{Role: "tool", Content: "c", ToolCallID: "call-1"},                // 新客户端：裸 id
		{Role: "tool", Content: "d", ToolCallID: "other:unknown"},         // 对不上任何声明：原样
		{Role: "tool", Content: "e", ToolCallID: ""},                      // 缺失：原样
	}
	normalizeToolCallIDs(msgs)
	got := []string{msgs[1].ToolCallID, msgs[2].ToolCallID, msgs[3].ToolCallID, msgs[4].ToolCallID, msgs[5].ToolCallID}
	want := []string{"call-1", "run-9", "call-1", "other:unknown", ""}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("msgs[%d].ToolCallID=%q，期望 %q（全部：%v）", i+1, got[i], want[i], got)
		}
	}
}

// 全链路：Runtime 形态请求 → HandleChat → 上游收到 OpenAI 形态（嵌套 tool_calls
// 带真实 name/arguments、裸 tool_call_id、reasoning_content 原样透传）
func TestHandleChat_AdaptsRuntimeShapeForUpstream(t *testing.T) {
	gw, up := newShapeGateway(t, false)
	body := `{"model":"bbc-default","stream":true,"messages":[
	 {"role":"user","content":"看下 foo.txt"},
	 {"role":"assistant","content":"","reasoning_content":"先读文件","toolCalls":[{"id":"call-1","name":"read_file","arguments":"{\"path\":\"foo.txt\"}"}]},
	 {"role":"tool","content":"hello","toolCallId":"read_file:call-1"},
	 {"role":"user","content":"继续"}]}`
	rec := postChat(gw, body, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("code=%d body=%s", rec.Code, rec.Body.String())
	}
	bodies := up.recorded()
	if len(bodies) != 1 {
		t.Fatalf("上游请求数 = %d，期望 1", len(bodies))
	}
	var sent struct {
		Model    string `json:"model"`
		Messages []struct {
			Role             string `json:"role"`
			ReasoningContent string `json:"reasoning_content"`
			ToolCallID       string `json:"tool_call_id"`
			ToolCalls        []struct {
				ID       string `json:"id"`
				Type     string `json:"type"`
				Function struct {
					Name      string `json:"name"`
					Arguments string `json:"arguments"`
				} `json:"function"`
			} `json:"tool_calls"`
		} `json:"messages"`
	}
	if err := json.Unmarshal([]byte(bodies[0]), &sent); err != nil {
		t.Fatalf("上游请求体非法 JSON: %v\n%s", err, bodies[0])
	}
	if sent.Model != "glm-x" {
		t.Fatalf("候选模型应注入上游请求体，实得 %q", sent.Model)
	}
	asst, tool := sent.Messages[1], sent.Messages[2]
	if asst.ReasoningContent != "先读文件" {
		t.Fatalf("reasoning_content 应原样透传，实得 %q", asst.ReasoningContent)
	}
	if len(asst.ToolCalls) != 1 || asst.ToolCalls[0].Function.Name != "read_file" ||
		asst.ToolCalls[0].Function.Arguments != `{"path":"foo.txt"}` || asst.ToolCalls[0].Type != "function" {
		t.Fatalf("上游应收嵌套 tool_calls 带真实 name/arguments: %+v", asst.ToolCalls)
	}
	if tool.ToolCallID != "call-1" {
		t.Fatalf("带工具名前缀的归属 id 应归一成裸 id，实得 %q", tool.ToolCallID)
	}
	if strings.Contains(bodies[0], `"toolCalls"`) || strings.Contains(bodies[0], `"toolCallId"`) {
		t.Fatalf("上游请求体不应残留 camelCase 键: %s", bodies[0])
	}
}

// 上游拒收 reasoning_content：去掉思考重发一次（调用方无感），并按模型记住——
// 同模型后续请求直接不带思考，不再每步多一次探路往返
func TestUpstreamRejectingReasoning_RetriesWithoutAndLearns(t *testing.T) {
	gw, up := newShapeGateway(t, true)
	body := `{"model":"bbc-default","stream":true,"messages":[
	 {"role":"user","content":"看下 foo.txt"},
	 {"role":"assistant","content":"好的","reasoning_content":"想一想","toolCalls":[{"id":"call-1","name":"read_file","arguments":"{\"path\":\"foo.txt\"}"}]},
	 {"role":"tool","content":"hello","toolCallId":"call-1"}]}`
	rec := postChat(gw, body, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("去思考重试后应成功，code=%d body=%s", rec.Code, rec.Body.String())
	}
	bodies := up.recorded()
	if len(bodies) != 2 {
		t.Fatalf("首个请求应「拒收→重发」共 2 次上游调用，实得 %d", len(bodies))
	}
	if !strings.Contains(bodies[0], `"reasoning_content"`) || strings.Contains(bodies[1], `"reasoning_content"`) {
		t.Fatalf("重发请求应去掉 reasoning_content:\n%s\n%s", bodies[0], bodies[1])
	}
	// 重发请求的工具调用形态照常（只去思考，不动别的）
	if !strings.Contains(bodies[1], `"arguments":"{\"path\":\"foo.txt\"}"`) || !strings.Contains(bodies[1], `"tool_call_id":"call-1"`) {
		t.Fatalf("重发请求应保留工具调用与归属: %s", bodies[1])
	}

	// 同模型第二次：直接不带思考，上游只收到 1 次
	before := len(up.recorded())
	rec2 := postChat(gw, body, "dev-tok")
	if rec2.Code != http.StatusOK {
		t.Fatalf("code=%d body=%s", rec2.Code, rec2.Body.String())
	}
	after := up.recorded()
	if len(after) != before+1 {
		t.Fatalf("已记住拒收后应只发 1 次，实得新增 %d", len(after)-before)
	}
	if strings.Contains(after[len(after)-1], `"reasoning_content"`) {
		t.Fatalf("已记住拒收的模型不应再带 reasoning_content: %s", after[len(after)-1])
	}
}

// 上游反过来要求每条 assistant 消息都带 reasoning_content（缺了 400）：先试「去掉」
// 仍 400 → 再试「补占位」成功；之后同模型直接补占位。网关不认识任何供应商名字，
// 两种相反的脾气都靠 400 现场学
func TestUpstreamRequiringReasoning_PadsAndLearns(t *testing.T) {
	up := &captureUpstream{requireRR: true}
	srv := httptest.NewServer(up)
	t.Cleanup(srv.Close)
	provider := &OpenAICompatProvider{IDOf: 2, NameOf: "up",
		Cfg: OpenAICompatConfig{BaseURL: srv.URL, APIKey: "k", Models: map[string]string{"default": "deepseek-x"}}}
	router := NewRouter(NewMockProvider(1, "mock-echo"), provider)
	gw := NewGateway(nil, router, NewLimiter(600, 600), NewQuota(0), NewMeter(nil), "dev-tok", nil)

	// 第二条 assistant 没带思考（关思考的轮次/旧历史）——严格上游拒收
	body := `{"model":"bbc-default","stream":true,"messages":[
	 {"role":"user","content":"看下 foo.txt"},
	 {"role":"assistant","content":"","reasoning_content":"想一想","toolCalls":[{"id":"call-1","name":"read_file","arguments":"{\"path\":\"foo.txt\"}"}]},
	 {"role":"tool","content":"hello","toolCallId":"call-1"},
	 {"role":"assistant","content":"看完了"},
	 {"role":"user","content":"继续"}]}`
	rec := postChat(gw, body, "dev-tok")
	if rec.Code != http.StatusOK {
		t.Fatalf("补占位重试后应成功，code=%d body=%s", rec.Code, rec.Body.String())
	}
	bodies := up.recorded()
	if len(bodies) != 3 {
		t.Fatalf("应「首发 400 → 去掉仍 400 → 补占位成功」共 3 次上游调用，实得 %d", len(bodies))
	}
	if strings.Contains(bodies[1], `"reasoning_content"`) {
		t.Fatalf("第一次重试应是「去掉」: %s", bodies[1])
	}
	if !strings.Contains(bodies[2], `"reasoning_content":" "`) || !strings.Contains(bodies[2], `"reasoning_content":"想一想"`) {
		t.Fatalf("补占位应只补缺的那条、原有思考原样保留: %s", bodies[2])
	}

	// 同模型第二次：直接补占位，上游只多收 1 次
	before := len(up.recorded())
	rec2 := postChat(gw, body, "dev-tok")
	if rec2.Code != http.StatusOK {
		t.Fatalf("code=%d body=%s", rec2.Code, rec2.Body.String())
	}
	after := up.recorded()
	if len(after) != before+1 {
		t.Fatalf("已学到方式后应只发 1 次，实得新增 %d", len(after)-before)
	}
	if !strings.Contains(after[len(after)-1], `"reasoning_content":" "`) {
		t.Fatalf("已学到「补占位」的模型应直接补上: %s", after[len(after)-1])
	}
}
