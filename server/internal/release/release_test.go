package release

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"golang.org/x/crypto/blake2b"
)

func TestCompareSemver(t *testing.T) {
	cases := []struct {
		a, b string
		want int
	}{
		{"0.1.10", "0.1.9", 1}, // 数字段比较（非字典序）
		{"0.1.9", "0.1.10", -1},
		{"0.2.0", "0.1.99", 1},
		{"1.0.0", "1.0.0", 0},
		{"v0.1.1", "0.1.1", 0}, // v 前缀容忍
	}
	for _, c := range cases {
		if got := compareSemver(c.a, c.b); got != c.want {
			t.Errorf("compareSemver(%q,%q)=%d want %d", c.a, c.b, got, c.want)
		}
	}
}

func TestSortVersionsDesc(t *testing.T) {
	vs := []string{"0.1.2", "0.1.10", "0.2.0", "0.1.9"}
	SortVersionsDesc(vs)
	want := []string{"0.2.0", "0.1.10", "0.1.9", "0.1.2"}
	for i := range want {
		if vs[i] != want[i] {
			t.Fatalf("排序结果 %v want %v", vs, want)
		}
	}
}

func TestIsUpdaterFile(t *testing.T) {
	cases := map[string]bool{
		"BaobaoChat.app.tar.gz": true,
		"BaobaoChat.AppImage":   true,
		"BaobaoChat-setup.exe":  true,
		"BaobaoChat_0.1.0.dmg":  false, // 官网直链包，不参与自动更新
		"BaobaoChat_0.1.0.deb":  false,
	}
	for f, want := range cases {
		if got := IsUpdaterFile(f); got != want {
			t.Errorf("IsUpdaterFile(%q)=%v want %v", f, got, want)
		}
	}
}

func TestRegisterInputValidate(t *testing.T) {
	base := func() RegisterInput {
		return RegisterInput{Version: "0.2.0", Platform: "darwin-aarch64",
			Filename: "BaobaoChat.app.tar.gz", StorageKey: "v0.2.0/darwin-aarch64/BaobaoChat.app.tar.gz",
			Signature: "sig"}
	}
	// 合法
	in := base()
	if err := in.Validate(); err != nil || in.Channel != ChannelStable {
		t.Fatalf("合法入参应通过且 channel 回落 stable：err=%v channel=%q", err, in.Channel)
	}
	// updater 包缺签名 → 拒绝
	in = base()
	in.Signature = ""
	if err := in.Validate(); err == nil {
		t.Fatal("updater 包无签名应拒绝")
	}
	// 官网直链包无签名 → 允许
	in = base()
	in.Filename = "BaobaoChat_0.2.0_aarch64.dmg"
	in.Signature = ""
	if err := in.Validate(); err != nil {
		t.Fatalf("非 updater 包无签名应允许：%v", err)
	}
	// 非法平台
	in = base()
	in.Platform = "freebsd-x86_64"
	if err := in.Validate(); err == nil {
		t.Fatal("非法平台应拒绝")
	}
	// 非法通道
	in = base()
	in.Channel = "nightly"
	if err := in.Validate(); err == nil {
		t.Fatal("非法通道应拒绝")
	}
}

func TestStorageKeyFor(t *testing.T) {
	got := StorageKeyFor("0.2.0", "windows-x86_64", "BaobaoChat-setup.exe")
	want := "v0.2.0/windows-x86_64/BaobaoChat-setup.exe"
	if got != want {
		t.Fatalf("StorageKeyFor=%q want %q", got, want)
	}
}

// perPlatformRecs 按平台模型样本（已发布，published_at DESC）：
// mac 0.1.10 先发、Windows 0.1.9 后发——各平台版本号不同步是常态
func perPlatformRecs(now time.Time) []Record {
	return []Record{
		{Version: "0.1.9", Platform: "windows-x86_64", Filename: "BaobaoChat_0.1.9_x64-setup.exe",
			StorageKey: "v0.1.9/windows-x86_64/BaobaoChat_0.1.9_x64-setup.exe", Size: 300, SHA256: "dd",
			Signature: "sw", HasSig: true, Notes: "win 0.1.9", Status: StatusPublished, PublishedAt: now},
		{Version: "0.1.10", Platform: "darwin-aarch64", Filename: "BaobaoChat.app.tar.gz",
			StorageKey: "v0.1.10/darwin-aarch64/BaobaoChat.app.tar.gz", Size: 100, SHA256: "ee",
			Signature: "sm", HasSig: true, Notes: "mac 0.1.10", Status: StatusPublished, PublishedAt: now.Add(-time.Hour)},
		{Version: "0.1.10", Platform: "darwin-aarch64", Filename: "BaobaoChat_0.1.10_aarch64.dmg",
			StorageKey: "v0.1.10/darwin-aarch64/BaobaoChat_0.1.10_aarch64.dmg", Size: 200, SHA256: "ff",
			Notes: "mac 0.1.10", Status: StatusPublished, PublishedAt: now.Add(-time.Hour)},
		{Version: "0.1.9", Platform: "darwin-aarch64", Filename: "BaobaoChat.app.tar.gz",
			StorageKey: "v0.1.9/darwin-aarch64/BaobaoChat.app.tar.gz", Size: 90, SHA256: "cc",
			Signature: "s0", HasSig: true, Notes: "mac 0.1.9", Status: StatusPublished, PublishedAt: now.Add(-48 * time.Hour)},
	}
}

// TestPerPlatformLive 各平台线上版本独立（2026-11-30 用户拍板「不同平台应该分开，各自平台
// 分别记录自己的历史版本」）：Windows 0.1.9 后发，不得抢走 mac 0.1.10 的线上指针。
func TestPerPlatformLive(t *testing.T) {
	recs := perPlatformRecs(time.Now().UTC())
	live := liveByPlatform(recs)
	if live["darwin-aarch64"] != "0.1.10" || live["windows-x86_64"] != "0.1.9" {
		t.Fatalf("各平台线上版本：%v", live)
	}
	if got := maxLiveVersion(live); got != "0.1.10" {
		t.Fatalf("最高线上版本=%s want 0.1.10", got)
	}
	// 列表接口口径：记录任意顺序、混入草稿也不影响（草稿不算线上）
	mixed := append([]Record{{Version: "0.2.0", Platform: "linux-x86_64", Status: StatusDraft}}, recs...)
	if got := livePlatformVersions(mixed); got["linux-x86_64"] != "" || got["darwin-aarch64"] != "0.1.10" || got["windows-x86_64"] != "0.1.9" {
		t.Fatalf("列表接口各平台线上版本：%v", got)
	}

	base := "http://bbc.example.internal"
	// 旧客户端固定地址清单：单版本→取最高线上版本 0.1.10，只带处于该版本的 mac
	old := buildLatestManifest(base, recs)
	if old.Version != "0.1.10" || old.Notes != "mac 0.1.10" {
		t.Fatalf("旧清单 version=%s notes=%q", old.Version, old.Notes)
	}
	if _, has := old.Platforms["windows-x86_64"]; has {
		t.Fatalf("旧清单不应带落后一版的 Windows：%+v", old.Platforms)
	}
	if u := old.Platforms["darwin-aarch64"]; u.Signature != "sm" || u.URL != base+"/update/releases/v0.1.10/darwin-aarch64/BaobaoChat.app.tar.gz" {
		t.Fatalf("旧清单 mac 载荷：%+v", u)
	}

	// 按平台清单：各自指向各自线上版本
	win := buildPlatformManifest(base, recs, "windows-x86_64")
	if win.Version != "0.1.9" || len(win.Platforms) != 1 || win.Platforms["windows-x86_64"].Signature != "sw" {
		t.Fatalf("Windows 清单 version=%s platforms=%+v", win.Version, win.Platforms)
	}
	mac := buildPlatformManifest(base, recs, "darwin-aarch64")
	if mac.Version != "0.1.10" || len(mac.Platforms) != 1 || mac.Platforms["darwin-aarch64"].Signature != "sm" {
		t.Fatalf("mac 清单 version=%s platforms=%+v", mac.Version, mac.Platforms)
	}
	// 无已发布记录的平台 → 空清单（handler 据此 404）
	if got := buildPlatformManifest(base, recs, "linux-x86_64"); got.Version != "" {
		t.Fatalf("无发布的平台应空清单，得 version=%s", got.Version)
	}

	// 官网数据：platforms 视图各平台各一份（线上版本+该版本下载项）；顶层=最高线上版本那一份；
	// releases 历史仍按版本聚合（semver 倒序，含全部平台）
	info := buildInfo(base, recs)
	if info.Version != "0.1.10" || len(info.Platforms) != 2 || len(info.Releases) != 2 || info.Releases[0].Version != "0.1.10" {
		t.Fatalf("info 顶层=%s platforms=%d releases=%d", info.Version, len(info.Platforms), len(info.Releases))
	}
	find := func(p string) *PlatformRelease {
		for i := range info.Platforms {
			if info.Platforms[i].Platform == p {
				return &info.Platforms[i]
			}
		}
		return nil
	}
	if w := find("windows-x86_64"); w == nil || w.Version != "0.1.9" || len(w.Downloads) != 1 || w.Downloads[0].File != "BaobaoChat_0.1.9_x64-setup.exe" {
		t.Fatalf("Windows 平台视图：%+v", find("windows-x86_64"))
	}
	if m := find("darwin-aarch64"); m == nil || m.Version != "0.1.10" || len(m.Downloads) != 2 {
		t.Fatalf("mac 平台视图：%+v", find("darwin-aarch64"))
	}
	if find("linux-x86_64") != nil {
		t.Fatal("无已发布记录的平台不应出现在 platforms 视图")
	}
}

// TestPerPlatformRollbackPointer 回滚=只切该平台指针：mac 被回滚到 0.1.9 后，mac 清单与
// 官网卡片回到 0.1.9；Windows 不受影响；历史里 0.1.10 仍在
func TestPerPlatformRollbackPointer(t *testing.T) {
	now := time.Now().UTC()
	recs := perPlatformRecs(now)
	// mac 0.1.9 的包被 TouchVersion 提到最前；mac 0.1.10 仍 published 但不再是最新的
	out := []Record{{Version: "0.1.9", Platform: "darwin-aarch64", Filename: "BaobaoChat.app.tar.gz",
		StorageKey: "v0.1.9/darwin-aarch64/BaobaoChat.app.tar.gz", Size: 90, SHA256: "cc",
		Signature: "s0", HasSig: true, Notes: "mac 0.1.9", Status: StatusPublished, PublishedAt: now.Add(time.Minute)}}
	out = append(out, recs...)

	base := "http://bbc.example.internal"
	if got := liveByPlatform(out)["darwin-aarch64"]; got != "0.1.9" {
		t.Fatalf("回滚后 mac 线上版本=%s want 0.1.9", got)
	}
	if mac := buildPlatformManifest(base, out, "darwin-aarch64"); mac.Version != "0.1.9" || mac.Platforms["darwin-aarch64"].Signature != "s0" {
		t.Fatalf("回滚后 mac 清单 version=%s platforms=%+v", mac.Version, mac.Platforms)
	}
	if win := buildPlatformManifest(base, out, "windows-x86_64"); win.Version != "0.1.9" || win.Platforms["windows-x86_64"].Signature != "sw" {
		t.Fatalf("回滚 mac 不应影响 Windows：%+v", win)
	}
	info := buildInfo(base, out)
	if info.Version != "0.1.9" || info.Platforms[1].Version != "0.1.9" || info.Releases[0].Version != "0.1.10" {
		t.Fatalf("回滚后官网数据 顶层=%s mac视图=%s 历史[0]=%s", info.Version, info.Platforms[1].Version, info.Releases[0].Version)
	}
	// 两平台线上版本一致 → 旧清单同时带两个平台
	if old := buildLatestManifest(base, out); old.Version != "0.1.9" || len(old.Platforms) != 2 {
		t.Fatalf("旧清单 version=%s platforms=%+v", old.Version, old.Platforms)
	}
}

// TestVersionReqPlatform 发布/撤回/回滚的 platform 可选参数：缺省=整版本；给了须是受支持的平台
func TestVersionReqPlatform(t *testing.T) {
	v := versionReq{Version: "0.1.9"}
	if err := v.validate(); err != nil || v.Channel != ChannelStable || v.scope() != "" || v.target() != "stable/0.1.9" {
		t.Fatalf("缺省 platform：err=%v channel=%s scope=%q target=%q", err, v.Channel, v.scope(), v.target())
	}
	v = versionReq{Version: "0.1.9", Channel: ChannelBeta, Platform: "windows-x86_64"}
	if err := v.validate(); err != nil || v.scope() == "" || v.target() != "beta/0.1.9/windows-x86_64" {
		t.Fatalf("指定 platform：err=%v scope=%q target=%q", err, v.scope(), v.target())
	}
	if err := (&versionReq{Version: "0.1.9", Platform: "os2"}).validate(); err == nil {
		t.Fatal("未知 platform 应拒绝")
	}
}

// buildDownloads/groupByVersion 核心：历史按 semver 倒序；下载 URL 指向各自版本；updater 文件标 autoUpdate
// （本测试直接用 Module.Info 的内部逻辑等价物：构造记录 → 期望结构）
func TestBuildInfoSemantics(t *testing.T) {
	now := time.Now().UTC()
	recs := []Record{
		// v0.2.0（线上，回滚后 published_at 最新）
		{Version: "0.2.0", Platform: "darwin-aarch64", Filename: "BaobaoChat.app.tar.gz",
			StorageKey: "v0.2.0/darwin-aarch64/BaobaoChat.app.tar.gz", Size: 100, SHA256: "aa",
			Signature: "s1", HasSig: true, Notes: "v0.2.0 说明", Status: StatusPublished, PublishedAt: now},
		{Version: "0.2.0", Platform: "darwin-aarch64", Filename: "BaobaoChat_0.2.0_aarch64.dmg",
			StorageKey: "v0.2.0/darwin-aarch64/BaobaoChat_0.2.0_aarch64.dmg", Size: 200, SHA256: "bb",
			Notes: "v0.2.0 说明", Status: StatusPublished, PublishedAt: now},
		// v0.1.9（历史）
		{Version: "0.1.9", Platform: "darwin-aarch64", Filename: "BaobaoChat.app.tar.gz",
			StorageKey: "v0.1.9/darwin-aarch64/BaobaoChat.app.tar.gz", Size: 90, SHA256: "cc",
			Signature: "s0", HasSig: true, Notes: "v0.1.9 说明", Status: StatusPublished,
			PublishedAt: now.Add(-24 * time.Hour)},
	}
	order, groups := groupByVersion(recs)
	SortVersionsDesc(order)
	if len(order) != 2 || order[0] != "0.2.0" || order[1] != "0.1.9" {
		t.Fatalf("版本顺序错：%v", order)
	}
	base := "http://bbc.example.internal"
	v2 := buildDownloads(base, groups["0.2.0"])
	if len(v2) != 2 {
		t.Fatalf("v0.2.0 downloads 应 2 个：%d", len(v2))
	}
	// updater 文件 autoUpdate=true；dmg autoUpdate=false
	for _, d := range v2 {
		if d.File == "BaobaoChat.app.tar.gz" && !d.AutoUpdate {
			t.Fatal("updater 包应标 autoUpdate")
		}
		if d.File == "BaobaoChat_0.2.0_aarch64.dmg" && d.AutoUpdate {
			t.Fatal("dmg 不应标 autoUpdate")
		}
		if d.URL != base+"/update/releases/"+d.StorageKeyForVersion() {
			// 直接校验 URL 前缀与版本段
			if d.URL[:len(base)+len("/update/releases/v0.2.0/")] != base+"/update/releases/v0.2.0/" {
				t.Fatalf("URL 未指向 v0.2.0：%s", d.URL)
			}
		}
	}
}

// StorageKeyForVersion 测试辅助：从 Download 反推存储键（URL 中 /update/releases/ 之后部分）
func (d Download) StorageKeyForVersion() string {
	const p = "/update/releases/"
	if i := indexOf(d.URL, p); i >= 0 {
		return d.URL[i+len(p):]
	}
	return ""
}

func indexOf(s, sub string) int {
	for i := 0; i+len(sub) <= len(s); i++ {
		if s[i:i+len(sub)] == sub {
			return i
		}
	}
	return -1
}
func TestHandleReleaseDownload(t *testing.T) {
	m := &Module{opts: Options{ObjectPublicBase: "http://rustfs.internal:30900/"}}

	// 正常 302：/update/releases/<key> → <base>/bbc-releases/releases/<key>（尾斜杠已收敛）
	w := httptest.NewRecorder()
	m.HandleReleaseDownload(w, downloadReq("v0.1.3/darwin-aarch64/BaobaoChat.app.tar.gz"))
	if w.Code != http.StatusFound {
		t.Fatalf("302 expected, got %d", w.Code)
	}
	want := "http://rustfs.internal:30900/bbc-releases/releases/v0.1.3/darwin-aarch64/BaobaoChat.app.tar.gz"
	if loc := w.Header().Get("Location"); loc != want {
		t.Fatalf("Location=%q want %q", loc, want)
	}

	// 防御：穿越/空键 → 404
	for _, bad := range []string{"", "../secret", "a/../../x", `a\b`} {
		w = httptest.NewRecorder()
		m.HandleReleaseDownload(w, downloadReq(bad))
		if w.Code != http.StatusNotFound {
			t.Fatalf("key=%q: 404 expected, got %d", bad, w.Code)
		}
	}

	// 未配置 ObjectPublicBase → 404
	empty := &Module{}
	w = httptest.NewRecorder()
	empty.HandleReleaseDownload(w, downloadReq("v0.1.3/x.tar.gz"))
	if w.Code != http.StatusNotFound {
		t.Fatalf("unconfigured: 404 expected, got %d", w.Code)
	}
}

// downloadReq 下载请求（键经真实 URL 路径携带，handler 自路径截取）
func downloadReq(key string) *http.Request {
	return httptest.NewRequest(http.MethodGet, "/update/releases/"+key, nil)
}

// TestBaseURLPriority 对外基址解析优先级（2026-12-01 交付站回归：接入层 nginx 用
// $host 透传剥掉端口，请求推导出的直链落 80 端口被拒；配置 BBC_PUBLIC_BASE_URL
// 非空时必须压过请求推导）
func TestBaseURLPriority(t *testing.T) {
	// 配置优先：PublicBase 非空 → 无视请求 Host（即使其剥了端口）
	m := &Module{opts: Options{PublicBase: "http://172.16.102.60:30808"}}
	if got := m.baseURL("http", "172.16.102.60"); got != "http://172.16.102.60:30808" {
		t.Fatalf("配置优先失效：got %q", got)
	}
	// 尾斜杠收敛
	if got := m.baseURL("", ""); got != "http://172.16.102.60:30808" {
		t.Fatalf("尾斜杠未收敛：got %q", got)
	}
	// 未配置 → 请求推导（NodePort 直连形态 Host 自带端口）
	m2 := &Module{}
	if got := m2.baseURL("http", "172.16.105.109:30808"); got != "http://172.16.105.109:30808" {
		t.Fatalf("请求推导失效：got %q", got)
	}
	// scheme 缺失兜底 http
	if got := m2.baseURL("", "host.example"); got != "http://host.example" {
		t.Fatalf("scheme 兜底失效：got %q", got)
	}
	// 两者皆空 → 空串（清单 fileURL 退化为相对路径，原行为）
	if got := m2.baseURL("", ""); got != "" {
		t.Fatalf("双空应返回空串：got %q", got)
	}
}

// TestRegisterPublicRoutes 公开更新面在真实 ServeMux 上的注册与裁决（2026-11-30 事故回归：
// 通配 /update/releases/{key...} 与 /update/{target}/{arch}/latest.json 在
// /update/releases/<arch>/latest.json 上重叠且互不包含，注册期即 panic，0.1.12 服务端
// 启动即崩；此前测试全部直调 handler，从未经过 mux，go test 全绿掩盖了它）。
func TestRegisterPublicRoutes(t *testing.T) {
	m := &Module{opts: Options{ObjectPublicBase: "http://rustfs.internal:30900/"}}
	mux := http.NewServeMux()
	m.RegisterPublicRoutes(mux) // 与上线同一注册序列：模式冲突在此 panic

	// 裁决：各路径命中哪条模式（只取分发结果，不执行 handler）
	route := map[string]string{
		"/update/latest.json":                                          "GET /update/latest.json",
		"/update/release-info.json":                                    "GET /update/release-info.json",
		"/update/darwin/aarch64/latest.json":                           "GET /update/{target}/{arch}/latest.json",
		"/update/windows/x86_64/latest.json":                           "GET /update/{target}/{arch}/latest.json",
		"/update/releases/arch/latest.json":                            "GET /update/{target}/{arch}/latest.json", // 相交路径归清单模式
		"/update/releases/":                                            "GET /update/",
		"/update/releases/v0.1.3/darwin-aarch64/BaobaoChat.app.tar.gz": "GET /update/",
		"/update/other/x":                                              "GET /update/", // 子树其余路径进兜底（404）
	}
	for path, want := range route {
		if _, got := mux.Handler(httptest.NewRequest(http.MethodGet, path, nil)); got != want {
			t.Errorf("%s 命中 %q，期望 %q", path, got, want)
		}
	}

	serve := func(path string) *httptest.ResponseRecorder {
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, httptest.NewRequest(http.MethodGet, path, nil))
		return w
	}
	// 下载兜底经 mux 仍 302，键原样透传
	w := serve("/update/releases/v0.1.3/darwin-aarch64/BaobaoChat.app.tar.gz")
	if w.Code != http.StatusFound || w.Header().Get("Location") != "http://rustfs.internal:30900/bbc-releases/releases/v0.1.3/darwin-aarch64/BaobaoChat.app.tar.gz" {
		t.Fatalf("经 mux 下载兜底：code=%d location=%q", w.Code, w.Header().Get("Location"))
	}
	// 相交路径走清单 handler：未知平台 404，不会被当成下载键 302 到对象存储
	if w := serve("/update/releases/arch/latest.json"); w.Code != http.StatusNotFound {
		t.Fatalf("相交路径应 404，得 %d location=%q", w.Code, w.Header().Get("Location"))
	}
	// 空键/子树其余路径 → 404
	for _, p := range []string{"/update/releases/", "/update/other/x"} {
		if w := serve(p); w.Code != http.StatusNotFound {
			t.Fatalf("%s 应 404，得 %d", p, w.Code)
		}
	}
}

// TestVerifyMinisign 构造真 ed25519 密钥对走 tauri 签名全链：
// 公钥 42B("Ed"+keyID+pub)、签名 74B("ED"+keyID+sig)、消息=BLAKE2b-512(全文)、
// trusted comment 第二签名，与 minisign-verify 0.3 语义逐项对齐
func TestVerifyMinisign(t *testing.T) {
	pub, priv, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	keyID := []byte{0x15, 0x2e, 0xee, 0x26, 0x0d, 0x37, 0x5b, 0x21}

	// tauri pubkey：公钥文件全文（comment 行 + "Ed"+keyID+pub 的 base64 行）整体 base64
	pubBlob := append([]byte("Ed"), append(keyID, pub...)...)
	pubFile := "untrusted comment: minisign public key: TEST\n" + base64.StdEncoding.EncodeToString(pubBlob) + "\n"
	pubkeyB64 := base64.StdEncoding.EncodeToString([]byte(pubFile))

	data := []byte("fake package payload")
	// tauri .sig：签名文件全文（comment + 74B blob 行 + trusted comment 行 + global sig 行）整体 base64
	h := blake2b.Sum512(data)
	sig := ed25519.Sign(priv, h[:])
	trusted := "timestamp:1795752520\tfile:BaobaoChat.app.tar.gz\tversion:0.1.5"
	globalSig := ed25519.Sign(priv, append(append([]byte{}, sig...), trusted...))
	sigFile := "untrusted comment: signature from tauri secret key\n" +
		base64.StdEncoding.EncodeToString(append([]byte("ED"), append(keyID, sig...)...)) + "\n" +
		"trusted comment: " + trusted + "\n" +
		base64.StdEncoding.EncodeToString(globalSig) + "\n"
	sigText := base64.StdEncoding.EncodeToString([]byte(sigFile)) // 单行封装形态

	if err := VerifyMinisign(pubkeyB64, sigText, data); err != nil {
		t.Fatalf("合法 tauri 签名应通过: %v", err)
	}
	// 换包不换签名（最常见的真实事故）→ 必须拒
	if err := VerifyMinisign(pubkeyB64, sigText, []byte("tampered payload")); err == nil {
		t.Fatal("篡改数据应拒绝")
	}
	// 另一把钥签的（keyID 不一致）→ 必须拒
	_, priv2, _ := ed25519.GenerateKey(nil)
	h2 := blake2b.Sum512(data)
	sig2 := ed25519.Sign(priv2, h2[:])
	sigFile2 := "untrusted comment: x\n" +
		base64.StdEncoding.EncodeToString(append([]byte("ED"), append([]byte{1, 2, 3, 4, 5, 6, 7, 8}, sig2...)...)) + "\n"
	if err := VerifyMinisign(pubkeyB64, base64.StdEncoding.EncodeToString([]byte(sigFile2)), data); err == nil {
		t.Fatal("keyID 不一致应拒绝")
	}
	// 明文两行形态（非单行封装）也应可解析
	if err := VerifyMinisign(pubFile, sigFile, data); err != nil {
		t.Fatalf("明文形态应通过: %v", err)
	}
}

// TestVerifyMinisignRealProduct 用本机真产物回归（存在才跑；CI 无产物时跳过）。
// 登记验签范围=全部 updater 产物：macOS 出包即签的 tar.gz 与 Windows CI 出包回 mac 补签的
// exe 各验一份（两者同一把私钥、同一 minisign 格式，验签器平台无关）。
func TestVerifyMinisignRealProduct(t *testing.T) {
	root := "../../../" // 测试 cwd=internal/release → 仓库根
	conf, err := os.ReadFile(root + "client/src-tauri/tauri.conf.json")
	if err != nil {
		t.Skip("本机无 tauri.conf.json，跳过")
	}
	var confJSON struct {
		Plugins struct {
			Updater struct {
				Pubkey string `json:"pubkey"`
			} `json:"updater"`
		} `json:"plugins"`
	}
	if err := json.Unmarshal(conf, &confJSON); err != nil {
		t.Fatal(err)
	}
	ran := 0
	for _, rel := range []string{
		"out/release/v0.1.9/darwin-aarch64/BaobaoChat.app.tar.gz",
		"out/release/v0.1.9/windows-x86_64/BaobaoChat_0.1.9_x64-setup.exe",
	} {
		pkg, e1 := os.ReadFile(root + rel)
		sig, e2 := os.ReadFile(root + rel + ".sig")
		if e1 != nil || e2 != nil {
			continue // 该产物不在本机
		}
		ran++
		if err := VerifyMinisign(confJSON.Plugins.Updater.Pubkey, string(sig), pkg); err != nil {
			t.Errorf("真产物验签失败 %s: %v", rel, err)
		}
	}
	if ran == 0 {
		t.Skip("本机无真产物，跳过")
	}
}

type fakeFetcher struct {
	data  []byte
	calls int
}

func (f *fakeFetcher) GetReleaseObject(context.Context, string) (io.ReadCloser, error) {
	f.calls++
	return io.NopCloser(bytes.NewReader(f.data)), nil
}

// TestHandleRegisterVerifiesUpdaterArtifacts 登记验签的范围=全部 updater 产物。
// 0.1.7 页面加了 Windows/Linux 槽位，但闸门曾只认 tar.gz → exe/AppImage 换包不换签名也能
// 登记成草稿、发布后全体该平台客户端更新失败（2026-11-30 首个 Windows 包上传时发现）。
// 每种产物都用「与制品不符的签名」登记，断言走到拉取+验签并拒绝。
func TestHandleRegisterVerifiesUpdaterArtifacts(t *testing.T) {
	pub, priv, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	keyID := []byte{0x15, 0x2e, 0xee, 0x26, 0x0d, 0x37, 0x5b, 0x21}
	pubBlob := append([]byte("Ed"), append(keyID, pub...)...)
	pubkeyB64 := base64.StdEncoding.EncodeToString([]byte("untrusted comment: minisign public key: TEST\n" +
		base64.StdEncoding.EncodeToString(pubBlob) + "\n"))
	// 形合法、同一把钥，但签的是另一份内容（换包未换签名）
	h := blake2b.Sum512([]byte("package content at signing time"))
	sig := ed25519.Sign(priv, h[:])
	sigText := base64.StdEncoding.EncodeToString([]byte("untrusted comment: signature from tauri secret key\n" +
		base64.StdEncoding.EncodeToString(append([]byte("ED"), append(keyID, sig...)...)) + "\n"))

	stored := []byte("package content actually uploaded")
	for _, name := range []string{"BaobaoChat.app.tar.gz", "BaobaoChat_0.1.9_x64-setup.exe", "BaobaoChat_0.1.9_amd64.AppImage"} {
		fetcher := &fakeFetcher{data: stored}
		m := &Module{opts: Options{UpdaterPubkey: pubkeyB64}, fetcher: fetcher}
		body, _ := json.Marshal(map[string]any{
			"version": "0.1.9", "platform": "windows-x86_64", "filename": name,
			"size": len(stored), "storage_key": "v0.1.9/windows-x86_64/" + name, "signature": sigText,
		})
		w := httptest.NewRecorder()
		m.HandleRegister(w, httptest.NewRequest(http.MethodPost, "/api/v1/admin/client-releases", bytes.NewReader(body)))
		if fetcher.calls != 1 {
			t.Fatalf("%s: 应拉取制品验签，fetcher 调用 %d 次（响应 %s）", name, fetcher.calls, w.Body.String())
		}
		if !strings.Contains(w.Body.String(), "签名校验失败") {
			t.Fatalf("%s: 换包未换签名应拒绝，响应 %s", name, w.Body.String())
		}
	}
}

// TestExtractPkgVersion 构造内存 tar.gz 断言 Info.plist 版本提取
func TestExtractPkgVersion(t *testing.T) {
	var buf bytes.Buffer
	gzw := gzip.NewWriter(&buf)
	tw := tar.NewWriter(gzw)
	plist := `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
	<key>CFBundleShortVersionString</key><string>0.1.5</string>
</dict></plist>`
	for _, e := range []struct{ name, body string }{
		{"BaobaoChat.app/Contents/PkgInfo", "APPL????"},
		{"BaobaoChat.app/Contents/Info.plist", plist},
	} {
		if err := tw.WriteHeader(&tar.Header{Name: e.name, Size: int64(len(e.body)), Mode: 0o644}); err != nil {
			t.Fatal(err)
		}
		if _, err := tw.Write([]byte(e.body)); err != nil {
			t.Fatal(err)
		}
	}
	_ = tw.Close()
	_ = gzw.Close()

	ver, err := ExtractPkgVersion(bytes.NewReader(buf.Bytes()))
	if err != nil {
		t.Fatal(err)
	}
	if ver != "0.1.5" {
		t.Fatalf("版本提取=%q want 0.1.5", ver)
	}
	// 非 gzip 输入 → 空串（跳过校验，不报错）
	if ver, err := ExtractPkgVersion(strings.NewReader("plain text")); err != nil || ver != "" {
		t.Fatalf("非 gzip 应跳过: ver=%q err=%v", ver, err)
	}
}
