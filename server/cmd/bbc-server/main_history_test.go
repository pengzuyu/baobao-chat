package main

import (
	"encoding/json"
	"strings"
	"testing"
)

// im_history 附件下载片（2026-12-01「agent 与用户点击同链路取文件」）：体解析/
// 票据闭包编排/降级占位的行为锁定
func TestImHistoryAttachNotes(t *testing.T) {
	okTicket := func(fid string) string {
		if fid == "404" {
			return "" // 签票失败（无权/已删）降级路径
		}
		return "/api/v1/files/dl?t=tok-" + fid
	}

	// 图片消息：字符串 file_id + 名字 → 单片带下载 URL
	notes := imHistoryAttachNotes("image", json.RawMessage(`{"file_id":"101","name":"截图.png"}`), okTicket)
	if len(notes) != 1 || !strings.Contains(notes[0], "[图片 截图.png 下载:/api/v1/files/dl?t=tok-101 120s内有效]") {
		t.Fatalf("image note = %v", notes)
	}

	// 数字 file_id（uuid7 改型前旧消息体形态）兼容
	notes = imHistoryAttachNotes("file", json.RawMessage(`{"file_id":202,"name":"报告.pdf","size":123}`), okTicket)
	if len(notes) != 1 || !strings.Contains(notes[0], "tok-202") || !strings.Contains(notes[0], "[文件 报告.pdf") {
		t.Fatalf("file(数字id) note = %v", notes)
	}

	// 签票失败降级：仅名字占位（仍保留「这里有文件」信息）
	notes = imHistoryAttachNotes("image", json.RawMessage(`{"file_id":"404","name":"没了.png"}`), okTicket)
	if len(notes) != 1 || notes[0] != "[图片 没了.png]" {
		t.Fatalf("降级 note = %v", notes)
	}

	// text 混排：仅 segs 的 img/file 段产片，顺序保持；text 段忽略
	notes = imHistoryAttachNotes("text", json.RawMessage(`{"text":"前文后文","segs":[{"t":"text","s":"前文"},{"t":"img","file_id":"301","name":"a.png"},{"t":"file","file_id":"302","name":"b.pdf"},{"t":"text","s":"后文"}]}`), okTicket)
	if len(notes) != 2 || !strings.Contains(notes[0], "tok-301") || !strings.Contains(notes[1], "tok-302") {
		t.Fatalf("text segs notes = %v", notes)
	}

	// sticker 等无附件类型与空体：无可提附件
	if got := imHistoryAttachNotes("sticker", json.RawMessage(`{}`), okTicket); len(got) != 0 {
		t.Fatalf("sticker notes = %v", got)
	}
	if got := imHistoryAttachNotes("text", json.RawMessage(`{"text":"纯文字"}`), okTicket); len(got) != 0 {
		t.Fatalf("纯文字 notes = %v", got)
	}

	// 名字与 file_id 皆缺省：不产空片
	if got := imHistoryAttachNotes("image", json.RawMessage(`{}`), okTicket); len(got) != 0 {
		t.Fatalf("空 image notes = %v", got)
	}
}

func TestFileIDStringOf(t *testing.T) {
	if got := fileIDStringOf("123"); got != "123" {
		t.Fatalf("string = %q", got)
	}
	if got := fileIDStringOf(float64(456)); got != "456" {
		t.Fatalf("float64 = %q", got)
	}
	if got := fileIDStringOf(json.Number("789")); got != "789" {
		t.Fatalf("json.Number = %q", got)
	}
	if got := fileIDStringOf(nil); got != "" {
		t.Fatalf("nil = %q", got)
	}
	if got := fileIDStringOf(float64(-1)); got != "" {
		t.Fatalf("负数 = %q", got)
	}
}
