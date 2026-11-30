//! 注单时间的本地编辑保存。
//!
//! 详情面板里改过的时间按 `(sort, 会话, 发送者, local_id)` 存到
//! `<exe>\XZG_Data\times.txt`；重新导入或重启后，同一行消息
//! 会优先显示保存过的时间。不会修改微信数据库。
//!
//! 文本格式（制表符分隔，一行一条；内容里的特殊字符已转义）：
//!
//! ```text
//! wxv-times	2
//! time	<sort>	<local_id>	<chat>	<sender>	<time>
//! ```
//!
//! 旧版 `wxv-times 1`（没有 local_id）仍能读取，按 local_id = 0 兜底匹配。

use std::collections::HashMap;
use std::path::PathBuf;

use crate::edits::EditKey;

const MAGIC: &str = "wxv-times\t2";
const MAGIC_V1: &str = "wxv-times\t1";

fn store_path() -> PathBuf {
    crate::app_data::path("times.txt")
}

pub fn load() -> HashMap<EditKey, String> {
    let Some(text) = crate::app_data::read_text(&store_path()) else {
        return HashMap::new();
    };
    parse(&text)
}

pub fn save(times: &HashMap<EditKey, String>) {
    crate::app_data::save_text(&store_path(), &serialize(times));
}

pub fn serialize(times: &HashMap<EditKey, String>) -> String {
    let mut out = String::from(MAGIC);
    out.push('\n');
    let mut keys: Vec<&EditKey> = times.keys().collect();
    keys.sort();
    for key in keys {
        let (sort, chat, sender, local_id) = key;
        out.push_str("time\t");
        out.push_str(&sort.to_string());
        out.push('\t');
        out.push_str(&local_id.to_string());
        out.push('\t');
        out.push_str(&escape(chat));
        out.push('\t');
        out.push_str(&escape(sender));
        out.push('\t');
        out.push_str(&escape(&times[key]));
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
        if parts.next() != Some("time") {
            continue;
        }
        let Some(sort) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let Some(local_id) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let (Some(chat), Some(sender), Some(time)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        out.insert(
            (sort, unescape(chat), unescape(sender), local_id),
            unescape(time),
        );
    }
    out
}

/// 旧版格式：没有 local_id，读取后按 0 存，查找时用作兜底。
fn parse_v1(text: &str) -> HashMap<EditKey, String> {
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let mut parts = line.splitn(5, '\t');
        if parts.next() != Some("time") {
            continue;
        }
        let Some(sort) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let (Some(chat), Some(sender), Some(time)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        out.insert((sort, unescape(chat), unescape(sender), 0), unescape(time));
    }
    out
}

fn escape(s: &str) -> String {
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

fn unescape(s: &str) -> String {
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
    fn roundtrip_keeps_edits() {
        let mut map = HashMap::new();
        map.insert(
            (123, "1@chatroom".to_string(), "wxid_a".to_string(), 7),
            "12:34".to_string(),
        );
        let loaded = parse(&serialize(&map));
        assert_eq!(loaded, map);
    }

    #[test]
    fn parse_v1_without_local_id() {
        let text = "wxv-times\t1\ntime\t123\t1@chatroom\twxid_a\t12:34\n";
        let expected = HashMap::from([(
            (123, "1@chatroom".to_string(), "wxid_a".to_string(), 0),
            "12:34".to_string(),
        )]);
        assert_eq!(parse(text), expected);
    }

    #[test]
    fn parse_requires_magic() {
        assert!(parse("time\t1\ta\tb\tc\n").is_empty());
    }
}
