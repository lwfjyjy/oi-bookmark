//! 解析 IDEA 版 Bookmark-X 的持久化文件 `SuperBookmarkState.xml`。
//!
//! 该文件由 IntelliJ 的 XML 序列化器生成：固定缩进、一行一个标签。这里用
//! 「按行扫描 + `BookmarkPO` 栈」的轻量解析，不引入额外 XML 依赖。
//! 分组可能是多层嵌套，导入到本插件时拍平成 `A / B` 这样的单层分组名。

use std::borrow::Cow;

/// 解析出的一条书签；`file` 仍是 `$PROJECT_DIR$/...` 形式，交给调用方转绝对路径。
pub(crate) struct ParsedMark {
    pub(crate) group: String,
    pub(crate) name: String,
    pub(crate) desc: String,
    pub(crate) line: u32,
    pub(crate) file: String,
}

#[derive(Default)]
struct Node<'xml> {
    // 同名字段以最后一次为准；节点只借用原始字段，输出时再解码。
    bookmark: &'xml str,
    name: &'xml str,
    desc: &'xml str,
    line: &'xml str,
    file: &'xml str,
    children: Vec<Node<'xml>>,
}

impl<'xml> Node<'xml> {
    fn set_option(&mut self, name: &str, value: &'xml str) {
        match name {
            "bookmark" => self.bookmark = value,
            "name" => self.name = value,
            "desc" => self.desc = value,
            "line" => self.line = value,
            "virtualFilePath" => self.file = value,
            _ => {}
        }
    }
}

/// 把 XML 文本解析成「分组名 + 书签」的扁平列表。
pub(crate) fn parse(xml: &str) -> Vec<ParsedMark> {
    // 栈底是伪根节点，每个 BookmarkPO 闭合时挂到父节点。
    let mut stack = vec![Node::default()];
    for line in xml.lines().map(str::trim) {
        match line {
            "<BookmarkPO>" => stack.push(Node::default()),
            "</BookmarkPO>" => {
                if let (Some(node), Some(parent)) = (stack.pop(), stack.last_mut()) {
                    parent.children.push(node);
                }
            }
            _ if line.starts_with("<option") => {
                // 只有同时包含 name 和 value 的 option 才是字段。
                if let (Some(node), Some(name), Some(value)) = (
                    stack.last_mut(),
                    attr(line, "name=\""),
                    attr(line, "value=\""),
                ) {
                    node.set_option(name, value);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(root) = stack.pop() {
        flatten(&root, &mut Vec::new(), &mut out);
    }
    out
}

/// 递归把树拍平：`bookmark=true` 是书签，其余是分组（可多层）。
fn flatten<'xml>(node: &Node<'xml>, path: &mut Vec<Cow<'xml, str>>, out: &mut Vec<ParsedMark>) {
    for child in &node.children {
        if unescape(child.bookmark) == "true" {
            out.push(ParsedMark {
                group: if path.is_empty() {
                    "未分组".to_owned()
                } else {
                    path.join(" / ")
                },
                name: unescape(child.name).into_owned(),
                desc: unescape(child.desc).into_owned(),
                line: unescape(child.line).parse().unwrap_or_default(),
                file: unescape(child.file).into_owned(),
            });
        } else {
            path.push(unescape(child.name));
            flatten(child, path, out);
            path.pop();
        }
    }
}

/// 按旧规则取属性：从第一个匹配的 `key="` 到下一个双引号。
fn attr<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let (_, value) = line.split_once(prefix)?;
    value.split_once('"').map(|(value, _)| value)
}

/// 还原 XML 实体（`&lt; &gt; &amp; &quot; &apos; &#9;` 等）。
fn unescape(text: &str) -> Cow<'_, str> {
    let Some(start) = text.find('&') else {
        return Cow::Borrowed(text);
    };
    // 实体名不能包含 &，每个分号只检查最近的 &，避免重复扫描同一段文本。
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    for part in text[start..].split_inclusive(';') {
        if let Some((prefix, ch)) = part
            .strip_suffix(';')
            .and_then(|body| body.rsplit_once('&'))
            .and_then(|(prefix, entity)| decode(entity).map(|ch| (prefix, ch)))
        {
            out.push_str(prefix);
            out.push(ch);
        } else {
            out.push_str(part);
        }
    }
    Cow::Owned(out)
}

/// 解码单个实体名（不含 `&` 和 `;`）。
fn decode(entity: &str) -> Option<char> {
    match entity {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let code = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"));
            match code {
                Some(hex) => u32::from_str_radix(hex, 16).ok().and_then(char::from_u32),
                None => entity
                    .strip_prefix('#')?
                    .parse()
                    .ok()
                    .and_then(char::from_u32),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
<project version="4">
  <component name="SuperBookmarkState">
    <option name="children">
      <list>
        <BookmarkPO>
          <option name="bookmark" value="true" />
          <option name="desc" value="public class A {" />
          <option name="line" value="11" />
          <option name="name" value="根书签" />
          <option name="virtualFilePath" value="$PROJECT_DIR$/a/A.java" />
        </BookmarkPO>
        <BookmarkPO>
          <option name="children">
            <list>
              <BookmarkPO>
                <option name="bookmark" value="true" />
                <option name="desc" value="public void run() &amp; stop() {" />
                <option name="line" value="3" />
                <option name="name" value="子书签" />
                <option name="virtualFilePath" value="$PROJECT_DIR$/b/B.java" />
              </BookmarkPO>
            </list>
          </option>
          <option name="name" value="分组一" />
        </BookmarkPO>
      </list>
    </option>
  </component>
</project>
"#;

    #[test]
    fn parses_nested_groups_and_entities() {
        let marks = parse(SAMPLE);
        assert_eq!(marks.len(), 2);

        // 顶层书签没有分组 → 归到「未分组」。
        assert_eq!(marks[0].group, "未分组");
        assert_eq!(marks[0].name, "根书签");
        assert_eq!(marks[0].line, 11);
        assert_eq!(marks[0].file, "$PROJECT_DIR$/a/A.java");

        // 分组下的书签归到该分组，且实体被还原。
        assert_eq!(marks[1].group, "分组一");
        assert_eq!(marks[1].name, "子书签");
        assert_eq!(marks[1].desc, "public void run() & stop() {");
    }

    #[test]
    fn preserves_nested_order_and_field_defaults() {
        // 分组名可在其子书签之后出现，重复字段仍取最后一个值。
        let marks = parse(
            r#"
<BookmarkPO>
  <BookmarkPO>
    <BookmarkPO>
      <option name="bookmark" value="tr&#117;e" />
      <option name="name" value="旧名" />
      <option value="新名" name="name" />
      <option name="line" value="&#x32;" />
    </BookmarkPO>
    <option name="name" value="子分组" />
  </BookmarkPO>
  <BookmarkPO>
    <option name="bookmark" value="true" />
    <option name="name" value="同级书签" />
    <option name="line" value="-1" />
  </BookmarkPO>
  <option name="name" value="父&amp;组" />
</BookmarkPO>
"#,
        );
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].group, "父&组 / 子分组");
        assert_eq!(marks[0].name, "新名");
        assert_eq!(marks[0].line, 2);
        assert_eq!(marks[0].desc, "");
        assert_eq!(marks[0].file, "");
        assert_eq!(marks[1].group, "父&组");
        assert_eq!(marks[1].name, "同级书签");
        assert_eq!(marks[1].line, 0);
    }

    #[test]
    fn decodes_entities_once_and_preserves_invalid_text() {
        // 保留未知、不完整和无效实体；后续合法实体仍正常解码。
        assert_eq!(
            unescape(
                "中文&lt;&gt;&quot;&apos;&#9;&#X1F600; &amp;lt; &bad;&##;&bogus&#x41; &#xD800; &"
            ),
            "中文<>\"'\t😀 &lt; &bad;&##;&bogusA &#xD800; &"
        );
    }
}
