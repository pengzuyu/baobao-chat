// 平台内置插件（bbc-platform）与市场校验器同口径把关：源目录在壳侧
// include_str! 编译分发（client/src-tauri/bundled-plugins/），不经服务端发布，
// 这里在 CI 对同一份内容跑 validatePluginPackage——格式漂移在这里红，而不是
// 装到用户机器上静默不生效。
package ecoservice

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestValidateBundledPlatformPlugin(t *testing.T) {
	root := filepath.Join("..", "..", "..", "..", "client", "src-tauri", "bundled-plugins", "bbc-platform")
	var files map[string]string
	files = map[string]string{}
	err := filepath.WalkDir(root, func(path string, d os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.IsDir() {
			return nil
		}
		body, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(root, path)
		if err != nil {
			return err
		}
		files[filepath.ToSlash(rel)] = string(body)
		return nil
	})
	if err != nil {
		t.Fatalf("读内置插件源目录失败: %v", err)
	}
	if len(files) != 5 { // plugin.json + 4 SKILL.md
		t.Fatalf("内置包文件数预期 5，实得 %d: %v", len(files), files)
	}
	res, err := validatePluginPackage(zipOf(t, files))
	if err != nil {
		t.Fatalf("内置插件未过发布校验器: %v", err)
	}
	if res.Manifest.Name != "bbc-platform" {
		t.Fatalf("快照 name=%q，预期 bbc-platform", res.Manifest.Name)
	}
	if res.Manifest.Components.Skills != 4 {
		t.Fatalf("skills 组件数=%d，预期 4", res.Manifest.Components.Skills)
	}
	if res.Manifest.Components.McpServers != 0 || res.Manifest.Components.UI != 0 || res.Manifest.Components.Commands != 0 || res.Manifest.Components.Agents != 0 {
		t.Fatalf("内置包应只有 skills 组件: %+v", res.Manifest.Components)
	}
	for _, name := range []string{"skills/bbc-runtime-env/SKILL.md", "skills/bbc-plugin-vars/SKILL.md", "skills/bbc-paths-secrets/SKILL.md", "skills/bbc-skill-authoring/SKILL.md"} {
		if !strings.Contains(files[name], "SKILL") && !strings.Contains(files[name], "---") {
			t.Fatalf("%s 内容异常", name)
		}
	}
}
