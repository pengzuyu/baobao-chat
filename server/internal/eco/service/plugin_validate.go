// 插件包校验器（D22 §3.3 / L1：服务端发布第一道；客户端落盘前复跑同规则）。
//
// 职责：zip → manifest 快照（组件统计/权限声明）。全部规则：
//   - 包 ≤10MB；
//   - 清单三目录名识别（.bbc-plugin 优先 → .claude-plugin → .zcode-plugin），
//     兼容「顶层单目录 / 根即内容」两种打包形态；
//   - name/version/description 规则（同 skill 口径）；
//   - 全条目 zip slip 检查（.. / 绝对路径拒绝）；
//   - 组件目录存在性（显式声明优先，缺省扫默认目录）；
//   - .mcp.json（或内联 mcpServers 对象）可解析、server 名合法、stdio 有
//     command / HTTP 有 url；
//   - hooks.json 可解析（不执行）；
//   - 身份使用探测（${BBC_USER_TOKEN}）与 config 声明收集（安装确认页语料）；
//   - README.md 提取（D39：根优先→清单目录内，≤64KB，CRLF 归一）；
//   - bbc.ui 界面块（D45 §4）：视图清单 / 后端地址声明逐项校验，包上限按
//     「带不带视图」分两档，上传体检（主题变量引用、写死颜色处数）。
package ecoservice

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/url"
	"path"
	"regexp"
	"sort"
	"strings"

	errx "github.com/baobaochat/server/internal/platform/errors"
)

// PluginMaxPackageBytes 包体上限（D22 §3.1）
const PluginMaxPackageBytes = 10 << 20

// PluginMaxReadmeBytes README.md 上限（D39 拍板 3：超限拒不截断）
const PluginMaxReadmeBytes = 64 << 10

// 带界面插件（bbc.ui.views 非空）的放宽上限（D41 决策 5 / D45 §4）：含图表、
// 编辑器、字体的企业 SPA 很容易超 4MB 单文件。不带视图的包沿用 10MB / 64MB 一档。
// 收包时先按大档收，读完清单知道不带视图再按小档补判（validatePluginPackage）
//
// 2026-12-24 起放宽档也覆盖「带静态资源的扩展块」：`bbc.ext.<kind>.assets == true`
// 的包（语音包等纯资源型插件）与带视图同档——资源型插件不该因为宿主没画界面
// 就被卡在 10MB；判档只看「包要带大文件」这个事实，不看它属于哪种插件
const (
	PluginMaxPackageBytesUI = 32 << 20
	PluginMaxTotalBytesUI   = 128 << 20
	PluginMaxFileBytesUI    = 16 << 20
	PluginMaxUiEntries      = 2000
)

// bbc.ext 扩展块上限（防把 ext 当无限制的夹带通道）：kind 数 ≤8、单块原始 JSON
// ≤64KB——ext 是「声明」，大资源放包内文件（ui/ 等）由体积档管，不放声明里
const (
	pluginMaxExtBlocks = 8
	pluginMaxExtBytes  = 64 << 10
)

// 视图入口 / 图标上限（D45 §4）
const (
	PluginMaxEntryBytes = 256 << 10
	PluginMaxIconBytes  = 64 << 10

	pluginMaxViews = 8
)

// PluginMaxTotalBytes / PluginMaxEntries 解压累计上限（zip bomb 防线）：单条目
// 各限 10MB 不够——压缩比 1000:1 的包能解出 GB 级且全部载入内存 map；个人上传
// 对所有登录用户开放，没有这两道上限等于一个登录态就能打满服务端内存
const (
	PluginMaxTotalBytes = 64 << 20
	PluginMaxEntries    = 4000
)

// HookDisclosure hooks 披露单条（D50 §4；与 Runtime hooks.json 同形）
type HookDisclosure struct {
	Event   string `json:"event"`
	Matcher string `json:"matcher"`
	Command string `json:"command"`
	Timeout uint64 `json:"timeout"`
	Async   bool   `json:"async"`
}

// PluginComponents 组件统计（manifest 快照）
type PluginComponents struct {
	Skills     int  `json:"skills"`
	McpServers int  `json:"mcpServers"`
	Commands   int  `json:"commands"`
	Agents     int  `json:"agents"`
	Hooks      bool `json:"hooks"`
	// UI 视图数（D45：带界面的插件，目录检索 component=app）
	UI int `json:"ui"`
	// Ext 客户端扩展块种类数（bbc.ext 下去重后的 kind 数；目录检索 component=<kind>）
	Ext int `json:"ext"`
}

// PluginConfigDecl 配置项声明完整形态（D53，bbc.config[] 原样快照）。
// ConfigKeys/ConfigSecrets 是它的两列投影（老客户端与已入库快照只认那两个）
type PluginConfigDecl struct {
	Key         string `json:"key"`
	Label       string `json:"label,omitempty"`
	Type        string `json:"type,omitempty"`
	Required    bool   `json:"required,omitempty"`
	Description string `json:"description,omitempty"`
	Placeholder string `json:"placeholder,omitempty"`
}

// PluginManifest 校验器产出的清单快照（存 pkg/version.manifest 列）
type PluginManifest struct {
	Name         string           `json:"name"`
	Version      string           `json:"version"`
	Description  string           `json:"description"`
	Components   PluginComponents `json:"components"`
	Risk         string           `json:"risk,omitempty"`     // low|medium|high（bbc.risk）
	Category     string           `json:"category,omitempty"` // bbc.category（pkg 元数据同步）
	NetAllow     []string         `json:"netAllow,omitempty"` // v0.1 仅展示
	UsesIdentity bool             `json:"usesIdentity"`       // .mcp.json 出现 ${BBC_USER_TOKEN} 或声明 x-bbc-auth（D38）
	// AuthAudiences 统一身份受众清单（D38 §5：x-bbc-auth 声明的 server url——
	// 安装确认页明示「将以你的身份访问…」的目的地）
	AuthAudiences []string `json:"authAudiences,omitempty"`
	ConfigKeys    []string `json:"configKeys,omitempty"` // bbc.config 声明（详情页配置表单）
	// ConfigSecrets secret 型配置键（L4：客户端分流钥匙串存储的判定依据）
	ConfigSecrets []string `json:"configSecrets,omitempty"`
	// ConfigDecls 配置项声明完整形态（D53）：label/description/placeholder 是
	// 给人看的填报指引，required 决定「未填不许激活」。ConfigKeys/ConfigSecrets
	// 是本字段的两列投影——老客户端与已入库 jsonb 快照只认那两个，保留不动
	ConfigDecls []PluginConfigDecl `json:"configDecls,omitempty"`
	// DisplayName 人类可读显示名（bbc.displayName，中文允许；name 被 ID 正则
	// 锁死为标识，市场/管理面标题显示优先用它，缺省回落 name）
	DisplayName string `json:"displayName,omitempty"`
	// UI 界面块快照（D45 §4）：带视图时才有
	UI *PluginUI `json:"ui,omitempty"`
	// HooksList hooks 披露明细（D50 §4）：事件 × matcher × 命令原文——安装确认页
	// 逐条披露；空=无 hooks
	HooksList []HookDisclosure `json:"hooksList,omitempty"`
	// Ext 客户端扩展块（2026-12-24 拍板「市场只管最关键的，其余客户端自己来」）：
	// `bbc.ext.<kind>` 原样透传进快照，服务端不解析语义、不按 kind 加白名单——
	// 新插件类型（语音包等）只改客户端。kind 须合法标识（同 plugin id 规则），
	// 值须是 JSON 对象；上限条数与单块字节数见 pluginMaxExt*。装了没人消费的
	// ext 块=装了没反应，与 hooks 同款语义（宿主能力由客户端决定，不由市场把关）
	Ext map[string]json.RawMessage `json:"ext,omitempty"`
}

// PluginUIView 视图摘要（图标路径不进快照——客户端从包内读并转 data URL）
type PluginUIView struct {
	ID             string `json:"id"`
	Title          string `json:"title"`
	Placement      string `json:"placement"`
	Order          int    `json:"order"`
	DefaultVisible bool   `json:"defaultVisible"`
	Nav            string `json:"nav"`
}

// PluginUI 界面块快照：视图摘要 + 后端地址声明 + 上传体检（体检只提示不拒绝）
type PluginUI struct {
	Views           []PluginUIView `json:"views"`
	HasAPI          bool           `json:"hasApi"`
	APIBaseURL      string         `json:"apiBaseUrl,omitempty"`
	APIAllowedPaths []string       `json:"apiAllowedPaths,omitempty"`
	APIScopes       []string       `json:"apiScopes,omitempty"`
	BbcAPIAllow     []string       `json:"bbcApiAllow,omitempty"`
	UsesThemeVars   bool           `json:"usesThemeVars"`
	HardcodedColors int            `json:"hardcodedColors"`
}

// pluginJSONRaw plugin.json 原始形态（组件字段 string=路径；mcpServers 两态）
type pluginJSONRaw struct {
	Name        string          `json:"name"`
	Version     string          `json:"version"`
	Description string          `json:"description"`
	Author      json.RawMessage `json:"author"`
	Skills      json.RawMessage `json:"skills"`
	Commands    json.RawMessage `json:"commands"`
	Agents      json.RawMessage `json:"agents"`
	McpServers  json.RawMessage `json:"mcpServers"` // string=路径 | object=内联
	Hooks       json.RawMessage `json:"hooks"`
	BBC         *pluginBBCRaw   `json:"bbc"`
}

// pluginBBCRaw bbc 扩展块原始形态
type pluginBBCRaw struct {
	Risk        string   `json:"risk"`
	Category    string   `json:"category"`
	DisplayName string   `json:"displayName"`
	NetAllow    []string `json:"netAllow"`
	Config      []struct {
		Key         string `json:"key"`
		Label       string `json:"label"`
		Type        string `json:"type"`
		Required    bool   `json:"required"`
		Description string `json:"description"`
		Placeholder string `json:"placeholder"`
	} `json:"config"`
	// UI 界面块（D45 §4）：views 视图清单；api / bbcApi 插件级、各视图共用
	UI *pluginUIRaw `json:"ui"`
	// Ext 客户端扩展块（透传，语义由客户端解释；服务端只管 kind 合法 + 值是对象 + 体积）
	Ext map[string]json.RawMessage `json:"ext"`
}

// pluginUIRaw bbc.ui 原始形态。order / defaultVisible 用指针区分「没写」与「写了 0 / false」
type pluginUIRaw struct {
	Views []struct {
		ID             string `json:"id"`
		Title          string `json:"title"`
		Icon           string `json:"icon"`
		Placement      string `json:"placement"`
		Entry          string `json:"entry"`
		Order          *int   `json:"order"`
		DefaultVisible *bool  `json:"defaultVisible"`
		Nav            string `json:"nav"`
	} `json:"views"`
	API *struct {
		BaseURL      string   `json:"baseUrl"`
		AllowedPaths []string `json:"allowedPaths"`
		Scopes       []string `json:"scopes"`
	} `json:"api"`
	BbcAPI *struct {
		Allow []string `json:"allow"`
	} `json:"bbcApi"`
}

// mcpJSONRaw .mcp.json 形态：{"mcpServers": {name: {command|url,...}}}
type mcpJSONRaw struct {
	McpServers map[string]json.RawMessage `json:"mcpServers"`
}

// pluginValidateResult 校验产出（D39：readme 独立于 manifest 快照——插件级
// 元数据随最新上传对齐非版本快照；ComponentFiles 供客户端复跑对照）
type pluginValidateResult struct {
	Manifest       *PluginManifest
	ComponentFiles []string
	Readme         string // README.md 内容（CRLF→LF 归一；空=无）
}

type mcpServerRaw struct {
	Command string            `json:"command"`
	URL     string            `json:"url"`
	Args    []string          `json:"args"`
	Env     map[string]string `json:"env"`
	Headers map[string]string `json:"headers"`
	// XBbcAuth 统一身份声明（D38 §5：{"type":"obo","scope":[...]}；仅 HTTP 可声明）
	XBbcAuth json.RawMessage `json:"x-bbc-auth"`
}

var (
	rePluginID    = regexp.MustCompile(`^[a-z0-9][a-z0-9._-]{0,63}$`)
	reMcpServerID = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`)
	reIdentityVar = regexp.MustCompile(`\$\{BBC_USER_(?:TOKEN|ID|NAME)\}`)
	reViewID      = regexp.MustCompile(`^[a-z0-9][a-z0-9-]{0,31}$`)
	reApiScope    = regexp.MustCompile(`^[a-z][a-z0-9:_-]{0,63}$`)
	// 上传体检用（只提示不拒绝，从宽匹配、不做语法级判定）
	reThemeVar  = regexp.MustCompile(`var\(--(?:color|bbc)-`)
	reHexColor  = regexp.MustCompile(`#[0-9a-fA-F]{3,8}\b`)
	reFuncColor = regexp.MustCompile(`\brgba?\(|\bhsla?\(`)
)

// manifestDirs 清单识别顺序（D22 §0 决策 1：三名都认，bbc 优先）
var manifestDirs = []string{".bbc-plugin", ".claude-plugin", ".zcode-plugin"}

// validatePluginPackage 校验 zip 包并产出 manifest 快照、组件路径集合与 README。
// README 提取（D39 §3.2）：包根优先 → 命中的清单目录内次之，只认大写
// README.md；≤64KB 超限拒；CRLF 归一 LF；空白视为无。
func validatePluginPackage(pkg []byte) (*pluginValidateResult, error) {
	// 包上限分两档（D45 §4）：带视图 ≤32MB，不带沿用 10MB。先按大档收；只读清单
	// （小文件）判断带不带视图，再定后面全量载入的各道上限——zip bomb 在不带视图
	// 的档位上仍然只解到 64MB 就停
	if len(pkg) > PluginMaxPackageBytesUI {
		return nil, errx.New(errx.CodeBadRequest, fmt.Sprintf("包体超限（>%dMB）", PluginMaxPackageBytesUI>>20))
	}
	zr, err := zip.NewReader(bytes.NewReader(pkg), int64(len(pkg)))
	if err != nil {
		return nil, errx.New(errx.CodeBadRequest, "zip 解析失败: "+err.Error())
	}
	raw, base, manifestDir, found, err := readPluginManifest(zr)
	if err != nil {
		return nil, err
	}
	if !found {
		return nil, errx.New(errx.CodeBadRequest,
			"未找到插件清单（.bbc-plugin/.claude-plugin/.zcode-plugin/plugin.json 任一）")
	}
	// 判档：带视图（bbc.ui.views 非空）或带静态资源的扩展块（bbc.ext.<kind>.assets=true）
	// 走大档；两者都是「包里有大文件」的信号。ext 块本身的合法性在下面 bbc 扩展段校验，
	// 这里只看 assets 标志定上限（坏 ext 块最终仍会被拒，不会因先放大档而放过）
	hasViews := raw.BBC != nil && raw.BBC.UI != nil && len(raw.BBC.UI.Views) > 0
	bigTier := hasViews || extHasAssets(raw.BBC)
	maxPkg, maxTotal, maxFile := PluginMaxPackageBytes, PluginMaxTotalBytes, PluginMaxPackageBytes
	if bigTier {
		maxPkg, maxTotal, maxFile = PluginMaxPackageBytesUI, PluginMaxTotalBytesUI, PluginMaxFileBytesUI
	}
	if len(pkg) > maxPkg {
		return nil, errx.New(errx.CodeBadRequest, fmt.Sprintf("包体超限（>%dMB）", maxPkg>>20))
	}
	uiPrefix := "ui/"
	if base != "" {
		uiPrefix = base + "/ui/"
	}

	files := map[string][]byte{} // 清洗后名 → 内容（小文件全载；上限见上面分档）
	total := 0
	uiFiles := 0
	for _, f := range zr.File {
		if f.FileInfo().IsDir() {
			continue
		}
		if len(files) >= PluginMaxEntries {
			return nil, errx.New(errx.CodeBadRequest, fmt.Sprintf("包内文件数超限（>%d）", PluginMaxEntries))
		}
		name := path.Clean(f.Name)
		if strings.HasPrefix(name, "../") || strings.HasPrefix(name, "/") || name == ".." ||
			strings.Contains(f.Name, "\\") {
			return nil, errx.New(errx.CodeBadRequest, "包内路径非法（zip slip）: "+f.Name)
		}
		if len(name) > 255 {
			return nil, errx.New(errx.CodeBadRequest, "包内路径过长: "+f.Name)
		}
		// 单文件上限只对大档的包显式拒（16MB）；小档沿用旧行为（读到 10MB 截止）
		if bigTier && f.UncompressedSize64 > uint64(maxFile) {
			return nil, errx.New(errx.CodeBadRequest,
				fmt.Sprintf("单文件超限（>%dMB）: %s", maxFile>>20, name))
		}
		if bigTier && strings.HasPrefix(name, uiPrefix) {
			uiFiles++
			if uiFiles > PluginMaxUiEntries {
				return nil, errx.New(errx.CodeBadRequest,
					fmt.Sprintf("ui/ 下文件数超限（>%d）", PluginMaxUiEntries))
			}
		}
		rc, oerr := f.Open()
		if oerr != nil {
			return nil, errx.New(errx.CodeBadRequest, "包内文件读取失败: "+f.Name)
		}
		data, rerr := io.ReadAll(io.LimitReader(rc, int64(maxFile)+1))
		rc.Close()
		if rerr != nil {
			return nil, errx.New(errx.CodeBadRequest, "包内文件读取失败: "+f.Name)
		}
		if bigTier && len(data) > maxFile {
			return nil, errx.New(errx.CodeBadRequest,
				fmt.Sprintf("单文件超限（>%dMB）: %s", maxFile>>20, name))
		}
		total += len(data)
		if total > maxTotal {
			return nil, errx.New(errx.CodeBadRequest, fmt.Sprintf("包内解压总量超限（>%dMB）", maxTotal>>20))
		}
		files[name] = data
	}

	m := &PluginManifest{Name: raw.Name, Version: raw.Version, Description: raw.Description}
	if !rePluginID.MatchString(m.Name) {
		return nil, errx.New(errx.CodeBadRequest, "name 非法（小写字母数字与 . _ -，≤64，字母数字开头）")
	}
	if !validSemver(m.Version) {
		return nil, errx.New(errx.CodeBadRequest, "version 须语义化（x.y.z）")
	}
	if strings.TrimSpace(m.Description) == "" {
		return nil, errx.New(errx.CodeBadRequest, "description 必填")
	}
	if len([]rune(m.Description)) > 200 {
		return nil, errx.New(errx.CodeBadRequest, "description ≤200 字")
	}

	join := func(p string) string {
		if base != "" {
			return base + "/" + strings.TrimPrefix(p, "./")
		}
		return strings.TrimPrefix(p, "./")
	}

	// 组件目录解析（显式声明优先；缺省默认目录）
	skillDir, cmdDir, agentDir := "skills", "commands", "agents"
	if s := rawString(raw.Skills); s != "" {
		skillDir = s
	}
	if s := rawString(raw.Commands); s != "" {
		cmdDir = s
	}
	if s := rawString(raw.Agents); s != "" {
		agentDir = s
	}

	// skills/commands/agents 计数（声明目录存在性校验：显式声明但目录空 → 拒）
	// 形态：skills 为 `<dir>/SKILL.md` 或 `<dir>/<name>/SKILL.md`（一层子目录——
	// Claude 生态标准形态）；commands/agents 为 `<dir>/*.md`（不嵌套）
	componentFiles := []string{}
	countGlob := func(dir string, suffix string, explicit bool, nested bool) int {
		n := 0
		prefix := join(dir) + "/"
		for name := range files {
			if !strings.HasPrefix(name, prefix) || !strings.HasSuffix(name, suffix) {
				continue
			}
			rest := strings.TrimPrefix(name, prefix)
			depth := strings.Count(rest, "/")
			ok := depth == 0 || (nested && depth == 1)
			if ok {
				n++
				componentFiles = append(componentFiles, name)
			}
		}
		if explicit && n == 0 {
			return -1
		}
		return n
	}
	if n := countGlob(skillDir, "SKILL.md", rawString(raw.Skills) != "", true); n < 0 {
		return nil, errx.New(errx.CodeBadRequest, "声明的 skills 目录缺失或为空: "+skillDir)
	} else {
		m.Components.Skills = n
	}
	if n := countGlob(cmdDir, ".md", rawString(raw.Commands) != "", false); n < 0 {
		return nil, errx.New(errx.CodeBadRequest, "声明的 commands 目录缺失或为空: "+cmdDir)
	} else {
		m.Components.Commands = n
	}
	if n := countGlob(agentDir, ".md", rawString(raw.Agents) != "", false); n < 0 {
		return nil, errx.New(errx.CodeBadRequest, "声明的 agents 目录缺失或为空: "+agentDir)
	} else {
		m.Components.Agents = n
	}

	// MCP：内联对象或路径（缺省 .mcp.json）
	authAudiences := []string{} // D38：x-bbc-auth 受众收集（确认页目的地语料）
	mcpRaw := raw.McpServers
	if s := rawString(mcpRaw); s != "" {
		data, ok := files[join(s)]
		if !ok {
			return nil, errx.New(errx.CodeBadRequest, "声明的 mcpServers 文件缺失: "+s)
		}
		mcpRaw = json.RawMessage(data)
		componentFiles = append(componentFiles, join(s))
	} else if mcpRaw == nil {
		if data, ok := files[join(".mcp.json")]; ok {
			mcpRaw = json.RawMessage(data)
			componentFiles = append(componentFiles, join(".mcp.json"))
		}
	}
	mcpText := string(mcpRaw)
	if mcpRaw != nil {
		// 两种形态：.mcp.json 文件（{"mcpServers":{...}} 包裹）或 plugin.json
		// 内联（字段值即 servers map 本体）
		servers := parseMcpServers(mcpRaw)
		if servers == nil {
			return nil, errx.New(errx.CodeBadRequest, "MCP 定义解析失败")
		}
		if len(servers) == 0 {
			return nil, errx.New(errx.CodeBadRequest, "MCP 定义须含至少一个 server（mcpServers）")
		}
		for name, body := range servers {
			if !reMcpServerID.MatchString(name) {
				return nil, errx.New(errx.CodeBadRequest, "MCP server 名非法: "+name)
			}
			var srv mcpServerRaw
			if err := json.Unmarshal(body, &srv); err != nil {
				return nil, errx.New(errx.CodeBadRequest, "MCP server "+name+" 定义非法: "+err.Error())
			}
			if srv.Command == "" && srv.URL == "" {
				return nil, errx.New(errx.CodeBadRequest, "MCP server "+name+" 须含 command（stdio）或 url（HTTP）")
			}
			if srv.URL != "" && !strings.HasPrefix(srv.URL, "http://") && !strings.HasPrefix(srv.URL, "https://") {
				return nil, errx.New(errx.CodeBadRequest, "MCP server "+name+" url 须 http(s)://")
			}
			// D38 拍板 5：url 只许打包写死——禁止引用任何变量（票不可被引到用户可控地址）
			if srv.URL != "" && strings.Contains(srv.URL, "${") {
				return nil, errx.New(errx.CodeBadRequest,
					"MCP server "+name+" url 禁止引用变量（只许打包写死——D38 拍板 5）")
			}
			// x-bbc-auth 结构校验（D38 §5）：type=obo；stdio 不可声明（拍板 8）
			if len(srv.XBbcAuth) > 0 && string(srv.XBbcAuth) != "null" {
				if srv.Command != "" {
					return nil, errx.New(errx.CodeBadRequest,
						"MCP server "+name+" 为 stdio 形态不可声明 x-bbc-auth（D38：stdio 永不需要令牌）")
				}
				var auth struct {
					Type  string   `json:"type"`
					Scope []string `json:"scope"`
				}
				if err := json.Unmarshal(srv.XBbcAuth, &auth); err != nil {
					return nil, errx.New(errx.CodeBadRequest, "MCP server "+name+" x-bbc-auth 解析失败: "+err.Error())
				}
				if auth.Type != "obo" {
					return nil, errx.New(errx.CodeBadRequest, "MCP server "+name+" x-bbc-auth.type 仅支持 obo")
				}
				if srv.URL != "" {
					authAudiences = append(authAudiences, srv.URL)
				}
			}
		}
		m.Components.McpServers = len(servers)
	}
	// 身份使用探测（D38 批6）：旧 ${BBC_USER_TOKEN} 占位 或 x-bbc-auth 声明。
	// 受众清单排序输出：上方按 map 遍历收集、顺序每次随机——校验结果须确定可复现
	// （2026-11-26 顺修：曾致 TestValidatePluginPackage_XBbcAuth 偶发失败）
	sort.Strings(authAudiences)
	m.UsesIdentity = reIdentityVar.MatchString(mcpText) || len(authAudiences) > 0
	m.AuthAudiences = authAudiences

	// hooks：结构校验（D50；运行时执行面=客户端 Runtime，市场只把关结构与体量）
	// 事件名 ∈ 白名单、matcher 可编译、type=command、command 非空 ≤8KB、
	// timeout 1-600、条数 ≤64。校验失败整包拒（与 skills/mcp 同级）
	if s := rawString(raw.Hooks); s != "" {
		data, ok := files[join(s)]
		if !ok {
			return nil, errx.New(errx.CodeBadRequest, "声明的 hooks 文件缺失: "+s)
		}
		list, err := validateHooksJSON(data)
		if err != nil {
			return nil, errx.New(errx.CodeBadRequest, "hooks 校验失败（"+s+"）: "+err.Error())
		}
		m.Components.Hooks = true
		m.HooksList = list
	} else if data, ok := files[join("hooks/hooks.json")]; ok {
		list, err := validateHooksJSON(data)
		if err != nil {
			return nil, errx.New(errx.CodeBadRequest, "hooks/hooks.json 校验失败: "+err.Error())
		}
		m.Components.Hooks = true
		m.HooksList = list
	}

	// bbc 扩展块
	if raw.BBC != nil {
		m.Risk = raw.BBC.Risk
		switch m.Risk {
		case "", "low", "medium", "high":
		default:
			return nil, errx.New(errx.CodeBadRequest, "bbc.risk ∈ low|medium|high")
		}
		m.Category = raw.BBC.Category
		// 显示名（中文允许，仅展示面；name 仍是标识与对账键不受影响）
		if dn := strings.TrimSpace(raw.BBC.DisplayName); dn != "" {
			if len([]rune(dn)) > 50 {
				return nil, errx.New(errx.CodeBadRequest, "bbc.displayName ≤50 字")
			}
			m.DisplayName = dn
		}
		m.NetAllow = raw.BBC.NetAllow
		seenKeys := map[string]bool{}
		for _, c := range raw.BBC.Config {
			if !reMcpServerID.MatchString(c.Key) {
				return nil, errx.New(errx.CodeBadRequest, "bbc.config key 非法: "+c.Key)
			}
			if seenKeys[c.Key] {
				return nil, errx.New(errx.CodeBadRequest, "bbc.config key 重复: "+c.Key)
			}
			seenKeys[c.Key] = true
			if c.Type != "" && c.Type != "secret" && c.Type != "string" {
				return nil, errx.New(errx.CodeBadRequest, "bbc.config type ∈ secret|string: "+c.Key)
			}
			// 填报指引（D53）：给人看的说明，只校长度、不解释内容
			if len([]rune(c.Label)) > 30 {
				return nil, errx.New(errx.CodeBadRequest, "bbc.config label ≤30 字: "+c.Key)
			}
			if len([]rune(c.Description)) > 200 {
				return nil, errx.New(errx.CodeBadRequest, "bbc.config description ≤200 字: "+c.Key)
			}
			if len([]rune(c.Placeholder)) > 60 {
				return nil, errx.New(errx.CodeBadRequest, "bbc.config placeholder ≤60 字: "+c.Key)
			}
			m.ConfigKeys = append(m.ConfigKeys, c.Key)
			if c.Type == "secret" {
				m.ConfigSecrets = append(m.ConfigSecrets, c.Key)
			}
			m.ConfigDecls = append(m.ConfigDecls, PluginConfigDecl{
				Key:         c.Key,
				Label:       c.Label,
				Type:        c.Type,
				Required:    c.Required,
				Description: c.Description,
				Placeholder: c.Placeholder,
			})
		}
	}

	// 界面块（D45 §4）：views 非空即算一类组件；快照带视图摘要、后端地址声明与上传体检
	if raw.BBC != nil && raw.BBC.UI != nil {
		ui, n, uerr := validatePluginUI(raw.BBC.UI, files, join)
		if uerr != nil {
			return nil, uerr
		}
		m.UI, m.Components.UI = ui, n
	}

	// 扩展块（bbc.ext）：透传不解释——kind 合法标识、值是 JSON 对象、条数/字节有上限。
	// 这里不做任何「宿主认不认识这个 kind」的判断：客户端装了不认识的块只是没反应
	if raw.BBC != nil && len(raw.BBC.Ext) > 0 {
		if len(raw.BBC.Ext) > pluginMaxExtBlocks {
			return nil, errx.New(errx.CodeBadRequest, fmt.Sprintf("bbc.ext 块数超限（>%d）", pluginMaxExtBlocks))
		}
		ext := map[string]json.RawMessage{}
		for kind, body := range raw.BBC.Ext {
			if !rePluginID.MatchString(kind) {
				return nil, errx.New(errx.CodeBadRequest, "bbc.ext kind 非法: "+kind)
			}
			if len(body) > pluginMaxExtBytes {
				return nil, errx.New(errx.CodeBadRequest, "bbc.ext."+kind+" 超限（>64KB）")
			}
			var probe map[string]json.RawMessage
			if err := json.Unmarshal(body, &probe); err != nil || probe == nil {
				return nil, errx.New(errx.CodeBadRequest, "bbc.ext."+kind+" 须为 JSON 对象")
			}
			ext[kind] = body
		}
		m.Ext = ext
		m.Components.Ext = len(ext)
	}

	// 至少携带一类组件（空插件拒绝）。组件 = 服务端认识的传统组件 ∪ 任意 bbc.ext 块。
	// hooks 不算：它只是 JSON 合法性校验、无宿主执行器语义——但 ext 块算：它是客户端
	// 自己声明自己消费的东西，市场不替宿主判断「这个能不能用」（2026-12-24 拍板）
	if m.Components.Skills+m.Components.McpServers+m.Components.Commands+m.Components.Agents+m.Components.UI+m.Components.Ext == 0 {
		return nil, errx.New(errx.CodeBadRequest, "插件未携带任何组件（skills/工具/命令/专家/界面/bbc.ext 至少其一；hooks 暂不支持执行，不能单独成包）")
	}

	// README 提取（D39 §3.2）：包根优先 → 命中的清单目录内次之；命中即止
	// （即使空白也不再探测次选）；超限拒；不进组件清单（非组件）
	readme := ""
	for _, p := range []string{"README.md", manifestDir + "/README.md"} {
		data, ok := files[join(p)]
		if !ok {
			continue
		}
		if len(data) > PluginMaxReadmeBytes {
			return nil, errx.New(errx.CodeBadRequest, "README.md 超限（>64KB）")
		}
		if s := strings.ReplaceAll(string(data), "\r\n", "\n"); strings.TrimSpace(s) != "" {
			readme = s
		}
		break
	}
	return &pluginValidateResult{Manifest: m, ComponentFiles: componentFiles, Readme: readme}, nil
}

func parsePluginJSON(data []byte) (pluginJSONRaw, error) {
	var raw pluginJSONRaw
	if err := json.Unmarshal(data, &raw); err != nil {
		return raw, errx.New(errx.CodeBadRequest, "plugin.json 解析失败: "+err.Error())
	}
	return raw, nil
}

// extHasAssets 任一扩展块声明 assets:true（判体积档用，见 bigTier）。块本身坏不坏
// 不在这里管——只认这个标志；坏块后面 bbc.ext 段会拒
func extHasAssets(bbc *pluginBBCRaw) bool {
	if bbc == nil {
		return false
	}
	for _, body := range bbc.Ext {
		var probe struct {
			Assets bool `json:"assets"`
		}
		if json.Unmarshal(body, &probe) == nil && probe.Assets {
			return true
		}
	}
	return false
}

// parseMcpServers 两形态归一：文件形态（{"mcpServers":{...}}）→ 内联形态
// （servers map 本体）；解析失败返回 nil
func parseMcpServers(raw json.RawMessage) map[string]json.RawMessage {
	var doc mcpJSONRaw
	if err := json.Unmarshal(raw, &doc); err == nil && len(doc.McpServers) > 0 {
		return doc.McpServers
	}
	var inline map[string]json.RawMessage
	if err := json.Unmarshal(raw, &inline); err == nil && len(inline) > 0 {
		// 内联形态：值须都是对象（server 定义）；混入标量视为解析失败
		for _, v := range inline {
			trimmed := strings.TrimSpace(string(v))
			if !strings.HasPrefix(trimmed, "{") {
				return nil
			}
		}
		return inline
	}
	return nil
}

// rawString JSON 字段为字符串时取值（其他形态返回空）
func rawString(v json.RawMessage) string {
	if len(v) == 0 {
		return ""
	}
	var s string
	if err := json.Unmarshal(v, &s); err != nil {
		return ""
	}
	return strings.TrimSpace(s)
}

// readPluginManifest 只读清单（全量载入之前调用）：三目录名识别、兼容「顶层单目录 /
// 根即内容」两种打包形态（D22 §0 决策 1：三名都认，bbc 优先）。返回的 base 供后续
// 路径拼接（顶层单目录名；根即内容时为空）。
func readPluginManifest(zr *zip.Reader) (raw pluginJSONRaw, base, manifestDir string, found bool, err error) {
	byName := make(map[string]*zip.File, len(zr.File))
	for _, f := range zr.File {
		if !f.FileInfo().IsDir() {
			byName[path.Clean(f.Name)] = f
		}
	}
	tryLoad := func(f *zip.File, dir, b string) error {
		rc, oerr := f.Open()
		if oerr != nil {
			return errx.New(errx.CodeBadRequest, "包内文件读取失败: "+f.Name)
		}
		data, rerr := io.ReadAll(io.LimitReader(rc, PluginMaxPackageBytes))
		rc.Close()
		if rerr != nil {
			return errx.New(errx.CodeBadRequest, "包内文件读取失败: "+f.Name)
		}
		var perr error
		if raw, perr = parsePluginJSON(data); perr != nil {
			return perr
		}
		base, manifestDir, found = b, dir, true
		return nil
	}
	for _, dir := range manifestDirs {
		if f, ok := byName[dir+"/plugin.json"]; ok {
			return raw, "", dir, true, tryLoad(f, dir, "")
		}
		// 单顶层目录形态：<dir>/.{x}-plugin/plugin.json
		for name, f := range byName {
			if parts := strings.SplitN(name, "/", 3); len(parts) == 3 && parts[1] == dir && parts[2] == "plugin.json" {
				return raw, parts[0], dir, true, tryLoad(f, dir, parts[0])
			}
		}
	}
	return raw, "", "", false, nil
}

// validatePluginUI 校验 bbc.ui（D45 §4；后端地址规则沿用 D41 §3）并产出快照与视图数。
// 视图只在带界面时才算组件：只写 api / bbcApi 不写视图 → 拒（没有页面就没有调用方）。
// 入口与图标的路径在包内必须落在 ui/ 下——壳的资源协议只出这个目录
func validatePluginUI(raw *pluginUIRaw, files map[string][]byte, join func(string) string) (*PluginUI, int, error) {
	if len(raw.Views) == 0 {
		if raw.API != nil || raw.BbcAPI != nil {
			return nil, 0, errx.New(errx.CodeBadRequest, "bbc.ui.api / bbc.ui.bbcApi 需要至少一个视图（ui.views）")
		}
		return nil, 0, nil
	}
	if len(raw.Views) > pluginMaxViews {
		return nil, 0, errx.New(errx.CodeBadRequest, fmt.Sprintf("ui.views 1–%d 项", pluginMaxViews))
	}
	uiPrefix := join("ui/")
	// resolve 把清单里的相对路径落到包内：不许绝对路径、反斜杠、变量、..，且须在 ui/ 下
	resolve := func(p, field string) (string, []byte, error) {
		if p == "" || strings.HasPrefix(p, "/") || strings.Contains(p, "\\") || strings.Contains(p, "${") {
			return "", nil, errx.New(errx.CodeBadRequest, field+" 须为包内相对路径: "+p)
		}
		// 按原始写法拒 `..` 段：规范化之后再判会放过 ui/../ui/x 这类写法
		for _, seg := range strings.Split(p, "/") {
			if seg == ".." {
				return "", nil, errx.New(errx.CodeBadRequest, field+" 不得含 ..: "+p)
			}
		}
		clean := path.Clean(p)
		full := join(clean)
		if !strings.HasPrefix(full, uiPrefix) {
			return "", nil, errx.New(errx.CodeBadRequest, field+" 须位于 ui/ 下: "+p)
		}
		data, ok := files[full]
		if !ok {
			return "", nil, errx.New(errx.CodeBadRequest, field+" 指向的文件不存在: "+p)
		}
		return full, data, nil
	}

	ui := &PluginUI{Views: make([]PluginUIView, 0, len(raw.Views))}
	seen := map[string]bool{}
	for i, v := range raw.Views {
		field := fmt.Sprintf("ui.views[%d]", i)
		if !reViewID.MatchString(v.ID) {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".id 非法（小写字母数字与 -，字母数字开头，≤32；进 URL 路径段，发布后不要改）")
		}
		if seen[v.ID] {
			return nil, 0, errx.New(errx.CodeBadRequest, "ui.views 内 id 重复: "+v.ID)
		}
		seen[v.ID] = true
		field = "ui.views[" + v.ID + "]"
		title := strings.TrimSpace(v.Title)
		if title == "" || len([]rune(title)) > 40 {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".title 非空且 ≤40 字")
		}
		if v.Placement != "nav" && v.Placement != "dock" {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".placement ∈ nav|dock（未实现的落位写了就是错，不静默忽略）")
		}
		entry, data, eerr := resolve(v.Entry, field+".entry")
		if eerr != nil {
			return nil, 0, eerr
		}
		if !strings.HasSuffix(entry, ".html") {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".entry 扩展名须为 .html")
		}
		if len(data) > PluginMaxEntryBytes {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".entry 超限（>256KB）")
		}
		// <base> 与 CSP 由宿主注入；作者自带的会把资源引用引到包外
		if bytes.Contains(bytes.ToLower(data), []byte("<base")) {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".entry 不得含 <base> 标签（由宿主注入）")
		}
		if v.Icon != "" {
			icon, idata, ierr := resolve(v.Icon, field+".icon")
			if ierr != nil {
				return nil, 0, ierr
			}
			if !strings.HasSuffix(icon, ".svg") && !strings.HasSuffix(icon, ".png") {
				return nil, 0, errx.New(errx.CodeBadRequest, field+".icon 扩展名 ∈ svg|png")
			}
			if len(idata) > PluginMaxIconBytes {
				return nil, 0, errx.New(errx.CodeBadRequest, field+".icon 超限（>64KB）")
			}
		}
		order := 0
		if v.Order != nil {
			order = *v.Order
			if order < -100 || order > 100 {
				return nil, 0, errx.New(errx.CodeBadRequest, field+".order ∈ -100…100")
			}
		}
		visible := true
		if v.DefaultVisible != nil {
			visible = *v.DefaultVisible
		}
		nav := "auto"
		if v.Nav != "" {
			nav = v.Nav
		}
		if nav != "auto" && nav != "hidden" {
			return nil, 0, errx.New(errx.CodeBadRequest, field+".nav ∈ auto|hidden")
		}
		ui.Views = append(ui.Views, PluginUIView{
			ID: v.ID, Title: title, Placement: v.Placement, Order: order, DefaultVisible: visible, Nav: nav,
		})
	}

	if raw.API != nil {
		if raw.API.BaseURL == "" {
			return nil, 0, errx.New(errx.CodeBadRequest, "ui.api.baseUrl 必填")
		}
		u, perr := url.Parse(raw.API.BaseURL)
		if perr != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" ||
			strings.Contains(raw.API.BaseURL, "${") || u.RawQuery != "" || u.Fragment != "" || len(raw.API.BaseURL) > 2048 {
			return nil, 0, errx.New(errx.CodeBadRequest, "ui.api.baseUrl 须 http(s)://、有 host、无变量、无 query/fragment、≤2048")
		}
		// 拒环回 / 链路本地 / 云元数据（D38 §3.3 修订同口径：私网其余段放行）
		if host := strings.ToLower(u.Hostname()); isLocalOnlyHost(host) {
			return nil, 0, errx.New(errx.CodeBadRequest, "ui.api.baseUrl 不得指向环回 / 链路本地 / 云元数据地址")
		}
		paths, perr2 := validateApiPaths(raw.API.AllowedPaths, "ui.api.allowedPaths", false)
		if perr2 != nil {
			return nil, 0, perr2
		}
		for _, sc := range raw.API.Scopes {
			if !reApiScope.MatchString(sc) {
				return nil, 0, errx.New(errx.CodeBadRequest, "ui.api.scopes 非法: "+sc)
			}
		}
		if len(raw.API.Scopes) > 32 {
			return nil, 0, errx.New(errx.CodeBadRequest, "ui.api.scopes ≤32 项")
		}
		ui.HasAPI, ui.APIBaseURL, ui.APIAllowedPaths, ui.APIScopes = true, raw.API.BaseURL, paths, raw.API.Scopes
	}
	if raw.BbcAPI != nil {
		paths, perr := validateApiPaths(raw.BbcAPI.Allow, "ui.bbcApi.allow", true)
		if perr != nil {
			return nil, 0, perr
		}
		ui.BbcAPIAllow = paths
	}

	ui.UsesThemeVars, ui.HardcodedColors = scanThemeUsage(files, uiPrefix)
	return ui, len(ui.Views), nil
}

// validateApiPaths 路径前缀清单（allowedPaths / bbcApi.allow 同规则：以 / 开头、
// 无 .. \ ? #、≤128、≤64 项）。reserved=true 时另拒 bbc 保留前缀（/auth/ /admin/
// /setup/ /ext/）——防借桥换票、进管理面。前缀与保留前缀任一方向有包含关系都拒：
// 放行「/」或「/ad」等于放行整段保留区
func validateApiPaths(in []string, field string, reserved bool) ([]string, error) {
	if len(in) > 64 {
		return nil, errx.New(errx.CodeBadRequest, field+" ≤64 项")
	}
	out := make([]string, 0, len(in))
	for _, p := range in {
		if p == "" || !strings.HasPrefix(p, "/") || len(p) > 128 ||
			strings.Contains(p, "..") || strings.Contains(p, "\\") ||
			strings.Contains(p, "?") || strings.Contains(p, "#") {
			return nil, errx.New(errx.CodeBadRequest, field+" 项须以 / 开头、无 .. \\ ? #、≤128: "+p)
		}
		if reserved {
			for _, r := range []string{"/auth/", "/admin/", "/setup/", "/ext/"} {
				if strings.HasPrefix(p, r) || strings.HasPrefix(r, p) {
					return nil, errx.New(errx.CodeBadRequest, field+" 不得命中保留前缀（/auth/ /admin/ /setup/ /ext/）: "+p)
				}
			}
		}
		out = append(out, p)
	}
	return out, nil
}

// isLocalOnlyHost 环回 / 链路本地 / 未指定地址（云元数据 169.254.169.254 落在链路本地段）
func isLocalOnlyHost(host string) bool {
	if host == "localhost" || strings.HasSuffix(host, ".localhost") {
		return true
	}
	ip := net.ParseIP(host)
	return ip != nil && (ip.IsLoopback() || ip.IsLinkLocalUnicast() || ip.IsUnspecified())
}

// scanThemeUsage 上传体检（D45 决策 8 / §6.4、§6.6）：ui/ 下的 html / css / js 里
// 有没有引用主题变量、写死颜色多少处。结果进清单快照与市场详情，不影响发布
func scanThemeUsage(files map[string][]byte, uiPrefix string) (usesVars bool, hardcoded int) {
	for name, data := range files {
		if !strings.HasPrefix(name, uiPrefix) || len(data) > 2<<20 {
			continue
		}
		switch strings.ToLower(path.Ext(name)) {
		case ".html", ".htm", ".css", ".js":
		default:
			continue
		}
		if reThemeVar.Match(data) {
			usesVars = true
		}
		hardcoded += len(reHexColor.FindAllIndex(data, -1)) + len(reFuncColor.FindAllIndex(data, -1))
	}
	return usesVars, hardcoded
}

// hooks 事件白名单（与 Runtime bbrt-session/src/hooks.rs HookEvent 同源锁定）
var hooksEventNames = map[string]bool{
	"SessionStart": true, "UserPromptSubmit": true, "PreToolUse": true,
	"PostToolUse": true, "Notification": true, "Stop": true,
	"SessionEnd": true, "SubagentStop": true, "PreCompact": true,
	"PostCompact": true, "Interrupt": true,
}

const (
	hooksMaxPerSource = 64
	hooksMaxCommand   = 8 << 10
)

// validateHooksJSON：hooks.json 结构校验（D50 §4）。整体可解析 + 每组
// {matcher?, hooks:[{type=command, command 非空 ≤8KB, timeout 1-600}]}；
// 单条不合法直接报错（市场拒绝整包——Runtime 侧 8061 的单源隔离是装载期
// 容错，发布侧把关更严）
func validateHooksJSON(data []byte) ([]HookDisclosure, error) {
	var root struct {
		Hooks map[string][]struct {
			Matcher *string `json:"matcher"`
			Hooks   []struct {
				Type    string  `json:"type"`
				Command string  `json:"command"`
				Timeout *uint64 `json:"timeout"`
				Async   bool    `json:"async"`
			} `json:"hooks"`
		} `json:"hooks"`
	}
	if err := json.Unmarshal(data, &root); err != nil {
		return nil, err
	}
	var out []HookDisclosure
	count := 0
	for event, groups := range root.Hooks {
		if !hooksEventNames[event] {
			return nil, fmt.Errorf("事件名不认识 %q", event)
		}
		for gi, group := range groups {
			matcher := ""
			if group.Matcher != nil && *group.Matcher != "" {
				if _, err := regexp.Compile(*group.Matcher); err != nil {
					return nil, fmt.Errorf("%s[%d] matcher 编译失败: %w", event, gi, err)
				}
				matcher = *group.Matcher
			}
			for hi, entry := range group.Hooks {
				count++
				if count > hooksMaxPerSource {
					return nil, fmt.Errorf("hook 条数超上限 %d", hooksMaxPerSource)
				}
				if entry.Type != "command" {
					return nil, fmt.Errorf("%s[%d].hooks[%d] type 仅支持 command", event, gi, hi)
				}
				if len(strings.TrimSpace(entry.Command)) == 0 {
					return nil, fmt.Errorf("%s[%d].hooks[%d] command 不能为空", event, gi, hi)
				}
				if len(entry.Command) > hooksMaxCommand {
					return nil, fmt.Errorf("%s[%d].hooks[%d] command 超过 8KB", event, gi, hi)
				}
				timeout := uint64(60)
				if entry.Timeout != nil {
					if *entry.Timeout < 1 || *entry.Timeout > 600 {
						return nil, fmt.Errorf("%s[%d].hooks[%d] timeout 需在 1-600", event, gi, hi)
					}
					timeout = *entry.Timeout
				}
				out = append(out, HookDisclosure{
					Event:   event,
					Matcher: matcher,
					Command: entry.Command,
					Timeout: timeout,
					Async:   entry.Async,
				})
			}
		}
	}
	return out, nil
}
