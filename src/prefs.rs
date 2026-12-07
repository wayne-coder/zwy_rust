//! 界面偏好开关。
//!
//! 一行一个 `键\t0/1`，存 `<exe>\XZG_Data\prefs.txt`；文件不存在或键没写过时
//! 由调用方给默认值。目前只有「原文速查面板自动弹出」一个开关。

use std::collections::BTreeMap;

/// 光标进入原文长文本框时，右侧是否自动弹出速查面板。
pub const ATTR_DRAWER_AUTO: &str = "attr_drawer_auto";

fn path() -> std::path::PathBuf {
    crate::app_data::path("prefs.txt")
}

pub fn parse(text: &str) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('\t') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        match value.trim() {
            "1" | "true" => {
                out.insert(key.to_string(), true);
            }
            "0" | "false" => {
                out.insert(key.to_string(), false);
            }
            _ => {}
        }
    }
    out
}

pub fn serialize(map: &BTreeMap<String, bool>) -> String {
    let mut out = String::new();
    for (key, value) in map {
        out.push_str(key);
        out.push('\t');
        out.push_str(if *value { "1" } else { "0" });
        out.push('\n');
    }
    out
}

pub fn get(key: &str, default: bool) -> bool {
    let text = crate::app_data::read_text(&path()).unwrap_or_default();
    parse(&text).get(key).copied().unwrap_or(default)
}

pub fn set(key: &str, value: bool) {
    let text = crate::app_data::read_text(&path()).unwrap_or_default();
    let mut map = parse(&text);
    map.insert(key.to_string(), value);
    crate::app_data::save_text(&path(), &serialize(&map));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_flags() {
        let mut map = BTreeMap::new();
        map.insert(ATTR_DRAWER_AUTO.to_string(), false);
        map.insert("other".to_string(), true);
        assert_eq!(parse(&serialize(&map)), map);
    }

    #[test]
    fn malformed_lines_are_ignored() {
        let map = parse("attr_drawer_auto\t1\n没有制表符\nbad\tmaybe\n\t1\n");
        assert_eq!(map.len(), 1);
        assert!(map[ATTR_DRAWER_AUTO]);
    }
}
