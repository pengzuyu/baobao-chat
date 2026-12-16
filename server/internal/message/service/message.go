// Package messageservice 消息域业务逻辑。
// 核心链路（04 篇 §4.1 发送时序）：成员/状态校验 → 内容策略 → seq 分配 → 落库 →
// 冗余更新 → 发布 msg.created（gateway 订阅扇出 msg.new）。
package messageservice

import (
	"context"
	"encoding/json"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	messageapi "github.com/baobaochat/server/internal/message/api"
	messagerepo "github.com/baobaochat/server/internal/message/repo"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/eventbus"
)

// Options 策略参数（租户策略热更接入点：admin_policy → policy.updated，D02 §8）
type Options struct {
	// NotifyPrefs 用户通知偏好仓储（0030/D12；nil=设置页读写 9004）
	NotifyPrefs messagerepo.NotifyPrefRepo

	MaxTextRunes   int                    // text 上限（默认 5000，04 篇 §1.2）
	MaxDraftRunes  int                    // 草稿上限（默认 2000，3020）
	SensitiveWords []string               // 敏感词（阶段二：租户词库缓存 + 变更热更，04 篇 §7.3）
	EditWindow     time.Duration          // 编辑窗口（默认 5min，D03 INT-IM-02）
	RecallWindow   time.Duration          // 撤回窗口（默认 24h，D03 INT-IM-03）
	MaxMentions    int                    // 单条 @ 上限（默认 50）
	Now            func() time.Time       // 时钟注入（测试用）
	NameOf         func(id string) string // 发送人名称解析（main 注入 org 域；缺省回落 uid 字符串）

	// SensitiveWordSource 敏感词动态源（D10 管理域词库热更）：非 nil 时优先于
	// SensitiveWords 静态切片——admin 策略页增删词即时生效（3005 拦截），无需重启；
	// 阶段一单租户（闭包内固定 tenant），多租户随阶段二 policy.updated 事件化改造。
	SensitiveWordSource func() []string

	// ── 群管理（04 篇 §1.1 基线 / §4.5）──
	MaxGroupMembers     int           // 普通群上限（默认 500；3010）
	MaxBroadcastMembers int           // 广播群上限（默认 5000；3010）
	MaxMuteDuration     time.Duration // 单人禁言单次上限（默认 30 天，04 篇 §4.5.3）
	MaxGroupName        int           // 群名上限（默认 50，D03 §5.2）
	MaxAnnouncement     int           // 公告上限（默认 2000，D03 §5.2）
	MaxApplyReason      int           // 申请理由上限（默认 200，D03 §5.2）
	ApplyTTL            time.Duration // 申请待审时长（默认 7 天→status=4，D03 §3.6）

	// ── 搜索与收藏（D03 §3.7 PIM-07 / §3.8 PIM-08）──
	MaxFavorites         int // 收藏上限/人（默认 1000，超限 3022，04 篇 §9-2）
	MaxSearchKeywordRuns int // 搜索词上限（默认 64 字，API-IM-12）

	// ── 通知中心（D03 §3.9 PIM-09）──
	NotifyMergeWindow time.Duration // 同 (user,kind,conv) 聚合窗口（默认 10s，"×N"合并）

	// ── 文件消息（D06 阶段一）──
	// msg.send type=file/image 时校验 body.file_id：存在(4005)/未删(4013)/
	// sender 为 owner 或 source=message(2003)。main 注入 file 域闭包（D02 §4 跨域不引包）；
	// nil=未装配文件域时跳过校验（text-only 部署可裁剪）
	FileCheck func(ctx context.Context, senderID string, fileID int64) error
	// 发送成功后回填 file.source='message'+conv_id+msg_seq 锚点（尽力而为：失败不影响消息）
	FileMarkSent func(ctx context.Context, fileID int64, convID int64, msgSeq int64) error

	// ── 表情包消息（0022 sticker）──
	// msg.send type=sticker 时校验 body.sticker_id 可见性（个人集 owner=sender /
	// 公共集启用）并核对 file_id 一致；main 注入 sticker 域闭包；nil=跳过（未装配）
	StickerCheck func(ctx context.Context, senderID string, stickerID, fileID int64) error

	// PeerStateCheck 单聊对端用户态（2026-12-19 用户删除功能）：对已注销对端拒发
	// （2008「对方账号已注销」）；main 注 org 域闭包；返回 error 非 nil 即拒；nil=跳过
	PeerStateCheck func(ctx context.Context, peerUID string) error
}

func (o *Options) fillDefaults() {
	if o.MaxTextRunes == 0 {
		o.MaxTextRunes = 5000
	}
	if o.MaxDraftRunes == 0 {
		o.MaxDraftRunes = 2000
	}
	if o.EditWindow == 0 {
		o.EditWindow = 5 * time.Minute
	}
	if o.RecallWindow == 0 {
		o.RecallWindow = 24 * time.Hour
	}
	if o.MaxMentions == 0 {
		o.MaxMentions = 50
	}
	if o.MaxGroupMembers == 0 {
		o.MaxGroupMembers = 500
	}
	if o.MaxBroadcastMembers == 0 {
		o.MaxBroadcastMembers = 5000
	}
	if o.MaxMuteDuration == 0 {
		o.MaxMuteDuration = 30 * 24 * time.Hour
	}
	if o.MaxGroupName == 0 {
		o.MaxGroupName = 50
	}
	if o.MaxAnnouncement == 0 {
		o.MaxAnnouncement = 2000
	}
	if o.MaxApplyReason == 0 {
		o.MaxApplyReason = 200
	}
	if o.ApplyTTL == 0 {
		o.ApplyTTL = 7 * 24 * time.Hour
	}
	if o.MaxFavorites == 0 {
		o.MaxFavorites = 1000
	}
	if o.MaxSearchKeywordRuns == 0 {
		o.MaxSearchKeywordRuns = 64
	}
	if o.NotifyMergeWindow == 0 {
		o.NotifyMergeWindow = 10 * time.Second
	}
	if o.Now == nil {
		o.Now = time.Now
	}
}

// Service 实现 messageapi.MessageService
type Service struct {
	repo messagerepo.Repo
	bus  eventbus.Bus
	opts Options

	// notifyDedup 通知生成的事件幂等去重（至少一次投递下防重复落行，D03 PIM-09）
	notifyDedup *eventbus.Dedup

	// convLocks 会话级发送锁：alloc+insert 原子化，保证 msgs 按 seq 有序落库
	// （生产环境由 Redis 单点分配保证，等价不变量：会话内 seq 全序——04 篇 §7.2）
	convLocks sync.Map // convID → *sync.Mutex
}

// New 构造
func New(opts Options, r messagerepo.Repo, bus eventbus.Bus) *Service {
	opts.fillDefaults()
	// PG 持久化：启动时把内存 ID 计数器对齐到库内 max(id)，防重启后 ID 回卷复用
	//（内存仓无历史可查自然跳过；雪花 ID 接入后本段移除，13 篇 §1）
	if m, ok := r.(interface {
		MaxMessageID(ctx context.Context) (int64, error)
	}); ok {
		if maxID, err := m.MaxMessageID(context.Background()); err == nil {
			for {
				cur := msgIDSeq.Load()
				if maxID <= cur || msgIDSeq.CompareAndSwap(cur, maxID) {
					break
				}
			}
		}
	}
	s := &Service{
		repo: r, bus: bus, opts: opts,
		notifyDedup: eventbus.NewDedup(notifyDedupCap),
	}
	// 通知中心事件源接线①（D03 §3.9 PIM-09）：msg.created → @我/回复我；
	// ②③（conv.apply / 公告）走 service 内直调（取舍见 notify.go 包注释）
	if bus != nil {
		s.subscribeNotification(bus)
	}
	return s
}

var _ messageapi.MessageService = (*Service)(nil)

// textBody text 消息 body 约定 {"text": "..."}（校验长度/敏感词用）
type textBody struct {
	Text string `json:"text"`
	// 混排内容段（2026-11-30 segs）：文字/内联小图/文件卡按序混排为一条 text 消息。
	// 服务端只取各段的 file_id 做归属校验与 conv_id 回填（与独立 file/image 消息同一
	// 权限闭环——否则转发到其他会话后，目标会话成员对附件无下载权）；段内容原文透传
	Segs []segBody `json:"segs"`
}

// segBody 混排内容段（只解析 t 与 file_id；s/name 等不参与校验）
type segBody struct {
	T      string `json:"t"`
	FileID flexID `json:"file_id"`
}

// flexID file_id 兼容型：客户端传字符串（ID 口径），旧端/测试可能传数字——两者都收
type flexID int64

func (f *flexID) UnmarshalJSON(b []byte) error {
	s := strings.TrimSpace(string(b))
	if len(s) >= 2 && s[0] == '"' {
		var str string
		if err := json.Unmarshal(b, &str); err != nil {
			return err
		}
		n, err := strconv.ParseInt(str, 10, 64)
		if err != nil {
			return err
		}
		*f = flexID(n)
		return nil
	}
	var n int64
	if err := json.Unmarshal(b, &n); err != nil {
		return err
	}
	*f = flexID(n)
	return nil
}

// fileBody file/image 消息 body 约定 {"file_id": "...", name/size/ext/width/height 透传}
// （D06 阶段一：校验仅用 file_id，其余字段服务端不重校验、msg.new 原样透传）
type fileBody struct {
	FileID flexID `json:"file_id"`
}

// voiceBody audio_clip 消息体（file_id + duration_ms ≤60s，04 篇 §1.2）
type voiceBody struct {
	FileID     flexID `json:"file_id"`
	DurationMs int64  `json:"duration_ms"`
}

// voiceMaxMs 语音条时长上限（60s；客户端同规则 60s 自动停）
const voiceMaxMs = 60_000

// stickerBody 表情包消息体（0022：sticker_id 可见性 + file_id 归属双校验）
type stickerBody struct {
	StickerID flexID `json:"sticker_id"`
	FileID    flexID `json:"file_id"`
}

// captionBody image 随图说明（04 §1.2 第 5 类；≤500 字）
type captionBody struct {
	Caption string `json:"caption"`
}

// videoMaxMs 视频时长上限（10 分钟；客户端元数据采集，缺省不查）
const videoMaxMs = 600_000

func (s *Service) convLock(convID int64) *sync.Mutex {
	v, _ := s.convLocks.LoadOrStore(convID, &sync.Mutex{})
	return v.(*sync.Mutex)
}

// nameOf uid → 展示名（NameOf 未注入时回落字符串 uid）
func (s *Service) nameOf(id string) string {
	if s.opts.NameOf != nil {
		if n := s.opts.NameOf(id); n != "" {
			return n
		}
	}
	return id
}

// parseConvID 客户端 conv_id 为字符串（id 泛型 string），入口统一解析
func parseConvID(s messageapi.ConvID) (int64, error) {
	id, err := strconv.ParseInt(string(s), 10, 64)
	if err != nil || id <= 0 {
		return 0, errx.New(errx.CodeBadRequest, "conv_id 非法")
	}
	return id, nil
}

// Send 发送消息（幂等：client_msg_id 命中直接返回原结果，14 篇 §5.3）// convPeerID 单聊对端 uid（恒 2 席；查失败/群聊返回空串——群聊不闸，删除编排已退群）
func (s *Service) convPeerID(ctx context.Context, conv *messagerepo.Conversation, senderID string) string {
	if conv.Type != messageapi.ConvSingle {
		return ""
	}
	ids, err := s.repo.MembersOf(ctx, conv.ID)
	if err != nil {
		return ""
	}
	for _, id := range ids {
		if id != senderID {
			return id
		}
	}
	return ""
}

// Send 发送消息（幂等：client_msg_id 命中直接返回原结果，14 篇 §5.3）
func (s *Service) Send(ctx context.Context, senderID string, p messageapi.SendPayload) (*messageapi.SendResult, error) {
	convID, err := parseConvID(p.ConvID)
	if err != nil {
		return nil, err
	}
	if p.ClientMsgID == "" || p.Type == "" {
		return nil, errx.New(errx.CodeBadRequest, "conv_id/client_msg_id/type 必填")
	}

	// ① 幂等前置：同 client_msg_id 已落库 → 返回原 seq（重试安全）
	if m, _ := s.repo.FindByClientMsgID(ctx, convID, p.ClientMsgID); m != nil {
		return &messageapi.SendResult{MsgID: m.ID, Seq: m.Seq, TS: m.TS, Duplicate: true}, nil
	}

	// ② 会话与成员校验（3001/3002/3019）
	conv, err := s.repo.GetConversation(ctx, convID)
	if err != nil {
		return nil, errx.New(errx.CodeIMConvNotFound, "会话不存在")
	}
	if conv.Status != messageapi.ConvActive {
		return nil, errx.New(errx.CodeIMConvDissolved, "会话已解散")
	}
	member, _ := s.repo.MemberOf(ctx, convID, senderID)
	if member == nil || member.Status != 1 {
		return nil, errx.New(errx.CodeIMNotInConversation, "不在会话中")
	}
	// 广播群只读：仅 publisher 可发（04 篇 §4.5.4）
	if conv.Type == messageapi.ConvBroadcast && member.Role != messageapi.MemberPublisher {
		return nil, errx.New(errx.CodeIMBroadcastReadOnly, "广播群仅 publisher 可发言")
	}
	// 单聊对端已注销 → 拒发（2008；历史消息仍可读）。群聊不在此闸——删除编排已退群
	if conv.Type == messageapi.ConvSingle && s.opts.PeerStateCheck != nil {
		if peer := s.convPeerID(ctx, conv, senderID); peer != "" {
			if err := s.opts.PeerStateCheck(ctx, peer); err != nil {
				return nil, err
			}
		}
	}
	// 禁言（04 篇 §4.5.3）：单人禁言；群聊叠加全员禁言（owner/admin 恒可发言）
	now := s.opts.Now()
	if member.MuteUntil.After(now) {
		return nil, errx.New(errx.CodeIMMuted, "禁言中")
	}
	var groupSetting messagerepo.GroupSetting
	if conv.Type == messageapi.ConvGroup || conv.Type == messageapi.ConvBroadcast {
		groupSetting, _ = s.repo.GetGroupSetting(ctx, convID)
	}
	if conv.Type == messageapi.ConvGroup &&
		groupSetting.MuteAllUntil.After(now) &&
		member.Role != messageapi.MemberOwner && member.Role != messageapi.MemberAdmin {
		return nil, errx.New(errx.CodeIMMuted, "全员禁言中")
	}
	// @全体策略（04 篇 §4.5.4）：1 全员 / 2 仅管理 / 3 禁用；广播群不支持 @
	if conv.Type == messageapi.ConvGroup && hasMentionAll(p.Mentions) {
		denied := groupSetting.MentionAllPolicy == messagerepo.MentionAllPolicyOff ||
			(groupSetting.MentionAllPolicy == messagerepo.MentionAllPolicyAdm &&
				member.Role != messageapi.MemberOwner && member.Role != messageapi.MemberAdmin)
		if denied {
			return nil, errx.New(errx.CodeIMMentionAllDenied, "@全体被群策略禁止")
		}
	}

	// ③ 内容策略（3004/3005）
	// 随消息发送需回填 conv_id 的文件（独立 file 消息 / sticker 封面 / 混排 text 各段）；
	// checkIDs=其中还需归属校验的子集（sticker 封面除外，见 ③b'）
	fileIDs := make([]int64, 0, 2)
	checkIDs := make([]int64, 0, 2)
	if p.Type == "text" {
		var tb textBody
		if len(p.Body) > 0 {
			if err := json.Unmarshal(p.Body, &tb); err != nil {
				return nil, errx.New(errx.CodeBadRequest, "text 消息 body 应为 {\"text\":...}")
			}
		}
		if err := s.validateText(tb.Text); err != nil {
			return nil, err
		}
		// 混排内容段：内联小图/文件卡的 file_id 进同一权限闭环（归属校验 + conv_id 回填）
		for _, sg := range tb.Segs {
			if sg.T == "img" || sg.T == "file" {
				if sg.FileID <= 0 {
					return nil, errx.New(errx.CodeBadRequest, "segs 段 file_id 非法")
				}
				fileIDs = append(fileIDs, int64(sg.FileID))
				checkIDs = append(checkIDs, int64(sg.FileID))
			}
		}
	}
	// ③b 文件消息校验（D06：file/image/audio_clip/video 携 body.file_id → file 域校验存在/owner/未删；
	// audio_clip 另校验 duration_ms ≤60s；video 校验 duration ≤10min（传了才查）；
	// image 可带 caption ≤500 字）
	if p.Type == "file" || p.Type == "image" || p.Type == "audio_clip" || p.Type == "video" {
		var fb fileBody
		if len(p.Body) == 0 {
			return nil, errx.New(errx.CodeBadRequest, "file/image 消息 body 应含 file_id")
		}
		if err := json.Unmarshal(p.Body, &fb); err != nil || fb.FileID <= 0 {
			return nil, errx.New(errx.CodeBadRequest, "file_id 非法")
		}
		fileIDs = append(fileIDs, int64(fb.FileID))
		checkIDs = append(checkIDs, int64(fb.FileID))
		if p.Type == "audio_clip" {
			var vb voiceBody
			if err := json.Unmarshal(p.Body, &vb); err != nil || vb.DurationMs <= 0 || vb.DurationMs > voiceMaxMs {
				return nil, errx.New(errx.CodeBadRequest, "语音时长应在 1s~60s")
			}
		}
		if p.Type == "video" {
			var vb voiceBody // duration 字段形态同语音（复用解析器）
			_ = json.Unmarshal(p.Body, &vb)
			if vb.DurationMs < 0 || vb.DurationMs > videoMaxMs {
				return nil, errx.New(errx.CodeBadRequest, "视频时长应 ≤10 分钟")
			}
		}
		if p.Type == "image" {
			var cb captionBody
			if err := json.Unmarshal(p.Body, &cb); err == nil && len([]rune(cb.Caption)) > 500 {
				return nil, errx.New(errx.CodeBadRequest, "随图说明 ≤500 字")
			}
		}
	}
	// ③c 表情包消息（0022）：body {sticker_id,file_id} → sticker 可见性 + file 归属
	if p.Type == "sticker" {
		var sb stickerBody
		if len(p.Body) == 0 {
			return nil, errx.New(errx.CodeBadRequest, "sticker 消息 body 应含 sticker_id/file_id")
		}
		if err := json.Unmarshal(p.Body, &sb); err != nil || sb.StickerID <= 0 || sb.FileID <= 0 {
			return nil, errx.New(errx.CodeBadRequest, "sticker_id/file_id 非法")
		}
		if s.opts.StickerCheck != nil {
			if err := s.opts.StickerCheck(ctx, senderID, int64(sb.StickerID), int64(sb.FileID)); err != nil {
				return nil, err
			}
		}
		fileIDs = append(fileIDs, int64(sb.FileID)) // sticker 封面：只回填 conv_id（归属已由 StickerCheck 含 file 校验）
	}
	// ③b' 文件归属校验：独立 file/image/audio/video 与混排 segs 附件同一口径（owner 或
	// 已随消息发过 source=message——转发放行口径）。sticker 封面不走此处：其 owner
	// 常为管理员而非发送者，再过 CheckSendable 会误拒
	if s.opts.FileCheck != nil {
		for _, fid := range checkIDs {
			if err := s.opts.FileCheck(ctx, senderID, fid); err != nil {
				return nil, err
			}
		}
	}
	// ③b mentions 上限 + 引用目标校验/快照（D03 §5.2：reply_digest 服务端冗余入 ext）
	if len(p.Mentions) > s.opts.MaxMentions {
		return nil, errx.New(errx.CodeBadRequest, "mentions 超上限")
	}
	var extRaw json.RawMessage
	if p.ReplyToSeq > 0 {
		orig, _ := s.repo.GetMessageBySeq(ctx, convID, p.ReplyToSeq)
		if orig == nil {
			return nil, errx.New(errx.CodeIMInvalidCursor, "reply_to_seq 不存在")
		}
		digest := digestOf(*orig)
		if orig.Status == messageapi.MsgRecalled {
			digest = "原消息已撤回"
		}
		extRaw = mustJSON(messageapi.MsgExt{ReplyDigest: &messageapi.ReplyDigest{
			SenderID: orig.SenderID, SenderName: s.nameOf(orig.SenderID),
			Type: orig.Type, Digest: digest, Seq: orig.Seq,
		}})
	}

	// ④+⑤ seq 分配 + 落库（会话级锁内原子完成；并发同 client_msg_id 由 UK 兜底）
	lock := s.convLock(convID)
	lock.Lock()
	seq, err := s.repo.AllocSeq(ctx, convID)
	if err != nil {
		lock.Unlock()
		return nil, errx.From(err)
	}
	msg := messageapi.Message{
		ConvID: convID, Seq: seq, ClientMsgID: p.ClientMsgID, SenderID: senderID,
		SenderName: s.nameOf(senderID),
		Type:       p.Type, Body: p.Body, Mentions: p.Mentions, ReplyToSeq: p.ReplyToSeq,
		Ext: extRaw, Status: messageapi.MsgNormal, TS: now.UnixMilli(),
	}
	msg.ID = nextMsgID()
	if err := s.repo.InsertMessage(ctx, msg); err != nil {
		lock.Unlock()
		if err == messagerepo.ErrDuplicateClientMsgID {
			// 并发幂等兜底：对手已落库，返回其结果（04 篇 §7.2）
			if m, _ := s.repo.FindByClientMsgID(ctx, convID, p.ClientMsgID); m != nil {
				return &messageapi.SendResult{MsgID: m.ID, Seq: m.Seq, TS: m.TS, Duplicate: true}, nil
			}
		}
		return nil, errx.From(err)
	}
	lock.Unlock()

	// ⑥ 会话冗余（latest_seq/last_msg_ts）
	if err := s.repo.TouchConversation(ctx, convID, seq, msg.TS); err != nil {
		return nil, errx.From(err)
	}
	// ⑥b 发送者已读自身消息（unread=latest-read 不因自己发言自增，D03 §3.1）
	if err := s.repo.SetReadSeq(ctx, convID, senderID, seq); err != nil {
		return nil, errx.From(err)
	}
	// ⑦ 事件（gateway 订阅 → msg.new 扇出；04 篇 §4.1 ⑦/§7.4）
	members, _ := s.repo.MembersOf(ctx, convID)
	_ = s.bus.Publish(ctx, eventbus.TopicMsgCreated, messageapi.MsgCreatedEvent{
		Message: msg, MemberIDs: members,
	})
	// ⑧ 文件消息回填（D06：source='message'+conv_id；尽力而为，失败不影响已落库消息）
	// ⑧ 文件回填（source='message'+conv_id；尽力而为，失败不影响已落库消息）——
	// 独立 file 消息 / sticker 封面 / 混排 segs 各段统一走此处：回填 conv_id 是目标
	// 会话成员获得下载权的依据（转发场景=改写为目标会话）
	if s.opts.FileMarkSent != nil {
		for _, fid := range fileIDs {
			_ = s.opts.FileMarkSent(ctx, fid, convID, msg.Seq)
		}
	}
	return &messageapi.SendResult{MsgID: msg.ID, Seq: msg.Seq, TS: msg.TS}, nil
}

// MarkRead 已读上报。不变量：read_seq 只进不退，取 max（04 篇 §4.2）。
func (s *Service) MarkRead(ctx context.Context, userID string, p messageapi.ReadPayload) (*messageapi.ReadResult, error) {
	convID, err := parseConvID(p.ConvID)
	if err != nil {
		return nil, err
	}
	conv, err := s.repo.GetConversation(ctx, convID)
	if err != nil {
		return nil, errx.New(errx.CodeIMConvNotFound, "会话不存在")
	}
	cur, _ := s.repo.GetReceipt(ctx, convID, userID)
	// 回退上报：no-op，返回当前生效值
	if p.ReadSeq <= cur.ReadSeq {
		return &messageapi.ReadResult{ConvID: string(p.ConvID), UserID: userID, ReadSeq: cur.ReadSeq}, nil
	}
	// 游标越过 latest_seq → 非法（3018）
	if p.ReadSeq > conv.LatestSeq {
		return nil, errx.New(errx.CodeIMInvalidCursor, "read_seq 超过会话最新 seq")
	}
	if err := s.repo.SetReadSeq(ctx, convID, userID, p.ReadSeq); err != nil {
		return nil, errx.From(err)
	}
	// 事件 → gateway 推 msg.receipt 给其他成员（04 篇 §4.2：单聊默认开、群聊租户策略）
	members, _ := s.repo.MembersOf(ctx, convID)
	others := make([]string, 0, len(members))
	for _, m := range members {
		if m != userID {
			others = append(others, m)
		}
	}
	_ = s.bus.Publish(ctx, eventbus.TopicMsgReadUpdated, messageapi.MsgReadEvent{
		ConvID: convID, UserID: userID, ReadSeq: p.ReadSeq, OtherMemberIDs: others,
	})
	return &messageapi.ReadResult{ConvID: string(p.ConvID), UserID: userID, ReadSeq: p.ReadSeq}, nil
}

// ListMessages 历史翻页/补洞（补 SenderName 供渲染）
func (s *Service) ListMessages(ctx context.Context, convID, after, before int64, limit int) ([]messageapi.Message, error) {
	if _, err := s.repo.GetConversation(ctx, convID); err != nil {
		return nil, errx.New(errx.CodeIMConvNotFound, "会话不存在")
	}
	msgs, err := s.repo.ListMessages(ctx, convID, after, before, limit)
	if err != nil {
		return nil, errx.From(err)
	}
	for i := range msgs {
		if msgs[i].SenderName == "" {
			msgs[i].SenderName = s.nameOf(msgs[i].SenderID)
		}
	}
	return msgs, nil
}

// ListMessagesBefore 向前翻页：seq<before 的最新 limit 条（升序返回；before≤0 同 latest）
func (s *Service) ListMessagesBefore(ctx context.Context, convID, before int64, limit int) ([]messageapi.Message, error) {
	if _, err := s.repo.GetConversation(ctx, convID); err != nil {
		return nil, errx.New(errx.CodeIMConvNotFound, "会话不存在")
	}
	msgs, err := s.repo.ListMessagesBefore(ctx, convID, before, limit)
	if err != nil {
		return nil, errx.From(err)
	}
	for i := range msgs {
		if msgs[i].SenderName == "" {
			msgs[i].SenderName = s.nameOf(msgs[i].SenderID)
		}
	}
	return msgs, nil
}

// ListMessagesLatest 最新 N 条（首屏，order=-seq；升序返回供端内直接渲染）
func (s *Service) ListMessagesLatest(ctx context.Context, convID int64, limit int) ([]messageapi.Message, error) {
	if _, err := s.repo.GetConversation(ctx, convID); err != nil {
		return nil, errx.New(errx.CodeIMConvNotFound, "会话不存在")
	}
	msgs, err := s.repo.ListMessagesLatest(ctx, convID, limit)
	if err != nil {
		return nil, errx.From(err)
	}
	for i := range msgs {
		if msgs[i].SenderName == "" {
			msgs[i].SenderName = s.nameOf(msgs[i].SenderID)
		}
	}
	return msgs, nil
}

// ListUserConversations 会话列表（API-IM-02）：我的会话 + 我的态（未读=latest-read，只进不退保证非负）
func (s *Service) ListUserConversations(ctx context.Context, userID string) ([]messageapi.ConversationDTO, error) {
	convs, err := s.repo.ListUserConversations(ctx, userID)
	if err != nil {
		return nil, errx.From(err)
	}
	out := make([]messageapi.ConversationDTO, 0, len(convs))
	for _, c := range convs {
		r, _ := s.repo.GetReceipt(ctx, c.ID, userID)
		st, _ := s.repo.UserConvState(ctx, userID, c.ID)
		unread := c.LatestSeq - r.ReadSeq
		if unread < 0 {
			unread = 0
		}
		name, peerUID := s.singlePeer(ctx, &c, userID)
		dto := messageapi.ConversationDTO{
			ID: strconv.FormatInt(c.ID, 10), Type: c.Type, Name: name, PeerUID: peerUID,
			OwnerID:   c.OwnerID,
			LatestSeq: c.LatestSeq, LastMsgTS: c.LastMsgTS, MemberCount: c.MemberCount,
			Status: c.Status,
			My: messageapi.UserConvStateDTO{
				Pinned: st.Pinned, Mute: st.Mute, Draft: st.Draft,
				ReadSeq: r.ReadSeq, UnreadBadge: unread,
			},
		}
		// 摘要：最后一条消息类型化文案（2026-12-18 口径：草稿不再实时顶掉摘要——
		// 列表实时展示输入框内容被用户否掉；草稿只在该会话未打开时由端内显示）
		if last, err := s.repo.LastMessage(ctx, c.ID); err == nil && last != nil {
			dto.LastMsgDigest = digestOf(*last)
		}
		out = append(out, dto)
	}
	return out, nil
}

// digestOf 摘要规则：text 截断 30 rune，其余类型化占位；已撤回固定文案（D03 §3.1）
func digestOf(m messageapi.Message) string {
	if m.Status == messageapi.MsgRecalled {
		return "撤回了一条消息"
	}
	if m.Type == "text" {
		var tb textBody
		_ = json.Unmarshal(m.Body, &tb)
		return truncateRunes(tb.Text, 30)
	}
	if m.Type == "system" {
		return "[群通知]"
	}
	return "[" + m.Type + "]"
}

// truncateRunes 截断 + 省略号
func truncateRunes(s string, n int) string {
	r := []rune(s)
	if len(r) > n {
		return string(r[:n]) + "…"
	}
	return s
}

// msgIDSeq 消息 ID 自增占位（阶段二换雪花：趋势递增，13 篇 §1）
var msgIDSeq atomic.Int64

func init() { msgIDSeq.Store(100000) }

func nextMsgID() int64 { return msgIDSeq.Add(1) }
