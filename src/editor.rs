//! 编辑器定位与书签标记：装订区、行尾装饰和跳转共用同一套锚点规则。

use std::collections::HashMap;

use crate::model::{Node, Store};
use crate::{BookmarkPlugin, PLUGIN_NAME};
use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::providers::{LineMarker, Providers};
use openidea_plugin::{
    Decoration, Error, Invocation, NotificationLevel, Position, Range, TextEditor, host,
};

const DECOR_SET: &str = "oi-bookmark-lines";

/// 行号槽图标的包内路径：与 `plugin.toml` 中 `[[contributes.markerIcons]]` 声明的 `icon` 必须一致。
/// 用插件自带的青绿书签，而不是内置的橙黄 `bookmark`，避免与 IDE 自带书签及其他插件混淆。
pub(super) const GUTTER_ICON: &str = "icons/bookmark-gutter.svg";

/// 行尾书签前缀：沿用书签 emoji（🔖），行号槽已用青绿实心书签区分，行尾保持经典书签观感。
const BOOKMARK_GLYPH: &str = "🔖";

pub(super) fn cursor_line(editor: &TextEditor) -> u32 {
    editor
        .selections()
        .ok()
        .and_then(|s| s.first().map(|r| r.start.line))
        .unwrap_or(0)
}

fn store_for_file(path: &str) -> Option<Store> {
    Some(Store::load(&host::project_of(path)?.root().ok()?))
}

/// 取「当前文件」的路径与（若来自聚焦编辑器则有的）光标行：
/// 优先聚焦的编辑器，面板操作时 ctx.editor() 可能为空，退回活动标签页（此时无光标行）。
fn active_file(ctx: &Invocation) -> Option<(String, Option<u32>)> {
    if let Some(editor) = ctx.editor() {
        return Some((editor.path(), Some(cursor_line(&editor))));
    }
    let active = host::open_editors()
        .ok()?
        .into_iter()
        .find(|e| e.active)?;
    Some((active.path, None))
}

/// 返回书签锚点在文本中的行号：找到锚点就用锚点行，空锚点退回记录行号。
///
/// 非空锚点却找不到（例如切到别分支、或该行文字已被改掉）时返回 `None`——
/// 调用方据此「不显示、不跳转」，避免把书签错挂到同行号的无关代码上。
/// 重复行仍取首个锚点匹配。
pub(super) fn placed_line(text: &str, mark: &Node) -> Option<u32> {
    let anchor = mark.anchor.trim();
    if anchor.is_empty() {
        return Some(mark.line);
    }
    text.lines()
        .position(|line| line.trim() == anchor)
        .map(|line| line as u32)
}

/// 只索引书签需要的锚点，找到最后一个后即可停止扫描。
///
/// 与 `placed_line` 语义一致：空锚点保留记录行号；非空锚点找不到则丢弃该条，
/// 不让它显示在错误行上。
pub(super) fn placements<'a>(
    lines: impl Iterator<Item = &'a str>,
    marks: &'a [&'a Node],
) -> impl Iterator<Item = (&'a Node, u32)> {
    let mut anchors: HashMap<_, Option<u32>> = marks
        .iter()
        .map(|mark| mark.anchor.trim())
        .filter(|anchor| !anchor.is_empty())
        .map(|anchor| (anchor, None))
        .collect();
    let mut missing = anchors.len();
    if missing != 0 {
        for (index, line) in lines.enumerate() {
            if let Some(found @ None) = anchors.get_mut(line.trim()) {
                *found = Some(index as u32);
                missing -= 1;
                if missing == 0 {
                    break;
                }
            }
        }
    }
    marks.iter().filter_map(move |&mark| {
        let anchor = mark.anchor.trim();
        // 空锚点按记录行号显示；非空锚点必须匹配到才显示。
        let line = if anchor.is_empty() {
            Some(mark.line)
        } else {
            anchors.get(anchor).copied().flatten()
        };
        line.map(|line| (mark, line))
    })
}

impl BookmarkPlugin {
    /// 重开当前编辑器，让 IDE 重新查询装订区（gutter-actions）图标。
    ///
    /// 装订区图标是「拉取式」的：IDE 只在新建编辑器视图时才会重新问插件，普通保存
    /// 不会触发。所以这里关闭再打开当前文件来重建视图（只在文件无未保存改动时）。
    /// 依赖 `ide.commands` 权限；未授权时提示一次并降级（重开该文件后图标自然出现）。
    pub(super) fn refresh_editor_markers(&self, ctx: &Invocation) {
        // 取要刷新的文件：优先当前编辑器；面板操作时 ctx.editor() 可能为空，退回活动标签页。
        let Ok(open) = host::open_editors() else {
            return;
        };
        let Some((path, cursor)) = active_file(ctx) else {
            return;
        };
        // 光标只对聚焦编辑器有意义，退回活动标签页时按行 0 处理。
        let line = cursor.unwrap_or(0);
        // 只在目标文件干净时重开，避免触发保存对话框。
        if !open.iter().any(|e| e.path == path && !e.dirty) {
            return;
        }
        let range = Range::new(Position::new(line, 0), Position::new(line, 0));
        // 先把焦点还给目标页，再关闭/重开；execute_command 会等界面处理完。
        let _ = host::open_editor(&path, Some(range));
        if let Err(e) = host::execute_command("editor.closeTab", None) {
            // 首次因缺权失败时提示一次；开启「运行 IDE 命令」权限后即可自动刷新。
            if matches!(e, Error::Denied(_)) && !self.refresh_warned.replace(true) {
                host::notify(
                    NotificationLevel::Warning,
                    PLUGIN_NAME,
                    "装订区图标自动刷新需要「运行 IDE 命令」权限，请在 设置 › 插件 › oi-bookmark 中开启；不开也能用，重开该文件后图标会出现。",
                );
            }
            return;
        }
        let _ = host::open_editor(&path, Some(range));
    }

    /// 为当前编辑器所在文件设置行尾「🔖 名称」装饰（命令路径立即生效）。
    pub(super) fn apply_decorations(&self, ctx: &Invocation) {
        let Some(project) = ctx.project() else { return };
        // 从书签面板操作时焦点不在编辑器，ctx.editor() 可能为空，退回「当前活动标签页 + 磁盘文本」。
        let Some((path, _)) = active_file(ctx) else {
            return;
        };
        // 聚焦编辑器用其（含未保存的）文本；否则退回磁盘文本。
        let text = match ctx.editor().and_then(|e| e.document().ok().map(|d| d.text)) {
            Some(text) => text,
            None => match project.read_file(&path) {
                Ok(text) => text,
                Err(_) => return,
            },
        };
        self.decorate(&path, &text);
    }

    /// 只处理当前文件；没有书签时也要提交空装饰以清除旧标记。
    fn decorate(&self, path: &str, text: &str) {
        let Some(store) = store_for_file(path) else {
            return;
        };
        let marks = store.marks_for_path(path);
        let placed: Vec<_> = placements(text.lines(), &marks).collect();
        // 只记录实际有装饰的行，避免大文件为每一行分配索引。
        let mut columns: HashMap<_, Option<u32>> =
            placed.iter().map(|&(_, line)| (line, None)).collect();
        let mut missing = columns.len();
        if missing != 0 {
            for (line, text) in text.lines().enumerate() {
                if let Some(column) = columns.get_mut(&(line as u32)) {
                    *column = Some(text.encode_utf16().count() as u32);
                    missing -= 1;
                    if missing == 0 {
                        break;
                    }
                }
            }
        }
        let items: Vec<Decoration> = placed
            .into_iter()
            .filter_map(|(m, line)| {
                let at = Position::new(line, columns.get(&line).copied().flatten()?);
                Some(Decoration {
                    range: Range::new(at, at),
                    style: "muted".into(),
                    hover: Some(if m.desc.is_empty() {
                        m.name.clone()
                    } else {
                        format!("{}\n{}", m.name, m.desc)
                    }),
                    after: Some(format!("  {} {}", BOOKMARK_GLYPH, m.name)),
                })
            })
            .collect();
        let _ = host::set_decorations(path, DECOR_SET, &items);
    }
}

/// 行尾标记：line-markers provider 只负责顺带刷新装饰（返回空标记），不影响装订区 gutter-actions。
impl Providers for BookmarkPlugin {
    fn line_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        self.decorate(&doc.path, &doc.text);
        Vec::new()
    }
}

/// 行号槽按钮：已加书签的行显示书签图标，点击弹出「编辑 / 删除 / 跳转」操作菜单。
impl LanguageFeatures for BookmarkPlugin {
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        let Some(store) = store_for_file(&doc.path) else {
            return Vec::new();
        };
        let marks = store.marks_for_path(&doc.path);
        placements(doc.text.lines(), &marks)
            .map(|(m, line)| GutterAction {
                line,
                icon: Some(GUTTER_ICON.into()),
                tooltip: if m.desc.is_empty() {
                    format!("书签：{}\n点击打开操作菜单", m.name)
                } else {
                    format!("书签：{}\n{}\n点击打开操作菜单", m.name, m.desc)
                },
                command: "bookmark-actions".into(),
                argument: Some(m.id.to_string()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_placement_matches_single_lookup_and_keeps_order() {
        let text = "  重复\r\n另一个\r\n重复\n";
        let marks = [
            Node {
                anchor: " 重复 ".into(),
                line: 2,
                ..Node::default()
            },
            Node {
                anchor: "另一个".into(),
                line: 1,
                ..Node::default()
            },
            Node {
                anchor: "重复".into(),
                line: 4,
                ..Node::default()
            },
            Node {
                anchor: "不存在".into(),
                line: 8,
                ..Node::default()
            },
            Node {
                anchor: " ".into(),
                line: 9,
                ..Node::default()
            },
        ];
        let refs = marks.iter().collect::<Vec<_>>();
        let batch = placements(text.lines(), &refs)
            .map(|(_, line)| line)
            .collect::<Vec<_>>();
        // "不存在"（非空锚点找不到）会被丢弃；空锚点(" ")按记录行号 9 显示。
        assert_eq!(batch, [0, 1, 0, 9]);
    }
}
