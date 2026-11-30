// Package aigw AI 网关域（docs/19）：模型流量唯一出入口。
// 本文件：供应商适配层——Provider 抽象 + mock（开发/联调/E2E）与
// openai_compatible（真实上游 HTTP 透传，密钥经环境注入）两实现。
package aigw

import (
	"bufio"
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"net/http"
	"os"
	"sort"
	"strings"
	"time"
)

// ChatMessage OpenAI 兼容消息（透传形态；网关只读不组装，§1.2-6）
type ChatMessage struct {
	Role       string         `json:"role"`
	Content    any            `json:"content"` // string 或分段数组（透传）
	ToolCalls  []ToolCallMsg  `json:"tool_calls,omitempty"`
	ToolCallID string         `json:"tool_call_id,omitempty"`
	Name       string         `json:"name,omitempty"`
	Raw        map[string]any `json:"-"`
}

// ToolCallMsg 工具调用（assistant 消息内）
type ToolCallMsg struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Function struct {
		Name      string `json:"name"`
		Arguments string `json:"arguments"`
	} `json:"function"`
	Index *int `json:"index,omitempty"` // 流式增量槽位
}

// ChatRequest 入口请求（OpenAI 兼容子集）
type ChatRequest struct {
	Model       string           `json:"model"`
	Messages    []ChatMessage    `json:"messages"`
	Tools       []map[string]any `json:"tools,omitempty"`
	Stream      *bool            `json:"stream,omitempty"`
	Temperature *float64         `json:"temperature,omitempty"`
	MaxTokens   *int             `json:"max_tokens,omitempty"`
	// 思考开关透传（2026-11-11：智谱 GLM 系 {"type":"enabled"}——客户端开思考后
	// reasoning_content 增量原样回流；网关不感知语义只透传）
	Thinking map[string]any `json:"thinking,omitempty"`
}

// UsageOpenAI OpenAI usage 形态（网关终帧口径）
type UsageOpenAI struct {
	PromptTokens     int `json:"prompt_tokens"`
	CompletionTokens int `json:"completion_tokens"`
	TotalTokens      int `json:"total_tokens"`
}

// ProviderResult 一次供应商调用结果：SSE 原始帧（data: 行内容，去掉前缀）按序产出 + usage
type ProviderResult struct {
	// Frames 逐帧产出（已是 OpenAI chunk JSON 或 [DONE]；channel 由实现关闭）
	Frames <-chan string
	Usage  *UsageOpenAI // 非流式/终帧 usage（nil=未知，计量按估算）
	Err    error
}

// RerankHit 重排命中（Cohere 风格 rerank API 的 results 元素）
type RerankHit struct {
	Index int     `json:"index"` // documents 下标
	Score float64 `json:"relevance_score"`
}

// Provider 供应商适配器（§3.1 适配层；kind 决定实现）
type Provider interface {
	ID() int64
	Name() string
	Kind() string
	// StreamChat 流式对话：resp 载荷经 frames 透传（含 [DONE] 由网关补，实现可不发）
	StreamChat(ctx context.Context, req *ChatRequest) *ProviderResult
	// Embed 嵌入：model=候选上游具体模型名（表驱动路由；空=env 兜底装配按档位映射/
	// mock 忽略）。mock 恒 1024 维；真实供应商维度随模型（kb 侧 epoch/dims 校验，D24）
	Embed(ctx context.Context, model string, input []string) ([][]float32, *UsageOpenAI, error)
	// Rerank 重排：query×documents 相关性打分（Cohere/Jina/SiliconFlow 兼容协议）；
	// topN≤0=全量返回；mock=词面重叠确定性打分
	Rerank(ctx context.Context, model, query string, documents []string, topN int) ([]RerankHit, *UsageOpenAI, error)
}

// ---- mock 供应商（echo-agent 启发式；开发/联调/E2E 专用）----

// MockProvider 行为：上下文含工具结果 → 总结收尾；用户消息含文件名且未执行过 →
// 发起 read_file 工具调用；否则回显式应答。全流程确定性，供 bbrt 端到端联调。
type MockProvider struct {
	id   int64
	name string
}

// NewMockProvider 构造
func NewMockProvider(id int64, name string) *MockProvider { return &MockProvider{id: id, name: name} }

// ID 供应商标识
func (m *MockProvider) ID() int64 { return m.id }

// Name 名称
func (m *MockProvider) Name() string { return m.name }

// Kind 适配类型
func (m *MockProvider) Kind() string { return "mock" }

func estimateTokens(msgs []ChatMessage) int {
	n := 0
	for _, msg := range msgs {
		switch v := msg.Content.(type) {
		case string:
			n += len([]rune(v))
		case fmt.Stringer:
			n += len([]rune(v.String()))
		}
		for _, tc := range msg.ToolCalls {
			n += len([]rune(tc.Function.Name)) + len([]rune(tc.Function.Arguments))
		}
	}
	if n < 8 {
		return 8
	}
	return n
}

// StreamChat 启发式剧本
func (m *MockProvider) StreamChat(_ context.Context, req *ChatRequest) *ProviderResult {
	promptTokens := estimateTokens(req.Messages)
	frames := make(chan string, 16)
	usage := &UsageOpenAI{}
	res := &ProviderResult{Frames: frames, Usage: usage}
	go func() {
		defer close(frames)
		var lastUser, lastTool string
		for i := len(req.Messages) - 1; i >= 0; i-- {
			msg := req.Messages[i]
			if msg.Role == "user" && lastUser == "" {
				if s, ok := msg.Content.(string); ok {
					lastUser = s
				}
			}
			if msg.Role == "tool" && lastTool == "" {
				if s, ok := msg.Content.(string); ok {
					lastTool = s
				}
			}
		}
		emitText := func(text string, finish string) {
			frames <- fmt.Sprintf(`{"choices":[{"delta":{"content":%s},"index":0}]}`, mustJSONString(text))
			usage.CompletionTokens += len([]rune(text))
			frames <- fmt.Sprintf(`{"choices":[{"delta":{},"finish_reason":%s,"index":0}],"usage":{"prompt_tokens":%d,"completion_tokens":%d,"total_tokens":%d}}`,
				mustJSONString(finish), promptTokens, usage.CompletionTokens, promptTokens+usage.CompletionTokens)
			usage.PromptTokens = promptTokens
			usage.TotalTokens = promptTokens + usage.CompletionTokens
		}
		switch {
		case lastTool != "":
			// 已有工具结果：收尾作答（引用结果原文，确定性）
			emitText(fmt.Sprintf("根据工具结果：%s", firstLine(lastTool)), "stop")
		case fileOf(lastUser) != "" && len(req.Tools) > 0:
			// 用户提到文件且声明了工具：发起 read_file
			path := fileOf(lastUser)
			frames <- fmt.Sprintf(`{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-mock-1","type":"function","function":{"name":"read_file","arguments":""}}]},"index":0}]}`)
			// 帧结构逐层闭合：function} tool_call} tool_calls] delta} choice{"index"} choices] root}
			frames <- fmt.Sprintf(`{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":%s}}]},"index":0}]}`, mustJSONString(mustJSONStringMap("path", path)))
			usage.CompletionTokens += 24
			frames <- fmt.Sprintf(`{"choices":[{"delta":{},"finish_reason":"tool_calls","index":0}],"usage":{"prompt_tokens":%d,"completion_tokens":%d,"total_tokens":%d}}`,
				promptTokens, usage.CompletionTokens, promptTokens+usage.CompletionTokens)
			usage.PromptTokens = promptTokens
			usage.TotalTokens = promptTokens + usage.CompletionTokens
		default:
			emitText(fmt.Sprintf("[mock:%s] 已收到 %d 条消息。", m.name, len(req.Messages)), "stop")
		}
	}()
	return res
}

// Embed 确定性 1024 维向量（HMAC 哈希展开；仅联调用，语义无意义；model 忽略）
func (m *MockProvider) Embed(_ context.Context, _ string, input []string) ([][]float32, *UsageOpenAI, error) {
	out := make([][]float32, 0, len(input))
	for _, s := range input {
		out = append(out, mockEmbedOne(s))
	}
	tokens := 0
	for _, s := range input {
		tokens += len([]rune(s))
	}
	return out, &UsageOpenAI{PromptTokens: tokens, TotalTokens: tokens}, nil
}

// Rerank mock 重排：query 分词（CJK 2-gram+ASCII 词）在文档中的命中占比确定性打分
// ——零网络可测；同 mockEmbedOne 词袋口径（查询与文档重叠词越多分越高）
func (m *MockProvider) Rerank(_ context.Context, _, query string, documents []string, topN int) ([]RerankHit, *UsageOpenAI, error) {
	toks := bagOfTokens(query)
	hits := make([]RerankHit, 0, len(documents))
	tokens := len([]rune(query))
	for i, doc := range documents {
		tokens += len([]rune(doc))
		if len(toks) == 0 {
			hits = append(hits, RerankHit{Index: i, Score: 0})
			continue
		}
		hit := 0
		low := strings.ToLower(doc)
		for tok := range toks {
			if strings.Contains(low, tok) {
				hit++
			}
		}
		hits = append(hits, RerankHit{Index: i, Score: float64(hit) / float64(len(toks))})
	}
	sort.SliceStable(hits, func(i, j int) bool { return hits[i].Score > hits[j].Score })
	if topN > 0 && len(hits) > topN {
		hits = hits[:topN]
	}
	return hits, &UsageOpenAI{PromptTokens: tokens, TotalTokens: tokens}, nil
}

// bagOfTokens mockEmbedOne 同款词袋（去重集合形态）
func bagOfTokens(s string) map[string]bool {
	out := map[string]bool{}
	runes := []rune(strings.ToLower(s))
	var ascii strings.Builder
	flush := func() {
		if ascii.Len() > 0 {
			out[ascii.String()] = true
			ascii.Reset()
		}
	}
	for i, r := range runes {
		if r < 128 && !isSpaceASCII(byte(r)) {
			ascii.WriteRune(r)
			continue
		}
		flush()
		if r >= 0x4e00 && r <= 0x9fff && i+1 < len(runes) && runes[i+1] >= 0x4e00 && runes[i+1] <= 0x9fff {
			out[string(runes[i:i+2])] = true
		}
	}
	flush()
	return out
}

// mockEmbedOne 词袋嵌入：分词（CJK 2-gram + ASCII 词）→ 每词 HMAC 定维累加 → L2 归一化。
// 语义性质：共享词汇的文本余弦相似度高（查询与文档重叠词越多越靠前）——
// KB 自检索（摄入 mock 向量→query mock 向量→pgvector 排序）因此真实可测；
// 完全不同的文本向量近正交（词袋不相交）。HMAC 确定性：同文本同向量。
func mockEmbedOne(s string) []float32 {
	vec := make([]float32, 1024)
	add := func(tok string, weight float32) {
		mac := hmac.New(sha256.New, []byte("bbc-embed-mock"))
		mac.Write([]byte(tok))
		sum := mac.Sum(nil)
		dim := binary.BigEndian.Uint32(sum[4:8]) % 1024
		vec[dim] += weight
	}
	runes := []rune(strings.ToLower(s))
	var ascii strings.Builder
	flushASCII := func() {
		if ascii.Len() > 0 {
			add(ascii.String(), 2.0) // 完整 ASCII 词权重高于 CJK 2-gram
			ascii.Reset()
		}
	}
	for i, r := range runes {
		if r < 128 && !isSpaceASCII(byte(r)) {
			ascii.WriteRune(r)
			continue
		}
		flushASCII()
		if r >= 0x4e00 && r <= 0x9fff && i+1 < len(runes) && runes[i+1] >= 0x4e00 && runes[i+1] <= 0x9fff {
			add(string(runes[i:i+2]), 1.0) // CJK bigram
		}
	}
	flushASCII()
	var norm float64
	for _, v := range vec {
		norm += float64(v) * float64(v)
	}
	if norm > 0 {
		sqrt := float32(math.Sqrt(norm))
		for i := range vec {
			vec[i] /= sqrt
		}
	}
	return vec
}

func isSpaceASCII(b byte) bool {
	switch b {
	case ' ', '\t', '\n', '\r', ',', '.', '!', '?', ';', ':', '"', '\'', '(', ')', '[', ']', '{', '}', '<', '>', '/', '\\', '|', '@', '#', '$', '%', '^', '&', '*', '+', '=', '~', '`':
		return true
	}
	return false
}

// ---- openai_compatible 供应商（真实上游透传）----

// OpenAICompatConfig 环境装配：BBC_AIGW_OPENAI_BASE / _KEY / _MODELS("default=glm-4.7"；
// 兼容单档化前的 strong=/fast= 键，见 envDefaultModel）
type OpenAICompatConfig struct {
	BaseURL string            // 如 https://open.bigmodel.cn/api/paas/v4
	APIKey  string            // 网关侧持有（§1.2-2），仅环境注入不落库
	Models  map[string]string // 键 → 上游具体模型名
}

// OpenAICompatProvider HTTP 透传实现（SSE 原样回传）
type OpenAICompatProvider struct {
	IDOf   int64
	NameOf string
	Cfg    OpenAICompatConfig
	Client *http.Client
}

// ID 供应商标识
func (p *OpenAICompatProvider) ID() int64 { return p.IDOf }

// Name 名称
func (p *OpenAICompatProvider) Name() string { return p.NameOf }

// Kind 适配类型
func (p *OpenAICompatProvider) Kind() string { return "openai_compatible" }

// StreamChat 透传（流式逐帧回传；非流式转单帧）。req.model 为上游具体模型名
// （表驱动候选清单内模型 / env 装配默认模型，均由 handler 随候选注入请求体），直接透传上游。
func (p *OpenAICompatProvider) StreamChat(ctx context.Context, req *ChatRequest) *ProviderResult {
	frames := make(chan string, 32)
	res := &ProviderResult{Frames: frames}
	go func() {
		defer close(frames)
		body := map[string]any{"model": req.Model, "messages": req.Messages, "stream": true}
		if req.Thinking != nil {
			body["thinking"] = req.Thinking // 思考开关透传（2026-11-11）
		}
		if len(req.Tools) > 0 {
			body["tools"] = normalizeToolsForUpstream(req.Tools)
		}
		if req.Temperature != nil {
			body["temperature"] = *req.Temperature
		}
		if req.MaxTokens != nil {
			body["max_tokens"] = *req.MaxTokens
		}
		buf, _ := jsonMarshal(body)
		httpReq, err := http.NewRequestWithContext(ctx, http.MethodPost, strings.TrimSuffix(p.Cfg.BaseURL, "/")+"/chat/completions", bytes.NewReader(buf))
		if err != nil {
			res.Err = err
			return
		}
		httpReq.Header.Set("Content-Type", "application/json")
		httpReq.Header.Set("Accept", "text/event-stream")
		httpReq.Header.Set("Authorization", "Bearer "+p.Cfg.APIKey)
		client := p.Client
		if client == nil {
			client = &http.Client{Timeout: 300 * time.Second}
		}
		resp, err := client.Do(httpReq)
		if err != nil {
			res.Err = err
			return
		}
		defer resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			b, _ := io.ReadAll(io.LimitReader(resp.Body, 4<<10))
			res.Err = fmt.Errorf("上游 %d: %s", resp.StatusCode, string(b))
			return
		}
		// 非 SSE 防线（2026-11-30 真机事故）：上游 200 但返回 HTML/普通 JSON（baseUrl
		// 配错、网关劫持页）时，下方逐行扫 data: 产出零帧且无错误 → 网关透传空流
		// 「装成功」，RT 侧零正文正常收口、前端无任何提示。此地显式报错 → 候选降级
		// 下一供应商（全败 8051），不再静默
		if ct := resp.Header.Get("Content-Type"); !strings.Contains(ct, "text/event-stream") {
			b, _ := io.ReadAll(io.LimitReader(resp.Body, 2<<10))
			res.Err = fmt.Errorf("上游响应非 SSE 流（Content-Type: %s；原文前 200 字: %.200s）——baseUrl 可能指向了网页而非 OpenAI 兼容端点", ct, string(b))
			return
		}
		// SSE 逐 data: 行透传；usage 从终帧抓取
		scanner := bufio.NewScanner(resp.Body)
		scanner.Buffer(make([]byte, 0, 64<<10), 1<<20)
		for scanner.Scan() {
			line := scanner.Text()
			if !strings.HasPrefix(line, "data:") {
				continue
			}
			data := strings.TrimSpace(strings.TrimPrefix(line, "data:"))
			if data == "[DONE]" {
				return // 网关统一补 [DONE]
			}
			frames <- data
			if u := usageOfFrame(data); u != nil {
				res.Usage = u
			}
		}
		if err := scanner.Err(); err != nil {
			res.Err = err
		}
	}()
	return res
}

// Embed 真实嵌入（D24 N3a）：POST {base}/embeddings（OpenAI 协议）。model 解析：
// 表驱动候选携带的具体模型名优先；空=env 兜底装配按 Cfg.Models["embed"] 档位映射；
// 两处皆空 → 未配置。返回维度随上游模型（kb 侧 dims/epoch 校验，D24 §5.3）
func (p *OpenAICompatProvider) Embed(ctx context.Context, model string, input []string) ([][]float32, *UsageOpenAI, error) {
	upstream := model
	if upstream == "" {
		upstream = p.Cfg.Models["embed"]
	}
	if upstream == "" {
		return nil, nil, fmt.Errorf("embed 档位未配置真实供应商模型")
	}
	body, _ := jsonMarshal(map[string]any{"model": upstream, "input": input})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost,
		strings.TrimSuffix(p.Cfg.BaseURL, "/")+"/embeddings", bytes.NewReader(body))
	if err != nil {
		return nil, nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+p.Cfg.APIKey)
	client := p.Client
	if client == nil {
		client = &http.Client{Timeout: 60 * time.Second}
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		b, _ := io.ReadAll(io.LimitReader(resp.Body, 4<<10))
		return nil, nil, fmt.Errorf("上游 embeddings %d: %s", resp.StatusCode, string(b))
	}
	var out struct {
		Data []struct {
			Embedding []float32 `json:"embedding"`
			Index     int       `json:"index"`
		} `json:"data"`
		Usage *UsageOpenAI `json:"usage"`
		Error *struct {
			Message string `json:"message"`
		} `json:"error"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 64<<20)).Decode(&out); err != nil {
		return nil, nil, err
	}
	if out.Error != nil {
		return nil, nil, fmt.Errorf("上游 embeddings 错误: %s", out.Error.Message)
	}
	if len(out.Data) != len(input) {
		return nil, nil, fmt.Errorf("上游 embeddings 返回条数 %d ≠ 请求 %d", len(out.Data), len(input))
	}
	vecs := make([][]float32, len(input))
	for _, d := range out.Data {
		if d.Index < 0 || d.Index >= len(vecs) || len(d.Embedding) == 0 {
			return nil, nil, fmt.Errorf("上游 embeddings 条目非法（index=%d dim=%d）", d.Index, len(d.Embedding))
		}
		vecs[d.Index] = d.Embedding
	}
	usage := out.Usage
	if usage == nil {
		tokens := 0
		for _, s := range input {
			tokens += len([]rune(s))
		}
		usage = &UsageOpenAI{PromptTokens: tokens, TotalTokens: tokens}
	}
	return vecs, usage, nil
}

// Rerank 真实重排：POST {base}/rerank（Cohere/Jina/SiliconFlow 兼容协议）：
// 请求 {model, query, documents, top_n} → 响应 {results:[{index, relevance_score}], usage}
func (p *OpenAICompatProvider) Rerank(ctx context.Context, model, query string, documents []string, topN int) ([]RerankHit, *UsageOpenAI, error) {
	if model == "" {
		model = p.Cfg.Models["rerank"]
	}
	if model == "" {
		return nil, nil, fmt.Errorf("rerank 档位未配置真实供应商模型")
	}
	body := map[string]any{"model": model, "query": query, "documents": documents}
	if topN > 0 {
		body["top_n"] = topN
	}
	buf, _ := jsonMarshal(body)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost,
		strings.TrimSuffix(p.Cfg.BaseURL, "/")+"/rerank", bytes.NewReader(buf))
	if err != nil {
		return nil, nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+p.Cfg.APIKey)
	client := p.Client
	if client == nil {
		client = &http.Client{Timeout: 60 * time.Second}
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		b, _ := io.ReadAll(io.LimitReader(resp.Body, 4<<10))
		return nil, nil, fmt.Errorf("上游 rerank %d: %s", resp.StatusCode, string(b))
	}
	var out struct {
		Results []struct {
			Index          int      `json:"index"`
			RelevanceScore *float64 `json:"relevance_score"` // Cohere/Jina；部分实现叫 document_score
			DocumentScore  *float64 `json:"document_score"`
		} `json:"results"`
		Usage *UsageOpenAI `json:"usage"`
		Error *struct {
			Message string `json:"message"`
		} `json:"error"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 16<<20)).Decode(&out); err != nil {
		return nil, nil, err
	}
	if out.Error != nil {
		return nil, nil, fmt.Errorf("上游 rerank 错误: %s", out.Error.Message)
	}
	hits := make([]RerankHit, 0, len(out.Results))
	for _, r := range out.Results {
		score := 0.0
		if r.RelevanceScore != nil {
			score = *r.RelevanceScore
		} else if r.DocumentScore != nil {
			score = *r.DocumentScore
		}
		hits = append(hits, RerankHit{Index: r.Index, Score: score})
	}
	usage := out.Usage
	if usage == nil {
		usage = &UsageOpenAI{}
	}
	return hits, usage, nil
}

// ---- 小工具 ----

// normalizeToolsForUpstream 工具定义出站归一化（§3.1 适配层职责）：调用方形态不
// 一——Runtime（D11 §2.7）发 {name,description,inputSchema} 扁平 camelCase，
// OpenAI 官方客户端发 {type:"function",function:{name,description,parameters}}。
// 上游按 OpenAI 形态校验（智谱 1214：type cannot be empty），已带 type 的原样透传，
// 扁平形态包一层 function 壳；两形都不是的透传由上游报错。
func normalizeToolsForUpstream(tools []map[string]any) []map[string]any {
	out := make([]map[string]any, 0, len(tools))
	for _, t := range tools {
		if _, ok := t["type"]; ok {
			out = append(out, t)
			continue
		}
		name, _ := t["name"].(string)
		if name == "" {
			out = append(out, t)
			continue
		}
		fn := map[string]any{"name": name}
		if d, ok := t["description"]; ok {
			fn["description"] = d
		}
		for _, key := range []string{"parameters", "inputSchema", "input_schema"} {
			if v, ok := t[key]; ok {
				fn["parameters"] = v
				break
			}
		}
		out = append(out, map[string]any{"type": "function", "function": fn})
	}
	return out
}

func usageOfFrame(data string) *UsageOpenAI {
	if !strings.Contains(data, `"usage"`) {
		return nil
	}
	var frame struct {
		Usage *UsageOpenAI `json:"usage"`
	}
	if err := jsonUnmarshal([]byte(data), &frame); err != nil || frame.Usage == nil || frame.Usage.TotalTokens == 0 {
		return nil
	}
	return frame.Usage
}

// fileOf 从文本中提取首个 .txt/.md/.go 文件名（echo-agent 启发式）
func fileOf(text string) string {
	for _, field := range strings.FieldsFunc(text, func(r rune) bool { return r == ' ' || r == ',' || r == '，' || r == '。' || r == '\n' }) {
		f := strings.Trim(field, " \t.,。：:\"'“”")
		for _, ext := range []string{".txt", ".md", ".go"} {
			if strings.HasSuffix(f, ext) && len(f) > len(ext) {
				return f
			}
		}
	}
	return ""
}

func firstLine(s string) string {
	if i := strings.IndexByte(s, '\n'); i > 0 {
		return s[:i]
	}
	if len([]rune(s)) > 60 {
		return string([]rune(s)[:60])
	}
	return s
}

// envLoadOpenAICompat 从环境装配上游（空 base=未启用）
func envLoadOpenAICompat() *OpenAICompatProvider {
	base := os.Getenv("BBC_AIGW_OPENAI_BASE")
	if base == "" {
		return nil
	}
	models := map[string]string{}
	for _, kv := range strings.Split(os.Getenv("BBC_AIGW_OPENAI_MODELS"), ",") {
		if parts := strings.SplitN(kv, "=", 2); len(parts) == 2 && parts[1] != "" {
			models[parts[0]] = parts[1]
		}
	}
	return &OpenAICompatProvider{
		IDOf:   2,
		NameOf: "openai-compat-upstream",
		Cfg: OpenAICompatConfig{
			BaseURL: base,
			APIKey:  os.Getenv("BBC_AIGW_OPENAI_KEY"),
			Models:  models,
		},
	}
}

// mustJSONString 字符串安全转 JSON 字面量
func mustJSONString(s string) string {
	b, _ := json.Marshal(s)
	return string(b)
}

func mustJSONMap(m map[string]any) string {
	b, _ := json.Marshal(m)
	return string(b)
}

// mustJSONStringMap 便捷：{"k":"v"} 形态字面量
func mustJSONStringMap(k, v string) string { return mustJSONMap(map[string]any{k: v}) }

func jsonMarshal(v any) ([]byte, error)   { return json.Marshal(v) }
func jsonUnmarshal(b []byte, v any) error { return json.Unmarshal(b, v) }
