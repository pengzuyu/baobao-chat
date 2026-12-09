// Package message 模块装配（D02 §3 module.go）
package message

import (
	"context"

	"github.com/baobaochat/server/internal/message/api"
	"github.com/baobaochat/server/internal/message/repo"
	"github.com/baobaochat/server/internal/message/service"
	"github.com/baobaochat/server/internal/platform/eventbus"
)

// Module message 模块外壳：对外只暴露 api
type Module struct {
	svc *messageservice.Service
}

// NewModule 装配（内存仓储；阶段二换 PG+Redis 时仅改此处）
func NewModule(r messagerepo.Repo, bus eventbus.Bus, opts messageservice.Options) *Module {
	return &Module{svc: messageservice.New(opts, r, bus)}
}

// API 对外服务接口（gateway 依赖）
func (m *Module) API() messageapi.MessageService { return m.svc }

// OwnedGroupConvs 用户名下仍为群主的群（2026-12-19 用户删除功能：main 经闭包供
// admin 域前置校验；不走 gateway API）
func (m *Module) OwnedGroupConvs(ctx context.Context, userID string) []messagerepo.Conversation {
	return m.svc.OwnedGroupConvs(ctx, userID)
}

// LeaveAllConvs 自动退全部群（用户删除编排；返回退出群数）
func (m *Module) LeaveAllConvs(ctx context.Context, userID string) (int, error) {
	return m.svc.LeaveAllConvs(ctx, userID)
}
