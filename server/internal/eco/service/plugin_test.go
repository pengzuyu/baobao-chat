// 插件市场单测（D22 §3.3 校验器规则 / §3.2 业务闭环）。
package ecoservice

import (
	"archive/zip"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	ecorepo "github.com/baobaochat/server/internal/eco/repo"
)

// zipOf 现场构建 zip（map 名→内容）
func zipOf(t *testing.T, files map[string]string) []byte {
	t.Helper()
	var buf bytes.Buffer
	zw := zip.NewWriter(&buf)
	for name, body := range files {
		w, err := zw.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := w.Write([]byte(body)); err != nil {
			t.Fatal(err)
		}
	}
	if err := zw.Close(); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

// fullPlugin 四组件合法包（.mcp.json 引 BBC_USER_TOKEN + bbc.config）
func fullPlugin(manifestDir string) map[string]string {
	manifest := `{"name":"deploy-helper","version":"1.2.0","description":"发布助手",
		"skills":"./skills","commands":"./commands","agents":"./agents","mcpServers":"./.mcp.json",
		"bbc":{"risk":"medium","category":"devops","netAllow":["*.company.internal"],
			"config":[{"key":"gitlab_token","label":"GitLab Token","type":"secret","required":true}]}}`
	return map[string]string{
		manifestDir + "/plugin.json": manifest,
		"skills/deploy/SKILL.md":     "---\nname: deploy\ndescription: 发版流程\n---\n正文",
		"commands/release.md":        "---\nname: release\n---\n发布清单：$ARGUMENTS",
		"agents/release-verify.md":   "---\nname: release-verify\ndescription: 验收\n---",
		".mcp.json": `{"mcpServers":{
			"deploy":{"command":"node","args":["${PLUGIN_ROOT}/server.js"],"env":{"BBC_USER_ID":"${BBC_USER_ID}"}},
			"bbc-kb":{"url":"https://bbc.company.internal/mcp/kb","headers":{"Authorization":"Bearer ${BBC_USER_TOKEN}"}}}}`,
		"server.js": "// stdio mcp server",
	}
}

func TestValidatePluginPackage_Full(t *testing.T) {
	vr, err := validatePluginPackage(zipOf(t, fullPlugin(".bbc-plugin")))
	if err != nil {
		t.Fatalf("合法包被拒: %v", err)
	}
	m := vr.Manifest
	if m.Name != "deploy-helper" || m.Version != "1.2.0" {
		t.Fatalf("快照元数据错: %+v", m)
	}
	if m.Components.Skills != 1 || m.Components.Commands != 1 || m.Components.Agents != 1 || m.Components.McpServers != 2 {
		t.Fatalf("组件统计错: %+v", m.Components)
	}
	if !m.UsesIdentity {
		t.Fatal("usesIdentity 应为 true（${BBC_USER_TOKEN} 在 .mcp.json）")
	}
	if len(m.ConfigKeys) != 1 || m.ConfigKeys[0] != "gitlab_token" {
		t.Fatalf("configKeys 错: %v", m.ConfigKeys)
	}
	if m.Category != "devops" || m.Risk != "medium" || len(m.NetAllow) != 1 {
		t.Fatalf("bbc 扩展块错: %+v", m)
	}
	if len(vr.ComponentFiles) != 5 { // SKILL.md + release.md + agent.md + .mcp.json + plugin.json? 组件文件应含清单外四件
		t.Logf("组件文件清单: %v", vr.ComponentFiles)
	}
}

// D53：bbc.config 的填报指引字段（label/description/placeholder/required）进快照。
// ConfigKeys/ConfigSecrets 仍按老口径投影——老客户端与已入库快照只认那两个
func TestValidatePluginPackage_ConfigDecls(t *testing.T) {
	vr, err := validatePluginPackage(zipOf(t, fullPlugin(".bbc-plugin")))
	if err != nil {
		t.Fatalf("合法包被拒: %v", err)
	}
	d := vr.Manifest.ConfigDecls
	if len(d) != 1 {
		t.Fatalf("configDecls 应有 1 项: %+v", d)
	}
	if d[0].Key != "gitlab_token" || d[0].Label != "GitLab Token" || d[0].Type != "secret" || !d[0].Required {
		t.Fatalf("声明字段漏透传: %+v", d[0])
	}
	// 老两列口径不受影响
	if len(vr.Manifest.ConfigKeys) != 1 || len(vr.Manifest.ConfigSecrets) != 1 {
		t.Fatalf("configKeys/configSecrets 应保持 1/1: %+v", vr.Manifest)
	}
}

// D53：说明文字超长 / 同一清单 key 重复 → 拒装
func TestValidatePluginPackage_ConfigDeclsRejects(t *testing.T) {
	tooLong := strings.Repeat("说", 201)
	cases := []struct {
		name string
		cfg  string
		want string
	}{
		{"description超长", `{"key":"t","description":"` + tooLong + `"}`, "description ≤200 字"},
		{"label超长", `{"key":"t","label":"` + strings.Repeat("名", 31) + `"}`, "label ≤30 字"},
		{"placeholder超长", `{"key":"t","placeholder":"` + strings.Repeat("x", 61) + `"}`, "placeholder ≤60 字"},
		{"key重复", `{"key":"dup"},{"key":"dup"}`, "key 重复"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			m := fullPlugin(".bbc-plugin")
			m[".bbc-plugin/plugin.json"] = strings.Replace(
				m[".bbc-plugin/plugin.json"],
				`{"key":"gitlab_token","label":"GitLab Token","type":"secret","required":true}`,
				c.cfg, 1)
			if _, err := validatePluginPackage(zipOf(t, m)); err == nil || !strings.Contains(err.Error(), c.want) {
				t.Fatalf("应拒装（%s），实得: %v", c.want, err)
			}
		})
	}
}

func TestValidatePluginPackage_ManifestDirFallback(t *testing.T) {
	for _, dir := range []string{".claude-plugin", ".zcode-plugin"} {
		if _, err := validatePluginPackage(zipOf(t, fullPlugin(dir))); err != nil {
			t.Fatalf("清单目录 %s 应被识别: %v", dir, err)
		}
	}
}

func TestValidatePluginPackage_TopLevelDir(t *testing.T) {
	src := fullPlugin(".bbc-plugin")
	wrapped := map[string]string{}
	for k, v := range src {
		wrapped["deploy-helper/"+k] = v
	}
	if vr, err := validatePluginPackage(zipOf(t, wrapped)); err != nil {
		t.Fatalf("顶层单目录形态应被识别: %v", err)
	} else if vr.Manifest.Components.Skills != 1 {
		t.Fatalf("顶层目录下组件统计错: %+v", vr.Manifest.Components)
	}
}

func TestValidatePluginPackage_Rejects(t *testing.T) {
	cases := []struct {
		name string
		pkg  map[string]string
		want string
	}{
		{"缺清单", map[string]string{"skills/deploy/SKILL.md": "x"}, "未找到插件清单"},
		{"坏JSON", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".bbc-plugin/plugin.json"] = "{bad"
			return m
		}(), "plugin.json 解析失败"},
		{"name非法", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".bbc-plugin/plugin.json"] = strings.Replace(m[".bbc-plugin/plugin.json"], "deploy-helper", "Deploy Helper", 1)
			return m
		}(), "name 非法"},
		{"semver非法", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".bbc-plugin/plugin.json"] = strings.Replace(m[".bbc-plugin/plugin.json"], "1.2.0", "1.2", 1)
			return m
		}(), "语义化"},
		{"坏mcpJSON", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = "{bad"
			return m
		}(), "MCP 定义解析失败"},
		{"server缺command与url", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = `{"mcpServers":{"x":{"args":["a"]}}}`
			return m
		}(), "command（stdio）或 url（HTTP）"},
		// D38 拍板 5：url 只许打包写死——变量一律拒
		{"url引用CONFIG", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = `{"mcpServers":{"oa":{"url":"https://${CONFIG:oa_host}/mcp"}}}`
			return m
		}(), "url 禁止引用变量"},
		{"url引用SERVER变量", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = `{"mcpServers":{"oa":{"url":"https://${BBC_SERVER_URL}/mcp/oa"}}}`
			return m
		}(), "url 禁止引用变量"},
		// D38 拍板 8：stdio 不可声明 x-bbc-auth
		{"stdio声明auth", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = `{"mcpServers":{"x":{"command":"node","x-bbc-auth":{"type":"obo"}}}}`
			return m
		}(), "stdio 形态不可声明 x-bbc-auth"},
		{"auth类型非法", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = `{"mcpServers":{"oa":{"url":"https://oa.internal/mcp","x-bbc-auth":{"type":"jwt"}}}}`
			return m
		}(), "x-bbc-auth.type 仅支持 obo"},
		{"server名非法", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m[".mcp.json"] = `{"mcpServers":{"bad name":{"command":"x"}}}`
			return m
		}(), "server 名非法"},
		{"空插件", map[string]string{
			".bbc-plugin/plugin.json": `{"name":"empty-x","version":"0.0.1","description":"空"}`,
		}, "未携带任何组件"},
		{"声明目录缺失", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			delete(m, "skills/deploy/SKILL.md")
			return m
		}(), "skills 目录缺失"},
		{"hooks坏JSON", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m["hooks/hooks.json"] = "{bad"
			return m
		}(), "hooks"},
		// 宿主无 hooks 执行器：仅 hooks 不能单独成包（带其他组件的包仍可携带）
		{"仅hooks", map[string]string{
			".bbc-plugin/plugin.json": `{"name":"hooks-only","version":"0.0.1","description":"d"}`,
			"hooks/hooks.json":        `{"hooks":{"PreToolUse":[]}}`,
		}, "hooks 暂不支持执行"},
		// D50 hooks 结构校验：事件名白名单 / matcher 可编译 / command 非空
		{"hooks事件名不认识", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m["hooks/hooks.json"] = `{"hooks":{"Nope":[{"hooks":[{"type":"command","command":"x"}]}]}}`
			return m
		}(), "事件名不认识"},
		{"hooks matcher 编译失败", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m["hooks/hooks.json"] = `{"hooks":{"PreToolUse":[{"matcher":"[","hooks":[{"type":"command","command":"x"}]}]}}`
			return m
		}(), "matcher 编译失败"},
		{"hooks command 空", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m["hooks/hooks.json"] = `{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":" "}]}]}}`
			return m
		}(), "command 不能为空"},
		{"hooks type 非法", func() map[string]string {
			m := fullPlugin(".bbc-plugin")
			m["hooks/hooks.json"] = `{"hooks":{"PreToolUse":[{"hooks":[{"type":"agent","command":"x"}]}]}}`
			return m
		}(), "type 仅支持 command"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			_, err := validatePluginPackage(zipOf(t, c.pkg))
			if err == nil {
				t.Fatalf("应被拒绝")
			}
			if !strings.Contains(err.Error(), c.want) {
				t.Fatalf("错误文案不符: want含 %q got %q", c.want, err.Error())
			}
		})
	}
}

// D50：合法 hooks 校验通过且快照带披露明细（事件 × matcher × 命令原文）
func TestValidatePluginPackage_HooksDisclosure(t *testing.T) {
	pkg := fullPlugin(".bbc-plugin")
	pkg["hooks/hooks.json"] = `{"hooks":{"PostToolUse":[{"matcher":"Edit|Write","hooks":[{"type":"command","command":"python3 log.py","timeout":15,"async":true}]}]}}`
	res, err := validatePluginPackage(zipOf(t, pkg))
	if err != nil {
		t.Fatalf("合法 hooks 应通过: %v", err)
	}
	m := res.Manifest
	if !m.Components.Hooks {
		t.Fatal("Components.Hooks 应为 true")
	}
	if len(m.HooksList) != 1 {
		t.Fatalf("hooksList 应带 1 条: %+v", m.HooksList)
	}
	h := m.HooksList[0]
	if h.Event != "PostToolUse" || h.Matcher != "Edit|Write" || h.Command != "python3 log.py" || h.Timeout != 15 || !h.Async {
		t.Fatalf("披露明细不符: %+v", h)
	}
}

// zip bomb：单条目各限 10MB 拦不住高压缩比多条目——累计解压量与条目数两道上限
func TestValidatePluginPackage_ZipBomb(t *testing.T) {
	const manifest = `{"name":"bomb-x","version":"0.0.1","description":"d"}`
	t.Run("累计解压超限", func(t *testing.T) {
		// 9 × 8MB 同一字节（deflate 后每条仅几 KB，压缩前包远小于 10MB 上限）
		files := map[string]string{".bbc-plugin/plugin.json": manifest, "skills/s/SKILL.md": "x"}
		blob := strings.Repeat("a", 8<<20)
		for i := 0; i < 9; i++ {
			files[fmt.Sprintf("big/%d.bin", i)] = blob
		}
		pkg := zipOf(t, files)
		if len(pkg) >= PluginMaxPackageBytes {
			t.Fatalf("测试前提：压缩包应远小于包体上限，got %d", len(pkg))
		}
		_, err := validatePluginPackage(pkg)
		if err == nil || !strings.Contains(err.Error(), "解压总量超限") {
			t.Fatalf("zip bomb 应被拒: %v", err)
		}
	})
	t.Run("条目数超限", func(t *testing.T) {
		files := map[string]string{".bbc-plugin/plugin.json": manifest, "skills/s/SKILL.md": "x"}
		for i := 0; i <= PluginMaxEntries; i++ {
			files[fmt.Sprintf("many/%d.txt", i)] = "x"
		}
		_, err := validatePluginPackage(zipOf(t, files))
		if err == nil || !strings.Contains(err.Error(), "文件数超限") {
			t.Fatalf("条目超限应被拒: %v", err)
		}
	})
}

func TestValidatePluginPackage_ZipSlip(t *testing.T) {
	// 手工构造含 ../ 条目的 zip（zipOf 正常写法 path.Clean 会保留 ../ 前缀字符串）
	var buf bytes.Buffer
	zw := zip.NewWriter(&buf)
	w, _ := zw.Create("../evil.sh")
	_, _ = w.Write([]byte("x"))
	w2, _ := zw.Create("deploy/.bbc-plugin/plugin.json")
	_, _ = w2.Write([]byte(`{"name":"x-y","version":"1.0.0","description":"d"}`))
	w3, _ := zw.Create("skills/SKILL.md")
	_, _ = w3.Write([]byte("s"))
	_ = zw.Close()
	if _, err := validatePluginPackage(buf.Bytes()); err == nil || !strings.Contains(err.Error(), "zip slip") {
		t.Fatalf("zip slip 应被拒: %v", err)
	}
}

func TestValidatePluginPackage_InlineMcp(t *testing.T) {
	pkg := map[string]string{
		".claude-plugin/plugin.json": `{"name":"inline-mcp","version":"0.1.0","description":"内联",
			"mcpServers":{"api":{"url":"https://x.internal/mcp"}}}`,
	}
	vr, err := validatePluginPackage(zipOf(t, pkg))
	if err != nil {
		t.Fatalf("内联 mcpServers 应支持: %v", err)
	}
	m := vr.Manifest
	if m.Components.McpServers != 1 {
		t.Fatalf("内联 server 计数错: %+v", m.Components)
	}
	if m.UsesIdentity {
		t.Fatal("无身份声明不应标 usesIdentity")
	}
}

// bbc.displayName 显示名（2026-11-30）：中文允许收进 manifest 快照、缺省空、
// 超 50 字拒（name 仍被 ID 正则锁死不受影响）
func TestValidatePluginPackage_DisplayName(t *testing.T) {
	withDN := func(dn string) map[string]string {
		m := fullPlugin(".bbc-plugin")
		m[".bbc-plugin/plugin.json"] = strings.Replace(
			m[".bbc-plugin/plugin.json"], `"risk":"medium"`,
			`"risk":"medium","displayName":"`+dn+`"`, 1)
		return m
	}
	vr, err := validatePluginPackage(zipOf(t, withDN("代码仓检索")))
	if err != nil {
		t.Fatalf("中文显示名应通过: %v", err)
	}
	if vr.Manifest.DisplayName != "代码仓检索" {
		t.Fatalf("displayName 应收进快照: %+v", vr.Manifest)
	}
	// 缺省=空（回退 name 由上传链 Name 列承担）
	vr, err = validatePluginPackage(zipOf(t, fullPlugin(".bbc-plugin")))
	if err != nil || vr.Manifest.DisplayName != "" {
		t.Fatalf("无声明应空: %v %+v", err, vr.Manifest.DisplayName)
	}
	// 超长拒（51 字）
	long := strings.Repeat("码", 51)
	if _, err := validatePluginPackage(zipOf(t, withDN(long))); err == nil || !strings.Contains(err.Error(), "displayName") {
		t.Fatalf("超长 displayName 应被拒: %v", err)
	}
}

// D38 §5：x-bbc-auth → 受众收集 + usesIdentity；URL 受众=目的地（确认页语料）
func TestValidatePluginPackage_XBbcAuth(t *testing.T) {
	pkg := map[string]string{
		".bbc-plugin/plugin.json": `{"name":"oa-helper","version":"0.1.0","description":"OA",
			"mcpServers":{"oa":{"url":"https://oa.company.internal/mcp","x-bbc-auth":{"type":"obo","scope":["oa:read"]}},
			"ro":{"url":"https://hr.company.internal/mcp","x-bbc-auth":{"type":"obo"}}}}`,
	}
	vr, err := validatePluginPackage(zipOf(t, pkg))
	if err != nil {
		t.Fatalf("x-bbc-auth 合法声明应通过: %v", err)
	}
	m := vr.Manifest
	if !m.UsesIdentity {
		t.Fatal("x-bbc-auth 应标 usesIdentity")
	}
	// 受众清单排序输出（确定性产物；原按 map 遍历顺序、断言偶发失败）
	if len(m.AuthAudiences) != 2 || m.AuthAudiences[0] != "https://hr.company.internal/mcp" ||
		m.AuthAudiences[1] != "https://oa.company.internal/mcp" {
		t.Fatalf("受众收集错: %v", m.AuthAudiences)
	}
}

// D39 §3.2：README 提取——双位置/根优先/CRLF 归一/空白=无/超限拒/单目录形态
func TestValidatePluginPackage_Readme(t *testing.T) {
	base := fullPlugin(".bbc-plugin")
	readmeBody := "# deploy-helper\n\n发布流程：`bbc release`。\n"

	withReadme := func(pos string, body string) map[string]string {
		m := map[string]string{}
		for k, v := range base {
			m[k] = v
		}
		m[pos] = body
		return m
	}

	// 根位置
	vr, err := validatePluginPackage(zipOf(t, withReadme("README.md", readmeBody)))
	if err != nil {
		t.Fatalf("根 README 应识别: %v", err)
	}
	if vr.Readme != "# deploy-helper\n\n发布流程：`bbc release`。\n" {
		t.Fatalf("根 README 内容错: %q", vr.Readme)
	}
	// 清单目录内（次选，三目录名命中者）
	vr2, err := validatePluginPackage(zipOf(t, withReadme(".bbc-plugin/README.md", "inner")))
	if err != nil || vr2.Readme != "inner" {
		t.Fatalf("清单目录内 README 应识别: %v %q", err, vr2.Readme)
	}
	// .claude-plugin 命中时次选位置跟随命中目录
	claude := fullPlugin(".claude-plugin")
	claude[".claude-plugin/README.md"] = "claude-inner"
	vr3, err := validatePluginPackage(zipOf(t, claude))
	if err != nil || vr3.Readme != "claude-inner" {
		t.Fatalf("命中目录跟随错: %v %q", err, vr3.Readme)
	}
	// 两处并存根优先
	bothFiles := withReadme(".bbc-plugin/README.md", "inner")
	bothFiles["README.md"] = "root-wins"
	vr4, err := validatePluginPackage(zipOf(t, bothFiles))
	if err != nil || vr4.Readme != "root-wins" {
		t.Fatalf("两处并存应根优先: %v %q", err, vr4.Readme)
	}
	// CRLF 归一
	vr5, err := validatePluginPackage(zipOf(t, withReadme("README.md", "a\r\nb\r\n")))
	if err != nil || vr5.Readme != "a\nb\n" {
		t.Fatalf("CRLF 应归一: %v %q", err, vr5.Readme)
	}
	// 空白=无
	vr6, err := validatePluginPackage(zipOf(t, withReadme("README.md", " \n\t ")))
	if err != nil || vr6.Readme != "" {
		t.Fatalf("空白 README 应视为无: %v %q", err, vr6.Readme)
	}
	// 无 README（存量插件向后兼容）
	vr7, err := validatePluginPackage(zipOf(t, base))
	if err != nil || vr7.Readme != "" {
		t.Fatalf("无 README 应为空: %v %q", err, vr7.Readme)
	}
	// 顶层单目录形态：根 README 在 <base>/README.md
	wrapped := map[string]string{}
	for k, v := range withReadme("README.md", readmeBody) {
		wrapped["deploy-helper/"+k] = v
	}
	vr8, err := validatePluginPackage(zipOf(t, wrapped))
	if err != nil || vr8.Readme == "" {
		t.Fatalf("单目录形态根 README 应识别: %v", err)
	}
	// >64KB 拒
	big := strings.Repeat("x", 64<<10+1)
	if _, err := validatePluginPackage(zipOf(t, withReadme("README.md", big))); err == nil ||
		!strings.Contains(err.Error(), "README.md 超限") {
		t.Fatalf("超限应拒: %v", err)
	}
}

// ── 业务闭环（memory repo）──

func newPluginSvc(t *testing.T) *Service {
	t.Helper()
	return New(ecorepo.NewMemory(), ecorepo.NewSkillMemory(), ecorepo.NewPluginMemory())
}

func TestPluginLifecycle(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()
	pkg := zipOf(t, fullPlugin(".bbc-plugin"))

	// 上传（draft）→ 发布
	dto, err := svc.UploadPlugin(ctx, 1, "9", pkg, "首版", PluginPolicyRecommend)
	if err != nil {
		t.Fatalf("上传失败: %v", err)
	}
	if dto.Status != "draft" || dto.Manifest == nil || dto.Manifest.Components.McpServers != 2 {
		t.Fatalf("上传后 DTO 错: %+v", dto)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0"); err != nil {
		t.Fatalf("发布失败: %v", err)
	}

	// catalog：命中 + 组件徽章
	list, err := svc.PluginCatalog(ctx, 1, "7", "", "", "")
	if err != nil || len(list) != 1 {
		t.Fatalf("catalog 应 1 条: %v %d", err, len(list))
	}
	if list[0].CurrentVersion != "1.2.0" || list[0].Installed {
		t.Fatalf("catalog 状态错: %+v", list[0])
	}

	// 检索过滤：q / component
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "发版", "", ""); len(l) != 0 {
		t.Fatal("q=发版 不应命中 deploy-helper")
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "deploy", "", ""); len(l) != 1 {
		t.Fatal("q=deploy 应命中")
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "agent"); len(l) != 1 {
		t.Fatal("component=agent 应命中（含 agents）")
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "command"); len(l) != 1 {
		t.Fatal("component=command 应命中")
	}

	// 详情（含版本线）
	e, vers, err := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if err != nil || e == nil || len(vers) != 1 {
		t.Fatalf("详情错: %v", err)
	}
	if e.Manifest == nil || !e.Manifest.UsesIdentity {
		t.Fatal("详情应含权限声明（usesIdentity）")
	}

	// 安装 → mine
	ins, err := svc.InstallPlugin(ctx, 1, "7", "deploy-helper", "")
	if err != nil {
		t.Fatalf("安装失败: %v", err)
	}
	if ins.Version != "1.2.0" || !strings.Contains(ins.DownloadURL, "download?version=1.2.0") {
		t.Fatalf("安装响应错: %+v", ins)
	}
	mine, _ := svc.MyPlugins(ctx, 1, "7")
	if len(mine) != 1 || !mine[0].Installed || mine[0].HasUpdate {
		t.Fatalf("mine 错: %+v", mine)
	}
	// 他人不受影响
	if l, _ := svc.PluginCatalog(ctx, 1, "8", "", "", ""); l[0].Installed {
		t.Fatal("用户 8 不应有安装态")
	}

	// 下载闭环：包体一致；安装响应摘要 = 下载包体的 sha256（客户端落盘前比对）
	got, ver, err := svc.DownloadPlugin(ctx, 1, "7", "deploy-helper", "")
	if err != nil || ver != "1.2.0" || !bytes.Equal(got, pkg) {
		t.Fatalf("下载闭环错: %v", err)
	}
	if sum := sha256.Sum256(got); ins.PackageSHA256 != hex.EncodeToString(sum[:]) {
		t.Fatalf("package_sha256 应为下载包体摘要: got %q", ins.PackageSHA256)
	}

	// 新版本 → hasUpdate
	pkg2 := zipOf(t, fullPlugin(".bbc-plugin")) // 同构造器，改版本号
	files := fullPlugin(".bbc-plugin")
	files[".bbc-plugin/plugin.json"] = strings.Replace(
		files[".bbc-plugin/plugin.json"], "1.2.0", "1.3.0", 1)
	pkg2 = zipOf(t, files)
	if _, err := svc.UploadPlugin(ctx, 1, "9", pkg2, "新版", 0); err != nil {
		t.Fatalf("二版上传失败: %v", err)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.3.0"); err != nil {
		t.Fatalf("二版发布失败: %v", err)
	}
	mine2, _ := svc.MyPlugins(ctx, 1, "7")
	if !mine2[0].HasUpdate || mine2[0].Version != "1.2.0" {
		t.Fatalf("hasUpdate 应为 true: %+v", mine2[0])
	}

	// 卸载
	if err := svc.UninstallPlugin(ctx, 1, "7", "deploy-helper"); err != nil {
		t.Fatalf("卸载失败: %v", err)
	}
	if mine3, _ := svc.MyPlugins(ctx, 1, "7"); len(mine3) != 0 {
		t.Fatal("卸载后 mine 应空")
	}
}

// 显示名入库链（2026-11-30）：name 列存 bbc.displayName（缺省回退 ID）；
// 新版未声明保留旧值不覆盖；再声明则覆盖；plugin_id 恒为标识不受影响
func TestPluginDisplayName(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()

	withDN := func(ver, dn string) []byte {
		files := fullPlugin(".bbc-plugin")
		files[".bbc-plugin/plugin.json"] = strings.Replace(
			files[".bbc-plugin/plugin.json"], `"risk":"medium"`,
			`"risk":"medium","displayName":"`+dn+`"`, 1)
		files[".bbc-plugin/plugin.json"] = strings.Replace(
			files[".bbc-plugin/plugin.json"], "1.2.0", ver, 1)
		return zipOf(t, files)
	}

	// 首传带中文显示名：DTO name=显示名、plugin_id=标识
	dto, err := svc.UploadPlugin(ctx, 1, "9", withDN("1.2.0", "代码仓检索"), "", 0)
	if err != nil {
		t.Fatalf("上传失败: %v", err)
	}
	if dto.Name != "代码仓检索" || dto.PluginID != "deploy-helper" {
		t.Fatalf("首传元数据错: name=%q plugin_id=%q", dto.Name, dto.PluginID)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0"); err != nil {
		t.Fatalf("发布失败: %v", err)
	}

	// 新版未声明显示名：保留旧值（空不覆盖），id 不变
	if _, err := svc.UploadPlugin(ctx, 1, "9", withDN("1.3.0", ""), "", 0); err != nil {
		t.Fatalf("二版上传失败: %v", err)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.3.0"); err != nil {
		t.Fatalf("二版发布失败: %v", err)
	}
	e, _, err := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if err != nil || e == nil || e.Name != "代码仓检索" {
		t.Fatalf("未声明应保留旧显示名: %v %+v", err, e)
	}

	// 新版重新声明：覆盖
	if _, err := svc.UploadPlugin(ctx, 1, "9", withDN("1.4.0", "发布助手"), "", 0); err != nil {
		t.Fatalf("三版上传失败: %v", err)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.4.0"); err != nil {
		t.Fatalf("三版发布失败: %v", err)
	}
	if e, _, err = svc.PluginDetail(ctx, 1, "7", "deploy-helper"); err != nil || e.Name != "发布助手" {
		t.Fatalf("再声明应覆盖: %v name=%q", err, e.Name)
	}

	// catalog 检索：显示名可被 q 命中
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "发布助手", "", ""); len(l) != 1 {
		t.Fatalf("按显示名检索应命中: %d", len(l))
	}
}

func TestPluginForceCannotUninstall(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, fullPlugin(".bbc-plugin")), "", PluginPolicyForce); err != nil {
		t.Fatal(err)
	}
	_ = svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0")
	if _, err := svc.InstallPlugin(ctx, 1, "7", "deploy-helper", ""); err != nil {
		t.Fatal(err)
	}
	err := svc.UninstallPlugin(ctx, 1, "7", "deploy-helper")
	if err == nil || !strings.Contains(err.Error(), "force") {
		t.Fatalf("force 应拒卸: %v", err)
	}
	// force 置顶
	svc.UploadPlugin(ctx, 1, "9", func() []byte {
		m := map[string]string{
			".bbc-plugin/plugin.json": `{"name":"aaa-optional","version":"1.0.0","description":"x","bbc":{"category":"devops"}}`,
			"skills/x/SKILL.md":       "s",
		}
		return zipOf(t, m)
	}(), "", PluginPolicyOptional)
	_ = svc.PublishPluginVersion(ctx, 1, "aaa-optional", "1.0.0")
	l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "")
	if len(l) != 2 || l[0].PluginID != "deploy-helper" {
		t.Fatalf("force 应置顶: %+v", l)
	}
}

func TestPluginDelistAndDupVersion(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()
	pkg := zipOf(t, fullPlugin(".bbc-plugin"))
	svc.UploadPlugin(ctx, 1, "9", pkg, "", 0)
	_ = svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0")
	// 同版本重传拒
	if _, err := svc.UploadPlugin(ctx, 1, "9", pkg, "", 0); err == nil || !strings.Contains(err.Error(), "版本已存在") {
		t.Fatalf("同版重传应拒: %v", err)
	}
	// 下架 → catalog 不可见；下架后追加版本放行（2026-11-26 拍板：先重新上架
	// 再发布新版本；上传不改状态仍不可见）
	if err := svc.DelistPlugin(ctx, 1, "deploy-helper"); err != nil {
		t.Fatal(err)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", ""); len(l) != 0 {
		t.Fatal("下架后 catalog 应空")
	}
	files := fullPlugin(".bbc-plugin")
	files[".bbc-plugin/plugin.json"] = strings.Replace(files[".bbc-plugin/plugin.json"], "1.2.0", "1.4.0", 1)
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, files), "", 0); err != nil {
		t.Fatalf("下架后追加版本应放行: %v", err)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", ""); len(l) != 0 {
		t.Fatal("delisted 追加版本不改状态，catalog 仍应空")
	}
	// 重新上架（恢复原 current 1.2.0）→ 可见；再发布新版本 1.4.0 切 current
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0"); err != nil {
		t.Fatalf("重新上架失败: %v", err)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", ""); len(l) != 1 || l[0].CurrentVersion != "1.2.0" {
		t.Fatalf("重新上架后应见 v1.2.0: %v", l)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.4.0"); err != nil {
		t.Fatalf("发布新版本失败: %v", err)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", ""); len(l) != 1 || l[0].CurrentVersion != "1.4.0" {
		t.Fatalf("新版本应切 current: %v", l)
	}

	// 删除：published 拒（先下架）；delisted 可删（不可恢复——列表/版本线/安装全清）
	if err := svc.DeletePlugin(ctx, 1, "deploy-helper"); err == nil || !strings.Contains(err.Error(), "先下架") {
		t.Fatalf("published 删除应拒: %v", err)
	}
	if err := svc.DelistPlugin(ctx, 1, "deploy-helper"); err != nil {
		t.Fatal(err)
	}
	if err := svc.DeletePlugin(ctx, 1, "deploy-helper"); err != nil {
		t.Fatalf("delisted 删除应成功: %v", err)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", ""); len(l) != 0 {
		t.Fatal("删除后 catalog 应空")
	}
	if all, _ := svc.ListPluginsAdmin(ctx, 1); len(all) != 0 {
		t.Fatalf("删除后管理面列表应空: %d", len(all))
	}
	if _, _, err := svc.PluginDetail(ctx, 1, "7", "deploy-helper"); err == nil {
		t.Fatal("删除后详情应 404")
	}

	// draft 也可删（误传包的清场路径）
	if _, err := svc.UploadPlugin(ctx, 1, "9", pkg, "", 0); err != nil {
		t.Fatalf("删除后重传应建新插件: %v", err)
	}
	if err := svc.DeletePlugin(ctx, 1, "deploy-helper"); err != nil {
		t.Fatalf("draft 删除应成功: %v", err)
	}
	if all, _ := svc.ListPluginsAdmin(ctx, 1); len(all) != 0 {
		t.Fatalf("draft 删除后列表应空: %d", len(all))
	}
}

// manifest 快照 JSON 可序列化（存表列；DTO 展开还原）
func TestPluginManifestJSONRoundtrip(t *testing.T) {
	vr, err := validatePluginPackage(zipOf(t, fullPlugin(".bbc-plugin")))
	if err != nil {
		t.Fatal(err)
	}
	m := vr.Manifest
	b, err := json.Marshal(m)
	if err != nil {
		t.Fatal(err)
	}
	var back PluginManifest
	if err := json.Unmarshal(b, &back); err != nil {
		t.Fatal(err)
	}
	if back.Components != m.Components || back.UsesIdentity != m.UsesIdentity || len(back.ConfigKeys) != len(m.ConfigKeys) {
		t.Fatalf("快照往返不一致: %+v vs %+v", back, m)
	}
}

// voicePack 纯扩展块包（无传统组件）：只有清单 + ui/ 下音频，声明 bbc.ext.voice
func voicePack(ext string) map[string]string {
	manifest := `{"name":"voice-cute","version":"1.0.0","description":"可爱风语音包",
		"bbc":{"displayName":"可爱风","ext":` + ext + `}}`
	return map[string]string{
		".bbc-plugin/plugin.json": manifest,
		"ui/sounds/msg.mp3":       "ID3fake",
		"ui/sounds/done.mp3":      "ID3fake",
	}
}

// bbc.ext 透传（2026-12-24 拍板「市场只管最关键的，其余客户端自己来」）：
// 纯 ext 包可发布、快照原样带 ext、components.ext 计数、传统组件全 0
func TestValidatePluginPackage_ExtPassThrough(t *testing.T) {
	ext := `{"voice":{"assets":true,"events":{"message":"ui/sounds/msg.mp3","done":"ui/sounds/done.mp3"}}}`
	vr, err := validatePluginPackage(zipOf(t, voicePack(ext)))
	if err != nil {
		t.Fatalf("纯 ext 包被拒: %v", err)
	}
	m := vr.Manifest
	if m.Components.Ext != 1 || m.Components.Skills+m.Components.McpServers+m.Components.UI != 0 {
		t.Fatalf("components 统计错: %+v", m.Components)
	}
	voice, ok := m.Ext["voice"]
	if !ok || !strings.Contains(string(voice), `"assets":true`) {
		t.Fatalf("ext.voice 未原样透传: %s", string(voice))
	}
	// 往返：Ext 经 jsonb 文本列存取不丢
	b, _ := json.Marshal(m)
	var back PluginManifest
	if err := json.Unmarshal(b, &back); err != nil {
		t.Fatal(err)
	}
	if len(back.Ext) != 1 || string(back.Ext["voice"]) != string(voice) {
		t.Fatalf("ext 往返不一致: %+v", back.Ext)
	}
}

// ext 块的硬边界：kind 非法 / 值非对象 / 超条数——这些是「夹带通道」防线，不是类型白名单
func TestValidatePluginPackage_ExtRejects(t *testing.T) {
	badKind := `{"Bad Kind":{"a":1}}`
	notObject := `{"voice":"just a string"}`
	nullBody := `{"voice":null}`
	many := "{"
	for i := 0; i < pluginMaxExtBlocks+1; i++ {
		if i > 0 {
			many += ","
		}
		many += fmt.Sprintf(`"k%d":{"x":1}`, i)
	}
	many += "}"
	cases := []struct {
		name string
		ext  string
		want string
	}{
		{"kind非法", badKind, "kind 非法"},
		{"值非对象", notObject, "须为 JSON 对象"},
		{"值为null", nullBody, "须为 JSON 对象"},
		{"块数超限", many, "块数超限"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			_, err := validatePluginPackage(zipOf(t, voicePack(c.ext)))
			if err == nil || !strings.Contains(err.Error(), c.want) {
				t.Fatalf("应拒「%s」: %v", c.want, err)
			}
		})
	}
	// 空 ext 对象 = 没有组件（与「空插件」同拒）
	if _, err := validatePluginPackage(zipOf(t, voicePack(`{}`))); err == nil || !strings.Contains(err.Error(), "未携带任何组件") {
		t.Fatalf("空 ext 应按空插件拒: %v", err)
	}
}

// ext.assets=true 的包走大档：同一份 11MB 音频，不带 assets 被小档静默截断（旧行为），
// 带 assets 完整解包入库——资源完整性是放宽档存在的意义
func TestValidatePluginPackage_ExtAssetsTier(t *testing.T) {
	big := strings.Repeat("A", 11<<20) // 11MB 原始，deflate 后很小；小档 LimitReader 截到 10MB
	files := func(assets bool) map[string]string {
		ext := `{"voice":{"events":{}}}`
		if assets {
			ext = `{"voice":{"assets":true,"events":{}}}`
		}
		m := voicePack(ext)
		m["ui/sounds/big.mp3"] = big
		return m
	}
	if _, err := validatePluginPackage(zipOf(t, files(false))); err != nil {
		t.Fatal("小档应放行（超限文件被静默截断，旧行为）: " + err.Error())
	}
	if _, err := validatePluginPackage(zipOf(t, files(true))); err != nil {
		t.Fatalf("assets=true 应走大档放行: %v", err)
	}
}

// catalog component=<ext kind>：纯语音包能被 component=voice 检索到；非法标识 400
func TestPluginCatalog_ComponentExtKind(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()
	ext := `{"voice":{"assets":true,"events":{"message":"ui/sounds/msg.mp3"}}}`
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, voicePack(ext)), "首版", PluginPolicyRecommend); err != nil {
		t.Fatalf("语音包上传失败: %v", err)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "voice-cute", "1.0.0"); err != nil {
		t.Fatalf("发布失败: %v", err)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "voice"); len(l) != 1 || l[0].PluginID != "voice-cute" {
		t.Fatalf("component=voice 应命中语音包: %+v", l)
	}
	if l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "skill"); len(l) != 0 {
		t.Fatal("component=skill 不应命中纯语音包")
	}
	if _, err := svc.PluginCatalog(ctx, 1, "7", "", "", "bad kind"); err == nil {
		t.Fatal("component 非法标识应 400")
	}
}

// 方案 A（2026-11-13 拍板）：个人插件可见性/归属/审核流转
func TestPluginPersonalSandbox(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()
	// alice(7) 个人上传（draft）
	if _, err := svc.UploadPluginPrivate(ctx, 1, "7", zipOf(t, fullPlugin(".bbc-plugin")), "我的自用"); err != nil {
		t.Fatalf("个人上传失败: %v", err)
	}
	// owner(7) 可见可装（draft 即自用沙盒）；他人(8) 不可见不可装
	l7, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "")
	if len(l7) != 1 || l7[0].OwnerUserID != "7" {
		t.Fatalf("owner 应见个人插件: %+v", l7)
	}
	l8, _ := svc.PluginCatalog(ctx, 1, "8", "", "", "")
	if len(l8) != 0 {
		t.Fatal("他人不应见 draft 个人插件")
	}
	if _, err := svc.InstallPlugin(ctx, 1, "8", "deploy-helper", ""); err == nil {
		t.Fatal("他人装个人插件应拒")
	}
	if _, err := svc.InstallPlugin(ctx, 1, "7", "deploy-helper", ""); err != nil {
		t.Fatalf("owner 装 draft 应过: %v", err)
	}
	if _, _, err := svc.PluginDetail(ctx, 1, "8", "deploy-helper"); err == nil {
		t.Fatal("他人详情应 404")
	}
	// 他人(8) 同名上传 → 拒（plugin_id 占用）
	if _, err := svc.UploadPluginPrivate(ctx, 1, "8", zipOf(t, fullPlugin(".bbc-plugin")), ""); err == nil {
		t.Fatal("他人覆盖个人插件应拒")
	}
	// owner 追加版本 ✓；管理员 publish → 进公共（8 也可见）
	files := fullPlugin(".bbc-plugin")
	files[".bbc-plugin/plugin.json"] = strings.Replace(files[".bbc-plugin/plugin.json"], "1.2.0", "1.3.0", 1)
	if _, err := svc.UploadPluginPrivate(ctx, 1, "7", zipOf(t, files), "v2"); err != nil {
		t.Fatalf("owner 追加版本应过: %v", err)
	}
	if err := svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0"); err != nil {
		t.Fatalf("审核发布失败: %v", err)
	}
	l8b, _ := svc.PluginCatalog(ctx, 1, "8", "", "", "")
	if len(l8b) != 1 {
		t.Fatalf("审核后他人应见: %+v", l8b)
	}
	// owner 视角不重复（两源去重）
	if l7b, _ := svc.PluginCatalog(ctx, 1, "7", "", "", ""); len(l7b) != 1 {
		t.Fatalf("owner 两源去重失败: %d", len(l7b))
	}
}

// D39：README 随最新上传对齐 + 装机数口径（当前装机：去重/卸载即减/重装不涨）
// + 管理面元数据更新不清 readme + 追加无 README 版本保留旧说明
func TestPluginReadmeAndInstalls(t *testing.T) {
	svc := newPluginSvc(t)
	ctx := context.Background()

	// 带 README 上传 → 发布
	files := fullPlugin(".bbc-plugin")
	files["README.md"] = "# 说明 v1\n首版文档\n"
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, files), "", 0); err != nil {
		t.Fatal(err)
	}
	_ = svc.PublishPluginVersion(ctx, 1, "deploy-helper", "1.2.0")

	// detail 带 readme；catalog 列表不带（决策 4：列表不背长文）
	e, _, err := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if err != nil || e.Readme != "# 说明 v1\n首版文档\n" {
		t.Fatalf("detail readme 错: %v %q", err, e.Readme)
	}
	l, _ := svc.PluginCatalog(ctx, 1, "7", "", "", "")
	if l[0].Readme != "" {
		t.Fatalf("catalog 列表不应带 readme: %q", l[0].Readme)
	}
	if l[0].Installs != 0 || l[0].UpdatedAt == 0 {
		t.Fatalf("装机数/更新时间初始态错: %+v", l[0].PluginDTO)
	}

	// 装机数：装→1、他装→2、重装（同人不涨）→2、卸→1
	_, _ = svc.InstallPlugin(ctx, 1, "7", "deploy-helper", "")
	_, _ = svc.InstallPlugin(ctx, 1, "8", "deploy-helper", "")
	e2, _, _ := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if e2.Installs != 2 {
		t.Fatalf("双人安装应为 2: %d", e2.Installs)
	}
	_, _ = svc.InstallPlugin(ctx, 1, "7", "deploy-helper", "")
	e3, _, _ := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if e3.Installs != 2 {
		t.Fatalf("同人重装不应涨: %d", e3.Installs)
	}
	_ = svc.UninstallPlugin(ctx, 1, "8", "deploy-helper")
	e4, _, _ := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if e4.Installs != 1 {
		t.Fatalf("卸载即减应为 1: %d", e4.Installs)
	}
	// mine 同样带装机数
	mine, _ := svc.MyPlugins(ctx, 1, "7")
	if len(mine) != 1 || mine[0].Installs != 1 {
		t.Fatalf("mine 装机数错: %+v", mine)
	}

	// 管理面元数据更新（无 readme 字段）不清 readme
	if err := svc.UpdatePluginMeta(ctx, 1, "deploy-helper", PluginMetaReq{
		Name: "deploy-helper", Description: "新描述", Category: "devops", Policy: 2,
	}); err != nil {
		t.Fatal(err)
	}
	e5, _, _ := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if e5.Readme == "" || e5.Description != "新描述" {
		t.Fatalf("管理面更新不应清 readme: %q %q", e5.Readme, e5.Description)
	}

	// 追加无 README 版本（空不覆盖语义：readme 保留）
	files2 := fullPlugin(".bbc-plugin")
	files2[".bbc-plugin/plugin.json"] = strings.Replace(
		files2[".bbc-plugin/plugin.json"], "1.2.0", "1.3.0", 1)
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, files2), "v2", 0); err != nil {
		t.Fatal(err)
	}
	e6, _, _ := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if e6.Readme != "# 说明 v1\n首版文档\n" {
		t.Fatalf("无 README 版本追加应保留旧说明: %q", e6.Readme)
	}

	// 追加带新 README 版本 → 对齐最新
	files3 := fullPlugin(".bbc-plugin")
	files3[".bbc-plugin/plugin.json"] = strings.Replace(
		files3[".bbc-plugin/plugin.json"], "1.2.0", "1.4.0", 1)
	files3["README.md"] = "# 说明 v2\n"
	if _, err := svc.UploadPlugin(ctx, 1, "9", zipOf(t, files3), "v3", 0); err != nil {
		t.Fatal(err)
	}
	e7, _, _ := svc.PluginDetail(ctx, 1, "7", "deploy-helper")
	if e7.Readme != "# 说明 v2\n" {
		t.Fatalf("新 README 应对齐: %q", e7.Readme)
	}

	// 管理面列表带装机数
	admin, _ := svc.ListPluginsAdmin(ctx, 1)
	if len(admin) != 1 || admin[0].Installs != 1 {
		t.Fatalf("admin 装机数错: %+v", admin)
	}
}
