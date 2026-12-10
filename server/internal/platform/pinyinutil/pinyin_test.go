package pinyinutil

import "testing"

func TestPinyin(t *testing.T) {
	cases := map[string]string{
		"张三":     "zhangsan",
		"李四":     "lisi",
		"Jack张":  "jackzhang",
		"王-五.":   "wangwu",
		"O'Neil": "oneil",
		"···":    "",
	}
	for in, want := range cases {
		if got := Pinyin(in); got != want {
			t.Fatalf("Pinyin(%q)=%q want %q", in, got, want)
		}
	}
}

// TestPinyinSurnameOverride 姓氏读音表：首字多音姓氏用姓氏读法而非字典首读音；
// 非首字不覆盖（「乐乐」是名不是姓）；复姓整词优先
func TestPinyinSurnameOverride(t *testing.T) {
	cases := map[string]string{
		"曾毅":   "zengyi", // 字典首读音 ceng（曾经）→ 姓氏 zeng
		"单雄信":  "shanxiongxin",
		"解丽":   "xieli",
		"查良镛":  "zhaliangyong",
		"仇英":   "qiuying",
		"区广":   "ouguang",
		"朴信":   "piaoxin",
		"覃彪":   "qinbiao",
		"长孙无忌": "zhangsunwuji", // 复姓整词
		"尉迟恭":  "yuchigong",
	}
	for in, want := range cases {
		if got := Pinyin(in); got != want {
			t.Fatalf("Pinyin(%q)=%q want %q", in, got, want)
		}
	}
	// 姓氏表只在首字生效：李乐（乐非首字）→ lile；曾曾 次字走字典序 ceng；
	// 乐乐=姓乐（yue）名乐（le）→ yuele（首字命中姓氏表、次字不命中）
	if got := Pinyin("李乐"); got != "lile" {
		t.Fatalf("Pinyin(李乐)=%q want lile", got)
	}
	if got := Pinyin("曾曾"); got != "zengceng" {
		t.Fatalf("Pinyin(曾曾)=%q want zengceng（次字走字典序）", got)
	}
	if got := Pinyin("乐乐"); got != "yuele" {
		t.Fatalf("Pinyin(乐乐)=%q want yuele", got)
	}
}

func TestInitials(t *testing.T) {
	cases := map[string]string{
		"张三":     "zs",
		"Jack张":  "jz",
		"欧阳锋":    "oyf",
		"O'Neil": "on",
		"···":    "",
	}
	for in, want := range cases {
		if got := Initials(in); got != want {
			t.Fatalf("Initials(%q)=%q want %q", in, got, want)
		}
	}
}

// TestPinyinCandidates 候选结构：多音字列全读音、单音字一项、ASCII 归一、符号跳过；
// 复姓整体一个单元；姓氏表覆盖时 picked 指向姓氏读音且排首位
func TestPinyinCandidates(t *testing.T) {
	cands := PinyinCandidates("曾毅")
	if len(cands) != 2 {
		t.Fatalf("曾毅 应 2 个单元: %+v", cands)
	}
	if cands[0].Char != "曾" || cands[0].Picked != 0 || cands[0].Readings[0] != "zeng" {
		t.Fatalf("曾 候选应姓氏 zeng 排首位且默认选中: %+v", cands[0])
	}
	if !contains(cands[0].Readings, "ceng") {
		t.Fatalf("曾 候选应含字典读音 ceng: %+v", cands[0])
	}
	if cands[1].Char != "毅" || len(cands[1].Readings) != 1 || cands[1].Readings[0] != "yi" {
		t.Fatalf("毅 单音: %+v", cands[1])
	}

	// 非首字多音字：字典序、首项为默认
	cands = PinyinCandidates("李乐")
	if len(cands) != 2 || cands[1].Char != "乐" {
		t.Fatalf("李乐 候选: %+v", cands)
	}
	if cands[1].Readings[0] != "le" || cands[1].Picked != 0 {
		t.Fatalf("乐 非首字默认 le: %+v", cands[1])
	}
	if !contains(cands[1].Readings, "yue") {
		t.Fatalf("乐 候选应含 yue: %+v", cands[1])
	}

	// ASCII 归一 + 符号跳过
	cands = PinyinCandidates("Jack-张")
	if len(cands) != 5 {
		t.Fatalf("Jack-张 应 5 个单元（J a c k 张，- 跳过）: %+v", cands)
	}
	if cands[0].Char != "J" || cands[0].Readings[0] != "j" {
		t.Fatalf("J 应归一为 j: %+v", cands[0])
	}

	// 复姓整体一个单元
	cands = PinyinCandidates("长孙无忌")
	if len(cands) != 3 || cands[0].Char != "长孙" || cands[0].Readings[0] != "zhangsun" {
		t.Fatalf("长孙 应整体一个单元且默认 zhangsun: %+v", cands)
	}
}

// TestResolveReading 按所选拼回：默认项等价 Pinyin；选其它读音拼回对应串；越界回退默认
func TestResolveReading(t *testing.T) {
	if got := ResolveReading("曾毅", nil); got != "zengyi" {
		t.Fatalf("默认应 zengyi: %q", got)
	}
	if got := ResolveReading("曾毅", []int{1}); got != "cengyi" {
		t.Fatalf("选 ceng 应 cengyi: %q", got)
	}
	if got := ResolveReading("李乐", []int{0, 1}); got != "liyue" {
		t.Fatalf("乐选 yue 应 liyue: %q", got)
	}
	// 越界下标回退默认
	if got := ResolveReading("曾毅", []int{99, -1}); got != "zengyi" {
		t.Fatalf("越界应回退默认 zengyi: %q", got)
	}
	// 复姓整体选其它读音（长孙字典读音 changsun 等）——首项是姓氏表覆盖值
	cands := PinyinCandidates("长孙无忌")
	if len(cands[0].Readings) < 2 {
		t.Fatalf("长孙 应有 ≥2 候选: %+v", cands[0])
	}
	alt := ResolveReading("长孙无忌", []int{1})
	if alt == "zhangsunwuji" || !startsWith(alt, cands[0].Readings[1]) {
		t.Fatalf("长孙选第二项应非 zhangsun 且以该读音开头: %q", alt)
	}
}

func startsWith(s, p string) bool { return len(s) >= len(p) && s[:len(p)] == p }
