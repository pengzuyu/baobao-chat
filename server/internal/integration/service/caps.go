// 系统能力描述（2026-12-17 用户拍板：各系统的差异化由连接器自己消化，客户端只展示、
// 只操作固定契约）。本文件是「哪个系统能发什么」的唯一出处：
// 加系统 = 加一个连接器声明，客户端与数据库零改动。
package integrationservice

import (
	"context"
	"encoding/json"
	"sort"

	integrationapi "github.com/baobaochat/server/internal/integration/api"
	integrationrepo "github.com/baobaochat/server/internal/integration/repo"
)

// 内置连接器的能力声明（key=system）
var builtinCaps = map[string]integrationapi.SystemCaps{
	"gitlab": {
		System: "gitlab", Name: "GitLab", Icon: "gitlab", Kind: "builtin",
		Verify:        []string{integrationrepo.VerifyToken},
		NeedsInstance: true,
		// 全声明（2026-12-27 用户拍板）：GitLab 能给的事件一次列全，默认只开「需要我动手」的，
		// 其余（新建/更新/合入/关闭/成功）默认关但用户可自己打开。
		Types: catalogTypes(
			integrationapi.TypeReviewRequested, integrationapi.TypeAssigned, integrationapi.TypeMention,
			integrationapi.TypeCommented, integrationapi.TypeFailed, integrationapi.TypeMemberAdded,
			integrationapi.TypeApproved, integrationapi.TypeCreated, integrationapi.TypeUpdated,
			integrationapi.TypeConflicted, // MR 冲突（连接器从 merge_request hook 的冲突态字段派生）
			integrationapi.TypeSucceeded, integrationapi.TypeMerged, integrationapi.TypeClosed,
			// 订阅类：payload 里没有「该通知谁」，收件人=订阅这条连接的人
			integrationapi.TypePushed, integrationapi.TypeTagged, integrationapi.TypeReleased, integrationapi.TypeDeployed,
		),
		UpstreamLabel:       "GitLab 组/项目路径",
		UpstreamPlaceholder: "team-a（留空=整个实例）",
		ScopeKinds:          []integrationapi.ScopeKind{{Key: "project", Label: "项目", Placeholder: "team-a/backend", Match: "prefix"}},
		Notes: []string{
			"GitLab 侧：Group → Settings → Webhooks 填本源的 Webhook 地址与 Secret token，勾选 Merge request events / Comments / Pipeline events / Issues events",
			"要收「被加入项目/组」需在 GitLab 侧勾选 Member events（组级 hook）",
			"「有新提交/新标签/新发布/已部署」属于订阅类事件：payload 里没有指定的收件人，谁订阅了这条连接就发给谁（连接开放订阅后全公司都能自行订阅）",
			"目标地址是内网时，需 GitLab 实例管理员打开 Admin Area → Settings → Network → Allow requests to the local network from webhooks and integrations",
		},
	},
}

// catalogTypes 按目录顺序挑出给定类型（保持标签与默认口径单源）
func catalogTypes(want ...string) []integrationapi.TypeCap {
	set := map[string]bool{}
	for _, w := range want {
		set[w] = true
	}
	out := make([]integrationapi.TypeCap, 0, len(want))
	for _, c := range integrationapi.TypeCatalog {
		if set[c.Type] {
			out = append(out, c)
		}
	}
	return out
}

// SystemCaps 列出本租户可用的系统能力：内置连接器 + 已配置的通用源（通用源自带全目录可选）。
// 前端新建流程与偏好卡都只读这个接口——加系统不发版。
func (s *Service) SystemCaps(ctx context.Context, tenantID int64) ([]integrationapi.SystemCaps, error) {
	out := make([]integrationapi.SystemCaps, 0, len(builtinCaps)+2)
	seen := map[string]bool{}
	for _, c := range builtinCaps {
		out = append(out, c)
		seen[c.System] = true
	}
	srcs, err := s.repo.ListSources(ctx, tenantID)
	if err != nil {
		return nil, err
	}
	for _, src := range srcs {
		if seen[src.System] {
			continue
		}
		caps := genericCaps(src.System)
		caps.ScopeKinds = s.discoveredScopeKinds(ctx, tenantID, src.ID)
		out = append(out, caps)
		seen[src.System] = true
	}
	// 通用入口兜底：任何系统能按统一信封推，能力=全目录
	if !seen["_custom"] {
		out = append(out, genericCaps(""))
	}
	sort.Slice(out, func(i, j int) bool { return out[i].System < out[j].System })
	return out, nil
}

// genericCaps 通用信封系统的能力：类型全目录可选、scope 维度由收到的事件决定
func genericCaps(system string) integrationapi.SystemCaps {
	name := system
	if name == "" {
		name = "其他系统"
	} else {
		name = system
	}
	return integrationapi.SystemCaps{
		System: system, Name: name, Icon: "", Kind: "envelope",
		Verify:              []string{integrationrepo.VerifyToken, integrationrepo.VerifyHMAC},
		Types:               append([]integrationapi.TypeCap(nil), integrationapi.TypeCatalog...),
		UpstreamLabel:       "上游组织范围",
		UpstreamPlaceholder: "按你们系统的组织维度填（留空=不分）",
		ScopeKinds:          []integrationapi.ScopeKind{{Key: "scope", Label: "范围", Placeholder: "任意维度值（前缀匹配）", Match: "prefix"}},
		Notes: []string{
			"推送格式：POST 统一信封 JSON，带来源头 X-BBC-Source 与凭据头（token 模式 X-BBC-Token / hmac 模式 X-BBC-Signature）",
			"信封里 actors 决定谁收、type 用语义类型目录（见本页类型清单）、dedup_group 决定聚合成 ×N",
		},
	}
}

// discoveredScopeKinds 从最近事件里聚合 scope 维度（不依赖上游 API；新维度随首条事件出现）
func (s *Service) discoveredScopeKinds(ctx context.Context, tenantID, sourceID int64) []integrationapi.ScopeKind {
	rows, err := s.repo.ListEvents(ctx, tenantID, sourceID, 50)
	if err != nil {
		return nil
	}
	counts := map[string]int{}
	for _, e := range rows {
		if len(e.Scope) == 0 {
			continue
		}
		var m map[string]string
		if json.Unmarshal(e.Scope, &m) != nil {
			continue
		}
		for k := range m {
			counts[k]++
		}
	}
	if len(counts) == 0 {
		return nil
	}
	keys := make([]string, 0, len(counts))
	for k := range counts {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	out := make([]integrationapi.ScopeKind, 0, len(keys))
	for _, k := range keys {
		out = append(out, integrationapi.ScopeKind{Key: k, Label: k, Placeholder: k, Match: "prefix"})
	}
	return out
}
