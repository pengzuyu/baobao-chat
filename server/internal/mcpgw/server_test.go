// mcpgw 契约测试：JSON-RPC 分发、三层身份（Bearer/_meta.bbcObo 双通道、
// OBO scope 防线二、act 归因审计）、kb_query 参数校验与业务失败语义。
// 用例与 bbrt-mcp（client 侧）行为镜像——两侧契约以此共同冻结。
package mcpgw

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	adminapi "github.com/baobaochat/server/internal/admin/api"
	"github.com/baobaochat/server/internal/platform/agentjwt"
	"github.com/baobaochat/server/internal/platform/authjwt"
)

const testSecret = "test-secret-0123456789abcdef0123456789abcdef"

// 测试用用户 uid 占位（2026-11-30 切 uuid：sub 必须是 uuid 串，非法即 -32001）
const (
	testUID7  = "00000000-0000-0000-0000-000000000007"
	testUID9  = "00000000-0000-0000-0000-000000000009"
	testUID3  = "00000000-0000-0000-0000-000000000003"
	testUID12 = "00000000-0000-0000-0000-000000000012"
)

type fixture struct {
	gw             *Gateway
	agentSigner    *agentjwt.Issuer
	kbArgs         []map[string]any // KBQuery 闭包收到的调用参数
	imSends        []map[string]any // ImSend 闭包收到的参数
	imHistoryCalls []map[string]any // ImHistory 闭包收到的调用参数
	upLoads        []map[string]any // FileUpload 闭包收到的参数
	audits         []AuditEntry
	mailReads      []map[string]any
	mailSends      []map[string]any
	// B1 只读九件的调用记录
	orgSearches   []map[string]any
	orgUserByUID  []map[string]any
	convMembers   []map[string]any
	convOpens     []map[string]any
	imRecalls     []map[string]any
	imEdits       []map[string]any
	fileTickets   []map[string]any
	imConvsCalls  []map[string]any
	imSearchCalls []map[string]any
	docReads      []map[string]any
	kbSpacesCalls []map[string]any
	kbNodesCalls  []map[string]any
	calendarCalls []map[string]any
	fileListCalls []map[string]any
	presenceCalls int
	docWrites     []map[string]any
	groupCreates  []map[string]any
	groupInvites  []map[string]any
}

func newFixture(t *testing.T) *fixture {
	t.Helper()
	// 2026-11-26 试用收口（trialGatedKbTools）在测试内放开：kb 四件是网关机制
	// （审计/OBO/参数校验）的既有测试载体，覆盖须保持到恢复开放之日；
	// 默认收口行为由 TestTrialGatedKbToolsHidden 单独反向验证。
	savedGated := trialGatedKbTools
	trialGatedKbTools = map[string]bool{}
	t.Cleanup(func() { trialGatedKbTools = savedGated })
	// D38 批3：agent 票 ES256 验签（aud 包含 bbc-corp），HS256 内部票退役
	key, err := agentjwt.GenDevKey()
	if err != nil {
		t.Fatal(err)
	}
	agentSigner := agentjwt.NewIssuerWithKey("https://bbc.test/oauth2", key)
	agentVerifier := agentjwt.NewVerifierWithKey("https://bbc.test/oauth2", key)
	f := &fixture{agentSigner: agentSigner}
	f.gw = &Gateway{opts: Options{
		Verify: func(_ context.Context, token string) (*authjwt.Claims, error) {
			return agentVerifier.Verify(token, agentjwt.AudCorp)
		},
		KBQuery: func(_ context.Context, tenantID int64, uid string, spaceIDs []string, keyword string, topK int) (any, error) {
			f.kbArgs = append(f.kbArgs, map[string]any{
				"tenant": tenantID, "uid": uid, "space_ids": spaceIDs, "keyword": keyword, "top_k": topK,
			})
			return map[string]any{"items": []map[string]any{{"doc_id": "d1", "title": "架构"}}, "took_ms": 3}, nil
		},
		ImSend: func(_ context.Context, tenantID int64, uid string, convID int64, msgType string, body json.RawMessage, mentions []string, mentionAll bool, replyToSeq int64) (any, error) {
			f.imSends = append(f.imSends, map[string]any{
				"tenant": tenantID, "uid": uid, "conv_id": convID, "msg_type": msgType, "body": string(body),
				"mentions": mentions, "mention_all": mentionAll, "reply_to_seq": replyToSeq,
			})
			return map[string]any{"msg_id": 801, "seq": 42}, nil
		},
		ImHistory: func(_ context.Context, tenantID int64, uid string, convID, beforeSeq int64, limit int) ([]string, int64, error) {
			f.imHistoryCalls = append(f.imHistoryCalls, map[string]any{
				"tenant": tenantID, "uid": uid, "conv_id": convID, "before_seq": beforeSeq, "limit": limit,
			})
			if beforeSeq > 0 { // 前翻页：假装还有更早（回 nextBefore）
				return []string{"Alice(#3): 更早的讨论"}, 3, nil
			}
			return []string{"Alice: 报销流程是什么", "【Agent】(done) 1. 提交入口：OA-报销中心…"}, 0, nil
		},
		FileUpload: func(_ context.Context, tenantID int64, uid string, name, contentType string, convID int64, r io.Reader) (any, error) {
			data, _ := io.ReadAll(r)
			f.upLoads = append(f.upLoads, map[string]any{
				"tenant": tenantID, "uid": uid, "name": name, "content_type": contentType,
				"conv_id": convID, "bytes": len(data),
			})
			return map[string]any{"file_id": "91", "name": name, "size": len(data)}, nil
		},
		MailRead: func(_ context.Context, tenantID int64, uid string, msgID int64, query, folder string, attachOnly bool, limit int) (any, error) {
			f.mailReads = append(f.mailReads, map[string]any{
				"tenant": tenantID, "uid": uid, "msg_id": msgID, "query": query,
				"folder": folder, "attach_only": attachOnly, "limit": limit,
			})
			if msgID > 0 {
				return map[string]any{"id": msgID, "subject": "方案定稿", "body": "正文"}, nil
			}
			return map[string]any{"items": []map[string]any{{"id": 31, "subject": "方案定稿", "snippet": "请审阅"}}}, nil
		},
		MailSend: func(_ context.Context, tenantID int64, uid string, to, cc []string, subject, body, inReplyTo string) (any, error) {
			f.mailSends = append(f.mailSends, map[string]any{
				"tenant": tenantID, "uid": uid, "to": to, "cc": cc,
				"subject": subject, "body": body, "in_reply_to": inReplyTo,
			})
			return map[string]any{"message_id": "m-1", "delivered": to, "undelivered": []any{}}, nil
		},
		OrgSearch: func(_ context.Context, tenantID int64, q string, limit int) (any, error) {
			f.orgSearches = append(f.orgSearches, map[string]any{"tenant": tenantID, "q": q, "limit": limit})
			return []map[string]any{{"uid": testUID12, "display_name": "张三", "employee_no": "E001", "org_path": "/公司/研发部"}}, nil
		},
		OrgUserByUID: func(_ context.Context, tenantID int64, uid string) (any, error) {
			f.orgUserByUID = append(f.orgUserByUID, map[string]any{"tenant": tenantID, "uid": uid})
			return map[string]any{"uid": uid, "display_name": "李四", "employee_no": "E002", "org_path": "/公司/研发部/平台组", "dept_id": "7"}, nil
		},
		ConvMembers: func(_ context.Context, uid string, convID int64) (any, error) {
			f.convMembers = append(f.convMembers, map[string]any{"uid": uid, "conv_id": convID})
			return map[string]any{"items": []map[string]any{{"uid": testUID12, "displayName": "张三", "role": 1}}, "has_more": false}, nil
		},
		ConvOpen: func(_ context.Context, uid string, peerUID string) (any, error) {
			f.convOpens = append(f.convOpens, map[string]any{"uid": uid, "peer_uid": peerUID})
			return map[string]any{"conv_id": "9", "type": 1, "name": ""}, nil
		},
		ImRecall: func(_ context.Context, uid string, convID, seq int64, reason string) (any, error) {
			f.imRecalls = append(f.imRecalls, map[string]any{"uid": uid, "conv_id": convID, "seq": seq, "reason": reason})
			return map[string]any{"conv_id": "5", "seq": seq, "status": 2}, nil
		},
		ImEdit: func(_ context.Context, uid string, convID, seq int64, text string) (any, error) {
			f.imEdits = append(f.imEdits, map[string]any{"uid": uid, "conv_id": convID, "seq": seq, "text": text})
			return map[string]any{"conv_id": "5", "seq": seq, "edit_version": 2}, nil
		},
		FileTicket: func(_ context.Context, tenantID int64, uid string, fileID int64) (any, error) {
			f.fileTickets = append(f.fileTickets, map[string]any{"tenant": tenantID, "uid": uid, "file_id": fileID})
			return map[string]any{"url": "https://dl.test/f/91", "expires_in": 120}, nil
		},
		ImConvs: func(_ context.Context, uid string, query string) (any, error) {
			f.imConvsCalls = append(f.imConvsCalls, map[string]any{"uid": uid, "query": query})
			return map[string]any{"items": []map[string]any{{"id": "5", "type": 1, "name": "张三", "peerUid": testUID12, "lastMsgDigest": "明天见"}}}, nil
		},
		ImSearch: func(_ context.Context, uid string, p ImSearchParams) (any, error) {
			f.imSearchCalls = append(f.imSearchCalls, map[string]any{"uid": uid, "keyword": p.Keyword, "conv_id": p.ConvID, "limit": p.Limit})
			return map[string]any{"items": []map[string]any{{"msg_id": 77, "conv_id": 5, "snippet": "报销流程…"}}}, nil
		},
		DocRead: func(_ context.Context, tenantID int64, uid string, docID int64) (any, error) {
			f.docReads = append(f.docReads, map[string]any{"tenant": tenantID, "uid": uid, "doc_id": docID})
			return map[string]any{"doc": map[string]any{"id": "3", "title": "部署手册", "status": "ready"}, "chunks": []map[string]any{{"seq": 1, "content": "第一章…"}}}, nil
		},
		KbSpaces: func(_ context.Context, tenantID int64, uid string) (any, error) {
			f.kbSpacesCalls = append(f.kbSpacesCalls, map[string]any{"tenant": tenantID, "uid": uid})
			return []map[string]any{{"id": "1", "name": "公司知识库", "space_type": "company"}}, nil
		},
		KbNodes: func(_ context.Context, tenantID int64, uid string, spaceID, parentID int64) (any, error) {
			f.kbNodesCalls = append(f.kbNodesCalls, map[string]any{"tenant": tenantID, "uid": uid, "space_id": spaceID, "parent_id": parentID})
			return map[string]any{"dirs": []map[string]any{{"id": "2", "name": "运维"}}, "docs": []map[string]any{}}, nil
		},
		CalendarQuery: func(_ context.Context, tenantID int64, year, month int) (any, error) {
			f.calendarCalls = append(f.calendarCalls, map[string]any{"tenant": tenantID, "year": year, "month": month})
			return map[string]any{"year": year, "days": []map[string]any{{"date": fmt.Sprintf("%04d-01-01", year), "type": "holiday"}}}, nil
		},
		FileList: func(_ context.Context, tenantID int64, uid string, convID int64) (any, error) {
			f.fileListCalls = append(f.fileListCalls, map[string]any{"tenant": tenantID, "uid": uid, "conv_id": convID})
			return []map[string]any{{"id": "91", "name": "报告.pdf", "size": 1024}}, nil
		},
		PresenceSnapshot: func() map[string]string {
			f.presenceCalls++
			return map[string]string{testUID7: "online", testUID12: "offline", testUID3: "away"}
		},
		DocWrite: func(_ context.Context, tenantID int64, uid string, spaceID, nodeID int64, title, format, content string) (any, error) {
			f.docWrites = append(f.docWrites, map[string]any{
				"tenant": tenantID, "uid": uid, "space_id": spaceID, "node_id": nodeID,
				"title": title, "format": format, "content": content,
			})
			return map[string]any{"id": "9", "title": title, "status": "ready"}, nil
		},
		GroupCreate: func(_ context.Context, uid string, name string, memberIDs []string) (any, error) {
			f.groupCreates = append(f.groupCreates, map[string]any{"uid": uid, "name": name, "members": memberIDs})
			return map[string]any{"id": "77", "type": 2, "name": name, "memberCount": len(memberIDs) + 1}, nil
		},
		GroupInvite: func(_ context.Context, uid string, convID int64, uids []string) error {
			f.groupInvites = append(f.groupInvites, map[string]any{"uid": uid, "conv_id": convID, "uids": uids})
			return nil
		},
		Audit: func(_ context.Context, e AuditEntry) { f.audits = append(f.audits, e) },
	}}
	return f
}

// mint 签发测试 agent 票（D38 批3 ES256；OBO 时携带 act 与 scope；aud=bbc-corp）
func (f *fixture) mint(t *testing.T, subject string, obo bool, scopes ...string) string {
	t.Helper()
	now := time.Now().Unix()
	c := agentjwt.Claims{
		Subject: subject, TenantID: 1, Audience: []string{agentjwt.AudCorp}, Scope: scopes,
		JWTID: authjwt.NewJTI(), IssuedAt: now, ExpiresAt: now + 600,
	}
	if obo {
		c.Actor = &agentjwt.Act{Sub: "sess-1"}
	}
	tok, err := f.agentSigner.Sign(c)
	if err != nil {
		t.Fatalf("签发令牌失败: %v", err)
	}
	return tok
}

// post 发一帧 JSON-RPC（auth 为空则不带 Authorization 头）
func post(t *testing.T, gw *Gateway, body, auth string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequest(http.MethodPost, "/mcp/corp", strings.NewReader(body))
	if auth != "" {
		req.Header.Set("Authorization", "Bearer "+auth)
	}
	rec := httptest.NewRecorder()
	gw.HandleMCP(rec, req)
	return rec
}

// decode 解 JSON-RPC 回包
func decode(t *testing.T, rec *httptest.ResponseRecorder) map[string]any {
	t.Helper()
	var v map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &v); err != nil {
		t.Fatalf("回包非法 JSON: %v: %s", err, rec.Body.String())
	}
	return v
}

func errCode(t *testing.T, v map[string]any) float64 {
	t.Helper()
	e, ok := v["error"].(map[string]any)
	if !ok {
		t.Fatalf("期望 JSON-RPC error，得到: %v", v)
	}
	return e["code"].(float64)
}

func TestInitializeHandshake(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"bbrt","version":"0.1"}}}`, tok)
	if rec.Code != 200 {
		t.Fatalf("initialize 状态码 %d", rec.Code)
	}
	res := decode(t, rec)["result"].(map[string]any)
	if res["protocolVersion"] != "2024-11-05" {
		t.Fatalf("协议版本回声失败: %v", res)
	}
	if res["serverInfo"].(map[string]any)["name"] != ServerName {
		t.Fatalf("serverInfo.name: %v", res)
	}
}

func TestInitializeWithoutTokenRejected(t *testing.T) {
	f := newFixture(t)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}`, "")
	if code := errCode(t, decode(t, rec)); code != codeUnauthorized {
		t.Fatalf("无令牌应 -32001，得到 %v", code)
	}
}

func TestToolsListDeclaresRiskAnnotation(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}`, tok)
	tools := decode(t, rec)["result"].(map[string]any)["tools"].([]any)
	if len(tools) != 25 {
		t.Fatalf("供给应为 25 工具（六件+B1 九件+身份面三件+消息补救/protected 面四件+B2 doc_write+B4 群管理两件）: %d 项", len(tools))
	}
	// 风险级与 09 篇 §3.1 权威表逐项对齐（客户端 gate 按此分档）
	want := map[string]string{
		"kb_query": "low", "im_send": "high", "im_history": "low", "file_upload": "medium",
		"mail_read": "low", "mail_send": "high",
		"org_search": "low", "im_convs": "low", "im_search": "low", "doc_read": "low",
		"kb_spaces": "low", "kb_nodes": "low", "calendar_query": "low",
		"file_list": "low", "presences": "low", "doc_write": "high",
		"group_create": "high", "group_invite": "high",
		// 身份面三件（2026-12-16）：只读、无 scope
		"me": "low", "user_get": "low", "conv_members": "low",
		// P1 四件（2026-12-16）：撤回/编辑/开单聊=medium，文件票据=low
		"conv_open": "medium", "im_recall": "medium", "im_edit": "medium", "file_download": "low",
	}
	got := map[string]string{}
	for _, tl := range tools {
		m := tl.(map[string]any)
		got[m["name"].(string)] = m["annotations"].(map[string]any)["x-bbc-risk"].(string)
	}
	for name, risk := range want {
		if got[name] != risk {
			t.Fatalf("%s 风险级应为 %s，得到 %v（全集: %v）", name, risk, got[name], got)
		}
	}
}

// TestToolsListDeclaresReadOnlyHint 2026-12-22：MCP 标准 annotations.readOnlyHint
// 随 tools/list 下发——只读调查子 agent（explorer）工具面按它筛（bbrt-mcp
// discovery 读）。查询/检索/读取类 true，写类/触人类 false；与客户端 gate.rs
// static_category 只读表同源口径
func TestToolsListDeclaresReadOnlyHint(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}`, tok)
	tools := decode(t, rec)["result"].(map[string]any)["tools"].([]any)
	want := map[string]bool{
		"kb_query": true, "im_send": false, "im_history": true, "file_upload": false,
		"mail_read": true, "mail_send": false,
		"org_search": true, "im_convs": true, "im_search": true, "doc_read": true,
		"kb_spaces": true, "kb_nodes": true, "calendar_query": true,
		"file_list": true, "presences": true, "doc_write": false,
		"group_create": false, "group_invite": false,
		// 身份面三件（2026-12-16）：me/user_get/conv_members 均只读
		"me": true, "user_get": true, "conv_members": true,
		// P1 四件：file_download 只读；conv_open/im_recall/im_edit 是写
		"file_download": true, "conv_open": false, "im_recall": false, "im_edit": false,
	}
	got := map[string]bool{}
	for _, tl := range tools {
		m := tl.(map[string]any)
		got[m["name"].(string)] = m["annotations"].(map[string]any)["readOnlyHint"].(bool)
	}
	for name, ro := range want {
		if got[name] != ro {
			t.Fatalf("%s readOnlyHint 应为 %v，得到 %v（全集: %v）", name, ro, got[name], got)
		}
	}
	if len(got) != 25 {
		t.Fatalf("应逐工具下发 readOnlyHint（25 项），得到 %d", len(got))
	}
}

// TestScopeRegistry 锁 ToolDef.Scope 字面量与权限点字典的登记关系（2026-12-23
// scope 分级拍板）：非空 Scope 必须是 adminapi.KnownPermPoint 已登记项——OBO 票的
// scope 来自管理端按字典勾点下发，字面量写了字典没有的点等于永远拒（-32002）且
// 管理端无从授权；此前 doc:file:edit / im:conv:manage 即此状态（字典 v4 补齐）。
// 分级口径：只对内容敏感/写类设点（mail 两件、im_send、file_upload、doc_write、
// group 两件、kb_query）；低敏只读件不设（防线三在域服务按 uid 过滤兜底）
func TestScopeRegistry(t *testing.T) {
	for _, tool := range corpTools() {
		if tool.Scope == "" {
			continue
		}
		if !adminapi.KnownPermPoint(tool.Scope) {
			t.Errorf("%s 的 Scope %q 未在权限点字典登记（adminapi.permDictionary），OBO 票永远拿不到该 scope", tool.Name, tool.Scope)
		}
	}
	// 写类/敏感件必设点（防止后续改动把闸拆没）：ReadOnly=false 的工具，以及
	// mail_read（只读但内容敏感，22 篇默认关）
	for _, tool := range corpTools() {
		if tool.Scope == "" && (!tool.ReadOnly || tool.Name == "mail_read") {
			t.Errorf("%s 属写类/内容敏感件，必须设 Scope 闸", tool.Name)
		}
	}
}

// TestTrialGatedKbToolsHidden 2026-11-26 试用收口反向验证：默认（夹具放开之前的
// 生产口径）知识库四件不对 Agent 开放——tools/list 不广播（18→14）、tools/call
// 经 findTool 拦为未知工具；恢复开放=清空 trialGatedKbTools（存量 kb 用例即刻复效）。
func TestTrialGatedKbToolsHidden(t *testing.T) {
	f := newFixture(t)
	trialGatedKbTools = map[string]bool{
		"kb_query": true, "doc_read": true, "kb_spaces": true, "kb_nodes": true,
	}

	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":30,"method":"tools/list","params":{}}`, tok)
	tools := decode(t, rec)["result"].(map[string]any)["tools"].([]any)
	if len(tools) != 21 {
		t.Fatalf("收口后供给应为 21 工具（25-kb 四件）: %d 项", len(tools))
	}
	for _, tl := range tools {
		name := tl.(map[string]any)["name"].(string)
		if trialGatedKbTools[name] {
			t.Fatalf("%s 收口期间不应广播", name)
		}
	}

	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"kb_query","arguments":{"keyword":"x"}}}`, tok)
	if code := errCode(t, decode(t, rec)); code != codeUnknownTool {
		t.Fatalf("收口工具调用应 -32003 未知工具，得到 %v", code)
	}
}

func TestCallKbQueryHappyPathBearer(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"kb_query","arguments":{"keyword":"架构","top_k":5},"_meta":{"bbcAct":"agent:sess-1"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("应成功: %v", res)
	}
	content := res["content"].([]any)[0].(map[string]any)
	if content["type"] != "text" {
		t.Fatal("content 应为 text 通道")
	}
	if !strings.Contains(content["text"].(string), `"doc_id":"d1"`) {
		t.Fatalf("text 应含 KB 结果 JSON: %v", content["text"])
	}
	// 闭包收到主体上下文（② 传播 → 防线三依据）
	if len(f.kbArgs) != 1 || f.kbArgs[0]["uid"] != testUID7 || f.kbArgs[0]["top_k"] != 5 {
		t.Fatalf("KBQuery 参数: %v", f.kbArgs)
	}
	// 审计（③ 归因，D38 批3：act 权威源=票内 act；请求 _meta.bbcAct 已退役被忽略，
	// 非 OBO 用户票无 act → 审计 Act 空）
	if len(f.audits) != 1 || !f.audits[0].OK || f.audits[0].Subject != testUID7 || f.audits[0].Tool != "kb_query" || f.audits[0].Act != "" {
		t.Fatalf("审计行: %+v", f.audits)
	}
}

func TestCallKbQueryMetaOboFallback(t *testing.T) {
	// stdio 语义身份随行：无 Authorization 头，OBO 在 params._meta.bbcObo
	f := newFixture(t)
	obo := f.mint(t, testUID9, true, "kb:query:use")
	body := `{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"kb_query","arguments":{"keyword":"x"},"_meta":{"bbcObo":"` + obo + `","bbcAct":"expert:ppt:a1"}}}`
	rec := post(t, f.gw, body, "")
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("OBO 带 scope 应放行: %v", res)
	}
	if f.kbArgs[0]["uid"] != testUID9 {
		t.Fatalf("主体应取 OBO sub=9: %v", f.kbArgs)
	}
	// D38 批3：act=票内 act.sub（sess-1）；meta bbcAct 已退役被忽略；bbcObo meta 主体兜底仍生效
	if f.audits[0].OBO != true || f.audits[0].Act != "sess-1" {
		t.Fatalf("审计应记 OBO 与票内归因: %+v", f.audits)
	}
}

func TestCallOboMissingScopeDenied(t *testing.T) {
	f := newFixture(t)
	obo := f.mint(t, testUID9, true, "im:message:send") // 无 kb:query:use
	body := `{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"kb_query","arguments":{"keyword":"x"},"_meta":{"bbcObo":"` + obo + `"}}}`
	rec := post(t, f.gw, body, "")
	if code := errCode(t, decode(t, rec)); code != codeScopeDenied {
		t.Fatalf("OBO 缺 scope 应 -32002，得到 %v", code)
	}
	if f.audits[0].OK || f.audits[0].ErrCode != "-32002" {
		t.Fatalf("审计应记失败: %+v", f.audits)
	}
	if len(f.kbArgs) != 0 {
		t.Fatal("scope 拒绝不得触达域服务")
	}
}

func TestCallNoTokenRejected(t *testing.T) {
	f := newFixture(t)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"kb_query","arguments":{"keyword":"x"}}}`, "")
	if code := errCode(t, decode(t, rec)); code != codeUnauthorized {
		t.Fatalf("应 -32001，得到 %v", code)
	}
}

func TestCallUnknownTool(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"app_write","arguments":{}}}`, tok)
	if code := errCode(t, decode(t, rec)); code != codeUnknownTool {
		t.Fatalf("未知工具应 -32003（app_write 为 09 篇类别占位名，未供给），得到 %v", code)
	}
}

func TestCallImSendTextAndCard(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	// text 形态
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"text","text":"部署完成"},"_meta":{"bbcAct":"agent:s1"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("应成功: %v", res)
	}
	if len(f.imSends) != 1 || f.imSends[0]["uid"] != testUID7 || f.imSends[0]["conv_id"] != int64(5) ||
		f.imSends[0]["msg_type"] != "text" || !strings.Contains(f.imSends[0]["body"].(string), "部署完成") {
		t.Fatalf("ImSend 参数: %+v", f.imSends)
	}
	// agent_card 形态：card 原样透传
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"agent_card","card":{"kind":"task_done","title":"构建完成"}}}}`, tok)
	if decode(t, rec)["result"].(map[string]any)["isError"] == true {
		t.Fatal("agent_card 应成功")
	}
	if !strings.Contains(f.imSends[1]["body"].(string), "task_done") {
		t.Fatalf("card 应原样透传: %+v", f.imSends[1])
	}
	// 参数校验：枚举外 msg_type / text 缺失 / conv_id 缺失
	for _, args := range []string{
		`{"conv_id":5,"msg_type":"markdown"}`,
		`{"conv_id":5,"msg_type":"text"}`,
		`{"msg_type":"text","text":"x"}`,
	} {
		body := `{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"im_send","arguments":` + args + `}}`
		if code := errCode(t, decode(t, post(t, f.gw, body, tok))); code != codeInvalidParams {
			t.Fatalf("im_send 参数 %s 应 -32602", args)
		}
	}
	// OBO 缺 im:message:send → 防线二拒绝（高风险工具 scope 强制）
	obo := f.mint(t, testUID9, true, "kb:query:use")
	body := `{"jsonrpc":"2.0","id":24,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"text","text":"x"},"_meta":{"bbcObo":"` + obo + `"}}}`
	if code := errCode(t, decode(t, post(t, f.gw, body, ""))); code != codeScopeDenied {
		t.Fatal("OBO 缺 im:message:send 应 -32002")
	}
}

func TestCallFileUploadHappyAndValidation(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	b64 := base64.StdEncoding.EncodeToString([]byte("hello-bytes-123"))
	body := `{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"file_upload","arguments":{"filename":"报告.txt","content_b64":"` + b64 + `","content_type":"text/plain","conv_id":5}}}`
	rec := post(t, f.gw, body, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("应成功: %v", res)
	}
	if len(f.upLoads) != 1 || f.upLoads[0]["bytes"] != len("hello-bytes-123") || f.upLoads[0]["conv_id"] != int64(5) {
		t.Fatalf("FileUpload 参数: %+v", f.upLoads)
	}
	// b64 非法 / filename 缺失 / content 空
	for _, args := range []string{
		`{"filename":"a.txt","content_b64":"!!非法!!"}`,
		`{"content_b64":"` + b64 + `"}`,
		`{"filename":"a.txt","content_b64":""}`,
	} {
		b := `{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"file_upload","arguments":` + args + `}}`
		if code := errCode(t, decode(t, post(t, f.gw, b, tok))); code != codeInvalidParams {
			t.Fatalf("file_upload 参数 %s 应 -32602", args)
		}
	}
	// OBO 缺 file:upload → 拒绝
	obo := f.mint(t, testUID9, true, "im:message:send")
	b := `{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"file_upload","arguments":{"filename":"a.txt","content_b64":"` + b64 + `"},"_meta":{"bbcObo":"` + obo + `"}}}`
	if code := errCode(t, decode(t, post(t, f.gw, b, ""))); code != codeScopeDenied {
		t.Fatal("OBO 缺 file:upload 应 -32002")
	}
	// 域业务失败（如超 20MB）→ isError 结果
	f.gw.opts.FileUpload = func(context.Context, int64, string, string, string, int64, io.Reader) (any, error) {
		return nil, context.DeadlineExceeded
	}
	rec = post(t, f.gw, body, tok)
	if decode(t, rec)["result"].(map[string]any)["isError"] != true {
		t.Fatal("域失败应 isError=true")
	}
}

func TestCallInvalidParams(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	for _, args := range []string{`{}`, `{"keyword":""}`, `{"keyword":"` + strings.Repeat("长", 513) + `"}`, `{"keyword":"x","top_k":21}`} {
		body := `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"kb_query","arguments":` + args + `}}`
		if code := errCode(t, decode(t, post(t, f.gw, body, tok))); code != codeInvalidParams {
			t.Fatalf("参数 %s 应 -32602", args)
		}
	}
}

func TestKbBusinessErrorIsToolResultNotRpcError(t *testing.T) {
	// MCP 语义：业务失败 = isError 结果（模型自行处置），非 JSON-RPC error
	f := newFixture(t)
	f.gw.opts.KBQuery = func(context.Context, int64, string, []string, string, int) (any, error) {
		return nil, context.DeadlineExceeded
	}
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"kb_query","arguments":{"keyword":"x"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] != true {
		t.Fatalf("业务失败应 isError=true: %v", res)
	}
}

func TestUnknownMethod(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":10,"method":"resources/list","params":{}}`, tok)
	if code := errCode(t, decode(t, rec)); code != codeMethodNotFound {
		t.Fatalf("应 -32601，得到 %v", code)
	}
}

func TestNotificationAcceptedSilently(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}`, tok)
	if rec.Code != http.StatusAccepted {
		t.Fatalf("通知应 202，得到 %d", rec.Code)
	}
}

func TestPing(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":11,"method":"ping"}`, tok)
	if decode(t, rec)["result"] == nil {
		t.Fatal("ping 应回空 result")
	}
}

func TestGetRejected(t *testing.T) {
	f := newFixture(t)
	req := httptest.NewRequest(http.MethodGet, "/mcp/corp", nil)
	rec := httptest.NewRecorder()
	f.gw.HandleMCP(rec, req)
	if rec.Code != http.StatusMethodNotAllowed {
		t.Fatalf("GET 应 405，得到 %d", rec.Code)
	}
}

// mail_read/mail_send 供给（22 §4.7）：三态读取/发送链路/参数与 scope 防线
func TestMailToolsSupply(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	// ① 列表（folder 默认 inbox）
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"mail_read","arguments":{"limit":5}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("列表应成功: %v", res)
	}
	// ② 检索
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"mail_read","arguments":{"query":"预算"}}}`, tok)
	res = decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("检索应成功: %v", res)
	}
	// ③ 单封详情
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"mail_read","arguments":{"msg_id":31}}}`, tok)
	res = decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true || !strings.Contains(rec.Body.String(), "正文") {
		t.Fatalf("单封应含正文: %v", res)
	}
	// folder 空透传（mail 域侧默认 inbox——域兜底不重复）
	if len(f.mailReads) != 3 || f.mailReads[0]["folder"] != "" || f.mailReads[2]["msg_id"] != int64(31) {
		t.Fatalf("三态读取: %v", f.mailReads)
	}
	// ④ limit 越界
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"mail_read","arguments":{"limit":99}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != -32602 {
		t.Fatalf("limit 越界应 -32602: %v", c)
	}
}

func TestMailSendSupply(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	// 发送成功：主体传播+检查链入域
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":40,"method":"tools/call","params":{"name":"mail_send","arguments":{"to":["E100002@corp.company.internal"],"subject":"评审邀请","body":"请审阅","cc":["E100003@corp.company.internal"]},"_meta":{"bbcAct":"agent:sess-m"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true || !strings.Contains(rec.Body.String(), "delivered") {
		t.Fatalf("发送应成功: %v", res)
	}
	if len(f.mailSends) != 1 || f.mailSends[0]["uid"] != testUID7 || len(f.mailSends[0]["cc"].([]string)) != 1 {
		t.Fatalf("发送链路: %v", f.mailSends)
	}
	// D38 批3：act 权威源=票内（非 OBO 用户票无 act → 空；meta bbcAct 忽略）
	if len(f.audits) != 1 || f.audits[0].Tool != "mail_send" || f.audits[0].Act != "" {
		t.Fatalf("审计: %+v", f.audits)
	}
	// to 缺失
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":41,"method":"tools/call","params":{"name":"mail_send","arguments":{"subject":"x","body":"y"}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != -32602 {
		t.Fatalf("缺 to 应 -32602: %v", c)
	}
	// OBO 缺 mail scope → 防线二（-32002）
	f2 := newFixture(t)
	obo := f2.mint(t, testUID9, true, "im:message:send") // 无 mail:agent_tool
	body := `{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"mail_send","arguments":{"to":["x@corp.company.internal"],"subject":"s","body":"b"},"_meta":{"bbcObo":"` + obo + `"}}}`
	rec = post(t, f2.gw, body, "")
	if c := errCode(t, decode(t, rec)); c != -32002 {
		t.Fatalf("OBO 缺 scope 应 -32002: %v", c)
	}
}

// im_history（D18 §3.5 agent 自读上下文）：默认 limit=50 透传、结果行进 text 通道
func TestCallImHistory(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"im_history","arguments":{"conv_id":7},"_meta":{"bbcAct":"agent:sess-2"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("应成功: %v", res)
	}
	content := res["content"].([]any)[0].(map[string]any)
	text := content["text"].(string)
	if !strings.Contains(text, "报销流程") || !strings.Contains(text, "Agent") {
		t.Fatalf("im_history 行摘要缺失: %s", text)
	}
	if len(f.imHistoryCalls) != 1 || f.imHistoryCalls[0]["limit"] != 50 || f.imHistoryCalls[0]["conv_id"] != int64(7) {
		t.Fatalf("ImHistory 参数（默认 limit=50）: %+v", f.imHistoryCalls)
	}
}

// ── B1 只读九件（2026-11-23）：happy path + 默认值 + OBO scope + uids 过滤 ──

// org_search：happy path 透传 tenant/uid，默认 limit=20
func TestCallOrgSearch(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"org_search","arguments":{"query":"zhangsan"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("应成功: %v", res)
	}
	if text := res["content"].([]any)[0].(map[string]any)["text"].(string); !strings.Contains(text, "张三") {
		t.Fatalf("org_search 结果缺失: %s", text)
	}
	if len(f.orgSearches) != 1 || f.orgSearches[0]["limit"] != 20 || f.orgSearches[0]["q"] != "zhangsan" {
		t.Fatalf("OrgSearch 参数（默认 limit=20）: %+v", f.orgSearches)
	}
	// 空关键词 → -32602
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"org_search","arguments":{}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 query 应 -32602: %v", c)
	}
}

// im_convs + im_search：人名→conv_id 反查入口 + 全局检索投影
func TestCallImConvsAndSearch(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"im_convs","arguments":{"query":"张三"}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("im_convs 应成功: %v", res)
	}
	if len(f.imConvsCalls) != 1 || f.imConvsCalls[0]["query"] != "张三" {
		t.Fatalf("ImConvs 参数: %+v", f.imConvsCalls)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"im_search","arguments":{"keyword":"报销","conv_id":5,"limit":30}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("im_search 应成功: %v", res)
	}
	if len(f.imSearchCalls) != 1 || f.imSearchCalls[0]["keyword"] != "报销" || f.imSearchCalls[0]["conv_id"] != int64(5) {
		t.Fatalf("ImSearch 参数: %+v", f.imSearchCalls)
	}
}

// 身份面三件（2026-12-16）：me 取调用者本人、user_get 按 uid 且拦非 uuid 串、
// conv_members 校验 conv_id——三件均低风险只读、无 scope（见 TestScopeRegistry）
func TestCallIdentityTools(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	// me：零参数，闭包收到的 uid 必须是调用者本人
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"me","arguments":{}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("me 应成功: %v", res)
	}
	if len(f.orgUserByUID) != 1 || f.orgUserByUID[0]["uid"] != testUID9 {
		t.Fatalf("me 应取调用者本人: %+v", f.orgUserByUID)
	}
	// user_get：缺 uid / 非 uuid → -32602；合法 uid 透传
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"user_get","arguments":{}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 uid 应 -32602: %v", c)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"user_get","arguments":{"uid":"李四"}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("非 uuid 的 uid 应 -32602: %v", c)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"user_get","arguments":{"uid":"`+testUID12+`"}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("user_get 应成功: %v", res)
	}
	if len(f.orgUserByUID) != 2 || f.orgUserByUID[1]["uid"] != testUID12 {
		t.Fatalf("user_get 应透传目标 uid: %+v", f.orgUserByUID)
	}
	// conv_members：缺 conv_id → -32602；合法 conv_id 透传
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":24,"method":"tools/call","params":{"name":"conv_members","arguments":{}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 conv_id 应 -32602: %v", c)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":25,"method":"tools/call","params":{"name":"conv_members","arguments":{"conv_id":5}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("conv_members 应成功: %v", res)
	}
	if text := res["content"].([]any)[0].(map[string]any)["text"].(string); !strings.Contains(text, "张三") {
		t.Fatalf("conv_members 结果应含成员姓名: %s", text)
	}
	if len(f.convMembers) != 1 || f.convMembers[0]["conv_id"] != int64(5) || f.convMembers[0]["uid"] != testUID9 {
		t.Fatalf("conv_members 参数: %+v", f.convMembers)
	}
}

// im_history 前翻（2026-12-16）：before_seq 透传闭包；闭包回 nextBefore>0 时
// 页末追加下段游标行（agent 靠它继续往前读）；首页无更早不出该行
func TestCallImHistoryPaging(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"im_history","arguments":{"conv_id":7,"before_seq":9,"limit":20}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("im_history 前翻应成功: %v", res)
	}
	if len(f.imHistoryCalls) != 1 || f.imHistoryCalls[0]["before_seq"] != int64(9) {
		t.Fatalf("before_seq 应透传: %+v", f.imHistoryCalls)
	}
	text := res["content"].([]any)[0].(map[string]any)["text"].(string)
	if !strings.Contains(text, "before_seq=3") {
		t.Fatalf("页末应给下段游标: %s", text)
	}
	// 首页（latest，无更早）：不出游标行
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"im_history","arguments":{"conv_id":7}}}`, tok)
	home := decode(t, rec)["result"].(map[string]any)["content"].([]any)[0].(map[string]any)["text"].(string)
	if strings.Contains(home, "更早消息未完") {
		t.Fatalf("无更早时不应出游标行: %s", home)
	}
}

// im_send 补的 @人与引用回复（2026-12-16）：三参透传；mentions 非 uuid 串提前拦 -32602
func TestCallImSendMentionsAndReply(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"text","text":"@张三 看下","mentions":["`+testUID12+`"],"mention_all":true,"reply_to_seq":12}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("im_send 应成功: %v", res)
	}
	if len(f.imSends) != 1 {
		t.Fatalf("imSends: %+v", f.imSends)
	}
	ms, _ := f.imSends[0]["mentions"].([]string)
	if len(ms) != 1 || ms[0] != testUID12 || f.imSends[0]["mention_all"] != true || f.imSends[0]["reply_to_seq"] != int64(12) {
		t.Fatalf("mentions/mention_all/reply_to_seq 应透传: %+v", f.imSends[0])
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"text","text":"hi","mentions":["张三"]}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("mentions 非 uuid 应 -32602: %v", c)
	}
}

// P1 四件（2026-12-16）：conv_open/im_recall/im_edit 参数校验与透传、file_download 开票
func TestCallConvAndMessageFixTools(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID7, false)
	// conv_open：合法 peer_uid 透传；缺/非 uuid → -32602
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":34,"method":"tools/call","params":{"name":"conv_open","arguments":{"peer_uid":"`+testUID12+`"}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("conv_open 应成功: %v", res)
	}
	if len(f.convOpens) != 1 || f.convOpens[0]["peer_uid"] != testUID12 {
		t.Fatalf("conv_open 参数: %+v", f.convOpens)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":35,"method":"tools/call","params":{"name":"conv_open","arguments":{"peer_uid":"张三"}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("peer_uid 非 uuid 应 -32602: %v", c)
	}
	// im_recall：seq 必填；reason 可选透传
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":36,"method":"tools/call","params":{"name":"im_recall","arguments":{"conv_id":5,"seq":12,"reason":"错字"}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("im_recall 应成功: %v", res)
	}
	if len(f.imRecalls) != 1 || f.imRecalls[0]["seq"] != int64(12) || f.imRecalls[0]["reason"] != "错字" {
		t.Fatalf("im_recall 参数: %+v", f.imRecalls)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":37,"method":"tools/call","params":{"name":"im_recall","arguments":{"conv_id":5}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 seq 应 -32602: %v", c)
	}
	// im_edit：text 必填
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":38,"method":"tools/call","params":{"name":"im_edit","arguments":{"conv_id":5,"seq":12,"text":"改好"}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("im_edit 应成功: %v", res)
	}
	if len(f.imEdits) != 1 || f.imEdits[0]["text"] != "改好" {
		t.Fatalf("im_edit 参数: %+v", f.imEdits)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":39,"method":"tools/call","params":{"name":"im_edit","arguments":{"conv_id":5,"seq":12}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 text 应 -32602: %v", c)
	}
	// file_download：file_id 必填；回一次性 URL
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":40,"method":"tools/call","params":{"name":"file_download","arguments":{"file_id":91}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("file_download 应成功: %v", res)
	}
	if text := res["content"].([]any)[0].(map[string]any)["text"].(string); !strings.Contains(text, "https://dl.test/f/91") {
		t.Fatalf("file_download 应回 URL: %s", text)
	}
	if len(f.fileTickets) != 1 || f.fileTickets[0]["file_id"] != int64(91) {
		t.Fatalf("file_download 参数: %+v", f.fileTickets)
	}
}

// doc_read/kb_spaces/kb_nodes：KB 全文通道与结构浏览
func TestCallKbReadTools(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"doc_read","arguments":{"doc_id":3}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if text := res["content"].([]any)[0].(map[string]any)["text"].(string); !strings.Contains(text, "部署手册") || !strings.Contains(text, "chunks") {
		t.Fatalf("doc_read 应含 meta+chunks: %s", text)
	}
	post(t, f.gw, `{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"kb_spaces","arguments":{}}}`, tok)
	post(t, f.gw, `{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"kb_nodes","arguments":{"space_id":1}}}`, tok)
	if len(f.kbSpacesCalls) != 1 || len(f.kbNodesCalls) != 1 || f.kbNodesCalls[0]["parent_id"] != int64(0) {
		t.Fatalf("kb_spaces/kb_nodes 参数: %+v %+v", f.kbSpacesCalls, f.kbNodesCalls)
	}
	// 缺 space_id → -32602
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"kb_nodes","arguments":{}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 space_id 应 -32602: %v", c)
	}
}

// calendar_query：默认当前年；file_list：conv_id=0 我的云盘
func TestCallCalendarAndFileList(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"calendar_query","arguments":{}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("calendar_query 应成功: %v", res)
	}
	if len(f.calendarCalls) != 1 || f.calendarCalls[0]["year"] != time.Now().Year() {
		t.Fatalf("CalendarQuery 默认年: %+v", f.calendarCalls)
	}
	post(t, f.gw, `{"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"file_list","arguments":{"conv_id":5}}}`, tok)
	if len(f.fileListCalls) != 1 || f.fileListCalls[0]["conv_id"] != int64(5) {
		t.Fatalf("FileList 参数: %+v", f.fileListCalls)
	}
}

// presences：全量快照 uid 升序（uuid 串字典序）；uids 过滤
func TestCallPresences(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"presences","arguments":{}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	text := res["content"].([]any)[0].(map[string]any)["text"].(string)
	var v struct {
		Items []map[string]string `json:"items"`
	}
	if err := json.Unmarshal([]byte(text), &v); err != nil {
		t.Fatalf("presences 结果非法: %v", err)
	}
	// 字典序升序：…0003 < …0007 < …0012（uuid 串逐字符比较）
	if len(v.Items) != 3 || v.Items[0]["uid"] != testUID3 || v.Items[2]["uid"] != testUID12 {
		t.Fatalf("presences 全量应 3 条 uid 升序: %+v", v.Items)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"presences","arguments":{"uids":["`+testUID7+`"]}}}`, tok)
	text = decode(t, rec)["result"].(map[string]any)["content"].([]any)[0].(map[string]any)["text"].(string)
	if err := json.Unmarshal([]byte(text), &v); err != nil || len(v.Items) != 1 || v.Items[0]["uid"] != testUID7 {
		t.Fatalf("presences uids 过滤应仅 1 条: %+v err=%v", v.Items, err)
	}
}

// B1 工具 OBO scope 防线二：doc_read 缺 doc:file:view → -32002 不触域
func TestB1OboMissingScopeDenied(t *testing.T) {
	f := newFixture(t)
	obo := f.mint(t, testUID9, true, "kb:query:use") // 无 doc:file:view
	body := `{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"doc_read","arguments":{"doc_id":3},"_meta":{"bbcObo":"` + obo + `"}}}`
	rec := post(t, f.gw, body, "")
	if c := errCode(t, decode(t, rec)); c != codeScopeDenied {
		t.Fatalf("OBO 缺 scope 应 -32002，得到 %v", c)
	}
	if len(f.docReads) != 0 {
		t.Fatal("scope 拒绝不得触达域服务")
	}
}

// ── B2 写批（2026-11-23）：doc_write + im_send 扩 file ──

// doc_write：happy 透传 + 校验 + OBO scope
func TestCallDocWrite(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"doc_write","arguments":{"space_id":1,"title":"部署手册","content":"# 一\n步骤…","format":"markdown"}}}`, tok)
	res := decode(t, rec)["result"].(map[string]any)
	if res["isError"] == true {
		t.Fatalf("doc_write 应成功: %v", res)
	}
	if len(f.docWrites) != 1 || f.docWrites[0]["space_id"] != int64(1) ||
		f.docWrites[0]["format"] != "markdown" || f.docWrites[0]["node_id"] != int64(0) {
		t.Fatalf("DocWrite 参数: %+v", f.docWrites)
	}
	// 缺 title → -32602；format 非法 → -32602
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"doc_write","arguments":{"space_id":1,"content":"x"}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 title 应 -32602: %v", c)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"doc_write","arguments":{"space_id":1,"title":"t","content":"x","format":"html"}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("format 非法应 -32602: %v", c)
	}
	// OBO 缺 doc:file:edit → -32002 不触域
	f2 := newFixture(t)
	obo := f2.mint(t, testUID9, true, "doc:file:view") // 无 edit
	body := `{"jsonrpc":"2.0","id":24,"method":"tools/call","params":{"name":"doc_write","arguments":{"space_id":1,"title":"t","content":"x"},"_meta":{"bbcObo":"` + obo + `"}}}`
	rec = post(t, f2.gw, body, "")
	if c := errCode(t, decode(t, rec)); c != codeScopeDenied {
		t.Fatalf("OBO 缺 scope 应 -32002，得到 %v", c)
	}
	if len(f2.docWrites) != 0 {
		t.Fatal("scope 拒绝不得触达域服务")
	}
}

// im_send 扩 file：body={file_id,name}；缺 file_id → -32602；name 缺省 "file"
func TestCallImSendFile(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":25,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"file","file_id":91,"name":"报告.pdf"}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("im_send file 应成功: %v", res)
	}
	if len(f.imSends) != 1 {
		t.Fatalf("imSends: %+v", f.imSends)
	}
	var b struct {
		FileID int64  `json:"file_id"`
		Name   string `json:"name"`
	}
	body := f.imSends[0]["body"].(string) // fixture 以字符串记录 body
	if err := json.Unmarshal([]byte(body), &b); err != nil || b.FileID != 91 || b.Name != "报告.pdf" {
		t.Fatalf("file body 应含 file_id/name: %s err=%v", body, err)
	}
	if f.imSends[0]["msg_type"] != "file" {
		t.Fatalf("msg_type 应透传 file: %+v", f.imSends[0])
	}
	// name 缺省
	post(t, f.gw, `{"jsonrpc":"2.0","id":26,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"file","file_id":91}}}`, tok)
	body2 := f.imSends[1]["body"].(string)
	if err := json.Unmarshal([]byte(body2), &b); err != nil || b.Name != "file" {
		t.Fatalf("name 缺省应 file: %s err=%v", body2, err)
	}
	// 缺 file_id → -32602
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":27,"method":"tools/call","params":{"name":"im_send","arguments":{"conv_id":5,"msg_type":"file"}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 file_id 应 -32602: %v", c)
	}
}

// ── B4 群管理两件（2026-11-23）：happy + 校验 + OBO scope ──

func TestCallGroupTools(t *testing.T) {
	f := newFixture(t)
	tok := f.mint(t, testUID9, false)
	rec := post(t, f.gw, `{"jsonrpc":"2.0","id":28,"method":"tools/call","params":{"name":"group_create","arguments":{"name":"项目组","member_uids":["12","15"]}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("group_create 应成功: %v", res)
	}
	if len(f.groupCreates) != 1 || f.groupCreates[0]["name"] != "项目组" || len(f.groupCreates[0]["members"].([]string)) != 2 {
		t.Fatalf("GroupCreate 参数: %+v", f.groupCreates)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":29,"method":"tools/call","params":{"name":"group_invite","arguments":{"conv_id":77,"uids":["20"]}}}`, tok)
	if res := decode(t, rec)["result"].(map[string]any); res["isError"] == true {
		t.Fatalf("group_invite 应成功: %v", res)
	}
	if len(f.groupInvites) != 1 || f.groupInvites[0]["conv_id"] != int64(77) {
		t.Fatalf("GroupInvite 参数: %+v", f.groupInvites)
	}
	// 空成员 → -32602；缺 name → -32602
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"group_create","arguments":{"name":"x","member_uids":[]}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("空成员应 -32602: %v", c)
	}
	rec = post(t, f.gw, `{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"group_invite","arguments":{"uids":["1"]}}}`, tok)
	if c := errCode(t, decode(t, rec)); c != codeInvalidParams {
		t.Fatalf("缺 conv_id 应 -32602: %v", c)
	}
	// OBO 缺 im:conv:manage → -32002 不触域
	f2 := newFixture(t)
	obo := f2.mint(t, testUID9, true, "im:message:send")
	body := `{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"group_create","arguments":{"name":"x","member_uids":["1"]},"_meta":{"bbcObo":"` + obo + `"}}}`
	rec = post(t, f2.gw, body, "")
	if c := errCode(t, decode(t, rec)); c != codeScopeDenied {
		t.Fatalf("OBO 缺 scope 应 -32002，得到 %v", c)
	}
	if len(f2.groupCreates) != 0 {
		t.Fatal("scope 拒绝不得触达域服务")
	}
}
