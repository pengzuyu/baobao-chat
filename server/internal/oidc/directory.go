// directory.go：目录 API（组织生态出口 B 路，2026-11-28 拍板「两路都做」）。
// 生态应用后端持 OIDC access JWT 调用——与 userinfo 端点同信任面：①access JWT
// 签名（模块同源密钥，生态应用经 jwks 验签）+ exp；②oidc_access_token 行核对
// （jti 存在/未吊销/未过期/sub 一致）；③directory.read scope 把关（签发时已收敛
// 的行存档为准）。claims 出口（A 路，org scope）在 storage.go fillUserinfo。
// 各端点均只下发启用账号（2026-11-30）：停用/离职者不出现在任何目录接口里——此前不过滤
// 且 DTO 不带状态，通讯录同步会把已停用的人当成在职同步进第三方系统。
// 2026-11-30 增全员列表 GET /api/v1/directory/users（游标分页，含未挂部门用户）：此前只有
// 按部门取成员与带关键词搜索两条路，未挂部门的人无法枚举。
// 无上下文档（client_credentials/定时同步）本期不落码——出现需求时管理侧放开
// grant + scope 即可，代码零预留。
package oidc

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	jose "github.com/go-jose/go-jose/v4"
	"github.com/jackc/pgx/v5"
	"github.com/google/uuid"
	"github.com/zitadel/oidc/v3/pkg/oidc"

	"github.com/baobaochat/server/internal/org/api"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/httpx"
)

// DeptReader 目录出口消费的组织只读面（orgapi 接口组合——D02 §4 跨模块只 import
// api 包；main 注入 orgRepo，orgrepo.Repo 天然满足）
type DeptReader interface {
	orgapi.DeptTreeReaderWriter
	orgapi.DeptMembershipReaderWriter
	orgapi.UserReader
	ListUsers(ctx context.Context, f orgapi.UserListFilter) ([]orgapi.User, bool, error)
}

// dirIdentity 目录调用身份（验票成功后；uid=access 行 user_id，uuid 串直通）
type dirIdentity struct {
	uid      string
	clientID string
}

// dirAuthed 目录端点统一鉴权壳：OIDC access JWT 验票 → 业务。失败走 httpx 信封
// （1xxx 段映射 401、2001 映射 403，由 httpx 按码段定 HTTP 状态）。
func (m *Module) dirAuthed(next func(w http.ResponseWriter, r *http.Request, id dirIdentity)) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		id, err := m.storage.verifyDirectoryToken(r.Context(), r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		next(w, r, *id)
	}
}

func bearerToken(r *http.Request) string {
	const prefix = "Bearer "
	authz := r.Header.Get("Authorization")
	if !strings.HasPrefix(authz, prefix) {
		return ""
	}
	return strings.TrimSpace(authz[len(prefix):])
}

// accessJWTClaims access JWT 必要字段（zitadel AccessTokenClaims 子集：iss/iat/nbf
// 由库签发时保证；此处只取目录验票所需）
type accessJWTClaims struct {
	Subject    string                   `json:"sub"`
	Expiration int64                    `json:"exp"`
	JWTID      string                   `json:"jti"`
	ClientID   string                   `json:"azp"`
	Scope      oidc.SpaceDelimitedArray `json:"scope"`
}

// verifyAccessJWT 解析+验签+时效（验伪；活性在行核对——两段拆开便于单测）
func (s *Storage) verifyAccessJWT(raw string) (*accessJWTClaims, error) {
	if raw == "" {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "缺少 access token")
	}
	tok, err := jose.ParseSigned(raw, []jose.SignatureAlgorithm{jose.ES256})
	if err != nil {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "access token 格式非法")
	}
	payload, err := tok.Verify(&s.signingKey.key.PublicKey)
	if err != nil {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "access token 验签失败")
	}
	c := &accessJWTClaims{}
	if err := json.Unmarshal(payload, c); err != nil {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "access token claims 非法")
	}
	if s.now().After(time.Unix(c.Expiration, 0)) {
		return nil, errx.New(errx.CodeAuthTokenExpired, "access token 已过期")
	}
	return c, nil
}

// verifyDirectoryToken 目录 API 验票全链
func (s *Storage) verifyDirectoryToken(ctx context.Context, r *http.Request) (*dirIdentity, error) {
	c, err := s.verifyAccessJWT(bearerToken(r))
	if err != nil {
		return nil, err
	}
	return s.dirTokenRow(ctx, c)
}

// dirTokenRow 行核对 + scope 把关（jti 行缺失与吊销同语义拒；scopes 以行存档为准
// ——签发时 intersectScopes 已收敛，JWT 内 scope 不再采信）
func (s *Storage) dirTokenRow(ctx context.Context, c *accessJWTClaims) (*dirIdentity, error) {
	if c.JWTID == "" {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "access token 缺 jti")
	}
	var rawScopes []byte
	var expiresAt time.Time
	var revoked bool
	var uid string // oidc_access_token.user_id 已切 uuid，直扫 string
	var clientID string
	err := s.db.QueryRow(ctx, `
		SELECT scopes, expires_at, revoked, user_id, client_id
		FROM oidc_access_token WHERE id=$1`, c.JWTID).
		Scan(&rawScopes, &expiresAt, &revoked, &uid, &clientID)
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, errx.New(errx.CodeAuthTokenRevoked, "access token 无效（已吊销或不存在）")
		}
		return nil, errx.New(errx.CodeInternal, "目录验票失败")
	}
	if revoked {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "access token 已吊销")
	}
	if s.now().After(expiresAt) {
		return nil, errx.New(errx.CodeAuthTokenExpired, "access token 已过期")
	}
	// sub 必须是签发行 user_id（两侧同为用户 uid uuid 串，直接比对——不再 int64 解析）
	if c.Subject != uid {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "access token 主体不匹配")
	}
	var sc []string
	_ = json.Unmarshal(rawScopes, &sc)
	if !hasScope(sc, ScopeDirectoryRead) {
		return nil, errx.New(errx.CodePermPointDenied, "应用未获 directory.read scope")
	}
	return &dirIdentity{uid: uid, clientID: clientID}, nil
}

// ── 端点三件（只读；tenant=defaultTenant 单租户口径）─────────────────────────

// HandleDirectoryDepts GET /api/v1/directory/depts：组织树（id/parent_id 走 string
// 口径与 orgapi.DeptNode 对齐；附加 name_path 名称链——应用免再组树拼「研发中心/平台组」）
func (m *Module) HandleDirectoryDepts() http.HandlerFunc {
	return m.dirAuthed(func(w http.ResponseWriter, r *http.Request, _ dirIdentity) {
		tree, err := m.storage.org.ListTree(r.Context(), m.storage.defaultTenant)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "组织树读取失败"))
			return
		}
		names, parents := m.storage.deptTreeMaps(r.Context())
		httpx.OK(w, r, map[string]any{"items": dirDeptTree(tree, names, parents)})
	})
}

// dirDeptNode 目录树节点（本地 DTO——orgapi.DeptNode.Children 无法携带 name_path）
type dirDeptNode struct {
	ID       string        `json:"id,string"`
	ParentID string        `json:"parent_id,string,omitempty"` // 根=缺省
	Name     string        `json:"name"`
	Sort     int           `json:"sort"`
	Path     string        `json:"path"` // 物化 ID 路径（/1/7/23/）
	NamePath string        `json:"name_path"`
	Children []dirDeptNode `json:"children,omitempty"`
}

func dirDeptTree(nodes []orgapi.DeptNode, names map[int64]string, parents map[int64]int64) []dirDeptNode {
	out := make([]dirDeptNode, 0, len(nodes))
	for _, n := range nodes {
		item := dirDeptNode{
			ID:       strconv.FormatInt(n.ID, 10),
			Name:     n.Name,
			Sort:     n.Sort,
			Path:     n.Path,
			NamePath: deptNamePath(n.ID, names, parents),
			Children: dirDeptTree(n.Children, names, parents),
		}
		if n.ParentID != 0 {
			item.ParentID = strconv.FormatInt(n.ParentID, 10)
		}
		out = append(out, item)
	}
	return out
}

// HandleDirectoryDeptUsers GET /api/v1/directory/depts/{id}/users：部门成员
// （uid/姓名/工号/邮箱 + primary 标记；内部组织成员量小不分页；仅启用账号）
func (m *Module) HandleDirectoryDeptUsers() http.HandlerFunc {
	return m.dirAuthed(func(w http.ResponseWriter, r *http.Request, _ dirIdentity) {
		deptID, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil || deptID <= 0 {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "dept id 非法"))
			return
		}
		rows, err := m.storage.org.ListDeptUsers(r.Context(), m.storage.defaultTenant, deptID)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "部门成员读取失败"))
			return
		}
		items := make([]dirDeptUser, 0, len(rows))
		for _, row := range rows {
			u, err := m.storage.org.GetUser(r.Context(), row.UserID)
			// 用户行缺（历史残留）或非启用状态（停用/离职）——不下发不臆造
			if err != nil || u == nil || u.Status != orgapi.UserStatusActive {
				continue
			}
			items = append(items, dirDeptUser{
				UID:        row.UserID,
				Name:       u.DisplayName,
				EmployeeNo: u.EmployeeNo,
				Email:      u.Email,
				IsPrimary:  row.IsPrimary,
			})
		}
		httpx.OK(w, r, map[string]any{"items": items})
	})
}

type dirDeptUser struct {
	UID        string `json:"uid"` // 用户 uid（uuid 串）纯字符串直出
	Name       string `json:"name"`
	EmployeeNo string `json:"employee_no,omitempty"`
	Email      string `json:"email,omitempty"`
	IsPrimary  bool   `json:"is_primary"`
}

// HandleDirectoryUserSearch GET /api/v1/directory/users/search?q=：工号/姓名/邮箱
// 模糊搜（UserListFilter 同口径，limit 20）；带主部门 ID/名称/名称链；仅启用账号
func (m *Module) HandleDirectoryUserSearch() http.HandlerFunc {
	return m.dirAuthed(func(w http.ResponseWriter, r *http.Request, _ dirIdentity) {
		q := strings.TrimSpace(r.URL.Query().Get("q"))
		if q == "" {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "q 必填"))
			return
		}
		users, _, err := m.storage.org.ListUsers(r.Context(), orgapi.UserListFilter{
			TenantID: m.storage.defaultTenant, Keyword: q, Status: orgapi.UserStatusActive, Limit: 20,
		})
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "用户检索失败"))
			return
		}
		httpx.OK(w, r, map[string]any{"items": m.dirUsersWithDept(r.Context(), users)})
	})
}

// 全员列表每页条数：缺省与上限同为 100（即 UserListFilter.LimitOrDefault 的上限）
const (
	dirListPageDefault = 100
	dirListPageMax     = 100
)

// HandleDirectoryUserList GET /api/v1/directory/users?cursor=&limit=：全体启用账号，按 uid
// 升序游标分页。含未挂部门的用户（2026-11-30 补：此前只能按部门取成员或带关键词搜索，
// 未挂部门的人无法枚举，应用做全量人员同步会漏）。元素结构同 search；还有下一页时
// next_cursor=本页最后一条的 uid，否则缺省。
func (m *Module) HandleDirectoryUserList() http.HandlerFunc {
	return m.dirAuthed(func(w http.ResponseWriter, r *http.Request, _ dirIdentity) {
		resp, err := m.directoryUserList(r.Context(), r.URL.Query())
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, resp)
	})
}

// directoryUserList 全员列表主体（鉴权之外；单测直接调用）
func (m *Module) directoryUserList(ctx context.Context, q url.Values) (map[string]any, error) {
	cursor, limit := parseDirListParams(q)
	users, hasMore, err := m.storage.org.ListUsers(ctx, orgapi.UserListFilter{
		TenantID: m.storage.defaultTenant, Status: orgapi.UserStatusActive, Cursor: cursor, Limit: limit,
	})
	if err != nil {
		return nil, errx.New(errx.CodeInternal, "用户列表读取失败")
	}
	items := m.dirUsersWithDept(ctx, users)
	resp := map[string]any{"items": items}
	if hasMore && len(items) > 0 {
		resp["next_cursor"] = items[len(items)-1].UID // uid uuid 串直通
	}
	return resp, nil
}

// parseDirListParams 全员列表的 cursor（上一页末条 uid uuid 串直通，空=首页——
// 不再 int64 解析；非法串归空=从头，同时防 DB 侧 ::uuid cast 报错）与 limit（缺省/
// 非法=dirListPageDefault，超过上限截断）
func parseDirListParams(q url.Values) (cursor string, limit int) {
	cursor = strings.TrimSpace(q.Get("cursor"))
	if cursor != "" && uuid.Validate(cursor) != nil {
		cursor = ""
	}
	limit = dirListPageDefault
	if v, err := strconv.Atoi(q.Get("limit")); err == nil && v > 0 {
		limit = v
	}
	if limit > dirListPageMax {
		limit = dirListPageMax
	}
	return cursor, limit
}

// dirUsersWithDept 用户行 → 目录 DTO，补主部门三件（dept_id/dept_name/dept_path；未挂部门
// 或组织树读取失败时不补——不因此让整个列表失败）
func (m *Module) dirUsersWithDept(ctx context.Context, users []orgapi.User) []dirUser {
	names, parents := m.storage.deptTreeMaps(ctx)
	items := make([]dirUser, 0, len(users))
	for i := range users {
		item := dirUser{
			UID:        users[i].ID,
			Name:       users[i].DisplayName,
			EmployeeNo: users[i].EmployeeNo,
			Email:      users[i].Email,
		}
		if rows, err := m.storage.org.ListUserDepts(ctx, m.storage.defaultTenant, users[i].ID); err == nil && len(rows) > 0 {
			primary := rows[0]
			for _, row := range rows {
				if row.IsPrimary {
					primary = row
					break
				}
			}
			item.DeptID = primary.DeptID
			item.DeptName = names[primary.DeptID]
			item.DeptPath = deptNamePath(primary.DeptID, names, parents)
		}
		items = append(items, item)
	}
	return items
}

type dirUser struct {
	UID        string `json:"uid"` // 用户 uid（uuid 串）纯字符串直出
	Name       string `json:"name"`
	EmployeeNo string `json:"employee_no,omitempty"`
	Email      string `json:"email,omitempty"`
	DeptID     int64  `json:"dept_id,string,omitempty"`
	DeptName   string `json:"dept_name,omitempty"`
	DeptPath   string `json:"dept_path,omitempty"`
}
