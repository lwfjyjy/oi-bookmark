//! 插件集成测试：命令、视图消息与事件管线（原 `lib.rs` 的 `mod tests`，拆出以保持入口清爽）。

use super::*;
use crate::editor::GUTTER_ICON;
use crate::model::{CORRUPT_STORE_MESSAGE, Kind};
use crate::ui::GITIGNORE_HINT;
use openidea_plugin::language_features::{Document, LanguageFeatures};
use openidea_plugin::mock::MockHost;
use openidea_plugin::providers::Providers;
use openidea_plugin::views::{Body, ViewEvent, Views};

/// 装一个带 /proj 项目与 a.rs 编辑器、所需能力的模拟宿主。
fn mock() -> MockHost {
    let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    host.set_project_root(Some("/proj"));
    host.add_file("/proj/a.rs", "fn main() {}\n");
    host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
    host
}

/// 添加一个书签：填表单的两个字段后保存（直接改草稿，表单页交互的用例在 ui 相关测试）。
fn add(plugin: &mut BookmarkPlugin, host: &MockHost, name: &str, desc: &str) {
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    let draft = plugin.draft.as_mut().unwrap();
    draft.name = name.into();
    draft.desc = desc.into();
    plugin.save_draft(&host.invocation()).unwrap();
}

/// 渲染书签面板，取出注入 Body::Html 的状态 JSON（`window.__OI_STATE__ = {...}`）。
/// tree.html / form.html 的赋值后面还有整段脚本，所以只按 serde 的流式读取取第一个 JSON 值。
fn state_with(plugin: &mut BookmarkPlugin, ctx: &Invocation) -> serde_json::Value {
    let view = plugin.render("bookmarks", None, ctx).unwrap();
    let Body::Html(html) = view.body else {
        panic!("应渲染为自绘 HTML 页面");
    };
    let marker = "window.__OI_STATE__ = ";
    let rest = html
        .split_once(marker)
        .expect("HTML 里应有 window.__OI_STATE__ 赋值")
        .1;
    let rest = rest.split_once("</script>").map_or(rest, |(head, _)| head);
    let mut values = serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
    values
        .next()
        .expect("状态后应有 JSON")
        .expect("状态应是合法 JSON")
}

/// 同上，用 MockHost 便捷版的封装。
fn tree_state(plugin: &mut BookmarkPlugin, host: &MockHost) -> serde_json::Value {
    state_with(plugin, &host.invocation())
}

/// 自绘顶部工具栏按钮发来的 message 事件（action 是 6 个自绘按钮 id 之一）。
fn toolbar_event(action: &str) -> ViewEvent {
    ViewEvent::Message(serde_json::json!({"type": "toolbar", "action": action}).to_string())
}

/// 当前面板里第一个书签节点的 stale 标记。
fn first_bookmark_stale(plugin: &mut BookmarkPlugin, host: &MockHost) -> bool {
    tree_state(plugin, host)["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"].as_str().is_some_and(|k| k.starts_with("b:")))
        .and_then(|n| n["stale"].as_bool())
        .unwrap_or(false)
}

/// 当前面板里第一个书签节点的 key（`b:<id>`）。
fn first_bookmark_key(plugin: &mut BookmarkPlugin, host: &MockHost) -> String {
    tree_state(plugin, host)["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["key"].as_str())
        .find(|k| k.starts_with("b:"))
        .expect("应有书签")
        .to_string()
}

/// 当前面板里某个节点 key 的 expanded 值（找不到按 false）。
fn is_expanded(plugin: &mut BookmarkPlugin, ctx: &Invocation, key: &str) -> bool {
    state_with(plugin, ctx)["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"].as_str() == Some(key))
        .and_then(|n| n["expanded"].as_bool())
        .unwrap_or(false)
}

/// 在 `parent` 下放一个指向 a.rs 第 0 行的书签「子」（锚点匹配可定位），返回它的 id。
/// 造树类测试共用，避免每个用例重复拼 Node 字段。
fn add_leaf(store: &mut Store, parent: u64) -> u64 {
    let id = store.new_id();
    store.add_node(
        Some(parent),
        Node {
            id,
            name: "子".into(),
            kind: Kind::Bookmark,
            path: "/proj/a.rs".into(),
            line: 0,
            anchor: "fn main() {}".into(),
            ..Default::default()
        },
    );
    id
}

#[test]
fn create_bookmark_persists_and_renders() {
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "main 函数");

    // 已按项目写入 storage。
    assert!(host.storage().keys().any(|k| k == "oi-bookmark:/proj"));

    // 树里应是「一个分组 + 一个书签」。
    let state = tree_state(&mut plugin, &host);
    assert_eq!(state["nodes"].as_array().unwrap().len(), 2);
}

#[test]
fn only_scan_event_path_skips_unrelated_file() {
    // 事件限定扫描范围时，只判断「事件那个文件」的书签，其他文件不读盘、不标失效。
    let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    host.set_project_root(Some("/proj"));
    host.add_file("/proj/a.rs", "fn main() {}\n");
    host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    // 把 a.rs 内容改坏（锚点消失）；扫描范围先只限 b.rs → a.rs 的书签不判断。
    host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
    plugin.scan = ScanScope::Only(HashSet::from(["/proj/b.rs".to_string()]));
    assert!(
        !first_bookmark_stale(&mut plugin, &host),
        "不在扫描范围内的文件不应被判断失效"
    );

    // 全扫描：读盘判断 → 标失效。
    plugin.scan = ScanScope::All;
    assert!(
        first_bookmark_stale(&mut plugin, &host),
        "全扫描时应对该书签标失效"
    );
}

#[test]
fn marks_stale_bookmark_in_tree_when_anchor_missing() {
    // 打签后把文件内容整行改掉（模拟切到别的分支），树的该书签节点应标 stale。
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    // 文件变成完全不同的内容，锚点 "fn main() {}" 不再存在。
    host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
    assert!(first_bookmark_stale(&mut plugin, &host), "期望标为失效");
}

#[test]
fn marks_only_unmatched_anchor_stale_among_same_file_bookmarks() {
    // 复刻真实场景：同一个打开的文件里 3 个书签，方法A锚点匹配、方法B不匹配、return null;匹配。
    // 非全扫描（默认）下，方法B应标失效，方法A/return null; 不标。
    let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    host.set_project_root(Some("/proj"));
    // 文件内容就是当前 fn-a 分支：function a(){ / return null; / }
    host.add_file("/proj/index.js", "function a(){\n  return null;\n}\n");
    host.open_editor(
        "/proj/index.js",
        "javascript",
        "function a(){\n  return null;\n}\n",
        &[(0, 0, 0, 0)],
    );

    // 直接构造 3 个书签（模拟已存在 json 的状态）
    let mut store = Store::load("/proj");
    let gid = store.default_group_id();
    let mk = |id: u64, name: &str, anchor: &str, line: u32| Node {
        id,
        name: name.into(),
        kind: crate::model::Kind::Bookmark,
        desc: String::new(),
        path: "/proj/index.js".into(),
        line,
        anchor: anchor.into(),
        ..Default::default()
    };
    store.add_node(Some(gid), mk(2, "方法A", "function a(){", 0));
    store.add_node(Some(gid), mk(3, "方法B", "function b(){", 0));
    store.add_node(Some(gid), mk(6, "return null;", "return null;", 1));
    store.save("/proj").unwrap();

    let mut plugin = BookmarkPlugin {
        scan: ScanScope::Only(HashSet::from(["/proj/index.js".to_string()])),
        ..Default::default()
    };
    let state = state_with(&mut plugin, &host.invocation());
    let stale: Vec<(String, bool)> = state["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["key"].as_str().is_some_and(|k| k.starts_with("b:")))
        .map(|n| {
            (
                n["name"].as_str().unwrap_or_default().to_string(),
                n["stale"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    let b = stale.iter().find(|(l, _)| l.contains("方法B")).unwrap();
    assert!(b.1, "方法B 应标失效，实际 {b:?}");
    let a = stale.iter().find(|(l, _)| l.contains("方法A")).unwrap();
    assert!(!a.1, "方法A 不应标失效");
}

#[test]
fn marks_stale_bookmark_when_file_no_longer_exists() {
    // 书签指向的文件整个不存在（如切到没有该文件的分支）：也应标为失效。
    // 这里刻意不用 mock()（它会 add_file a.rs），改为临时建个没有该文件在磁盘的宿主：
    // 先打开 a.rs 建书签，再切到别的文件，使 a.rs 既非打开文件、也无磁盘内容 → 读不到。
    let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    host.set_project_root(Some("/proj"));
    host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    host.add_file("/proj/b.rs", "x\n");
    host.open_editor("/proj/b.rs", "rust", "x\n", &[(0, 0, 0, 0)]);
    // 文件不存在属于「全扫描」才判断的情形（进入面板/手动刷新），这里显式开启全扫描。
    plugin.scan = ScanScope::All;
    assert!(
        first_bookmark_stale(&mut plugin, &host),
        "文件不存在也应失效"
    );
}

#[test]
fn activate_subscribes_and_events_refresh_view() {
    // 有 events 权限时，activate 应订阅文档/保存/文件变化/分支切换等事件。
    let host = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "events",
    ]);
    host.set_project_root(Some("/proj"));
    let ctx = host.context("lwf.oi-bookmark");
    let mut plugin = BookmarkPlugin::default();
    plugin.activate(&ctx).unwrap();
    let subs = host.subscriptions();
    assert!(subs.contains(&EventKind::DocumentChanged));
    assert!(subs.contains(&EventKind::FileSaved));
    assert!(subs.contains(&EventKind::VcsChanged));
    assert!(subs.contains(&EventKind::SettingsChanged));

    // 收到事件后应请求刷新书签视图。
    plugin.handle_events(&[], &host.invocation());
    assert!(host.refreshed_views().iter().any(|v| v == VIEW_ID));
}

#[test]
fn activate_degrades_without_events_capability() {
    // 没有 events 权限时 activate 也不能崩，只是不订阅。
    let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    host.set_project_root(Some("/proj"));
    let mut plugin = BookmarkPlugin::default();
    assert!(plugin.activate(&host.context("lwf.oi-bookmark")).is_ok());
    assert!(host.subscriptions().is_empty());
}

#[test]
fn vcs_change_invalidates_cache_so_save_keeps_other_branch_bookmarks() {
    // 复现 PR #388 的 P1：分支 A 有书签 A，切到含书签 B 的分支 B 后新增保存 C，
    // 不能把旧树（A）写回覆盖掉 B。收到 vcs-changed 时必须让缓存失效。
    let host = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "events",
    ]);
    host.set_project_root(Some("/proj"));
    host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 0, 0, 0)]);

    // 分支 A：写入书签 A（同时建立内存缓存基线）。
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "书签A", "");
    assert_eq!(Store::load("/proj").count_bookmarks(), 1);

    // 模拟切到分支 B：git 把磁盘上的书签文件换成了只有「书签B」的内容。
    let branch_b = r#"{"next_id":1,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":0,"name":"书签B","kind":"bookmark","path":"/proj/a.rs","line":5,"anchor":"fn other() {}"}]}]}"#;
    host.add_file(".openidea/oi-bookmark.json", branch_b);

    // 若没有事件：缓存仍是分支 A 的旧树，新增保存会把 B 覆盖成 A+C（bug）。
    // 收到 vcs-changed 后应失效缓存 → 读到 B，新增 C 得 B+C。
    plugin.handle_events(
        &[openidea_plugin::Event::VcsChanged("/proj".into())],
        &host.invocation(),
    );
    add(&mut plugin, &host, "书签C", "");

    let names: Vec<String> = Store::load("/proj")
        .nodes()
        .iter()
        .flat_map(|g| g.children.iter().map(|c| c.name.clone()))
        .collect();
    assert!(names.contains(&"书签B".to_string()), "B 应保留：{names:?}");
    assert!(names.contains(&"书签C".to_string()), "C 应新增：{names:?}");
    assert!(
        !names.contains(&"书签A".to_string()),
        "A 属分支 A，不应残留：{names:?}"
    );
}

#[test]
fn refuses_to_save_when_file_changed_externally() {
    // 磁盘被外部改过（内容与缓存基线不同）时，保存必须拒绝覆盖并提示，而不是静默写回旧树。
    let host = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
    ]);
    host.set_project_root(Some("/proj"));
    host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 0, 0, 0)]);
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "书签A", "");

    // 外部（如切分支）把文件改成别的书签，但没收到事件、缓存仍为 A。
    let external = r#"{"next_id":1,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":0,"name":"外部","kind":"bookmark","path":"/proj/a.rs","line":0,"anchor":"fn main() {}"}]}]}"#;
    host.add_file(".openidea/oi-bookmark.json", external);

    // 再新增一个书签：应被拒绝（返回错误并提示），且磁盘仍是外部内容、没被旧树覆盖。
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    let draft = plugin.draft.as_mut().unwrap();
    draft.name = "书签C".into();
    assert!(plugin.save_draft(&host.invocation()).is_err());
    // 磁盘上不应出现旧树里的「书签A」被写回覆盖。
    let reloaded = Store::reload("/proj");
    let names: Vec<String> = reloaded
        .nodes()
        .iter()
        .flat_map(|g| g.children.iter().map(|c| c.name.clone()))
        .collect();
    assert!(
        names.contains(&"外部".to_string()),
        "应保留外部内容：{names:?}"
    );
    assert!(
        !names.contains(&"书签A".to_string()),
        "不应把旧树 A 写回：{names:?}"
    );
}

#[test]
fn stale_edit_draft_is_refused_after_branch_switch() {
    // 复现 PR #388 [P2]：分支 A 打开 id=2 书签的编辑表单 → 切到分支 B（id=2 是另一个书签）
    // → 保存原表单。必须作废表单并提示，绝不能把 A 的编辑静默写到 B 上。
    let host = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "events",
    ]);
    host.set_project_root(Some("/proj"));
    host.open_editor("/proj/a.rs", "rust", "fn a() {}\n", &[(0, 0, 0, 0)]);

    // 分支 A：一个 id=2 的书签，指向 a.rs。
    let branch_a = r#"{"next_id":2,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":2,"name":"书签A","kind":"bookmark","path":"/proj/a.rs","line":0,"anchor":"fn a() {}"}]}]}"#;
    host.add_file(".openidea/oi-bookmark.json", branch_a);
    let mut plugin = BookmarkPlugin::default();
    // 打开 id=2 的编辑表单（此时基线 = 分支 A 的原文）。
    plugin
        .edit_bookmark(&host.invocation(), Some("b:2"))
        .unwrap();
    let draft = plugin.draft.as_mut().unwrap();
    draft.name = "A的新名字".into();
    draft.desc = "A的新备注".into();

    // 切到分支 B：磁盘换成另一个 id=2 的书签，指向 b.rs，带原备注。
    let branch_b = r#"{"next_id":2,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":2,"name":"书签B","kind":"bookmark","path":"/proj/b.rs","line":0,"anchor":"fn b() {}","desc":"Critical notes on branch B"}]}]}"#;
    host.add_file(".openidea/oi-bookmark.json", branch_b);
    plugin.handle_events(
        &[openidea_plugin::Event::VcsChanged("/proj".into())],
        &host.invocation(),
    );

    // 保存原表单：应被拒绝（表单已失效），B 保持原样。
    assert!(
        plugin.save_draft(&host.invocation()).is_err(),
        "切分支后保存旧表单应被拒绝"
    );
    assert!(plugin.draft.is_none(), "失效表单应被作废");
    let b = Store::reload("/proj").find_bookmark(2).cloned().unwrap();
    assert_eq!(b.path, "/proj/b.rs", "B 仍应指向 b.rs");
    assert_eq!(b.name, "书签B", "B 的名字不应被 A 表单覆盖");
    assert_eq!(b.desc, "Critical notes on branch B", "B 的备注不应丢失");
}

#[test]
fn adding_on_relocated_line_opens_existing_draft() {
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "保留描述");
    host.open_editor(
        "/proj/a.rs",
        "rust",
        "// inserted\nfn main() {}\nfn main() {}\n",
        &[(1, 0, 1, 0)],
    );
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    let draft = plugin.draft.as_mut().unwrap();
    assert!(draft.id.is_some());
    assert_eq!(draft.line, 0);
    assert_eq!(draft.desc, "保留描述");
    draft.name = "  ".into();
    assert!(matches!(
        plugin.save_draft(&host.invocation()),
        Err(Error::Failed(_))
    ));
    assert!(plugin.draft.is_some());
    assert_eq!(Store::load("/proj").count_bookmarks(), 1);
}

#[test]
fn imports_bookmark_file_from_openidea_dir() {
    let host = mock();
    host.add_file(
        "/proj/.openidea/SuperBookmarkState.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="SuperBookmarkState">
    <option name="children">
      <list>
        <BookmarkPO>
          <option name="bookmark" value="true" />
          <option name="desc" value="x" />
          <option name="line" value="2" />
          <option name="name" value="导入的书签" />
          <option name="virtualFilePath" value="$PROJECT_DIR$/a.rs" />
        </BookmarkPO>
      </list>
    </option>
  </component>
</project>"#,
    );
    host.answer_next_prompt(Some(&["yes"])); // confirm 对话框
    let mut plugin = BookmarkPlugin::default();
    plugin.import_bookmarks(&host.invocation()).unwrap();

    host.answer_next_prompt(Some(&["yes"]));
    plugin.import_bookmarks(&host.invocation()).unwrap();
    assert_eq!(Store::load("/proj").count_bookmarks(), 1);
    assert!(
        host.notifications()
            .last()
            .unwrap()
            .body
            .contains("跳过重复 1 个")
    );

    let state = tree_state(&mut plugin, &host);
    assert!(
        state["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "导入的书签")
    );
}

#[test]
fn migrates_legacy_two_level_store() {
    let host = mock();
    // 旧版两级结构（groups -> items），模拟用户升级前的数据。
    let legacy = r#"{"next_id":3,"groups":[{"id":1,"name":"默认","items":[{"id":2,"name":"旧书签","path":"/proj/a.rs","line":0}]}]}"#;
    host::storage::set("bookmarkx:/proj", legacy).unwrap();
    let mut plugin = BookmarkPlugin::default();
    let state = tree_state(&mut plugin, &host);
    let nodes = state["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().any(|n| n["name"] == "旧书签"));
}

#[test]
fn gutter_actions_mark_bookmarked_lines() {
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    let doc = Document {
        path: "/proj/a.rs".into(),
        language: "rust".into(),
        version: 1,
        text: "fn main() {}\n".into(),
    };
    let actions = plugin.gutter_actions(&doc);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].line, 0);
    assert_eq!(actions[0].command, "bookmark-actions");
    // 行号槽用插件自带图标，避免与 IDE 内置橙黄书签混淆；且该图标链接可读，便于核对。
    assert_eq!(actions[0].icon.as_deref(), Some(GUTTER_ICON));
}

/// 行号槽图标路径必须与 plugin.toml 的 markerIcons 声明一致，否则 IDE 会静默回退到内置图标。
#[test]
fn gutter_icon_matches_manifest_marker_icon() {
    let manifest = include_str!("../plugin.toml");
    let icon = manifest
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("[[contributes.markerIcons]]"))
        .find_map(|l| l.trim().strip_prefix("icon = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("plugin.toml 应声明 markerIcons 的 icon");
    assert_eq!(icon, GUTTER_ICON);
}

#[test]
fn form_html_messages_save_fields_and_move_bookmark_to_selected_parent() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let parent = store.add_group("目标", None);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");
    let id = Store::load("/proj").bookmarks().next().unwrap().id;
    plugin
        .run_command("edit-bookmark", &ctx, Some(&id.to_string()))
        .unwrap();
    let state = state_with(&mut plugin, &ctx);
    assert_eq!(state["title"], "编辑书签");
    assert_eq!(
        state["selfKey"],
        format!("b:{id}"),
        "前端据此禁用自己作父节点"
    );
    let send = |plugin: &mut BookmarkPlugin, msg: serde_json::Value| {
        plugin
            .handle(VIEW_ID, ViewEvent::Message(msg.to_string()), &ctx)
            .unwrap()
    };
    // 输入变化只同步草稿（不刷新），点保存才落盘。
    let refreshes = host.refreshed_views().len();
    send(
        &mut plugin,
        serde_json::json!({
            "type": "form-state",
            "name": " 更新 ",
            "desc": " 描述 ",
            "parent": format!("g:{parent}")
        }),
    );
    let draft = plugin.draft.as_ref().unwrap();
    assert_eq!(
        draft.parent_key,
        Some(format!("g:{parent}")),
        "父节点 key 原样保存，不再经路径名往返"
    );
    assert_eq!(
        host.refreshed_views().len(),
        refreshes,
        "form-state 不应刷新视图"
    );
    send(
        &mut plugin,
        serde_json::json!({
            "type": "form-save",
            "name": " 更新 ",
            "desc": " 描述 ",
            "parent": format!("g:{parent}")
        }),
    );
    let store = Store::load("/proj");
    let bookmark = store.find_bookmark(id).unwrap();
    assert_eq!(
        (bookmark.name.as_str(), bookmark.desc.as_str()),
        ("更新", "描述")
    );
    assert_eq!(store.parent_of(id), Some(parent));
    assert!(matches!(
        plugin.render(VIEW_ID, None, &ctx).unwrap().body,
        Body::Html(_)
    ));
}

#[test]
fn gutter_and_decoration_agree_on_shifted_line_and_utf16_column() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    host.add_file("/proj/a.rs", "😀x\n");
    host.open_editor("/proj/a.rs", "rust", "😀x\n", &[(0, 0, 0, 0)]);
    add(&mut plugin, &host, "入口", "");
    let doc = Document {
        path: "/proj/a.rs".into(),
        language: "rust".into(),
        version: 2,
        text: "新行\r\n😀x\r\n😀x\r\n".into(),
    };
    let action = plugin.gutter_actions(&doc).remove(0);
    assert_eq!(action.line, 1);
    assert!(plugin.line_markers(&doc).is_empty());
    let decorations = host.decorations();
    let entry = decorations.values().next().unwrap();
    assert_eq!(entry.len(), 1);
    assert_eq!(
        (entry[0].range.start.line, entry[0].range.start.character),
        (1, 3)
    );

    host.answer_next_prompt(Some(&["yes"]));
    let key = format!("b:{}", action.argument.unwrap());
    plugin.run_command("delete-item", &ctx, Some(&key)).unwrap();
    plugin.line_markers(&doc);
    assert!(host.decorations().values().all(Vec::is_empty));
}

#[test]
fn expand_and_collapse_all_toggle_tree_state() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    // 建一个带子书签的分组，确保有可展开的分组。
    let group = store.add_group("组", None);
    add_leaf(&mut store, group);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();

    // 取出树里那个分组项的展开状态。
    let group_key = format!("g:{group}");
    let expanded_of = |p: &mut BookmarkPlugin| is_expanded(p, &ctx, &group_key);

    // 默认全部展开。
    assert!(expanded_of(&mut plugin));
    // 全部收起后，分组项变为收起。
    plugin
        .handle(VIEW_ID, ViewEvent::Button("collapse-all".into()), &ctx)
        .unwrap();
    assert!(!expanded_of(&mut plugin));
    // 全部收起后仍能单独展开某个分组（这是之前的 bug）。
    plugin
        .handle(VIEW_ID, ViewEvent::Expand(group_key.clone()), &ctx)
        .unwrap();
    assert!(expanded_of(&mut plugin));
    // 单独收起该分组。
    plugin
        .handle(VIEW_ID, ViewEvent::Collapse(group_key.clone()), &ctx)
        .unwrap();
    assert!(!expanded_of(&mut plugin));
    // 再全部展开。
    plugin
        .handle(VIEW_ID, ViewEvent::Button("expand-all".into()), &ctx)
        .unwrap();
    assert!(expanded_of(&mut plugin));
}

#[test]
fn default_expanded_false_starts_collapsed_and_toggles_still_work() {
    // 设置「默认展开」= false：带子节点的分组初始收起；
    // 展开箭头 / 全部展开 / 全部收起 在该默认值下仍然各自正确。
    let host = mock();
    host.set_setting("defaultExpanded", "false");
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    add_leaf(&mut store, group);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();

    let group_key = format!("g:{group}");
    let expanded_of = |p: &mut BookmarkPlugin| is_expanded(p, &ctx, &group_key);

    // 默认收起。
    assert!(!expanded_of(&mut plugin));
    // 点展开箭头 → 展开（显式覆盖）。
    plugin
        .handle(VIEW_ID, ViewEvent::Expand(group_key.clone()), &ctx)
        .unwrap();
    assert!(expanded_of(&mut plugin));
    // 全部收起 → 即使默认是收起，也写显式覆盖，仍是收起。
    plugin
        .handle(VIEW_ID, toolbar_event("collapse-all"), &ctx)
        .unwrap();
    assert!(!expanded_of(&mut plugin));
    // 全部展开 → 默认收起时必须写显式覆盖（不能只清空），分组才真的展开。
    plugin
        .handle(VIEW_ID, toolbar_event("expand-all"), &ctx)
        .unwrap();
    assert!(expanded_of(&mut plugin));
}

#[test]
fn settings_changed_resets_expanded_overrides() {
    // 收到 settings-changed 事件（设置页改了「默认展开」）：
    // 清掉显式展开覆盖并刷新视图，新默认对下一次渲染生效；且不当作结构变化（不标失效）。
    let host = mock();
    host.set_setting("defaultExpanded", "false");
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    add_leaf(&mut store, group);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();

    let group_key = format!("g:{group}");
    let expanded_of = |p: &mut BookmarkPlugin| is_expanded(p, &ctx, &group_key);

    // 先把分组显式展开（覆盖了默认收起）。
    plugin
        .handle(VIEW_ID, ViewEvent::Expand(group_key.clone()), &ctx)
        .unwrap();
    assert!(expanded_of(&mut plugin));

    // 设置变化事件到达：覆盖被清空，回到新默认（false → 收起），视图被刷新。
    plugin.handle_events(
        &[Event::Other {
            kind: "settings-changed".into(),
            data: r#"["defaultExpanded"]"#.into(),
        }],
        &ctx,
    );
    assert!(!expanded_of(&mut plugin), "设置变化后应回到新默认（收起）");
    assert!(host.refreshed_views().iter().any(|v| v == VIEW_ID));
}

#[test]
fn move_commands_reorder_and_persist() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    // 造两个根分组：默认 + 目标（确保有可交换的兄弟）。
    let target = store.add_group("目标", None);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    let g = format!("g:{target}");
    // 目标在默认分组之后，上移应成功并与默认分组交换。
    plugin.run_command("move-item-up", &ctx, Some(&g)).unwrap();
    assert_eq!(Store::load("/proj").nodes()[0].id, target);
    // 已在最前，再上移应返回错误提示。
    assert!(matches!(
        plugin.run_command("move-item-up", &ctx, Some(&g)),
        Err(Error::Failed(_))
    ));
    // 下移恢复原位。
    plugin
        .run_command("move-item-down", &ctx, Some(&g))
        .unwrap();
    assert_ne!(Store::load("/proj").nodes()[0].id, target);
}

#[test]
fn tree_state_matches_frontend_contract_shape() {
    let host = mock();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    let child = add_leaf(&mut store, group);
    let nested = store.add_group("孙组", Some(child));
    store.save("/proj").unwrap();

    let mut plugin = BookmarkPlugin {
        selected: Some(format!("b:{child}")),
        tree_scroll: 120,
        ..Default::default()
    };
    let state = tree_state(&mut plugin, &host);
    assert_eq!(state["selected"], format!("b:{child}"));
    assert_eq!(state["scrollTop"], 120);
    let nodes = state["nodes"].as_array().unwrap();
    // 前序（深度优先）摊平：默认分组 → 组 → 子 → 孙组；父节点一定在子节点前。
    let names: Vec<&str> = nodes.iter().map(|n| n["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["默认", "组", "子", "孙组"]);
    let default_node = nodes.iter().find(|n| n["name"] == "默认").unwrap();
    assert_eq!(default_node["hasChildren"], false);
    assert_eq!(default_node["expanded"], false, "无子节点给 false");
    assert_eq!(
        nodes.iter().find(|n| n["name"] == "组").unwrap(),
        &serde_json::json!({
            "key": format!("g:{group}"),
            "parent": null,
            "name": "组",
            "kind": "group",
            "depth": 0,
            "hasChildren": true,
            "expanded": true,
            "stale": false
        })
    );
    let child_node = nodes.iter().find(|n| n["name"] == "子").unwrap();
    assert_eq!(child_node["key"], format!("b:{child}"));
    assert_eq!(child_node["parent"], format!("g:{group}"));
    assert_eq!(child_node["kind"], "bookmark");
    assert_eq!(child_node["depth"], 1);
    assert_eq!(child_node["hasChildren"], true);
    assert_eq!(child_node["expanded"], true);
    assert_eq!(
        nodes.iter().find(|n| n["name"] == "孙组").unwrap()["key"],
        format!("g:{nested}")
    );

    // 祖先收起时仍把所有节点带上（由前端按祖先 expanded 决定隐藏），只是 expanded 变了。
    plugin.expanded.insert(format!("g:{group}"), false);
    let state = tree_state(&mut plugin, &host);
    let nodes = state["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 4, "祖先收起时也要把所有节点带上");
    assert_eq!(
        nodes.iter().find(|n| n["name"] == "组").unwrap()["expanded"],
        false
    );
}

#[test]
fn message_select_scroll_expand_collapse_do_not_refresh() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    let child = add_leaf(&mut store, group);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    let group_key = format!("g:{group}");
    let child_key = format!("b:{child}");
    let refreshes = host.refreshed_views().len();
    let send = |plugin: &mut BookmarkPlugin, msg: serde_json::Value| {
        plugin
            .handle(VIEW_ID, ViewEvent::Message(msg.to_string()), &ctx)
            .unwrap()
    };

    send(
        &mut plugin,
        serde_json::json!({"type": "select", "key": child_key}),
    );
    assert_eq!(plugin.selected.as_deref(), Some(child_key.as_str()));
    send(
        &mut plugin,
        serde_json::json!({"type": "scroll", "top": 120.5}),
    );
    assert_eq!(plugin.tree_scroll, 120);
    send(
        &mut plugin,
        serde_json::json!({"type": "scroll", "top": -8}),
    );
    assert_eq!(plugin.tree_scroll, 0, "负数按 0");
    send(
        &mut plugin,
        serde_json::json!({"type": "collapse", "key": group_key}),
    );
    assert!(!is_expanded(&mut plugin, &ctx, &group_key));
    send(
        &mut plugin,
        serde_json::json!({"type": "expand", "key": group_key}),
    );
    assert!(is_expanded(&mut plugin, &ctx, &group_key));

    // 解析失败 / 未知类型都不能报错（直接忽略）。
    plugin
        .handle(VIEW_ID, ViewEvent::Message("not json".into()), &ctx)
        .unwrap();
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(r#"{"type":"nope"}"#.into()),
            &ctx,
        )
        .unwrap();

    assert_eq!(
        host.refreshed_views().len(),
        refreshes,
        "select/scroll/expand/collapse 不应触发 refresh_view"
    );
}

#[test]
fn search_message_updates_tree_state_without_refresh() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    // 默认查询词是空串（camelCase 的 searchQuery）。
    assert_eq!(tree_state(&mut plugin, &host)["searchQuery"], "");
    let refreshes = host.refreshed_views().len();
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(r#"{"type":"search","query":"abc"}"#.into()),
            &ctx,
        )
        .unwrap();
    assert_eq!(plugin.tree_search, "abc");
    assert_eq!(tree_state(&mut plugin, &host)["searchQuery"], "abc");
    assert_eq!(
        host.refreshed_views().len(),
        refreshes,
        "search 不应触发 refresh_view"
    );
}

#[test]
fn search_query_with_angle_bracket_is_escaped_in_state_html() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");
    // 查询词里带 `</script>`：注入状态时必须把 `<` 转义成 \u003c，不能产生裸的闭合标签。
    plugin.tree_search = "</script><script>alert(1)</script>".into();

    let view = plugin.render(VIEW_ID, None, &ctx).unwrap();
    let Body::Html(html) = view.body else {
        panic!("应渲染为自绘 HTML 页面");
    };
    assert!(html.contains(r#""searchQuery":"\u003c/script>"#));
    assert_eq!(
        html.matches("</script>").count(),
        1,
        "只应有 tree.html 自己那个 </script>"
    );
    assert_eq!(
        state_with(&mut plugin, &ctx)["searchQuery"],
        "</script><script>alert(1)</script>"
    );
}

#[test]
fn tree_state_reports_gitignore_hint_and_normal_view_has_empty_toolbar() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    let view = plugin.render(VIEW_ID, None, &ctx).unwrap();
    assert!(view.toolbar.is_empty(), "正常树视图不再用原生工具栏");
    let state = state_with(&mut plugin, &ctx);
    assert_eq!(state["gitignoreHint"], GITIGNORE_HINT);
}

#[test]
fn empty_bookmark_tree_still_renders_html_with_empty_nodes() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();

    let view = plugin.render(VIEW_ID, None, &ctx).unwrap();
    assert!(
        matches!(view.body, Body::Html(_)),
        "空书签也应渲染自绘 HTML（占位文字由前端显示）"
    );
    assert!(view.toolbar.is_empty());
    let state = state_with(&mut plugin, &ctx);
    assert_eq!(state["nodes"], serde_json::json!([]), "空书签不传默认分组");
    assert_eq!(state["searchQuery"], "");
}

#[test]
fn empty_bookmark_tree_shows_new_group_after_toolbar_add_group() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    // 新库只有自动建的「默认」分组：不露出默认组，nodes 为空。
    assert_eq!(
        tree_state(&mut plugin, &host)["nodes"],
        serde_json::json!([])
    );

    // 空库通过工具栏 add-group 建出用户分组后要能看到树，否则刚建的分组立刻就不见了。
    host.answer_next_prompt(Some(&["新组"]));
    plugin
        .handle(VIEW_ID, toolbar_event("add-group"), &ctx)
        .unwrap();
    let state = tree_state(&mut plugin, &host);
    let nodes = state["nodes"].as_array().unwrap();
    assert!(!nodes.is_empty(), "新建分组后应该看到树");
    assert!(nodes.iter().any(|n| n["name"] == "新组"));
}

#[test]
fn toolbar_message_dispatches_the_same_actions_as_native_buttons() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    let send = |plugin: &mut BookmarkPlugin, action: &str| {
        plugin.handle(VIEW_ID, toolbar_event(action), &ctx).unwrap();
    };

    // gitignore-hint：与原按钮一致，弹出完整说明。
    send(&mut plugin, "gitignore-hint");
    assert_eq!(host.notifications().last().unwrap().body, GITIGNORE_HINT);

    // refresh：重读书签文件并刷新视图。
    let refreshes = host.refreshed_views().len();
    send(&mut plugin, "refresh");
    assert!(host.refreshed_views().len() > refreshes);

    // add-group：走 new_group（MockHost 的输入预设为「新组」）。
    host.answer_next_prompt(Some(&["新组"]));
    send(&mut plugin, "add-group");
    assert!(
        Store::load("/proj")
            .nodes()
            .iter()
            .any(|n| n.name == "新组"),
        "toolbar add-group 应新建分组"
    );

    // 未知 action 忽略，不报错。
    send(&mut plugin, "no-such-action");
}

#[test]
fn message_context_actions_dispatch_to_existing_commands() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");
    let key = first_bookmark_key(&mut plugin, &host);
    let bookmark_id = parse_key(&key).unwrap().1;
    let group_key = format!("g:{group}");
    let send = |plugin: &mut BookmarkPlugin, msg: serde_json::Value| {
        plugin
            .handle(VIEW_ID, ViewEvent::Message(msg.to_string()), &ctx)
            .unwrap()
    };

    // rename → rename-item（MockHost 的 input 预设成新名字）。
    host.answer_next_prompt(Some(&["新名字"]));
    send(
        &mut plugin,
        serde_json::json!({"type": "context", "key": key, "action": "rename"}),
    );
    assert_eq!(
        Store::load("/proj")
            .find_bookmark(bookmark_id)
            .unwrap()
            .name,
        "新名字"
    );

    // move-up → move-item-up：组在「默认」之后，上移后到最前。
    send(
        &mut plugin,
        serde_json::json!({"type": "context", "key": group_key, "action": "move-up"}),
    );
    assert_eq!(Store::load("/proj").nodes()[0].id, group);

    // jump → jump-to-bookmark。
    send(
        &mut plugin,
        serde_json::json!({"type": "context", "key": key, "action": "jump"}),
    );
    assert_eq!(host.opened_locations().last().unwrap().0, "/proj/a.rs");

    // add-group → new-group：input 预设新分组名，挂在 key 节点下面。
    host.answer_next_prompt(Some(&["新建分组"]));
    send(
        &mut plugin,
        serde_json::json!({"type": "context", "key": group_key, "action": "add-group"}),
    );
    assert!(
        Store::load("/proj")
            .find_node(group)
            .unwrap()
            .children
            .iter()
            .any(|n| n.name == "新建分组")
    );

    // edit → edit-bookmark：打开编辑表单。
    send(
        &mut plugin,
        serde_json::json!({"type": "context", "key": key, "action": "edit"}),
    );
    assert_eq!(plugin.draft.as_ref().and_then(|d| d.id), Some(bookmark_id));
    plugin.cancel_draft(&ctx);

    // 未知 action 忽略：不报错、不改树。
    let snapshot = serde_json::to_value(Store::load("/proj")).unwrap();
    send(
        &mut plugin,
        serde_json::json!({"type": "context", "key": key, "action": "no-such"}),
    );
    assert_eq!(
        serde_json::to_value(Store::load("/proj")).unwrap(),
        snapshot
    );
}

#[test]
fn message_move_reorders_siblings_and_reparents_across_groups() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let a = store.add_group("A", None);
    let b = store.add_group("B", None);
    let a1 = store.add_group("A1", Some(a));
    let a2 = store.add_group("A2", Some(a));
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    let send = |plugin: &mut BookmarkPlugin, msg: serde_json::Value| {
        plugin
            .handle(VIEW_ID, ViewEvent::Message(msg.to_string()), &ctx)
            .unwrap()
    };

    // 跨组带 index：把 A2 拖进 B 的第 0 位。
    send(
        &mut plugin,
        serde_json::json!({
            "type": "move",
            "key": format!("g:{a2}"),
            "parent": format!("g:{b}"),
            "index": 0
        }),
    );
    let store = Store::load("/proj");
    assert_eq!(store.parent_of(a2), Some(b));
    assert_eq!(store.find_node(b).unwrap().children[0].id, a2);
    assert_eq!(
        store
            .find_node(a)
            .unwrap()
            .children
            .iter()
            .map(|n| n.id)
            .collect::<Vec<_>>(),
        [a1]
    );

    // 同级排序：把 B 拖到根层第 0 位（parent=null）。
    send(
        &mut plugin,
        serde_json::json!({"type": "move", "key": format!("g:{b}"), "parent": null, "index": 0}),
    );
    assert_eq!(Store::load("/proj").nodes()[0].id, b);
    // 移动成功会 refresh_view（前端重载后从 scrollTop 恢复滚动）。
    assert!(host.refreshed_views().iter().any(|v| v == VIEW_ID));
}

#[test]
fn message_move_rejects_invalid_targets_with_error() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    let child = store.add_group("子组", Some(group));
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    let before = serde_json::to_value(Store::load("/proj")).unwrap();

    let moves = [
        // 拖进自己的后代
        serde_json::json!({"type": "move", "key": format!("g:{group}"), "parent": format!("g:{child}"), "index": 0}),
        // 拖进自己
        serde_json::json!({"type": "move", "key": format!("g:{group}"), "parent": format!("g:{group}"), "index": 0}),
        // 父节点不存在
        serde_json::json!({"type": "move", "key": format!("g:{group}"), "parent": "g:99999", "index": 0}),
        // key / parent 格式非法
        serde_json::json!({"type": "move", "key": "bad-key", "parent": null, "index": 0}),
        serde_json::json!({"type": "move", "key": format!("g:{group}"), "parent": "bad-key", "index": 0}),
    ];
    for msg in moves {
        let result = plugin.handle(VIEW_ID, ViewEvent::Message(msg.to_string()), &ctx);
        assert!(
            matches!(result, Err(Error::Failed(_))),
            "非法移动应返回用户可读错误"
        );
        assert_eq!(
            serde_json::to_value(Store::load("/proj")).unwrap(),
            before,
            "非法移动不应改变树"
        );
    }
}

#[test]
fn edit_bookmark_accepts_tree_key_and_plain_id() {
    // 回归：树右键「编辑书签」传的是 b:<id>（不是纯数字），此前按数字解析失败导致没反应。
    // 用两行文件、光标停在第 2 行、书签在第 1 行：让「按光标行兜底」也无法命中，
    // 从而只有靠 arg（b:<id> 或纯数字）定位才成功，能真正覆盖这个 bug。
    let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    host.set_project_root(Some("/proj"));
    host.add_file("/proj/a.rs", "fn main() {}\nfn other() {}\n");
    host.open_editor(
        "/proj/a.rs",
        "rust",
        "fn main() {}\nfn other() {}\n",
        &[(1, 0, 1, 0)],
    );
    let mut plugin = BookmarkPlugin::default();
    // 在第 1 行（line 0）加书签。
    host.open_editor(
        "/proj/a.rs",
        "rust",
        "fn main() {}\nfn other() {}\n",
        &[(0, 0, 0, 0)],
    );
    add(&mut plugin, &host, "入口", "");
    // 光标移回第 2 行，使 ctx.editor 的当前行（1）上没有书签。
    host.open_editor(
        "/proj/a.rs",
        "rust",
        "fn main() {}\nfn other() {}\n",
        &[(1, 0, 1, 0)],
    );

    // 从树里取书签 key（b:<id>）。
    let key = first_bookmark_key(&mut plugin, &host);

    // 用树 key 形式打开编辑表单：应进入编辑态且表单里是「入口」。
    plugin
        .edit_bookmark(&host.invocation(), Some(&key))
        .unwrap();
    let draft = plugin.draft.as_ref().expect("按树 key 应打开编辑表单");
    assert!(draft.id.is_some(), "按树 key 应定位到书签");
    assert_eq!(draft.name, "入口");
    plugin.cancel_draft(&host.invocation());

    // 纯数字形式（行号槽操作菜单的来源）也应能打开。
    let id = key.strip_prefix("b:").unwrap();
    plugin.edit_bookmark(&host.invocation(), Some(id)).unwrap();
    assert!(
        plugin.draft.as_ref().and_then(|d| d.id).is_some(),
        "按纯数字也应定位到书签"
    );
}

#[test]
fn jump_opens_bookmark_location() {
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    // 从树里取出书签 key（b:<id>）。
    let key = first_bookmark_key(&mut plugin, &host);
    plugin.jump(&host.invocation(), &key).unwrap();
    assert_eq!(
        host.opened_locations(),
        vec![("/proj/a.rs".to_string(), 0, 0)]
    );
}

#[test]
fn hides_and_refuses_jump_when_anchor_missing() {
    // 打了书签后，那行文字被改掉（模拟切分支）：锚点找不到 → 行号槽不显示、跳转报错。
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    // 重新打开该文件、内容换成完全不同的文字，锚点 "fn main() {}" 不再存在。
    host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
    let doc = Document {
        path: "/proj/a.rs".into(),
        language: "rust".into(),
        version: 2,
        text: "fn other() {}\n".into(),
    };

    // 行号槽不应再有该书的图标（锚点对不上就不显示）。
    assert!(plugin.gutter_actions(&doc).is_empty());

    // 跳转应报错而不是跳到第 0 行的无关代码。
    let key = first_bookmark_key(&mut plugin, &host);
    assert!(plugin.jump(&host.invocation(), &key).is_err());
}

#[test]
fn saves_bookmarks_to_project_openidea_file() {
    // 有 project.write 时，应写进项目内 .openidea/oi-bookmark.json，而不是旧插件 KV。
    let host = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
    ]);
    host.set_project_root(Some("/proj"));
    host.add_file("/proj/a.rs", "fn main() {}\n");
    host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");

    // 迁移成功：旧插件 KV 已清空，重新加载仍能从项目内文件读到书签。
    assert!(host.storage().is_empty());
    assert_eq!(Store::load("/proj").count_bookmarks(), 1);
}

/// 表单状态形状：标题、草稿值、全树候选节点（含分组和书签、层级与父子关系）。
#[test]
fn form_state_matches_frontend_contract_shape() {
    let host = mock();
    let mut store = Store::load("/proj");
    let group = store.add_group("组", None);
    let child = add_leaf(&mut store, group);
    store.add_group("孙组", Some(child));
    store.save("/proj").unwrap();

    // 编辑该书签：title/selfKey 指向它，parentKey 默认落到它所在的「组」。
    let mut plugin = BookmarkPlugin::default();
    plugin
        .edit_bookmark(&host.invocation(), Some(&format!("b:{child}")))
        .unwrap();
    let state = state_with(&mut plugin, &host.invocation());
    assert_eq!(state["title"], "编辑书签");
    assert_eq!(state["name"], "子");
    assert_eq!(state["parentKey"], format!("g:{group}"));
    assert_eq!(state["selfKey"], format!("b:{child}"));
    let nodes = state["nodes"].as_array().unwrap();
    // 前序摊平全树：默认分组 → 组 → 子 → 孙组，分组和书签都是候选。
    let names: Vec<&str> = nodes.iter().map(|n| n["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["默认", "组", "子", "孙组"]);
    assert_eq!(
        nodes.iter().find(|n| n["name"] == "组").unwrap(),
        &serde_json::json!({
            "key": format!("g:{group}"),
            "parent": null,
            "name": "组",
            "kind": "group",
            "depth": 0,
            "hasChildren": true
        })
    );
    let child_node = nodes.iter().find(|n| n["name"] == "子").unwrap();
    assert_eq!(child_node["key"], format!("b:{child}"));
    assert_eq!(child_node["parent"], format!("g:{group}"));
    assert_eq!(child_node["kind"], "bookmark");
    assert_eq!(child_node["depth"], 1);
    assert_eq!(child_node["hasChildren"], true, "书签也能当父节点");
    assert_eq!(
        nodes.iter().find(|n| n["name"] == "孙组").unwrap()["depth"],
        2
    );

    // 新增草稿：title 变新增、selfKey 为 null（没有要禁用的自己）。
    // 注意别落在已有书签的行上——同一行再添加会转成编辑表单（既有行为）。
    plugin.cancel_draft(&host.invocation());
    host.open_editor("/proj/b.rs", "rust", "fn b() {}\n", &[(0, 0, 0, 0)]);
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    let state = state_with(&mut plugin, &host.invocation());
    assert_eq!(state["title"], "新增书签");
    assert_eq!(state["selfKey"], serde_json::Value::Null);
}

#[test]
fn form_state_keeps_input_after_external_refresh() {
    // 外部事件（如切分支）触发重绘表单时，已输入的内容不能丢。
    let host = mock();
    let mut plugin = BookmarkPlugin::default();
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    let ctx = host.invocation();
    let send = |plugin: &mut BookmarkPlugin, msg: serde_json::Value| {
        plugin
            .handle(VIEW_ID, ViewEvent::Message(msg.to_string()), &ctx)
            .unwrap()
    };
    send(
        &mut plugin,
        serde_json::json!({"type": "form-state", "name": "草稿名", "desc": "备注", "parent": null}),
    );
    // 模拟外部触发重绘（同事件管线）：再渲染时应带上已输入的值。
    plugin.handle_events(&[], &ctx);
    let state = state_with(&mut plugin, &ctx);
    assert_eq!(state["name"], "草稿名");
    assert_eq!(state["desc"], "备注");
    assert_eq!(state["parentKey"], serde_json::Value::Null, "根目录是 null");
    // 没有草稿（表单已关）时消息忽略，不报错。
    plugin.cancel_draft(&ctx);
    send(
        &mut plugin,
        serde_json::json!({"type": "form-state", "name": "x", "desc": "", "parent": null}),
    );
    assert!(plugin.draft.is_none());
}

#[test]
fn form_save_creates_bookmark_under_chosen_parent() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let parent = store.add_group("目标", None);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    // 前端报来选中的父节点 key（级联选择结果），保存即生效。
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(
                serde_json::json!({
                    "type": "form-save",
                    "name": "新签",
                    "desc": "描述",
                    "parent": format!("g:{parent}")
                })
                .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    let store = Store::load("/proj");
    let mark = store.bookmarks().next().unwrap();
    assert_eq!(mark.name, "新签");
    assert_eq!(store.parent_of(mark.id), Some(parent));
    // 保存成功回到树视图。
    assert!(matches!(
        plugin.render(VIEW_ID, None, &ctx).unwrap().body,
        Body::Html(_)
    ));
}

#[test]
fn form_save_edit_moves_bookmark_to_new_parent() {
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let target = store.add_group("目标", None);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");
    let id = Store::load("/proj").bookmarks().next().unwrap().id;
    plugin
        .run_command("edit-bookmark", &ctx, Some(&id.to_string()))
        .unwrap();
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(
                serde_json::json!({
                    "type": "form-save",
                    "name": "改名",
                    "desc": "",
                    "parent": format!("g:{target}")
                })
                .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    let store = Store::load("/proj");
    assert_eq!(store.find_bookmark(id).unwrap().name, "改名");
    assert_eq!(store.parent_of(id), Some(target), "编辑时也应能改父节点");
}

#[test]
fn form_cancel_returns_to_tree_view() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    assert!(matches!(
        plugin.render(VIEW_ID, None, &ctx).unwrap().body,
        Body::Html(_)
    ));
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(r#"{"type":"form-cancel"}"#.into()),
            &ctx,
        )
        .unwrap();
    assert!(plugin.draft.is_none());
    // 取消后面板回到树 HTML（而非空 Message）。
    let view = plugin.render(VIEW_ID, None, &ctx).unwrap();
    assert!(matches!(view.body, Body::Html(_)));
}

#[test]
fn form_save_empty_name_keeps_draft_for_retry() {
    // 空名称保存：报错给 IDE 显示，草稿保留（不清空），方便改完直接重试。
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(
                serde_json::json!({"type": "form-save", "name": "  ", "desc": "", "parent": null})
                    .to_string(),
            ),
            &ctx,
        )
        .unwrap_err();
    let draft = plugin.draft.as_ref().expect("草稿应保留供重试");
    assert_eq!(draft.name, "  ");
    assert!(matches!(
        plugin.render(VIEW_ID, None, &ctx).unwrap().body,
        Body::Html(_)
    ));
}

#[test]
fn form_save_invalid_parent_key_falls_back_to_root() {
    // 前端报来找不到的 key：按简单一致的规则降级为根目录。
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    plugin.create_bookmark(&host.invocation(), None).unwrap();
    plugin
        .handle(
            VIEW_ID,
            ViewEvent::Message(
                serde_json::json!({
                    "type": "form-save",
                    "name": "落根",
                    "desc": "",
                    "parent": "g:99999"
                })
                .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    let store = Store::load("/proj");
    let mark = store.bookmarks().next().unwrap();
    assert_eq!(store.parent_of(mark.id), None, "无效 key 落根目录");
}

/// 读项目内书签文件原文，用来断言写失败时原文件没被改动。
fn read_store_file() -> String {
    host::project_of("/proj")
        .unwrap()
        .read_file(".openidea/oi-bookmark.json")
        .unwrap()
}

#[test]
fn corrupt_store_shows_error_and_is_never_overwritten() {
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "main 函数");
    let good = host.storage().get("oi-bookmark:/proj").unwrap().clone();
    let bad = "{ 这不是合法的书签 JSON";
    host.add_file(".openidea/oi-bookmark.json", bad);
    Store::reload("/proj");
    assert_eq!(Store::load_error("/proj"), Some(CORRUPT_STORE_MESSAGE));

    // 渲染应给出可理解的「已损坏」提示，而不是把损坏当空库显示「还没有书签」。
    let view = plugin.render(VIEW_ID, None, &ctx).unwrap();
    let Body::Message(message) = view.body else {
        panic!("损坏时应显示错误提示");
    };
    assert!(message.contains("已损坏"), "{message}");
    assert!(!message.contains("还没有书签"), "{message}");
    assert_eq!(view.toolbar.len(), 1, "损坏错误态保留「刷新」原生按钮");
    assert_eq!(view.toolbar[0].id, "refresh");
    assert_eq!(view.toolbar[0].label, "刷新");
    // 错误态上的「刷新」按钮真的可点：走 handle_view_action 的 refresh 不报错，损坏状态保持原样。
    plugin
        .handle(VIEW_ID, ViewEvent::Button("refresh".into()), &ctx)
        .unwrap();
    assert_eq!(Store::load_error("/proj"), Some(CORRUPT_STORE_MESSAGE));

    // 还能打开新增草稿，但保存必须报损坏：原文件一字不改，不发成功通知，草稿保留。
    plugin.create_bookmark(&ctx, None).unwrap();
    let before = host.notifications().len();
    let err = plugin.save_draft(&ctx).unwrap_err();
    assert!(err.to_string().contains("已损坏"), "{err}");
    assert_eq!(read_store_file(), bad);
    assert_eq!(host.notifications().len(), before, "保存失败不应通知成功");
    assert!(plugin.draft.is_some(), "保存失败应保留草稿");
    // 原 KV 数据也没被清掉，修好文件后还能接着用。
    assert_eq!(host.storage().get("oi-bookmark:/proj"), Some(&good));

    // 修好文件后恢复正常：可以重新加载出原来的书签。
    host.add_file(".openidea/oi-bookmark.json", &good);
    let store = Store::reload("/proj");
    assert_eq!(Store::load_error("/proj"), None);
    assert_eq!(store.count_bookmarks(), 1);
}

#[test]
fn store_save_refuses_to_overwrite_corrupted_file_without_reload() {
    // 没先 reload 也不能把损坏文件当空库覆盖：save 自己也要识别损坏并返回错误。
    let host = mock();
    let bad = "{ 这不是合法的书签 JSON";
    host.add_file(".openidea/oi-bookmark.json", bad);
    let mut store = Store::default();
    store.add_group("新组", None);
    let err = store.save("/proj").unwrap_err();
    assert!(err.to_string().contains("已损坏"), "{err}");
    assert_eq!(read_store_file(), bad);
    assert_eq!(
        Store::load_error("/proj"),
        None,
        "没 reload 就不该有损坏态缓存"
    );
}

#[test]
fn externally_corrupted_store_reports_damage_instead_of_external_change() {
    // 缓存里还是正常书签，磁盘被外部改坏：写前核对应报「已损坏」，不能误报「外部修改」。
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "main 函数");
    let bad = "{ 这不是合法的书签 JSON";
    host.add_file(".openidea/oi-bookmark.json", bad);

    plugin.create_bookmark(&ctx, None).unwrap();
    plugin.draft.as_mut().unwrap().name = "新书签".into();
    let err = plugin.save_draft(&ctx).unwrap_err();
    assert!(err.to_string().contains("已损坏"), "{err}");
    assert_eq!(read_store_file(), bad);
}

#[test]
fn same_name_groups_use_unique_parent_key() {
    // 两个同名分组：表单按 key 选第二个，保存必须落到第二个，不能被第一个同名分组顶替。
    let host = mock();
    let ctx = host.invocation();
    let mut store = Store::load("/proj");
    let first = store.add_group("同名", None);
    let second = store.add_group("同名", None);
    store.save("/proj").unwrap();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "入口", "");
    let id = Store::load("/proj").bookmarks().next().unwrap().id;

    plugin
        .edit_bookmark(&ctx, Some(&format!("b:{id}")))
        .unwrap();
    let send = |plugin: &mut BookmarkPlugin, kind: &str, parent: &str| {
        plugin
            .handle(
                VIEW_ID,
                ViewEvent::Message(
                    serde_json::json!({
                        "type": kind,
                        "name": "入口",
                        "desc": "",
                        "parent": parent
                    })
                    .to_string(),
                ),
                &ctx,
            )
            .unwrap();
    };
    send(&mut plugin, "form-state", &format!("g:{second}"));
    assert_eq!(
        plugin.draft.as_ref().unwrap().parent_key,
        Some(format!("g:{second}")),
        "草稿应原样保存唯一父节点 key"
    );
    let state = state_with(&mut plugin, &ctx);
    assert_eq!(
        state["parentKey"],
        format!("g:{second}"),
        "表单回显必须是第二个同名分组"
    );

    send(&mut plugin, "form-save", &format!("g:{second}"));
    let store = Store::load("/proj");
    assert_eq!(
        store.parent_of(id),
        Some(second),
        "应保存到第二个同名分组下"
    );
    assert_ne!(store.parent_of(id), Some(first));
}

#[test]
fn ensure_fresh_rejects_write_after_dialog_until_files_match_again() {
    // 模拟「弹窗开着时磁盘被外部改写」：弹窗后调用 ensure_fresh 必须拒绝并重新读盘。
    let host = mock();
    let ctx = host.invocation();
    let mut plugin = BookmarkPlugin::default();
    add(&mut plugin, &host, "书签A", "");
    plugin.ensure_fresh(&ctx, "/proj").unwrap();

    let external = r#"{"next_id":1,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":0,"name":"外部","kind":"bookmark","path":"/proj/a.rs","line":0,"anchor":"fn main() {}"}]}]}"#;
    host.add_file(".openidea/oi-bookmark.json", external);
    let err = plugin.ensure_fresh(&ctx, "/proj").unwrap_err();
    assert!(err.to_string().contains("已被外部修改"), "{err}");
    // 重新读盘后缓存跟上外部内容：下一次核对通过，不会反复要求重做。
    plugin.ensure_fresh(&ctx, "/proj").unwrap();
    assert_eq!(Store::load("/proj").count_bookmarks(), 1);
    assert_eq!(read_store_file(), external);
}

#[test]
fn missing_store_is_not_reported_as_corrupt() {
    let _host = mock();
    assert_eq!(Store::load_error("/proj"), None);
    let store = Store::load("/proj");
    assert_eq!(store.count_bookmarks(), 0);
    assert_eq!(Store::load_error("/proj"), None, "没文件不是损坏");
}
