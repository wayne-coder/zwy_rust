//! 注单原文的本地编辑保存。
//!
//! 详情面板里改过的原文按 `(sort, 会话, 发送者, local_id)` 存到
//! `<exe>\XZG_Data\edits.txt`；重新导入或重启后，同一行消息
//! 会优先显示保存过的文本。不会修改微信数据库。
//!
//! `sort` 可能重复（同一秒发送的多条消息、sort_seq 为 0 的旧库），所以
//! 还需要微信消息表里的自增 `local_id` 来唯一定位一行，否则改 A 会串到 B。
//!
//! 文本格式（制表符分隔，一行一条；内容里的特殊字符已转义）：
//!
//! ```text
//! wxv-edits	2
//! edit	<sort>	<local_id>	<chat>	<sender>	<text>
//! ```
//!
//! 旧版 `wxv-edits 1`（没有 local_id）仍能读取，按 local_id = 0 兜底匹配。

use std::collections::HashMap;
use std::path::PathBuf;

/// (sort, 会话 username, 发送者 username, 消息本地 id)
pub type EditKey = (i64, String, String, i64);

const MAGIC: &str = "wxv-edits\t2";
const MAGIC_V1: &str = "wxv-edits\t1";

/// 旧版保存文件没有 local_id：查表时先按精确 key，再按这个兜底。
pub fn legacy_key(key: &EditKey) -> EditKey {
    (key.0, key.1.clone(), key.2.clone(), 0)
}

fn store_path() -> PathBuf {
    crate::app_data::path("edits.txt")
}

pub fn load() -> HashMap<EditKey, String> {
    let Some(text) = crate::app_data::read_text(&store_path()) else {
        return HashMap::new();
    };
    parse(&text)
}

pub fn save(edits: &HashMap<EditKey, String>) {
    crate::app_data::save_text(&store_path(), &serialize(edits));
}

pub fn serialize(edits: &HashMap<EditKey, String>) -> String {
    let mut out = String::from(MAGIC);
    out.push('\n');
    let mut keys: Vec<&EditKey> = edits.keys().collect();
    keys.sort();
    for key in keys {
        let (sort, chat, sender, local_id) = key;
        out.push_str("edit\t");
        out.push_str(&sort.to_string());
        out.push('\t');
        out.push_str(&local_id.to_string());
        out.push('\t');
        out.push_str(&escape(chat));
        out.push('\t');
        out.push_str(&escape(sender));
        out.push('\t');
        out.push_str(&escape(&edits[key]));
        out.push('\n');
    }
    out
}

pub fn parse(text: &str) -> HashMap<EditKey, String> {
    if text.starts_with(MAGIC) {
        parse_v2(text)
    } else if text.starts_with(MAGIC_V1) {
        parse_v1(text)
    } else {
        HashMap::new()
    }
}

fn parse_v2(text: &str) -> HashMap<EditKey, String> {
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let mut parts = line.splitn(6, '\t');
        if parts.next() != Some("edit") {
            continue;
        }
        let Some(sort) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let Some(local_id) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let (Some(chat), Some(sender), Some(content)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        out.insert(
            (sort, unescape(chat), unescape(sender), local_id),
            unescape(content),
        );
    }
    out
}

/// 旧版格式：没有 local_id，读取后按 0 存，查找时用作兜底。
fn parse_v1(text: &str) -> HashMap<EditKey, String> {
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let mut parts = line.splitn(5, '\t');
        if parts.next() != Some("edit") {
            continue;
        }
        let Some(sort) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let (Some(chat), Some(sender), Some(content)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        out.insert(
            (sort, unescape(chat), unescape(sender), 0),
            unescape(content),
        );
    }
    out
}

pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_multiline_content() {
        let mut map = HashMap::new();
        map.insert(
            (123, "1@chatroom".to_string(), "wxid_a".to_string(), 7),
            "特码 1,2,3各10\n二中二 1,2,3 5".to_string(),
        );
        let loaded = parse(&serialize(&map));
        assert_eq!(loaded, map);
    }

    #[test]
    fn parse_v1_without_local_id() {
        let text = "wxv-edits\t1\nedit\t123\t1@chatroom\twxid_a\t特码 1各10\n";
        let expected = HashMap::from([(
            (123, "1@chatroom".to_string(), "wxid_a".to_string(), 0),
            "特码 1各10".to_string(),
        )]);
        assert_eq!(parse(text), expected);
    }

    #[test]
    fn parse_requires_magic() {
        assert!(parse("edit\t1\ta\tb\tc\n").is_empty());
    }

    #[test]
    fn malformed_lines_are_ignored() {
        let text = "wxv-edits\t1\nedit\tbad\ta\tb\tc\nedit\t1\ta\tb\n";
        assert!(parse(text).is_empty());
    }
}
