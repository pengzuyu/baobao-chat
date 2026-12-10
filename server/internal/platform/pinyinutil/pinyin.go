// Package pinyinutil 姓名拼音工具（2026-11-12 通讯录工号方案+登录页搜人共用）：
// go-pinyin 封装——中文逐字转全拼/首字母（Normal 风格小写），ASCII 字母数字归一保留，
// 其余字符跳过；多音字默认取首读音（姓氏读音表优先于字典序），注册/改名时用户可从
// 候选读音里选（PinyinCandidates 列出每个多音字的全部读音，ApplyReading 按所选拼回）。
package pinyinutil

import (
	"strings"

	"github.com/mozillazg/go-pinyin"
)

var args = pinyin.NewArgs()

// heteronymArgs 多音字模式：SinglePinyin 返回该字全部读音
var heteronymArgs = func() pinyin.Args {
	a := pinyin.NewArgs()
	a.Heteronym = true
	return a
}()

// surnameReading 姓氏读音覆盖：姓名首字（或复姓整词）命中时用姓氏读法替代字典首读音——
// go-pinyin 字典按常用词频排序，「曾」首读音是 ceng（曾经）而非姓氏 zeng。
// 只对首字/复姓生效：「乐」在「乐乐」里是名不是姓，仍走字典序。
var surnameReading = map[string]string{
	"曾": "zeng", "单": "shan", "解": "xie", "查": "zha", "仇": "qiu", "区": "ou",
	"朴": "piao", "乐": "yue", "覃": "qin", "种": "chong", "长孙": "zhangsun",
	"尉迟": "yuchi", "万俟": "moqi", "单于": "chanyu", "令狐": "linghu", "鲜于": "xianyu",
	"繁": "po", "员": "yun", "盖": "ge", "瞿": "qu", "召": "shao", "折": "she",
	"秘": "bi", "缪": "miao", "句": "gou", "洗": "xian", "华": "hua", "任": "ren",
	"纪": "ji", "石": "shi", "过": "guo", "訾": "zi", "郇": "huan", "乜": "nie",
	"眭": "sui", "能": "nai", "冼": "xian", "森": "sen",
}

// surnameOverride 姓名命中姓氏读音表时返回覆盖后的读音片段与消耗的字符数；
// 复姓（2 字）优先于单字匹配，未命中返回 ("", 0)
func surnameOverride(name string) (string, int) {
	runes := []rune(name)
	if len(runes) >= 2 {
		if py, ok := surnameReading[string(runes[:2])]; ok {
			return py, 2
		}
	}
	if len(runes) >= 1 {
		if py, ok := surnameReading[string(runes[:1])]; ok {
			return py, 1
		}
	}
	return "", 0
}

// Pinyin 姓名全拼基名：张三→zhangsan；曾毅→zengyi（姓氏表）；Jack张→jackzhang；
// O'Neil→oneil；纯符号→空串
func Pinyin(name string) string {
	var b strings.Builder
	runes := []rune(name)
	if py, n := surnameOverride(name); n > 0 {
		b.WriteString(py)
		runes = runes[n:]
	}
	for _, r := range runes {
		b.WriteString(charPinyin(r))
	}
	return b.String()
}

// charPinyin 单字默认读音片段：ASCII 字母数字归一保留，汉字取首读音，其余跳过
func charPinyin(r rune) string {
	switch {
	case r >= 'a' && r <= 'z', r >= '0' && r <= '9':
		return string(r)
	case r >= 'A' && r <= 'Z':
		return string(r + ('a' - 'A'))
	case r >= 0x80:
		if py := pinyin.SinglePinyin(r, args); len(py) > 0 {
			return py[0]
		}
	}
	return ""
}

// CharReading 姓名里一个字的读音候选：多音字列出全部读音供用户选，
// 单音字/ASCII 只有一项；picked 是默认项下标（姓氏表覆盖优先于字典序）
type CharReading struct {
	Char     string   `json:"char"`
	Readings []string `json:"readings"` // 去重后按字典序；非汉字 ASCII 字=归一后的字符本身
	Picked   int      `json:"picked"`   // 默认选中下标
}

// PinyinCandidates 列出姓名每个字的读音候选（空格/符号等无读音字符跳过）。
// 复姓整体作为一个候选单元（「长孙」→ zhangsun，不再拆成两字各自多音）。
func PinyinCandidates(name string) []CharReading {
	var out []CharReading
	runes := []rune(name)
	if py, n := surnameOverride(name); n > 0 {
		chars := string(runes[:n])
		all := []string{py}
		for _, r := range runes[:n] {
			for _, p := range pinyin.SinglePinyin(r, heteronymArgs) {
				if p != py && !contains(all, p) {
					all = append(all, p)
				}
			}
		}
		out = append(out, CharReading{Char: chars, Readings: all, Picked: 0})
		runes = runes[n:]
	}
	for _, r := range runes {
		crs := charReadings(r)
		if len(crs.Readings) == 0 {
			continue
		}
		out = append(out, crs)
	}
	return out
}

// charReadings 单字候选：汉字取全读音（字典序），首项为默认读音（与 charPinyin 一致）
func charReadings(r rune) CharReading {
	switch {
	case r >= 'a' && r <= 'z', r >= '0' && r <= '9':
		return CharReading{Char: string(r), Readings: []string{string(r)}, Picked: 0}
	case r >= 'A' && r <= 'Z':
		lower := string(r + ('a' - 'A'))
		return CharReading{Char: string(r), Readings: []string{lower}, Picked: 0}
	case r >= 0x80:
		all := pinyin.SinglePinyin(r, heteronymArgs)
		if len(all) == 0 {
			return CharReading{Char: string(r)}
		}
		def := charPinyin(r)
		picked := 0
		for i, p := range all {
			if p == def {
				picked = i
				break
			}
		}
		return CharReading{Char: string(r), Readings: all, Picked: picked}
	}
	return CharReading{Char: string(r)}
}

func contains(ss []string, s string) bool {
	for _, x := range ss {
		if x == s {
			return true
		}
	}
	return false
}

// ResolveReading 按用户所选读音拼回工号基名：choices 与 PinyinCandidates 返回的候选
// 单元一一对应（choices[i] 是第 i 个单元选中的读音下标）。越界/不匹配回退默认项。
func ResolveReading(name string, choices []int) string {
	var b strings.Builder
	for i, cr := range PinyinCandidates(name) {
		pick := cr.Picked
		if i < len(choices) && choices[i] >= 0 && choices[i] < len(cr.Readings) {
			pick = choices[i]
		}
		if pick < len(cr.Readings) {
			b.WriteString(cr.Readings[pick])
		}
	}
	return b.String()
}

// Initials 姓名拼音首字母：张三→zs；Jack张→jz（连续 ASCII 字母串取首字母，
// 每个汉字取拼音首字母；数字/符号跳过——登录页缩写检索用）
func Initials(name string) string {
	var b strings.Builder
	prevLetter := false
	for _, r := range name {
		switch {
		case r >= 'a' && r <= 'z', r >= 'A' && r <= 'Z':
			if !prevLetter { // 字母串首见才取——Jack→j 而非 jack
				lower := r | 0x20
				b.WriteRune(lower)
			}
			prevLetter = true
		case r >= 0x80:
			prevLetter = false
			if py := pinyin.SinglePinyin(r, args); len(py) > 0 && py[0] != "" {
				b.WriteByte(py[0][0])
			}
		default:
			prevLetter = false
		}
	}
	return b.String()
}
