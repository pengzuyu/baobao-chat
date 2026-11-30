// module.go：客户端发布模块装配与路由注册（D39）。
package release

import (
	"context"
	"io"
	"net/http"
	"time"
)

// Presigner 对象存储直传票据能力（*filestore.S3 满足；Local 不满足→管理上传不可用）。
// 安装包直传走 PresignPutRelease（bbc-releases 匿名只读桶，与 /update/releases/ 302
// 直链和校验拉取同桶）；PresignPutObject 是主桶语义，release 不再使用
type Presigner interface {
	PresignPutObject(ctx context.Context, key string, ttl time.Duration) (string, error)
	PresignPutRelease(ctx context.Context, key string, ttl time.Duration) (string, error)
}

// Fetcher 拉取已上传制品（0.1.5 register 验签/版本校验用；*filestore.S3 满足；
// nil=跳过服务端校验）
type Fetcher interface {
	GetReleaseObject(ctx context.Context, storageKey string) (io.ReadCloser, error)
}

// RegisterPublicRoutes 公开更新面（不鉴权；接入层 nginx 形态仅转发清单路径
// 到本服务，/update/releases/ 由 nginx 直出对象存储；无接入层形态全部进本服务）。
// latest.json=旧客户端固定地址（全平台单版本）；/update/<target>/<arch>/latest.json=
// 新客户端地址模板落点（按平台清单，各平台线上版本独立）。
// 制品下载兜底注册为 /update/ 子树前缀而非通配 /update/releases/{key...}：通配与按平台
// 清单在 /update/releases/<arch>/latest.json 上重叠且互不包含，ServeMux 注册期即 panic
// （0.1.12 服务端启动即崩的根因）；前缀是清单模式的超集可裁决，相交路径归清单模式。
func (m *Module) RegisterPublicRoutes(mux *http.ServeMux) {
	mux.HandleFunc("GET /update/latest.json", m.HandleLatestManifest)
	mux.HandleFunc("GET /update/release-info.json", m.HandleReleaseInfo)
	mux.HandleFunc("GET /update/{target}/{arch}/latest.json", m.HandlePlatformManifest)
	mux.HandleFunc("GET /update/", m.HandleReleaseDownload)
}

// RegisterAdminRoutes 管理面（guard=权限守卫中间件，需 admin:release:manage）
func (m *Module) RegisterAdminRoutes(mux *http.ServeMux, guard func(http.HandlerFunc) http.Handler) {
	mux.Handle("POST /api/v1/admin/client-releases/presign", guard(m.HandlePresign))
	mux.Handle("POST /api/v1/admin/client-releases", guard(m.HandleRegister))
	mux.Handle("GET /api/v1/admin/client-releases", guard(m.HandleList))
	mux.Handle("POST /api/v1/admin/client-releases/publish", guard(m.HandlePublish))
	mux.Handle("POST /api/v1/admin/client-releases/revoke", guard(m.HandleRevoke))
	mux.Handle("POST /api/v1/admin/client-releases/rollback", guard(m.HandleRollback))
	mux.Handle("DELETE /api/v1/admin/client-releases/{id}", guard(m.HandleDelete))
}