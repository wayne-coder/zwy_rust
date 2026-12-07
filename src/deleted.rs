//! 已删除注单的本地记录。
//!
//! 在「注单消息」里删除一条注单时，把这条消息记到
//! `<exe>\XZG_Data\deleted.txt`；清空注单后再导入，也不会重新出现在
//! 「未撤回」里。右键「已删除」页签里的记录可以还原。
//!
//! 与「已撤回」不同，这里额外保存 `local_id`：还原时按原样放回注单列表，
//! 之后重新导入能按 `(sort, chat, sender, local_id)` 认出同一条消息，不会重复。
//!
//! 文本格式（制表符分隔，一行一条；内容里的特殊字符已转义）：
//!
//! ```text
//! wxv-deleted	1
//! deleted	<sort>	<local_id>	<chat>	<sender>	<time>	<nick>	<kind>	<content>
//! ```

use std::collections::HashMap;
use std::path::PathBuf;

/// (sort, 会话 username, 发送者 username, 消息本地 id)
pub type DeletedKey = (i64, String, String, i64);

#[derive(Clone, Debug, PartialEq)]
pub struct DeletedRow {
    pub sort: i64,
    pub local_id: i64,
    pub chat: String,
    pub sender: String,
    /// 显示时间，如 `21:03`
    pub time: String,
    /// 发送人显示名
    pub nick: String,
    pub kind: String,
    /// 被删除消息的原文
    pub content: String,
}

impl DeletedRow {
    pub fn key(&self) -> DeletedKey {
        (
            self.sort,
            self.chat.clone(),
            self.sender.clone(),
            self.local_id,
        )
    }
}

const MAGIC: &str = "wxv-deleted\t1";

fn store_path() -> PathBuf {
    crate::app_data::path("deleted.txt")
}

pub fn load() -> HashMap<DeletedKey, DeletedRow> {
    let Some(text) = crate::app_data::read_text(&store_path()) else {
        return HashMap::new();
    };
    parse(&text)
}

pub fn save(rows: &HashMap<DeletedKey, DeletedRow>) {
    crate::app_data::save_text(&store_path(), &serialize(rows));
}

pub fn serialize(rows: &HashMap<DeletedKey, DeletedRow>) -> String {
    let mut out = String::from(MAGIC);
    out.push('\n');
    let mut keys: Vec<&DeletedKey> = rows.keys().collect();
    keys.sort();
    for key in keys {
        let r = &rows[key];
        out.push_str("deleted\t");
        out.push_str(&r.sort.to_string());
        out.push('\t');
        out.push_str(&r.local_id.to_string());
        out.push('\t');
        for field in [&r.chat, &r.sender, &r.time, &r.nick, &r.kind, &r.content] {
            out.push_str(&crate::edits::escape(field));
            out.push('\t');
        }
        // 最后一个字段后不补制表符，避免行尾多一列。
        out.pop();
        out.push('\n');
    }
    out
}

pub fn parse(text: &str) -> HashMap<DeletedKey, DeletedRow> {
    if !text.starts_with(MAGIC) {
        return HashMap::new();
    }
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let mut parts = line.splitn(9, '\t');
        if parts.next() != Some("deleted") {
            continue;
        }
        let (Some(sort), Some(local_id)) = (
            parts.next().and_then(|s| s.parse::<i64>().ok()),
            parts.next().and_then(|s| s.parse::<i64>().ok()),
        ) else {
            continue;
        };
        let (Some(chat), Some(sender), Some(time), Some(nick), Some(kind), Some(content)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let row = DeletedRow {
            sort,
            local_id,
            chat: crate::edits::unescape(chat),
            sender: crate::edits::unescape(sender),
            time: crate::edits::unescape(time),
            nick: crate::edits::unescape(nick),
            kind: crate::edits::unescape(kind),
            content: crate::edits::unescape(content),
        };
        out.insert(row.key(), row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_deleted_rows() {
        let mut map = HashMap::new();
        map.insert(
            (123, "1@chatroom".to_string(), "wxid_a".to_string(), 77),
            DeletedRow {
                sort: 123,
                local_id: 77,
                chat: "1@chatroom".to_string(),
                sender: "wxid_a".to_string(),
                time: "21:03".to_string(),
                nick: "张三".to_string(),
                kind: "文字".to_string(),
                content: "三中三 01,02,03 各10\n二中二 04,05 各5".to_string(),
            },
        );
        assert_eq!(parse(&serialize(&map)), map);
    }

    #[test]
    fn parse_requires_magic() {
        assert!(parse("deleted\t1\t0\ta\tb\tc\td\te\tf\n").is_empty());
    }

    #[test]
    fn malformed_lines_are_ignored() {
        let text = "wxv-deleted\t1\ndeleted\tbad\t0\ta\tb\n";
        assert!(parse(text).is_empty());
    }
}
