package gateway

import (
	"context"
	"encoding/json"
	"log"
	"net/http"
	"strconv"
	"time"

	"github.com/baobaochat/server/internal/gateway/presence"
	"github.com/baobaochat/server/internal/message/api"
	"github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/eventbus"
	"github.com/baobaochat/server/internal/platform/httpx"
	"github.com/baobaochat/server/internal/platform/ws"
)

// Gateway /ws/connect 接入：鉴权 → 升级 → 注册 hub → 信封路由 → 心跳 → 清理（D02 §6）
type Gateway struct {
	hub  *Hub
	msgs messageapi.MessageService
	// presence 在线状态合成器（连接派生+自报态；D03 §5.3）
	presence  *presence.Tracker
	verify    TokenVerifier
	dedup     *eventbus.Dedup
	heartbeat time.Duration // 读超时=无心跳断开窗口
	// deviceSession 单设备在线闸（nil=不检查；main 经 SetDeviceSessionCheck 装配）
	deviceSession DeviceSessionCheck
}

// UserPusher hub 直推适配（信封构造在 gateway 内；mail.new 等瞬态推送用，
// 不经 eventbus）。旧名 RtcPusher 随 rtc 域 2026-11 瘦身移除更名。
type UserPusher struct{ Hub *Hub }

// PushUsers 按用户扇出推送（多端 did 过滤在客户端做）
func (p UserPusher) PushUsers(userIDs []string, typ string, payload any) int {
	return p.Hub.PushToUsers(userIDs, NewPush(typ, payload))
}

// TokenVerifier 与 httpx 一致的令牌校验函数
type TokenVerifier func(ctx context.Context, token string) (*authjwt.Claims, error)

// DeviceSessionCheck 单设备在线闸（产品拍板：一个账号同一时间只有一台设备在线）。
// 验签通过后再问一次「该 (uid, did) 是否仍有活跃会话」——被踢设备的 access token 在 TTL 内
// 仍验签通过，不拦它会立刻重连成功。ok=false 或 err 均拒绝（fail-closed，与 wsVerify 的
// 用户态校验同口径）；未装配时跳过（最小装配/既有测试零变化）
type DeviceSessionCheck func(ctx context.Context, userID, did string) (bool, error)

// New 装配并订阅 msg.created → hub 扇出 msg.new（04 篇 §4.1 ⑦）
func New(hub *Hub, bus eventbus.Bus, msgs messageapi.MessageService, verify TokenVerifier, heartbeat time.Duration) *Gateway {
	if heartbeat <= 0 {
		heartbeat = 90 * time.Second
	}
	g := &Gateway{hub: hub, msgs: msgs, verify: verify, dedup: eventbus.NewDedup(4096), heartbeat: heartbeat,
		presence: presence.NewTracker()}

	// 推送扇出：进程内订阅（多实例部署换 Redis/NATS，D02 §11-1）
	bus.Subscribe(eventbus.TopicMsgCreated, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error { // 幂等消费：重复投递去重
			e, ok := evt.Payload.(messageapi.MsgCreatedEvent)
			if !ok {
				log.Printf("[gateway] msg.created payload 类型异常: %T", evt.Payload)
				return nil
			}
			// 推送载荷走 snake（客户端 mapMsgNew 契约，D03 §5.3）
			g.hub.PushToUsers(e.MemberIDs, NewPush("msg.new", e.Message.ToMsgNew()))
			return nil
		})
	})
	// 已读回执：推给除阅读者外的成员（04 篇 §4.2）
	bus.Subscribe(eventbus.TopicMsgReadUpdated, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error {
			e, ok := evt.Payload.(messageapi.MsgReadEvent)
			if !ok {
				log.Printf("[gateway] msg.read.updated payload 类型异常: %T", evt.Payload)
				return nil
			}
			g.hub.PushToUsers(e.OtherMemberIDs, NewPush("msg.receipt", messageapi.MsgReceiptPayload{
				ConvID:  strconv.FormatInt(e.ConvID, 10),
				UserID:  e.UserID,
				ReadSeq: e.ReadSeq,
			}))
			return nil
		})
	})
	// 撤回：全端 msg.recall（占位渲染，seq 不断裂，D03 §5.3）
	bus.Subscribe(eventbus.TopicMsgRecalled, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error {
			e, ok := evt.Payload.(messageapi.MsgRecalledEvent)
			if !ok {
				log.Printf("[gateway] msg.recalled payload 类型异常: %T", evt.Payload)
				return nil
			}
			g.hub.PushToUsers(e.MemberIDs, NewPush("msg.recall", messageapi.MsgRecallPayload{
				MsgID: strconv.FormatInt(e.Message.ID, 10), ConvID: strconv.FormatInt(e.Message.ConvID, 10),
				Seq: e.Message.Seq, OperatorID: e.OperatorID, TS: e.Message.TS,
			}))
			return nil
		})
	})
	// 编辑：全端 msg.updated 原地更新（D03 INT-IM-02）
	bus.Subscribe(eventbus.TopicMsgEdited, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error {
			e, ok := evt.Payload.(messageapi.MsgEditedEvent)
			if !ok {
				log.Printf("[gateway] msg.edited payload 类型异常: %T", evt.Payload)
				return nil
			}
			g.hub.PushToUsers(e.MemberIDs, NewPush("msg.updated", messageapi.MsgUpdatedPayload{
				MsgID: strconv.FormatInt(e.Message.ID, 10), ConvID: strconv.FormatInt(e.Message.ConvID, 10),
				Seq: e.Message.Seq, Body: e.Message.Body, EditedAt: e.Message.EditedAt,
				EditVersion: e.Message.EditVersion,
			}))
			return nil
		})
	})
	// 表情回应：全端 msg.reaction.new 全量快照（端侧幂等合并，D03 INT-IM-23）
	bus.Subscribe(eventbus.TopicMsgReaction, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error {
			e, ok := evt.Payload.(messageapi.MsgReactionEvent)
			if !ok {
				log.Printf("[gateway] msg.reaction payload 类型异常: %T", evt.Payload)
				return nil
			}
			g.hub.PushToUsers(e.MemberIDs, NewPush("msg.reaction.new", messageapi.MsgReactionNewPayload{
				MsgID: strconv.FormatInt(e.MsgID, 10), ConvID: strconv.FormatInt(e.ConvID, 10),
				Seq: e.Seq, Reactions: e.Reactions,
			}))
			return nil
		})
	})
	// 正在输入：瞬时事件，只推其他成员（不落库不重试，D03 INT-IM-11）
	bus.Subscribe(eventbus.TopicMsgTyping, func(ctx context.Context, evt eventbus.Event) error {
		e, ok := evt.Payload.(messageapi.TypingEvent)
		if !ok {
			log.Printf("[gateway] msg.typing payload 类型异常: %T", evt.Payload)
			return nil
		}
		g.hub.PushToUsers(e.OtherMemberIDs, NewPush("msg.typing", messageapi.TypingPushPayload{
			ConvID: strconv.FormatInt(e.ConvID, 10), UserID: e.UserID,
		}))
		return nil // 瞬时事件不入 dedup（无副作用，重复推送由客户端 TTL 合并）
	})
	// 通知中心（D03 §3.9 PIM-09）：通知生成器 → 推 notification.new 给目标 user
	//（payload {id,kind,conv_id,title,digest,count,ts}；客户端红点/列表失效后经 REST 回读真值）
	bus.Subscribe(eventbus.TopicNotification, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error {
			e, ok := evt.Payload.(messageapi.NotificationEvent)
			if !ok {
				log.Printf("[gateway] notification.new payload 类型异常: %T", evt.Payload)
				return nil
			}
			g.hub.PushToUsers([]string{e.UserID}, NewPush("notification.new", e.Push))
			return nil
		})
	})
	// Agent 任务终态（14 篇 §3.3，OQ-C32）：宿主上报 notify 域 → 跨端推
	// agent.task.completed 给该 user 全部在线设备（本机已由 Tauri 本地通知触达，
	// payload 带 origin_did 端侧自滤防双响；同 run 终态唯一，端侧按 run_id 幂等去重）
	bus.Subscribe(eventbus.TopicAgentTaskDone, func(ctx context.Context, evt eventbus.Event) error {
		return g.dedup.Once(evt.ID, func() error {
			e, ok := evt.Payload.(messageapi.AgentTaskEvent)
			if !ok {
				log.Printf("[gateway] agent.task.completed payload 类型异常: %T", evt.Payload)
				return nil
			}
			g.hub.PushToUsers([]string{e.UserID}, NewPush("agent.task.completed", e.Task))
			return nil
		})
	})
	// 会话事件（topic=conv.updated）：按 payload 类型分发——
	//   · ConvStateEvent：kind=state（置顶/免打扰/草稿），仅推本人多端（D03 §10-1）
	//   · ConvUpdatedEvent：kind=meta/member/setting/status/announcement，快照+members_delta
	//     推全成员（D03 §5.3；被移出/退群者经快照名单收到推送以强制退出会话视图）
	bus.Subscribe(eventbus.TopicConvUpdated, func(ctx context.Context, evt eventbus.Event) error {
		switch e := evt.Payload.(type) {
		case messageapi.ConvStateEvent:
			return g.dedup.Once(evt.ID, func() error {
				g.hub.PushToUsers([]string{e.UserID}, NewPush("conv.updated", map[string]any{
					"conv_id": strconv.FormatInt(e.ConvID, 10),
					"kind":    "state",
					"state":   e.State,
					"applied": e.Applied,
				}))
				return nil
			})
		case messageapi.ConvUpdatedEvent:
			return g.dedup.Once(evt.ID, func() error {
				push := messageapi.ConvUpdatedPushPayload{
					ConvID:     strconv.FormatInt(e.ConvID, 10),
					Kind:       e.Kind,
					OperatorID: e.OperatorID,
					Conv: messageapi.ConvSnapshotDTO{
						ID: strconv.FormatInt(e.ConvID, 10), Type: e.Type, Name: e.Name,
						OwnerID: e.OwnerID, LatestSeq: e.LatestSeq,
						MemberCount: e.MemberCount, Status: e.Status, GroupSetting: e.Setting,
					},
				}
				for _, d := range e.MembersDelta {
					push.MembersDelta = append(push.MembersDelta, messageapi.MemberDeltaDTO{
						UID: d.UID, Role: d.Role, Status: d.Status,
						MuteUntil: d.MuteUntil,
					})
				}
				g.hub.PushToUsers(e.MemberIDs, NewPush("conv.updated", push))
				return nil
			})
		default:
			log.Printf("[gateway] conv.updated payload 类型异常: %T", evt.Payload)
			return nil
		}
	})
	return g
}

// ServeWS /ws/connect?token=<access>&did=<deviceId>&v=1（14 篇 §2.1）
func (g *Gateway) ServeWS(w http.ResponseWriter, r *http.Request) {
	token := r.URL.Query().Get("token")
	did := r.URL.Query().Get("did")
	claims, err := g.verify(r.Context(), token)
	if err != nil {
		// 升级前以 HTTP 拒绝；升级后失效走 WS close 4001（14 篇 §2.1）
		rejectAuth(w, r, err)
		return
	}
	// sub 即用户 uuid 字符串（2026-11-30 改型：int64 ParseInt 退役，直通使用）
	uid := claims.Subject
	// 单设备在线：验签通过还要有活跃设备会话——被其它设备登录踢下线的设备，access token
	// 在 TTL 内仍有效，这里不拦会立刻重连成功（refresh 已吊销，静默刷新失败才登出）
	if g.deviceSession != nil {
		if ok, err := g.deviceSession(r.Context(), uid, did); err != nil || !ok {
			if err != nil {
				log.Printf("[gateway] 设备会话校验失败 uid=%s did=%s: %v", uid, did, err)
			}
			httpx.Fail(w, r, errx.New(errx.CodeAuthTokenRevoked, "账号已在其它设备登录，请重新登录"))
			return
		}
	}

	conn, err := ws.Upgrade(w, r)
	if err != nil {
		log.Printf("[gateway] upgrade 失败: %v", err)
		return
	}
	client := NewClient(uid, did)
	g.hub.Register(client)
	// 在线转变：offline→online 广播 presence.changed（D03 §5.3）
	if g.presence.ConnUp(uid) {
		g.broadcastPresence(uid)
	}
	defer func() {
		g.hub.Unregister(client)
		if g.presence.ConnDown(uid) {
			g.broadcastPresence(uid)
		}
		client.Close()
		_ = conn.Close()
	}()

	// 写盘循环：唯一写者，帧不交错
	go func() {
		for {
			select {
			case b := <-client.Outbox():
				if err := conn.WriteText(b); err != nil {
					client.Close()
					return
				}
			case <-client.Closed():
				// 关闭前排空已入队的帧：两个 case 同时就绪时 select 随机选，「先推再关」
				//（KickUserExcept 的 force.logout）不排空会有一半概率丢推送
				for {
					select {
					case b := <-client.Outbox():
						if err := conn.WriteText(b); err != nil {
							return // 对端已断，conn 由 ServeWS defer 关闭
						}
					default:
						_ = conn.WriteClose(ws.CloseNormal, "bye")
						_ = conn.Close()
						return
					}
				}
			}
		}
	}()

	// 读循环：帧级 ping 自动回 pong；文本帧走信封路由
	for {
		_ = conn.SetReadDeadline(time.Now().Add(g.heartbeat)) // 无心跳判定半开
		f, err := conn.ReadFrame()
		if err != nil {
			return
		}
		switch f.Opcode {
		case ws.OpPing:
			_ = conn.WritePong(f.Payload)
		case ws.OpClose:
			_ = conn.WriteClose(ws.CloseNormal, "")
			return
		case ws.OpText:
			env, err := Decode(f.Payload)
			if err != nil {
				log.Printf("[gateway] 非法信封: %v", err)
				_ = conn.WriteClose(ws.CloseProtocolErr, "bad envelope")
				return
			}
			if reply := g.handleEnvelope(r.Context(), uid, env); reply != nil {
				if err := client.Send(reply); err != nil {
					return
				}
			}
		default:
			// 二进制/分片不进信封通道（14 篇 §2.2）
			_ = conn.WriteClose(ws.CloseProtocolErr, "text frames only")
			return
		}
	}
}

// handleEnvelope 信封路由（纯函数化便于单测）：请求→成对 ack
func (g *Gateway) handleEnvelope(ctx context.Context, uid string, env *Envelope) *Envelope {
	switch env.Type {
	case "ping":
		// 应用层心跳（14 篇 §2.1：30s 一次）
		return NewAck(env, 0, nil)

	case "pres.set":
		var p struct {
			Status  string `json:"status"`
			ClearAt int64  `json:"clear_at,omitempty"`
		}
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		g.presence.Set(uid, p.Status)
		g.broadcastPresence(uid)
		return NewAck(env, 0, map[string]any{})

	case "msg.send":
		var p messageapi.SendPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		res, err := g.msgs.Send(ctx, uid, p)
		if err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, res)

	case "msg.read":
		var p messageapi.ReadPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		res, err := g.msgs.MarkRead(ctx, uid, p)
		if err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, res)

	case "msg.typing":
		var p messageapi.TypingPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.Typing(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "msg.reaction.set":
		var p messageapi.ReactionSetPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if _, err := g.msgs.ReactionSet(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		// 全量快照经 msg.reaction.new 推送（含本人端），ack 载荷为空（D03 §5.2）
		return NewAck(env, 0, map[string]any{})

	// ── 群管理 conv.*（D03 §5.2；ack：conv.create→{conv}，conv.apply→{apply_id}，其余→{}）──

	case "conv.create":
		var p messageapi.ConvCreatePayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		res, err := g.msgs.CreateConversation(ctx, uid, p)
		if err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, res)

	case "conv.quit":
		var p messageapi.ConvIDPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		convID, err := parseConvIDPayload(p)
		if err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.QuitConversation(ctx, uid, convID); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "conv.member.add":
		var p messageapi.MemberAddPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.AddMembers(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "conv.member.remove":
		var p messageapi.MemberRemovePayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.RemoveMember(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "conv.member.role":
		var p messageapi.MemberRolePayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.SetMemberRole(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "conv.setting":
		var p messageapi.ConvSettingPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.UpdateConvSetting(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "conv.dissolve":
		var p messageapi.ConvIDPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		convID, err := parseConvIDPayload(p)
		if err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.DissolveConversation(ctx, uid, convID); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	case "conv.apply":
		var p messageapi.ApplyPayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		res, err := g.msgs.ApplyJoin(ctx, uid, p)
		if err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, res)

	case "conv.apply.handle":
		var p messageapi.ApplyHandlePayload
		if err := unmarshalPayload(env, &p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		if err := g.msgs.HandleApply(ctx, uid, p); err != nil {
			e := errx.From(err)
			return NewAck(env, int(e.Code), errBody(e.Msg))
		}
		return NewAck(env, 0, map[string]any{})

	default:
		// 未知 type：ack 9001（前向兼容由客户端忽略未注册推送承担，14 篇 §8）
		return NewAck(env, int(errx.CodeBadRequest), errBody("未知事件类型: "+env.Type))
	}
}

// parseConvIDPayload conv.quit / conv.dissolve 的 conv_id 解析（字符串透出契约）
func parseConvIDPayload(p messageapi.ConvIDPayload) (int64, error) {
	return strconv.ParseInt(string(p.ConvID), 10, 64)
}

func unmarshalPayload(env *Envelope, v any) error {
	if len(env.Payload) == 0 {
		return errx.New(errx.CodeBadRequest, "payload 必填")
	}
	return json.Unmarshal(env.Payload, v)
}

func errBody(msg string) map[string]string {
	return map[string]string{"message": msg}
}

// rejectAuth WS 鉴权失败的 HTTP 侧响应（1003/1004 映射与 httpx.Auth 一致）
func rejectAuth(w http.ResponseWriter, r *http.Request, err error) {
	code := errx.CodeAuthTokenRevoked
	if err == authjwt.ErrExpired {
		code = errx.CodeAuthTokenExpired
	}
	httpx.Fail(w, r, errx.New(code, "ws auth failed"))
}

// broadcastPresence presence.changed 广播（在线用户全体；v0.1 单租户口径，登记于 presence 包注释）
func (g *Gateway) broadcastPresence(uid string) {
	env := NewPush("presence.changed", map[string]any{
		"uid":            uid,
		"status":         g.presence.Get(uid),
		"last_active_ts": time.Now().UnixMilli(),
	})
	g.hub.PushToUsers(g.presence.OnlineUIDs(), env)
}

// PresenceTracker 暴露给 REST/sync 装配（snapshot 用）
func (g *Gateway) PresenceTracker() *presence.Tracker { return g.presence }

// SetDeviceSessionCheck 装配单设备在线闸（main 注入 auth 仓查询；nil=不检查）
func (g *Gateway) SetDeviceSessionCheck(fn DeviceSessionCheck) { g.deviceSession = fn }
