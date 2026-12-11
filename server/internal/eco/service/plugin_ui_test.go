// 插件界面块单测（D45 §4：视图 / 后端地址校验、包上限分档、上传体检、导航策略）。
package ecoservice

import (
	"context"
	"fmt"
	"math/rand"
	"strings"
	"testing"
)

// uiPlugin 带界面的合法包：nav + dock 两个视图，声明后端地址与 bbc 接口前缀。
// 资源里故意各放一处主题变量引用与写死颜色（体检断言用：#fff 一处、rgb( 一处）
func uiPlugin(manifestDir string) map[string]string {
	const manifest = `{"name":"expense-plus","version":"1.0.0","description":"报销助手",
		"bbc":{"category":"office","ui":{
			"views":[
				{"id":"expense","title":"报销","icon":"ui/icons/expense.svg","placement":"nav","entry":"ui/expense/index.html"},
				{"id":"todo","title":"我的待办","placement":"dock","entry":"ui/todo/index.html","order":10,"defaultVisible":false}],
			"api":{"baseUrl":"http://oa.internal:8080/api","allowedPaths":["/v1/"]},
			"bbcApi":{"allow":["/directory/","/me"]}}}}`
	return map[string]string{
		manifestDir + "/plugin.json": manifest,
		"ui/icons/expense.svg":       `<svg xmlns="http://www.w3.org/2000/svg"><path fill="currentColor"/></svg>`,
		"ui/expense/index.html":      `<html><head><style>body{color:var(--color-text-primary);background:#fff}</style></head><body></body></html>`,
		"ui/expense/app.js":          `const c = rgb(0, 0, 0);`,
		"ui/todo/index.html":         `<!doctype html><html><body>todo</body></html>`,
		"skills/x/SKILL.md":          "---\nname: x\ndescription: d\n---\n正文",
	}
}

// withManifest 替换清单里的片段（构造非法样例用）；old 不在清单里则测试直接失败
func withManifest(t *testing.T, files map[string]string, manifestDir, old, new string) map[string]string {
	t.Helper()
	out := map[string]string{}
	for k, v := range files {
		out[k] = v
	}
	m := out[manifestDir+"/plugin.json"]
	if !strings.Contains(m, old) {
		t.Fatalf("测试前提：清单里应有 %q", old)
	}
	out[manifestDir+"/plugin.json"] = strings.Replace(m, old, new, 1)
	return out
}

func TestValidatePluginUI_OK(t *testing.T) {
	for _, dir := range manifestDirs {
		vr, err := validatePluginPackage(zipOf(t, uiPlugin(dir)))
		if err != nil {
			t.Fatalf("[%s] 合法的带界面包被拒: %v", dir, err)
		}
		m := vr.Manifest
		if m.Components.UI != 2 || m.UI == nil || len(m.UI.Views) != 2 {
			t.Fatalf("[%s] 视图数 / 快照错: %+v", dir, m)
		}
		v0, v1 := m.UI.Views[0], m.UI.Views[1]
		if v0.ID != "expense" || v0.Placement != "nav" || v0.Order != 0 || !v0.DefaultVisible || v0.Nav != "auto" {
			t.Fatalf("[%s] 视图 0 字段错: %+v", dir, v0)
		}
		if v1.ID != "todo" || v1.Placement != "dock" || v1.Order != 10 || v1.DefaultVisible {
			t.Fatalf("[%s] 视图 1 字段错（order / defaultVisible 写了就要生效）: %+v", dir, v1)
		}
		if !m.UI.HasAPI || m.UI.APIBaseURL != "http://oa.internal:8080/api" ||
			len(m.UI.APIAllowedPaths) != 1 || m.UI.APIAllowedPaths[0] != "/v1/" {
			t.Fatalf("[%s] 后端地址声明错: %+v", dir, m.UI)
		}
		if len(m.UI.BbcAPIAllow) != 2 || m.UI.BbcAPIAllow[0] != "/directory/" {
			t.Fatalf("[%s] bbcApi.allow 错: %+v", dir, m.UI)
		}
		// 上传体检：引用了主题变量；写死颜色两处（#fff 与 rgb(）
		if !m.UI.UsesThemeVars || m.UI.HardcodedColors != 2 {
			t.Fatalf("[%s] 上传体检错: %+v", dir, m.UI)
		}
		// 后端地址不并入 MCP 的身份口径：没有 MCP 身份声明时 usesIdentity 仍为 false
		if m.UsesIdentity {
			t.Fatalf("[%s] ui.api 不应改写 usesIdentity（它说的是 MCP 工具身份）", dir)
		}
	}

	// 顶层单目录打包形态 + 只带视图（无任何 Agent 组件）也算一类组件
	wrapped := map[string]string{}
	for k, v := range uiPlugin(".bbc-plugin") {
		if !strings.HasPrefix(k, "skills/") {
			wrapped["expense-plus/"+k] = v
		}
	}
	vr, err := validatePluginPackage(zipOf(t, wrapped))
	if err != nil {
		t.Fatalf("只带视图的包被拒: %v", err)
	}
	if vr.Manifest.Components.UI != 2 || vr.Manifest.Components.Skills != 0 {
		t.Fatalf("组件统计错: %+v", vr.Manifest.Components)
	}
}

func TestValidatePluginUI_Rejects(t *testing.T) {
	cases := []struct {
		name, old, new, want string
	}{
		{"落位未实现", `"placement":"dock"`, `"placement":"panel"`, "placement ∈ nav|dock"},
		{"视图 id 大写", `"id":"expense"`, `"id":"Expense"`, ".id 非法"},
		{"视图 id 以连字符开头", `"id":"todo"`, `"id":"-todo"`, ".id 非法"},
		{"视图 id 重复", `"id":"todo"`, `"id":"expense"`, "id 重复"},
		{"标题空白", `"title":"报销"`, `"title":" "`, ".title"},
		{"入口不存在", `"entry":"ui/expense/index.html"`, `"entry":"ui/expense/none.html"`, "指向的文件不存在"},
		{"入口在 ui 之外", `"entry":"ui/todo/index.html"`, `"entry":"skills/x/SKILL.md"`, "须位于 ui/ 下"},
		{"入口绝对路径", `"entry":"ui/expense/index.html"`, `"entry":"/ui/expense/index.html"`, "须为包内相对路径"},
		{"入口含变量", `"entry":"ui/expense/index.html"`, `"entry":"ui/expense/${v}.html"`, "须为包内相对路径"},
		{"入口含上溯段", `"entry":"ui/expense/index.html"`, `"entry":"ui/todo/../expense/index.html"`, "不得含 .."},
		{"入口扩展名", `"entry":"ui/expense/index.html"`, `"entry":"ui/expense/app.js"`, "扩展名须为 .html"},
		{"图标扩展名", `"icon":"ui/icons/expense.svg"`, `"icon":"ui/expense/app.js"`, ".icon 扩展名"},
		{"图标在 ui 之外", `"icon":"ui/icons/expense.svg"`, `"icon":"skills/x/SKILL.md"`, "须位于 ui/ 下"},
		{"order 越界", `"order":10`, `"order":101`, ".order"},
		{"nav 非法", `"placement":"nav"`, `"placement":"nav","nav":"always"`, ".nav"},
		{"baseUrl 缺失", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":""`, "baseUrl 必填"},
		{"baseUrl 协议", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"ftp://oa.internal/api"`, "baseUrl 须 http(s)"},
		{"baseUrl 带 query", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://oa.internal:8080/api?x=1"`, "baseUrl 须 http(s)"},
		{"baseUrl 带变量", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://${HOST}/api"`, "baseUrl 须 http(s)"},
		{"baseUrl 环回 IP", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://127.0.0.1:8080/api"`, "不得指向环回"},
		{"baseUrl localhost", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://localhost:3000"`, "不得指向环回"},
		{"baseUrl IPv6 环回", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://[::1]:8080/api"`, "不得指向环回"},
		{"baseUrl 云元数据", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://169.254.169.254/latest"`, "不得指向环回"},
		{"baseUrl 未指定地址", `"baseUrl":"http://oa.internal:8080/api"`, `"baseUrl":"http://0.0.0.0/api"`, "不得指向环回"},
		{"路径前缀不以 / 开头", `"allowedPaths":["/v1/"]`, `"allowedPaths":["v1/"]`, "allowedPaths 项"},
		{"路径前缀含上溯", `"allowedPaths":["/v1/"]`, `"allowedPaths":["/v1/../admin"]`, "allowedPaths 项"},
		{"bbcApi 命中保留前缀", `"allow":["/directory/","/me"]`, `"allow":["/auth/x"]`, "不得命中保留前缀"},
		{"bbcApi 放行根路径", `"allow":["/directory/","/me"]`, `"allow":["/"]`, "不得命中保留前缀"},
		{"scope 非法", `"allowedPaths":["/v1/"]`, `"allowedPaths":["/v1/"],"scopes":["Bad Scope"]`, "scopes 非法"},
	}
	for _, c := range cases {
		files := withManifest(t, uiPlugin(".bbc-plugin"), ".bbc-plugin", c.old, c.new)
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), c.want) {
			t.Errorf("%s：应拒且含 %q，got %v", c.name, c.want, err)
		}
	}

	// 需要改资源内容的几例
	t.Run("入口含 base 标签", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files["ui/expense/index.html"] = `<html><head><BASE href="https://evil.example/"></head></html>`
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), "不得含 <base>") {
			t.Fatalf("应拒: %v", err)
		}
	})
	t.Run("入口超 256KB", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files["ui/expense/index.html"] = strings.Repeat("x", PluginMaxEntryBytes+1)
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), ".entry 超限") {
			t.Fatalf("应拒: %v", err)
		}
	})
	t.Run("图标超 64KB", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files["ui/icons/expense.svg"] = strings.Repeat("<svg>"+"x", PluginMaxIconBytes/5+2)
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), ".icon 超限") {
			t.Fatalf("应拒: %v", err)
		}
	})
	t.Run("视图超过 8 个", func(t *testing.T) {
		many := make([]string, 0, 9)
		for i := 0; i < 9; i++ {
			many = append(many, fmt.Sprintf(`{"id":"v%d","title":"v","placement":"dock","entry":"ui/todo/index.html"}`, i))
		}
		files := uiPlugin(".bbc-plugin")
		files[".bbc-plugin/plugin.json"] = `{"name":"expense-plus","version":"1.0.0","description":"报销助手",
			"bbc":{"ui":{"views":[` + strings.Join(many, ",") + `],"api":{"baseUrl":"http://oa.internal:8080/api"}}}}`
		if _, err := validatePluginPackage(zipOf(t, files)); err == nil || !strings.Contains(err.Error(), "1–8 项") {
			t.Fatalf("应拒: %v", err)
		}
	})
	t.Run("只写后端地址不写视图", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files[".bbc-plugin/plugin.json"] = `{"name":"expense-plus","version":"1.0.0","description":"报销助手",
			"bbc":{"ui":{"api":{"baseUrl":"http://oa.internal:8080/api"}}}}`
		if _, err := validatePluginPackage(zipOf(t, files)); err == nil || !strings.Contains(err.Error(), "需要至少一个视图") {
			t.Fatalf("应拒: %v", err)
		}
	})
}

// incompressible 伪随机字节：deflate 压不动，用来造「压缩包本身超限」的样例
func incompressible(n int) string {
	rng := rand.New(rand.NewSource(7))
	b := make([]byte, n)
	rng.Read(b)
	return string(b)
}

func TestValidatePluginPackage_UILimits(t *testing.T) {
	t.Run("ui 下文件数超限", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		for i := 0; i <= PluginMaxUiEntries; i++ {
			files[fmt.Sprintf("ui/assets/f%05d.txt", i)] = "x"
		}
		if len(files) < PluginMaxUiEntries+5 {
			t.Fatalf("测试前提：ui/ 下应超过 %d 个文件，got %d", PluginMaxUiEntries, len(files)-2)
		}
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), "ui/ 下文件数超限") {
			t.Fatalf("应拒: %v", err)
		}
	})
	t.Run("单文件超 16MB（在 ui 下）", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files["ui/big.bin"] = strings.Repeat("x", PluginMaxFileBytesUI+1)
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), "单文件超限") {
			t.Fatalf("应拒: %v", err)
		}
	})
	t.Run("单文件超 16MB（在 ui 外）", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files["big.bin"] = strings.Repeat("x", PluginMaxFileBytesUI+1)
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), "单文件超限") {
			t.Fatalf("应拒: %v", err)
		}
	})

	// 包体分档：同一个 11MB 的压缩包，不带视图被拒、带视图放行
	blob := incompressible(11 << 20)
	t.Run("不带视图的 11MB 包被拒", func(t *testing.T) {
		files := fullPlugin(".bbc-plugin")
		files["big.bin"] = blob
		pkg := zipOf(t, files)
		if len(pkg) <= PluginMaxPackageBytes {
			t.Fatalf("测试前提：压缩包应超过 10MB，got %d", len(pkg))
		}
		_, err := validatePluginPackage(pkg)
		if err == nil || !strings.Contains(err.Error(), "包体超限（>10MB）") {
			t.Fatalf("应按小档拒: %v", err)
		}
	})
	t.Run("带视图的 11MB 包放行", func(t *testing.T) {
		files := uiPlugin(".bbc-plugin")
		files["ui/big.bin"] = blob
		pkg := zipOf(t, files)
		if len(pkg) <= PluginMaxPackageBytes {
			t.Fatalf("测试前提：压缩包应超过 10MB，got %d", len(pkg))
		}
		vr, err := validatePluginPackage(pkg)
		if err != nil {
			t.Fatalf("带视图的包应按大档放行: %v", err)
		}
		if vr.Manifest.Components.UI != 2 {
			t.Fatalf("组件统计错: %+v", vr.Manifest.Components)
		}
	})
}

func TestPluginUI_CatalogAndNavPolicy(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, uiPlugin(".bbc-plugin")), "首版", PluginPolicyOptional); err != nil {
		t.Fatalf("上传失败: %v", err)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "expense-plus", "1.0.0"); err != nil {
		t.Fatalf("发布失败: %v", err)
	}
	// 目录检索：带界面 → component=app 命中、component=tool 不命中；
	// 未知标识仍拒（须为合法标识——新插件类型走 bbc.ext 声明，kind 同规则）
	if l, err := svc.PluginCatalog(ctx, 1, "7", "", "", "app"); err != nil || len(l) != 1 {
		t.Fatalf("component=app 应 1 条: %v %d", err, len(l))
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "tool"); len(l) != 0 {
		t.Fatalf("component=tool 不应命中只带界面的插件: %d", len(l))
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "widget"); len(l) != 0 {
		t.Fatalf("合法但未声明的 component 应空结果: %d", len(l))
	}
	if _, err := svc.PluginCatalog(ctx, 1, "7", "", "", "bad kind"); err == nil {
		t.Fatal("非法 component 标识应拒")
	}
	// 详情快照带 ui
	e, _, err := svc.PluginDetail(ctx, 1, "7", "expense-plus")
	if err != nil || e.Manifest == nil || e.Manifest.UI == nil || len(e.Manifest.UI.Views) != 2 {
		t.Fatalf("详情应带界面快照: %v %+v", err, e)
	}

	// 导航策略：缺省随清单（不出现在只读结果里）→ 设 2 → 读到 → 设回 0 → 消失
	if m, _ := svc.PluginNavPolicies(ctx, 1, "7"); len(m) != 0 {
		t.Fatalf("缺省不应返回策略: %v", m)
	}
	if err := svc.UpdatePluginNavPolicy(ctx, 1, "expense-plus", PluginNavBanned); err != nil {
		t.Fatalf("设导航策略失败: %v", err)
	}
	if m, _ := svc.PluginNavPolicies(ctx, 1, "7"); m["expense-plus"] != PluginNavBanned {
		t.Fatalf("应读到策略 2: %v", m)
	}
	list, _ := svc.ListPluginsAdmin(ctx, 1)
	if len(list) != 1 || list[0].NavPolicy != PluginNavBanned {
		t.Fatalf("管理面应带 nav_policy: %+v", list)
	}
	if err := svc.UpdatePluginNavPolicy(ctx, 1, "expense-plus", PluginNavForced); err != nil {
		t.Fatalf("改策略失败: %v", err)
	}
	if m, _ := svc.PluginNavPolicies(ctx, 1, "7"); m["expense-plus"] != PluginNavForced {
		t.Fatalf("应读到策略 1: %v", m)
	}
	if err := svc.UpdatePluginNavPolicy(ctx, 1, "expense-plus", PluginNavAsDeclared); err != nil {
		t.Fatalf("改回随清单失败: %v", err)
	}
	if m, _ := svc.PluginNavPolicies(ctx, 1, "7"); len(m) != 0 {
		t.Fatalf("改回随清单后不应再返回: %v", m)
	}
	// 越界与不存在的插件
	if err := svc.UpdatePluginNavPolicy(ctx, 1, "expense-plus", 5); err == nil {
		t.Fatal("越界策略应拒")
	}
	if err := svc.UpdatePluginNavPolicy(ctx, 1, "no-such-plugin", 1); err == nil {
		t.Fatal("不存在的插件应拒")
	}
}
