//! 「取消存疑」标记。
//!
//! 详情面板里手动确认过的注单，按 `(sort, 会话, 发送者, local_id)` 存到
//! `<exe>\XZG_Data\doubt.txt`；重新导入或重启后仍保持「不存疑」。
//! 只影响本程序的显示，不会修改微信数据。
//!
//! 文本格式：
//!
//! ```text
//! wxv-doubt	2
//! clear	<sort>	<local_id>	<chat>	<sender>
//! ```
//!
//! 旧版 `wxv-doubt 1`（没有 local_id）仍能读取，按 local_id = 0 兜底匹配。

use std::collections::HashSet;
use std::path::PathBuf;

use crate::edits::{escape, unescape, EditKey};

const MAGIC: &str = "wxv-doubt\t2";
const MAGIC_V1: &str = "wxv-doubt\t1";

fn store_path() -> PathBuf {
    crate::app_data::path("doubt.txt")
}

pub fn load() -> HashSet<EditKey> {
    let Some(text) = crate::app_data::read_text(&store_path()) else {
        return HashSet::new();
    };
    parse(&text)
}

pub fn save(keys: &HashSet<EditKey>) {
    crate::app_data::save_text(&store_path(), &serialize(keys));
}

fn serialize(keys: &HashSet<EditKey>) -> String {
    let mut out = String::from(MAGIC);
    out.push('\n');
    let mut keys: Vec<&EditKey> = keys.iter().collect();
    keys.sort();
    for (sort, chat, sender, local_id) in keys {
        out.push_str("clear\t");
        out.push_str(&sort.to_string());
        out.push('\t');
        out.push_str(&local_id.to_string());
        out.push('\t');
        out.push_str(&escape(chat));
        out.push('\t');
        out.push_str(&escape(sender));
        out.push('\n');
    }
    out
}

fn parse(text: &str) -> HashSet<EditKey> {
    if text.starts_with(MAGIC) {
        parse_v2(text)
    } else if text.starts_with(MAGIC_V1) {
        parse_v1(text)
    } else {
        HashSet::new()
    }
}

fn parse_v2(text: &str) -> HashSet<EditKey> {
    let mut out = HashSet::new();
    for line in text.lines().skip(1) {
        let mut parts = line.splitn(5, '\t');
        if parts.next() != Some("clear") {
            continue;
        }
        let Some(sort) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let Some(local_id) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let (Some(chat), Some(sender)) = (parts.next(), parts.next()) else {
            continue;
        };
        out.insert((sort, unescape(chat), unescape(sender), local_id));
    }
    out
}

/// 旧版格式：没有 local_id，读取后按 0 存，查找时用作兜底。
fn parse_v1(text: &str) -> HashSet<EditKey> {
    let mut out = HashSet::new();
    for line in text.lines().skip(1) {
        let mut parts = line.splitn(4, '\t');
        if parts.next() != Some("clear") {
            continue;
        }
        let Some(sort) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let (Some(chat), Some(sender)) = (parts.next(), parts.next()) else {
            continue;
        };
        out.insert((sort, unescape(chat), unescape(sender), 0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_cleared_keys() {
        let mut set = HashSet::new();
        set.insert((123, "1@chatroom".to_string(), "wxid_a".to_string(), 7));
        assert_eq!(parse(&serialize(&set)), set);
    }

    #[test]
    fn parse_requires_magic() {
        assert!(parse("clear\t1\ta\tb\n").is_empty());
    }
}
