// bbc-server 模块化单体入口（阶段一）。
// 装配：org/auth/message 模块 + 事件总线 + gateway(hub) + HTTP/WS 监听。
// 文档映射：D02 §1/§2/§6；拆分部署（--enable）与 gRPC 化留待阶段三。
package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"mime"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode"

	// 时区内嵌（~450KB）：镜像不带 tzdata 时 TZ=Asia/Shanghai 仍生效（Dockerfile 注）
	_ "time/tzdata"

	"github.com/baobaochat/server/internal/admin"
	adminapi "github.com/baobaochat/server/internal/admin/api"
	adminrepo "github.com/baobaochat/server/internal/admin/repo"
	adminservice "github.com/baobaochat/server/internal/admin/service"
	agentbackup "github.com/baobaochat/server/internal/agentbackup"
	agentbackupapi "github.com/baobaochat/server/internal/agentbackup/api"
	agentbackuprepo "github.com/baobaochat/server/internal/agentbackup/repo"
	agentbackupservice "github.com/baobaochat/server/internal/agentbackup/service"
	"github.com/baobaochat/server/internal/auth"
	"github.com/baobaochat/server/internal/auth/api"
	"github.com/baobaochat/server/internal/auth/repo"
	"github.com/baobaochat/server/internal/auth/service"
	"github.com/baobaochat/server/internal/eco"
	ecoapi "github.com/baobaochat/server/internal/eco/api"
	ecorepo "github.com/baobaochat/server/internal/eco/repo"
	"github.com/baobaochat/server/internal/file"
	fileapi "github.com/baobaochat/server/internal/file/api"
	filerepo "github.com/baobaochat/server/internal/file/repo"
	fileservice "github.com/baobaochat/server/internal/file/service"
	filestore "github.com/baobaochat/server/internal/file/store"
	"github.com/baobaochat/server/internal/gateway"
	integration "github.com/baobaochat/server/internal/integration"
	integrationapi "github.com/baobaochat/server/internal/integration/api"
	integrationrepo "github.com/baobaochat/server/internal/integration/repo"
	integrationservice "github.com/baobaochat/server/internal/integration/service"
	"github.com/baobaochat/server/internal/kb"
	kbapi "github.com/baobaochat/server/internal/kb/api"
	kbrepo "github.com/baobaochat/server/internal/kb/repo"
	kbservice "github.com/baobaochat/server/internal/kb/service"
	"github.com/baobaochat/server/internal/mail"
	mailapi "github.com/baobaochat/server/internal/mail/api"
	mailrepo "github.com/baobaochat/server/internal/mail/repo"
	mailservice "github.com/baobaochat/server/internal/mail/service"
	"github.com/baobaochat/server/internal/mcpgw"
	"github.com/baobaochat/server/internal/message"
	"github.com/baobaochat/server/internal/message/api"
	"github.com/baobaochat/server/internal/message/repo"
	"github.com/baobaochat/server/internal/message/service"
	"github.com/baobaochat/server/internal/oidc"
	"github.com/baobaochat/server/internal/org"
	orgacl "github.com/baobaochat/server/internal/org/acl"
	"github.com/baobaochat/server/internal/org/api"
	"github.com/baobaochat/server/internal/org/repo"
	orgservice "github.com/baobaochat/server/internal/org/service"
	"github.com/baobaochat/server/internal/platform/agentjwt"
	"github.com/baobaochat/server/internal/platform/authjwt"
	"github.com/baobaochat/server/internal/platform/config"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/eventbus"
	"github.com/baobaochat/server/internal/platform/httpx"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
	"github.com/baobaochat/server/internal/release"
	stickerapi "github.com/baobaochat/server/internal/sticker/api"
	stickerrepo "github.com/baobaochat/server/internal/sticker/repo"
	stickerservice "github.com/baobaochat/server/internal/sticker/service"
	"github.com/baobaochat/server/internal/workday"
	workdayapi "github.com/baobaochat/server/internal/workday/api"
	workdayrepo "github.com/baobaochat/server/internal/workday/repo"
	workdayservice "github.com/baobaochat/server/internal/workday/service"
	"github.com/baobaochat/server/migrations"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

func main() {
	// ── 子命令模式（16 篇部署通道引用）──
	// migrate：helm pre-install Job / upgrade.sh 升级前迁移通道；
	// admin bootstrap：init/01-init.sh 与 helm NOTES 的管理员引导命令；
	// 其余参数（如 compose 预留的 --enable 拆分部署）忽略并正常启动，保持向后兼容。
	if len(os.Args) > 1 {
		switch os.Args[1] {
		case "migrate":
			runMigrate()
			return
		case "admin":
			if len(os.Args) > 2 {
				switch os.Args[2] {
				case "bootstrap":
					runAdminBootstrap(os.Args[3:])
					return
				case "grant":
					runAdminGrant(os.Args[3:])
					return
				}
			}
			log.Fatal("用法: bbc-server admin bootstrap --empno <工号> --admin-password <强密码> [--name <姓名>] | " +
				"bbc-server admin grant --uid <uid> | --empno <工号>")
		default:
			log.Printf("忽略未识别参数 %q（--enable 拆分部署留待阶段三，当前单体全量启动）", os.Args[1])
		}
	}
	cfg := config.Load()
	if len(cfg.JWTSecret) < 32 {
		log.Fatal("BBC_JWT_SECRET 长度需 ≥32 字节")
	}
	if cfg.JWTSecret == config.DevJWTSecret {
		log.Println("⚠ BBC_JWT_SECRET 未设置，使用开发默认密钥（测试可用；生产必改，15 篇）")
	}
	signer := authjwt.NewSigner([]byte(cfg.JWTSecret))
	bus := eventbus.New()

	// ── 存储装配：BBC_DB_DSN 非空 → PostgreSQL（迁移 + 三域 PG 仓）；空 → 内存回退 ──
	var (
		orgRepo     orgrepo.Repo
		msgRepo     messagerepo.Repo
		tokenRepo   authrepo.RefreshTokenRepo
		deviceRepo  authrepo.DeviceRepo
		attemptRepo authrepo.LoginAttemptStore
	)
	var pgPool *pgxpool.Pool
	if cfg.DBDSN != "" {
		pool, err := bbcpg.New(context.Background(), cfg.DBDSN) // AfterConnect 会话级 SET app.tenant=1（RLS 兜底）
		if err != nil {
			log.Fatalf("PG 连接失败: %v", err)
		}
		defer pool.Close()
		pgPool = pool
		if err := bbcpg.Migrate(context.Background(), pool); err != nil {
			log.Fatalf("PG 迁移失败: %v", err)
		}
		orgRepo = orgrepo.NewPostgres(pool)
		msgRepo = messagerepo.NewPostgres(pool)
		tokenRepo = authrepo.NewPostgresTokens(pool)
		deviceRepo = authrepo.NewPostgresDevices(pool)
		attemptRepo = authrepo.NewMemory() // 防爆破计数短时态：保留内存（生产 Redis TTL，03 篇 §2.3）
		log.Printf("存储模式：PostgreSQL（RLS app.tenant=%d 兜底已启用）", bbcpg.DefaultTenantID)
	} else {
		orgRepo = orgrepo.NewMemory()
		msgRepo = messagerepo.NewMemory()
		memAuth := authrepo.NewMemory()
		tokenRepo, deviceRepo, attemptRepo = memAuth, memAuth, memAuth
		log.Println("存储模式：memory（未设置 BBC_DB_DSN）")
	}

	// ── 模块装配（D02 §3：构造注入，禁止全局单例） ──
	// 角色仓储（RBAC 阶段二）前置装配：auth 登录链路的权限聚合（ScopesOf）与
	// admin 守卫共用同一 roleStore——登录/续签 perms、IsAdmin/requirePerm、
	// me/permissions 全部同源（03 篇 §4 有效权限点口径）。
	var roleStore adminrepo.RoleRepo
	if pgPool != nil {
		roleStore = adminrepo.NewPostgresRoles(pgPool)
	} else {
		roleStore = adminrepo.NewMemoryRoles()
	}
	seedBuiltinRoles(roleStore)
	backfillMemberRole(orgRepo, roleStore) // 存量账号补挂普通成员（无角色=无权限点，见函数注释）
	// 平台超级管理员名单（BBC_SUPER_ADMIN_UIDS，uid 逗号分隔）：启动对账 + 登录对账，
	// 有效权限点补 admin 通配（管理员是受保护身份不是角色；2026-12-31 拍板）
	superAdminUids := superAdminConfig{uids: parseSuperAdminUIDS(envOr("BBC_SUPER_ADMIN_UIDS", ""))}
	// 超管配置启动对账（幂等；配置内已建户的授予、移出配置的解除；无人超管只提示不 fallback）
	reconcileSuperAdminsAtStartup(context.Background(), orgRepo, superAdminUids)
	scopesOf := func(ctx context.Context, tenantID int64, userID string) ([]string, error) {
		perms, err := roleStore.PermissionPointsOf(ctx, tenantID, userID)
		if err != nil {
			return nil, err
		}
		if superAdminUids.ensureFor(ctx, orgRepo, tenantID, userID) {
			perms = append(perms, "admin")
		}
		return perms, nil
	}
	orgMod := org.NewModule(orgRepo)
	orgDeptScope := orgMod.DeptScopeAPI()
	_ = orgDeptScope // D24：kb 部门通道已随两维度收口移除；保留 API 引用位（mail/后续域可复用）

	// agent 票与 OIDC 单源签名密钥（D38 批2 拍板 1/7）：BBC_OIDC_SIGNING_KEY；
	// 未配置 = 开发态临时密钥 + 警告（重启已签票失效）。单票制后生态应用经 jwks
	// 验 agent 票，两把密钥即验签失配——不再允许 oidc/agentjwt 各自兜底
	agentKey, agentKeyErr := agentjwt.LoadKey(cfg.OIDCSigningKey)
	if agentKeyErr != nil {
		log.Fatalf("签名密钥解析失败: %v", agentKeyErr)
	}
	if agentKey == nil {
		agentKey, agentKeyErr = agentjwt.GenDevKey()
		if agentKeyErr != nil {
			log.Fatalf("开发态临时签名密钥生成失败: %v", agentKeyErr)
		}
		log.Println("[agentjwt] 警告：BBC_OIDC_SIGNING_KEY 未配置，使用临时密钥（重启后已签票失效；生产必须配置）")
	}
	agentSigner := agentjwt.NewIssuerWithKey(cfg.OIDCIssuer, agentKey)
	agentVerifier := agentjwt.NewVerifierWithKey(cfg.OIDCIssuer, agentKey)
	// agentKillOn 平台总闸（D9）：adminSvc 装配于后段——var 前置声明，auth 闭包
	// 捕获引用，adminSvc 就绪后回填即生效（OBO 签发处拦截；「网关每请求」那一点
	// 随服务端 AI 网关于 2026-12-06 退役）
	var agentKillOn func() bool
	// oidcRevokeOnPwd 改密→OIDC 全吊销回调（D28 批3/Q3）：oidc 模块装配于后段，
	// 与 agentKillOn 同款 var 前置+闭包回填
	var oidcRevokeOnPwd func(ctx context.Context, userID string)
	// selfCancelBreakLinks 自助注销提交后断链（2026-12-19 批3）：admin 域删除编排同款
	// 三件套（踢线+内部 refresh 吊销+OIDC 全吊销）+退全部群——msgMod/adminSvc 装配于
	// 后段，var 前置+回填（auth 闭包捕获引用）
	var selfCancelBreakLinks func(ctx context.Context, userID string)
	// kickOtherDevices 单设备在线：登录后踢其它设备 WS（先推 force.logout 再关）——hub 在后段
	// 装配，var 前置 + 回填（auth 闭包捕获引用）
	var kickOtherDevices func(userID, keepDID string) int
	authMod := auth.NewModule(orgMod.API(), signer, cfg, tokenRepo, deviceRepo, attemptRepo,
		func(o *authservice.Options) {
			o.ScopesOf = scopesOf
			// agent 票签发器（D38 批2：ES256 单票制，与 OIDC 同一把密钥）
			o.AgentSigner = agentSigner
			// OBO 签发总闸（D9）：killswitch on → 1013 拒签（闭包捕获 var，adminSvc 装配后回填）
			o.AgentKillOn = func() bool { return agentKillOn != nil && agentKillOn() }
			// 改密落库（D11：orgRepo 直调——users 只读通道外的写路径经闭包）
			o.UserSetPassword = func(ctx context.Context, tenantID int64, userID string, hash string) error {
				return orgRepo.SetPassword(ctx, tenantID, userID, hash)
			}
			// 改密→OIDC 面全吊销（Q3：浏览器会话+应用凭证；oidcMod 就绪后回填）
			o.OnPasswordChanged = func(ctx context.Context, userID string) {
				if oidcRevokeOnPwd != nil {
					oidcRevokeOnPwd(ctx, userID)
				}
			}
			// 自助注销（2026-12-19 批3）：开关/冷静期直读配置；标记/断链经闭包
			o.SelfCancelEnabled = func() bool { return cfg.SelfCancelEnabled }
			o.SelfCancelCooldown = cfg.SelfCancelCooldown
			// 平台唯一启用中的超管不可自助注销（2026-12-31 最后超管守卫）
			o.SelfCancelGuard = func(ctx context.Context, tenantID int64, userID string) error {
				return guardLastSuperAdminCancel(ctx, orgRepo, tenantID, userID)
			}
			o.SelfCancelMarkPending = orgRepo.SetPendingCancel
			o.SelfCancelBreakLinks = func(ctx context.Context, userID string) {
				if selfCancelBreakLinks != nil {
					selfCancelBreakLinks(ctx, userID)
				}
			}
			// 单设备在线：吊销其它设备 refresh 后踢它们的 WS（hub 就绪后回填）
			o.KickOtherDevices = func(userID, keepDID string) int {
				if kickOtherDevices == nil {
					return 0
				}
				return kickOtherDevices(userID, keepDID)
			}
		})

	// 文件域（D06 + D25）：存储层双实现——BBC_S3_ENDPOINT 配了走 S3 对象存储
	// （部署后端=RustFS，D29；任意 S3 兼容实现均可）
	// （t/{tenant}/{sha2}/{sha} 布局 + 预签名直传，D25）；空=本地盘回落
	// （开发机/CI/单机裸跑零负担，D25 拍板③）。会话成员判定经闭包查 message 仓（D02 §4）
	var fileStore filestore.Storage
	if ep := envOr("BBC_S3_ENDPOINT", ""); ep != "" {
		s3Store, err := filestore.NewS3(filestore.S3Options{
			Endpoint:       ep,
			PublicEndpoint: envOr("BBC_S3_PUBLIC_ENDPOINT", ""),
			AccessKey:      envOr("BBC_S3_ACCESS_KEY", ""),
			SecretKey:      envOr("BBC_S3_SECRET_KEY", ""),
			Bucket:         envOr("BBC_S3_BUCKET", ""),
		})
		if err != nil {
			log.Fatalf("S3 存储构造失败: %v", err)
		}
		fileStore = s3Store
		log.Printf("文件存储：S3 对象存储（%s，对外 %s；后端 RustFS，D29）", ep, envOr("BBC_S3_PUBLIC_ENDPOINT", ep))
	} else {
		fileStore = filestore.NewLocal(envOr("BBC_DATA_DIR", "./data"))
		log.Printf("文件存储：本地磁盘（%s；未配置 BBC_S3_ENDPOINT，D25 回落）", envOr("BBC_DATA_DIR", "./data"))
	}
	var fileRepo filerepo.Repo
	var fileTransfers filerepo.TransferRepo
	if pgPool != nil {
		fileRepo = filerepo.NewPostgres(pgPool)
		fileTransfers = filerepo.NewPostgresTransfers(pgPool)
	} else {
		fileRepo = filerepo.NewMemory()
		fileTransfers = filerepo.NewMemoryTransfers()
	}
	// 单文件上限：Local=20MB（磁盘+中转形态）；S3=3GB（presign 直传大文件，2026-11-30
	// 用户拍板自 2GB 放开至 3GB；BBC_MAX_UPLOAD_MB 可覆盖——relay 中转另有 20MB 硬顶见
	// service.relayMaxBytes）
	fileMaxBytes := int64(20 << 20)
	if fileStore != nil {
		if _, isS3 := fileStore.(*filestore.S3); isS3 {
			fileMaxBytes = int64(3 << 30)
			if mb := envOr("BBC_MAX_UPLOAD_MB", ""); mb != "" {
				if v, perr := strconv.ParseInt(mb, 10, 64); perr == nil && v > 0 && v <= 10240 {
					fileMaxBytes = v << 20
				}
			}
		}
	}
	fileMod := file.NewModule(fileservice.Options{
		MaxUploadBytes: fileMaxBytes,
		TicketTTL:      120 * time.Second,
		IsConvMember: func(ctx context.Context, userID string, convID int64) bool {
			m, err := msgRepo.MemberOf(ctx, convID, userID)
			return err == nil && m != nil && m.Status == 1
		},
	}, fileRepo, fileTransfers, fileStore)
	fileSvc := fileMod.API()
	// OQ-B24：锚点消息撤回联动（文件保留、群文件页签锚点置灰；尽力而为不影响撤回主流程）
	bus.Subscribe(eventbus.TopicMsgRecalled, func(ctx context.Context, evt eventbus.Event) error {
		if e, ok := evt.Payload.(messageapi.MsgRecalledEvent); ok {
			_ = fileSvc.OnMsgRecalled(ctx, e.Message.ConvID, e.Message.Seq)
		}
		return nil
	})

	// 管理域仓储先行（D10 阶段一务实版）：敏感词库热更闭包需在 message 装配前就绪
	// （词库权威源属 admin 域，message 域 3005 校验经闭包实时读，D02 §4 跨域不引包）
	var adminStore adminrepo.Repo
	if pgPool != nil {
		adminStore = adminrepo.NewPostgres(pgPool)
	} else {
		adminStore = adminrepo.NewMemory()
	}

	// 表情包域（0022 自定义表情包）：个人集+租户公共集；文件归属校验复用 file 域
	var stickerStore stickerrepo.Repo
	if pgPool != nil {
		stickerStore = stickerrepo.NewPostgres(pgPool)
	} else {
		stickerStore = stickerrepo.NewMemory()
	}
	// Agent 会话云端备份（08 篇 §6.3/OQ-B09：端侧加密零知识，密文 v0.1 本地盘）
	var agentBackupStore agentbackuprepo.Repo
	if pgPool != nil {
		agentBackupStore = agentbackuprepo.NewPostgres(pgPool)
	} else {
		agentBackupStore = agentbackuprepo.NewMemory()
	}
	agentBackupSvc := agentbackup.NewModule(agentbackupservice.Options{}, agentBackupStore).API()

	stickerSvc := stickerservice.New(stickerservice.Options{
		FileCheck: fileSvc.CheckSendable, // 上传者 owner 口径与 file 消息一致
	}, stickerStore)

	// 通知偏好仓储（0030/D12；PG 优先，内存回退）
	var notifyPrefs messagerepo.NotifyPrefRepo
	if pgPool != nil {
		notifyPrefs = messagerepo.NewNotifyPrefPostgres(pgPool)
	} else {
		notifyPrefs = messagerepo.NewNotifyPrefMemory()
	}
	msgMod := message.NewModule(msgRepo, bus, messageservice.Options{
		NotifyPrefs: notifyPrefs,
		// 发送人名称解析：闭包经 org 仓查询（跨模块不引 org 包，D02 §4 依赖规则）
		NameOf: func(id string) string {
			if u, err := orgRepo.GetUser(context.Background(), id); err == nil && u != nil {
				return u.DisplayName
			}
			return ""
		},
		// 单聊对端用户态（2026-12-19 用户删除功能）：已注销对端拒发 2008
		PeerStateCheck: func(ctx context.Context, peerUID string) error {
			u, err := orgRepo.GetUser(ctx, peerUID)
			if err != nil || u == nil {
				return nil // 用户不存在保持既有行为（不在此闸扩大语义）
			}
			if u.Status == orgapi.UserStatusDeleted {
				return errx.New(errx.CodeUserDeleted, "对方账号已注销")
			}
			return nil
		},
		// 文件消息校验/回填（D06 阶段一：msg.send type=file/image 的 body.file_id）
		FileCheck:    fileSvc.CheckSendable,
		FileMarkSent: fileSvc.MarkSent,
		// 表情包消息校验（0022：msg.send type=sticker 的可见性 + file 一致）
		StickerCheck: func(ctx context.Context, senderID string, stickerID, fileID int64) error {
			got, err := stickerSvc.CheckUsable(ctx, senderID, stickerID)
			if err != nil {
				return err
			}
			if got != fileID {
				return errx.New(errx.CodeBadRequest, "sticker 与 file_id 不一致")
			}
			return fileSvc.CheckSendable(ctx, senderID, fileID) // 图片文件归属同 file 口径
		},
		// 敏感词热更源（D10 策略页增删即时生效 3005；阶段一单租户 tenant=1）
		SensitiveWordSource: func() []string {
			words, err := adminStore.EnabledSensitiveWords(context.Background(), 1)
			if err != nil {
				return nil // 读失败放行（词库不可用不应阻断全量消息，fail-open 登记阶段二收紧）
			}
			return words
		},
	})

	hub := gateway.NewHub()
	// 用户态薄缓存（2026-12-19 用户删除功能）：authed 中间件与 WS 鉴权链共用同一实例——
	// 「活跃」判定 TTL 内免查库；非活跃恒回源；禁用/删除/恢复时主动失效。
	// fail-closed：GetUser 失败按「禁用」处理（删除场景宁可多拒，不放行已注销用户）
	userState := httpx.NewUserStateCache(30*time.Second, func(ctx context.Context, uid string) httpx.UserState {
		u, err := orgRepo.GetUser(ctx, uid) // sub 直通（uuid v7）
		if err != nil {
			return httpx.UserStateDisabled
		}
		switch u.Status {
		case orgapi.UserStatusDeleted:
			return httpx.UserStateDeleted
		case orgapi.UserStatusActive:
			return httpx.UserStateActive
		default:
			return httpx.UserStateDisabled
		}
	})
	// WS 鉴权链追加用户态校验（D10 禁用即踢线的承接环 + 删除终态 2008）：JWT 通过但
	// 用户非活跃 → 拒绝，客户端重连风暴收敛为持续 offline（refresh 已吊销，静默刷新
	// 失败登出兜底）。经 userState 缓存回源，与 HTTP 面同一份事实
	wsVerify := func(ctx context.Context, token string) (*authjwt.Claims, error) {
		c, err := authMod.API().Verify(ctx, token)
		if err != nil {
			return nil, err
		}
		switch userState.Check(ctx, c.Subject) {
		case httpx.UserStateDeleted:
			return nil, errx.New(errx.CodeUserDeleted, "账号已注销")
		case httpx.UserStateDisabled:
			return nil, errx.New(errx.CodeUserDisabled, "用户已禁用")
		}
		return c, nil
	}
	gw := gateway.New(hub, bus, msgMod.API(), wsVerify, cfg.WSHeartbeat)
	// 单设备在线（产品拍板）：登录踢其它设备——先推 force.logout（客户端清凭据回登录页）再关连接；
	// WS 鉴权追加设备会话检查：被踢设备的 access token 15 分钟内仍验签通过，没有活跃 refresh
	// 会话就按 401 拒绝（与 wsVerify 用户态校验同款 fail-closed：查库失败宁可多拒）
	kickOtherDevices = func(userID, keepDID string) int {
		return hub.KickUserExcept(userID, keepDID, gateway.NewPush("force.logout", authapi.ForceLogoutPayload{
			ReasonCode: authapi.ForceLogoutReasonOtherDevice, Reason: "账号已在其它设备登录",
		}))
	}
	gw.SetDeviceSessionCheck(func(ctx context.Context, uid, did string) (bool, error) {
		dev, err := deviceRepo.FindByDID(ctx, uid, did)
		if err != nil || dev == nil {
			return false, err
		}
		return tokenRepo.HasActiveForDevice(ctx, uid, dev.ID)
	})

	if cfg.SeedDemoData {
		seedDemo(orgRepo, msgRepo)
	}

	// ── 路由 ──
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, r *http.Request) {
		httpx.OK(w, r, map[string]string{"status": "ok", "stage": "stage1"})
	})
	// readyz：helm readinessProbe 指向（deployment-app）——PG ping 通即就绪；内存模式恒就绪
	mux.HandleFunc("GET /readyz", func(w http.ResponseWriter, r *http.Request) {
		if pgPool != nil {
			if err := pgPool.Ping(r.Context()); err != nil {
				w.WriteHeader(http.StatusServiceUnavailable)
				_, _ = io.WriteString(w, `{"code":503,"message":"pg not ready"}`)
				return
			}
		}
		httpx.OK(w, r, map[string]string{"status": "ready"})
	})

	// OIDC Provider（D28 批次 Q1）：单体内模块挂 /oauth2/*（拍板 8）——
	// authorize/token/jwks/discovery/userinfo/introspection/revoke 由 zitadel/oidc
	// 路由，等待页/web-login 兜底由模块自注册；内存模式（无 PG）不挂载
	var oidcMod *oidc.Module
	if pgPool != nil {
		var oidcErr error
		oidcMod, oidcErr = oidc.New(pgPool, authMod.Service(), cfg.OIDCIssuer, agentKey, cfg.BrandName, cfg.DeepLinkScheme, bbcpg.DefaultTenantID, orgRepo)
		if oidcErr != nil {
			log.Fatalf("OIDC 模块装配失败: %v", oidcErr)
		}
		mux.Handle("/oauth2/", http.StripPrefix("/oauth2", oidcMod.Handler()))
		// 改密→OIDC 全吊销回调回填（auth 侧闭包在装配方才捕获本 var）
		oidcRevokeOnPwd = oidcMod.RevokeAllForUser
	}

	// 认证 REST（03 篇 §7）
	authAPI := authMod.API()
	mux.HandleFunc("POST /api/v1/auth/login", handleLogin(authAPI))
	mux.HandleFunc("POST /api/v1/auth/refresh", handleRefresh(authAPI))
	// 登录页搜人（2026-11-12 账号改选人下拉）：预登录公开检索——内网定位可接受；
	// 只出工号/姓名/组织路径，无邮箱等敏感字段；单租户 v0.1=tenant 1
	mux.HandleFunc("GET /api/v1/auth/users", handleAuthUserSearch(orgMod.DirectoryAPI()))

	// setup 初始化向导（16 篇 §2.2 Web 化主通道）：空租户免认证引导首个管理员；
	// 建户即关（租户内有任何用户 → bootstrap 永久 1014）。CLI bootstrap 降级为兜底。
	// 2026-12-31：空库期需要一次性初始化凭证（日志打印/BBC_SETUP_TOKEN），
	// 建的是「个人账号 + 平台超级管理员」（不再有默认 admin 共享号）。
	setupGate := newSetupGate(pgPool)
	var setupCred *setupCredential
	if n, cerr := orgRepo.CountUsers(context.Background(), bbcpg.DefaultTenantID); cerr == nil && n == 0 {
		setupCred = loadSetupCredential(os.Getenv)
		setupCred.logBanner()
	}
	mux.HandleFunc("GET /api/v1/setup/status", handleSetupStatus(orgRepo))
	mux.HandleFunc("POST /api/v1/setup/bootstrap", handleSetupBootstrap(orgRepo, setupGate, setupCred, cfg.MailDomain))

	// 公开配置快照（2026-11-26 邮箱后缀部署侧单源化）：预登录可读的最小部署期配置——
	// 目前仅邮箱统一后缀。唯一权威源=cfg.MailDomain（helm config.mailDomain / compose
	// BBC_MAIL_DOMAIN），前端编译期不再烘死（brand.json mail_domain 字段退役），
	// 注册页提示/管理员表单运行时取此值，与服务端生成同源永不劈叉
	mux.HandleFunc("GET /api/v1/config/public", handlePublicConfig(cfg.MailDomain, cfg.SelfCancelEnabled))

	// 受保护路由：auth → tenant（D02 §6 链尾两环）。2026-12-19 起挂用户态闸——
	// access 15min 窗口内被禁用/删除的用户不能再调 HTTP 面（此前只验签不查状态）
	authed := func(h http.HandlerFunc) http.Handler {
		return httpx.Chain(h, httpx.AuthWithState(authAPI.Verify, userState.Gate()), httpx.Tenant)
	}
	mux.Handle("POST /api/v1/auth/obo/token", authed(handleOBO(authAPI)))
	mux.Handle("POST /api/v1/auth/logout", authed(handleLogout(authAPI)))
	// 改密（D11：旧密码校验+清首登强制标志）
	mux.Handle("POST /api/v1/me/password", authed(handleChangePassword(authAPI)))
	// 自助注销（2026-12-19 批3：body {password}；开关关闭 400；提交后冷静期内登录=撤销）
	mux.Handle("POST /api/v1/me/cancel", authed(handleSelfCancel(authAPI)))
	// 个人资料自助更新（2026-11-17 个人签名模块）：目前仅 signature 一项
	mux.Handle("PATCH /api/v1/me/profile", authed(handleMeProfile(orgMod.DirectoryAPI())))
	mux.Handle("GET /api/v1/me", authed(handleMe))
	// OIDC 用户面授权管理（D28 批3/Q3）：已授权应用 + 浏览器会话远端下线
	if oidcMod != nil {
		mux.Handle("GET /api/v1/me/oidc/grants", authed(oidcMod.HandleMeGrants()))
		mux.Handle("POST /api/v1/me/oidc/grants/revoke", authed(oidcMod.HandleMeGrantRevoke()))
		mux.Handle("GET /api/v1/me/oidc/sessions", authed(oidcMod.HandleMeSessions()))
		mux.Handle("DELETE /api/v1/me/oidc/sessions/{id}", authed(oidcMod.HandleMeSessionRevoke()))

		// 目录 API（组织生态出口 B 路，2026-11-28 拍板）：生态应用后端持 OIDC access
		// JWT（directory.read scope）调用——验票在模块内（签名+jti 行核对），不走主 token
		// 的 authed 链；claims 出口（A 路，org scope）随 userinfo/ID token
		mux.Handle("GET /api/v1/directory/depts", oidcMod.HandleDirectoryDepts())
		mux.Handle("GET /api/v1/directory/depts/{id}/users", oidcMod.HandleDirectoryDeptUsers())
		mux.Handle("GET /api/v1/directory/users", oidcMod.HandleDirectoryUserList())
		mux.Handle("GET /api/v1/directory/users/search", oidcMod.HandleDirectoryUserSearch())
	}

	// 用户面通讯录只读（2026-11-12 用户裁决：通讯录全员可见——找人/看谁在用）：
	// 组织树复用管理端 handler（只读无写径）；检索含 uid（发起单聊/选人器数据源），
	// 区别于预登录公开 /auth/users 不含 uid 的口径；dept_id/ungrouped 支撑
	// 按部门浏览与虚拟「未分组」节点（自助注册用户默认落此组）
	mux.Handle("GET /api/v1/org/tree", authed(handleDeptTree(orgRepo)))
	mux.Handle("GET /api/v1/org/users", authed(handleOrgDirectoryUsers(orgMod.DirectoryAPI())))

	// 在线状态全量快照（04 篇 §5.3 配套）：登录/重连后首拉种子（此后靠 presence.changed
	// 增量维持）；handler 在 gateway 包（e2e harness 复用同款装配）
	mux.Handle("GET /api/v1/presences", authed(gw.HandlePresences()))

	// 表情包（0022 个人集；公共集治理走 /admin/stickers/*）
	mux.Handle("GET /api/v1/stickers", authed(handleStickerLibrary(stickerSvc)))
	mux.Handle("POST /api/v1/stickers/sets", authed(handleStickerCreateSet(stickerSvc)))
	mux.Handle("POST /api/v1/stickers/items", authed(handleStickerAddItem(stickerSvc, false)))
	mux.Handle("DELETE /api/v1/stickers/items/{id}", authed(handleStickerRemoveItem(stickerSvc, false)))
	mux.Handle("DELETE /api/v1/stickers/sets/{id}", authed(handleStickerRemoveSet(stickerSvc, false)))

	// Agent 会话云端备份（08 篇 §6.3；blob 下载免鉴权——票据一次性 120s，密文零知识）
	mux.Handle("POST /api/v1/agent/sessions/backups", authed(handleAgentBackupCreate(agentBackupSvc)))
	mux.Handle("GET /api/v1/agent/sessions/backups", authed(handleAgentBackupList(agentBackupSvc)))
	mux.Handle("POST /api/v1/agent/sessions/backups/{id}/restore-ticket", authed(handleAgentBackupTicket(agentBackupSvc)))
	mux.Handle("DELETE /api/v1/agent/sessions/backups/{id}", authed(handleAgentBackupDelete(agentBackupSvc)))
	mux.HandleFunc("GET /api/v1/agent/sessions/backups/blob/{ticket}", handleAgentBackupBlob(agentBackupSvc))

	// 消息 REST（04 篇 §6.1 摘要：会话列表 + 历史拉取；其余走 WS）
	mux.Handle("GET /api/v1/convs", authed(handleListConvs(msgMod.API())))
	mux.Handle("GET /api/v1/convs/{id}", authed(handleConvDetail(msgMod.API())))
	mux.Handle("GET /api/v1/convs/{id}/members", authed(handleConvMembers(msgMod.API())))
	mux.Handle("GET /api/v1/convs/{id}/messages", authed(handleListMessages(msgMod.API())))
	// 已读回执面板（API-IM-06：?seq= 已读/未读分组；租户 im.read_receipt 策略联动阶段二接）
	mux.Handle("GET /api/v1/convs/{id}/receipts", authed(handleConvReceipts(msgMod.API())))
	// 会话交互 REST（D03 §5.1：编辑/撤回/转发/会话态）
	mux.Handle("POST /api/v1/messages/{id}/recall", authed(handleRecallMessage(msgMod.API())))
	mux.Handle("PATCH /api/v1/messages/{id}", authed(handleEditMessage(msgMod.API())))
	mux.Handle("POST /api/v1/messages/forward", authed(handleForward(msgMod.API())))
	// 内嵌 Agent 卡阶段更新（D18 §4.2：body 不透明透传，仅发起者本人可写）
	mux.Handle("PATCH /api/v1/messages/{id}/agent-card", authed(handleAgentCardUpdate(msgMod.API())))
	mux.Handle("PATCH /api/v1/convs/{id}/state", authed(handleConvState(msgMod.API())))
	// 增量同步（API-IM-01：登录/重连补投）
	mux.Handle("GET /api/v1/sync", authed(handleSync(msgMod.API())))
	// 收藏（D03 §3.8 PIM-08；API-IM-10/11）
	mux.Handle("POST /api/v1/messages/{id}/favorite", authed(handleFavoriteMessage(msgMod.API())))
	mux.Handle("DELETE /api/v1/messages/{id}/favorite", authed(handleUnfavoriteMessage(msgMod.API())))
	mux.Handle("GET /api/v1/favorites", authed(handleListFavorites(msgMod.API())))
	// 全局搜索（D03 §3.7 PIM-07 服务端态；API-IM-12——本地 FTS5 属 Tauri/Rust 侧，不在本路由）
	mux.Handle("GET /api/v1/messages/search", authed(handleSearchMessages(msgMod.API())))
	// 通知中心（D03 §3.9 PIM-09：列表/已读/未读数；推送走 WS notification.new）
	mux.Handle("GET /api/v1/notifications", authed(handleListNotifications(msgMod.API())))
	mux.Handle("POST /api/v1/notifications/read", authed(handleNotificationsRead(msgMod.API())))
	mux.Handle("GET /api/v1/notifications/unread_count", authed(handleUnreadNotificationCount(msgMod.API())))
	// Agent 任务终态上报（14 篇 §3.3 OQ-C32：宿主 OBO token 上报 → 落卡+跨端推送）
	mux.Handle("POST /api/v1/notify/agent-tasks", authed(handleReportAgentTask(msgMod.API())))
	// 用户通知偏好（D12：设置页服务端驱动）
	mux.Handle("GET /api/v1/me/notify-pref", authed(handleNotifyPrefGet(msgMod.API())))
	mux.Handle("PATCH /api/v1/me/notify-pref", authed(handleNotifyPrefSet(msgMod.API())))

	// 文件 REST（D06 阶段一+阶段二 server 侧：multipart 直传/一次性票据下载/
	// 我的文件/软删 + check 秒传/分片会话/complete + 分享外链）
	mux.Handle("POST /api/v1/files/upload", authed(handleFileUpload(fileSvc)))
	mux.Handle("GET /api/v1/files/me", authed(handleMyFiles(fileSvc)))
	// 路由修正：原 /files/{id}/ticket 与 /files/convs/{id}、/files/uploads/{id} 在 Go≥1.22
	// mux 下互为二义（seg2 通配 vs 字面量 + seg3 字面量 vs 通配，各自更具体）→ 启动即 panic；
	// 改字面量前缀段消除（API-FL-05 语义不变，路径形态调整登记）
	mux.Handle("GET /api/v1/files/ticket/{id}", authed(handleFileTicket(fileSvc)))
	mux.Handle("DELETE /api/v1/files/{id}", authed(handleFileDelete(fileSvc)))
	// 分片上传会话（07 §4.1 本地盘形态：PATCH 直传，无预签名；对象存储化阶段三换）
	mux.Handle("GET /api/v1/files/convs/{id}", authed(handleFileConvFiles(fileSvc)))
	mux.Handle("GET /api/v1/files/transfers", authed(handleFileTransfers(fileSvc)))
	mux.Handle("POST /api/v1/files/check", authed(handleFileCheck(fileSvc)))
	mux.Handle("POST /api/v1/files/uploads", authed(handleFileUploadInit(fileSvc)))
	mux.Handle("GET /api/v1/files/uploads/{id}", authed(handleFileUploadStatus(fileSvc)))
	mux.Handle("PATCH /api/v1/files/uploads/{id}/{no}", authed(handleFileUploadPart(fileSvc)))
	mux.Handle("POST /api/v1/files/uploads/{id}/complete", authed(handleFileUploadComplete(fileSvc)))
	// 分享外链（07 §4.4：访问仍需登录——authed；dl 票据即下载凭证）
	// dl 不挂鉴权中间件——票据即凭证（120s 一次性；4014 失效/复用）
	mux.HandleFunc("GET /api/v1/files/dl", handleFileDownload(fileSvc))

	// AI 网关（docs/19 §6）已于 2026-12-06 整域退役：模型请求由客户端运行时直连用户
	// 自配的供应商，服务端不再经手模型流量与密钥（/v1/chat/completions、/v1/embeddings、
	// /v1/rerank 不再注册）。agent 票的 aud=bbc-aigw 常量与放行仍保留——现网旧客户端
	// 换票时还申领它，拒签会让整批换票失败、公司 MCP 连带 401

	// 知识库域（D24 两维度博客版）：公司知识库+我的笔记两维度行（grants 授权与
	// CreateSpace 已下线）+ 摄入管线同步版 + 混合检索（向量余弦 + 关键词 ILIKE，
	// RRF 融合，权限前置过滤）。2026-12-06 模型直连后不再装配嵌入/重排（见下）
	var kbRepo kbrepo.Repo
	kbEnforceDims := false // 维度防护仅 pgvector 定维轨（D24 §5.3）
	if pgPool != nil {
		kbRepo = kbrepo.NewPostgres(pgPool)
		if kp, ok := kbRepo.(*kbrepo.Postgres); ok {
			if vOK, ver := kp.VectorMode(); vOK {
				kbEnforceDims = true
				log.Printf("kb 检轨：pgvector %s（kb_chunk.embedding=vector(1024)，<=> 余弦排序；维度防护开）", ver)
			} else {
				log.Printf("kb 检轨：pgvector 不可用 → embedding 降级 float8[]（内存余弦 + ILIKE 兜底；不定维不防护）")
			}
		}
	} else {
		kbRepo = kbrepo.NewMemory()
	}
	// 嵌入/重排链路：原经本服务 AI 网关（bbc-embed / bbc-rerank）。网关于 2026-12-06
	// 退役后不再装配 Embedder/Reranker——摄入报「知识库嵌入未配置」，检索走关键词
	// 一路（service 对 nil Embedder 已有降级）。测试注入假 EmbedFn 不走网络
	kbMod := kb.NewModule(kbservice.Options{
		EnforceEmbedDims: kbEnforceDims,
		// 作者信息批量查询（D24 榜单/概览展示名；org 域闭包——跨域不引包，
		// 循环 GetUser：每榜 ≤10 人，量级可忽略；部门名 P1 随目录通道补）
		UserInfoOfMany: func(ctx context.Context, uids []string) map[string]kbservice.UserInfo {
			out := make(map[string]kbservice.UserInfo, len(uids))
			for _, id := range uids {
				if u, err := orgMod.API().GetUser(ctx, id); err == nil && u != nil {
					out[id] = kbservice.UserInfo{Name: u.DisplayName}
				}
			}
			return out
		},
		// 文件来源摄入：经 file 域票据通道取内容（IssueTicket 校验 owner/成员 →
		// Download 一次性票据回放流；跨模块不引 file 包，D02 §4 依赖规则）
		OpenFile: func(ctx context.Context, tenantID int64, userID string, fileID int64) (kbservice.FileSource, error) {
			t, err := fileSvc.IssueTicket(ctx, tenantID, userID, fileID)
			if err != nil {
				return kbservice.FileSource{}, err
			}
			tok := strings.TrimPrefix(t.URL, "/api/v1/files/dl?t=")
			target, rc, err := fileSvc.Download(ctx, tok)
			if err != nil {
				return kbservice.FileSource{}, err
			}
			ext := ""
			if i := strings.LastIndex(target.Name, "."); i >= 0 {
				ext = strings.ToLower(target.Name[i+1:])
			}
			return kbservice.FileSource{
				Name: target.Name, Ext: ext, ContentType: target.ContentType,
				Size: target.Size, Body: rc,
			}, nil
		},
	}, kbRepo)
	kbSvc := kbMod.API()

	// 知识库 REST（D24 两维度版；摄入同步返回=AI/IM 通道，jobs 为 docs 简版）
	mux.Handle("GET /api/v1/kb/spaces", authed(handleKBListSpaces(kbSvc)))
	mux.Handle("GET /api/v1/kb/spaces/{id}/nodes", authed(handleKBListNodes(kbSvc)))
	mux.Handle("POST /api/v1/kb/spaces/{id}/nodes", authed(handleKBCreateNode(kbSvc)))
	mux.Handle("POST /api/v1/kb/spaces/{id}/docs", authed(handleKBIngest(kbSvc)))
	mux.Handle("GET /api/v1/kb/docs/{id}", authed(handleKBGetDoc(kbSvc)))
	mux.Handle("GET /api/v1/kb/docs/{id}/chunks", authed(handleKBGetChunks(kbSvc)))
	mux.Handle("POST /api/v1/kb/docs/{id}/reingest", authed(handleKBReingest(kbSvc)))
	mux.Handle("POST /api/v1/kb/query", authed(handleKBQuery(kbSvc)))
	mux.Handle("GET /api/v1/kb/jobs", authed(handleKBJobs(kbSvc)))
	mux.Handle("POST /api/v1/kb/docs/from-im", authed(handleKBIngestFromIM(kbSvc)))
	// D24：浏览量/榜单/我的（首页概览卡+三列榜单+我的文章）
	mux.Handle("POST /api/v1/kb/docs/{id}/view", authed(handleKBViewDoc(kbSvc)))
	mux.Handle("GET /api/v1/kb/me/summary", authed(handleKBMySummary(kbSvc)))
	mux.Handle("GET /api/v1/kb/me/docs", authed(handleKBMyDocs(kbSvc)))
	mux.Handle("GET /api/v1/kb/rankings", authed(handleKBRankings(kbSvc)))

	// mailAPI 前置声明（mcpgw 闭包捕获引用；mail 模块装配于后段，调用在运行期完成）
	var mailAPI *mailservice.Service
	// calendarQuery 前置声明（同款：workday 模块装配于 mcpgw 之后，运行期回填）
	var calendarQuery func(ctx context.Context, tenantID int64, year, month int) (any, error)

	// ── MCP 网关供给层（D14 §6 裁决 2026-11-07）：公司域工具包成 MCP server
	// 暴露，Runtime bbrt-mcp 连接期 initialize+tools/list 发现（mcp.corp.* 命名
	// 空间），tools/call 携带 OBO 逐请求传播（三层身份：连接/主体/归因）；
	// kb_query（OQ-B26 试点）+ im_send/file_upload（09 篇 §3.1 全量）；doc_read 已随 doc 域移除。
	// 独立鉴权链（Bearer=用户 JWT/OBO），不走 /api/v1 authed ──
	mcpgwMod := mcpgw.NewModule(mcpgw.Options{
		// agent 票验签（D38 批3）：ES256 + aud 包含 bbc-corp（保留逻辑名）
		Verify: func(_ context.Context, token string) (*authjwt.Claims, error) {
			return agentVerifier.Verify(token, agentjwt.AudCorp)
		},
		// 跨域闭包（D02 §4：mcpgw 不横向依赖 kb/doc 包；数据过滤在域服务=防线三）
		KBQuery: func(ctx context.Context, tenantID int64, uid string, spaceIDs []string, keyword string, topK int) (any, error) {
			return kbSvc.Query(ctx, tenantID, uid, spaceIDs, keyword, topK)
		},
		// im_send：以发起用户身份走消息主干（成员/敏感词/频率校验在 message 域；
		// 幂等键 mcp- 前缀与 REST 客户端段隔离）。mentions/reply_to_seq（2026-12-16）：
		// agent 可 @人（@全体仍过群策略 3013）与引用回复（域服务校验目标存在并冗余
		// reply_digest）；mention 的 range 留给端内渲染，agent 侧零值
		ImSend: func(ctx context.Context, tenantID int64, uid string, convID int64, msgType string, body json.RawMessage, mentions []string, mentionAll bool, replyToSeq int64) (any, error) {
			ms := make([]messageapi.Mention, 0, len(mentions)+1)
			for _, mu := range mentions {
				ms = append(ms, messageapi.Mention{UID: mu})
			}
			if mentionAll {
				ms = append(ms, messageapi.Mention{All: true})
			}
			res, err := msgMod.API().Send(ctx, uid, messageapi.SendPayload{
				ConvID:      messageapi.ConvID(strconv.FormatInt(convID, 10)),
				ClientMsgID: "mcp-" + strconv.FormatInt(time.Now().UnixNano(), 36),
				Type:        msgType, Body: body,
				Mentions: ms, ReplyToSeq: replyToSeq,
			})
			if err != nil {
				return nil, err
			}
			return map[string]any{"msg_id": res.MsgID, "seq": res.Seq, "ts": res.TS}, nil
		},
		// im_history：agent 上下文自读（D18 §3.5 修订）——成员校验经 GetConvDetail
		// （3019 拒非成员）；行摘要=「名字(#seq): 内容」（#seq 供对齐引用块/定位），
		// agent_card 提炼结论首段。附件下载（2026-12-01）：image/file/video/语音与
		// 混排 segs 的图/文件段随行附一次性下载票据 URL——与用户点击查看/下载完全
		// 同链路（canAccess 同款校验）；S3=预签名绝对地址直接用，Local=dl 相对路径
		// 经 BBC_PUBLIC_BASE_URL 绝对化（未配保持相对），agent 拿 URL 自行拉取本体。
		// 前翻（2026-12-16）：beforeSeq>0 走 ListMessagesBefore（seq<beforeSeq 的最新
		// limit 条），回 nextBefore=本页首条 seq（再用额外一次探测确认无更早则回 0）
		ImHistory: func(ctx context.Context, tenantID int64, uid string, convID, beforeSeq int64, limit int) ([]string, int64, error) {
			if _, err := msgMod.API().GetConvDetail(ctx, uid, convID); err != nil {
				return nil, 0, err
			}
			var msgs []messageapi.Message
			var err error
			if beforeSeq > 0 {
				msgs, err = msgMod.API().ListMessagesBefore(ctx, convID, beforeSeq, limit)
			} else {
				msgs, err = msgMod.API().ListMessagesLatest(ctx, convID, limit)
			}
			if err != nil {
				return nil, 0, err
			}
			nextBefore := int64(0)
			if len(msgs) > 0 { // 有无更早：只要 seq<首条 存在任一条（一次索引查询）
				older, oerr := msgMod.API().ListMessages(ctx, convID, 0, msgs[0].Seq, 1)
				if oerr == nil && len(older) > 0 {
					nextBefore = msgs[0].Seq
				}
			}
			ticketURL := func(fileID string) string {
				id, perr := strconv.ParseInt(fileID, 10, 64)
				if perr != nil || id <= 0 {
					return ""
				}
				t, terr := fileSvc.IssueClientTicket(ctx, tenantID, uid, id, "origin")
				if terr != nil {
					return ""
				}
				if strings.HasPrefix(t.URL, "http") || cfg.PublicBaseURL == "" {
					return t.URL
				}
				return strings.TrimRight(cfg.PublicBaseURL, "/") + t.URL
			}
			lines := make([]string, 0, len(msgs))
			for _, m := range msgs { // ListMessagesLatest/ListMessagesBefore 均升序——顺序直用
				switch m.Type {
				case "text":
					var b struct {
						Text string `json:"text"`
					}
					_ = json.Unmarshal(m.Body, &b)
					txt, cut := truncateRunesForMCP(b.Text, imHistoryTextCap)
					if cut {
						txt += fmt.Sprintf("（截断：全文 %d 字）", len([]rune(b.Text)))
					}
					line := fmt.Sprintf("%s(#%d): %s", m.SenderName, m.Seq, txt)
					for _, note := range imHistoryAttachNotes(m.Type, m.Body, ticketURL) {
						line += " " + note
					}
					lines = append(lines, line)
				case "agent_card":
					lines = append(lines, fmt.Sprintf("%s(#%d): 【Agent】%s", m.SenderName, m.Seq, agentCardDigestForMCP(m.Body)))
				case "system":
					// 系统消息对上下文价值低，跳过
				default:
					// 附件消息（image/file/video/语音等）：行体=附件下载片（签票失败
					// 降级仅名字占位）；无附件可提的类型（sticker 等）回退类型占位
					if notes := imHistoryAttachNotes(m.Type, m.Body, ticketURL); len(notes) > 0 {
						lines = append(lines, fmt.Sprintf("%s(#%d): %s", m.SenderName, m.Seq, strings.Join(notes, " ")))
					} else {
						lines = append(lines, fmt.Sprintf("%s(#%d): [%s]", m.SenderName, m.Seq, m.Type))
					}
				}
			}
			// 2026-12-16：不再整体反转——repo 两个读取口都升序返回，此处反转会把输出
			// 变成最新在前（与工具描述「按时间升序」相反）；前翻游标行接在页末也才
			// 读得顺（最早一条在前，页面往前 extend）
			return lines, nextBefore, nil
		},
		// file_upload：b64 已解码为流，直接交 file 域（去重/20MB 上限/软删归域）
		FileUpload: func(ctx context.Context, tenantID int64, uid string, name, contentType string, convID int64, r io.Reader) (any, error) {
			return fileSvc.Upload(ctx, tenantID, uid, name, contentType, convID, r)
		},
		// 22 §4.7 Agent 邮件工具：read 三态（msg_id 单封/query 检索/folder 列表，
		// 空透传由 mail 域默认 inbox）；send 检查链在域内=人与 Agent 同权（22 §7）
		MailRead: func(ctx context.Context, tenantID int64, uid string, msgID int64, query, folder string, attachOnly bool, limit int) (any, error) {
			if msgID > 0 {
				return mailAPI.GetMessage(ctx, tenantID, uid, msgID)
			}
			if query != "" {
				return mailAPI.Search(ctx, tenantID, uid, query, attachOnly, limit)
			}
			return mailAPI.ListMessages(ctx, tenantID, uid, folder, 0, limit, "")
		},
		MailSend: func(ctx context.Context, tenantID int64, uid string, to, cc []string, subject, body, inReplyTo string) (any, error) {
			return mailAPI.SendMessage(ctx, tenantID, uid, mailservice.SendReq{
				To: to, Cc: cc, Subject: subject, Body: body, InReplyTo: inReplyTo,
			})
		},
		// ── B1 只读九件（2026-11-23）：感知面开给 Agent；可见性与 REST 同权 ──
		// org_search：通讯录搜人（全员可见口径同 /org/users）
		OrgSearch: func(ctx context.Context, tenantID int64, q string, limit int) (any, error) {
			rows, _, err := orgMod.DirectoryAPI().DirectoryUsers(ctx, tenantID, orgservice.DirectoryFilter{
				Q: q, Limit: limit,
			})
			return rows, err
		},
		// me / user_get（2026-12-16）：按 uid 取通讯录行——口径同 /org/users
		// （只回本租户启用中账号；org_path 按主部门算）
		OrgUserByUID: func(ctx context.Context, tenantID int64, uid string) (any, error) {
			return orgMod.DirectoryAPI().DirectoryUserByUID(ctx, tenantID, uid)
		},
		// conv_members（2026-12-16）：成员清单（ListMembers 内部 GetConvDetail 成员校验=非成员 3019）
		ConvMembers: func(ctx context.Context, uid string, convID int64) (any, error) {
			rows, err := msgMod.API().ListMembers(ctx, uid, convID)
			if err != nil {
				return nil, err
			}
			// 大群截断（与已读面板 OQ-B04 的 200 人口径一致）：500 行成员在 agent
			// 上下文里没有用处——member_count/has_more 让它知道被截了
			total := len(rows)
			if total > 200 {
				rows = rows[:200]
			}
			return map[string]any{"items": rows, "member_count": total, "has_more": total > 200}, nil
		},
		// conv_open（2026-12-16）：找/建单聊（域服务 type=1 同对成员已有则复用）。
		// 只回标识与名称——agent 拿到 conv_id 后走 im_send（后者仍高危确认）
		ConvOpen: func(ctx context.Context, uid string, peerUID string) (any, error) {
			d, err := msgMod.API().CreateConversation(ctx, uid, messageapi.ConvCreatePayload{
				Type: 1, MemberIDs: []string{peerUID},
			})
			if err != nil {
				return nil, err
			}
			return map[string]any{"conv_id": d.ID, "type": d.Type, "name": d.Name}, nil
		},
		// im_recall / im_edit（2026-12-16）：agent 发错了的补救口。参数用会话内 seq
		// （im_history 行首 #n：agent 拿不到 msg_id）——先按 (conv,seq) 解析 msg_id，
		// 再走域服务（本人归属 + 24h/5min 窗口校验在 service）
		ImRecall: func(ctx context.Context, uid string, convID, seq int64, reason string) (any, error) {
			m, err := msgRepo.GetMessageBySeq(ctx, convID, seq)
			if err != nil {
				return nil, err
			}
			if m == nil {
				return nil, errx.New(errx.CodeIMInvalidCursor, "目标消息不存在")
			}
			res, err := msgMod.API().Recall(ctx, uid, m.ID, reason)
			if err != nil {
				return nil, err
			}
			return map[string]any{"conv_id": res.ConvID, "seq": res.Seq, "status": res.Status}, nil
		},
		ImEdit: func(ctx context.Context, uid string, convID, seq int64, text string) (any, error) {
			m, err := msgRepo.GetMessageBySeq(ctx, convID, seq)
			if err != nil {
				return nil, err
			}
			if m == nil {
				return nil, errx.New(errx.CodeIMInvalidCursor, "目标消息不存在")
			}
			res, err := msgMod.API().Edit(ctx, uid, m.ID, text)
			if err != nil {
				return nil, err
			}
			return map[string]any{"conv_id": res.ConvID, "seq": res.Seq, "edit_version": res.EditVersion}, nil
		},
		// file_download（2026-12-16）：云盘文件本体取用口（file_list 只给元数据）。
		// 与 im_history 附件行同链（IssueClientTicket → canAccess 校验），Local
		// 形态的相对路径按 BBC_PUBLIC_BASE_URL 绝对化，与 im_history 一致
		FileTicket: func(ctx context.Context, tenantID int64, uid string, fileID int64) (any, error) {
			t, err := fileSvc.IssueClientTicket(ctx, tenantID, uid, fileID, "origin")
			if err != nil {
				return nil, err
			}
			url := t.URL
			if !strings.HasPrefix(url, "http") && cfg.PublicBaseURL != "" {
				url = strings.TrimRight(cfg.PublicBaseURL, "/") + url
			}
			return map[string]any{"url": url, "expires_in": t.ExpiresIn}, nil
		},
		// im_convs：会话列表（agent 反查 conv_id 的入口；query 在此过滤——
		// 服务端无对应参数，单聊对端名经 PeerUID 无名，暂按会话名+摘要包含匹配）
		ImConvs: func(ctx context.Context, uid string, query string) (any, error) {
			convs, err := msgMod.API().ListUserConversations(ctx, uid)
			if err != nil {
				return nil, err
			}
			if query != "" {
				q := strings.ToLower(query)
				out := convs[:0]
				for _, c := range convs {
					if strings.Contains(strings.ToLower(c.Name), q) ||
						strings.Contains(strings.ToLower(c.LastMsgDigest), q) ||
						strings.Contains(c.PeerUID, query) {
						out = append(out, c)
					}
				}
				convs = out
			}
			return map[string]any{"items": convs}, nil
		},
		// im_search：全局消息检索（仅本人可见会话；直映射 SearchParams）
		ImSearch: func(ctx context.Context, uid string, p mcpgw.ImSearchParams) (any, error) {
			return msgMod.API().SearchMessages(ctx, uid, messageapi.SearchParams{
				Keyword: p.Keyword, FromUID: p.FromUID, ConvID: p.ConvID, Type: p.Type,
				FromTS: p.FromTS, ToTS: p.ToTS, Cursor: p.Cursor, Limit: p.Limit,
			})
		},
		// doc_read：kb 文档详情+全文分块（kb_query 命中后的全文通道）
		DocRead: func(ctx context.Context, tenantID int64, uid string, docID int64) (any, error) {
			doc, err := kbSvc.GetDoc(ctx, tenantID, uid, docID)
			if err != nil {
				return nil, err
			}
			chunks, err := kbSvc.ListChunks(ctx, tenantID, uid, docID)
			if err != nil {
				return nil, err
			}
			return map[string]any{"doc": doc, "chunks": chunks}, nil
		},
		// doc_write（B2，D24「API 留给 AI」兑现）：新建文档直入 kb 域 ingest
		// 管线（空间可写校验 getSpaceFor writable=防线三）
		DocWrite: func(ctx context.Context, tenantID int64, uid string, spaceID, nodeID int64, title, format, content string) (any, error) {
			return kbSvc.IngestDoc(ctx, tenantID, uid, spaceID, nodeID, title, format, content, 0)
		},
		// group_create / group_invite（B4）：建群/拉人走 message 域主干
		//（成员校验/invite_policy/上限在域；type 固定 2 普通群——广播群不开放）
		GroupCreate: func(ctx context.Context, uid string, name string, memberIDs []string) (any, error) {
			return msgMod.API().CreateConversation(ctx, uid, messageapi.ConvCreatePayload{
				Type: 2, Name: name, MemberIDs: memberIDs,
			})
		},
		GroupInvite: func(ctx context.Context, uid string, convID int64, uids []string) error {
			return msgMod.API().AddMembers(ctx, uid, messageapi.MemberAddPayload{
				ConvID: messageapi.ConvID(strconv.FormatInt(convID, 10)), UIDs: uids,
			})
		},
		// kb_spaces / kb_nodes：知识库结构浏览（可见空间按 uid 过滤在域服务）
		KbSpaces: func(ctx context.Context, tenantID int64, uid string) (any, error) {
			return kbSvc.ListSpaces(ctx, tenantID, uid)
		},
		KbNodes: func(ctx context.Context, tenantID int64, uid string, spaceID, parentID int64) (any, error) {
			return kbSvc.ListNodes(ctx, tenantID, uid, spaceID, parentID)
		},
		// calendar_query：工作日历（month>0 裁单月；workdaySvc 后装配走回填闭包）
		CalendarQuery: func(ctx context.Context, tenantID int64, year, month int) (any, error) {
			return calendarQuery(ctx, tenantID, year, month)
		},
		// file_list：conv_id=0 我的云盘，>0 会话文件（成员校验在域服务）
		FileList: func(ctx context.Context, tenantID int64, uid string, convID int64) (any, error) {
			if convID > 0 {
				return fileSvc.ListByConv(ctx, tenantID, uid, convID)
			}
			return fileSvc.ListMine(ctx, tenantID, uid)
		},
		// presences：在线状态快照（观察者口径；gw 先于本网关装配）
		PresenceSnapshot: func() map[string]string {
			return gw.PresenceSnapshot()
		},
		Audit: func(_ context.Context, e mcpgw.AuditEntry) {
			log.Printf("[mcpgw] tool=%s tenant=%d subject=%s obo=%v act=%s ok=%v err=%s %dms",
				e.Tool, e.TenantID, e.Subject, e.OBO, e.Act, e.OK, e.ErrCode, e.Duration)
		},
	})
	mux.HandleFunc("POST /mcp/corp", mcpgwMod.API().HandleMCP)

	// ── 管理域（D10 阶段一务实版）──
	// 跨域聚合闭包注入（D02 §4：admin 域不横向依赖业务包）：
	//   org 计数/列表/状态 · hub 在线与踢线 · message 今日会话/消息 · kb 文档 · file 存储 ·
	//   auth 吊销（AI 用量聚合随服务端 AI 网关于 2026-12-06 退役——模型请求不再经服务端）
	orgAdmin := orgMod.AdminAPI()
	msgStats, _ := msgRepo.(messagerepo.StatsReader)    // Memory/Postgres 均实现（可选接口）
	kbStats, _ := kbRepo.(kbrepo.DocStatsReader)        // 同上
	fileStats, _ := fileRepo.(filerepo.FileStatsReader) // 同上
	// 管理员白名单（BBC_ADMIN_ACCOUNTS，empno 逗号分隔）：PG 模式 scopes 不落库时的判定兜底
	adminAccounts := []string{}
	for _, s := range strings.Split(envOr("BBC_ADMIN_ACCOUNTS", ""), ",") {
		if s = strings.TrimSpace(s); s != "" {
			adminAccounts = append(adminAccounts, s)
		}
	}
	if len(adminAccounts) > 0 {
		log.Printf("admin 白名单（BBC_ADMIN_ACCOUNTS）：%v", adminAccounts)
	}
	adminOpts := adminservice.Options{
		UsersTotal:     orgAdmin.CountUsers,
		OnlineNow:      func() int64 { return int64(hub.OnlineCount()) },
		KickUser:       hub.KickUser,
		RevokeSessions: func(ctx context.Context, userID string) error { return authAPI.Logout(ctx, userID, "", true) },
		// 用户删除链（2026-12-19）：OIDC 全吊销（web 会话+生态凭证——禁用链此前未挂，
		// 这里一并补上）+ 群主群清单 + 自动退全部群 + 用户态闸缓存失效
		RevokeOIDC: func(ctx context.Context, userID string) {
			if oidcRevokeOnPwd != nil {
				oidcRevokeOnPwd(ctx, userID)
			}
		},
		OwnedConvs: func(ctx context.Context, userID string) ([]orgapi.OwnedConv, error) {
			convs := msgMod.OwnedGroupConvs(ctx, userID)
			out := make([]orgapi.OwnedConv, 0, len(convs))
			for _, c := range convs {
				out = append(out, orgapi.OwnedConv{ID: c.ID, Name: c.Name})
			}
			return out, nil
		},
		LeaveAllConvs:     msgMod.LeaveAllConvs,
		OnUserStateChange: userState.Invalidate,
		ScopesOf:          scopesOf,
		AdminAccounts:     adminAccounts,
		// 平台超级管理员（2026-12-31）：超管身份落库/总览/守卫与交接口令二次验证
		ListSuperAdmins: func(ctx context.Context, tenantID int64) ([]orgapi.User, error) {
			return orgRepo.ListSuperAdmins(ctx, tenantID)
		},
		CountActiveSuperAdmins: orgRepo.CountActiveSuperAdmins,
		SetSuperAdmin:          orgRepo.SetSuperAdmin,
		VerifyPassword: func(ctx context.Context, userID, password string) bool {
			u, uerr := orgRepo.GetUser(ctx, userID)
			return uerr == nil && u != nil && authservice.VerifyPassword(u.PasswordHash, password)
		},
		NotifyUser: func(tenantID int64, userID string, event string, payload map[string]any) {
			hub.PushToUser(userID, gateway.NewPush(event, payload)) // perm.changed 单播（14 篇 §3.2）
		},
	}
	if msgStats != nil { // 可选接口断言失败（理论不发生）时对应指标降级为 0
		adminOpts.ConvsActiveSince = msgStats.CountActiveConvsSince
		adminOpts.MsgsSince = msgStats.CountMsgsSince
	}
	if kbStats != nil {
		adminOpts.KBDocs = kbStats.CountDocs
	}
	if fileStats != nil {
		adminOpts.FileBytes = fileStats.SumStorageBytes
	}
	// 角色仓储已随 auth 装配段前置（scopesOf 同源）；此处仅注入 admin 侧聚合口径
	// 公告仓储 + 广播闭包（PAD-15：org 活跃用户 → message 域全员通知 kind=announcement）
	var noticeStore adminrepo.NoticeRepo
	if pgPool != nil {
		noticeStore = adminrepo.NewPostgresNotices(pgPool)
	} else {
		noticeStore = adminrepo.NewMemoryNotices()
	}
	adminOpts.HashPassword = authservice.HashPassword
	// KB 空间总览（PAD-10）：kb repo 全量空间（绕过用户可见性）+ 逐空间文档计数
	// KB 治理写闭包（D8）：archived 即刻生效于检索/浏览（canRead 挡）；del 级联删
	adminOpts.KBGovern = func(ctx context.Context, tenantID, spaceID int64, archive, del bool) error {
		if del {
			return kbSvc.GovernDeleteSpace(ctx, tenantID, spaceID)
		}
		return kbSvc.GovernSetSpaceStatus(ctx, tenantID, spaceID, archive)
	}
	adminOpts.KBSpaces = func() []adminservice.KBSpaceClosure {
		spaces, err := kbRepo.ListSpaces(context.Background(), 1)
		if err != nil {
			return nil
		}
		out := make([]adminservice.KBSpaceClosure, 0, len(spaces))
		for _, sp := range spaces {
			docs, derr := kbRepo.ListDocsBySpace(context.Background(), 1, sp.ID)
			n := int64(0)
			if derr == nil {
				n = int64(len(docs))
			}
			out = append(out, adminservice.KBSpaceClosure{
				ID: sp.ID, OwnerID: sp.OwnerID, DocCount: n,
				Quota: sp.QuotaBytes, Used: sp.UsedBytes, Type: sp.SpaceType, Name: sp.Name,
				Status: sp.Status,
			})
		}
		return out
	}
	// Agent 计量聚合（PAD-14「活跃 Agent 用户」列表）随服务端 AI 网关于 2026-12-06 退役：
	// 数据源是网关的进程内计量快照，模型直连后恒空。
	adminOpts.CreateUser = func(ctx context.Context, u orgapi.User) (orgapi.User, error) {
		return orgRepo.CreateUser(ctx, u)
	}
	// 部门挂靠（2026-11-12 通讯录单建用户：建成即挂部门标主部门）
	adminOpts.AttachDeptMember = func(ctx context.Context, tenantID int64, userID string, deptID int64, isPrimary bool) error {
		return orgRepo.AttachUser(ctx, tenantID, userID, deptID, isPrimary)
	}
	// 组织存在预检（批量导入目标组织前置校验——user_dept 无外键，不预检会静默挂空；
	// 部门量小走 ListTree 全量树走查）
	adminOpts.DeptExists = func(ctx context.Context, tenantID, deptID int64) (bool, error) {
		tree, err := orgRepo.ListTree(ctx, tenantID)
		if err != nil {
			return false, err
		}
		var walk func(nodes []orgapi.DeptNode) bool
		walk = func(nodes []orgapi.DeptNode) bool {
			for _, n := range nodes {
				if n.ID == deptID || walk(n.Children) {
					return true
				}
			}
			return false
		}
		return walk(tree), nil
	}
	// 生成邮箱后缀（批量导入 工号@邮件域；与 /setup 首超管同源 BBC_MAIL_DOMAIN）
	adminOpts.MailDomain = cfg.MailDomain
	adminOpts.BroadcastNotice = func(ctx context.Context, tenantID int64, title, digest string) int {
		users, _, err := orgAdmin.ListUsers(ctx, orgapi.UserListFilter{TenantID: tenantID, Status: orgapi.UserStatusActive, Limit: 5000})
		if err != nil {
			log.Printf("[admin] 公告广播取用户失败: %v", err)
			return 0
		}
		ids := make([]string, 0, len(users))
		for _, u := range users {
			ids = append(ids, u.ID)
		}
		return msgMod.API().BroadcastNotice(ctx, tenantID, title, digest, ids)
	}
	// Agent 工具策略存储（D7；PG 优先，内存回退）
	var toolPolicyStore adminrepo.ToolPolicyRepo
	if pgPool != nil {
		toolPolicyStore = adminrepo.NewPostgresToolPolicies(pgPool)
	} else {
		toolPolicyStore = adminrepo.NewToolPolicyMemory()
	}
	adminMod := admin.NewModule(orgAdmin, orgMod.API(), adminStore, roleStore, noticeStore, adminOpts, toolPolicyStore)
	adminSvc := adminMod.API()
	// 自助注销断链回填（2026-12-19 批3）：与 admin DeleteUser 编排同一套闭包
	// （踢线+内部 refresh 吊销+OIDC 全吊销+退全部群；缓存失效由 Login 撤销链与
	// 管理端动作各自处理——此处提交后用户已下线，缓存 TTL 兜底即可）
	selfCancelBreakLinks = func(ctx context.Context, userID string) {
		if adminOpts.KickUser != nil {
			adminOpts.KickUser(userID)
		}
		if adminOpts.RevokeSessions != nil {
			_ = adminOpts.RevokeSessions(ctx, userID)
		}
		if adminOpts.RevokeOIDC != nil {
			adminOpts.RevokeOIDC(ctx, userID)
		}
		if adminOpts.LeaveAllConvs != nil {
			_, _ = adminOpts.LeaveAllConvs(ctx, userID)
		}
	}
	// 自助注销（2026-12-19 批3）：冷静期到期未撤销 → 批量转终态并断链。
	// 启动补一遍 + 每 30min 扫描（与配置的冷静期粒度比足够密；多副本重复扫描幂等——
	// UPDATE ... WHERE pending_cancel_at < now() 只命中一次）
	sweepExpiredCancels := func(reason string) {
		expired, err := orgRepo.ExpirePendingCancels(context.Background())
		if err != nil {
			log.Printf("[self-cancel] 到期扫描失败（%s）: %v", reason, err)
			return
		}
		for _, uid := range expired {
			if selfCancelBreakLinks != nil {
				selfCancelBreakLinks(context.Background(), uid)
			}
			log.Printf("[self-cancel] 冷静期到期转终态 uid=%s", uid)
		}
	}
	go func() {
		sweepExpiredCancels("启动补扫")
		t := time.NewTicker(30 * time.Minute)
		defer t.Stop()
		for range t.C {
			sweepExpiredCancels("定时")
		}
	}()
	// 自助注册（2026-11-12 用户裁决）：姓名+自设口令 → 工号自动生成（拼音基名+重名
	// 递增，复用管理端 SuggestEmpno 口径）；不挂部门=虚拟「未分组」（管理员后续调整）；
	// 注册成功回登录页自行登录（不自动签发——用户拍板）；单租户 v0.1=tenant 1
	mux.HandleFunc("POST /api/v1/auth/register", handleAuthRegister(orgRepo, roleStore, func(ctx context.Context, tenantID int64, name string, choices []int) (string, error) {
		sug, err := adminSvc.SuggestEmpnoReading(ctx, tenantID, name, choices, "")
		if err != nil {
			return "", err
		}
		return sug.Empno, nil
	}, cfg.MailDomain))
	// 工号/邮箱预览（2026-11-26 注册表单动态展示）：预登录公开只读——姓名防抖取「将分配」
	// 值（真实查重递增），预览不占用，注册瞬间以回执为准
	mux.HandleFunc("GET /api/v1/auth/empno-preview", handleAuthEmpnoPreview(adminSvc, cfg.MailDomain))
	// D9 回填：平台总闸（auth OBO 签发处；网关每请求拦截随网关退役）
	agentKillOn = adminSvc.AgentKillOn
	// 管理路由守卫（RBAC 阶段二）：auth → tenant → per-route 权限点判定。
	// 查库口径（有效权限点 = users 行内 ∪ role/user_role 聚合，03 篇 §4）——
	// 撤权即时生效；缺权限点 2001 CodePermPointDenied（2xxx→403）。
	// 白名单/裸码 "admin" 视为管理域全集（应急通道，HasPerm 内判定）。
	adminGuard := func(pass func(ctx context.Context, uid string) bool, denyMsg string) func(http.HandlerFunc) http.Handler {
		return func(h http.HandlerFunc) http.Handler {
			return httpx.Chain(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				uid, err := uidFrom(r)
				if err != nil {
					httpx.Fail(w, r, err)
					return
				}
				if !pass(r.Context(), uid) {
					httpx.Fail(w, r, errx.New(errx.CodePermPointDenied, denyMsg))
					return
				}
				h(w, r)
			}), httpx.AuthWithState(authAPI.Verify, userState.Gate()), httpx.Tenant)
		}
	}
	// requirePerm 单权限点守卫工厂（映射 D10 §1.3 / 12 篇 §6.1）
	requirePerm := func(code string) func(http.HandlerFunc) http.Handler {
		return adminGuard(func(ctx context.Context, uid string) bool {
			return adminSvc.HasPerm(ctx, httpx.TenantID(ctx), uid, code)
		}, "缺少权限点 "+code)
	}
	// requireAnyAdmin 任一 admin:*/platform:* 权限点（导航入口同款语义，12 篇 §3.2）
	requireAnyAdmin := adminGuard(func(ctx context.Context, uid string) bool {
		return adminSvc.IsAdmin(ctx, httpx.TenantID(ctx), uid)
	}, "需要管理员权限")
	// 工作日日历（D35）：用户只读同步（客户端定时任务）+ 管理端维护（12 月日历页）
	var workdayStore workdayrepo.Repo
	if pgPool != nil {
		workdayStore = workdayrepo.NewPostgres(pgPool)
	} else {
		workdayStore = workdayrepo.NewMemory()
	}
	workdaySvc := workday.NewModule(workdayservice.Options{
		Audit: adminSvc.RecordAudit, // 管理端写操作入 admin_audit_action
	}, workdayStore).API()
	// mcpgw calendar_query 回填（前置声明于网关装配处；month>0 裁单月）
	calendarQuery = func(ctx context.Context, tenantID int64, year, month int) (any, error) {
		dto, err := workdaySvc.Year(ctx, tenantID, year)
		if err != nil {
			return nil, err
		}
		if month > 0 {
			prefix := fmt.Sprintf("%04d-%02d", year, month)
			days := make([]workdayapi.DayDTO, 0, 31)
			for _, d := range dto.Days {
				if strings.HasPrefix(d.Date, prefix) {
					days = append(days, d)
				}
			}
			dto.Days = days
		}
		return dto, nil
	}
	mux.Handle("GET /api/v1/workday-calendar", authed(handleWorkdayYear(workdaySvc)))
	mux.Handle("GET /api/v1/admin/workday-calendar", requirePerm("admin:calendar:manage")(handleWorkdayYear(workdaySvc)))
	mux.Handle("PUT /api/v1/admin/workday-calendar/days", requirePerm("admin:calendar:manage")(handleWorkdayUpsert(workdaySvc)))
	mux.Handle("POST /api/v1/admin/workday-calendar/reset", requirePerm("admin:calendar:manage")(handleWorkdayReset(workdaySvc)))
	mux.Handle("POST /api/v1/admin/workday-calendar/import", requirePerm("admin:calendar:manage")(handleWorkdayImport(workdaySvc)))
	mux.Handle("GET /api/v1/admin/workday-calendar/export", requirePerm("admin:calendar:manage")(handleWorkdayExport(workdaySvc)))
	// 权限点字典（PAD-08 权限树数据源；admin:role:manage）
	mux.Handle("GET /api/v1/admin/perm-points", requirePerm("admin:role:manage")(handleAdminPermPoints()))
	// 当前用户权限摘要（03 篇 §7；perm.changed 后端侧重拉源；登录用户即可）
	mux.Handle("GET /api/v1/me/permissions", authed(func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		perms, err := adminSvc.MyPermPoints(r.Context(), httpx.TenantID(r.Context()), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"perms": perms})
	}))
	mux.Handle("GET /api/v1/admin/dashboard", requireAnyAdmin(handleAdminDashboard(adminSvc)))
	mux.Handle("GET /api/v1/admin/users", requirePerm("admin:user:manage")(handleAdminUsers(adminSvc)))
	// OIDC 客户端注册（D28 批次 Q1：生态应用 RP 凭证；一期只开 public client=PKCE-only）
	if oidcMod != nil {
		oidcMod.SetAudit(adminSvc.RecordAudit) // 管理写操作入 admin_audit_action（刪除等不可逆动作）
		mux.Handle("POST /api/v1/admin/oidc/clients", requirePerm("admin:app:publish")(oidcMod.HandleClientsCreate()))
		mux.Handle("GET /api/v1/admin/oidc/clients", requirePerm("admin:app:publish")(oidcMod.HandleClientsList()))
		mux.Handle("PATCH /api/v1/admin/oidc/clients/status", requirePerm("admin:app:publish")(oidcMod.HandleClientsStatus()))
		mux.Handle("PATCH /api/v1/admin/oidc/clients/{id}", requirePerm("admin:app:publish")(oidcMod.HandleClientsUpdate()))
		mux.Handle("DELETE /api/v1/admin/oidc/clients/{id}", requirePerm("admin:app:publish")(oidcMod.HandleClientsDelete()))
	}
	mux.Handle("PATCH /api/v1/admin/users/{id}", requirePerm("admin:user:manage")(handleAdminUserPatch(adminSvc)))
	mux.Handle("POST /api/v1/admin/users/{id}/disable", requirePerm("admin:user:manage")(handleAdminUserStatus(adminSvc, orgapi.UserStatusDisabled)))
	mux.Handle("POST /api/v1/admin/users/{id}/enable", requirePerm("admin:user:manage")(handleAdminUserStatus(adminSvc, orgapi.UserStatusActive)))
	// 用户删除/恢复（2026-12-19 拍板：删除前置=禁用满 7 天+群主清零；恢复回禁用态）
	mux.Handle("POST /api/v1/admin/users/{id}/delete", requirePerm("admin:user:manage")(handleAdminUserDelete(adminSvc)))
	mux.Handle("POST /api/v1/admin/users/{id}/restore", requirePerm("admin:user:manage")(handleAdminUserRestore(adminSvc)))
	mux.Handle("GET /api/v1/admin/policies/agent", requirePerm("admin:policy:manage")(handleAdminAgentPolicy(adminSvc)))
	// Agent 工具策略行级编辑（D7：PUT upsert/DELETE 回落默认；热更事件随 Agent 域阶段二）
	mux.Handle("PUT /api/v1/admin/policies/agent/tools", requirePerm("admin:policy:manage")(handleAdminUpdateToolPolicy(adminSvc)))
	mux.Handle("DELETE /api/v1/admin/policies/agent/tools/{subject}", requirePerm("admin:policy:manage")(handleAdminDeleteToolPolicy(adminSvc)))
	mux.Handle("GET /api/v1/admin/policies/sensitive-words", requirePerm("admin:policy:manage")(handleAdminListWords(adminSvc)))
	mux.Handle("POST /api/v1/admin/policies/sensitive-words", requirePerm("admin:policy:manage")(handleAdminAddWord(adminSvc)))
	mux.Handle("DELETE /api/v1/admin/policies/sensitive-words/{id}", requirePerm("admin:policy:manage")(handleAdminDeleteWord(adminSvc)))
	// 表情包治理（0022：公共集上下架/维护，随策略域权限点）
	mux.Handle("GET /api/v1/admin/stickers/sets", requirePerm("admin:policy:manage")(handleStickerAdminSets(stickerSvc)))
	mux.Handle("POST /api/v1/admin/stickers/sets", requirePerm("admin:policy:manage")(handleStickerCreatePublicSet(stickerSvc)))
	mux.Handle("POST /api/v1/admin/stickers/sets/{id}/items", requirePerm("admin:policy:manage")(handleStickerAddItem(stickerSvc, true)))
	mux.Handle("PATCH /api/v1/admin/stickers/sets/{id}/status", requirePerm("admin:policy:manage")(handleStickerSetStatus(stickerSvc)))
	mux.Handle("DELETE /api/v1/admin/stickers/sets/{id}", requirePerm("admin:policy:manage")(handleStickerRemoveSet(stickerSvc, true)))
	// 个人通用设置（users.settings JSONB）。2026-12-06 模型直连：AI 供应商治理与个人
	// BYOK 的 REST 随服务端网关整域退役（/api/v1/admin/ai/*、/api/v1/me/ai/*、
	// /api/v1/ai/providers/shared 不再注册；供应商配置只存客户端本机）
	registerMeSettingsRoutes(mux, pgPool, authed)
	mux.Handle("GET /api/v1/admin/audit", requirePerm("admin:audit:read")(handleAdminAudit(adminSvc)))
	// 角色与授权（PAD-08 角色编辑器）
	mux.Handle("GET /api/v1/admin/roles", requirePerm("admin:role:manage")(handleAdminListRoles(adminSvc)))
	mux.Handle("POST /api/v1/admin/roles", requirePerm("admin:role:manage")(handleAdminCreateRole(adminSvc)))
	mux.Handle("PATCH /api/v1/admin/roles/{id}", requirePerm("admin:role:manage")(handleAdminUpdateRole(adminSvc)))
	mux.Handle("DELETE /api/v1/admin/roles/{id}", requirePerm("admin:role:manage")(handleAdminDeleteRole(adminSvc)))
	mux.Handle("GET /api/v1/admin/users/{id}/grants", requirePerm("admin:role:assign")(handleAdminListGrants(adminSvc)))
	mux.Handle("POST /api/v1/admin/users/{id}/grants", requirePerm("admin:role:assign")(handleAdminGrantRole(adminSvc)))
	mux.Handle("DELETE /api/v1/admin/grants/{gid}", requirePerm("admin:role:assign")(handleAdminRevokeRole(adminSvc)))
	// 平台超级管理员与管理员管理（2026-12-31：管理员是身份不是账号）——
	// 超管管理只对超管开放（requireSuperAdmin；非超管即使持 admin:* 也看不到/动不了）
	requireSuperAdmin := adminGuard(func(ctx context.Context, uid string) bool {
		return adminSvc.IsSuperAdmin(ctx, httpx.TenantID(ctx), uid)
	}, "仅平台超级管理员可操作")
	// 总览对任何管理员可读（无超管时页面顶部告警 + 恢复指引；变更操作均只开放给超管）
	mux.Handle("GET /api/v1/admin/admins", requireAnyAdmin(handleAdminAdmins(adminSvc)))
	mux.Handle("POST /api/v1/admin/super-admins/transfer", requireSuperAdmin(handleSuperAdminTransfer(adminSvc)))
	// 平台公告（PAD-15）
	mux.Handle("GET /api/v1/admin/notices", requirePerm("admin:notice:publish")(handleAdminListNotices(adminSvc)))
	mux.Handle("POST /api/v1/admin/notices", requirePerm("admin:notice:publish")(handleAdminPublishNotice(adminSvc)))
	// 批量导入（PAD-06）
	mux.Handle("POST /api/v1/admin/users/import", requirePerm("admin:user:manage")(handleAdminImportUsers(adminSvc)))
	// 单建用户 + 工号建议（2026-11-12 通讯录合并页：组织树上直接开人，全拼建议可改）
	mux.Handle("POST /api/v1/admin/users", requirePerm("admin:user:manage")(handleAdminCreateUser(adminSvc)))
	mux.Handle("GET /api/v1/admin/users/empno-suggest", requirePerm("admin:user:manage")(handleAdminSuggestEmpno(adminSvc)))
	// Agent 治理（PAD-14）：只剩平台总闸。killswitch 收紧为 platform:agent:killswitch
	// 随平台运营角色落地（D12 阶段二）——阶段一单租户无平台运营，暂 requireAnyAdmin，登记。
	// 「活跃 Agent 用户」列表与按人撤销通道随服务端 AI 网关于 2026-12-06 退役（数据源
	// 是网关计量，模型直连后恒空）；要停用某人的 Agent 走用户禁用（令牌一并吊销+踢线）
	mux.Handle("GET /api/v1/admin/agent/killswitch", requireAnyAdmin(handleAdminAgentKillswitch(adminSvc, false)))
	mux.Handle("PUT /api/v1/admin/agent/killswitch", requireAnyAdmin(handleAdminAgentKillswitch(adminSvc, true)))
	// 组织树（PAD-04；orgRepo 直接实现 DeptTreeReaderWriter）
	mux.Handle("GET /api/v1/admin/org/tree", requirePerm("admin:org:manage")(handleDeptTree(orgRepo)))
	mux.Handle("POST /api/v1/admin/org/depts", requirePerm("admin:org:manage")(handleDeptCreate(orgRepo)))
	mux.Handle("PATCH /api/v1/admin/org/depts/{id}", requirePerm("admin:org:manage")(handleDeptRename(orgRepo)))
	mux.Handle("DELETE /api/v1/admin/org/depts/{id}", requirePerm("admin:org:manage")(handleDeptDelete(orgRepo)))
	// 部门成员管理（D10：user_dept 挂/卸/查——OrgTreePage 成员区）
	mux.Handle("GET /api/v1/admin/org/depts/{id}/members", requirePerm("admin:org:manage")(handleDeptMembers(orgRepo, orgMod.API())))
	mux.Handle("POST /api/v1/admin/org/depts/{id}/members", requirePerm("admin:org:manage")(handleDeptAttach(orgRepo)))
	mux.Handle("DELETE /api/v1/admin/org/depts/{id}/members/{uid}", requirePerm("admin:org:manage")(handleDeptDetach(orgRepo)))
	// 换部门（拖拽调整所属组织）：POST body {dept_id}——>0 调主部门，=0 移出全部部门
	mux.Handle("POST /api/v1/admin/org/users/{uid}/dept", requirePerm("admin:org:manage")(handleDeptMoveUser(orgRepo, orgMod.API())))
	// KB 治理（PAD-10；v0.1 只读总览）
	mux.Handle("GET /api/v1/admin/kb/spaces", requirePerm("admin:kb:govern")(handleAdminKBSpaces(adminSvc)))
	// KB 治理写操作（D8：停用/启用/删除；OQ-D10 deny 语义的 v0.1 落点=停用+过滤提示）
	mux.Handle("POST /api/v1/admin/kb/spaces/{id}/archive", requirePerm("admin:kb:govern")(handleAdminKBArchive(adminSvc)))
	mux.Handle("POST /api/v1/admin/kb/spaces/{id}/activate", requirePerm("admin:kb:govern")(handleAdminKBActivate(adminSvc)))
	mux.Handle("DELETE /api/v1/admin/kb/spaces/{id}", requirePerm("admin:kb:govern")(handleAdminKBDelete(adminSvc)))
	// 嵌入设置与向量重建（D24 §5.3：epoch/模型/维度/进度；跨维度重建=清空+ALTER 确认）
	mux.Handle("GET /api/v1/admin/kb/embedding", requirePerm("admin:kb:govern")(handleKBEmbeddingGet(kbSvc)))
	mux.Handle("POST /api/v1/admin/kb/embedding/rebuild", requirePerm("admin:kb:govern")(handleKBEmbeddingRebuild(kbSvc)))

	// WS 接入（14 篇 §2.1：token/did 走查询参数）
	mux.Handle("/ws/connect", http.HandlerFunc(gw.ServeWS))

	// ── 资源级 ACL（03 §4.4 第三层）：统一授权模型 + 管理 REST ──
	// dept/role 展开闭包：role 接 admin RoleRepo（user_role 表）；dept 展开
	// 接 orgRepo.ListUserDepts（user_dept 表）——部门授权（grant_type=2）对部门
	// 成员实时生效（D4/D5：kb dept 空间经授权管理放行，部门树默认授权随 D10 挂人）
	// mailACL 共享邮箱资源权限（aclSvc 装配于后段——声明前置+装配后回填）
	var mailACL = func(ctx context.Context, resourceType, resourceID string, userID string) int { return 0 }
	var aclRepo orgacl.Repo
	if pgPool != nil {
		aclRepo = orgacl.NewPostgres(pgPool)
	} else {
		aclRepo = orgacl.NewMemory()
	}
	aclSvc := orgacl.New(aclRepo, orgacl.ResolveOptions{
		DeptIDsOf: func(tenantID int64, userID string) []int64 {
			rows, err := orgRepo.ListUserDepts(context.Background(), tenantID, userID)
			if err != nil {
				return nil
			}
			ids := make([]int64, 0, len(rows))
			for _, r := range rows {
				ids = append(ids, r.DeptID)
			}
			return ids
		},
		RoleIDsOf: func(tenantID int64, userID string) []int64 {
			grants, err := roleStore.ListUserRoles(context.Background(), tenantID, userID)
			if err != nil {
				return nil
			}
			ids := make([]int64, 0, len(grants))
			for _, g := range grants {
				ids = append(ids, g.RoleID)
			}
			return ids
		},
	})
	// 共享邮箱 ACL 闭包回填（mail.shared）
	mailACL = func(ctx context.Context, resourceType, resourceID string, userID string) int {
		return aclSvc.Resolve(ctx, 1, resourceType, resourceID, userID)
	}
	// kb 空间 ACL/授权管理回填已随 D24 两维度收口移除（grants 废弃，隔离随成员制后置）
	mux.Handle("GET /api/v1/admin/acl", requireAnyAdmin(handleACLList(aclSvc)))
	mux.Handle("POST /api/v1/admin/acl", requireAnyAdmin(handleACLGrant(aclSvc)))
	mux.Handle("DELETE /api/v1/admin/acl/{id}", requireAnyAdmin(handleACLRevoke(aclSvc)))

	// ── 生态域首建（D14 §5/10 篇通道阶段一）：专家定义包分发 ──
	// 公司库（adminOnly 发布）/个人库（用户自建 usr.{uid}. 前缀归属）；
	// 公开只读=Agent 拉取端点（内网单租户口径，多租户外网部署时收紧，登记）
	var ecoRepoInst ecorepo.Repo
	if pgPool != nil {
		ecoRepoInst = ecorepo.NewPostgres(pgPool)
	} else {
		ecoRepoInst = ecorepo.NewMemory()
	}
	var ecoSkills ecorepo.SkillRepo
	if pgPool != nil {
		ecoSkills = ecorepo.NewPostgresSkills(pgPool)
	} else {
		ecoSkills = ecorepo.NewSkillMemory()
	}
	var ecoPlugins ecorepo.PluginRepo
	if pgPool != nil {
		ecoPlugins = ecorepo.NewPostgresPlugins(pgPool)
	} else {
		ecoPlugins = ecorepo.NewPluginMemory()
	}
	// D09 应用子域（apps/rollouts）2026-11-25 整域退役：路由/页面/四表全删
	ecoMod := eco.NewModule(ecoRepoInst, ecoSkills, ecoPlugins)
	ecoapi.RegisterUserRoutes(mux, authed, ecoMod.API())
	ecoapi.RegisterPublicRoutes(mux, ecoMod.API())
	ecoapi.RegisterAdminRoutes(mux, requirePerm("admin:app:publish"), ecoMod.API())

	// ── 邮件域（22 篇阶段一务实版）：内域收发 + 治理 REST ──
	// 邮件栈=进程内直投（docker-mailserver/auth-bridge/路径②随阶段二）；
	// 懒开户="登录即有邮箱"（user.offboarded 联动已随离职交接下线裁撤 2026-11-18）；
	// 跨域全闭包（D02 §4：不引 org/admin/auth 包）
	var mailRepoInst mailrepo.Repo
	if pgPool != nil {
		mailRepoInst = mailrepo.NewPostgres(pgPool)
	} else {
		mailRepoInst = mailrepo.NewMemory()
	}
	mailPush := gateway.UserPusher{Hub: hub} // mail.new 直推（瞬态不经 eventbus）
	mailMod := mail.NewModule(mailservice.Options{
		// 2026-11-18 收敛单源：懒开户默认域与 /setup 首超管/批量导入同走 cfg.MailDomain
		// （BBC_MAIL_DOMAIN，默认 bbc.io；原独立 envOr 兜底 corp.company.internal 退役）
		DefaultDomain: cfg.MailDomain,
		// 懒开户寻址：employee_no@默认域（22 §4.1 命名策略）
		UserEmployeeNo: func(tenantID int64, userID string) (string, error) {
			u, err := orgMod.API().GetUser(context.Background(), userID)
			if err != nil {
				return "", err
			}
			return u.EmployeeNo, nil
		},
		// 外发敏感词（04 篇库复用，热更闭包）
		SensitiveWords: func() []string {
			words, err := adminStore.EnabledSensitiveWords(context.Background(), 1)
			if err != nil {
				return nil
			}
			return words
		},
		// 应用专用密码（auth 域 PBKDF2 闭包；吊销即时=在线校验）
		HashPwd:   authservice.HashPassword,
		VerifyPwd: authservice.VerifyPassword,
		PushMail: func(userID string, payload any) {
			mailPush.PushUsers([]string{userID}, "mail.new", payload)
		},
		// 共享邮箱 ACL（mail.shared；前置函数变量+装配后回填——kb 同款）
		ACLPerm: func(ctx context.Context, resourceType, resourceID string, userID string) int {
			return mailACL(ctx, resourceType, resourceID, userID)
		},
	}, mailRepoInst)
	mailAPI = mailMod.API() // mcpgw 闭包引用回填（前置声明处）
	mailapi.RegisterRoutes(mux, authed, mailMod.API())
	mailapi.RegisterAdminRoutes(mux, requirePerm("admin:mail:govern"), mailMod.API())

	// 跨系统通知平台（D54）：连接器（外部系统）→ 路由（actors→uid/过滤）→ 投递（复用 notify 域）。
	// 跨域只用闭包（D02 §4）：integration 域不 import message 包，落卡经 EmitIntegration。
	var integrationRepoInst integrationrepo.Repo
	if pgPool != nil {
		integrationRepoInst = integrationrepo.NewPostgres(pgPool)
	} else {
		integrationRepoInst = integrationrepo.NewMemory()
	}
	integrationMod := integration.NewModule(integrationservice.Options{
		// 落通知卡：kind=integration（D54 决策 4），meta 列带 system/event_type/severity/scope/links
		// + D55 通用键 source_id / stale_secs / action（仅 analyze 时写）
		Notify: func(ctx context.Context, n integrationservice.Notice) error {
			links := make([]map[string]string, 0, len(n.Links))
			for _, l := range n.Links {
				links = append(links, map[string]string{"label": l.Label, "url": l.URL})
			}
			return msgMod.API().EmitIntegration(ctx, n.UserID, messageapi.IntegrationNotice{
				System: n.System, EventType: n.EventType, Severity: n.Severity,
				Scope: n.Scope, Links: links, DedupGroup: n.DedupGroup, EventID: n.EventID,
				Title: n.Title, Digest: n.Digest,
				SourceID: n.SourceID, StaleSecs: n.StaleSecs, Action: n.Action,
				ThreadKey: n.ThreadKey, OccurredAt: n.OccurredAt,
			})
		},
		// LookupExternal 留空（D54 §7.2）：P0 由用户填上游数字 ID；配上游只读账号后再接解析
		// IsAdmin 管理员看全部连接（分享模型：非管理员只看自己建的 + 分享给自己的）
		IsAdmin: func(ctx context.Context, tenantID int64, userID string) bool {
			return adminSvc.HasPerm(ctx, tenantID, userID, "admin:integration:manage")
		},
		// OrgLabel 通知中心「待处理的邀请」卡展示：邀请人姓名 + 被邀请部门名
		OrgLabel: func(ctx context.Context, tenantID int64, uid string, deptID int64) (string, string) {
			name := ""
			if uid != "" {
				if u, err := orgMod.DirectoryAPI().DirectoryUserByUID(ctx, tenantID, uid); err == nil {
					name = u.Name
				}
			}
			return name, orgMod.DirectoryAPI().DeptNameOf(ctx, tenantID, deptID)
		},
		// MyDeptChain 受众 dept:<id> 解析：直接部门 ∪ 祖先链——父部门的受众要能覆盖子部门成员
		MyDeptChain: func(ctx context.Context, tenantID int64, userID string) ([]int64, error) {
			ids, err := orgMod.DeptScopeAPI().UserDeptChainOf(ctx, tenantID, userID)
			if err != nil {
				return nil, err
			}
			out := make([]int64, 0, len(ids))
			for id := range ids {
				out = append(out, id)
			}
			return out, nil
		},
		// Audit 建源/轮换 secret/启停都落审计（谁配的、谁换的凭据事后查得到）
		Audit: func(ctx context.Context, tenantID int64, operatorID, action, target string, detail map[string]any) error {
			return adminSvc.RecordAudit(ctx, tenantID, operatorID, action, target, detail)
		},
	}, integrationRepoInst)
	integrationapi.RegisterRoutes(mux, authed, integrationMod.API())
	// 连接管理已并入用户端（分享模型：所有人都能建连接），不再挂 admin:integration:manage 门禁；
	// 管理员看全量/跨创建者管理由 Options.IsAdmin 在 service 层判定。

	// 客户端发布管理（D39）：管理后台上传→发布→/update/* 动态清单（pgPool nil=内存模式不可用）
	if pgPool != nil {
		var releasePresigner release.Presigner
		var releaseFetcher release.Fetcher
		if s3s, ok := fileStore.(*filestore.S3); ok {
			releasePresigner = s3s // Local 后端不支持直传票据（管理上传会提示需对象存储）
			releaseFetcher = s3s   // register 时拉回制品做验签/版本校验（0.1.5）
		}
		releaseMod := release.NewModule(pgPool, release.Options{
			PublicBase:       cfg.PublicBaseURL,                   // 优先对外基址：接入层 $host 透传剥端口，清单直链落 80 被拒（2026-12-01）
			ObjectPublicBase: envOr("BBC_S3_PUBLIC_ENDPOINT", ""), // /update/releases/ 302 兜底（无接入层形态）
			UpdaterPubkey:    envOr("BBC_UPDATER_PUBKEY", ""),     // 空=register 跳过验签（仅告警日志）
		}, releasePresigner, releaseFetcher,
			func(ctx context.Context, action, target string) {
				_ = adminSvc.RecordAudit(ctx, bbcpg.DefaultTenantID, httpx.Claims(ctx).Subject, action, target, nil) // sub 直通（uuid v7）
			})
		releaseMod.RegisterPublicRoutes(mux)
		releaseMod.RegisterAdminRoutes(mux, requirePerm("admin:release:manage"))
	}

	// 全局中间件链（D02 §6 固定顺序：trace→recovery→access-log→rate-limit→…）
	limiter := httpx.NewLimiter(50, 100) // 阶段一按 IP；三档（租户/用户/Agent）阶段二接 Redis
	// 开发态跨域（vite 5173）+ 桌面端生产包（Tauri webview 页面 origin：
	// macOS=tauri://localhost、Windows/Linux=http://tauri.localhost——页面与 API
	// 服务器必跨源，webview 拦无 CORS 头的响应；首版真机装机实测暴露）
	corsOrigins := strings.Split(envOr("BBC_CORS_ORIGINS",
		"http://localhost:5173,tauri://localhost,http://tauri.localhost"), ",")
	handler := httpx.Chain(mux,
		httpx.Trace,
		httpx.Recovery,
		httpx.CORS(corsOrigins),
		httpx.AccessLog,
		httpx.RateLimit(limiter, httpx.ClientIP),
	)

	srv := &http.Server{Addr: cfg.HTTPAddr, Handler: handler, ReadHeaderTimeout: 5 * time.Second}
	go func() {
		log.Printf("bbc-server(阶段一) 监听 %s | WS: /ws/connect | 健康检查: /healthz", cfg.HTTPAddr)
		if err := srv.ListenAndServe(); err != nil && err != http.ErrServerClosed {
			log.Fatalf("listen: %v", err)
		}
	}()

	// 优雅退出
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	<-ctx.Done()
	shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := srv.Shutdown(shutdownCtx); err != nil {
		log.Printf("shutdown: %v", err)
	}
	log.Println("bye")
}

// ── REST handlers（薄壳：解码 → 调 api → 统一响应包） ──

func decodeJSON(r *http.Request, v any) error {
	dec := json.NewDecoder(io.LimitReader(r.Body, 1<<20))
	if err := dec.Decode(v); err != nil {
		return errx.New(errx.CodeBadRequest, "请求体非法")
	}
	return nil
}

// handleAuthUserSearch 登录页搜人（预登录公开：工号/姓名/拼音全拼/首字母模糊 +
// 工号升序 cursor 翻页；搜索态与翻页可叠加——q 与 cursor 同时透传）
func handleAuthUserSearch(svc *orgservice.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query().Get("q")
		cursor := r.URL.Query().Get("cursor")
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		items, next, err := svc.UserDirectorySearch(r.Context(), 1, q, cursor, limit)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "用户检索失败"))
			return
		}
		httpx.OK(w, r, map[string]any{"items": items, "next_cursor": next})
	}
}

// handleOrgDirectoryUsers 用户面通讯录检索（登录后）：q/dept_id/ungrouped/cursor/limit，
// 返回含 uid 行（DirectoryUser）；口径同登录页搜人 + 部门/未分组过滤
func handleOrgDirectoryUsers(svc *orgservice.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query().Get("q")
		cursor := r.URL.Query().Get("cursor")
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		deptID, _ := strconv.ParseInt(r.URL.Query().Get("dept_id"), 10, 64)
		ungrouped := r.URL.Query().Get("ungrouped") == "1"
		items, next, err := svc.DirectoryUsers(r.Context(), httpx.TenantID(r.Context()), orgservice.DirectoryFilter{
			Q: q, DeptID: deptID, Ungrouped: ungrouped, Cursor: cursor, Limit: limit,
		})
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "通讯录检索失败"))
			return
		}
		httpx.OK(w, r, map[string]any{"items": items, "next_cursor": next})
	}
}

// handleAuthRegister 自助注册（预登录公开）：姓名+口令 → 工号自动生成后落库；
// 可选 readings=多音字读音选择（工号预览候选选择器回传，nil=默认读音——姓氏表
// 优先于字典序，2026-12-24）；口令规则与改密一致（≥8 位且含字母与数字，03 篇 §5）；
// 自设口令不置首登强制改密；邮箱=工号@BBC_MAIL_DOMAIN 自动生成（与批量导入/单建同
// 口径；OIDC email claim 依赖非空邮箱——空邮箱用户过不了 phebs 类 RP 的 verified
// email 校验）；成功返回工号+邮箱（前端展示后回登录页，不签发 token——用户拍板）；
// 建号成功后自动挂内置「普通成员」角色（2026-12-27：PG 不落 line Scopes，无角色即无
// 有效权限点 → Agent 票无 scope）。
func handleAuthRegister(users orgrepo.Repo, roles adminrepo.RoleRepo, suggest func(ctx context.Context, tenantID int64, name string, choices []int) (string, error), mailDomain string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		// 空系统防占位：首个用户必须走 /setup 向导建管理员——否则自助注册会占住
		// 「租户内已有用户」条件，把 bootstrap 永久关闭（1014）锁死管理面
		if n, err := users.CountUsers(r.Context(), 1); err == nil && n == 0 {
			httpx.Fail(w, r, errx.New(errx.CodeAuthSetupDone, "系统未初始化，请先完成初始化向导"))
			return
		}
		var req struct {
			DisplayName string `json:"display_name"`
			Password    string `json:"password"`
			// Readings 多音字读音选择（工号预览候选选择器回传；nil/空=默认读音）
			Readings []int `json:"readings,omitempty"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		name := strings.TrimSpace(req.DisplayName)
		if name == "" || len([]rune(name)) > 50 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "姓名非法（非空 ≤50 字）"))
			return
		}
		if len(req.Password) < 8 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "密码至少 8 位"))
			return
		}
		hasLetter, hasDigit := false, false
		for _, c := range req.Password {
			if unicode.IsLetter(c) {
				hasLetter = true
			}
			if unicode.IsDigit(c) {
				hasDigit = true
			}
		}
		if !hasLetter || !hasDigit {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "密码须同时包含字母与数字"))
			return
		}
		empno, err := suggest(r.Context(), 1, name, req.Readings)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		email := empno + "@" + mailDomain
		hash, err := authservice.HashPassword(req.Password)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "密码哈希失败"))
			return
		}
		created, err := users.CreateUser(r.Context(), orgapi.User{
			TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: empno, DisplayName: name,
			Email: email, PasswordHash: hash, Status: orgapi.UserStatusActive,
			// 行内 Scopes 仅内存模式生效（PG 不落库）——PG 走下一行的默认角色授权
			Scopes: []string{"im:message:send"},
		})
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "注册失败："+err.Error()))
			return
		}
		grantBuiltinRole(r.Context(), roles, created.ID, builtinRoleMember) // 新号基础权限（D12 §2.5）
		log.Printf("auth register: 自助注册成功（工号=%s 邮箱=%s 租户=1，未分组待管理员调整；已授普通成员角色）", empno, email)
		httpx.OK(w, r, map[string]any{"employee_no": empno, "email": email})
	}
}

// handleAuthEmpnoPreview 工号/邮箱预览（预登录公开、只读无写径；2026-11-26 注册表单
// 动态展示）：输入姓名防抖拉取「将分配」的工号与邮箱——复用 SuggestEmpno（拼音基名
// +查重两位递增）与注册同一条路径，重名场景预览即真实值。预览仅供参考不占用：并发
// 注册同名窗口以注册回执为准；生僻字/超 99 同名透出错误由前端降级占位。
// readings=多音字读音选择（候选选择器回传，nil=默认读音）；响应带 chars 候选供前端
// 渲染每个多音字的读音选择器（2026-12-24）。单租户 v0.1=tenant 1（与 handleAuthRegister 同口径）。
func handleAuthEmpnoPreview(svc adminapi.AdminService, mailDomain string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		name := strings.TrimSpace(r.URL.Query().Get("name"))
		if name == "" || len([]rune(name)) > 50 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "姓名非法（非空 ≤50 字）"))
			return
		}
		choices := parseReadings(r.URL.Query()["readings"])
		sug, err := svc.SuggestEmpnoReading(r.Context(), 1, name, choices, "")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{
			"employee_no": sug.Empno, "email": sug.Empno + "@" + mailDomain, "chars": sug.Chars,
		})
	}
}

// parseReadings 查询串 readings=0&readings=1 → []int{0,1}（多音字读音选择下标；
// 非数字项跳过——只读预览端点，非法值不报错回退默认）
func parseReadings(vals []string) []int {
	var out []int
	for _, v := range vals {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			out = append(out, n)
		}
	}
	return out
}

func handleLogin(svc authapi.AuthService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req authapi.LoginReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		pair, err := svc.Login(r.Context(), req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, pair)
	}
}

func handleRefresh(svc authapi.AuthService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req authapi.RefreshReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		pair, err := svc.Refresh(r.Context(), req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, pair)
	}
}

// ── setup 初始化向导（16 篇 §2.2 Web 化：开源产品式开箱引导） ──
// 判定口径：默认租户（阶段一 tenant=1）users 计数 >0 即已初始化。向导只在
// 空库窗口期开放：首户建成即永久关闭（1014）。安全边界：端点免认证，暴露面
// 仅为"布尔状态 + 建首户"，不泄露用户数；抢注窗口 = 部署完成到管理员提交的
// 时间差，内部部署（compose/helm 内网）可接受——与 CLI bootstrap 同口径。

type setupBootstrapReq struct {
	// Token 首次初始化一次性凭证（服务端日志打印/ BBC_SETUP_TOKEN；空库期有效）
	Token       string `json:"token"`
	EmployeeNo  string `json:"employee_no"`  // 必填（个人登录账号，不再默认 admin）
	DisplayName string `json:"display_name"` // 必填（真名）
	Password    string `json:"password"`
}

// handlePublicConfig 公开配置快照（免认证；登录/注册页展示所需的最小部署期配置）。
// 部署期定值、启动后恒定的只读快照——非运行时可切换，客户端无任何修改入口
// handlePublicConfig 公开配置快照（免认证；登录/注册页展示所需的最小部署期配置）。
// self_cancel_enabled：客户端设置页「注销账号」入口显隐（2026-12-19 批3，默认关）
func handlePublicConfig(mailDomain string, selfCancelEnabled bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		httpx.OK(w, r, map[string]any{"mail_domain": mailDomain, "self_cancel_enabled": selfCancelEnabled})
	}
}

// handleSetupStatus 初始化状态（免认证；仅回布尔）
func handleSetupStatus(orgs orgrepo.Repo) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		n, err := orgs.CountUsers(r.Context(), bbcpg.DefaultTenantID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]bool{"initialized": n > 0})
	}
}

// setupAdvisoryKey 初始化引导互斥的 advisory lock 键（"bbcsetup" ASCII hex，正 int64）
const setupAdvisoryKey int64 = 0x6262777365747570

// setupGate 初始化引导互斥：收两笔并发 bootstrap 在 CountUsers 空检查的双写
// 窗口内同时建户。进程内 sync.Mutex 收同实例 goroutine 并发；PG 模式叠加会话级
// advisory lock 收跨实例并发（compose app×2）；持有连接的进程崩溃时 PG 随会话
// 断开自动释放，无死锁悬挂。
type setupGate struct {
	mu   sync.Mutex
	pool *pgxpool.Pool // nil=内存模式（单实例，进程内锁已足）
}

func newSetupGate(pool *pgxpool.Pool) *setupGate { return &setupGate{pool: pool} }

// Lock 获取互斥，返回解锁函数。advisory unlock 用独立 ctx：请求 ctx 已取消也
// 必须释放，否则连接带锁归还池，后续初始化请求全部排队悬挂。
func (g *setupGate) Lock(ctx context.Context) (func(), error) {
	g.mu.Lock()
	if g.pool == nil {
		return func() { g.mu.Unlock() }, nil
	}
	conn, err := g.pool.Acquire(ctx)
	if err != nil {
		g.mu.Unlock()
		return nil, err
	}
	if _, err := conn.Exec(ctx, "SELECT pg_advisory_lock($1)", setupAdvisoryKey); err != nil {
		conn.Release()
		g.mu.Unlock()
		return nil, err
	}
	return func() {
		_, _ = conn.Exec(context.Background(), "SELECT pg_advisory_unlock($1)", setupAdvisoryKey)
		conn.Release()
		g.mu.Unlock()
	}, nil
}

// handleSetupBootstrap 建首位平台超级管理员（仅空租户 + 一次性初始化凭证可用）。
// 2026-12-31 拍板「管理员是身份不是账号」：建的是负责人的个人账号（工号/姓名必填，
// 不再默认 admin/平台管理员），身份直接落 users.is_super_admin（来源 init）——
// 不挂角色（超管有效权限点由 main.scopesOf 补 admin 通配）。前端成功后自动走 /auth/login。
// 并发互斥：setupGate（进程内 + advisory lock）包住"空检查→建户"全程；
// 同工号另有 UK(tenant,empno) 兜底。
func handleSetupBootstrap(orgs orgrepo.Repo, gate *setupGate, cred *setupCredential, mailDomain string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req setupBootstrapReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		ctx := r.Context()
		unlock, err := gate.Lock(ctx)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		defer unlock()
		n, err := orgs.CountUsers(ctx, bbcpg.DefaultTenantID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if n > 0 {
			httpx.Fail(w, r, errx.New(errx.CodeAuthSetupDone, "系统已初始化，引导已关闭"))
			return
		}
		// 一次性初始化凭证（空库期唯一入口：证明操作者是部署者，而不是先到的人）
		if cred == nil || !cred.verify(req.Token) {
			httpx.Fail(w, r, errx.New(errx.CodeAuthSetupTokenInvalid, "初始化凭证无效（凭证见服务端启动日志，或用环境变量 BBC_SETUP_TOKEN 指定）"))
			return
		}
		req.EmployeeNo = strings.TrimSpace(req.EmployeeNo)
		req.DisplayName = strings.TrimSpace(req.DisplayName)
		if req.EmployeeNo == "" || req.DisplayName == "" {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请填写姓名与个人登录账号（用自己的工号，不再建共享 admin 号）"))
			return
		}
		if len(req.EmployeeNo) > 64 || len(req.DisplayName) > 64 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "工号/姓名 ≤64 字"))
			return
		}
		if len(req.Password) < 8 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "口令至少 8 位"))
			return
		}
		hash, err := authservice.HashPassword(req.Password)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		created, err := orgs.CreateUser(ctx, orgapi.User{
			TenantID: bbcpg.DefaultTenantID, Type: orgapi.UserTypeHuman,
			EmployeeNo: req.EmployeeNo, DisplayName: req.DisplayName,
			Email: req.EmployeeNo + "@" + mailDomain, PasswordHash: hash, Status: orgapi.UserStatusActive,
		})
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		// 首位平台超级管理员（来源 init；受保护身份，不挂角色）
		if err := orgs.SetSuperAdmin(ctx, bbcpg.DefaultTenantID, created.ID, true, orgapi.SuperAdminSourceInit); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"uid": created.ID, "employee_no": req.EmployeeNo})
	}
}

type logoutReq struct {
	DID string `json:"did"`
	All bool   `json:"all"`
}

func handleLogout(svc authapi.AuthService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		claims := httpx.Claims(r.Context())
		var req logoutReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.Logout(r.Context(), claims.Subject, req.DID, req.All); err != nil { // sub 直通（uuid v7）
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleOBO(svc authapi.AuthService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		claims := httpx.Claims(r.Context())
		var req authapi.OBOReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := uuid.Validate(claims.Subject); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeAuthTokenRevoked, "sub 非法"))
			return
		}
		tickets, err := svc.IssueOBO(r.Context(), claims.Subject, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"tokens": tickets})
	}
}

func handleMe(w http.ResponseWriter, r *http.Request) {
	c := httpx.Claims(r.Context())
	resp := map[string]any{
		"sub":    c.Subject,
		"tenant": c.TenantID,
		"scope":  c.Scope,
		"did":    c.DeviceID,
		"obo":    c.IsOBO(),
	}
	httpx.OK(w, r, resp)
}

func envOr(key, def string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return def
}

// handleListConvs 会话列表（API-IM-02：filter 阶段二接 user_conv_state 过滤）
func handleListConvs(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		claims := httpx.Claims(r.Context())
		if err := uuid.Validate(claims.Subject); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "身份非法"))
			return
		}
		convs, err := svc.ListUserConversations(r.Context(), claims.Subject)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": convs, "has_more": false})
	}
}

func handleListMessages(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		convID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "会话 ID 非法"))
			return
		}
		// TODO(阶段二)：成员权限校验（非成员拒 3001）
		after, _ := strconv.ParseInt(r.URL.Query().Get("after"), 10, 64)
		before, _ := strconv.ParseInt(r.URL.Query().Get("before"), 10, 64)
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		// order=-seq（缺省）：最新 N 条首屏；after/before 补洞走升序区间（D03 API-IM-04）
		var (
			msgs []messageapi.Message
			gerr error
		)
		if after == 0 && before == 0 && r.URL.Query().Get("order") != "seq" {
			msgs, gerr = svc.ListMessagesLatest(r.Context(), convID, limit)
		} else {
			msgs, gerr = svc.ListMessages(r.Context(), convID, after, before, limit)
		}
		if gerr != nil {
			httpx.Fail(w, r, gerr)
			return
		}
		httpx.OK(w, r, map[string]any{"items": msgs, "has_more": false})
	}
}

// handleConvDetail 会话详情（API-IM-03：conversation 全字段 + group_setting + my + 成员概要）
func handleConvDetail(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		convID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || convID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "会话 ID 非法"))
			return
		}
		detail, err := svc.GetConvDetail(r.Context(), uid, convID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, detail)
	}
}

// handleConvMembers 成员列表（API-IM-05 简版：在群成员含 role/mute_until；分页/role 过滤阶段二）
func handleConvMembers(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		convID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || convID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "会话 ID 非法"))
			return
		}
		members, err := svc.ListMembers(r.Context(), uid, convID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": members, "has_more": false})
	}
}

// handleConvReceipts 已读回执面板（API-IM-06：?seq=被查询消息）
func handleConvReceipts(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		convID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || convID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "会话 ID 非法"))
			return
		}
		seq, err := strconv.ParseInt(r.URL.Query().Get("seq"), 10, 64)
		if err != nil || seq <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "seq 非法"))
			return
		}
		panel, err := svc.ListReceiptPanel(r.Context(), uid, convID, seq)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, panel)
	}
}

// ── 表情包 REST（0022 自定义表情包）──

type stickerSetReq struct {
	Name string `json:"name"`
}

type stickerItemReq struct {
	SetID  string `json:"set_id"`
	FileID string `json:"file_id"`
	Name   string `json:"name"`
}

type stickerStatusReq struct {
	Status int `json:"status"`
}

// stickerUID 路由通用：uid + path id 解析
func stickerUID(r *http.Request, key string) (uid string, id int64, err error) {
	uid, err = uidFrom(r)
	if err != nil {
		return
	}
	id, err = strconv.ParseInt(r.PathValue(key), 10, 64)
	if err != nil || id <= 0 {
		err = errx.New(errx.CodeBadRequest, "ID 非法")
	}
	return
}

func handleStickerLibrary(svc stickerapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		lib, err := svc.Library(r.Context(), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, lib)
	}
}

func handleStickerCreateSet(svc stickerapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req stickerSetReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		set, err := svc.CreateSet(r.Context(), uid, req.Name)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, set)
	}
}

func handleStickerCreatePublicSet(svc stickerapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req stickerSetReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		set, err := svc.CreatePublicSet(r.Context(), uid, req.Name)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, set)
	}
}

func handleStickerAddItem(svc stickerapi.Service, allowPublic bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req stickerItemReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		setID, err1 := strconv.ParseInt(req.SetID, 10, 64)
		fileID, err2 := strconv.ParseInt(req.FileID, 10, 64)
		if err1 != nil || err2 != nil || setID <= 0 || fileID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "set_id/file_id 非法"))
			return
		}
		item, err := svc.AddItem(r.Context(), uid, setID, fileID, req.Name, allowPublic)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, item)
	}
}

func handleStickerRemoveItem(svc stickerapi.Service, allowPublic bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, itemID, err := stickerUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.RemoveItem(r.Context(), uid, itemID, allowPublic); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleStickerRemoveSet(svc stickerapi.Service, allowPublic bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, setID, err := stickerUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.RemoveSet(r.Context(), uid, setID, allowPublic); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleStickerSetStatus(svc stickerapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		_, setID, err := stickerUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req stickerStatusReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.SetPublicStatus(r.Context(), setID, req.Status); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

// handleStickerAdminSets 管理端全量公共集（含下架）
func handleStickerAdminSets(svc stickerapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		sets, err := svc.AdminLibrary(r.Context())
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": sets})
	}
}

// handleRecallMessage 撤回（D03 API-IM-07）
func handleRecallMessage(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		msgID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || msgID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "消息 ID 非法"))
			return
		}
		var req struct {
			Reason string `json:"reason"`
		}
		_ = decodeJSON(r, &req) // body 可空
		res, err := svc.Recall(r.Context(), uid, msgID, req.Reason)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleEditMessage 编辑（D03 API-IM-08：body.text）
func handleEditMessage(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		msgID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || msgID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "消息 ID 非法"))
			return
		}
		var req struct {
			Body struct {
				Text string `json:"text"`
			} `json:"body"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.Edit(r.Context(), uid, msgID, req.Body.Text)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleAgentCardUpdate 内嵌 Agent 卡阶段更新（D18 §4.2：body 原样透传，
// 读 raw 字节避开 decodeJSON 结构假设——卡片体对服务端不透明）
func handleAgentCardUpdate(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		msgID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || msgID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "消息 ID 非法"))
			return
		}
		raw, err := io.ReadAll(io.LimitReader(r.Body, 1<<20))
		if err != nil || len(raw) == 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "卡片体必填"))
			return
		}
		if err := svc.UpdateAgentCard(r.Context(), uid, msgID, json.RawMessage(raw)); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"updated": true})
	}
}

// handleForward 转发（D03 API-IM-09）
func handleForward(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req messageapi.ForwardPayload
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.Forward(r.Context(), uid, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleConvState 置顶/免打扰/草稿（D03 API-IM-13）
func handleConvState(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		convID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || convID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "会话 ID 非法"))
			return
		}
		var patch messageapi.ConvStatePatch
		if err := decodeJSON(r, &patch); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.UpdateConvState(r.Context(), uid, convID, patch)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleSync 增量同步（API-IM-01：GET ?cursors={"1":10}&limit=100）
func handleSync(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		raw := r.URL.Query().Get("cursors")
		cursors := map[string]int64{}
		if raw != "" {
			if err := json.Unmarshal([]byte(raw), &cursors); err != nil {
				httpx.Fail(w, r, errx.New(errx.CodeIMInvalidCursor, "cursors 非法 JSON"))
				return
			}
		}
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		res, err := svc.Sync(r.Context(), uid, cursors, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// uidFrom 从 auth claims 取 uid（REST 壳统一入口）。
// 2026-11-30 用户 id 切 UUIDv7：sub 直通字符串（uuid 格式校验防脏值进 uuid 列）
func uidFrom(r *http.Request) (string, error) {
	claims := httpx.Claims(r.Context())
	uid := claims.Subject
	if err := uuid.Validate(uid); err != nil {
		return "", errx.New(errx.CodeBadRequest, "身份非法")
	}
	return uid, nil
}

// ── 搜索与收藏 REST 壳（D03 §3.7 PIM-07 / §3.8 PIM-08）──

// msgIDFrom 路径消息 ID 解析（收藏/取消收藏共用）
func msgIDFrom(r *http.Request) (int64, error) {
	id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil || id <= 0 {
		return 0, errx.New(errx.CodeBadRequest, "消息 ID 非法")
	}
	return id, nil
}

// handleFavoriteMessage 收藏（API-IM-10 POST：幂等 UK；上限 1000→3022）
func handleFavoriteMessage(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		msgID, err := msgIDFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.Favorite(r.Context(), uid, msgID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleUnfavoriteMessage 取消收藏（API-IM-10 DELETE：幂等 no-op，响应 {}）
func handleUnfavoriteMessage(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		msgID, err := msgIDFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.Unfavorite(r.Context(), uid, msgID); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

// handleListFavorites 收藏列表（API-IM-11：cursor/limit/type；type=消息类型过滤）
func handleListFavorites(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		cursor, _ := strconv.ParseInt(r.URL.Query().Get("cursor"), 10, 64)
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		res, err := svc.ListFavorites(r.Context(), uid, r.URL.Query().Get("type"), cursor, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleSearchMessages 服务端态搜索（API-IM-12：keyword 必填；
// from_uid/conv_id/type/from_ts/to_ts/cursor/limit 过滤器 AND 组合）
func handleSearchMessages(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		q := r.URL.Query()
		fromUID := q.Get("from_uid") // 用户 id=uuid 串直通（空=不过滤）
		convID, _ := strconv.ParseInt(q.Get("conv_id"), 10, 64)
		fromTS, _ := strconv.ParseInt(q.Get("from_ts"), 10, 64)
		toTS, _ := strconv.ParseInt(q.Get("to_ts"), 10, 64)
		cursor, _ := strconv.ParseInt(q.Get("cursor"), 10, 64)
		limit, _ := strconv.Atoi(q.Get("limit"))
		res, err := svc.SearchMessages(r.Context(), uid, messageapi.SearchParams{
			Keyword: q.Get("keyword"), FromUID: fromUID, ConvID: convID, Type: q.Get("type"),
			FromTS: fromTS, ToTS: toTS, Cursor: cursor, Limit: limit,
		})
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// ── 通知中心 REST 壳（D03 §3.9 PIM-09）──

// handleListNotifications 通知列表（API-IM-14：kind 分组 + unread_only + cursor 翻页）
func handleListNotifications(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		q := r.URL.Query()
		cursor, _ := strconv.ParseInt(q.Get("cursor"), 10, 64)
		limit, _ := strconv.Atoi(q.Get("limit"))
		res, err := svc.ListNotifications(r.Context(), uid, q.Get("kind"), q.Get("unread_only") == "1" || q.Get("unread_only") == "true", cursor, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleNotificationsRead 已读（POST：{ids?:[], all?:bool}——ids 单条/多条，all 全部）
func handleNotificationsRead(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req messageapi.NotificationReadPayload
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.MarkNotificationsRead(r.Context(), uid, req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{})
	}
}

// handleUnreadNotificationCount 未读计数（红点数据源；端内 99+ 封顶）
func handleUnreadNotificationCount(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.UnreadNotificationCount(r.Context(), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleReportAgentTask Agent 任务终态上报（14 篇 §3.3，OQ-C32：宿主→notify 域；
// uid 恒取 token sub，body 不接受越权指定接收人；幂等键 run_id+status，重试安全）
func handleReportAgentTask(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req messageapi.AgentTaskReportPayload
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.ReportAgentTask(r.Context(), uid, req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{})
	}
}

// ── 文件 REST 壳（D06 阶段一务实版）──

// handleFileUpload multipart 直传：file + 可选 conv_id（单请求 ≤20MB，无分片）
func handleFileUpload(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		tenant := httpx.TenantID(r.Context())
		// MaxBytesReader 前置兜底（正文超限快速失败；service 内流式判定为权威 4009）
		r.Body = http.MaxBytesReader(w, r.Body, 32<<20)
		mr, err := r.MultipartReader()
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "multipart 请求非法"))
			return
		}
		// multipart part 只能在遍历期间读取（NextPart 会耗尽上一 part）：
		// file part 先转存 OS 临时文件，遍历结束后再流式交给 service
		var (
			tmpFile     *os.File
			fileName    string
			contentType string
			convID      int64
			gotFile     bool
		)
		cleanup := func() {
			if tmpFile != nil {
				tmpFile.Close()
				os.Remove(tmpFile.Name())
			}
		}
		defer cleanup()
		for {
			part, perr := mr.NextPart()
			if perr == io.EOF {
				break
			}
			if perr != nil {
				httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "multipart 解析失败"))
				return
			}
			switch part.FormName() {
			case "file":
				if !gotFile { // 多文件只取首个（D06 §3.3 多文件逐张成消息由端侧拆分）
					tmp, terr := os.CreateTemp("", "bbc-upload-*")
					if terr != nil {
						httpx.Fail(w, r, errx.New(errx.CodeInternal, "临时文件创建失败"))
						return
					}
					if _, cerr := io.Copy(tmp, part); cerr != nil { // 32MB 上限由 MaxBytesReader 兜底
						tmp.Close()
						os.Remove(tmp.Name())
						httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "file 字段读取失败"))
						return
					}
					tmpFile, fileName, contentType, gotFile = tmp, part.FileName(), part.Header.Get("Content-Type"), true
				}
			case "conv_id":
				b, _ := io.ReadAll(io.LimitReader(part, 64))
				convID, _ = strconv.ParseInt(strings.TrimSpace(string(b)), 10, 64)
			default: // 未知字段忽略（向前兼容）
			}
		}
		if !gotFile || tmpFile == nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "缺少 file 字段"))
			return
		}
		if _, err := tmpFile.Seek(0, io.SeekStart); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "临时文件读取失败"))
			return
		}
		res, err := svc.Upload(r.Context(), tenant, uid, fileName, contentType, convID, tmpFile)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleMyFiles 我的文件列表（软删排除；v0.1 全量不分页）
func handleMyFiles(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		items, err := svc.ListMine(r.Context(), httpx.TenantID(r.Context()), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items, "has_more": false})
	}
}

// handleFileTicket 取下载票据（owner 或 conv 成员；一次性 120s）
func handleFileTicket(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		fileID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || fileID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "文件 ID 非法"))
			return
		}
		res, err := svc.IssueClientTicket(r.Context(), httpx.TenantID(r.Context()), uid, fileID, r.URL.Query().Get("variant"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleFileDelete owner 软删
func handleFileDelete(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		fileID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || fileID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "文件 ID 非法"))
			return
		}
		if err := svc.SoftDelete(r.Context(), httpx.TenantID(r.Context()), uid, fileID); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

// handleFileDownload 票据下载：校验 → 流式回文件（Content-Type/Disposition；票据即凭证无鉴权）
func handleFileDownload(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		token := r.URL.Query().Get("t")
		if token == "" {
			httpx.Fail(w, r, errx.New(errx.CodeFileTicketInvalid, "缺少下载票据"))
			return
		}
		target, rc, err := svc.Download(r.Context(), token)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		defer rc.Close()
		w.Header().Set("Content-Type", target.ContentType)
		w.Header().Set("Content-Length", strconv.FormatInt(target.Size, 10))
		w.Header().Set("Content-Disposition",
			mime.FormatMediaType("attachment", map[string]string{"filename": target.Name}))
		w.WriteHeader(http.StatusOK)
		_, _ = io.Copy(w, rc)
	}
}

// ── 知识库 REST 壳（D07 阶段一务实版）──

// handleKBListSpaces 可见空间列表（个人空间惰性创建；?type= 过滤）
func handleKBListSpaces(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		spaces, err := svc.ListSpaces(r.Context(), tenant, uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if typ := r.URL.Query().Get("type"); typ != "" {
			filtered := make([]kbapi.SpaceDTO, 0, len(spaces))
			for _, s := range spaces {
				if s.SpaceType == typ {
					filtered = append(filtered, s)
				}
			}
			spaces = filtered
		}
		httpx.OK(w, r, map[string]any{"items": spaces})
	}
}

// handleKBCreateSpace 新建空间（dept|company；personal 幂等返回惰性创建结果；
// dept_id 可选——缺省自动挂靠主部门，显式须为本人直接所属部门）
// handleKBListNodes 目录懒加载（?parent_id= 缺省空间根：子目录 + 目录下文档）
func handleKBListNodes(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		spaceID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		parentID, _ := strconv.ParseInt(r.URL.Query().Get("parent_id"), 10, 64)
		children, err := svc.ListNodes(r.Context(), tenant, uid, spaceID, parentID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, children)
	}
}

// handleKBCreateNode 新建目录（7014 同名 / >10 层 9001）
func handleKBCreateNode(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		spaceID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Name     string `json:"name"`
			ParentID int64  `json:"parent_id"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		node, err := svc.CreateNode(r.Context(), tenant, uid, spaceID, req.ParentID, req.Name)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, node)
	}
}

// handleKBIngest 摄入（同步版 v0.1）：body {title?, text?, format?, file_id?, node_id?}
// —— text 粘贴 / file_id 引用 D06 文件二选一；返回即终态（ready/failed+error_msg）
func handleKBIngest(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		spaceID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Title  string `json:"title"`
			Text   string `json:"text"`
			Format string `json:"format"`
			FileID int64  `json:"file_id"`
			NodeID int64  `json:"node_id"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		doc, err := svc.IngestDoc(r.Context(), tenant, uid, spaceID, req.NodeID, req.Title, req.Format, req.Text, req.FileID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, doc)
	}
}

// handleKBGetDoc 文档详情（含状态/版本/错误）
func handleKBGetDoc(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		docID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		doc, err := svc.GetDoc(r.Context(), tenant, uid, docID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, doc)
	}
}

// handleKBGetChunks 分块三形态：?outline=1 大纲 / ?around=seq 上下文 / 缺省全量
func handleKBGetChunks(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		docID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		ctx := r.Context()
		switch {
		case r.URL.Query().Get("outline") != "":
			items, err := svc.GetOutline(ctx, tenant, uid, docID)
			if err != nil {
				httpx.Fail(w, r, err)
				return
			}
			httpx.OK(w, r, map[string]any{"items": items})
		case r.URL.Query().Get("around") != "":
			seq, _ := strconv.Atoi(r.URL.Query().Get("around"))
			items, err := svc.ChunksAround(ctx, tenant, uid, docID, seq)
			if err != nil {
				httpx.Fail(w, r, err)
				return
			}
			httpx.OK(w, r, map[string]any{"items": items})
		default:
			items, err := svc.ListChunks(ctx, tenant, uid, docID)
			if err != nil {
				httpx.Fail(w, r, err)
				return
			}
			httpx.OK(w, r, map[string]any{"items": items})
		}
	}
}

// handleKBReingest 重摄入（version+1；file 来源重读，源失效 → failed 终态）
func handleKBReingest(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		docID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		doc, err := svc.ReingestDoc(r.Context(), tenant, uid, docID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, doc)
	}
}

// handleKBQuery 混合检索（keyword 必填；向量余弦 + ILIKE 两路 RRF 融合）
func handleKBQuery(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req kbapi.QueryReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.Query(r.Context(), tenant, uid, req.SpaceIDs, req.Keyword, req.TopK)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleKBJobs jobs 简版（?space_id= 必填，?status= 过滤；docs 列表代，登记）
func handleKBJobs(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		spaceID, err := strconv.ParseInt(r.URL.Query().Get("space_id"), 10, 64)
		if err != nil || spaceID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "space_id 必填"))
			return
		}
		items, err := svc.ListJobs(r.Context(), tenant, uid, spaceID, r.URL.Query().Get("status"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

// kbActor 知识库请求方（tenant + uid；uid=UUIDv7 串）
func kbActor(r *http.Request) (int64, string, error) {
	uid, err := uidFrom(r)
	if err != nil {
		return 0, "", err
	}
	return httpx.TenantID(r.Context()), uid, nil
}

// handleKBViewDoc 浏览上报（D24：日去重+作者本人不计；幂等可重放）
func handleKBViewDoc(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		docID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.RecordDocView(r.Context(), tenant, uid, docID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleKBMySummary 个人概览（首页概览卡）
func handleKBMySummary(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.MySummary(r.Context(), tenant, uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleKBMyDocs 我的全部文章（cursor 翻页）
func handleKBMyDocs(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		limit := 0
		if v := r.URL.Query().Get("limit"); v != "" {
			if limit, err = strconv.Atoi(v); err != nil || limit <= 0 {
				httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "limit 非法"))
				return
			}
		}
		resp, err := svc.MyDocs(r.Context(), tenant, uid, r.URL.Query().Get("cursor"), limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleKBRankings 榜单（board=latest|hot|authors；window=7d|30d|all）
func handleKBRankings(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		board := r.URL.Query().Get("board")
		if board == "" {
			board = "latest"
		}
		resp, err := svc.Rankings(r.Context(), tenant, uid, board, r.URL.Query().Get("window"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleKBIngestFromIM IM 消息转存（N6：文本消息右键「存入知识库」；
// space_id 空=默认落我的笔记；返回终态文章）
func handleKBIngestFromIM(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant, uid, err := kbActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			MsgID   int64  `json:"msg_id"`
			Title   string `json:"title"`
			Text    string `json:"text"`
			SpaceID int64  `json:"space_id"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if req.MsgID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "msg_id 必填"))
			return
		}
		doc, err := svc.IngestFromIM(r.Context(), tenant, uid, req.SpaceID, req.MsgID, req.Title, req.Text)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, doc)
	}
}

// handleKBEmbeddingGet 嵌入配置现状（治理页轮询进度）
func handleKBEmbeddingGet(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		resp, err := svc.GetEmbeddingSettings(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleKBEmbeddingRebuild 触发向量重建（{model, dims, force?}；7017/7018 语义）
func handleKBEmbeddingRebuild(svc kbapi.KBService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Model string `json:"model"`
			Dims  int    `json:"dims"`
			Force bool   `json:"force"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.RebuildEmbeddings(r.Context(), httpx.TenantID(r.Context()), req.Model, req.Dims, req.Force)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// pathID 路径 ID 解析（kb 路由共用）
func pathID(r *http.Request, name string) (int64, error) {
	id, err := strconv.ParseInt(r.PathValue(name), 10, 64)
	if err != nil || id <= 0 {
		return 0, errx.New(errx.CodeBadRequest, "路径 ID 非法")
	}
	return id, nil
}

// pathUID 路径段用户 id（UUIDv7 串，uuid 校验防脏值）
func pathUID(r *http.Request, name string) (string, error) {
	id := r.PathValue(name)
	if err := uuid.Validate(id); err != nil {
		return "", errx.New(errx.CodeBadRequest, "路径用户 ID 非法")
	}
	return id, nil
}

// runMigrate 独立迁移子命令（upgrade.sh 第 3 步 / helm pre-install Job 引用；
// 与启动自动迁移同实现 bbcpg.Migrate，幂等可重复执行，完成后退出）。
func runMigrate() {
	cfg := config.Load()
	if cfg.DBDSN == "" {
		log.Fatal("migrate: 需设置 BBC_DB_DSN（空 DSN 为内存模式，无库可迁）")
	}
	pool, err := bbcpg.New(context.Background(), cfg.DBDSN)
	if err != nil {
		log.Fatalf("migrate: PG 连接失败: %v", err)
	}
	defer pool.Close()
	if err := bbcpg.Migrate(context.Background(), pool); err != nil {
		log.Fatalf("migrate: %v", err)
	}
	log.Printf("migrate: 迁移完成（注册表 %d 个版本，已应用项幂等跳过）", len(migrations.List))
}

// runAdminBootstrap 兜底通道建首位平台超级管理员（16 篇 §2.2；init/01-init.sh 与 helm
// NOTES 引用的命令；主通道是客户端 /setup 初始化向导）。
// 2026-12-31 拍板「管理员是身份不是账号」：
//   - --empno 必填（不再默认 admin 共享号）；--name 缺省用 empno；
//   - 建户后直接落 is_super_admin（来源 cli）——不挂角色（超管有效权限点由 scopesOf 补 admin 通配）；
//   - 口令仅经 flag/环境注入，不落盘不落日志；幂等：工号已存在则拒绝重复建户、不重置口令。
func runAdminBootstrap(args []string) {
	fs := flag.NewFlagSet("admin bootstrap", flag.ContinueOnError)
	password := fs.String("admin-password", os.Getenv("BBC_ADMIN_BOOTSTRAP_PASSWORD"),
		"管理员口令（优先经 KMS 注入；兜底读 BBC_ADMIN_BOOTSTRAP_PASSWORD）")
	empno := fs.String("empno", "", "首位超级管理员的个人工号（必填，不再默认 admin）")
	name := fs.String("name", "", "姓名（缺省用工号）")
	if err := fs.Parse(args); err != nil || *password == "" || strings.TrimSpace(*empno) == "" {
		log.Fatal("用法: bbc-server admin bootstrap --empno <工号> --admin-password <强密码> [--name <姓名>]")
	}
	*empno = strings.TrimSpace(*empno)
	*name = strings.TrimSpace(*name)
	if *name == "" {
		*name = *empno
	}
	cfg := config.Load()
	if cfg.DBDSN == "" {
		log.Fatal("admin bootstrap: 需设置 BBC_DB_DSN（管理员账号持久化于 PG）")
	}
	pool, err := bbcpg.New(context.Background(), cfg.DBDSN)
	if err != nil {
		log.Fatalf("admin bootstrap: PG 连接失败: %v", err)
	}
	defer pool.Close()
	if err := bbcpg.Migrate(context.Background(), pool); err != nil {
		log.Fatalf("admin bootstrap: 迁移失败（先迁库后建户）: %v", err)
	}
	repo := orgrepo.NewPostgres(pool)
	ctx := context.Background()
	if u, err := repo.GetUserByLogin(ctx, 1, *empno); err == nil && u != nil {
		log.Fatalf("admin bootstrap: 工号 %s 已存在（uid=%s）——不重复建户、不重置口令；"+
			"要让该账号成为超级管理员请用 bbc-server admin grant --empno %s；重置口令请走管理端", *empno, u.ID, *empno)
	}
	hash, err := authservice.HashPassword(*password)
	if err != nil {
		log.Fatalf("admin bootstrap: 口令哈希失败: %v", err)
	}
	created, err := repo.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: *empno,
		DisplayName: *name, Email: *empno + "@" + cfg.MailDomain,
		PasswordHash: hash, Status: orgapi.UserStatusActive,
	})
	if err != nil {
		log.Fatalf("admin bootstrap: 建户失败: %v", err)
	}
	if err := repo.SetSuperAdmin(ctx, 1, created.ID, true, orgapi.SuperAdminSourceCLI); err != nil {
		log.Fatalf("admin bootstrap: 超管身份落库失败: %v", err)
	}
	log.Printf("admin bootstrap: 平台超级管理员就绪（uid=%s 工号=%s 姓名=%s，来源=cli）。"+
		"日常管理请用个人账号登录（管理→管理员管理），不需要共享 admin 号；"+
		"BBC_ADMIN_ACCOUNTS 白名单仅为应急通道，默认无需配置", created.ID, *empno, *name)
}

// runAdminGrant 运维恢复通道：把已有启用中的账号提为平台超级管理员（幂等；不建户、
// 不碰口令）。用于唯一超管离职/丢口令后的恢复，也用于存量系统从共享 admin 账号
// 迁到个人账号（授权后自己在管理端接管，再禁用旧 admin）。
// 用法：bbc-server admin grant --uid <uid> | --empno <工号>（二选一）。
func runAdminGrant(args []string) {
	fs := flag.NewFlagSet("admin grant", flag.ContinueOnError)
	uid := fs.String("uid", "", "目标用户 uid（UUIDv7 串，推荐）")
	empno := fs.String("empno", "", "目标用户工号（与 --uid 二选一）")
	if err := fs.Parse(args); err != nil || (*uid == "" && *empno == "") || (*uid != "" && *empno != "") {
		log.Fatal("用法: bbc-server admin grant --uid <uid> | --empno <工号>（二选一）")
	}
	cfg := config.Load()
	if cfg.DBDSN == "" {
		log.Fatal("admin grant: 需设置 BBC_DB_DSN（超管身份持久化于 PG）")
	}
	pool, err := bbcpg.New(context.Background(), cfg.DBDSN)
	if err != nil {
		log.Fatalf("admin grant: PG 连接失败: %v", err)
	}
	defer pool.Close()
	if err := bbcpg.Migrate(context.Background(), pool); err != nil {
		log.Fatalf("admin grant: 迁移失败: %v", err)
	}
	repo := orgrepo.NewPostgres(pool)
	ctx := context.Background()
	var u *orgapi.User
	if *uid != "" {
		u, err = repo.GetUser(ctx, strings.TrimSpace(*uid))
	} else {
		u, err = repo.GetUserByLogin(ctx, 1, strings.TrimSpace(*empno))
	}
	if err != nil || u == nil {
		log.Fatalf("admin grant: 未找到目标用户（--uid 看登录返回体 uid / --empno 用登录工号）: %v", err)
	}
	if u.Status != orgapi.UserStatusActive {
		log.Fatalf("admin grant: 用户当前未启用（status=%d）——请先在管理端启用/恢复后再提权", u.Status)
	}
	if u.IsSuperAdmin {
		log.Printf("admin grant: %s（uid=%s）已是超级管理员（来源=%s），无需重复授予", u.EmployeeNo, u.ID, u.SuperAdminSource)
		return
	}
	if err := repo.SetSuperAdmin(ctx, u.TenantID, u.ID, true, orgapi.SuperAdminSourceCLI); err != nil {
		log.Fatalf("admin grant: 超管身份落库失败: %v", err)
	}
	log.Printf("admin grant: 已授予平台超级管理员（uid=%s 工号=%s 姓名=%s，来源=cli 运维恢复）",
		u.ID, u.EmployeeNo, u.DisplayName)
}

// 内置角色名（seedBuiltinRoles 种子与默认授权同源；改名需两处同步）
const (
	builtinRoleAdmin  = adminservice.DefaultAdminRoleName
	builtinRoleMember = "普通成员"
)

// grantBuiltinRole 按名给用户挂内置角色（幂等：重复授权静默；找不到角色/读取失败只告警，
// 不阻断建号或启动——降级走管理端手动授权）。角色链路的一切默认授权都走这里，
// 保证与 role 表种子同名同口径。
func grantBuiltinRole(ctx context.Context, store adminrepo.RoleRepo, userID, name string) bool {
	roles, err := store.ListRoles(ctx, 1)
	if err != nil {
		log.Printf("[rbac] 角色读取失败（%v）：无法授予内置「%s」角色，可稍后在管理端手动授权", err, name)
		return false
	}
	for _, r := range roles {
		if r.Name != name {
			continue
		}
		if err := store.InsertUserRole(ctx, adminrepo.UserRole{
			TenantID: 1, UserID: userID, RoleID: r.ID, ScopeType: 4,
		}); err != nil && err != adminrepo.ErrDupGrant {
			log.Printf("[rbac] 授予内置「%s」角色失败（%v），可稍后在管理端手动授权", name, err)
			return false
		}
		return true
	}
	log.Printf("[rbac] 未找到内置「%s」角色（种子异常），可稍后在管理端手动授权", name)
	return false
}

// backfillMemberRole 存量回填（2026-12-27）：给「一条角色授权都没有」的启用账号补挂普通成员。
// 根因：PG 模式 users.scopes 不落库，而普通成员角色此前从未种子、新号也不自动挂——老账号
// 有效权限点恒空 → Agent 票（bbc-corp、scope 缺省=用户全量）不带任何 scope → 带 scope 的
// MCP 工具全报 -32002。只补零授权的（管理员等已有角色者不动），重复启动幂等。
func backfillMemberRole(users orgrepo.Repo, roles adminrepo.RoleRepo) {
	ctx := context.Background()
	list, err := roles.ListRoles(ctx, 1)
	if err != nil {
		log.Printf("[rbac] 存量回填：角色读取失败（%v），跳过", err)
		return
	}
	roleID := int64(0)
	for _, r := range list {
		if r.Name == builtinRoleMember {
			roleID = r.ID
			break
		}
	}
	if roleID == 0 {
		return // 种子缺失时不回填（不阻断启动）
	}
	granted, cursor := 0, ""
	for {
		page, more, lerr := users.ListUsers(ctx, orgapi.UserListFilter{
			TenantID: 1, Status: int(orgapi.UserStatusActive), Cursor: cursor, Limit: 100,
		})
		if lerr != nil {
			log.Printf("[rbac] 存量回填：用户列表读取失败（%v），中断", lerr)
			break
		}
		for _, u := range page {
			gs, gerr := roles.ListUserRoles(ctx, 1, u.ID)
			if gerr != nil || len(gs) > 0 {
				continue // 已有角色（含管理员）不动；读失败也不动（宁漏不错）
			}
			if err := roles.InsertUserRole(ctx, adminrepo.UserRole{
				TenantID: 1, UserID: u.ID, RoleID: roleID, ScopeType: 4,
			}); err == nil {
				granted++
			}
		}
		if !more || len(page) == 0 {
			break
		}
		cursor = page[len(page)-1].ID
	}
	if granted > 0 {
		log.Printf("[rbac] 存量回填：%d 个账号补挂内置「%s」角色（原有角色者未动）", granted, builtinRoleMember)
	}
}

// seedDemo 演示数据：alice/bob（口令 demo-pass-123）+ 单聊会话。
// 幂等：alice 已存在即跳过——PG 模式重启不重复灌数据（users 有 UK(tenant,empno)，
// 重复 INSERT 必失败）；内存模式每次进程内冷启动照常灌。
func seedDemo(orgRepo orgrepo.Repo, msgRepo messagerepo.Repo) {
	ctx := context.Background()
	if u, err := orgRepo.GetUserByLogin(ctx, 1, "alice"); err == nil && u != nil {
		log.Printf("demo 数据已存在（alice uid=%s），跳过 seed", u.ID)
		return
	}
	hash, err := authservice.HashPassword("demo-pass-123")
	if err != nil {
		log.Fatalf("seed: %v", err)
	}
	users := []orgapi.User{
		{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "alice", DisplayName: "Alice",
			Email: "alice@bbc.io", PasswordHash: hash, Status: orgapi.UserStatusActive,
			Signature: "保持好奇，保持热爱。",
			// admin 权限点 v0.1：seed 即授权（阶段二换 role/user_role 表装配；PG 模式
			// scopes 不落库，管理判定走 BBC_ADMIN_ACCOUNTS=alice 白名单，登记）
			Scopes: []string{"im:message:send", "agent:session:use", "admin", "admin:user:manage", "admin:policy:manage", "admin:audit:read", "admin:usage:read"}},
		{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "bob", DisplayName: "Bob",
			Email: "bob@bbc.io", PasswordHash: hash, Status: orgapi.UserStatusActive,
			Signature: "少说多做。",
			Scopes:    []string{"im:message:send"}},
	}
	ids := make([]string, 0, len(users))
	for _, u := range users {
		created, err := orgRepo.CreateUser(ctx, u)
		if err != nil {
			log.Fatalf("seed user: %v", err)
		}
		ids = append(ids, created.ID)
	}
	conv, err := msgRepo.CreateConversation(ctx, messagerepo.Conversation{
		TenantID: 1, Type: messageapi.ConvSingle, Name: "alice-bob",
	})
	if err != nil {
		log.Fatalf("seed conv: %v", err)
	}
	for _, uid := range ids {
		if err := msgRepo.AddMember(ctx, messagerepo.Member{ConvID: conv.ID, UserID: uid}); err != nil {
			log.Fatalf("seed member: %v", err)
		}
	}
	log.Printf("demo 数据就绪：alice/bob（口令 demo-pass-123，租户 1），会话 %d", conv.ID)
}

// ── 管理域 REST 壳（D10 阶段一务实版：薄壳 → adminSvc → 统一响应包）──

// handleAdminDashboard 仪表盘聚合（API-ADM-01 务实版：六指标 + AI tokens 趋势）
func handleAdminDashboard(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		resp, err := svc.Dashboard(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminUsers 用户列表（API-ADM-06 务实版：?keyword&status&cursor&limit）
func handleAdminUsers(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		status, _ := strconv.Atoi(q.Get("status"))
		cursor := q.Get("cursor") // 用户 id cursor=uuid 串直通（空=首页）
		limit, _ := strconv.Atoi(q.Get("limit"))
		resp, err := svc.ListUsers(r.Context(), httpx.TenantID(r.Context()),
			q.Get("keyword"), status, cursor, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// adminActor 管理写请求的操作人（uid=UUIDv7 串）
func adminActor(r *http.Request) (string, error) { return uidFrom(r) }

// handleAdminUserPatch 用户资料/状态（API-ADM-06）：status（启用/禁用）与
// display_name（改名并按注册同款规则自动重置工号/邮箱，2026-12-02）至少一项；
// 同传时先改名后改状态。响应返回变更后的用户（含新登录账号，供端侧提示）。
func handleAdminUserPatch(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		operatorID, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		targetID, err := pathUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Status      int     `json:"status"`
			DisplayName *string `json:"display_name"`
			// Readings 多音字读音选择（改名弹窗候选选择器回传；nil/空=默认读音）
			Readings []int `json:"readings,omitempty"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if req.Status == 0 && req.DisplayName == nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "status 或 display_name 至少一项"))
			return
		}
		var resp *adminapi.AdminUser
		if req.DisplayName != nil {
			renamed, err := svc.RenameUser(r.Context(), httpx.TenantID(r.Context()), operatorID, targetID, *req.DisplayName, req.Readings)
			if err != nil {
				httpx.Fail(w, r, err)
				return
			}
			resp = renamed
		}
		if req.Status != 0 {
			st, err := svc.SetUserStatus(r.Context(), httpx.TenantID(r.Context()), operatorID, targetID, req.Status)
			if err != nil {
				httpx.Fail(w, r, err)
				return
			}
			resp = st
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminUserStatus 禁用/启用语义端点（API-ADM-08 务实版：disable|enable 路由共用）
func handleAdminUserStatus(svc adminapi.AdminService, status int) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		operatorID, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		targetID, err := pathUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.SetUserStatus(r.Context(), httpx.TenantID(r.Context()), operatorID, targetID, status)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminUserDelete 删除用户终态端点（2026-12-19）：body {reason?} 可选；
// 2009=前置不满足（details.owned_convs 带群清单/剩余等待天数）
func handleAdminUserDelete(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		operatorID, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		targetID, err := pathUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var body struct {
			Reason string `json:"reason"`
		}
		_ = json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body)
		resp, err := svc.DeleteUser(r.Context(), httpx.TenantID(r.Context()), operatorID, targetID, body.Reason)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminUserRestore 恢复已删除用户端点（2026-12-19）：回禁用态（须重置口令）
func handleAdminUserRestore(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		operatorID, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		targetID, err := pathUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.RestoreUser(r.Context(), httpx.TenantID(r.Context()), operatorID, targetID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminAgentPolicy Agent 工具策略只读快照（API-ADM-14 务实版）
func handleAdminAgentPolicy(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		resp, err := svc.AgentPolicy(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminListWords 敏感词分页列表（?cursor&limit；响应含 total 全量计数）
func handleAdminListWords(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		cursor, _ := strconv.ParseInt(q.Get("cursor"), 10, 64)
		limit, _ := strconv.ParseInt(q.Get("limit"), 10, 64)
		resp, err := svc.ListSensitiveWords(r.Context(), httpx.TenantID(r.Context()), cursor, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminAddWord 新增敏感词（mode=1 拦截；写后 message 域即时生效）
func handleAdminAddWord(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		operatorID, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Word     string `json:"word"`
			Category string `json:"category"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		resp, err := svc.AddSensitiveWord(r.Context(), httpx.TenantID(r.Context()), operatorID, req.Word, req.Category)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// handleAdminDeleteWord 删除敏感词
func handleAdminDeleteWord(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		operatorID, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.DeleteSensitiveWord(r.Context(), httpx.TenantID(r.Context()), operatorID, id); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

// handleAdminAudit 审计时间线（API-ADM-18 务实版：?cursor&limit，id 倒序）
func handleAdminAudit(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		cursor, _ := strconv.ParseInt(q.Get("cursor"), 10, 64)
		limit, _ := strconv.ParseInt(q.Get("limit"), 10, 64)
		resp, err := svc.ListAudit(r.Context(), httpx.TenantID(r.Context()), cursor, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	}
}

// ── 文件 REST 壳（D06 阶段二：分片会话 + 分享外链） ──

// handleFileCheck 秒传预检（策略再校验；命中直接可发消息）
func handleFileCheck(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req fileapi.CheckReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.Check(r.Context(), httpx.TenantID(r.Context()), uid, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleFileUploadInit 建分片会话（秒传命中直接回 file_id）
func handleFileUploadInit(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req fileapi.UploadInitReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.InitUpload(r.Context(), httpx.TenantID(r.Context()), uid, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleFileUploadStatus 断点续传位图
func handleFileUploadStatus(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		fromPart, _ := strconv.Atoi(r.URL.Query().Get("from_part")) // 预签名续批起点（D25；0=仅位图）
		res, err := svc.UploadStatus(r.Context(), httpx.TenantID(r.Context()), uid, r.PathValue("id"), fromPart)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleFileUploadPart 分片直传（body 原始字节；part_size 上限由 service 判 4009）
func handleFileUploadPart(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		no, err := strconv.Atoi(r.PathValue("no"))
		if err != nil || no < 1 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "分片号非法"))
			return
		}
		if err := svc.UploadPart(r.Context(), httpx.TenantID(r.Context()), uid,
			r.PathValue("id"), no, r.Body); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, fileapi.UploadPartResult{Received: true})
	}
}

// handleFileUploadComplete 合并+校验+落位（幂等：重复调用回放同结果）
func handleFileUploadComplete(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.CompleteUpload(r.Context(), httpx.TenantID(r.Context()), uid, r.PathValue("id"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleFileConvFiles 会话文件聚合（群文件页签；成员判定在 service）
func handleFileConvFiles(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		convID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		items, err := svc.ListByConv(r.Context(), httpx.TenantID(r.Context()), uid, convID)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

// handleFileTransfers 本人传输记录（07 §5 跨端镜像；?direction=1|2&limit=）
func handleFileTransfers(svc fileapi.FileService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		direction, _ := strconv.Atoi(r.URL.Query().Get("direction"))
		limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
		items, err := svc.ListTransfers(r.Context(), httpx.TenantID(r.Context()), uid, direction, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

// imHistoryTextCap im_history 单条正文截断（rune；2026-12-16 从 300 放宽——
// 长消息（会议纪要/日志片段）在 300 字处一刀切位 agent 读不到结论；仍保留上限
// 防 100 条×长文本灌满上下文，截断时行内标注全文长度）
const imHistoryTextCap = 1000

// truncateRunesForMCP MCP 通道 rune 截断（im_history 行摘要用）——
// 返回截断后文本与是否发生截断（调用方据此标注全文长度）
func truncateRunesForMCP(s string, n int) (string, bool) {
	r := []rune(s)
	if len(r) <= n {
		return s, false
	}
	return string(r[:n]) + "…", true
}

// agentCardDigestForMCP agent_card 体摘要（D18 §4.1 stages 投影：结论首段）
func agentCardDigestForMCP(body json.RawMessage) string {
	var c struct {
		Status string `json:"status"`
		Stages []struct {
			T  string `json:"t"`
			MD string `json:"md"`
		} `json:"stages"`
	}
	if err := json.Unmarshal(body, &c); err != nil {
		return "[Agent 卡片]"
	}
	for i := len(c.Stages) - 1; i >= 0; i-- {
		if c.Stages[i].T == "conclusion" && c.Stages[i].MD != "" {
			md := c.Stages[i].MD
			if len([]rune(md)) > 500 {
				md = string([]rune(md)[:500]) + "…"
			}
			return "(" + c.Status + ") " + md
		}
	}
	return "[Agent 卡片·进行中]"
}

// fileIDStringOf 消息体 file_id 字段取串（历史形态兼容：客户端 uuid7 改型后恒
// 字符串，旧消息体可能存数字——json.Unmarshal 到 any 时数字落 float64）
func fileIDStringOf(v any) string {
	switch x := v.(type) {
	case string:
		return x
	case float64:
		if x > 0 && x == float64(int64(x)) {
			return strconv.FormatInt(int64(x), 10)
		}
	case json.Number:
		return x.String()
	}
	return ""
}

// imHistoryAttachNotes im_history 行内附件下载片（2026-12-01「agent 与用户点击
// 同链路取文件」）：附件消息（image/file/video/audio_clip）取顶层 file_id，text
// 混排取 segs 的 img/file 段；ticket 闭包产一次性下载 URL（签票失败/无 file_id
// 降级为仅名字占位——行仍有「这里有个文件」的信息）。返回空=无可提附件
func imHistoryAttachNotes(msgType string, body json.RawMessage, ticket func(fileID string) string) []string {
	var b struct {
		Name   string `json:"name"`
		FileID any    `json:"file_id"`
		Segs   []struct {
			T      string `json:"t"`
			Name   string `json:"name"`
			FileID any    `json:"file_id"`
		} `json:"segs"`
	}
	_ = json.Unmarshal(body, &b)
	note := func(label, name, fid string) string {
		if fid == "" && name == "" {
			return ""
		}
		if url := ticket(fid); url != "" {
			return fmt.Sprintf("[%s %s 下载:%s 120s内有效]", label, name, url)
		}
		return fmt.Sprintf("[%s %s]", label, name)
	}
	if label, ok := map[string]string{"image": "图片", "file": "文件", "video": "视频", "audio_clip": "语音"}[msgType]; ok {
		if n := note(label, b.Name, fileIDStringOf(b.FileID)); n != "" {
			return []string{n}
		}
		return nil
	}
	if msgType != "text" {
		return nil
	}
	notes := make([]string, 0, 2)
	for _, s := range b.Segs {
		if s.T != "img" && s.T != "file" {
			continue
		}
		label := "图片"
		if s.T == "file" {
			label = "文件"
		}
		if n := note(label, s.Name, fileIDStringOf(s.FileID)); n != "" {
			notes = append(notes, n)
		}
	}
	return notes
}

// seedBuiltinRoles 内置角色（is_builtin：名称/描述锁定，仅可改权限点）
func seedBuiltinRoles(store adminrepo.RoleRepo) {
	ctx := context.Background()
	// 权限集来源：D12 §2.5 内置角色定义（platform_ops 因 role.tenant_id NOT NULL 的
	// 0001 DDL 偏差登记延后；"管理员"补齐 admin:* 全集——裸码 "admin" 保留兼容已部署旧种子行）。
	// 「普通成员」2026-12-27 补种：PG 模式 users.scopes 不落库（org repo 只读通道），
	// 而该角色此前从未种子、新用户也不自动挂——存量/新号权限点恒空，Agent 票（bbc-corp
	// 受众、scope 缺省=用户全量）不带任何 scope，带 scope 的 MCP 工具全报 -32002。
	// 权限集只取字典现存点（rtc/doc 域已瘦身移除，不照抄 D12 原文）：日常读写基本项；
	// 高危项（doc:file:edit、im:conv:manage、mail:agent_tool 等）仍须显式授权（09 篇）。
	builtin := []adminrepo.Role{
		{Name: "普通成员", Description: "日常权限集（内置；新用户默认授予——Agent 票的基础 scope 亦由此而来）", IsBuiltin: true,
			Permissions: []string{"im:message:send", "im:group:create", "file:upload",
				"doc:file:view", "kb:query:use", "agent:session:use",
				"integration:bind", "integration:pref"}},
		{Name: "管理员", Description: "租户管理域全集（内置；不含 platform:*）", IsBuiltin: true,
			Permissions: []string{"admin",
				"admin:org:manage", "admin:user:manage",
				"admin:role:manage", "admin:role:assign", "admin:app:publish",
				"admin:policy:manage", "admin:audit:read", "admin:audit:export",
				"admin:usage:read", "admin:kb:govern", "admin:agent:revoke",
				"admin:notice:publish", "admin:mail:govern", "admin:integration:manage"}},
		{Name: "部门管理员", Description: "部门用户/群/知识库管理（内置；⚠ 数据范围收敛随 D12 组织树阶段二——当前授权即全租户生效，谨慎授予）", IsBuiltin: true,
			Permissions: []string{"im:group:manage", "im:group:create_broadcast",
				"kb:space:create", "kb:space:admin", "kb:doc:sensitive",
				"admin:org:manage", "admin:user:manage", "admin:usage:read", "admin:kb:govern"}},
		{Name: "审计合规员", Description: "只读审计与导出（内置）", IsBuiltin: true,
			Permissions: []string{"admin:audit:read", "admin:audit:export", "doc:audit:read"}},
		{Name: "应用管理员", Description: "应用/技能管理（内置）", IsBuiltin: true,
			Permissions: []string{"admin:app:publish"}},
	}
	for _, r := range builtin {
		r.TenantID = 1
		if _, err := store.InsertRole(ctx, r); err == nil {
			log.Printf("[admin] 内置角色就绪：%s（%d 权限点）", r.Name, len(r.Permissions))
		} // 已存在（幂等重启）静默跳过
	}
}

// ── 角色 REST 壳（PAD-08） ──

type roleReq struct {
	Name        string   `json:"name"`
	Description string   `json:"description"`
	Permissions []string `json:"permissions"`
}

// handleAdminPermPoints 权限点字典下发（API-ADM-02；内嵌权威清单 perms.go）
func handleAdminPermPoints() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		httpx.OK(w, r, adminapi.PermPoints())
	}
}

func handleAdminListRoles(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListRoles(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

func handleAdminCreateRole(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req roleReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		role, err := svc.CreateRole(r.Context(), httpx.TenantID(r.Context()), op, req.Name, req.Description, req.Permissions)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, role)
	}
}

func handleAdminUpdateRole(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req roleReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.UpdateRole(r.Context(), httpx.TenantID(r.Context()), op, id, req.Name, req.Description, req.Permissions); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleAdminDeleteRole(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.DeleteRole(r.Context(), httpx.TenantID(r.Context()), op, id); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleAdminListGrants(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := pathUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		items, err := svc.ListUserGrants(r.Context(), httpx.TenantID(r.Context()), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

func handleAdminGrantRole(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		uid, err := pathUID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			RoleID      int64 `json:"role_id"`
			ScopeType   int   `json:"scope_type"`    // 1 本人 2 本部门 3 本部门及以下 4 全租户（缺省 4）
			ScopeDeptID int64 `json:"scope_dept_id"` // 2/3 必填
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.GrantRole(r.Context(), httpx.TenantID(r.Context()), op, uid, req.RoleID, req.ScopeType, req.ScopeDeptID); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleAdminRevokeRole(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		gid, err := pathID(r, "gid")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.RevokeRole(r.Context(), httpx.TenantID(r.Context()), op, gid); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, nil)
	}
}

// ── 公告 REST 壳（PAD-15） ──

func handleAdminPublishNotice(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Title   string `json:"title"`
			Content string `json:"content"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		notice, err := svc.PublishNotice(r.Context(), httpx.TenantID(r.Context()), op, req.Title, req.Content)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, notice)
	}
}

func handleAdminListNotices(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		cursor, _ := strconv.ParseInt(q.Get("cursor"), 10, 64)
		limit, _ := strconv.Atoi(q.Get("limit"))
		items, more, err := svc.ListNotices(r.Context(), httpx.TenantID(r.Context()), cursor, limit)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items, "has_more": more})
	}
}

// handleAdminImportUsers 批量导入（PAD-06；2026-11-18 收编组织用户页：仅姓名列，
// 工号/邮箱服务端按规范生成；dept_id>0 建成即挂该组织标主部门；v0.1 同步 ≤100 行/次）
func handleAdminImportUsers(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			DeptID int64                    `json:"dept_id"`
			Rows   []adminapi.ImportUserRow `json:"rows"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		res, err := svc.BatchImportUsers(r.Context(), httpx.TenantID(r.Context()), op, req.DeptID, req.Rows)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

// handleAdminCreateUser 单建用户（2026-11-12 通讯录合并页；工号空=按姓名全拼自动生成）
func handleAdminCreateUser(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req adminapi.CreateUserReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		u, err := svc.CreateUser(r.Context(), httpx.TenantID(r.Context()), op, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, u)
	}
}

// handleAdminSuggestEmpno 工号建议（姓名→全拼；重名两位补零递增）。readings=多音字
// 读音选择（候选选择器回传）；exclude=改名对象 uid（查重排除本人——同名改名保号，
// 预览值即落库值，2026-12-24 用户报修：pengzuyu 改中文名预览显 pengzuyu02 实际落库
// 保号 pengzuyu）；响应带 chars 候选供单建弹窗渲染读音选择器
func handleAdminSuggestEmpno(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		name := strings.TrimSpace(r.URL.Query().Get("name"))
		if name == "" {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "name 必填"))
			return
		}
		choices := parseReadings(r.URL.Query()["readings"])
		sug, err := svc.SuggestEmpnoReading(r.Context(), httpx.TenantID(r.Context()), name, choices,
			strings.TrimSpace(r.URL.Query().Get("exclude")))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"empno": sug.Empno, "chars": sug.Chars})
	}
}

// ── Agent 治理 REST 壳（PAD-14）：只剩平台总闸（用户列表与撤销通道随网关退役） ──

func handleAdminAgentKillswitch(svc adminapi.AdminService, isWrite bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		tenant := httpx.TenantID(r.Context())
		if !isWrite {
			on, err := svc.AgentKillswitch(r.Context(), tenant, "", false)
			if err != nil {
				httpx.Fail(w, r, err)
				return
			}
			httpx.OK(w, r, map[string]any{"on": on})
			return
		}
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			On bool `json:"on"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		on, err := svc.AgentKillswitch(r.Context(), tenant, op, req.On)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"on": on})
	}
}

// ── 组织树 REST 壳（PAD-04；orgRepo 即 DeptTreeReaderWriter） ──

func handleDeptTree(tree orgapi.DeptTreeReaderWriter) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		nodes, err := tree.ListTree(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "组织树读取失败"))
			return
		}
		httpx.OK(w, r, map[string]any{"items": nodes})
	}
}

func handleDeptCreate(tree orgapi.DeptTreeReaderWriter) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			ParentID int64  `json:"parent_id"`
			Name     string `json:"name"`
			Sort     int    `json:"sort"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		node, err := tree.CreateDept(r.Context(), httpx.TenantID(r.Context()), req.ParentID, req.Name, req.Sort)
		if err != nil {
			httpx.Fail(w, r, orgDeptErr(err))
			return
		}
		httpx.OK(w, r, node)
	}
}

func handleDeptRename(tree orgapi.DeptTreeReaderWriter) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Name string `json:"name"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := tree.RenameDept(r.Context(), httpx.TenantID(r.Context()), id, req.Name); err != nil {
			httpx.Fail(w, r, orgDeptErr(err))
			return
		}
		httpx.OK(w, r, nil)
	}
}

func handleDeptDelete(tree orgapi.DeptTreeReaderWriter) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := tree.DeleteDept(r.Context(), httpx.TenantID(r.Context()), id); err != nil {
			httpx.Fail(w, r, orgDeptErr(err))
			return
		}
		httpx.OK(w, r, nil)
	}
}

// orgDeptErr org 域 sentinel → errx 映射
func orgDeptErr(err error) error {
	switch err {
	case orgapi.ErrDeptName:
		return errx.New(errx.CodeBadRequest, "部门名必填（≤50 字）")
	case orgapi.ErrDeptNotFound:
		return errx.New(errx.CodeBadRequest, "部门不存在")
	case orgapi.ErrDeptNotEmpty:
		return errx.New(errx.CodeBadRequest, "部门下有子部门或成员，不可删除")
	}
	return err
}

// ── 资源级 ACL 管理端（03 §4.4；PAD 授权治理）──

func handleACLList(svc *orgacl.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		items, err := svc.ListGrants(r.Context(), httpx.TenantID(r.Context()), orgacl.EntryFilter{
			ResourceType: q.Get("resource_type"),
			ResourceID:   q.Get("resource_id"),
		})
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, items)
	}
}

func handleACLGrant(svc *orgacl.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		actor, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			ResourceType string     `json:"resource_type"`
			ResourceID   string     `json:"resource_id"`
			GrantType    int        `json:"grant_type"`
			GrantTarget  string     `json:"grant_target"` // user=uuid 串/dept、role=十进制串
			Perm         int        `json:"perm"`
			ExpiresAt    *time.Time `json:"expires_at"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var expires time.Time
		if req.ExpiresAt != nil {
			expires = *req.ExpiresAt
		}
		e, gerr := svc.Grant(r.Context(), orgacl.Entry{
			TenantID:     httpx.TenantID(r.Context()),
			ResourceType: req.ResourceType, ResourceID: req.ResourceID,
			GrantType: req.GrantType, GrantTarget: req.GrantTarget,
			Perm: req.Perm, GrantedBy: actor, ExpiresAt: expires,
		})
		if gerr != nil {
			if orgacl.IsInvalid(gerr) {
				httpx.Fail(w, r, errx.New(errx.CodeBadRequest, gerr.Error()))
				return
			}
			httpx.Fail(w, r, gerr)
			return
		}
		httpx.OK(w, r, e)
	}
}

func handleACLRevoke(svc *orgacl.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || id <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "id 非法"))
			return
		}
		if rerr := svc.Revoke(r.Context(), httpx.TenantID(r.Context()), id); rerr != nil {
			if rerr == orgacl.ErrNotFound {
				httpx.Fail(w, r, errx.New(errx.CodeNotFound, "授权不存在"))
				return
			}
			httpx.Fail(w, r, rerr)
			return
		}
		httpx.OK(w, r, map[string]bool{"ok": true})
	}
}

// handleAdminKBSpaces KB 空间总览（PAD-10）
func handleAdminKBSpaces(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListKBSpaces(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

// ── Agent 会话云端备份 REST 壳（08 篇 §6.3；OQ-B09 端侧加密零知识）──

// maxAgentBackupBody 创建请求体上限（密文 32MB 的 base64≈42.7MB + JSON 结构/转义裕量→48MB；
// 解码后密文再由 service 层 32MB 精确校验）
const maxAgentBackupBody = 48 << 20

// agentBackupCreateReq data=base64 密文（端侧 AES-256-GCM；服务端不解析）
type agentBackupCreateReq struct {
	LocalSessionID string `json:"local_session_id"`
	Title          string `json:"title"`
	EncAlg         string `json:"enc_alg"`
	KeyEnvelope    string `json:"key_envelope"`
	Data           []byte `json:"data"`
}

func handleAgentBackupCreate(svc agentbackupapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		// 密文体最大 32MB：不走 decodeJSON（1MB 上限），放宽读（36MB 含 base64 膨胀裕量）
		var req agentBackupCreateReq
		body, rerr := io.ReadAll(io.LimitReader(r.Body, maxAgentBackupBody+1))
		if rerr != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体读取失败"))
			return
		}
		if len(body) > maxAgentBackupBody {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体超限"))
			return
		}
		if uerr := json.Unmarshal(body, &req); uerr != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体非法"))
			return
		}
		dto, err := svc.Create(r.Context(), httpx.TenantID(r.Context()), uid, agentbackupapi.CreatePayload{
			LocalSessionID: req.LocalSessionID, Title: req.Title,
			EncAlg: req.EncAlg, KeyEnvelope: req.KeyEnvelope, Data: req.Data,
		}, r.Header.Get("Idempotency-Key"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

func handleAgentBackupList(svc agentbackupapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		items, err := svc.List(r.Context(), httpx.TenantID(r.Context()), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

func handleAgentBackupTicket(svc agentbackupapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || id <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "备份 ID 非法"))
			return
		}
		dto, err := svc.IssueRestoreTicket(r.Context(), httpx.TenantID(r.Context()), uid, id)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

func handleAgentBackupDelete(svc agentbackupapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || id <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "备份 ID 非法"))
			return
		}
		if err := svc.Delete(r.Context(), httpx.TenantID(r.Context()), uid, id); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

// handleAgentBackupBlob 票据消费下载（免鉴权：一次性 120s；密文零知识无泄露面）
func handleAgentBackupBlob(svc agentbackupapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		blob, err := svc.ReadTicket(r.Context(), r.PathValue("ticket"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		w.Header().Set("Content-Type", "application/octet-stream")
		w.Header().Set("X-Backup-Key-Envelope", blob.Row.KeyEnvelope)
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write(blob.Data)
	}
}

// ── kb 空间授权管理 REST 壳（11 §6 / D07 PKB-06）──

// ── Agent 工具策略编辑 REST 壳（D7）──

func handleAdminUpdateToolPolicy(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req adminapi.AgentToolPolicyReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		uid, aerr := adminActor(r)
		if aerr != nil {
			httpx.Fail(w, r, aerr)
			return
		}
		snap, err := svc.UpdateAgentToolPolicy(r.Context(), httpx.TenantID(r.Context()), uid, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, snap)
	}
}

func handleAdminDeleteToolPolicy(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		snap, err := svc.DeleteAgentToolPolicy(r.Context(), httpx.TenantID(r.Context()), r.PathValue("subject"))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, snap)
	}
}

// ── KB 治理写操作 REST 壳（D8）──

func handleAdminKBArchive(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.SetKBSpaceStatus(r.Context(), httpx.TenantID(r.Context()), id, true); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true, "status": "archived"})
	}
}

func handleAdminKBActivate(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.SetKBSpaceStatus(r.Context(), httpx.TenantID(r.Context()), id, false); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true, "status": "active"})
	}
}

func handleAdminKBDelete(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.DeleteKBSpace(r.Context(), httpx.TenantID(r.Context()), id); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

// ── 部门成员管理 REST 壳（D10：user_dept 挂/卸/查）──

func handleDeptMembers(m orgapi.DeptMembershipReaderWriter, users orgapi.UserReader) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		deptID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		rows, err := m.ListDeptUsers(r.Context(), httpx.TenantID(r.Context()), deptID)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "成员读取失败"))
			return
		}
		items := make([]map[string]any, 0, len(rows))
		for _, u := range rows {
			// 2026-11-12 通讯录合并页：成员行补工号/邮箱/状态（原仅 name/is_primary）
			name, empno, email, status := "", "", "", 0
			if u2, uerr := users.GetUser(r.Context(), u.UserID); uerr == nil && u2 != nil {
				name = u2.DisplayName
				empno = u2.EmployeeNo
				email = u2.Email
				status = u2.Status
			}
			items = append(items, map[string]any{
				"user_id":     u.UserID,
				"name":        name,
				"employee_no": empno,
				"email":       email,
				"status":      status,
				"is_primary":  u.IsPrimary,
			})
		}
		httpx.OK(w, r, map[string]any{"items": items})
	}
}

func handleDeptAttach(m orgapi.DeptMembershipReaderWriter) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		deptID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			UserID    string `json:"user_id"`
			IsPrimary bool   `json:"is_primary"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		uid := req.UserID
		if err := uuid.Validate(uid); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "user_id 非法"))
			return
		}
		if err := m.AttachUser(r.Context(), httpx.TenantID(r.Context()), uid, deptID, req.IsPrimary); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "挂靠失败（部门或用户不存在）"))
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

func handleDeptDetach(m orgapi.DeptMembershipReaderWriter) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		deptID, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		uid, err := pathUID(r, "uid")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := m.DetachUser(r.Context(), httpx.TenantID(r.Context()), uid, deptID); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "卸挂失败"))
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

// handleDeptMoveUser 换部门（拖拽调整所属组织）：body {dept_id}——>0 调主部门（旧主部门
// 挂靠移出、次部门保留）；=0 移出全部部门（未分组）
func handleDeptMoveUser(m orgapi.DeptMembershipReaderWriter, users orgapi.UserReader) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := pathUID(r, "uid")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			DeptID *int64 `json:"dept_id"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if req.DeptID == nil || *req.DeptID < 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "dept_id 必填（0=移出全部部门）"))
			return
		}
		tenantID := httpx.TenantID(r.Context())
		if u, uerr := users.GetUser(r.Context(), uid); uerr != nil || u == nil || u.TenantID != tenantID {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "用户不存在"))
			return
		}
		if err := m.MoveUserPrimaryDept(r.Context(), tenantID, uid, *req.DeptID); err != nil {
			httpx.Fail(w, r, orgDeptErr(err))
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

// handleMeProfile PATCH /me/profile（2026-11-17 个人签名模块）：
// 目前仅 signature 一项（display_name/头像仍管理面口径，为扩展留位）；
// signature 指针判空=字段缺省拒绝，空串=清空；被动刷新拍板——不广播事件
func handleMeProfile(svc *orgservice.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Signature *string `json:"signature"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if req.Signature == nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "signature 必填"))
			return
		}
		sig, err := svc.SetSignature(r.Context(), uid, *req.Signature)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"signature": sig})
	}
}

// handleChangePassword POST /me/password（D11：首登强制改密/自助改密同通道）
func handleChangePassword(svc authapi.AuthService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req authapi.ChangePwdReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.ChangePassword(r.Context(), httpx.TenantID(r.Context()), uid, req.OldPassword, req.NewPassword); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

// handleSelfCancel POST /me/cancel（2026-12-19 批3 自助注销）：body {password}；
// 成功后客户端本地登出（服务端已断链+冷静期标记）
func handleSelfCancel(svc authapi.AuthService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req authapi.SelfCancelReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.SelfCancel(r.Context(), httpx.TenantID(r.Context()), uid, req.Password); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

// ── 通知偏好 REST 壳（D12）──

func handleNotifyPrefGet(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		dto, err := svc.GetNotifyPref(r.Context(), httpx.TenantID(r.Context()), uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

func handleNotifyPrefSet(svc messageapi.MessageService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req messageapi.NotifyPrefDTO
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		dto, err := svc.SetNotifyPref(r.Context(), httpx.TenantID(r.Context()), uid, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

// ── 工作日日历 REST 壳（D35）──

// workdayYear 取 year 查询参数（缺省当前年；范围由 service 校验）
func workdayYear(r *http.Request) (int, error) {
	s := r.URL.Query().Get("year")
	if s == "" {
		return time.Now().Year(), nil
	}
	y, err := strconv.Atoi(s)
	if err != nil {
		return 0, errx.New(errx.CodeWorkdayParamInvalid, "year 非法")
	}
	return y, nil
}

func handleWorkdayYear(svc workdayapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		year, err := workdayYear(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		dto, err := svc.Year(r.Context(), httpx.TenantID(r.Context()), year)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

type workdayUpsertReq struct {
	Year int                   `json:"year"`
	Days []workdayapi.DayInput `json:"days"`
}

func handleWorkdayUpsert(svc workdayapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req workdayUpsertReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		year := req.Year
		if year == 0 {
			year = time.Now().Year()
		}
		if err := svc.UpsertDays(r.Context(), httpx.TenantID(r.Context()), uid, year, req.Days); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

type workdayResetReq struct {
	Year  int      `json:"year"`
	Dates []string `json:"dates"`
}

func handleWorkdayReset(svc workdayapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req workdayResetReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		year := req.Year
		if year == 0 {
			year = time.Now().Year()
		}
		if err := svc.ResetDays(r.Context(), httpx.TenantID(r.Context()), uid, year, req.Dates); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}

func handleWorkdayImport(svc workdayapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req workdayapi.ImportReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if req.Year == 0 {
			req.Year = time.Now().Year()
		}
		res, err := svc.Import(r.Context(), httpx.TenantID(r.Context()), uid, req)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, res)
	}
}

func handleWorkdayExport(svc workdayapi.Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		year, err := workdayYear(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		region := r.URL.Query().Get("region")
		dto, err := svc.Export(r.Context(), httpx.TenantID(r.Context()), year, region)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}
