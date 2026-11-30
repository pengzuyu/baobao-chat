// Package ids 用户标识生成（2026-11-30 拍板：用户 id 切 UUIDv7 单标识）。
// v7 = 48bit 毫秒时间戳前缀 → 时间有序，DB uuid 列二进制序=时间序，
// 游标翻页 `id > $N ORDER BY id` 语义与旧自增一致；随机段取 crypto/rand。
package ids

import (
	"github.com/google/uuid"
)

// Nil uuid.Nil 的字符串形态：沿用旧「0=无归属」哨兵语义
// （workday_calendar.updated_by / resource_acl.granted_by DEFAULT、
// ai_provider owner 缺省——唯一索引 COALESCE 到本值）。
const Nil = "00000000-0000-0000-0000-000000000000"

// NewUserID 新用户标识（RFC 9562 v7，小写连字符规范形）。
// 应用侧生成、无锁无 max+1（旧 AllocID advisory-lock 链对 users 退役）。
func NewUserID() string {
	id, err := uuid.NewV7()
	if err != nil {
		// 唯一错误源是 crypto/rand，失败即进程级故障；静默回落 Nil 会撞唯一键，必须炸出来
		panic("ids: uuid v7 generate: " + err.Error())
	}
	return id.String()
}
