package gateway

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/message/api"
	"github.com/baobaochat/server/internal/message/repo"
	"github.com/baobaochat/server/internal/message/service"
	"github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/eventbus"
	"github.com/baobaochat/server/internal/platform/ws"
)

// 路由集成：内存 message 模块 + 事件总线 + hub，验证
// ping→pong、msg.send→ack{seq}+成员 msg.new 扇出、未知 type→9001、msg.read 生效。
func newTestGateway(t *testing.T) (*Gateway, *Hub, *messagerepo.Memory) {
	t.Helper()
	r := messagerepo.NewMemory()
	bus := eventbus.New()
	svc := messageservice.New(messageservice.Options{}, r, bus)
	hub := NewHub()
	verify := func(ctx context.Context, token string) (*authjwt.Claims, error) {
		return authjwt.NewSigner([]byte("test-secret-0123456789abcdef0123")).Parse(token)
	}
	g := New(hub, bus, svc, verify, 0)
	// 种子：conv1 单聊 alice(10001)/bob(10002)
	ctx := context.Background()
	if _, err := r.CreateConversation(ctx, messagerepo.Conversation{TenantID: 1, Type: messageapi.ConvSingle}); err != nil {
		t.Fatal(err)
	}
	_ = r.AddMember(ctx, messagerepo.Member{ConvID: 1, UserID: "10001", Role: messageapi.MemberMember})
	_ = r.AddMember(ctx, messagerepo.Member{ConvID: 1, UserID: "10002", Role: messageapi.MemberMember})
	return g, hub, r
}

func mustDecode(t *testing.T, raw string) *Envelope {
	t.Helper()
	env, err := Decode([]byte(raw))
	if err != nil {
		t.Fatal(err)
	}
	return env
}

func TestRoutePingPong(t *testing.T) {
	g, _, _ := newTestGateway(t)
	req := mustDecode(t, `{"v":1,"id":"c-1","type":"ping"}`)
	reply := g.handleEnvelope(context.Background(), "10001", req)
	if reply == nil || reply.Type != "pong" || reply.Ack != "c-1" {
		t.Fatalf("pong 不符: %+v", reply)
	}
}

func TestRouteMsgSendFanout(t *testing.T) {
	g, hub, _ := newTestGateway(t)
	ctx := context.Background()
	// conv1: alice(10001)/bob(10002)；bob 两端在线
	bobDev1 := NewClient("10002", "d1")
	bobDev2 := NewClient("10002", "d2")
	alice := NewClient("10001", "d3")
	hub.Register(bobDev1)
	hub.Register(bobDev2)
	hub.Register(alice)

	req := mustDecode(t, `{"v":1,"id":"c-10","type":"msg.send","payload":{"conv_id":1,"client_msg_id":"x-1","type":"text","body":{"text":"hi"}}}`)
	reply := g.handleEnvelope(ctx, "10001", req)
	if reply == nil || reply.Ack != "c-10" || reply.Type != "msg.send.ack" || reply.Code != 0 {
		t.Fatalf("ack 不符: %+v", reply)
	}
	var res messageapi.SendResult
	if err := json.Unmarshal(reply.Payload, &res); err != nil {
		t.Fatalf("ack payload: %v", err)
	}
	if res.Seq != 1 {
		t.Fatalf("首条 seq 应为 1: %+v", res)
	}

	// 全端 msg.new（扇出去重后 alice 1 端 + bob 2 端）
	for i, c := range []*Client{bobDev1, bobDev2, alice} {
		select {
		case b := <-c.Outbox():
			var e Envelope
			if err := json.Unmarshal(b, &e); err != nil || e.Type != "msg.new" {
				t.Fatalf("端 %d 收到异常推送: %s", i, b)
			}
			var m messageapi.MsgNewPayload
			if err := json.Unmarshal(e.Payload, &m); err != nil || m.Seq != 1 || m.ConvID != "1" {
				t.Fatalf("msg.new payload 不符: %s", e.Payload)
			}
		default:
			t.Fatalf("端 %d 未收到 msg.new", i)
		}
	}
}

// 表驱动：路由错误路径（错误码入 ack.code）
func TestRouteErrors(t *testing.T) {
	g, _, _ := newTestGateway(t)
	ctx := context.Background()

	cases := []struct {
		name     string
		raw      string
		wantCode int
	}{
		{"未知类型", `{"v":1,"id":"c-1","type":"unknown.evt"}`, int(errx.CodeBadRequest)},
		{"不在会话", `{"v":1,"id":"c-2","type":"msg.send","payload":{"conv_id":1,"client_msg_id":"e1","type":"text"}}`, int(errx.CodeIMNotInConversation)}, // sender 99999 非成员
		{"会话不存在", `{"v":1,"id":"c-3","type":"msg.send","payload":{"conv_id":77,"client_msg_id":"e2","type":"text"}}`, int(errx.CodeIMConvNotFound)},
		{"payload 必填", `{"v":1,"id":"c-4","type":"msg.send"}`, int(errx.CodeBadRequest)},
		{"非法游标", `{"v":1,"id":"c-5","type":"msg.read","payload":{"conv_id":1,"read_seq":99}}`, int(errx.CodeIMInvalidCursor)},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			req := mustDecode(t, c.raw)
			var uid string = "99999"
			if c.name == "非法游标" {
				// conv1 无成员 99999 → 先补充成员使 read 校验走到游标判断
				uid = "10001"
			}
			reply := g.handleEnvelope(ctx, uid, req)
			if reply == nil || reply.Code != c.wantCode {
				t.Fatalf("code=%v want=%d (reply=%+v)", replyCode(reply), c.wantCode, reply)
			}
		})
	}
}

func replyCode(r *Envelope) any {
	if r == nil {
		return "nil"
	}
	return r.Code
}

func TestRouteMsgRead(t *testing.T) {
	g, _, _ := newTestGateway(t)
	ctx := context.Background()
	// alice 发 3 条
	for i := 1; i <= 3; i++ {
		req := mustDecode(t, `{"v":1,"id":"c-s`+string(rune('0'+i))+`","type":"msg.send","payload":{"conv_id":1,"client_msg_id":"r`+string(rune('0'+i))+`","type":"text","body":{"text":"x"}}}`)
		if reply := g.handleEnvelope(ctx, "10001", req); reply == nil || reply.Code != 0 {
			t.Fatalf("发送失败: %+v", reply)
		}
	}
	// bob 上报已读到 2
	reply := g.handleEnvelope(ctx, "10002", mustDecode(t, `{"v":1,"id":"c-r1","type":"msg.read","payload":{"conv_id":1,"read_seq":2}}`))
	if reply == nil || reply.Code != 0 {
		t.Fatalf("msg.read ack 失败: %+v", reply)
	}
	var res messageapi.ReadResult
	if err := json.Unmarshal(reply.Payload, &res); err != nil || res.ReadSeq != 2 {
		t.Fatalf("read 结果不符: %s", reply.Payload)
	}
	// 回退 → 生效值仍 2
	reply2 := g.handleEnvelope(ctx, "10002", mustDecode(t, `{"v":1,"id":"c-r2","type":"msg.read","payload":{"conv_id":1,"read_seq":1}}`))
	var res2 messageapi.ReadResult
	_ = json.Unmarshal(reply2.Payload, &res2)
	if res2.ReadSeq != 2 {
		t.Fatalf("回退后生效游标应仍为 2: %+v", res2)
	}
}

// conv.* 群管理路由集成（D03 §5.2/§5.3）：conv.create ack{conv}、系统消息 msg.new
// 扇出、conv.updated 按 kind 推送（meta/member/announcement）、conv.quit ack{}。
func TestRouteConvLifecycle(t *testing.T) {
	g, hub, _ := newTestGateway(t)
	ctx := context.Background()
	alice := NewClient("10001", "a")
	bob := NewClient("10002", "b")
	hub.Register(alice)
	hub.Register(bob)

	// 建群（拉 bob）：ack 载荷 {conv}
	reply := g.handleEnvelope(ctx, "10001", mustDecode(t,
		`{"v":1,"id":"c-g1","type":"conv.create","payload":{"type":2,"name":"网关群","member_ids":["10002"]}}`))
	if reply == nil || reply.Code != 0 {
		t.Fatalf("conv.create ack 失败: %+v", reply)
	}
	var created messageapi.ConvDetailDTO
	if err := json.Unmarshal(reply.Payload, &created); err != nil || created.ID == "" {
		t.Fatalf("conv.create ack payload 不符: %s", reply.Payload)
	}
	if created.MyRole != messageapi.MemberOwner || created.MemberCount != 2 {
		t.Fatalf("建群详情不符: %+v", created)
	}

	// bob 端推送：msg.new(group.created system) + conv.updated(kind=meta)
	drain := func(c *Client) []string {
		var kinds []string
		for {
			select {
			case b := <-c.Outbox():
				env := mustDecode(t, string(b))
				if env.Type == "msg.new" {
					var p messageapi.MsgNewPayload
					_ = json.Unmarshal(env.Payload, &p)
					if p.Type == "system" {
						kinds = append(kinds, "system")
					}
				}
				if env.Type == "conv.updated" {
					var p messageapi.ConvUpdatedPushPayload
					_ = json.Unmarshal(env.Payload, &p)
					kinds = append(kinds, p.Kind)
				}
			default:
				return kinds
			}
		}
	}
	bobKinds := drain(bob)
	hasMeta, hasSys := false, false
	for _, k := range bobKinds {
		if k == "meta" {
			hasMeta = true
		}
		if k == "system" {
			hasSys = true
		}
	}
	if !hasMeta || !hasSys {
		t.Fatalf("bob 应收到 group.created 系统消息与 conv.updated(meta): %v", bobKinds)
	}
	if aliceKinds := drain(alice); len(aliceKinds) == 0 {
		t.Fatalf("alice 也应收到建群推送")
	}

	// alice 设公告 → 双端 conv.updated(kind=announcement)
	setting := `{"v":1,"id":"c-s1","type":"conv.setting","payload":{"conv_id":` + created.ID + `,"announcement":"全员注意"}}`
	if r := g.handleEnvelope(ctx, "10001", mustDecode(t, setting)); r == nil || r.Code != 0 {
		t.Fatalf("conv.setting ack 失败: %+v", r)
	}
	found := false
	for _, k := range drain(bob) {
		if k == "announcement" {
			found = true
		}
	}
	if !found {
		t.Fatalf("bob 应收到 conv.updated(announcement)")
	}
	drain(alice)

	// bob 退群 → ack {}；alice 收 conv.updated(kind=member) 且 members_delta 含 status=2
	quit := `{"v":1,"id":"c-q1","type":"conv.quit","payload":{"conv_id":` + created.ID + `}}`
	r := g.handleEnvelope(ctx, "10002", mustDecode(t, quit))
	if r == nil || r.Code != 0 || string(r.Payload) != "{}" {
		t.Fatalf("conv.quit ack 应为 {}: %+v %s", r, r.Payload)
	}
	memberDelta := false
	for _, k := range drain(alice) {
		if k == "member" {
			memberDelta = true
		}
	}
	if !memberDelta {
		t.Fatalf("alice 应收到 conv.updated(member)")
	}
	if quitKinds := drain(bob); len(quitKinds) == 0 { // 退群者经快照名单也收到推送（强制退出会话视图）
		t.Fatalf("退群者 bob 也应收到 conv.updated 推送")
	}

	// 群主退群 → 3016
	r2 := g.handleEnvelope(ctx, "10001", mustDecode(t,
		`{"v":1,"id":"c-q2","type":"conv.quit","payload":{"conv_id":`+created.ID+`}}`))
	if r2 == nil || r2.Code != int(errx.CodeIMOwnerCannotQuit) {
		t.Fatalf("群主退群应 3016: %+v", r2)
	}
}

// ── 单设备在线（产品拍板）：WS 鉴权追加设备会话检查；踢线先推 force.logout 再关 ──

// signTestToken 用 newTestGateway 同一把密钥签一张 access token
func signTestToken(t *testing.T, uid, did string) string {
	t.Helper()
	now := time.Now()
	tok, err := authjwt.NewSigner([]byte("test-secret-0123456789abcdef0123")).Sign(authjwt.Claims{
		Subject: uid, DeviceID: did, JWTID: "j-" + did, IssuedAt: now.Unix(), ExpiresAt: now.Add(time.Hour).Unix(),
	})
	if err != nil {
		t.Fatal(err)
	}
	return tok
}

// 设备会话检查：没有活跃会话（或查库出错）→ 升级前 401 拒绝；未装配 → 不拦
func TestServeWSDeviceSessionGate(t *testing.T) {
	g, hub, _ := newTestGateway(t)
	token := signTestToken(t, "10001", "d1")
	var asked []string
	g.SetDeviceSessionCheck(func(_ context.Context, uid, did string) (bool, error) {
		asked = append(asked, uid+"/"+did)
		return false, nil
	})
	rec := httptest.NewRecorder()
	g.ServeWS(rec, httptest.NewRequest("GET", "/ws/connect?token="+token+"&did=d1&v=1", nil))
	if rec.Code != http.StatusUnauthorized || !strings.Contains(rec.Body.String(), "账号已在其它设备登录，请重新登录") {
		t.Fatalf("无设备会话应 401 且带文案: %d %s", rec.Code, rec.Body.String())
	}
	if len(asked) != 1 || asked[0] != "10001/d1" {
		t.Fatalf("应按 (uid, did) 查一次: %v", asked)
	}
	// 查库出错同样拒绝（fail-closed）
	g.SetDeviceSessionCheck(func(context.Context, string, string) (bool, error) { return false, errors.New("db down") })
	rec2 := httptest.NewRecorder()
	g.ServeWS(rec2, httptest.NewRequest("GET", "/ws/connect?token="+token+"&did=d1&v=1", nil))
	if rec2.Code != http.StatusUnauthorized {
		t.Fatalf("查库失败应拒绝: %d", rec2.Code)
	}
	if hub.OnlineCount() != 0 {
		t.Fatal("被拒连接不得注册进 hub")
	}
	// 未装配 → 跳过检查，走到升级（非 upgrade 请求由 ws.Upgrade 以 400 拒，不是 401）
	g.SetDeviceSessionCheck(nil)
	rec3 := httptest.NewRecorder()
	g.ServeWS(rec3, httptest.NewRequest("GET", "/ws/connect?token="+token+"&did=d1&v=1", nil))
	if rec3.Code == http.StatusUnauthorized || rec3.Code != http.StatusBadRequest {
		t.Fatalf("未装配不应拦: %d %s", rec3.Code, rec3.Body.String())
	}
}

// hijackRecorder 实现 http.Hijacker 的最小 ResponseWriter（net.Pipe 承接，客户端另一端读帧）
type hijackRecorder struct {
	header http.Header
	conn   net.Conn
}

func (h *hijackRecorder) Header() http.Header         { return h.header }
func (h *hijackRecorder) WriteHeader(int)             {}
func (h *hijackRecorder) Write(b []byte) (int, error) { return len(b), nil }

func (h *hijackRecorder) Hijack() (net.Conn, *bufio.ReadWriter, error) {
	return h.conn, bufio.NewReadWriter(bufio.NewReader(h.conn), bufio.NewWriter(h.conn)), nil
}

func wsUpgradeRequest(token, did string) *http.Request {
	r := httptest.NewRequest("GET", "/ws/connect?token="+token+"&did="+did+"&v=1", nil)
	r.Header.Set("Upgrade", "websocket")
	r.Header.Set("Connection", "Upgrade")
	r.Header.Set("Sec-WebSocket-Version", "13")
	r.Header.Set("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
	return r
}

// gatedConn 握手（首次写）放行，之后的写一律等闸：把写循环确定性地卡在写里，
// 踢线的「入队 + 关闭」就落在它回 select 之前——两个 case 同时就绪，不排空队列会随机丢推送
type gatedConn struct {
	net.Conn
	writes  int32
	release chan struct{}
}

func (c *gatedConn) Write(b []byte) (int, error) {
	if atomic.AddInt32(&c.writes, 1) > 1 {
		<-c.release
	}
	return c.Conn.Write(b)
}

// 真实连接上：被踢端先收到 force.logout 文本帧、再收到 close 帧（写循环关闭前排空队列）
func TestServeWSKickedDeviceGetsForceLogoutThenClose(t *testing.T) {
	g, hub, _ := newTestGateway(t)
	clientConn, serverConn := net.Pipe()
	gate := &gatedConn{Conn: serverConn, release: make(chan struct{})}
	done := make(chan struct{})
	go func() {
		g.ServeWS(&hijackRecorder{header: http.Header{}, conn: gate}, wsUpgradeRequest(signTestToken(t, "10001", "d1"), "d1"))
		close(done)
	}()
	raw := make(chan []byte, 1)
	go func() {
		b, _ := io.ReadAll(clientConn) // 读到服务端关闭为止
		raw <- b
	}()
	deadline := time.Now().Add(5 * time.Second)
	for (hub.OnlineCount() != 1 || atomic.LoadInt32(&gate.writes) < 2) && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if hub.OnlineCount() != 1 || atomic.LoadInt32(&gate.writes) < 2 {
		t.Fatalf("连接未注册或写循环未卡在闸上: online=%d writes=%d", hub.OnlineCount(), gate.writes)
	}
	env := NewPush("force.logout", map[string]string{"reason_code": "other_device_login", "reason": "账号已在其它设备登录"})
	if n := hub.KickUserExcept("10001", "d2", env); n != 1 {
		t.Fatalf("应踢 1 条: %d", n)
	}
	close(gate.release) // 写循环写完上线广播后回到 select：force.logout 已入队、closed 已触发
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("ServeWS 未在踢线后退出")
	}
	if hub.OnlineCount() != 0 {
		t.Fatal("踢线后连接应摘除")
	}
	s := string(<-raw)
	i := strings.Index(s, "\r\n\r\n")
	if i < 0 || !strings.Contains(s[:i], "101 Switching Protocols") {
		t.Fatalf("握手未完成: %q", s[:min(len(s), 200)])
	}
	// 帧序：上线广播 presence.changed → force.logout → close（关闭前排空队列，推送不丢）
	br := bufio.NewReader(strings.NewReader(s[i+4:]))
	var seq []string
	for {
		f, err := ws.ReadFrame(br, false)
		if err != nil {
			break
		}
		switch f.Opcode {
		case ws.OpText:
			var e Envelope
			_ = json.Unmarshal(f.Payload, &e)
			seq = append(seq, "text:"+e.Type)
			if e.Type == "force.logout" && !strings.Contains(string(f.Payload), "账号已在其它设备登录") {
				t.Fatalf("force.logout 应带原因文案: %s", f.Payload)
			}
		case ws.OpClose:
			seq = append(seq, "close")
		}
	}
	if strings.Join(seq, ",") != "text:presence.changed,text:force.logout,close" {
		t.Fatalf("被踢端帧序不符: %v", seq)
	}
}
