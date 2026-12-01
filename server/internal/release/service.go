// service.go：清单生成与发布业务（Module 方法；路由见 api.go/update.go）。
package release

import (
	"context"
	"fmt"
	"sort"
	"strings"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

// Options 装配参数
type Options struct {
	// PublicBase 优先对外地址（BBC_PUBLIC_BASE_URL，如 http://172.16.102.60:30808；
// 空=按请求推导）。语义=「唯一对外可达入口」：接入层 nginx 用 $host 透传会剥掉
// 端口，清单下载直链落 80 端口被拒（2026-12-01 交付站真机事故），配置非空时必须压过请求推导
	PublicBase string
	// ObjectPublicBase 对象存储对外基址 scheme://host（BBC_S3_PUBLIC_ENDPOINT，如 RustFS
	// NodePort）；空=未配置，/update/releases/ 下载路由 404。接入层 nginx 部署形态下该
	// 路径由 nginx 直出对象存储，本字段不被消费
	ObjectPublicBase string
	// UpdaterPubkey updater minisign 公钥（BBC_UPDATER_PUBKEY，即 tauri.conf.json 的
	// pubkey 值）；空=register 跳过验签（仅记录），非空时登记强制验签+版本一致性校验
	UpdaterPubkey string
}

// Module 客户端发布模块
type Module struct {
	store     *Store
	opts      Options
	presigner Presigner // nil=未启用对象存储（上传接口报错提示）
	fetcher   Fetcher   // nil=register 跳过服务端校验（验签+版本一致性）
	auditFn   auditHook // nil=不记审计
}

// NewModule 装配（presigner/fetcher/audit 均可为 nil）
func NewModule(db *pgxpool.Pool, opts Options, presigner Presigner, fetcher Fetcher, audit auditHook) *Module {
	return &Module{store: NewStore(db), opts: opts, presigner: presigner, fetcher: fetcher, auditFn: audit}
}

// Store 暴露存储层（api/update handler 用）
func (m *Module) Store() *Store { return m.store }

// baseURL 解析对外基址：优先配置（PublicBase 非空时压过请求推导，理由见 Options 注释），
// 回落请求推导（nginx 透传 Host；bbc-app NodePort 直连形态 Host 自带端口，推导即正确）
func (m *Module) baseURL(scheme, host string) string {
	if m.opts.PublicBase != "" {
		return strings.TrimSuffix(m.opts.PublicBase, "/")
	}
	if host != "" {
		if scheme == "" {
			scheme = "http"
		}
		return scheme + "://" + host
	}
	return ""
}

// fileURL 制品下载地址（nginx 直出：/update/releases/<storage_key>）
func fileURL(base, storageKey string) string {
	return base + releaseDownloadPrefix + storageKey
}

// groupByVersion 记录按版本分组（输入已按 published_at DESC）
func groupByVersion(recs []Record) (order []string, groups map[string][]Record) {
	groups = make(map[string][]Record, 8)
	for _, r := range recs {
		if _, ok := groups[r.Version]; !ok {
			order = append(order, r.Version)
		}
		groups[r.Version] = append(groups[r.Version], r)
	}
	return order, groups
}

// buildDownloads 单版本下载项（跳过 .sig；autoUpdate=updater 文件且有签名）
func buildDownloads(base string, recs []Record) []Download {
	out := make([]Download, 0, len(recs))
	for _, r := range recs {
		out = append(out, Download{
			Platform:   r.Platform,
			Label:      PlatformLabel(r.Platform),
			File:       r.Filename,
			URL:        fileURL(base, r.StorageKey),
			Size:       r.Size,
			SHA256:     r.SHA256,
			AutoUpdate: IsUpdaterFile(r.Filename) && r.HasSig,
		})
	}
	return out
}

// liveByPlatform 各平台线上版本：输入已按 published_at DESC，每个平台遇到的首条记录所属版本
// 即该平台的线上版本（=该平台最近一次发布/回滚指向的版本）。各平台独立推进——发 Windows 0.1.9
// 不会抢走 macOS 0.1.10 的线上指针（2026-11-30 用户拍板「不同平台应该分开，各自平台分别记录
// 自己的历史版本」，取代此前全局单一线上版本=published_at 最新记录所属版本）。
func liveByPlatform(recs []Record) map[string]string {
	live := make(map[string]string, 4)
	for _, r := range recs {
		if _, ok := live[r.Platform]; !ok {
			live[r.Platform] = r.Version
		}
	}
	return live
}

// livePlatformVersions 列表接口用：记录任意顺序、含未发布态——只看已发布，按 published_at 倒序后求各平台线上版本
func livePlatformVersions(items []Record) map[string]string {
	pubs := make([]Record, 0, len(items))
	for _, it := range items {
		if it.Status == StatusPublished {
			pubs = append(pubs, it)
		}
	}
	sort.SliceStable(pubs, func(i, j int) bool { return pubs[i].PublishedAt.After(pubs[j].PublishedAt) })
	return liveByPlatform(pubs)
}

// maxLiveVersion 各平台线上版本里 semver 最高者（旧客户端清单与 release-info 顶层字段用）
func maxLiveVersion(live map[string]string) string {
	vs := make([]string, 0, len(live))
	for _, v := range live {
		vs = append(vs, v)
	}
	SortVersionsDesc(vs)
	if len(vs) == 0 {
		return ""
	}
	return vs[0]
}

// buildInfo 纯函数形态的官网下载数据（recs=已发布记录，published_at DESC）：
//   - platforms：按平台视图（官网主下载区）——各平台线上版本及其下载项，平台间互不影响；
//   - releases：按版本视图（历史）——全历史 semver 倒序，每版含全部平台的下载项；
//   - 顶层 version/date/notes/downloads：各平台线上版本里最高者的那一份（旧官网/脚本链路兼容）。
func buildInfo(base string, recs []Record) *ReleaseInfo {
	order, groups := groupByVersion(recs)
	SortVersionsDesc(order)

	entries := make([]ReleaseEntry, 0, len(order))
	for _, v := range order {
		rs := groups[v]
		// date/notes 取该版本最新一条（同批发布时一致）
		date := rs[0].PublishedAt
		if date.IsZero() {
			date = rs[0].CreatedAt
		}
		entries = append(entries, ReleaseEntry{
			Version:   v,
			Date:      date.UTC().Format(time.RFC3339),
			Notes:     rs[0].Notes,
			Downloads: buildDownloads(base, rs),
		})
	}
	live := liveByPlatform(recs)
	plats := make([]PlatformRelease, 0, len(live))
	for _, p := range Platforms {
		v, ok := live[p.Key]
		if !ok {
			continue
		}
		rows := make([]Record, 0, 2)
		for _, r := range recs {
			if r.Version == v && r.Platform == p.Key {
				rows = append(rows, r)
			}
		}
		date := rows[0].PublishedAt
		if date.IsZero() {
			date = rows[0].CreatedAt
		}
		plats = append(plats, PlatformRelease{
			Platform:  p.Key,
			Label:     p.Label,
			Version:   v,
			Date:      date.UTC().Format(time.RFC3339),
			Notes:     rows[0].Notes,
			Downloads: buildDownloads(base, rows),
		})
	}
	info := &ReleaseInfo{Releases: entries, Platforms: plats}
	top := maxLiveVersion(live)
	for _, e := range entries {
		if e.Version == top {
			info.Version, info.Date, info.Notes, info.Downloads = e.Version, e.Date, e.Notes, e.Downloads
			break
		}
	}
	return info
}

// Info 生成官网下载数据（/update/release-info.json），结构见 buildInfo
func (m *Module) Info(ctx context.Context, tenantID int64, channel, base string) (*ReleaseInfo, error) {
	recs, err := m.store.PublishedByChannel(ctx, tenantID, channel)
	if err != nil {
		return nil, err
	}
	return buildInfo(base, recs), nil
}

// buildManifest 从已发布记录（published_at DESC）里取 keep 认可的记录组清单：
// version 取其中最靠前一条所属版本（notes 同源），platforms 只收该版本下有签名的 updater 制品。
// 无任何认可记录 → version=""（调用方视为无可分发）。
func buildManifest(base string, recs []Record, keep func(Record) bool) *LatestManifest {
	mf := &LatestManifest{Platforms: map[string]UpdatePayload{}}
	var at time.Time
	for _, r := range recs {
		if !keep(r) {
			continue
		}
		if mf.Version == "" {
			mf.Version, mf.Notes = r.Version, r.Notes
		}
		if r.Version != mf.Version {
			continue
		}
		if r.PublishedAt.After(at) {
			at = r.PublishedAt
		}
		if !IsUpdaterFile(r.Filename) || !r.HasSig {
			continue // 官网直链包或无签名的包不进 updater 清单
		}
		mf.Platforms[r.Platform] = UpdatePayload{
			Signature: r.Signature,
			URL:       fileURL(base, r.StorageKey),
		}
	}
	if !at.IsZero() {
		mf.PubDate = at.UTC().Format(time.RFC3339)
	}
	return mf
}

// LatestManifest 生成 Tauri updater 清单（/update/latest.json，旧客户端的固定地址），规则见 buildLatestManifest
func (m *Module) LatestManifest(ctx context.Context, tenantID int64, channel, base string) (*LatestManifest, error) {
	recs, err := m.store.PublishedByChannel(ctx, tenantID, channel)
	if err != nil {
		return nil, err
	}
	return buildLatestManifest(base, recs), nil
}

// buildLatestManifest 旧客户端固定地址的清单（纯函数；recs=已发布记录，published_at DESC）。
// 更新器清单只有一个顶层 version、平台条目不带版本号（tauri-plugin-updater 2.14），
// 且 requireSignedVersion 下签名版本须与清单版本一致——单份清单只能承载一个版本。
// 故取各平台线上版本里 semver 最高者，只带「线上版本恰为该版本」的平台；落后一版的平台
// 不进这份清单（其旧客户端暂不会被推送，追平或客户端换用按平台清单地址后恢复）。
// 相比此前「最近发布者胜出」：后发一个低版本平台的包，不再抢走领先平台客户端的更新。
func buildLatestManifest(base string, recs []Record) *LatestManifest {
	live := liveByPlatform(recs)
	top := maxLiveVersion(live)
	return buildManifest(base, recs, func(r Record) bool {
		return r.Version == top && live[r.Platform] == r.Version
	})
}

// PlatformManifest 按平台清单（/update/<target>/<arch>/latest.json，新客户端地址模板
// /update/{{target}}/{{arch}}/latest.json 的落点），规则见 buildPlatformManifest
func (m *Module) PlatformManifest(ctx context.Context, tenantID int64, channel, platform, base string) (*LatestManifest, error) {
	recs, err := m.store.PublishedByChannel(ctx, tenantID, channel)
	if err != nil {
		return nil, err
	}
	return buildPlatformManifest(base, recs, platform), nil
}

// buildPlatformManifest 只含该平台、版本=该平台线上版本，各平台更新节奏彻底独立。
// 该平台无已发布记录 → version=""（handler 404）。
func buildPlatformManifest(base string, recs []Record, platform string) *LatestManifest {
	live := liveByPlatform(recs)
	return buildManifest(base, recs, func(r Record) bool {
		return r.Platform == platform && r.Version == live[platform]
	})
}

// RegisterInput 登记制品入参
type RegisterInput struct {
	Version    string `json:"version"`
	Channel    string `json:"channel"`
	Platform   string `json:"platform"`
	Filename   string `json:"filename"`
	Size       int64  `json:"size"`
	SHA256     string `json:"sha256"`
	StorageKey string `json:"storage_key"`
	Signature  string `json:"signature"`
	Notes      string `json:"notes"`
}

// Validate 入参校验
func (in *RegisterInput) Validate() error {
	if in.Version == "" || in.Filename == "" || in.StorageKey == "" || in.Platform == "" {
		return fmt.Errorf("version/filename/platform/storage_key 必填")
	}
	if in.Channel == "" {
		in.Channel = ChannelStable
	}
	if in.Channel != ChannelStable && in.Channel != ChannelBeta {
		return fmt.Errorf("channel 仅支持 stable/beta")
	}
	valid := false
	for _, p := range Platforms {
		if p.Key == in.Platform {
			valid = true
			break
		}
	}
	if !valid {
		return fmt.Errorf("platform 不支持：%s", in.Platform)
	}
	if IsUpdaterFile(in.Filename) && in.Signature == "" {
		return fmt.Errorf("自动更新包必须有 minisign 签名（.sig 内容）")
	}
	return nil
}

// StorageKeyFor 制品存储键（版本/平台/文件名；与 nginx /update/releases/ 路径一一对应）
func StorageKeyFor(version, platform, filename string) string {
	return fmt.Sprintf("v%s/%s/%s", version, platform, filename)
}