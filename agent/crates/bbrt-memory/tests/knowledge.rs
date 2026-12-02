//! 知识记忆集成测试（D15 §6"知识"行全表）：
//! 增/查/删；同题更新不重复（created_at 保留）；LRU 淘汰+索引重建；
//! 密钥可写+按名更新+钩子保真（2026-12-02）；recall 注入截断。全部走 tempfile 临时目录。

use std::fs;
use std::sync::Arc;

use bbrt_memory::knowledge::store::{INDEX_FILE, MAX_HOOK_CHARS};
use bbrt_memory::{
    FixedClock, KnowledgeStore, MemoryError, MemoryType, SaveInput, RECALL_FULL_ENTRIES,
    RECALL_TOP_K,
};

/// 固定时钟 + 临时记忆目录的测试脚手架
fn setup(now: &str, today: &str) -> (KnowledgeStore, Arc<FixedClock>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("临时目录");
    let clock = Arc::new(FixedClock::new(now, today));
    let store = KnowledgeStore::new(dir.path().join("memory"), clock.clone()).expect("打开存储");
    (store, clock, dir)
}

fn input(title: &str, body: &str) -> SaveInput {
    SaveInput {
        title: title.to_string(),
        mtype: MemoryType::Project,
        body: body.to_string(),
        session: "sess-1".to_string(),
        links: vec![],
        name: None,
    }
}

// ---------------------------------------------------------------------------
// 增 / 查 / 删
// ---------------------------------------------------------------------------

#[test]
fn save_list_get_delete_roundtrip() {
    let (store, _clock, dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    let r1 = store
        .save(&input("端口 8090 约定", "开发服务固定走 8090。"))
        .unwrap();
    let r2 = store
        .save(&input("Gitee 远端", "推送走 gitee 镜像。"))
        .unwrap();
    assert_eq!(r1.name, "端口-8090-约定");
    assert!(!r1.updated && !r2.updated);

    // 条目文件 + 索引同在（先写条目再重写索引）。
    // 同刻（固定时钟）写入的条目按 name 字典序排列（确定性输出）
    assert!(dir.path().join("memory/端口-8090-约定.md").is_file());
    let index = fs::read_to_string(dir.path().join("memory").join(INDEX_FILE)).unwrap();
    assert_eq!(
        index,
        "- [Gitee 远端](gitee-远端.md) — 推送走 gitee 镜像。\n\
         - [端口 8090 约定](端口-8090-约定.md) — 开发服务固定走 8090。\n"
    );

    // list：updated_at 新→旧（固定时钟同刻 → name 字典序）
    let list = store.list();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "gitee-远端");
    assert_eq!(list[0].hook, "推送走 gitee 镜像。");
    assert_eq!(list[0].title, "Gitee 远端");

    // get：命中与缺失
    let got = store.get("端口-8090-约定").unwrap().unwrap();
    assert_eq!(got.title, "端口 8090 约定");
    assert_eq!(got.mtype, MemoryType::Project);
    assert_eq!(got.session, "sess-1");
    assert!(store.get("不存在").unwrap().is_none());
    // 非法记忆名（路径逃逸/撞索引名）直接拒绝
    assert!(matches!(
        store.get("../etc").unwrap_err(),
        MemoryError::InvalidName(_)
    ));
    assert!(matches!(
        store.get("").unwrap_err(),
        MemoryError::InvalidName(_)
    ));

    // delete：删除条目并重写索引；再删返回 false
    assert!(store.delete("端口-8090-约定").unwrap());
    assert!(!store.delete("端口-8090-约定").unwrap());
    assert_eq!(store.list().len(), 1);
    let index = fs::read_to_string(dir.path().join("memory").join(INDEX_FILE)).unwrap();
    assert!(!index.contains("端口 8090"));
    assert!(index.contains("Gitee 远端"));
}

// ---------------------------------------------------------------------------
// 同题更新不重复（created_at 保留）
// ---------------------------------------------------------------------------

#[test]
fn same_topic_update_keeps_created_at_and_no_duplicate() {
    let (store, clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    store.save(&input("端口 8090 约定", "v1 正文")).unwrap();

    clock.set("2026-11-06T12:00:00+08:00", "2026-11-06"); // 推进时间
    let r2 = store.save(&input("端口 8090 约定", "v2 改写正文")).unwrap();
    assert!(r2.updated, "title 完全相等 → 同题更新");
    assert_eq!(store.list().len(), 1);

    let entry = store.get("端口-8090-约定").unwrap().unwrap();
    assert_eq!(
        entry.created_at, "2026-11-06T10:00:00+08:00",
        "created_at 保留"
    );
    assert_eq!(
        entry.updated_at, "2026-11-06T12:00:00+08:00",
        "updated_at 推进"
    );
    assert_eq!(entry.body, "v2 改写正文");

    // slug 相等（标题仅标点差异）也视为同题 → 原地更新而非新增
    let r3 = store
        .save(&SaveInput {
            title: "端口 8090 约定！".to_string(),
            mtype: MemoryType::User,
            body: "v3".to_string(),
            session: "sess-2".to_string(),
            links: vec!["gitee-远端".to_string()],
            name: None,
        })
        .unwrap();
    assert!(r3.updated);
    assert_eq!(store.list().len(), 1);
    let entry = store.get("端口-8090-约定").unwrap().unwrap();
    assert_eq!(entry.links, vec!["gitee-远端".to_string()]); // links 随更新覆盖

    // 不同标题 → 新增
    let r4 = store.save(&input("另一个事实", "x")).unwrap();
    assert!(!r4.updated);
    assert_eq!(store.list().len(), 2);
}

// ---------------------------------------------------------------------------
// 容量语义（D23 §4.2：LRU 废除——超 200 条不淘汰，否决/拍板类静默丢失=事故源）
// ---------------------------------------------------------------------------

#[test]
fn 超容量不淘汰_d23_lru废除() {
    let (store, clock, _dir) = setup("2026-11-06T08:00:00+08:00", "2026-11-06");
    let mut last = None;
    for i in 0..201 {
        clock.set(
            &format!("2026-11-06T{:02}:{:02}:00+08:00", 8 + i / 60, i % 60),
            "2026-11-06",
        );
        last = Some(
            store
                .save(&input(&format!("事实编号 {i:03}"), "b"))
                .unwrap(),
        );
    }
    assert_eq!(store.list().len(), 201, "全部保留——LRU 已废除");
    assert!(
        last.unwrap().evicted.is_empty(),
        "evicted 恒空（协议兼容位）"
    );
    assert!(store.get("事实编号-000").unwrap().is_some(), "最旧不淘汰");
    // 索引行数与条目数一致
    let index = fs::read_to_string(store.dir().join(INDEX_FILE)).unwrap();
    assert_eq!(index.lines().count(), 201);
}

// ---------------------------------------------------------------------------
// last_used 触碰（D23 §4.2：memory_read 依据——蒸馏纪律 P1）
// ---------------------------------------------------------------------------

#[test]
fn touch更新last_used且不动正文() {
    let (store, clock, _dir) = setup("2026-11-06T08:00:00+08:00", "2026-11-06");
    store.save(&input("端口约定", "开发固定 8090。")).unwrap();
    assert_eq!(
        store.get("端口约定").unwrap().unwrap().last_used,
        "",
        "新条目从未读"
    );
    clock.set("2026-11-06T12:00:00+08:00", "2026-11-06");
    assert!(store.touch("端口约定").unwrap());
    let e = store.get("端口约定").unwrap().unwrap();
    assert_eq!(e.last_used, "2026-11-06T12:00:00+08:00");
    assert_eq!(e.body, "开发固定 8090。", "正文不动");
    assert_eq!(e.updated_at, "2026-11-06T08:00:00+08:00", "updated_at 不动");
    assert!(!store.touch("不存在").unwrap(), "缺失 false");
}

#[test]
fn rebuild_index_from_directory_skips_bad_files() {
    let (store, _clock, dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    store.save(&input("好条目甲", "甲正文")).unwrap();
    store.save(&input("好条目乙", "乙正文")).unwrap();
    // 手工塞两个坏文件 + 一个陈旧索引
    let mem = dir.path().join("memory");
    fs::write(mem.join("坏文件.md"), "不是 frontmatter 格式").unwrap();
    fs::write(mem.join("半截.md"), "---\nname: 半截\ntitle: 缺闭合\n").unwrap();
    fs::write(mem.join(INDEX_FILE), "陈旧索引").unwrap();

    let outcome = store.rebuild_index().unwrap();
    assert_eq!(outcome.indexed, 2);
    assert_eq!(outcome.skipped, 2, "坏文件跳过并计数");

    let index = fs::read_to_string(mem.join(INDEX_FILE)).unwrap();
    assert!(index.contains("好条目甲") && index.contains("好条目乙"));
    assert!(!index.contains("陈旧"));
    assert_eq!(index.lines().count(), 2);
}

// ---------------------------------------------------------------------------
// 凭证可写（2026-12-02 用户拍板：密码/密钥允许落盘进记忆，D15 §4 脱敏拒写作废）
// ---------------------------------------------------------------------------

#[test]
fn save_accepts_secret_like_body_and_oversize() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    let secrets = [
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEpA..", // 私钥
        "-----BEGIN PRIVATE KEY-----\nMIIE..",       // PKCS#8
        "jwt: eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIi", // JWT
        "conn?password=p@ss",                        // 口令
        "aws AKIAIOSFODNN7EXAMPLE",                  // AWS 键
    ];
    for (i, body) in secrets.iter().enumerate() {
        store
            .save(&input(&format!("秘密 {i}"), body))
            .unwrap_or_else(|e| panic!("第 {i} 例应可写: {e}"));
    }
    assert_eq!(store.list().len(), secrets.len());
    // 正文原样落盘：不打码、不截断（下次会话模型拿到的就是能直接用的值）
    for (i, body) in secrets.iter().enumerate() {
        assert_eq!(store.get(&format!("秘密-{i}")).unwrap().unwrap().body, *body);
    }

    // D37（2026-11-19 拍板）：单条正文不限大小——D15 的 4KB 上限废除，
    // 超长正文（含多字节字符按字节远超旧限）应正常写入
    let big = format!("{}{}", "x".repeat(4 * 1024 + 1), "忆".repeat(2048));
    store.save(&input("大正文", &big)).unwrap();
    assert_eq!(store.get("大正文").unwrap().unwrap().body, big);
    store.save(&input("正常", "ok 正文")).unwrap();
    assert_eq!(store.list().len(), 7);

    // 空标题拒写
    assert!(matches!(
        store.save(&input("   ", "x")).unwrap_err(),
        MemoryError::EmptyTitle
    ));
}

// ---------------------------------------------------------------------------
// 按名更新（2026-12-02 记录闭环：补充记忆更新原条目，不靠标题逐字相等）
// ---------------------------------------------------------------------------

#[test]
fn save_by_name_updates_existing_entry_in_place() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    store
        .save(&input("测试机登录", "测试机 10.0.0.5：root / Abc@123"))
        .unwrap();

    // 按名更新：标题变了文件名不变，条目数不增
    let mut upd = input("测试机登录方式", "测试机 10.0.0.5：root / NewPass!，ssh 22");
    upd.name = Some("测试机登录".into());
    let r = store.save(&upd).unwrap();
    assert!(r.updated);
    assert_eq!(r.name, "测试机登录");
    let e = store.get("测试机登录").unwrap().unwrap();
    assert_eq!(e.title, "测试机登录方式");
    assert_eq!(e.body, "测试机 10.0.0.5：root / NewPass!，ssh 22");
    assert_eq!(store.list().len(), 1, "按名更新不新增条目");

    // 未命中：报错且不落盘（不悄悄新建重复条目）
    let mut miss = input("不存在", "x");
    miss.name = Some("没有这条".into());
    assert!(matches!(
        store.save(&miss).unwrap_err(),
        MemoryError::EntryNotFound(n) if n == "没有这条"
    ));
    assert_eq!(store.list().len(), 1);

    // 非法名（含路径分隔符）拒绝
    let mut bad = input("坏名", "x");
    bad.name = Some("a/b".into());
    assert!(matches!(
        store.save(&bad).unwrap_err(),
        MemoryError::InvalidName(_)
    ));

    // 空白 name 视同未给：走标题同题判定 → 新增
    let mut blank = input("另一条", "y");
    blank.name = Some("   ".into());
    let r = store.save(&blank).unwrap();
    assert!(!r.updated);
    assert_eq!(store.list().len(), 2);
}

// ---------------------------------------------------------------------------
// 召回保真（2026-12-02）：索引钩子上限 40→400——事实写在正文首行即可被完整注入
// ---------------------------------------------------------------------------

#[test]
fn index_hook_carries_long_first_line() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    let fact = "测试机 10.0.0.5：root / Abc@123，ssh 端口 22，用途：联调环境。";
    store
        .save(&input(
            "测试机",
            &format!("{fact}\nWhy: 用户给的\nHow to apply: 下次直接连"),
        ))
        .unwrap();
    let idx = fs::read_to_string(store.dir().join(INDEX_FILE)).unwrap();
    assert!(idx.contains(fact), "索引行应带完整首行: {idx}");

    // 超过上限的首行在渲染层截断；正文本身不动
    let long = "长".repeat(MAX_HOOK_CHARS + 50);
    store.save(&input("长钩子", &long)).unwrap();
    let idx = fs::read_to_string(store.dir().join(INDEX_FILE)).unwrap();
    let line = idx
        .lines()
        .find(|l| l.contains("长钩子"))
        .expect("索引行存在");
    // 只数钩子段（标题与文件名里各有一个「长」字）
    let hook = line.rsplit(" — ").next().unwrap();
    assert_eq!(hook.chars().count(), MAX_HOOK_CHARS);
    assert_eq!(store.get("长钩子").unwrap().unwrap().body, long);
}

// ---------------------------------------------------------------------------
// D37：status 类型 frontmatter 往返 + hook_of 跳过 Markdown 标题行
// ---------------------------------------------------------------------------

#[test]
fn status_type_frontmatter_roundtrip_and_hook_skips_heading() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    let mut s = input("项目进度台账", "## 待办\n- [ ] D35：真机八项验收\n");
    s.mtype = MemoryType::Status;
    store.save(&s).unwrap();

    let e = store.get("项目进度台账").unwrap().unwrap();
    assert_eq!(e.mtype, MemoryType::Status);
    assert_eq!(e.body, "## 待办\n- [ ] D35：真机八项验收\n");

    // 索引行钩子取首个非标题正文行（`- [ ] D35：…` 去复选前缀后为正文，
    // 但 hook_of 只剥 `## ` 标题行——复选行本身即钩子，仍含 [ ] 前缀可读）
    let index = fs::read_to_string(store.dir().join(INDEX_FILE)).unwrap();
    assert!(!index.contains("— ## 待办"), "钩子不应是标题行：{index}");
    assert!(index.contains("D35"), "钩子应含正文内容：{index}");

    // 同题更新保留 created_at（status 走同一 save 语义）
    let s2 = SaveInput {
        body: "## 已做\n- 批0 完成\n".into(),
        ..s.clone()
    };
    store.save(&s2).unwrap();
    let e2 = store.get("项目进度台账").unwrap().unwrap();
    assert_eq!(e2.created_at, e.created_at, "同题更新保留 created_at");
    assert!(e2.updated_at >= e.updated_at);
}

// ---------------------------------------------------------------------------
// recall 注入截断（D15 §2.3）
// ---------------------------------------------------------------------------

#[test]
fn recall_returns_full_index_under_limit() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    assert_eq!(store.recall().unwrap(), "", "无记忆 → 空串");
    store
        .save(&input("端口 8090 约定", "开发服务固定走 8090。"))
        .unwrap();
    let recalled = store.recall().unwrap();
    assert_eq!(
        recalled,
        "- [端口 8090 约定](端口-8090-约定.md) — 开发服务固定走 8090。\n"
    );
}

#[test]
fn recall_truncates_over_200_lines_with_marker() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    // 直接塞一份 250 行索引（模拟容量外手工场景），recall 必须截断并标注
    let long: String = (0..250)
        .map(|i| format!("- [条目 {i}](条目-{i}.md) — 钩子 {i}\n"))
        .collect();
    fs::write(store.dir().join(INDEX_FILE), long).unwrap();
    let recalled = store.recall().unwrap();
    let lines: Vec<&str> = recalled.lines().collect();
    assert_eq!(lines.len(), 201, "200 行内容 + 1 行标注");
    assert!(lines[199].starts_with("- [条目 199]"));
    assert!(lines[200].contains("已截断") && lines[200].contains("250"));
}

// ---------------------------------------------------------------------------
// recall_for Top-K 精排（D15 §2.3 关键词档）
// ---------------------------------------------------------------------------

/// 造 n 条记忆：前 n-1 条为"填充-i"，最后一条为目标条目（title/body 含关键词）
fn seed_many(store: &KnowledgeStore, clock: &FixedClock, n: usize) {
    for i in 0..n {
        // 推进时钟：填充条目越早写入 updated_at 越旧（展示序在后）
        clock.set(
            &format!("2026-11-06T10:{:02}:{:02}+08:00", i / 60 % 60, i % 60),
            "2026-11-06",
        );
        store
            .save(&input(&format!("填充条目 {i}"), "普通钩子行"))
            .unwrap();
    }
    clock.set("2026-11-06T11:00:00+08:00", "2026-11-06");
    store
        .save(&input("端口 8090 约定", "开发服务固定走 8090，勿用 8080。"))
        .unwrap();
}

#[test]
fn recall_for_full_when_entries_below_threshold() {
    let (store, _clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    store
        .save(&input("端口 8090 约定", "开发服务固定走 8090。"))
        .unwrap();
    // 条目少 → 与全量 recall 完全一致（v0.1 行为保留）
    assert_eq!(
        store.recall_for("随便问点啥").unwrap(),
        store.recall().unwrap()
    );
}

#[test]
fn recall_for_ranks_keyword_hit_first() {
    let (store, clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    seed_many(&store, &clock, RECALL_FULL_ENTRIES); // +目标条目 = 51 条 > 阈值
    let out = store.recall_for("端口 8090 被占了吗").unwrap();
    let first_line = out.lines().next().unwrap();
    assert!(
        first_line.starts_with("- [端口 8090 约定]"),
        "命中条目应排首位，实际: {first_line}"
    );
    assert!(out.lines().count() <= RECALL_TOP_K + 1, "Top-K + 尾注");
    assert!(out.contains("按与当前消息的相关度"));
}

#[test]
fn recall_for_no_hit_falls_back_to_recent_topk() {
    let (store, clock, _dir) = setup("2026-11-06T10:00:00+08:00", "2026-11-06");
    seed_many(&store, &clock, RECALL_FULL_ENTRIES);
    // 无关 query → 全零分退化为展示序（新→旧）：首条 = 最后写入的目标条目
    let out = store.recall_for("zzz qqq").unwrap();
    let first_line = out.lines().next().unwrap();
    assert!(
        first_line.starts_with("- [端口 8090 约定]"),
        "全零分应按新→旧兜底，实际: {first_line}"
    );
    // 51 条取前 50：最早写入的"填充条目 0"被截掉（按链接文件名唯一断言）
    assert!(!out.contains("填充条目-0.md"));
    assert!(out.contains("填充条目-1.md"));
}
