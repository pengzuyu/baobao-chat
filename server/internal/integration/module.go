// Package integration 跨系统通知平台模块装配（D54；D02 §3 module.go 模式）。
package integration

import (
	integrationapi "github.com/baobaochat/server/internal/integration/api"
	integrationrepo "github.com/baobaochat/server/internal/integration/repo"
	integrationservice "github.com/baobaochat/server/internal/integration/service"
)

// Module 模块外壳：对外只暴露 api
type Module struct {
	svc *integrationservice.Service
}

// NewModule 装配
func NewModule(opts integrationservice.Options, r integrationrepo.Repo) *Module {
	return &Module{svc: integrationservice.New(opts, r)}
}

// API 对外服务接口（REST 壳依赖）
func (m *Module) API() integrationapi.Service { return m.svc }
