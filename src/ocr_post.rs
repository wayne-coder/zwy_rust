//! 联网识别结果的二次处理：把 OXR 返回的「整段文档文字」收敛成注单解析器
//! 能直接吃的词法序列。
//!
//! 规则按优先级从前往后执行：
//! 1. `=p=` → `二中二`
//! 2. `=中=` → `二中二`
//! 3. `=4=` → `二中二`
//! 4. `特` + 一个字 → `特碰`（已知玩法词如 `特码` / `特碰` / `特串` 不动；
//!    后面是数字 / 空白 / 间隔符时也不动，避免吞掉号码）
//! 5. 只保留彩种、玩法、生肖、头数、尾数、波色、五行、大小单双等属性词，
//!    以及金额前后缀词（各 / 每组 / 元 / 共…，否则金额语义会变）
//! 6. 保留所有数字（含中文数字）
//! 7. 其余字符删除；数字间隔符（空格、逗号、点、斜杠、等号…）保留
//!
//! 注意：不经过「替换词」规则——联网结果只做上述词法收敛。
//!
//! 纯噪声行（过滤后为空）整行丢弃，避免凭空制造段落分隔；原本的空行保留。
//! 只用于**联网识别**的结果，本地 OCR 不经过这里。

use std::collections::HashSet;

use crate::keywords::{Field, KeywordSettings};

/// 玩法相关关键词（含对乘 / 范围 / 交集等语法词）。金额类字段单独列。
const PLAY_FIELDS: &[Field] = &[
    Field::ThreeInThree,
    Field::TwoInTwo,
    Field::TwoAllHit,
    Field::ThreeInTwo,
    Field::SpecialHit,
    Field::SpecialNumber,
    Field::FlatNumber,
    Field::FlatSpecial,
    Field::LianXiao2,
    Field::LianXiao3,
    Field::LianXiao4,
    Field::LianXiao5,
    Field::LianWei2,
    Field::LianWei3,
    Field::LianWei4,
    Field::BuZhong5,
    Field::BuZhong6,
    Field::BuZhong7,
    Field::BuZhong8,
    Field::BuZhong9,
    Field::BuZhong10,
    Field::ZhongYi3,
    Field::ZhongYi4,
    Field::ZhongYi5,
    Field::LiuXiaoZhongYi,
    Field::Multiplication,
    Field::BothSides,
    Field::ThreeSides,
    Field::Range,
    Field::Intersection,
];

/// 彩种关键词。
const REGION_FIELDS: &[Field] = &[Field::HongKong, Field::Macau, Field::OldMacau];

/// 金额前后缀关键词：用户确认保留，否则「各 150 / 共 300」会丢失语义。
const STAKE_FIELDS: &[Field] = &[
    Field::StakePrefix,
    Field::StakeSuffix,
    Field::TotalStake,
    Field::PerGroupTotalStake,
    Field::MultiLineStakePrefix,
];

/// 与 `settle::attr_numbers` 对应的属性词：波色、五行、大小单双、合数、生肖分类。
const ATTR_WORDS: &[&str] = &[
    // 生肖分类
    "家禽", "野兽",
    // 波色及其组合
    "红", "蓝", "绿", "红波", "蓝波", "绿波", "红单", "蓝单", "绿单", "红双", "蓝双", "绿双",
    "红大", "蓝大", "绿大", "红小", "蓝小", "绿小",
    // 五行
    "金", "木", "水", "火", "土",
    // 大小单双 / 合数
    "大", "小", "单", "双", "大单", "小单", "大双", "小双", "合数", "合大", "合小", "合单",
    "合双",
    // 头数 / 尾数
    "头", "尾", "头数", "尾数",
];

/// 联网识别结果的二次处理入口（读取当前关键词配置）。
pub fn postprocess(text: &str) -> String {
    let settings = crate::keywords::load();
    postprocess_with(text, &settings)
}

/// 规则本体，单独暴露给测试。
pub(crate) fn postprocess_with(text: &str, settings: &KeywordSettings) -> String {
    let mut text = replace_markers(text);
    text = replace_te(&text, settings);
    let keep = KeepSet::new(keep_words(settings));
    filter_lines(&text, &keep)
}

/// 第 1–3 条：固定标记 → 二中二。
fn replace_markers(text: &str) -> String {
    let mut out = text.to_string();
    for marker in ["=p=", "=P=", "=中=", "=4="] {
        if out.contains(marker) {
            out = out.replace(marker, "二中二");
        }
    }
    out
}

/// 第 4 条：`特` 后面跟一个字 → `特碰`。
///
/// 已知玩法词（特码 / 特碰 / 特串…）整体保留；后面是数字 / 空白 / 间隔符时
/// 也不替换，否则 `特 150` 会被吞成 `特碰 50`。
fn replace_te(text: &str, settings: &KeywordSettings) -> String {
    let known: Vec<Vec<char>> = PLAY_FIELDS
        .iter()
        .flat_map(|f| settings.get(*f).iter())
        .filter(|w| w.starts_with('特') && w.chars().count() > 1)
        .map(|w| w.chars().collect())
        .collect();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '特' {
            // 已知玩法词原样保留（特码 / 特碰 / 特串…）。
            if let Some(w) = known.iter().find(|w| chars[i..].starts_with(w)) {
                out.extend(w.iter());
                i += w.len();
                continue;
            }
            // OCR 偶尔会在汉字之间插空格（「特 码」）：跳过空格看下一个字。
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], ' ' | '\t') {
                j += 1;
            }
            if let Some(next) = chars.get(j).copied() {
                // 空格夹着的已知词（特 + 空格 + 码），合并成完整的词。
                if j > i + 1 {
                    if let Some(w) = known.iter().find(|w| {
                        w.len() > 1
                            && j + w.len() - 1 <= chars.len()
                            && w[1..] == chars[j..j + w.len() - 1]
                    })
                    {
                        out.extend(w.iter());
                        i = j + w.len() - 1;
                        continue;
                    }
                }
                // 只有后面跟的是「字」（非数字 / 空白 / 间隔符）才替换，
                // 避免「特 150」被吞成「特碰 50」。
                let content = next != '\n'
                    && !next.is_whitespace()
                    && !is_number_char(next)
                    && !is_digit_separator(next);
                if content {
                    out.push_str("特碰");
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn keep_words(settings: &KeywordSettings) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    for field in PLAY_FIELDS.iter().chain(REGION_FIELDS).chain(STAKE_FIELDS) {
        for w in settings.get(*field) {
            let w = w.trim();
            if !w.is_empty() {
                set.insert(w.to_string());
            }
        }
    }
    // 生肖生僻字映射的「错字」也要保留，后面转换阶段才会纠正成正确生肖。
    for key in settings.zodiac_variants.keys() {
        if !key.is_empty() {
            set.insert(key.clone());
        }
    }
    for zodiac in crate::settle::zodiac_names() {
        set.insert(zodiac.to_string());
    }
    for word in ATTR_WORDS {
        set.insert(word.to_string());
    }
    set.into_iter().collect()
}

// ── 过滤（第 5–7 条） ────────────────────────────────────────────────────

struct KeepSet {
    /// 按字符数从长到短排序，保证最长匹配。
    words: Vec<Vec<char>>,
}

impl KeepSet {
    fn new(mut words: Vec<String>) -> Self {
        words.sort_by(|a, b| {
            b.chars()
                .count()
                .cmp(&a.chars().count())
                .then_with(|| a.cmp(b))
        });
        words.dedup();
        Self {
            words: words.into_iter().map(|w| w.chars().collect()).collect(),
        }
    }

    fn longest_at(&self, chars: &[char], start: usize) -> Option<usize> {
        self.words
            .iter()
            .find(|w| chars.len() - start >= w.len() && chars[start..].starts_with(w))
            .map(Vec::len)
    }
}

fn filter_lines(text: &str, keep: &KeepSet) -> String {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        if raw.trim().is_empty() {
            // 原本的空行保留（分段依赖它）。
            out.push(String::new());
            continue;
        }
        let line = filter_line(raw, keep);
        // 纯噪声行整行丢弃，避免把一句话拆成两段。
        if !line.is_empty() {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

fn filter_line(line: &str, keep: &KeepSet) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut pending_space = false;
    while i < chars.len() {
        let c = chars[i];
        // 属性词 / 玩法词 / 金额词（最长优先）。放在数字之前，才能整体保留
        // 「3中3」「特码」这类词。
        if let Some(len) = keep.longest_at(&chars, i) {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.extend(chars[i..i + len].iter());
            i += len;
            continue;
        }
        if is_number_char(c) {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            // 连续空白压成一个空格，行首 / 行尾的空格最后裁掉。
            pending_space = !out.is_empty();
            i += 1;
            continue;
        }
        if is_digit_separator(c) {
            // 只保留数字之间的间隔符（1.2.3 / 1,2 / 3/4），其他位置丢弃。
            let prev_num = out.chars().last().is_some_and(is_number_char);
            let next_num = chars
                .get(i + 1)
                .copied()
                .is_some_and(|n| is_number_char(n) || n.is_whitespace());
            if prev_num && next_num {
                out.push(c);
            }
            pending_space = false;
            i += 1;
            continue;
        }
        i += 1; // 第 7 条：其余字符删除
    }
    out.trim().to_string()
}

fn is_number_char(c: char) -> bool {
    c.is_ascii_digit() || "零〇一二两三四五六七八九十百千万亿".contains(c)
}

/// 数字间隔符：与 `convert::is_separator` 一致，另加 `= × * % ¥`。
fn is_digit_separator(c: char) -> bool {
    c.is_whitespace() || "，、；;：:,.|/+＋-－—–~～=＝×*%¥".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(raw: &str) -> String {
        postprocess_with(raw, &KeywordSettings::default())
    }

    #[test]
    fn replaces_markers_in_order() {
        assert_eq!(run("=p=各10"), "二中二各10");
        assert_eq!(run("=中=各10"), "二中二各10");
        assert_eq!(run("=4=各10"), "二中二各10");
        assert_eq!(run("=P=各10"), "二中二各10");
    }

    #[test]
    fn te_rule_keeps_known_plays() {
        assert_eq!(run("特马各100"), "特碰各100");
        assert_eq!(run("特码各100"), "特码各100");
        assert_eq!(run("特碰各100"), "特碰各100");
        assert_eq!(run("特串各100"), "特串各100");
        // 汉字之间被 OCR 插了空格时，已知词要合并回来。
        assert_eq!(run("特 码各100"), "特码各100");
        // 后面是数字 / 空白时不吞号码。
        assert_eq!(run("特 1.2.3 各100"), "特 1.2.3 各100");
    }

    #[test]
    fn does_not_apply_replacement_words() {
        // 替换词已取消：复试不会被改成复式，按第 5-7 条删掉。
        assert_eq!(run("三中三复试各100"), "三中三各100");
        // 固定标记仍然生效。
        assert_eq!(run("三中三 =中= 1.2.3 各100"), "三中三 二中二 1.2.3 各100");
    }

    #[test]
    fn keeps_attributes_numbers_and_amount_words() {
        assert_eq!(
            run("168 三中三 红波大单 0尾 3头 金 各150元"),
            "168 三中三 红波大单 0尾 3头 金 各150元"
        );
        assert_eq!(
            run("特码 1.2.3 各150元"),
            "特码 1.2.3 各150元"
        );
        // 中文数字也属于「数字」。
        assert_eq!(run("三中三 二.三.四 各一百元"), "三中三 二.三.四 各一百元");
    }

    #[test]
    fn drops_noise_and_noise_only_lines() {
        assert_eq!(run("发哥：三中三 1.2.3 各100元 好的"), "三中三 1.2.3 各100元");
        assert_eq!(run("发哥\n三中三1.2.3各100"), "三中三1.2.3各100");
        // 原本的空行保留，用于分段。
        assert_eq!(run("三中三1.2.3各100\n\n二中二4.5各50"), "三中三1.2.3各100\n\n二中二4.5各50");
    }

    #[test]
    fn keeps_separators_between_numbers() {
        assert_eq!(run("三中三 1,2、3/4-5 各10"), "三中三 1,2、3/4-5 各10");
        assert_eq!(run("三中三1.2.3各10"), "三中三1.2.3各10");
    }
}

