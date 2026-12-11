//! 注单文本转换。
//!
//! 参考 `zwy_wails_v1/frontend/src/lib/formatConverter.ts` 的核心规则，把微信里
//! 口语化的注单整理成统一写法：`澳 特码 01,02,03 各数 100`。
//! 这里覆盖常用的「地区 / 玩法 / 号码 / 生肖 / 金额 / 区间」写法；参考项目里
//! 依赖设置表与生肖号码表的扩展玩法（各包摊分、连肖注数、五行波色等）保持原样输出，
//! 不做静默改写。

use std::collections::{BTreeMap, BTreeSet};

use crate::keywords::{Field, KeywordSettings, Section};

/// 一条转换后的注单。
#[derive(Clone, Default, Debug, PartialEq)]
pub struct BetItem {
    /// 规范化的整行文本
    pub line: String,
    /// 彩种：澳门 / 香港 / 老澳门
    pub lottery: String,
    /// 玩法：特码 / 二中二 / 三中三 …
    pub play: String,
    /// 号码、生肖等投注内容
    pub content: String,
    /// 一注金额；总额写法显示为「共 N」
    pub stake: String,
    /// 这一行实际展开的注数（组合按展开后的号码数计算）。
    pub bets: f64,
    /// 这一行的总金额：每注金额 × 注数；总额写法直接用原金额。
    pub amount: f64,
    /// 特码属性词总额写法（`特码 家禽共1000`）：按行总额 × 1.9 赔。
    pub attr_total: bool,
    /// 校验玩法 ↔ 内容关系时使用的原始内容（组合玩法展开号码之前）。
    /// `None` 表示直接使用 `content`。
    pub validate_content: Option<String>,
}

#[derive(Clone, Default, Debug)]
pub struct ConvertOutput {
    pub bets: Vec<BetItem>,
    /// 转换后的完整文本，一行一注
    pub text: String,
    /// 总金额：每行展开成实际注数后的注额合计，与参考项目批次总金额同一口径。
    pub total_stake: f64,
    /// 存疑：任一含号码的行没有同时写出「玩法 + 数字 + 金额」。
    pub doubtful: bool,
    /// 明细不满足玩法要求（如三中三不足 3 个号码）→ 失败。
    pub invalid: bool,
    /// 存疑 / 失败的具体原因，展示在详情面板。
    pub reasons: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Region {
    Macau,
    HongKong,
    OldMacau,
}

/// 把界面上的地区名 / 标识单字归一成 `Region`。
pub(crate) fn region_from_name(name: &str) -> Region {
    match name.trim() {
        "香港" | "港" => Region::HongKong,
        "老澳门" | "老" => Region::OldMacau,
        _ => Region::Macau,
    }
}

impl Region {
    fn char(self) -> &'static str {
        match self {
            Region::Macau => "澳",
            Region::HongKong => "港",
            Region::OldMacau => "老",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Region::Macau => "澳门",
            Region::HongKong => "香港",
            Region::OldMacau => "老澳门",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlayKind {
    Special,
    FlatNumber,
    FlatSpecial,
    Combo(usize),
    LianXiao(usize),
    LianWei(usize),
    BuZhong(usize),
    ZhongYi(usize),
    LiuXiao,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StakeKind {
    PerBet,
    Total,
    PerGroup,
    Guessed,
}

#[derive(Clone, Copy, Debug)]
struct Stake {
    amount: f64,
    kind: StakeKind,
    /// 「每组总投注金额」关键词与投注金额前缀词同时出现：
    /// 已按前缀词（每注金额）优先处理，需要人工确认。
    /// （金额后缀词不会造成这种冲突，每组总额关键词优先。）
    ambiguous_per_group: bool,
    /// 金额紧贴的前缀词是「买」（`三中三 1,2,3,4 买10`）。
    bought: bool,
}

#[derive(Clone, Copy, Debug)]
struct StakeHit {
    /// 在原行里的字节位置（金额标记的起点）
    pos: usize,
    /// 金额（含后缀）结束后的位置
    end: usize,
    stake: Stake,
    /// 金额原文是中文数字（`两百一`）：能换算，但容易有歧义，需要存疑。
    cn: bool,
}

/// 段落结束时结算存疑：单独写了总额的段落免除金额类存疑。
#[allow(clippy::too_many_arguments)]
fn finalize_doubt(
    out: &mut ConvertOutput,
    all_special: bool,
    doubtful: bool,
    reasons: &mut Vec<String>,
    play_no_amount: bool,
    play_reasons: &mut Vec<String>,
    standalone_total: bool,
    has_complete_line: bool,
    play_only_line: Option<usize>,
    region_only_line: Option<usize>,
) {
    // 整段只有玩法、没有号码（玩法词单独成段）：没有可投注的内容，交人工复核。
    // 放在总额豁免之前，单独一段的玩法词不会被段落总额掩盖。
    if let Some(line_no) = play_only_line {
        out.doubtful = true;
        out.reasons.push(format!(
            "第 {line_no} 行：玩法词单独成段，段落内没有号码，无法生成注单；请补写号码，或与号码写在同一段（空行会分段）。"
        ));
    }
    // 整段只有彩种词（`澳门` / `澳门 香港` 单独成段）：空行把彩种和号码隔开，
    // 彩种不会作用到后一段，等于没有可投注内容，交人工复核。
    if let Some(line_no) = region_only_line {
        out.doubtful = true;
        out.reasons.push(format!(
            "第 {line_no} 行：彩种单独成段，段落内没有号码，无法生成注单；请把彩种与号码写在同一段（空行会分段），或与号码写在同一行。"
        ));
    }
    if standalone_total {
        reasons.clear();
        play_reasons.clear();
        return;
    }
    if doubtful && !all_special {
        out.doubtful = true;
        out.reasons.append(reasons);
    } else {
        reasons.clear();
    }
    if play_no_amount {
        out.doubtful = true;
        out.reasons.append(play_reasons);
    } else {
        play_reasons.clear();
    }
    // 非特码段落：必须至少有一行同时写了玩法、号码和金额。
    // 整段只有玩法时已经单独记了存疑原因，不再重复。
    if !all_special && !has_complete_line && play_only_line.is_none() {
        out.doubtful = true;
        out.reasons.push(
            "本段没有一行同时写出「玩法 + 号码 + 金额」，无法按三要素确认注单；请把玩法、号码、金额写在同一行，或在本段内分行写清。"
                .to_string(),
        );
    }
}

/// 一行被判断成「多组」输出时统一提示一次：多组（每组各出一注）还是复式号码池，
/// 需要人工确认。`guard` 保证同一段只提示一次。
fn push_group_doubt(
    out: &mut ConvertOutput,
    guard: &mut Option<usize>,
    line_no: usize,
    explicit_pool: bool,
) {
    // 明确写了「复式」时意图清楚，不提示。
    if explicit_pool || guard.is_some() {
        return;
    }
    *guard = Some(line_no);
    out.doubtful = true;
    out.reasons.push(format!(
        "第 {line_no} 行：号码被识别为多组，已按「每组各出一注」处理；若实际是复式号码池，注数会完全不同，请确认是复式还是多组。"
    ));
}

/// 段落级共享金额：段里单独一行只写了金额（`三组各8`、`共100`…）时，
/// 这一段的号码行都可以用它，即使金额写在号码行后面。
fn line_is_all_special(line: &str, settings: &KeywordSettings) -> bool {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    hits.iter().all(|h| matches!(h.kind, PlayKind::Special))
}

/// 全特码行没有写金额相关词时，把行末最后一个数字当成金额：
/// 在它前面补一个投注金额前缀词（默认「各」），例如 `1,2,3 10` → `1,2,3 各10`。
/// 返回改写后的行和这个数字的原文。
fn rewrite_trailing_number_as_stake(
    line: &str,
    settings: &KeywordSettings,
) -> Option<(String, String)> {
    let runs = number_runs(line);
    let &(start, end, _, _) = runs.last()?;
    let after = &line[end..];
    if !after
        .trim_matches(|c: char| c.is_whitespace() || is_separator(c))
        .is_empty()
    {
        return None;
    }
    let kw = settings
        .get(Field::StakePrefix)
        .iter()
        .find(|kw| !kw.is_empty())
        .map(String::as_str)
        .unwrap_or("各");
    let last = line[start..end].trim();
    if last.contains(['.', '．']) {
        // `19.20`：整行只有一个「点号对子」，整段又都没有金额词，按「前一个号码 +
        // 行末金额」理解。点号两边都在 1–49 时它也可能是两个号码，属于猜测，
        // 上层本来就会给这一段加存疑提示。多段点号（`19.20.21.22`）不猜。
        if runs.len() != 1 {
            return None;
        }
        let (left, right) = last.split_once(['.', '．'])?;
        if right.contains(['.', '．']) {
            return None;
        }
        let left = left.trim();
        let right = right.trim();
        let pick: u32 = left.parse().ok()?;
        let amount: f64 = right.parse().ok()?;
        if !(1..=49).contains(&pick) || amount <= 0.0 {
            return None;
        }
        let mut out = String::with_capacity(line.len() + kw.len() + 1);
        out.push_str(&line[..start]);
        out.push_str(left);
        out.push(' ');
        out.push_str(kw);
        out.push_str(right);
        out.push_str(&line[end..]);
        return Some((out, right.to_string()));
    }
    if runs.len() < 2 {
        return None;
    }
    let before = &line[..start];
    let prev = before.chars().next_back()?;
    // 最后一个数字必须是独立的一段，不能是区间端点。
    if !(prev.is_whitespace() || is_separator(prev)) {
        return None;
    }
    // 斜杠 / 点号对子、横线金额或区间已经有明确含义，保持原样。
    if matches!(prev, '/' | '／' | '-' | '－' | '~' | '～' | '至') {
        return None;
    }
    if matches!(prev, '.' | '．') {
        let left = runs
            .get(runs.len() - 2)
            .map(|&(s, e, _, _)| &line[s..e])
            .unwrap_or("");
        if is_special_amount_pair(left, '.', &line[start..end]) {
            return None;
        }
    }
    let num = line[start..end].trim().to_string();
    let mut out = String::with_capacity(line.len() + kw.len());
    out.push_str(&line[..start]);
    out.push_str(kw);
    out.push_str(&line[start..]);
    Some((out, num))
}

/// `×` / `✕` / `╳` / `✖` / `*` / `X` / `x`：手写的「号码×号码」成组符号。
/// 用户的「替换词」通常会把它们换成「拖」；成组判断要看原文，所以这里也认。
fn is_pair_marker(c: char) -> bool {
    matches!(
        c,
        '×' | '✕' | '╳' | '✖' | 'Ⅹ' | '*' | '＊' | 'X' | 'x'
    )
}

/// 行里用 `5×38` 这种「号码×号码」写明两两成组：意图明确，不再提示多组存疑。
fn has_pair_marker(line: &str) -> bool {
    line.chars().any(is_pair_marker)
}

/// 一行里数字之间的分隔符是否不一致（不论玩法类型）。
/// 以这一行「前两个数字之间的符号」为准（纯空白记作空格）；后面的数字间隔
/// 出现不同符号就存疑。已经确定了非空号码间隔符后，后面的纯空白仍按分块符
/// 处理（`5×38  8×38`、`24/29  24/34` 不算冲突）。
fn number_separators_inconsistent(
    line: &str,
    settings: &KeywordSettings,
) -> Option<String> {
    // 括号已经明确分组（`【09-14-32】【23-24-45】`），组间符号不算数字间隔。
    if line.contains(['【', '】', '[', ']']) {
        return None;
    }
    // 金额里的数字不算「号码」：`兔各40  16.28.各50` 只看 16 / 28 之间的点号。
    let type_hits = find_play_hits(line, settings);
    let (stake_hits, _) = extract_stakes(line, settings, &type_hits, false);
    let stake_spans: Vec<(usize, usize)> = stake_hits.iter().map(|h| (h.pos, h.end)).collect();
    // 玩法词里的数字不算号码：`3中3` 的 3 不是号码间隔的一端。
    let play_spans: Vec<(usize, usize)> = type_hits.iter().map(|h| (h.start, h.end)).collect();

    let chars: Vec<(usize, char)> = line.char_indices().collect();
    // 乘法分隔词（拖 / × / X…）是拖注分组的边界，不参与号码间隔符一致性比较。
    let mul_words: Vec<&str> = settings
        .get(Field::Multiplication)
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let mut canonical: Option<String> = None;
    let mut differing: BTreeSet<String> = BTreeSet::new();
    let mut prev_end: Option<usize> = None;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].1.is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = chars[i].0;
        while i < chars.len() && chars[i].1.is_ascii_digit() {
            i += 1;
        }
        let end = chars.get(i).map_or(line.len(), |(p, _)| *p);
        let in_stake = stake_spans.iter().any(|&(s, e)| start >= s && end <= e);
        let in_play = play_spans.iter().any(|&(s, e)| start >= s && end <= e);
        if in_stake || in_play {
            continue;
        }
        if let Some(pe) = prev_end {
            let gap = &line[pe..start];
            if gap.chars().all(|c| c.is_whitespace() || is_separator(c))
                && !mul_words.iter().any(|w| gap.contains(w))
            {
                let raw: String = gap.chars().filter(|c| !c.is_whitespace()).collect();
                // 斜杠右边按既有口径是金额（`13.14/5`），点号右边 >49 也像金额，
                // 这些不是「号码间隔符」，不参与一致性比较。
                let right_is_amount = raw == "/" || raw == "／";
                let dotted_amount = matches!(raw.as_str(), "." | "．")
                    && line[start..end].parse::<u32>().is_ok_and(|n| n > 49);
                if !right_is_amount && !dotted_amount {
                    let sym = if raw.is_empty() { " ".to_string() } else { raw };
                    match &canonical {
                        None => canonical = Some(sym),
                        Some(c) => {
                            // 纯空白在后文只当分块符；其他不同符号都算不一致。
                            if sym != *c && sym != " " {
                                differing.insert(sym);
                            }
                        }
                    }
                }
            }
        }
        prev_end = Some(end);
    }
    let canonical = canonical?;
    if differing.is_empty() {
        return None;
    }
    let show = |s: &str| if s == " " { "空格".to_string() } else { s.to_string() };
    let mut parts = vec![show(&canonical)];
    parts.extend(differing.iter().map(|s| show(s)));
    Some(parts.join(" / "))
}

/// 这一行是否写了「投注金额相关词」（前缀 / 后缀 / 总额 / 每组总额）。
/// 全特码段落要求每行都写，否则无法确定该行金额。
fn line_has_stake_word(line: &str, settings: &KeywordSettings) -> bool {
    let fields = [
        Field::StakePrefix,
        Field::StakeSuffix,
        Field::TotalStake,
        Field::PerGroupTotalStake,
    ];
    fields.iter().any(|f| {
        settings
            .get(*f)
            .iter()
            .any(|kw| !kw.is_empty() && line.contains(kw.as_str()))
    }) || BUILTIN_STAKE_SUFFIXES.iter().any(|kw| line.contains(kw))
}

/// 全特码段落里，每遇到一个显式金额就切成一行。
/// `特码狗各5，虎各3，1 2 3 各10` → 三行。
fn split_after_stakes(line: &str, settings: &KeywordSettings) -> Vec<String> {
    let type_hits = find_play_hits(line, settings);
    let (hits, _) = extract_stakes(line, settings, &type_hits, false);
    if hits.len() < 2 {
        return vec![line.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut start = 0;
    for h in &hits {
        if h.end <= start || h.end > line.len() {
            continue;
        }
        let chunk = line[start..h.end]
            .trim()
            .trim_matches(|c: char| c.is_whitespace() || is_separator(c));
        if !chunk.is_empty() {
            out.push(chunk.to_string());
        }
        start = h.end;
    }
    let rest = line[start..]
        .trim()
        .trim_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out
}

/// 全特码段落里「一个属性词/生肖 + 一个数字」（`虎40`）没有写金额标记时，
/// 数字按「各包」处理：改写成 `虎各包40`，后续符号自然成为分块符。
fn rewrite_special_bare_group_stakes(line: &str, settings: &KeywordSettings) -> String {
    let kw = settings
        .get(Field::PerGroupTotalStake)
        .iter()
        .find(|k| !k.is_empty())
        .cloned()
        .unwrap_or_else(|| "各包".to_string());
    let runs = number_runs(line);
    let mut inserts: Vec<usize> = Vec::new();
    for &(start, end, _, cn) in &runs {
        if cn {
            continue;
        }
        // `41.17` 这种点号两边都是号码的写法是「两个号码」，不是这一组的总额。
        if is_dotted_number_pair(&line[start..end]) {
            continue;
        }
        // 数字后面必须是这一组的结束：行尾、分隔符、金额后缀，或下一组内容。
        let rest = &line[end..];
        // 空格 / 分隔符后面还是数字时，后面那个数字是同一组里的下一个号码
        // （`虎 41 17 各70`），这个数字不能当成这一组的总额。
        let gap_skipped = rest.trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
        let continues_numbers = gap_skipped
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || is_cn_num_char(c));
        let group_end = !continues_numbers
            && (rest.is_empty()
                || rest.chars().next().is_some_and(|c| {
                    c.is_whitespace()
                        || is_separator(c)
                        || is_stake_suffix_char(c, settings)
                        || is_zodiac(c)
                }));
        if !group_end {
            continue;
        }
        if single_special_token_before(line, start, settings) {
            inserts.push(start);
        }
    }
    if inserts.is_empty() {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + inserts.len() * kw.len());
    let mut last = 0;
    for &pos in &inserts {
        out.push_str(&line[last..pos]);
        out.push_str(&kw);
        last = pos;
    }
    out.push_str(&line[last..]);
    out
}

/// 数字前面紧挨着的内容（去掉玩法 / 地区词后）是否只有一个生肖或属性词。
fn single_special_token_before(
    line: &str,
    num_start: usize,
    settings: &KeywordSettings,
) -> bool {
    // 整段数字前面只有生肖时，按生肖个数判断：1 个才按各包，多个仍存疑。
    match zodiacs_before_amount(&line[..num_start], settings) {
        Some(1) => return true,
        Some(_) => return false,
        None => {}
    }
    let before = &line[..num_start];
    let mut seg_start = before.len();
    for (i, c) in before.char_indices().rev() {
        if c.is_whitespace()
            || is_separator(c)
            || NUM_SEP_CHARS.contains(&c)
            || c.is_ascii_digit()
            || is_stake_suffix_char(c, settings)
        {
            break;
        }
        seg_start = i;
    }
    let seg = before[seg_start..].trim();
    if seg.is_empty() {
        return false;
    }
    let (without_region, _) = strip_regions(seg, settings);
    let without_play = strip_all_play_keywords(&without_region, settings);
    let token = without_play.trim();
    if token.is_empty() {
        return false;
    }
    if token.chars().count() == 1 && is_zodiac(token.chars().next().unwrap()) {
        return true;
    }
    crate::settle::attr_numbers(token).is_some()
}

/// 内置金额后缀：即使用户清空后缀设置也认。
const BUILTIN_STAKE_SUFFIXES: &[&str] = &["元", "块", "只"];

/// 把用户配置的金额后缀在预处理阶段统一成内置的「元」。
///
/// 目的有两个：
/// - 多字后缀（`块钱` / `RMB`）不会影响「后缀后面接下一组号码」的单字切分；
/// - 后缀里含地区词（`港币` / `澳门币`）时，不会先被地区剥离吃掉「港 / 澳」。
///
/// 只替换紧跟在阿拉伯数字或中文数字后面的后缀，避免误改普通文字。
fn normalize_stake_suffix_words(line: &str, settings: &KeywordSettings) -> String {
    let mut kws: Vec<&str> = settings
        .get(Field::StakeSuffix)
        .iter()
        .map(String::as_str)
        .filter(|kw| !kw.is_empty())
        .collect();
    if kws.is_empty() {
        return line.to_string();
    }
    kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        let rest = &line[pos..];
        if let Some(kw) = kws.iter().find(|kw| rest.starts_with(**kw)) {
            let prev = line[..pos]
                .trim_end_matches(|c: char| c.is_whitespace() || is_separator(c))
                .chars()
                .last();
            if prev.is_some_and(|p| p.is_ascii_digit() || is_cn_num_char(p)) {
                out.push('元');
                i += kw.chars().count();
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// 去掉金额后缀词（`元 / 块 / 米`…）后的文本。
fn strip_stake_suffix_word<'a>(s: &'a str, settings: &KeywordSettings) -> &'a str {
    let mut best = s;
    let mut kws: Vec<&str> = settings
        .get(Field::StakeSuffix)
        .iter()
        .map(String::as_str)
        .chain(BUILTIN_STAKE_SUFFIXES.iter().copied())
        .filter(|kw| !kw.is_empty())
        .collect();
    kws.sort_by_key(|kw| std::cmp::Reverse(kw.chars().count()));
    for kw in kws {
        if let Some(rest) = best.strip_suffix(kw) {
            best = rest.trim_end();
            break;
        }
    }
    best
}

/// 单个字符是不是金额后缀词（`元 / 块 / 米 / %`…）。
fn is_stake_suffix_char(c: char, settings: &KeywordSettings) -> bool {
    BUILTIN_STAKE_SUFFIXES
        .iter()
        .any(|kw| kw.chars().count() == 1 && kw.starts_with(c))
        || settings
            .get(Field::StakeSuffix)
            .iter()
            .any(|kw| kw.chars().count() == 1 && kw.starts_with(c))
}

/// 金额后缀后面是否紧跟下一组号码：中间允许一个号码分隔符
/// （`…10块.4.14…` 的点号是组间分隔，不是小数）。
fn suffix_followed_by_numbers(rest: &str) -> bool {
    let rest = rest.trim_start();
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_digit() {
        return true;
    }
    if !matches!(
        first,
        '.' | '．' | ',' | '，' | '、' | '+' | '＋' | '/' | '／' | '|' | '｜' | ';' | '；'
    ) {
        return false;
    }
    chars
        .as_str()
        .trim_start()
        .chars()
        .next()
        .is_some_and(|n| n.is_ascii_digit())
}

/// 「号码 + 金额」对子的判据：左号码 1–49，右金额 > 0。
/// 斜杠（`/`、`／`）后面的数字一律是金额；点号（`.`、`．`）沿用老口径，
/// 只有大于 49 才像金额（点号本来就常用来分隔号码）。
fn is_special_amount_pair(left: &str, sep: char, right: &str) -> bool {
    let left = left.trim();
    let right = right.trim();
    if left.is_empty()
        || left.chars().count() > 2
        || !left.chars().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    let Some(pick) = left.parse::<u32>().ok() else {
        return false;
    };
    if !(1..=49).contains(&pick) {
        return false;
    }
    let mut dot = false;
    for c in right.chars() {
        if c == '.' || c == '．' {
            if dot {
                return false;
            }
            dot = true;
        } else if !c.is_ascii_digit() {
            return false;
        }
    }
    let Ok(amount) = right.replace('．', ".").parse::<f64>() else {
        return false;
    };
    if amount <= 0.0 {
        return false;
    }
    matches!(sep, '/' | '／') || amount > 49.0
}

/// 整行是不是「号码.金额」：第一列 1–49，点号右边是正整数金额。
///
/// 与 [`is_special_amount_pair`] 不同，这里金额 ≤49 也接受；是否真的按
/// 金额理解由整段判断（见 [`dotted_amount_paragraph`]）。
fn dotted_amount_line(line: &str, settings: &KeywordSettings) -> Option<f64> {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let picks = strip_all_play_keywords(&without_region, settings);
    let text = picks
        .trim()
        .trim_matches(|c: char| c.is_whitespace() || is_separator(c));
    let text = strip_stake_suffix_word(text, settings).trim();
    let (left, right) = text.split_once(['.', '．'])?;
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() || left.chars().count() > 2 || !left.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let pick: u32 = left.parse().ok()?;
    if !(1..=49).contains(&pick) {
        return None;
    }
    if right.is_empty() || !right.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let amount: f64 = right.parse().ok()?;
    (amount > 0.0).then_some(amount)
}

/// 整段都是「号码.金额」，且至少一行的金额大于 49。
///
/// 大于 49 的数字不可能是号码，说明第二列就是金额；这时第二列 ≤49 的行
/// （`11.40`、`18.40`）也应跟着按金额理解，否则会被当成小数 11.4 丢掉。
/// 用户 2026-12-03 定的真实写法：
/// `30.120 / 48.100 / 02.50 / 11.40 / 18.40 / 04.50`。
fn dotted_amount_paragraph(lines: &[String], settings: &KeywordSettings) -> bool {
    let mut anchored = false;
    for line in lines {
        if line.trim().is_empty() {
            return false;
        }
        let Some(amount) = dotted_amount_line(line, settings) else {
            return false;
        };
        if amount > 49.0 {
            anchored = true;
        }
    }
    anchored
}

/// 一段文本（两个玩法之间 / 玩法到行尾）里如果只有一个金额（`100`、`各100`、
/// `100元`），返回这笔金额；里面还夹着号码或备注时返回 `None`。
///
/// `allow_bare_tail`：行尾的裸数字（没有「各 / 元」标记、也不大于 49）能不能
/// 当金额。没有这一行前面的号码表达式时才算金额（`三中三 10`）；前面已经写了
/// 号码时（`特10`）仍按号码处理，避免把号码吃掉。
fn pure_segment_stake(
    seg: &str,
    settings: &KeywordSettings,
    allow_bare_tail: bool,
) -> Option<Stake> {
    let mut seg = seg.trim_matches(|c: char| c.is_whitespace() || is_separator(c));
    if seg.is_empty() {
        return None;
    }
    // `复式 / 复试` 修饰的是后面那个玩法（`三中三50，复式二中二…`），
    // 剪掉后再判断这一段是不是「只有一个金额」。
    let trimmed = seg.trim_end();
    if let Some(rest) = trimmed
        .strip_suffix("复式")
        .or_else(|| trimmed.strip_suffix("复试"))
    {
        seg = rest.trim_matches(|c: char| c.is_whitespace() || is_separator(c));
        if seg.is_empty() {
            return None;
        }
    }
    let (hits, cleaned) = extract_stakes(seg, settings, &[], true);
    if hits.len() != 1 {
        return None;
    }
    let stake = hits[0].stake;
    if matches!(stake.kind, StakeKind::Guessed)
        && stake.amount <= 49.0
        && !allow_bare_tail
    {
        return None;
    }
    // 剩下的只能是「每组 / 每组各」这类被吃掉一半的前缀词，不能再有号码。
    let picks = strip_all_play_keywords(&cleaned, settings);
    if !normalize_content(&apply_variants(&picks, settings)).is_empty() {
        return None;
    }
    Some(stake)
}

/// 一行里的「玩法 + 金额」对子：金额紧跟在玩法后面、中间不夹号码。
///
/// 返回每个玩法对应的金额（没有写则为 `None`），以及去掉这些对子之后
/// 这一行还剩不剩号码（用来判断是不是只写玩法 / 玩法+金额的头行）。
fn pair_stakes_with_hits(
    text: &str,
    hits: &[PlayHit],
    settings: &KeywordSettings,
) -> (Vec<Option<Stake>>, bool) {
    if hits.is_empty() {
        return (Vec::new(), false);
    }
    // 第一个玩法前面有没有号码表达式：有的话，行尾裸数字仍可能是号码（`特10`）。
    let prefix = text.get(..hits[0].start).unwrap_or("");
    let prefix_picks = {
        let picks = strip_all_play_keywords(prefix, settings);
        !normalize_content(&apply_variants(&picks, settings)).is_empty()
    };
    // 本行如果已经有一笔明确的总额写法（`=60` / `共60`），后面紧贴玩法的裸数字
    // 也按总额理解：`二中二，31+24+41+47=60，三中三40，特碰30` 里的 40 / 30
    // 分别是三中三、特碰的总额，而不是每注 40 / 30。
    let (line_stakes, _) = extract_stakes(text, settings, &[], false);
    let total_style = line_stakes
        .iter()
        .any(|h| matches!(h.stake.kind, StakeKind::Total));
    let mut stakes = vec![None; hits.len()];
    let mut pieces: Vec<&str> = Vec::new();
    let mut cursor = 0;
    for (i, h) in hits.iter().enumerate() {
        let end = hits.get(i + 1).map(|n| n.start).unwrap_or(text.len());
        if h.start > cursor {
            pieces.push(&text[cursor..h.start]);
        }
        let seg = text.get(h.end..end).unwrap_or("");
        let is_last = i + 1 == hits.len();
        match pure_segment_stake(seg, settings, !is_last || !prefix_picks) {
            Some(mut s) => {
                if total_style && matches!(s.kind, StakeKind::Guessed) {
                    s.kind = StakeKind::Total;
                }
                stakes[i] = Some(s);
            }
            None => pieces.push(seg),
        }
        cursor = end;
    }
    if cursor < text.len() {
        pieces.push(&text[cursor..]);
    }
    let joined = pieces.join(" ");
    let picks = strip_all_play_keywords(&joined, settings);
    let has_picks = !normalize_content(&apply_variants(&picks, settings)).is_empty();
    (stakes, has_picks)
}

/// 整行（剥掉玩法 / 金额后缀之后）就是一对「号码/金额」。
/// 全特码段里斜杠后面的数字是这一行自己的金额，段里别处写的金额盖不掉它。
/// 全特码段里「多个号码 / 行末金额」的写法：`1 12 13 25 49 38/5`。
///
/// 整行只有一个 `/`，右边是行末的单个数字（可带金额后缀），左边有号码，
/// 且本行没有其它显式金额时，把 `/` 改写成金额前缀（`各5`），交给正常金额识别。
/// 这样多行各自有金额时（`…/5`、`…/10`）不会被上一行的共享金额盖掉。
fn rewrite_special_slash_amount(
    line: &str,
    settings: &KeywordSettings,
) -> Option<String> {
    let mut slash: Option<(usize, usize)> = None;
    for (i, c) in line.char_indices() {
        if matches!(c, '/' | '／') {
            if slash.is_some() {
                return None;
            }
            slash = Some((i, c.len_utf8()));
        }
    }
    let (i, len) = slash?;
    let left = line[..i].trim_end();
    let right = line[i + len..].trim_start();
    if !line_has_picks(left, settings) {
        return None;
    }
    // 本行已经有「各 / 每组 / 共」等显式金额时，斜杠是号码分隔符，不改。
    let hits = find_play_hits(line, settings);
    let (stakes, _) = extract_stakes(line, settings, &hits, false);
    if !stakes.is_empty() {
        return None;
    }
    // 右边只允许「单个数字 + 可选金额后缀 + 行尾」。
    let digit_end = right
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(right.len());
    if digit_end == 0 {
        return None;
    }
    let rest_full = &right[digit_end..];
    let rest = rest_full.trim_start();
    let suffix_len = stake_suffix(rest, settings);
    let tail = suffix_len.map_or(rest, |n| &rest[n..]);
    if !is_line_end(tail) {
        return None;
    }
    let amount_end = digit_end + (rest_full.len() - rest.len()) + suffix_len.unwrap_or(0);
    let amount = right[..amount_end].trim();
    let prefix = settings
        .get(Field::StakePrefix)
        .iter()
        .find(|k| !k.is_empty())
        .cloned()
        .unwrap_or_else(|| "各".to_string());
    Some(format!("{left} {prefix}{amount}"))
}

fn is_slash_amount_pair_line(line: &str, settings: &KeywordSettings) -> bool {
    let picks = strip_all_play_keywords(line, settings);
    let text = picks.trim().trim_matches(|c: char| c.is_whitespace() || is_separator(c));
    let text = strip_stake_suffix_word(text, settings);
    let Some((left, right)) = text.split_once(['/', '／']) else {
        return false;
    };
    // 只认整行就是一对，`12.36.34/20` 这种组合注不算。
    if right.contains('/') || right.contains('／') {
        return false;
    }
    is_special_amount_pair(left, '/', right)
}

/// 找出一行里并排写的「号码/金额」对子（`10/50 20/60`、`10 / 50`、`10.50 20.60`），
/// 返回每个对子的字节区间。对子必须由空白隔开（与参考项目一致）。
fn special_amount_pair_spans(
    line: &str,
    settings: &KeywordSettings,
) -> Vec<(usize, usize, usize, char)> {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let suffix_words: Vec<&str> = {
        let mut kws: Vec<&str> = settings
            .get(Field::StakeSuffix)
            .iter()
            .map(String::as_str)
            .chain(["元", "块"])
            .filter(|kw| !kw.is_empty())
            .collect();
        kws.sort_by_key(|kw| std::cmp::Reverse(kw.chars().count()));
        kws
    };
    let mut spans: Vec<(usize, usize, usize, char)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let sep = chars[i].1;
        if !matches!(sep, '/' | '／' | '.' | '．') {
            i += 1;
            continue;
        }
        // 左号码：分隔符左边（隔空白）的连续数字，最多两位。
        let mut j = i;
        while j > 0 && chars[j - 1].1.is_whitespace() {
            j -= 1;
        }
        let digit_end = j;
        let mut k = j;
        while k > 0 && chars[k - 1].1.is_ascii_digit() {
            k -= 1;
        }
        if k == digit_end || digit_end - k > 2 {
            i += 1;
            continue;
        }
        // 号码前面必须是空白 / 行首 / 金额后缀词，避免把 `12.36.34` 里的
        // 每一段都当作对子；`50元25.300元` 这种紧贴上一组金额的也要认。
        if k > 0 && !chars[k - 1].1.is_whitespace() {
            let prev_end = chars[k - 1].0 + chars[k - 1].1.len_utf8();
            if !suffix_words.iter().any(|kw| line[..prev_end].ends_with(kw)) {
                i += 1;
                continue;
            }
        }
        // 右金额：分隔符右边（隔空白）的数字，可带一个小数点。
        let mut r = i + 1;
        while r < chars.len() && chars[r].1.is_whitespace() {
            r += 1;
        }
        let amount_start = r;
        let mut dot = false;
        while r < chars.len() {
            let c = chars[r].1;
            if c.is_ascii_digit() {
                r += 1;
            } else if (c == '.' || c == '．') && !dot {
                dot = true;
                r += 1;
            } else {
                break;
            }
        }
        if r == amount_start {
            i += 1;
            continue;
        }
        let left: String = chars[k..digit_end].iter().map(|(_, c)| *c).collect();
        let right: String = chars[amount_start..r].iter().map(|(_, c)| *c).collect();
        if !is_special_amount_pair(&left, sep, &right) {
            i += 1;
            continue;
        }
        // 金额后面允许空白和最多一个金额后缀；再往后必须是空白或行尾。
        // `end` 只到金额（或后缀）为止，后面的空白留给下一组。
        let mut e = r;
        while e < chars.len() && chars[e].1.is_whitespace() {
            e += 1;
        }
        let mut end = if r < chars.len() { chars[r].0 } else { line.len() };
        let mut had_suffix = false;
        if e < chars.len() {
            let rest = &line[chars[e].0..];
            if let Some(kw) = suffix_words.iter().find(|kw| rest.starts_with(**kw)) {
                end = chars[e].0 + kw.len();
                had_suffix = true;
            }
        }
        let after = &line[end..];
        if let Some(c) = after.chars().next() {
            // 带金额后缀时，后面可以紧跟下一组（`25.300元25.40`）。
            if !(c.is_whitespace() || (had_suffix && c.is_ascii_digit())) {
                i += 1;
                continue;
            }
        }
        spans.push((chars[k].0, end, chars[i].0, sep));
        // 跳过整个对子，别把金额里的小数点当成下一个分隔符。
        let mut next = i + 1;
        while next < chars.len() && chars[next].0 < end {
            next += 1;
        }
        i = next;
    }
    spans
}

/// 全特码段里并排写的对子按组断行：`10/50 20/60` → `10/50` ↵ `20/60`。
/// 至少两组都成立才断；单组留给单行金额逻辑。
fn split_special_amount_pairs(line: &str, settings: &KeywordSettings) -> Vec<String> {
    let spans = special_amount_pair_spans(line, settings);
    if spans.is_empty() {
        return vec![line.to_string()];
    }
    // 点号对子（`10.50`）先改成同字节长度的斜杠写法，否则后面的号码解析会把
    // 「10.50」当成小数 10.5，整注丢掉。全角点号换成全角斜杠，长度不变，
    // 下面的区间仍按原文坐标切。
    let mut rewritten = String::with_capacity(line.len());
    let mut cursor = 0;
    for &(_, _, sep_pos, sep) in &spans {
        rewritten.push_str(&line[cursor..sep_pos]);
        rewritten.push(match sep {
            '.' => '/',
            '．' => '／',
            other => other,
        });
        cursor = sep_pos + sep.len_utf8();
    }
    rewritten.push_str(&line[cursor..]);
    if spans.len() < 2 {
        return vec![rewritten];
    }
    let mut out: Vec<String> = Vec::new();
    let mut start = 0;
    for (_, end, _, _) in &spans[..spans.len() - 1] {
        let piece = rewritten[start..*end].trim();
        if !piece.is_empty() {
            out.push(piece.to_string());
        }
        start = *end;
    }
    let tail = rewritten[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// 这一行是否写了除「计/总」之外的金额标记。
fn has_non_summary_stake(line: &str, settings: &KeywordSettings) -> bool {
    for kw in settings.get(Field::StakePrefix) {
        if !kw.is_empty() && line.contains(kw.as_str()) {
            return true;
        }
    }
    for kw in settings.get(Field::PerGroupTotalStake) {
        if !kw.is_empty() && line.contains(kw.as_str()) {
            return true;
        }
    }
    for kw in settings.get(Field::TotalStake) {
        if kw.is_empty() || matches!(kw.as_str(), "计" | "总" | "总计" | "总共") {
            continue;
        }
        if line.contains(kw.as_str()) {
            return true;
        }
    }
    for kw in settings.get(Field::StakeSuffix) {
        if !kw.is_empty() && line.contains(kw.as_str()) {
            return true;
        }
    }
    // 内置后缀：数字紧贴「元 / 块 / 只」（5只、10元、3块）。
    let chars: Vec<char> = line.chars().collect();
    chars.windows(2).any(|w| {
        (w[0].is_ascii_digit() || is_cn_num_char(w[0]))
            && matches!(w[1], '元' | '块' | '只')
    })
}

/// 同一行已经写了「每组各10」时，后面的「计20 / 总130」是小计，不是投注金额。
///
/// 返回摘掉的原文，以及这些小计的金额（用于事后和明细合计对账）。
fn strip_summary_totals(
    line: &str,
    settings: &KeywordSettings,
) -> (String, Vec<f64>) {
    if !has_non_summary_stake(line, settings) {
        return (line.to_string(), Vec::new());
    }
    // 行里已经有「各 / 每组」这类每注标记时，末尾的「共N / 总共N」才是冗余汇总。
    // `家禽共1000` 没有每注标记，仍然是属性词的总额写法。
    let per_bet = settings
        .get(Field::StakePrefix)
        .iter()
        .any(|kw| !kw.is_empty() && kw != "=" && line.contains(kw.as_str()))
        || settings
            .get(Field::PerGroupTotalStake)
            .iter()
            .any(|kw| !kw.is_empty() && line.contains(kw.as_str()));
    let chars: Vec<char> = line.chars().collect();
    let mut suffix_kws: Vec<&str> = settings
        .get(Field::StakeSuffix)
        .iter()
        .map(String::as_str)
        .filter(|kw| !kw.is_empty())
        .chain(BUILTIN_STAKE_SUFFIXES.iter().copied())
        .collect();
    suffix_kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    let mut out = String::with_capacity(line.len());
    let mut values: Vec<f64> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut summary = false;
        // 「总共」是一个整体，摘掉时要连同「共」一起跳过。
        let mut skip = 0usize;
        if c == '计' {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            summary = !matches!(prev, Some('合') | Some('总'));
        } else if c == '总' {
            if per_bet && matches!(chars.get(i + 1), Some('共')) {
                summary = true;
                skip = 1;
            } else {
                summary = !matches!(chars.get(i + 1), Some('计') | Some('共') | Some('金'));
            }
        } else if c == '共' && per_bet {
            // 「总共」里的「共」由上一轮的「总」处理。
            summary = !matches!(i.checked_sub(1).and_then(|p| chars.get(p)), Some('总'));
        }
        if summary {
            let mut j = i + 1 + skip;
            while j < chars.len()
                && (chars[j].is_whitespace() || is_separator(chars[j]))
            {
                j += 1;
            }
            let num_start = j;
            if j < chars.len() && chars[j].is_ascii_digit() {
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
            } else {
                while j < chars.len() && is_cn_num_char(chars[j]) {
                    j += 1;
                }
            }
            if j > num_start {
                let mut k = j;
                while k < chars.len() && chars[k] == ' ' {
                    k += 1;
                }
                let mut end = j;
                if let Some(kw) = suffix_kws
                    .iter()
                    .find(|kw| starts_with_chars(&chars[k..], kw))
                {
                    end = k + kw.chars().count();
                }
                // 记下汇总金额，供和明细合计对账。
                let token: String = chars[num_start..j].iter().collect();
                let value = if chars[num_start].is_ascii_digit() {
                    token.parse::<f64>().ok()
                } else {
                    cn_to_num(&token)
                };
                if let Some(v) = value {
                    values.push(v);
                }
                out.push(' ');
                i = end;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    (out, values)
}

/// 这一行是否写了显式金额。
fn line_has_explicit_stake(line: &str, settings: &KeywordSettings) -> bool {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    let (stakes, _) = extract_stakes(&without_region, settings, &hits, false);
    !stakes.is_empty()
}

/// 整行本身就是一笔完整投注（一个玩法、一个金额、有号码）。
/// 这种行里的 `。` 是号码分隔符，不是分块符。
fn line_is_single_bet(line: &str, settings: &KeywordSettings) -> bool {
    if line.contains([BLOCK_SEP, HASH_SEP]) {
        return false;
    }
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    if hits.len() != 1 {
        return false;
    }
    let (stakes, _) = extract_stakes(&without_region, settings, &hits, false);
    if stakes.len() != 1 {
        return false;
    }
    line_has_picks(line, settings)
}

/// 这一行去掉玩法和金额后是否还有号码。
fn line_has_picks(line: &str, settings: &KeywordSettings) -> bool {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    let (_, cleaned) = extract_stakes(&without_region, settings, &hits, false);
    let picks = strip_all_play_keywords(&cleaned, settings);
    !normalize_content(&apply_variants(&picks, settings)).is_empty()
}

/// 可以作为号码间隔符的符号。
const NUM_SEP_CHARS: &[char] = &[
    '.', '。', '、', '，', ',', '/', '／', ';', '；', '|', '｜', '~', '～', '-', '－', '—', '–',
    '+', '＋',
];

/// 内部占位符：把 `---` 这类明显的备注分块符先标出来，分块后自然消失。
const BLOCK_SEP: char = '\u{1f}';
/// `#` 分块符：与 `---` 区分开，提示里显示成「#」。
const HASH_SEP: char = '\u{1e}';

fn is_dash(c: char) -> bool {
    matches!(c, '-' | '－' | '—' | '–')
}

/// 连续 3 个及以上的横线是「两笔注单」的分隔符；单个横线仍按号码间隔处理。
fn mark_dash_blocks(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if is_dash(chars[i]) {
            let start = i;
            while i < chars.len() && is_dash(chars[i]) {
                i += 1;
            }
            if i - start >= 3 {
                out.push(BLOCK_SEP);
            } else {
                for c in &chars[start..i] {
                    out.push(*c);
                }
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// `#` / `＃` 连同紧跟的省略号（`#…………`）是常见的备注分隔写法，
/// 统一换成内部分块符，让前后两笔注单各自识别。
fn mark_hash_blocks(s: &str, settings: &KeywordSettings) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '#' | '＃') {
            let mut j = i + 1;
            while j < chars.len()
                && (matches!(chars[j], '#' | '＃' | '…' | '⋯' | '·') || chars[j].is_whitespace())
            {
                j += 1;
            }
            let has_before = !out.trim().is_empty();
            let rest: String = chars[j..].iter().collect();
            // `#` 后面还是一笔完整注单（有玩法、有号码）→ 当分块符；
            // 否则保留原样，后面的内容仍交给原流程（可能是行末金额 / 备注）。
            let has_play = !find_play_hits(&rest, settings).is_empty();
            let has_picks = line_has_picks(&rest, settings);
            if has_before && has_play && has_picks {
                out.push(HASH_SEP);
            } else {
                for c in &chars[i..j] {
                    out.push(*c);
                }
            }
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// 统计某个符号夹在两个阿拉伯数字之间的次数。
fn digit_adjacent_count(s: &str, sep: char) -> usize {
    let chars: Vec<char> = s.chars().collect();
    (1..chars.len().saturating_sub(1))
        .filter(|&i| {
            chars[i] == sep && chars[i - 1].is_ascii_digit() && chars[i + 1].is_ascii_digit()
        })
        .count()
}

/// 估计这一行里「号码间隔符」大概率是哪个符号：
/// 统计每个候选符号夹在两个阿拉伯数字之间的次数，次数最多的即为号码间隔符；
/// 次数相同取更早出现的那个。空格也算一种间隔符（返回 `' '`）。
/// 同时返回该符号的出现次数，供分块时判断置信度。
/// 每个候选分隔符的「数字相邻次数」和首次出现位置。
/// 连续空白当成一个整体（返回 `' '`）。
fn separator_counts(s: &str) -> Vec<(char, usize, usize)> {
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<(char, usize, usize)> = Vec::new();
    for &sep in NUM_SEP_CHARS {
        let mut count = 0;
        let mut first = usize::MAX;
        for i in 1..chars.len().saturating_sub(1) {
            if chars[i] == sep
                && chars[i - 1].is_ascii_digit()
                && chars[i + 1].is_ascii_digit()
            {
                count += 1;
                first = first.min(i);
            }
        }
        if count > 0 {
            out.push((sep, count, first));
        }
    }
    let mut ws_count = 0;
    let mut ws_first = usize::MAX;
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            let start = i;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if start > 0
                && i < chars.len()
                && chars[start - 1].is_ascii_digit()
                && chars[i].is_ascii_digit()
            {
                ws_count += 1;
                ws_first = ws_first.min(start);
            }
        } else {
            i += 1;
        }
    }
    if ws_count > 0 {
        out.push((' ', ws_count, ws_first));
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
    out
}

#[derive(Clone, Debug, Default)]
struct NumberSepInference {
    /// 最终选用的号码分隔符
    sep: Option<char>,
    count: usize,
    /// 置信度不足时的人工复核提示
    doubt: Option<String>,
}

/// 号码分隔符推断：全局数字相邻统计 + 解析质量打分。
///
/// 1. 统计每个候选符号夹在两个数字之间的次数；
/// 2. 对次数靠前的候选分别跑一次分块解析，按「解析出多少笔完整投注」
///    打分（有号码、有金额、有玩法各加分；落单块扣分）；
/// 3. 分数最高的作为号码分隔符；
/// 4. 前两名解析结果不同且分差为 0 时，不硬猜，返回存疑提示。
fn infer_number_separator(s: &str, settings: &KeywordSettings) -> NumberSepInference {
    let counts = separator_counts(s);
    if counts.is_empty() {
        return NumberSepInference::default();
    }
    let max_count = counts[0].1;
    // 只评估次数靠前的候选，避免长行反复解析。
    let candidate_n = counts.iter().take_while(|(_, c, _)| *c * 2 >= max_count).count();
    let take = candidate_n.max(1).min(3);
    let mut scored: Vec<(char, usize, i32, Vec<String>)> = counts[..take]
        .iter()
        .map(|(sep, count, _)| {
            let (blocks, _) = split_note_blocks(s, Some(*sep), *count, settings);
            let score = separator_parse_score(&blocks, settings);
            (*sep, *count, score, blocks)
        })
        .collect();
    scored.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)));
    let (sep, count, _, _) = scored[0];

    let mut doubt = None;
    if let Some((other, _, other_score, other_blocks)) = scored.get(1) {
        // 分差为 0 且解析结果确实不同，才算歧义；只有玩法/金额的真实注单才提示。
        if *other_score == scored[0].2
            && other_blocks != &scored[0].3
            && (line_has_explicit_stake(s, settings)
                || !find_play_hits(s, settings).is_empty())
        {
            doubt = Some(format!(
                "号码分隔符「{}」和「{}」都能解析出投注，当前按「{}」分块；两种分法得到的注单不同，请核对。",
                sep, other, sep
            ));
        }
    }
    NumberSepInference {
        sep: Some(sep),
        count,
        doubt,
    }
}

/// 分块结果的解析质量：完整投注越多越好，落单块扣分。
fn separator_parse_score(blocks: &[String], settings: &KeywordSettings) -> i32 {
    let mut score = 0;
    for b in blocks {
        if b.trim().is_empty() {
            continue;
        }
        let picks = line_has_picks(b, settings);
        let stake = line_has_explicit_stake(b, settings);
        let play = !find_play_hits(b, settings).is_empty();
        if picks && stake {
            score += 6;
        } else if picks {
            score -= 1;
        } else if !play {
            score -= 2;
        }
        if play {
            score += 2;
        }
    }
    score
}

/// 按纯数字切段（`.` 等符号都当分隔符），用于判断号码之间的间隔符。
fn sep_number_runs(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c.is_ascii_digit() {
            let start = i;
            let mut end = i + c.len_utf8();
            while let Some(&(j, d)) = it.peek() {
                if d.is_ascii_digit() {
                    end = j + d.len_utf8();
                    it.next();
                } else {
                    break;
                }
            }
            out.push((start, end));
        }
    }
    out
}

/// 本段是否只有一种组合玩法（三中三 / 二中二 / 三中二 / 特碰）。
///
/// 这类分段里号码之间的符号按「前两个数字之间的符号」定号码间隔符，
/// 其余符号一律当分块符，见 [`combo_split_line`]。
fn paragraph_single_combo_kind(
    lines: &[String],
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
) -> Option<PlayKind> {
    let mut found: Option<(&'static str, PlayKind)> = None;
    for raw in lines {
        if raw.trim().is_empty() {
            break;
        }
        let line = crate::replacements::apply(raw, replacements);
        let expanded = expand_ranges(line.trim(), settings);
        let (without_region, _) = strip_regions(&expanded, settings);
        for h in find_play_hits(&without_region, settings) {
            if !matches!(h.kind, PlayKind::Combo(2) | PlayKind::Combo(3)) {
                return None;
            }
            match found {
                None => found = Some((h.name, h.kind)),
                Some((name, kind)) if name == h.name && kind == h.kind => {}
                Some(_) => return None,
            }
        }
    }
    found.map(|(_, kind)| kind)
}

/// 单行里只有一种组合玩法（三中三 / 二中二 / 三中二 / 特碰）时返回它的档位。
///
/// 段落里混了别的玩法（`港…三星各10二星各50` ↵ `香5×38  8×38 二星各100`）时，
/// 整段不再是「单一组合玩法」，但写了 `号码×号码` 的行仍要按该行自己的
/// 组合档位切块，所以单独按行判断一次。
fn line_single_combo_kind(
    raw: &str,
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
) -> Option<PlayKind> {
    let line = crate::replacements::apply(raw, replacements);
    let expanded = expand_ranges(line.trim(), settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let mut found: Option<(&'static str, PlayKind)> = None;
    for h in find_play_hits(&without_region, settings) {
        if !matches!(h.kind, PlayKind::Combo(2) | PlayKind::Combo(3)) {
            return None;
        }
        match found {
            None => found = Some((h.name, h.kind)),
            Some((name, kind)) if name == h.name && kind == h.kind => {}
            Some(_) => return None,
        }
    }
    found.map(|(_, kind)| kind)
}

/// 单一组合玩法分段里按「前两个数字之间的符号」切行。
///
/// 第一处纯符号间隔定为号码间隔符，其余夹在两个数字之间的符号都当分块符；
/// 一行里出现不同的间隔符号时，返回提示交人工复核。
fn combo_split_line(
    line: &str,
    settings: &KeywordSettings,
    size: usize,
) -> (Vec<String>, Vec<String>) {
    // 感叹号 / 连续横线已经有明确的「分块」含义，交给现有流程。
    if line.contains(['！', '!']) || line.contains("--") || line.contains([BLOCK_SEP, HASH_SEP]) {
        return (vec![line.to_string()], Vec::new());
    }
    let play_hits = find_play_hits(line, settings);
    // 只取纯数字段：玩法词里的数字（三中三 / 3中3）和 `.` 连写的号码都要拆开看。
    let runs: Vec<(usize, usize)> = sep_number_runs(line)
        .into_iter()
        .filter(|&(s, e)| !play_hits.iter().any(|h| s < h.end && e > h.start))
        .collect();
    if runs.len() < 2 {
        return (vec![line.to_string()], Vec::new());
    }
    // 数字之间夹的符号一律算「间隔符」，不写死具体符号（`×`、`*`、`.`、`/`…），
    // 由前两个数字之间的符号动态决定号码间隔符，其余符号 / 空白当分块符。
    // 金额标记（`=1`）、括号、反斜杠、金额后缀有各自的含义，不参与号码间隔。
    let is_num_sep = |c: char| {
        is_pair_marker(c)
            || (!c.is_alphanumeric()
                && !matches!(
                    c,
                    '=' | '＝'
                        | '#'
                        | '＃'
                        | '\\'
                        | '＼'
                        | '【'
                        | '】'
                        | '['
                        | ']'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '{'
                        | '}'
                        | '<'
                        | '>'
                        | '《'
                        | '》'
                )
                && !is_stake_suffix_char(c, settings))
    };
    // 设置里的乘法分隔词（拖 / × / X…）是号码分组的合法符号：
    // `15.27.39.X2.14.26.X12.36.48` 里 X 是拖注分隔，不是分块符。
    let mul_chars: Vec<char> = settings
        .get(Field::Multiplication)
        .iter()
        .filter(|k| k.chars().count() == 1)
        .filter_map(|k| k.chars().next())
        .collect();
    let is_mul = |c: char| mul_chars.contains(&c);
    let gap_is_pure =
        |gap: &str| gap.chars().all(|c| c.is_whitespace() || is_num_sep(c));
    let mut chosen: Option<char> = None;
    let mut mismatched: Vec<char> = Vec::new();
    for pair in runs.windows(2) {
        let gap = &line[pair[0].1..pair[1].0];
        if !gap_is_pure(gap) {
            continue;
        }
        let trimmed = gap.trim();
        let symbols: Vec<char> = if trimmed.is_empty() {
            vec![' ']
        } else {
            trimmed.chars().filter(|c| is_num_sep(*c)).collect()
        };
        for sym in symbols {
            match chosen {
                None => chosen = Some(sym),
                Some(c) if c == sym => {}
                // 空白只当分块符（`5×38  8×38`），不算间隔符不一致。
                Some(_) if sym == ' ' => {}
                // 乘法分隔词是拖注分组符号，不算「分隔符不一致」。
                Some(_) if is_mul(sym) => {}
                Some(_) => {
                    if !mismatched.contains(&sym) {
                        mismatched.push(sym);
                    }
                }
            }
        }
    }
    let Some(sep) = chosen else {
        return (vec![line.to_string()], Vec::new());
    };
    // 只有出现「非号码间隔符」的纯符号段才切块；号码间隔符前后的空白只是留白。
    let mut positions: Vec<usize> = Vec::new();
    for pair in runs.windows(2) {
        let gap_start = pair[0].1;
        let gap = &line[gap_start..pair[1].0];
        if !gap_is_pure(gap) {
            continue;
        }
        let trimmed = gap.trim();
        if trimmed.is_empty() {
            // 纯空白：号码间隔符是空格时保留，否则空白就是分块符。
            if sep != ' ' {
                if let Some(i) = gap.chars().position(|c| c.is_whitespace()) {
                    positions.push(gap_start + gap[..i].len());
                }
            }
            continue;
        }
        for (i, c) in gap.char_indices() {
            if !c.is_whitespace() && is_num_sep(c) && c != sep && !is_mul(c) {
                positions.push(gap_start + i);
            }
        }
    }
    positions.sort_unstable();
    positions.dedup();
    if positions.is_empty() {
        return (vec![line.to_string()], Vec::new());
    }
    let mut raw_pieces: Vec<&str> = Vec::new();
    let mut start = 0;
    for pos in positions {
        let piece = line[start..pos].trim();
        if !piece.is_empty() {
            raw_pieces.push(piece);
        }
        start = pos + line[pos..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        raw_pieces.push(tail);
    }
    // 每块的号码数必须正好等于玩法一注所需；`13组各5` 这种只写组数和
    // 金额的说明块也允许保留，交给后续去掉组数。
    let pick_count = |piece: &str| -> usize {
        let spans: Vec<(usize, usize)> = extract_stakes(piece, settings, &[], false)
            .0
            .iter()
            .map(|h| (h.pos, h.end))
            .collect();
        sep_number_runs(piece)
            .iter()
            .filter(|&&(s, e)| {
                if spans.iter().any(|&(a, b)| s < b && e > a) {
                    return false;
                }
                // `13组` 的 13 是数量说明，不是号码。
                !piece[e..].trim_start().starts_with('组')
            })
            .count()
    };
    let piece_ok = |p: &str| -> bool {
        let n = pick_count(p);
        n == size || (n == 0 && line_has_explicit_stake(p, settings))
    };
    if raw_pieces.len() < 2 || !raw_pieces.iter().all(|p| piece_ok(p)) {
        return (vec![line.to_string()], Vec::new());
    }
    // 切块后有的块会丢掉写在前面的玩法词，补回去再交给正常流程。
    let play_text = play_hits
        .first()
        .map(|h| line[h.start..h.end].to_string());
    let out: Vec<String> = raw_pieces
        .into_iter()
        .map(|piece| match &play_text {
            Some(p) if find_play_hits(piece, settings).is_empty() => format!("{p} {piece}"),
            _ => piece.to_string(),
        })
        .collect();
    let mut doubts = Vec::new();
    for c in mismatched {
        doubts.push(format!(
            "数字之间的「{c}」和号码间隔符「{sep}」不一致，已按分块符处理；请确认号码分组。"
        ));
    }
    (out, doubts)
}

/// 切块后，把原行自己的「每注金额」补到没写金额的块上。
///
/// 金额通常只写在最后一组后面（`1+18  1+24  24+18各7`、`5×38  8×38 各10`），
/// 先切块会让前面的块丢金额，进而误用段里别的金额。
fn append_source_stake_to_pieces(
    pieces: &mut [String],
    source: &str,
    settings: &KeywordSettings,
) {
    if pieces.len() < 2 {
        return;
    }
    let hits = find_play_hits(source, settings);
    let (stakes, _) = extract_stakes(source, settings, &hits, false);
    let Some(stake) = stakes
        .iter()
        .rev()
        .find(|h| matches!(h.stake.kind, StakeKind::PerBet))
        .map(|h| h.stake)
    else {
        return;
    };
    let kw = settings
        .get(Field::StakePrefix)
        .iter()
        .find(|kw| !kw.is_empty())
        .map(String::as_str)
        .unwrap_or("各");
    let amount = if stake.amount.fract() == 0.0 {
        format!("{}", stake.amount as i64)
    } else {
        format!("{}", stake.amount)
    };
    for piece in pieces.iter_mut() {
        let piece_hits = find_play_hits(piece, settings);
        let (piece_stakes, _) = extract_stakes(piece, settings, &piece_hits, false);
        if piece_stakes.is_empty() {
            piece.push(' ');
            piece.push_str(kw);
            piece.push_str(&amount);
        }
    }
}

/// 该符号左边最近的非空白字符是否为阿拉伯数字。
fn prev_is_digit(chars: &[(usize, char)], i: usize) -> bool {
    chars[..i]
        .iter()
        .rev()
        .map(|(_, c)| *c)
        .find(|c| !c.is_whitespace())
        .is_some_and(|c| c.is_ascii_digit())
}

/// 该符号右边最近的非空白字符是否为阿拉伯数字。
fn next_is_digit(chars: &[(usize, char)], i: usize) -> bool {
    chars[i + 1..]
        .iter()
        .map(|(_, c)| *c)
        .find(|c| !c.is_whitespace())
        .is_some_and(|c| c.is_ascii_digit())
}

/// 该符号左右最近的非空白字符是否都是阿拉伯数字。
fn separates_digits(chars: &[(usize, char)], i: usize) -> bool {
    prev_is_digit(chars, i) && next_is_digit(chars, i)
}

/// 这一段文本是否以玩法 / 地区词开头（用于判断逗号是不是备注分块符）。
fn starts_with_note_head(text: &str, settings: &KeywordSettings) -> bool {
    const REGION_FIELDS: &[Field] = &[
        Field::HongKong,
        Field::Macau,
        Field::OldMacau,
        Field::BothSides,
        Field::ThreeSides,
    ];
    let mut t = text.trim_start();
    for _ in 0..3 {
        let before = t;
        if let Some(rest) = t.strip_prefix("复式").or_else(|| t.strip_prefix("复试")) {
            t = rest.trim_start();
        }
        if let Some(rest) = REGION_FIELDS
            .iter()
            .flat_map(|f| settings.get(*f).iter())
            .filter(|k| !k.is_empty())
            .find_map(|k| t.strip_prefix(k.as_str()))
        {
            t = rest.trim_start();
        }
        if t == before {
            break;
        }
    }
    let hits = find_play_hits(t, settings);
    let Some(first) = hits.iter().min_by_key(|h| h.start) else {
        return false;
    };
    // 玩法前面可能先写了号码 / 生肖 / 尾数（`牛特碰各10`、`0尾二中二各5`），
    // 只要前缀全是号码类 token，也算一块注单的开头。
    prefix_is_picks(&t[..first.start])
}

fn prefix_is_picks(prefix: &str) -> bool {    let mut chars = prefix.chars();
    while let Some(c) = chars.next() {
        if c.is_whitespace() || is_separator(c) {
            continue;
        }
        if is_zodiac(c) || SINGLE_ATTR_CHARS.contains(&c) {
            continue;
        }
        if c.is_ascii_digit() {
            while chars.clone().next().is_some_and(|d| d.is_ascii_digit()) {
                chars.next();
            }
            if matches!(chars.clone().next(), Some('尾') | Some('头')) {
                chars.next();
            }
            continue;
        }
        return false;
    }
    true
}

/// 摘掉文本里的金额、玩法词和地区词之后，是否还剩号码。
/// 逗号 / 句号后面要出现自己的号码才算「下一笔」，否则只是前面号码的
/// 追加玩法（`…各，20，门，二中二。各，10`）。
fn has_picks_before_own_stake(text: &str, settings: &KeywordSettings) -> bool {
    let (_, cleaned) = extract_stakes(text, settings, &[], false);
    let rest = strip_all_play_keywords(&cleaned, settings);
    let (rest, _) = strip_regions(&rest, settings);
    line_has_picks(&rest, settings)
}

/// 按「备注分块符」把一行切成若干块。
///
/// 句号 / 分号 / 点号既可能是号码间隔符，也可能是备注分块符：
/// - 先由 `num_sep` 判断这一行的号码间隔符；
/// - `。` 两侧不是数字时一定是分块符；两侧是数字时，只有别的号码间隔符
///   明显占优（次数至少是「。」的两倍）才当分块符，否则按号码间隔处理；
/// - 点号 / 分号只有「前面是数字、后面不是数字」且前面这一块已经写了金额时
///   才当分块符，避免把 `01.02`、`15/.20`、`21.22.23.三中三1` 这种号码写法拆开；
/// - 逗号 / 顿号只在「前一块已完整（有号码且有金额）」且「后一块以玩法 / 地区开头、
///   且自己带号码」时切分，避免把 `三中三，二中二` 这种多玩法写法拆散，也避免把
///   `二中二10+20各5，三中三各5，特碰各5` 里属于前一组号码的追加玩法拆到下组去。
fn split_note_blocks(
    s: &str,
    num_sep: Option<char>,
    num_sep_count: usize,
    settings: &KeywordSettings,
) -> (Vec<String>, Vec<String>) {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut out: Vec<String> = Vec::new();
    // 实际被当成「分块符」的符号（用于存疑提示）。
    let mut seps: Vec<String> = Vec::new();
    let mut start = 0;
    for (i, &(pos, c)) in chars.iter().enumerate() {
        // 金额后缀（`元 / 块 / 米`…）后面直接接下一组号码：后缀归前一笔，
        // 在它后面断开。`三中三3+31+29=15元20+10+23=10元` → 两行。
        if is_stake_suffix_char(c, settings) {
            let cut = pos + c.len_utf8();
            let left = &s[start..cut];
            if line_has_picks(left, settings)
                && line_has_explicit_stake(left, settings)
                && suffix_followed_by_numbers(&s[cut..])
            {
                out.push(left.to_string());
                start = cut;
                continue;
            }
        }
        let split = match c {
            BLOCK_SEP | HASH_SEP => true,
            // 感叹号是用户常用的「这一注写完了」标记，直接按备注分块。
            '！' | '!' => true,
            '。' => {
                // `虎。100`、`蛇猪鸡。1000`：生肖列表和金额之间的句号只是
                // 分隔符，不能当备注分块符把金额拆到下一块丢掉。
                if zodiac_list_amount_separator(
                    &s[start..pos],
                    &s[pos + c.len_utf8()..],
                    settings,
                ) || dot_joins_regions(
                    &s[start..pos],
                    &s[pos + c.len_utf8()..],
                    settings,
                ) || dot_joins_play_amount_notes(
                    &s[start..pos],
                    &s[pos + c.len_utf8()..],
                    settings,
                ) {
                    false
                } else if !separates_digits(&chars, i) {
                    true
                } else {
                    // 两侧都是数字：只有当别的号码间隔符明显占优时，
                    // 才认为这里的「。」是分块符；否则它也是号码间隔符。
                    match num_sep {
                        Some(sep) if sep != '。' => {
                            num_sep_count >= digit_adjacent_count(s, '。').max(1) * 2
                        }
                        _ => false,
                    }
                }
            }
            // 点号 / 分号只有在「前面是数字、后面不是数字」且前面这一块已经
            // 写了金额时才像分块符：`21.22.23.三中三1` 里的点号属于号码写法，
            // 后面跟的是同一注的玩法，不能拆。
            '.' => {
                let left = &s[start..pos];
                let right = &s[pos + c.len_utf8()..];
                // `各50澳.香`：点号两边都是地区词时，点号只是地区之间的分隔符，
                // 不能当备注分块符（否则后面的地区会单独成块，作用不到号码上）。
                if dot_joins_regions(left, right, settings) {
                    false
                } else {
                    // 「5./29」里的点号紧挨着斜杠，两者合起来是号码分隔符，不是
                    // 备注分块符（`猴各10 虎各40 5./29各20` 是一行三组，不是两组）。
                    let next_joins_numbers = chars
                        .get(i + 1)
                        .is_some_and(|(_, c)| matches!(c, '/' | '／'));
                    // `16.28.各50` 的末位点号是「号码.金额」的分隔，后面的「各50」
                    // 属于这一注，不能在点号处断开（否则 50 会落单 / 丢金额）。
                    let next_is_stake = starts_with_stake_marker(right, settings);
                    // 前一块已经写了金额时，后面的点号/分号就是备注分块符。
                    // 金额后面可能紧跟「元 / 块」之类后缀，所以不要求前一个字符是数字。
                    !next_is_digit(&chars, i)
                        && !next_joins_numbers
                        && !next_is_stake
                        && line_has_explicit_stake(left, settings)
                }
            }
            '；' | ';' => {
                let left = &s[start..pos];
                let right = &s[pos + c.len_utf8()..];
                !next_is_digit(&chars, i)
                    && !starts_with_stake_marker(right, settings)
                    && line_has_explicit_stake(left, settings)
            }
            '，' | '、' | ',' => {
                let left = &s[start..pos];
                let right = &s[pos + c.len_utf8()..];
                // 逗号后面先看第一个子块：只有它自己带号码（`二中二14+45+36各5`）
                // 才是下一笔的开头；如果只是「只写玩法 + 金额」（`三中三各5`、
                // `三中三5`），它是对前面号码的追加玩法
                // （`二中二10+20各5，三中三各5，特碰各5`），不能拆到后面那组号码上。
                let mut segs = right.split(['，', '、', ',']);
                let right_head = segs.next().unwrap_or(right);
                let head_decl = parse_decl_line(right_head, settings);
                // `复试三星，13x14x20x39=120米`：只写玩法、没写金额，后面紧跟
                // 一组没有自己玩法的号码 —— 这是给后面号码的玩法头，要在这里断开。
                // 带金额的（`三中三各5`）则是前一组号码的追加玩法，不能拆开。
                let head_heads_numbers = head_decl.as_ref().is_some_and(|plays| {
                    plays.iter().all(|p| p.amount.is_none())
                }) && segs.find(|seg| !seg.trim().is_empty()).is_some_and(|seg| {
                    line_has_picks(seg, settings)
                        && find_play_hits(seg, settings).is_empty()
                });
                // 不要求逗号两侧不是数字：`三中三各6， 10，11，35，三中三各5`
                // 里前一块已完整，后面这组号码会带自己的玩法，必须在这里断开。
                // 纯号码列表（`10，35，39`）左边没有金额，本来就不会切。
                line_has_picks(left, settings)
                    && line_has_explicit_stake(left, settings)
                    && ((starts_with_note_head(right, settings)
                        && (head_decl.is_none() || head_heads_numbers)
                        // 右块摘掉地区 / 玩法 / 金额后还得剩下号码，才算下一笔
                        // 的开头；`门，二中二。各，10` 只是给前面号码追加玩法。
                        && has_picks_before_own_stake(right, settings))
                        // `猪包120，8-30`：右块是「号码-金额」的独立一注，自己的
                        // 金额不能被左边的「包120」吞掉。
                        || starts_with_dash_amount_bet(right, settings))
            }
            // 空白处一般不断行；只有「前一块已写了金额、后一块是独立的
            // 号码-金额一注」时才切（`猪包120 8-30`）。否则 `三中三 1 2 3`
            // 这类空格分隔的号码会被拆坏。
            c if c.is_whitespace() => {
                let left = &s[start..pos];
                let right = &s[pos + c.len_utf8()..];
                line_has_picks(left, settings)
                    && line_has_explicit_stake(left, settings)
                    && starts_with_dash_amount_bet(right, settings)
            }
            _ => false,
        };
        if split {
            let label = if c == BLOCK_SEP {
                "连续横线（---）".to_string()
            } else if c == HASH_SEP {
                "#".to_string()
            } else if c.is_whitespace() {
                "空格".to_string()
            } else {
                c.to_string()
            };
            if !seps.contains(&label) {
                seps.push(label);
            }
            out.push(s[start..pos].to_string());
            start = pos + c.len_utf8();
        }
    }
    out.push(s[start..].to_string());
    (out, seps)
}

/// 号码行后面连续跟着的「只写玩法」行（可带金额）是对前面号码的追加投注：
/// 并回最近的一行有号码的块，交给多玩法逻辑分别出注。
///
/// 例如：
/// ```text
/// 32 40 36
/// 三中三
/// 二中二各30
/// ```
/// 会合成 `32 40 36，三中三，二中二各30`，两个玩法共用这组号码；
/// 金额只写在其中一个玩法上时，后面的多玩法分配逻辑会让两个玩法都用它。
///
/// 如果这些玩法行后面还有带号码的行，则把它们保留为后面内容的玩法头行，不并回。
fn merge_trailing_play_lines(
    lines: Vec<String>,
    settings: &KeywordSettings,
) -> Vec<String> {
    // 判断一行是不是「只有玩法（可带金额）」：
    // - 去掉玩法关键词和紧跟玩法的金额后，不剩任何号码；
    // - 返回是否带金额。`二中二各15`、`三中三 100 二中二 50` 都算带金额。
    let play_only_info = |line: &str| -> (bool, bool) {
        let expanded = expand_ranges(line, settings);
        let (without_region, _) = strip_regions(&expanded, settings);
        let hits = find_play_hits(&without_region, settings);
        if hits.is_empty() {
            return (false, false);
        }
        let (pair_stakes, has_picks) =
            pair_stakes_with_hits(&without_region, &hits, settings);
        let has_amount = pair_stakes.iter().any(|s| s.is_some());
        (!has_picks, has_amount)
    };
    // 只写号码+金额、没写玩法的行。
    let amount_only_line = |line: &str| -> bool {
        line_has_picks(line, settings)
            && find_play_hits(line, settings).is_empty()
            && line_has_explicit_stake(line, settings)
    };
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        out.push(lines[i].clone());
        if line_has_picks(&lines[i], settings) {
            // 收集紧跟其后的连续玩法行。
            let mut j = i + 1;
            let mut run_has_stake = false;
            let mut run_plays = 0;
            while j < lines.len() {
                let (is_play_only, has_amount) = play_only_info(&lines[j]);
                if !is_play_only {
                    break;
                }
                run_has_stake |= has_amount;
                run_plays += find_play_hits(&lines[j], settings).len();
                j += 1;
            }
            let next_has_picks =
                j < lines.len() && line_has_picks(&lines[j], settings);
            if j > i + 1 && run_has_stake && !next_has_picks {
                // 前面连续 ≥2 行都是「号码+金额、没写玩法」，且段尾只有一个玩法：
                // 这个玩法是整段的，不能只并给最后一行，否则前面的行会变成特码。
                let mut amount_only = 0;
                let mut k = i + 1;
                while k > 0 && amount_only_line(&lines[k - 1]) {
                    amount_only += 1;
                    k -= 1;
                }
                if amount_only >= 2 && run_plays == 1 {
                    i += 1;
                    continue;
                }
                if let Some(prev) = out.last_mut() {
                    for line in &lines[i + 1..j] {
                        let mut line = line.clone();
                        // 裸金额（`三中三15`）并回号码行后，补一个「各」，
                        // 否则主解析会把 15 当成第 4 个号码。
                        if !line_has_explicit_stake(&line, settings) {
                            let hits = find_play_hits(&line, settings);
                            let (stakes, _) =
                                extract_stakes(&line, settings, &hits, true);
                            if stakes.len() == 1
                                && matches!(
                                    stakes[0].stake.kind,
                                    StakeKind::Guessed
                                )
                                && stakes[0].stake.amount > 0.0
                            {
                                line.insert_str(stakes[0].pos, "各");
                            }
                        }
                        prev.push('，');
                        prev.push_str(&line);
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// 连肖 / 连尾关键词紧贴着写的裸数字（`四冲10`、`二连尾5`）是每注金额：
/// 补一个「各」，后面的金额识别链路就能按普通每注金额处理。
/// 号码列表（`四连肖1,2,3`）不能误判：数字后面若还是数字，不补。
fn mark_lian_stake(line: &str, settings: &KeywordSettings) -> String {
    let hits = find_play_hits(line, settings);
    let mut out = line.to_string();
    // 从右往左插，前面的命中位置不受影响。
    for h in hits.iter().rev() {
        if !matches!(h.kind, PlayKind::LianXiao(_) | PlayKind::LianWei(_)) {
            continue;
        }
        let rest = &line[h.end..];
        // 必须紧贴玩法关键词（中间没有空格）。
        if rest
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace())
        {
            continue;
        }
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            continue;
        }
        let num_end = h.end + digits.len();
        let tail = &line[num_end..];
        if tail.starts_with('尾') || tail.starts_with('头') {
            continue;
        }
        let tail_ws = tail.trim_start();
        let looks_like_amount = tail_ws.is_empty()
            || stake_suffix(tail_ws, settings).is_some()
            || settings
                .get(Field::TotalStake)
                .iter()
                .any(|kw| !kw.is_empty() && tail_ws.starts_with(kw.as_str()))
            || (tail
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || is_separator(c))
                && !tail
                    .trim_start_matches(|c: char| c.is_whitespace() || is_separator(c))
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit()));
        if looks_like_amount {
            out.insert_str(h.end, "各");
        }
    }
    out
}

/// 同一行里重复出现的玩法词（按最长匹配扫描，`特碰` 里的 `特` 不算重复）。
/// 同一行里同一个玩法（按玩法类别，而不是关键词原文）出现两次以上时，
/// 返回该玩法的规范名。`三中三…三中三…` 和 `三中三…三星…` 都算重复。
fn repeated_play_word(text: &str, settings: &KeywordSettings) -> Option<String> {
    let mut kws: Vec<(&str, &Field, &str)> = Vec::new();
    for (field, name, _kind) in PLAY_ORDER {
        for kw in settings.get(*field) {
            if !kw.is_empty() {
                kws.push((kw.as_str(), field, name));
            }
        }
        if *field == Field::SpecialNumber {
            kws.push(("特", field, name));
        }
    }
    // 同一位置优先匹配更长的关键词（`三中三` / `特碰`），避免被短词截走。
    kws.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    let mut counts: Vec<(&Field, usize, &str)> = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if let Some(&(kw, field, name)) = kws.iter().find(|(kw, _, _)| rest.starts_with(*kw)) {
            if let Some(entry) = counts.iter_mut().find(|e| e.0 == field) {
                entry.1 += 1;
            } else {
                counts.push((field, 1, name));
            }
            i += kw.len();
        } else {
            i += rest.chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    counts
        .into_iter()
        .find(|(_, n, _)| *n >= 2)
        .map(|(_, _, name)| name.to_string())
}

/// 文本里所有玩法关键词的实际出现位置（字节区间），不按玩法类别去重。
fn play_keyword_spans(text: &str, settings: &KeywordSettings) -> Vec<(usize, usize)> {
    let mut kws: Vec<&str> = Vec::new();
    for g in crate::keywords::groups() {
        if g.section == Section::Play {
            kws.extend(settings.get(g.field).iter().map(String::as_str));
        }
    }
    // 固定短写法「特」= 特码。
    kws.push("特");
    let mut spans = Vec::new();
    for kw in kws {
        if kw.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(rel) = text[from..].find(kw) {
            let s = from + rel;
            let e = s + kw.len();
            spans.push((s, e));
            // 允许重叠，往后挪一个字符继续找（`二中二` 这类词本身不会自重叠）。
            from = s + text[s..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    spans
}

/// 手写时「十」常被当作加号：`三中三3十31十29` = `3+31+29`。
///
/// 只处理夹在阿拉伯数字之间的独立「十」；玩法词里的（`十不中`、`十连肖`）、
/// 中文数字（`十五`、`三十`）和「十尾 / 十头」都不动。
fn mark_plus_ten(line: &str, settings: &KeywordSettings) -> String {
    let play_spans = play_keyword_spans(line, settings);
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut out = String::with_capacity(line.len());
    for (i, &(pos, c)) in chars.iter().enumerate() {
        let end = chars.get(i + 1).map(|(p, _)| *p).unwrap_or(line.len());
        let prev_digit = chars[..i]
            .iter()
            .rev()
            .map(|(_, ch)| *ch)
            .find(|ch| !ch.is_whitespace())
            .is_some_and(|ch| ch.is_ascii_digit());
        if c == '十'
            && !play_spans.iter().any(|(s, e)| pos >= *s && pos < *e)
            && prev_digit
            && next_is_amount_digits(&chars, i)
        {
            out.push('+');
        } else {
            out.push_str(line.get(pos..end).unwrap_or(""));
        }
    }
    out
}

/// 有人手写时把「二」当等号写在金额前（`三中三19.24.46二10`、`13x14x20x39二120米`），
/// 把这个独立的「二」换成配置里的总额符号「=」，后续金额识别就能按显式金额处理。
///
/// 不动这几种「二」：
/// - 玩法词里的（`二中二`、`三中二`、`二连肖`）；
/// - 更长中文数字的一部分（`十二`、`二十`）；
/// - 后面跟着「尾 / 头」的（`二10尾` 是号码写法）。
fn mark_equals_two(line: &str, settings: &KeywordSettings) -> String {
    // 不能用 `find_play_hits`：它每类玩法每行只取一处，而 `二中二…，二中二…`
    // 同一行可能出现多次，第二次的尾字「二」会被误当等号。
    let play_spans = play_keyword_spans(line, settings);
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut out = String::with_capacity(line.len());
    for (i, &(pos, c)) in chars.iter().enumerate() {
        let end = chars
            .get(i + 1)
            .map(|(p, _)| *p)
            .unwrap_or(line.len());
        let in_play = play_spans
            .iter()
            .any(|(s, e)| pos >= *s && pos < *e);
        // `十二` / `一百二十` 里的「二」是中文数字的一部分，不能换成等号。
        // 只看紧挨着的连续中文数字个数：`三中三二10` 里「二」前面只有一个「三」，
        // 那是玩法词的尾字，仍按等号处理。
        let mut cn_run = 0usize;
        let mut k = i;
        while k > 0 && is_cn_num_char(chars[k - 1].1) {
            cn_run += 1;
            k -= 1;
        }
        if c == '二' && !in_play && cn_run < 2 && next_is_amount_digits(&chars, i) {
            out.push('=');
        } else {
            out.push_str(line.get(pos..end).unwrap_or(""));
        }
    }
    out
}

/// `二` 后面（允许空白）是阿拉伯数字，且数字不是「尾 / 头」分组词。
fn next_is_amount_digits(chars: &[(usize, char)], i: usize) -> bool {
    let mut j = i + 1;
    while j < chars.len() && chars[j].1.is_whitespace() {
        j += 1;
    }
    if j >= chars.len() || !chars[j].1.is_ascii_digit() {
        return false;
    }
    while j < chars.len() && chars[j].1.is_ascii_digit() {
        j += 1;
    }
    !(j < chars.len() && matches!(chars[j].1, '尾' | '头'))
}

/// 预先处理原文：应用替换词、组数说明、组分隔符；按推测出的备注分块符切块；
/// 全特码段落再按金额断行。
/// 一行里出现三个以上「拖」，或「恰好三个号码 + 两个拖」时，把该行所有「拖」
/// 换成「.」，并返回存疑原因。
///
/// 三个「拖」意味着至少四个对乘分组（`A拖B拖C拖D`），正常投注里极少见；三个号码
/// 用两个「拖」连起来（`01拖02拖03`）同样容易和普通三号码组合混淆。两种情况都
/// 不再按拖注展开，由人工复核。
fn replace_excess_drag(raw: &str, settings: &KeywordSettings) -> (String, Vec<String>) {
    let mut out = String::with_capacity(raw.len());
    let mut reasons = Vec::new();
    for (idx, line) in raw.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let drags = line.chars().filter(|c| *c == '拖').count();
        let reason = if drags >= 3 {
            Some(format!(
                "第 {} 行：存在三个以上的对乘符号（共 {drags} 个），已按普通号码分隔处理、不按拖注展开；若确为对乘，请核对分组数。",
                idx + 1
            ))
        } else if drags == 2 && count_line_numbers(line, settings) == 3 {
            Some(format!(
                "第 {} 行：三个号码存在两个对乘符号（如 01拖02拖03），已按普通号码分隔处理；如需按拖注，请确认玩法与分组金额。",
                idx + 1
            ))
        } else {
            None
        };
        if let Some(reason) = reason {
            out.extend(line.chars().map(|c| if c == '拖' { '.' } else { c }));
            reasons.push(reason);
        } else {
            out.push_str(line);
        }
    }
    (out, reasons)
}

/// 交集写法：`虎牛狗v双` → 两边号码集合的交集；`11.12.45.23v大` → `45`。
///
/// 分隔词取「区域 & 其他」里的交集关键词（默认 v/V），每一侧复用正常内容的
/// 号码展开（号码 / 生肖 / 尾数 / 头数 / 五行波色 / 大小单双）。任一侧展不出号码
/// 或交集为空时原样返回，不静默删掉整笔。
/// 属性词紧贴着「大 / 小 / 单 / 双」：`红波大`、`家禽小`、`金单`、`虎大`、`1尾大`。
///
/// 这种写法可能是两个独立投注，也可能是取交集；这里按交集展开成号码，并返回
/// 命中的原文，供调用方标存疑。标准写法（`红大`、`大单`、`合大`）本身就是一个
/// 属性词，不在此列。
fn expand_adjacent_attr_intersections(
    text: &str,
    settings: &KeywordSettings,
) -> (String, Vec<String>) {
    // 右侧只认大小单双（含常用组合，避免把 `大单` 拆成 `大` + `单`）。
    const RIGHTS: &[&str] = &[
        "大单", "小单", "大双", "小双", "合大", "合小", "合单", "合双", "大", "小", "单", "双",
    ];
    let mut lefts: Vec<String> = MULTI_ATTR_WORDS.iter().map(|s| s.to_string()).collect();
    lefts.extend("金木水火土".chars().map(String::from));
    lefts.extend(crate::settle::zodiac_names().iter().map(|s| s.to_string()));
    // 服务器下发的扩展属性词也算左侧。
    for &field in crate::keywords::ALL_FIELDS {
        for word in settings.get(field) {
            let word = word.trim();
            if word.chars().count() >= 2
                && crate::settle::attr_numbers(word).is_some()
                && !lefts.iter().any(|w| w == word)
            {
                lefts.push(word.to_string());
            }
        }
    }
    // 纯大小单双不做左侧：`大小`、`单双` 是并列写法，不是交集。
    lefts.retain(|w| !matches!(w.as_str(), "大" | "小" | "单" | "双"));
    lefts.sort();
    lefts.dedup();
    lefts.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    let left_chars: Vec<Vec<char>> = lefts.iter().map(|w| w.chars().collect()).collect();

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut matched: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        // 左侧：生肖 / 五行 / 多字属性词 / `N尾` / `N头`。
        let mut left_len = left_chars
            .iter()
            .find(|cand| chars.get(i..i + cand.len()) == Some(cand.as_slice()))
            .map(Vec::len);
        if left_len.is_none() && chars[i].is_ascii_digit() {
            let mut j = i;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '尾' | '头') {
                left_len = Some(j + 1 - i);
            }
        }
        let Some(ll) = left_len else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        // 右侧允许隔空白（`红波 大`），但不能隔着逗号 / 顿号等分组符。
        let mut right_start = i + ll;
        while right_start < chars.len() && chars[right_start].is_whitespace() {
            right_start += 1;
        }
        let right_len = RIGHTS.iter().find_map(|cand| {
            let cc: Vec<char> = cand.chars().collect();
            (chars.get(right_start..right_start + cc.len()) == Some(cc.as_slice()))
                .then_some(cc.len())
        });
        let Some(rl) = right_len else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        let left_s: String = chars[i..i + ll].iter().collect();
        let right_s: String = chars[right_start..right_start + rl].iter().collect();
        let combined = format!("{left_s}{right_s}");
        // 本身就是一个标准属性词（`红大` / `大单` / `合大`…）时保持原样。
        if is_attr_token(&combined) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let lset: BTreeSet<u32> = crate::settle::token_numbers(&left_s).into_iter().collect();
        let rset: BTreeSet<u32> = crate::settle::token_numbers(&right_s).into_iter().collect();
        let mut inter: Vec<u32> = lset.intersection(&rset).copied().collect();
        inter.sort_unstable();
        if inter.is_empty() {
            // 交集为空：保留原文，交给后面的未知词 / 失败提示。
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if let Some(last) = out.chars().last() {
            if !is_separator(last) {
                out.push(',');
            }
        }
        out.push_str(
            &inter
                .iter()
                .map(|n| format!("{n:02}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push(',');
        matched.push(chars[i..right_start + rl].iter().collect());
        i = right_start + rl;
    }
    (out, matched)
}

fn expand_intersections(text: &str, settings: &KeywordSettings) -> String {
    let mut seps: Vec<&str> = settings
        .get(Field::Intersection)
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    if seps.is_empty() {
        return text.to_string();
    }
    seps.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));

    let mut segments: Vec<&str> = Vec::new();
    let mut rest = text;
    loop {
        let mut best: Option<(usize, &str)> = None;
        for sep in &seps {
            if let Some(pos) = rest.find(sep) {
                let better = match best {
                    None => true,
                    Some((bp, bs)) => pos < bp || (pos == bp && sep.len() > bs.len()),
                };
                if better {
                    best = Some((pos, sep));
                }
            }
        }
        match best {
            Some((pos, sep)) => {
                segments.push(&rest[..pos]);
                rest = &rest[pos + sep.len()..];
            }
            None => {
                segments.push(rest);
                break;
            }
        }
    }
    if segments.len() < 2 {
        return text.to_string();
    }

    let mut sets: Vec<BTreeSet<u32>> = Vec::with_capacity(segments.len());
    for seg in segments {
        let expanded = expand_ranges(seg, settings);
        let normalized = normalize_content(&apply_variants(&expanded, settings));
        let mut set: BTreeSet<u32> = BTreeSet::new();
        for tok in normalized.split(',').filter(|t| !t.is_empty()) {
            set.extend(crate::settle::token_numbers(tok));
        }
        if set.is_empty() {
            return text.to_string();
        }
        sets.push(set);
    }

    let mut intersection = sets[0].clone();
    for set in &sets[1..] {
        intersection.retain(|n| set.contains(n));
    }
    if intersection.is_empty() {
        return text.to_string();
    }
    intersection
        .into_iter()
        .map(|n| format!("{n:02}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// 这一行里独立的号码个数（1~49；尾数「3尾」和金额不算）。
fn count_line_numbers(line: &str, settings: &KeywordSettings) -> usize {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    let (_, cleaned) = extract_stakes(&without_region, settings, &hits, false);
    let picks = strip_all_play_keywords(&cleaned, settings);
    // `number_runs` 会把 `19.43` 当成一个小数（金额允许 `8.5` 这类写法），
    // 但号码串里的 `.` 是号码分隔符，必须按整数逐个计数，否则
    // `三中三19.43拖10.34拖9.21` 会被误判成「三个号码 + 两个拖」。
    let mut count = 0;
    let mut it = picks.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !c.is_ascii_digit() {
            continue;
        }
        let start = i;
        let mut end = i + c.len_utf8();
        while let Some(&(j, d)) = it.peek() {
            if d.is_ascii_digit() {
                end = j + d.len_utf8();
                it.next();
            } else {
                break;
            }
        }
        let Ok(value) = picks[start..end].parse::<f64>() else {
            continue;
        };
        if (1.0..=49.0).contains(&value)
            && !picks[end..].starts_with('尾')
            && !picks[end..].starts_with('头')
        {
            count += 1;
        }
    }
    count
}

/// 号码区里出现的大于 49 的阿拉伯数字（`26.49.22.4418.30` 里的 `4418`）。
///
/// 大于 49 不可能是号码，通常是两个号码之间漏写了分隔符（`44 18` 写成
/// `4418`）或敲错；`normalize_content` 会把它静默丢弃，所以这里单独提示
/// 人工复核。下面几类数字是正常的，不算：
/// - 「9尾 / 4头」这类头尾写法；
/// - 紧跟在玩法后面的玩法金额（`三中三50#，复式二中二…`）；
/// - 行末的数字（按 `trailing_number_over_49` 当金额处理）；
/// - 玩法关键词自带的数字（`3中3`）。
fn oversize_number_in_picks(
    text: &str,
    settings: &KeywordSettings,
) -> Option<String> {
    let play_spans = play_keyword_spans(text, settings);
    let mut it = text.char_indices().peekable();
    while let Some((start, c)) = it.next() {
        if !c.is_ascii_digit() {
            continue;
        }
        let mut digits = String::from(c);
        let mut end = start + c.len_utf8();
        while let Some(&(j, d)) = it.peek() {
            if !d.is_ascii_digit() {
                break;
            }
            digits.push(d);
            end = j + d.len_utf8();
            it.next();
        }
        if play_spans.iter().any(|&(s, e)| start < e && end > s) {
            continue;
        }
        let Ok(n) = digits.parse::<u32>() else {
            continue;
        };
        // 「9尾 / 4头」这类头尾写法不是号码；但大于 49 的数字不可能是
        // 头尾（`64537尾`），仍要提示。
        let head_tail = text[end..].starts_with('尾') || text[end..].starts_with('头');
        if head_tail && n <= 49 {
            continue;
        }
        if n <= 49 {
            continue;
        }
        // 紧跟在玩法后面的数字是该玩法的金额（`特码50`）；带尾 / 头的不是。
        if !head_tail {
            let pre = text[..start].trim_end_matches(char::is_whitespace);
            if play_spans.iter().any(|&(_, e)| e == pre.len()) {
                continue;
            }
        }
        // 行末的 >49 数字照旧当金额，不算超范围号码。
        let after = text[end..].trim_start_matches(|c: char| {
            c.is_whitespace() || is_separator(c) || c == '#' || c == '＃'
        });
        if is_line_end(after) {
            continue;
        }
        return Some(digits);
    }
    None
}

/// 一串用分隔符隔开的单个数字，最后一个直接跟「尾 / 头」（`6 4 5 3 7尾`）。
///
/// 这种写法可能是「号码 6,4,5,3 + 尾数 7尾」，也可能每个数字都是尾数
/// （6尾 4尾 5尾 3尾 7尾），需要人工确认。分隔符可以是空格、逗号、点、
/// 横线等任意符号。返回 (原文写法, 每个数字都当尾数的展开写法)。
fn separated_head_tail_run(text: &str) -> Option<(String, String)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    // 当前连续的单数字序列：(字节位置, 数字)。
    let mut run: Vec<(usize, char)> = Vec::new();
    let mut k = 0;
    while k < chars.len() {
        let (pos, c) = chars[k];
        if c.is_ascii_digit() {
            let mut j = k;
            while j < chars.len() && chars[j].1.is_ascii_digit() {
                j += 1;
            }
            if j - k == 1 {
                if j < chars.len() && matches!(chars[j].1, '尾' | '头') {
                    let suffix = chars[j].1;
                    run.push((pos, c));
                    if run.len() >= 2 {
                        let start = run[0].0;
                        let end = chars[j].0 + suffix.len_utf8();
                        let matched = text[start..end].to_string();
                        let expanded = run
                            .iter()
                            .map(|(_, d)| format!("{d}{suffix}"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        return Some((matched, expanded));
                    }
                    run.clear();
                    k = j + 1;
                    continue;
                }
                run.push((pos, c));
            } else {
                // 多位数会把序列打断（`64537尾` 由「数字大于 49」规则处理）。
                run.clear();
            }
            k = j;
            continue;
        }
        if c.is_whitespace() || is_separator(c) {
            k += 1;
            continue;
        }
        // 玩法词、地区词等其它字符打断序列。
        run.clear();
        k += 1;
    }
    None
}

/// 特码里把 `1 3 5尾` 这种「多个分隔开的单数字 + 尾/头」展开成
/// 每个数字都带尾/头（`1尾 3尾 5尾`）。没有这种写法时返回 `None`。
fn expand_separated_head_tail_run(text: &str) -> Option<String> {
    let mut out = text.to_string();
    let mut changed = false;
    while let Some((matched, expanded)) = separated_head_tail_run(&out) {
        out = out.replacen(&matched, &expanded, 1);
        changed = true;
    }
    changed.then_some(out)
}

/// 内容是否全是 1–49 的普通号码（没有生肖 / 尾数 / 头数 / 属性词）。
fn content_is_plain_numbers(content: &str, settings: &KeywordSettings) -> bool {
    let normalized = normalize_content(&apply_variants(content, settings));
    let mut any = false;
    for token in normalized.split(',').filter(|t| !t.is_empty()) {
        any = true;
        if !token.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    any
}

/// 内容只有生肖 / 属性词，没有任何号码。
fn content_is_zodiac_only(content: &str) -> bool {
    let toks: Vec<&str> = content
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    !toks.is_empty()
        && toks.iter().all(|t| {
            let mut chars = t.chars();
            let single = chars.next().filter(|_| chars.next().is_none());
            single.is_some_and(is_zodiac) || is_attr_token(t)
        })
}

/// 一段里「多个裸表达式 + 末尾的玩法/金额声明」发散展开。
///
/// 例：
/// ```text
/// 23. 15. 26. 24. 42
/// 20. 44. 24. 36. 13
/// 复试二中二三中三各1
/// ```
/// 两行号码都要按「二中二 1」「三中三 1」各出一注。展开后每一行都变成
/// 「号码 + 玩法 + 金额」的完整写法，交给后面的逐行转换即可。
///
/// 只处理**末尾连续**的纯玩法(+金额)行；单玩法声明保持原有逻辑不动。
fn expand_trailing_play_blocks(lines: Vec<String>, settings: &KeywordSettings) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim().is_empty() {
            out.push(lines[i].clone());
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && !lines[i].trim().is_empty() {
            i += 1;
        }
        out.extend(expand_paragraph_play_block(&lines[start..i], settings));
    }
    out
}

/// 一个段落内：末尾连续「纯玩法(+金额)」行 + 紧邻的「裸表达式」行。
fn expand_paragraph_play_block(para: &[String], settings: &KeywordSettings) -> Vec<String> {
    // 末尾连续的纯玩法 / 玩法+金额行。
    let mut decl_start = para.len();
    while decl_start > 0 && parse_decl_line(&para[decl_start - 1], settings).is_some() {
        decl_start -= 1;
    }
    if decl_start == para.len() {
        return para.to_vec();
    }
    // 声明块前面紧挨着的号码表达式行（没有玩法、没有金额）。
    let mut expr_start = decl_start;
    while expr_start > 0 && is_bare_expression(&para[expr_start - 1], settings) {
        expr_start -= 1;
    }
    if expr_start == decl_start {
        return para.to_vec();
    }

    let mut decls: Vec<DeclPlay> = Vec::new();
    for line in &para[decl_start..] {
        if let Some(mut plays) = parse_decl_line(line, settings) {
            decls.append(&mut plays);
        }
    }
    // 单玩法声明交给原来的「段落玩法继承」，这里不重复展开。
    if decls.len() < 2 {
        return para.to_vec();
    }
    // 某个玩法后面没写金额时，取它后面最近一个写了金额的玩法的金额：
    // `三中三，二中二各2` → 三中三也按 2；分多行写时同样向后找。
    for i in (0..decls.len()).rev() {
        if decls[i].amount.is_none() {
            if let Some(next) = decls[i + 1..].iter().find(|d| d.amount.is_some()) {
                decls[i].amount = next.amount.clone();
            }
        }
    }
    // 跨行共用一个金额（`二中二\n特碰\n三中三各1`）：
    // 整块只有一种金额写法时，没写金额的玩法也用它。
    let amounts: Vec<&String> = decls.iter().filter_map(|d| d.amount.as_ref()).collect();
    let shared = match amounts.first() {
        Some(first) if amounts.iter().all(|x| x == first) => Some((*first).clone()),
        _ => None,
    };
    for d in &mut decls {
        if d.amount.is_none() {
            d.amount = shared.clone();
        }
    }

    let mut out: Vec<String> = para[..expr_start].to_vec();
    for expr in &para[expr_start..decl_start] {
        for d in &decls {
            // 声明行自己写的地区（如末尾的 `香`）要带到展开后的完整行里，
            // 否则地区在展开时被剥掉，整段会回落到默认地区。
            let region = if d.region.is_empty() {
                String::new()
            } else {
                format!("{} ", d.region)
            };
            out.push(match &d.amount {
                Some(amount) => {
                    // 多个玩法各自带裸数字金额时，这个数字是该玩法的每组金额，
                    // 补「各」标明读法，避免展开成单玩法行后被当成总额 / 每组歧义。
                    let marked = if starts_with_stake_marker(amount, settings)
                        || stake_suffix(amount.trim_start(), settings).is_some()
                    {
                        amount.clone()
                    } else {
                        format!("各{}", amount.trim_start())
                    };
                    format!("{region}{} {} {}", expr.trim(), d.text, marked)
                }
                None => format!("{region}{} {}", expr.trim(), d.text),
            });
        }
    }
    out
}

/// 一行玩法声明：只有玩法（可带金额），没有号码。
#[derive(Clone)]
struct DeclPlay {
    /// 原文里的玩法写法（如「特串」），后面重新解析时仍按用户设置识别。
    text: String,
    /// 这个玩法自己的金额写法（如「各1」）；没写就是 `None`。
    amount: Option<String>,
    /// 这一行声明里写的地区（规范单字，如「港」）；没写就是空串。
    region: String,
}

/// 解析一行纯「玩法 / 玩法+金额」声明；含号码时返回 `None`。
fn parse_decl_line(line: &str, settings: &KeywordSettings) -> Option<Vec<DeclPlay>> {
    let expanded = expand_ranges(line, settings);
    let (without_region, regions) = strip_regions(&expanded, settings);
    let region: String = regions.iter().map(|r| r.char()).collect();
    let hits = find_play_hits(&without_region, settings);
    if hits.is_empty() {
        return None;
    }
    // 纯玩法声明：去掉全部玩法与紧跟的金额后不能再有号码。
    let (_, has_picks) = pair_stakes_with_hits(&without_region, &hits, settings);
    if has_picks {
        return None;
    }
    let mut out = Vec::with_capacity(hits.len());
    for (i, h) in hits.iter().enumerate() {
        // 这个玩法后面、下一个玩法之前的片段：声明行里它只能是金额。
        let seg_end = hits
            .get(i + 1)
            .map(|n| n.start)
            .unwrap_or(without_region.len());
        let seg = without_region.get(h.end..seg_end).unwrap_or("");
        let (stakes, _) = extract_stakes(seg, settings, &[], true);
        // 从片段开头截到金额末尾：保留「每组 / 各 / 元」这类修饰词与后缀。
        let amount = stakes
            .first()
            .and_then(|s| seg.get(..s.end))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.push(DeclPlay {
            text: without_region[h.start..h.end].to_string(),
            amount,
            region: region.clone(),
        });
    }
    Some(out)
}

/// 是否是「裸表达式」：有号码，但没有玩法、也没有金额。
fn is_bare_expression(line: &str, settings: &KeywordSettings) -> bool {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    if !find_play_hits(&without_region, settings).is_empty() {
        return false;
    }
    let (stakes, _) = extract_stakes(&without_region, settings, &[], false);
    if !stakes.is_empty() {
        return false;
    }
    line_has_picks(&without_region, settings)
}

/// 一行是不是单独一个 1–49 的号码（前后只有空白）。
fn line_is_single_number(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return false;
    }
    if !t[digits.len()..].trim().is_empty() {
        return false;
    }
    digits
        .parse::<u32>()
        .is_ok_and(|n| (1..=49).contains(&n))
}

/// 换行符角色推断：一段里如果只有**连续多行单个号码**，其它行都是
/// 玩法 / 金额声明，那么换行实际上是号码分隔符（`11↵27↵43`），
/// 先把这几行合并成 `11,27,43`，避免被当成三笔单号注单。
///
/// 只处理「恰好一段连续单号行」的简单情况；夹着别的号码行、或有多段
/// 单号行的，保持原样，交给逐行/段落逻辑。
fn merge_single_number_lines(
    lines: Vec<String>,
    settings: &KeywordSettings,
) -> Vec<String> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0;
    while idx < lines.len() {
        if line_is_single_number(&lines[idx]) {
            let start = idx;
            while idx < lines.len() && line_is_single_number(&lines[idx]) {
                idx += 1;
            }
            runs.push((start, idx));
        } else {
            // 其它行只能是纯玩法 / 纯金额声明，否则不合并。
            if line_has_picks(&lines[idx], settings) {
                return lines;
            }
            idx += 1;
        }
    }
    if runs.len() != 1 {
        return lines;
    }
    let (start, end) = runs[0];
    if end - start < 2 {
        return lines;
    }
    // 只有本段确实写了玩法或金额时才认为「一行一个号」是同一注；
    // 否则保持原样，避免把一堆裸号码强行并成一注。
    let has_bet_context = lines.iter().any(|l| {
        !find_play_hits(l, settings).is_empty()
            || line_has_explicit_stake(l, settings)
    });
    if !has_bet_context {
        return lines;
    }
    let mut joined = lines[start..end]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(",");
    let mut end = end;
    // 紧接着的「各5 / 共10」金额行直接拼到号码后面，形成完整一行。
    if let Some(next) = lines.get(end) {
        if !line_has_picks(next, settings)
            && find_play_hits(next, settings).is_empty()
            && line_has_explicit_stake(next, settings)
        {
            joined.push_str(next.trim());
            end += 1;
        }
    }
    let mut out = lines[..start].to_vec();
    out.push(joined);
    out.extend_from_slice(&lines[end..]);
    out
}

/// 「一个玩法 + 多组 `号码=金额`」的写法：
/// `三中三17.23.49=1  5.37.23=1  6.17.49=1 …`
///
/// 这类写法里玩法只写一次，后面每组都自己带金额、用空格隔开。按空格拆成
/// 多行、每行补上玩法再交给正常流程，避免把十组号码并成一注复式。
fn split_single_play_amount_groups(
    line: &str,
    settings: &KeywordSettings,
) -> Option<Vec<String>> {
    let hits = find_play_hits(line, settings);
    if hits.len() != 1 {
        return None;
    }
    let play = &hits[0];
    // 玩法前面只能是地区词 / 空白，不能有昵称或其它内容。
    let (prefix_rest, _) = strip_regions(&line[..play.start], settings);
    let prefix_picks = strip_all_play_keywords(&prefix_rest, settings);
    if !normalize_content(&apply_variants(&prefix_picks, settings)).is_empty() {
        return None;
    }
    let rest = line[play.end..].trim();
    if rest.is_empty() {
        return None;
    }
    let groups: Vec<&str> = rest.split_whitespace().collect();
    if groups.len() < 2 {
        return None;
    }
    // 每一段都必须是「号码 + 自己的金额」，否则交给原流程（可能是空格分隔号码）。
    for group in &groups {
        let (stakes, cleaned) = extract_stakes(group, settings, &[], false);
        if stakes.len() != 1 {
            return None;
        }
        let picks = strip_all_play_keywords(&cleaned, settings);
        if normalize_content(&apply_variants(&picks, settings)).is_empty() {
            return None;
        }
    }
    let prefix = line[..play.start].trim();
    let play_word = &line[play.start..play.end];
    Some(
        groups
            .into_iter()
            .map(|group| {
                let mut out = String::new();
                if !prefix.is_empty() {
                    out.push_str(prefix);
                    out.push(' ');
                }
                out.push_str(play_word);
                out.push(' ');
                out.push_str(group);
                out
            })
            .collect(),
    )
}

/// 一行里多个地区各写自己的金额：`香港特串45拖龙各10，门各5`。
///
/// 拆成「每个地区一行」，后面的「地区 + 金额」段复用前面号码段的内容：
/// `香港特串45拖龙各10` + `澳 特串45拖龙各5`。
/// 只有逗号/顿号/分号切出来的尾段**同时满足**「一个地区 + 没有号码/玩法 + 显式金额」
/// 时才拆，避免误伤普通的逗号分组。
fn split_region_stake_segments(line: &str, settings: &KeywordSettings) -> Option<Vec<String>> {
    let is_sep = |c: char| matches!(c, '，' | '、' | '；' | ';');
    if !line.chars().any(is_sep) {
        return None;
    }
    // 整行至少出现两个不同地区才可能有「每个地区各写金额」。
    if line_regions(line, settings).len() < 2 {
        return None;
    }
    let segs: Vec<&str> = line
        .split(is_sep)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 2 {
        return None;
    }

    let mut out: Vec<String> = Vec::new();
    // 最近一段「带号码的内容」，供后面的地区金额段复用。
    let mut content: Option<String> = None;
    let mut changed = false;
    for seg in segs {
        let regions = line_regions(seg, settings);
        let has_picks = line_has_picks(seg, settings);
        let has_play = !find_play_hits(seg, settings).is_empty();
        let (rest, _) = strip_regions(seg, settings);
        let (stakes, _) = extract_stakes(&rest, settings, &find_play_hits(&rest, settings), false);
        let explicit_stake = stakes
            .iter()
            .any(|h| !matches!(h.stake.kind, StakeKind::Guessed));

        // 「地区 + 金额」尾段：复用前面的号码内容，生成该地区自己的一行。
        if regions.len() == 1 && !has_picks && !has_play && explicit_stake {
            let Some(content) = content.clone() else {
                return None;
            };
            let stake_text = rest.trim();
            if stake_text.is_empty() {
                return None;
            }
            out.push(format!("{} {} {}", regions[0].char(), content, stake_text));
            changed = true;
            continue;
        }

        if has_picks {
            let (without_region, _) = strip_regions(seg, settings);
            let (_, without_stake) = extract_stakes(
                &without_region,
                settings,
                &find_play_hits(&without_region, settings),
                false,
            );
            content = Some(without_stake.trim().to_string());
        }
        out.push(seg.to_string());
    }
    changed.then_some(out)
}

/// 段尾一行同时写了号码 + 多个玩法 + 金额（`7.2.11二中二三中三各10澳门`）：
/// 本段前面只写号码、没有玩法和金额的行，都补上这一行的「玩法 + 金额 + 地区」后缀，
/// 让它们按相同的多个玩法各出一注。
fn expand_trailing_complete_multi_play(
    lines: Vec<String>,
    settings: &KeywordSettings,
) -> Vec<String> {
    let Some(last_idx) = lines.iter().rposition(|l| !l.trim().is_empty()) else {
        return lines;
    };
    let last = lines[last_idx].clone();
    let expanded = expand_ranges(&last, settings);
    let hits = find_play_hits(&expanded, settings);
    if hits.len() < 2 || !line_has_picks(&expanded, settings) {
        return lines;
    }
    // 只认「号码在前、玩法 / 金额 / 地区在后」的完整写法；纯玩法声明交给
    // expand_trailing_play_blocks。
    let first_start = hits
        .iter()
        .map(|h| h.start)
        .min()
        .unwrap_or(expanded.len());
    if !line_has_picks(&expanded[..first_start], settings) {
        return lines;
    }
    let suffix = &expanded[first_start..];
    if suffix.trim().is_empty() {
        return lines;
    }

    let mut out = lines;
    for line in out.iter_mut().take(last_idx) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !line_has_picks(trimmed, settings) {
            continue;
        }
        // 自己写了玩法或金额的行不动，只补「纯号码」行。
        if !find_play_hits(trimmed, settings).is_empty()
            || line_has_explicit_stake(trimmed, settings)
            || !content_is_plain_numbers(trimmed, settings)
            // 自己写了地区的行不补后缀，避免把尾行的地区也带进来变成两地各出一注。
            || !line_regions(trimmed, settings).is_empty()
        {
            continue;
        }
        // 行里有大于 49 的独立数字（`1.2.3 50` 的 50）时，它多半是金额，不能当纯号码补玩法。
        if number_runs(trimmed)
            .iter()
            .any(|&(_, _, value, cn)| cn || value > 49.0)
        {
            continue;
        }
        *line = format!("{trimmed}{suffix}");
    }
    out
}

/// 「地区 + 金额」单独一行、整行没有号码和玩法（`澳门各2`）：沿用本段上面
/// 最近一行有号码的表达式，按该地区各出一份。返回 `true`。
///
/// 例：`香港 02.26.35.38.44三中三二中二特碰各3` 下一行写 `澳门各2`，
/// 第二行会改写成 `澳 02.26.35.38.44三中三二中二特碰 各2`。
fn region_amount_only_line(line: &str, settings: &KeywordSettings) -> bool {
    let expanded = expand_ranges(line, settings);
    let (without_region, regions) = strip_regions(&expanded, settings);
    if regions.is_empty() {
        return false;
    }
    if !find_play_hits(&without_region, settings).is_empty() {
        return false;
    }
    let (stakes, cleaned) = extract_stakes(&without_region, settings, &[], false);
    if stakes.is_empty() {
        return false;
    }
    // 「共 / 总共」是总额：它是整注（或整段）的总金额，不是这个地区单独的
    // 每注金额，不能展开成再出一份（否则同一注会重复）。
    if stakes
        .iter()
        .any(|h| matches!(h.stake.kind, StakeKind::Total))
    {
        return false;
    }
    let picks = strip_all_play_keywords(&cleaned, settings);
    normalize_content(&apply_variants(&picks, settings)).is_empty()
}

/// 把「地区 + 金额」单独成行的内容展开成完整表达式（见 [`region_amount_only_line`]）。
fn expand_region_amount_lines(
    lines: Vec<String>,
    settings: &KeywordSettings,
) -> Vec<String> {
    let region_amount: Vec<bool> = lines
        .iter()
        .map(|l| region_amount_only_line(l, settings))
        .collect();
    if !region_amount.iter().any(|&b| b) {
        return lines;
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        if !region_amount[idx] {
            out.push(line.clone());
            continue;
        }
        // 来源：本段上面最近一行有号码、且自己不是「地区 + 金额」行。
        let Some(src_idx) = (0..idx)
            .rev()
            .find(|&i| !region_amount[i] && line_has_picks(&lines[i], settings))
        else {
            out.push(line.clone());
            continue;
        };
        let (without_region, regions) = strip_regions(line, settings);
        let stake_text = without_region
            .trim_matches(|c: char| c.is_whitespace() || is_separator(c));
        let (src_without_region, _) = strip_regions(&lines[src_idx], settings);
        let (_, src_content) = extract_stakes(
            &src_without_region,
            settings,
            &find_play_hits(&src_without_region, settings),
            false,
        );
        let region_text: String = regions.iter().map(|r| r.char()).collect::<Vec<_>>().join("，");
        if stake_text.is_empty() || !line_has_picks(&src_content, settings) {
            out.push(line.clone());
            continue;
        }
        out.push(format!(
            "{} {} {}",
            region_text,
            src_content.trim(),
            stake_text
        ));
    }
    out
}

/// 去掉输入法夹带的不可见字符（变体选择符、零宽字符）。
///
/// `X️` 实际是 `X` + U+FE0F：留着会让它和关键词里的「X」对不上，
/// 还会被当成多余符号参与分隔符判断。
///
/// emoji 后面的变体选择符要保留（`🀄️` 是关键词「三🀄️三」的一部分）。
fn strip_invisible_marks(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut prev: Option<char> = None;
    for c in line.chars() {
        if matches!(c, '\u{fe0e}' | '\u{fe0f}') {
            // emoji（码位 ≥ U+1F000）后面的选择符属于 emoji 本身，保留。
            if prev.map_or(true, |p| (p as u32) < 0x1F000) {
                continue;
            }
        }
        if matches!(
            c,
            '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}'
        ) {
            continue;
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// 去掉一行末尾的「行尾忽略词」（可连续去掉多个）。优先级最高：
/// 在替换词、金额归一、玩法识别之前就处理，剩下的内容再走正常流程。
fn strip_line_tail_words(line: &str, settings: &KeywordSettings) -> String {
    let mut text = line.trim_end().to_string();
    loop {
        let Some(word) = settings
            .get(Field::LineTailIgnore)
            .iter()
            .filter(|w| !w.is_empty() && text.ends_with(w.as_str()))
            // 同时命中时取最长的词，避免短词把长词截成半截。
            .max_by_key(|w| w.chars().count())
        else {
            break;
        };
        let cut = text.len() - word.len();
        text.truncate(cut);
        text = text.trim_end().to_string();
    }
    text
}

/// `29-300`：横线（`- － — –`）后面是超过 49 的数字，只能是金额，不可能是号码
/// 区间。这种写法本身就是「号码-金额」，不用再提示确认。
fn dash_big_amount(line: &str) -> bool {
    let runs = number_runs(line);
    runs.windows(2).any(|w| {
        let (_, prev_end, _, _) = w[0];
        let (next_start, next_end, _, _) = w[1];
        let gap = line[prev_end..next_start].trim();
        matches!(gap, "-" | "－" | "—" | "–")
            && line[next_start..next_end]
                .trim()
                .parse::<u32>()
                .is_ok_and(|n| n > 49)
    })
}

/// 行尾括号里只有一个超过 49 的数字（`龙平1000(5000)`、`三中三 01,02,03（600）`）：
/// 这是整单总额 / 备注，不是号码，也不是本行金额。括号里的数字如果参与金额识别，
/// 就会把前面真正的金额（1000）顶掉。返回去掉该括号后的行。
fn strip_trailing_paren_note(line: &str) -> String {
    let trimmed = line.trim_end();
    let Some(close) = trimmed.chars().next_back() else {
        return line.to_string();
    };
    let open = match close {
        ')' => '(',
        '）' => '（',
        ']' => '[',
        '】' => '【',
        _ => return line.to_string(),
    };
    let Some(open_idx) = trimmed.rfind(open) else {
        return line.to_string();
    };
    let inner_start = open_idx + open.len_utf8();
    let inner_end = trimmed.len() - close.len_utf8();
    if inner_end < inner_start {
        return line.to_string();
    }
    let inner = trimmed[inner_start..inner_end].trim();
    // 括号里再套括号（`（12-37）` 这类号码组也走不到这里）时不处理。
    if inner.is_empty() || inner.contains(close) {
        return line.to_string();
    }
    let Ok(n) = inner.parse::<u32>() else {
        return line.to_string();
    };
    if n <= 49 {
        return line.to_string();
    }
    trimmed[..open_idx].trim_end().to_string()
}

fn prepare_lines(
    raw: &str,
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
) -> (Vec<String>, Vec<String>, Vec<f64>) {
    let lines: Vec<String> = raw
        .split('\n')
        .map(strip_invisible_marks)
        .map(|line| strip_line_tail_words(&line, settings))
        .map(|line| strip_trailing_paren_note(&line))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut doubts: Vec<String> = Vec::new();
    // 行内附带写的汇总金额（`各210，共420` 里的 420），供事后对账。
    let mut inline_totals: Vec<f64> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let mut j = i;
        while j < lines.len() && !lines[j].trim().is_empty() {
            j += 1;
        }
        let paragraph_no = i + 1;
        // 先判断换行是不是号码分隔符（一行一个号），是就先并成一行。
        let paragraph = merge_single_number_lines(
            lines[i..j].iter().map(|s| s.to_string()).collect(),
            settings,
        );
        // 组合玩法分组：号码间隔符动态取「前两个数字之间的符号」（`×`、`.`、
        // `/`…都行），其余符号 / 空白当分块符。整段只有一种组合玩法时用整段的
        // 档位（号码行可以不带玩法词）；段落混了别的玩法时，逐行用这一行自己的
        // 组合档位，避免被「替换词」换成「拖」后并成一个号码池。
        let paragraph_combo = paragraph_single_combo_kind(&paragraph, settings, replacements);
        let mut split_lines: Vec<String> = Vec::new();
        for raw in &paragraph {
            let size = match paragraph_combo {
                Some(PlayKind::Combo(n)) => Some(n),
                _ => line_single_combo_kind(raw, settings, replacements).and_then(|kind| {
                    match kind {
                        PlayKind::Combo(n) => Some(n),
                        _ => None,
                    }
                }),
            };
            let Some(size) = size else {
                split_lines.push(raw.clone());
                continue;
            };
            let (mut pieces, combo_doubts) = combo_split_line(raw, settings, size);
            append_source_stake_to_pieces(&mut pieces, raw, settings);
            // 写了「号码×号码」的，两两成组意图明确，不提示多组确认。
            if pieces.len() > 1 && !has_pair_marker(raw) {
                doubts.push(format!(
                    "第 {paragraph_no} 行：号码被识别为多组，已按「每组各出一注」处理；若实际是复式号码池，注数会完全不同，请确认是复式还是多组。"
                ));
            }
            for msg in combo_doubts {
                doubts.push(format!("第 {paragraph_no} 行：{msg}"));
            }
            split_lines.extend(pieces);
        }
        let paragraph = split_lines;
        let mut transformed: Vec<String> = Vec::new();
        for (raw_idx, raw_line) in paragraph.iter().enumerate() {
            let replaced = crate::replacements::apply(raw_line, replacements);
            // 用户配置的金额后缀先统一成「元」：多字后缀 / 含地区词的后缀
            // 不会干扰后面的地区剥离和分组切分。
            let replaced = normalize_stake_suffix_words(&replaced, settings);
            // `包 1,2,3 1000`：每组总额关键词在前、金额在最后，先搬到金额前，
            // 否则 `包1` 会被当成 1 号这一组的金额、后面的号码全被拆散。
            let replaced = move_leading_per_group_keyword(&replaced, settings);
            // `100包虎`：金额写在「每组总额」关键词前面时，改写成「虎包100」。
            let replaced = move_post_amount_per_group_keyword(&replaced, settings);
            let cleaned = strip_group_counts(replaced.trim(), settings);
            if cleaned.trim().is_empty() {
                continue;
            }
            // 手写的「十」「二」当加号 / 等号用：`3十31二10` → `3+31=10`。
            let cleaned = mark_plus_ten(&cleaned, settings);
            let cleaned = mark_equals_two(&cleaned, settings);
            // 连肖 / 连尾紧贴的裸数字是每注金额（`四冲10共50` → `四冲各10共50`）。
            let cleaned = mark_lian_stake(&cleaned, settings);
            // `---` 是两笔注单的分隔符，先换成内部占位符，避免被当成号码间隔。
            let cleaned = mark_dash_blocks(&cleaned);
            // `#…………` 同样是两笔注单的分隔写法。
            let cleaned = mark_hash_blocks(&cleaned, settings);
            // 不论玩法类型：同一行里数字之间的分隔符不一致就存疑。
            // 放在括号归一之前，`【…】【…】` 这种明确分组不会被误判。
            if let Some(syms) = number_separators_inconsistent(&cleaned, settings) {
                doubts.push(format!(
                    "第 {paragraph_no} 段第 {} 行：数字之间的分隔符不一致（{syms}）；请统一写法，避免号码 / 金额漏识别。",
                    raw_idx + 1
                ));
            }
            // 多个地区各自写自己的金额（`香港特串45拖龙各10，门各5`）：
            // 按地区拆成多行，后面的「地区+金额」段复用前面号码段的内容。
            if let Some(lines) = split_region_stake_segments(&cleaned, settings) {
                for line in lines {
                    let normalized = normalize_group_separators(&line);
                    let (line, totals) = strip_summary_totals(&normalized, settings);
                    inline_totals.extend(totals);
                    transformed.push(line);
                }
                continue;
            }
            // 一个玩法后面跟着多组「号码=金额」（空格隔开）：先拆成多行，
            // 每行补上玩法，再按正常单注处理。
            if let Some(lines) = split_single_play_amount_groups(&cleaned, settings) {
                for line in lines {
                    let normalized = normalize_group_separators(&line);
                    let (line, totals) = strip_summary_totals(&normalized, settings);
                    inline_totals.extend(totals);
                    transformed.push(line);
                }
                continue;
            }
            // 整行是一笔完整投注时，`。` 等符号只是号码分隔符，不按块拆。
            if line_is_single_bet(&cleaned, settings) {
                let normalized = normalize_group_separators(&cleaned);
                let (line, totals) = strip_summary_totals(&normalized, settings);
                inline_totals.extend(totals);
                transformed.push(line);
                continue;
            }
            // `。`、`；`、点号既可能是号码间隔符，也可能是备注分块符：
            // 用「数字相邻统计 + 解析质量打分」推断这一行的号码分隔符。
            let inference = infer_number_separator(&cleaned, settings);
            if let Some(msg) = &inference.doubt {
                doubts.push(format!("第 {paragraph_no} 行：{msg}"));
            }
            let (num_sep, num_sep_count) = (inference.sep, inference.count);
            // 合并只在同一行切出的块之间进行；换行是独立的一行。
            let mut line_parts: Vec<String> = Vec::new();
            let (block_parts, block_seps) =
                split_note_blocks(&cleaned, num_sep, num_sep_count, settings);
            // 有符号被当成「分块符」切了这一行：提示是哪个符号，交人工确认。
            for sep in block_seps {
                let msg = format!(
                    "第 {paragraph_no} 行：把「{sep}」当成了分块符（备注分隔符）把这一行拆成多笔；请确认该符号确实是分隔注单用的，而不是号码或备注的一部分。"
                );
                if !doubts.contains(&msg) {
                    doubts.push(msg);
                }
            }
            for part in block_parts {
                let cleaned = strip_group_counts(part.trim(), settings);
                let cleaned = normalize_group_separators(&cleaned);
                if cleaned.trim().is_empty() {
                    continue;
                }
                // 只有标点 / 分隔符的块（行末 `...`、`..` 切出来的空块）直接丢掉，
                // 否则它会在两行之间插出一条空行，打断后面「只写玩法」行的合并。
                if !has_content(&cleaned) {
                    continue;
                }
                let (part, stripped_totals) =
                    strip_summary_totals(&cleaned, settings);
                inline_totals.extend(stripped_totals);
                let has_picks = line_has_picks(&part, settings);
                // 「。=30」/「。每组10」这种只有金额、没有号码也没有玩法的块：
                // 前一块已经写了每注金额时，它只是汇总（校验用），丢掉。
                if !has_picks
                    && line_has_explicit_stake(&part, settings)
                    && find_play_hits(&part, settings).is_empty()
                    && line_parts.last().is_some_and(|last| {
                        line_has_picks(last, settings)
                            && line_has_explicit_stake(last, settings)
                    })
                {
                    // 丢掉前先记下总额（`各210，共420` 的 420），供和明细对账。
                    let (summary_hits, _) =
                        extract_stakes(&part, settings, &[], false);
                    for h in summary_hits {
                        if matches!(h.stake.kind, StakeKind::Total) {
                            inline_totals.push(h.stake.amount);
                        }
                    }
                    continue;
                }
                // 没有号码、但写了玩法和金额的块（`二中二，每组十块`）是对前一块
                // 号码的追加投注，并回前一块处理；纯玩法头行不合并。
                let append_to_prev = !has_picks
                    && line_has_explicit_stake(&part, settings)
                    && line_parts
                        .last()
                        .is_some_and(|last| line_has_picks(last, settings));
                if append_to_prev {
                    let last = line_parts.last_mut().unwrap();
                    last.push('，');
                    last.push_str(&part);
                } else {
                    line_parts.push(part);
                }
            }
            transformed.extend(line_parts);
        }
        // 多个裸表达式 + 末尾多个玩法/金额声明：先发散成完整的「表达式 玩法 金额」
        // 行，避免声明行被 merge_trailing_play_lines 只并到最后一个表达式上。
        let transformed = expand_trailing_play_blocks(transformed, settings);
        let transformed = merge_trailing_play_lines(transformed, settings);
        // 段尾一行写了号码 + 多个玩法 + 金额（`7.2.11二中二三中三各10澳门`）：
        // 前面只写号码、没写玩法/金额的行，都补上这一行的玩法后缀。
        let transformed = expand_trailing_complete_multi_play(transformed, settings);
        // 「地区 + 金额」单独一行、后面没有号码和玩法（`澳门各2`）：沿用本段
        // 上面最近一行有号码的表达式，按该地区各出一份。
        let mut transformed = expand_region_amount_lines(transformed, settings);
        let all_special = transformed
            .iter()
            .all(|l| line_is_all_special(l, settings));
        // 整段都是「号码.金额」且金额列有 >49 的锚点：把点号改写成显式金额。
        // 否则 `11.40` 会被 number_runs 当成小数 11.4 丢掉。
        if all_special && dotted_amount_paragraph(&transformed, settings) {
            let prefix = settings
                .get(Field::StakePrefix)
                .iter()
                .find(|k| !k.is_empty())
                .cloned()
                .unwrap_or_else(|| "各".to_string());
            for line in &mut transformed {
                // 行尾的点号只是分隔符，先去掉再找「号码.金额」中间那个点；
                // 从右往左找，避免把行首装饰性的 `.` 当成金额分隔点。
                let end = line
                    .trim_end_matches(|c: char| c.is_whitespace() || is_separator(c))
                    .len();
                if let Some((pos, ch)) = line[..end]
                    .char_indices()
                    .rev()
                    .find(|(_, c)| matches!(c, '.' | '．'))
                {
                    let before = line[..pos].trim_end();
                    let after = line[pos + ch.len_utf8()..].trim_start();
                    *line = format!("{before} {prefix}{after}");
                }
            }
        }
        // 全特码段里「一个属性词 / 生肖 + 一个数字」（`虎40`）按「各包」处理，
        // 改写成 `虎各包40`；后面的符号因此成为分块符。
        if all_special {
            for line in &mut transformed {
                *line = rewrite_special_bare_group_stakes(line, settings);
            }
        }
        // 全特码段必须每行都写「投注金额相关词」，某行没写就存疑。
        // 段里别处（尤其末尾行 `各5元`）写了金额：没写的行沿用它，不改行；
        // 整段都没有金额词时，才把每行行末最后一个数字当金额。
        if all_special {
            let mut any_word = false;
            let mut missing: Vec<usize> = Vec::new();
            for (idx, line) in transformed.iter().enumerate() {
                let has_word = line_has_stake_word(line, settings) || dash_big_amount(line);
                if has_word {
                    any_word = true;
                }
                if !line_has_picks(line, settings) {
                    continue;
                }
                if !has_word {
                    missing.push(idx);
                }
            }
            if !missing.is_empty() {
                if any_word {
                    for idx in missing {
                        doubts.push(format!(
                            "第 {paragraph_no} 段第 {} 行：这一行没有写投注金额相关词（各 / 元 / 共 / 包…），已沿用段里的金额；请确认该行金额是否正确。",
                            idx + 1
                        ));
                    }
                } else {
                    for idx in &missing {
                        if let Some((rewritten, _)) =
                            rewrite_trailing_number_as_stake(&transformed[*idx], settings)
                        {
                            transformed[*idx] = rewritten;
                        }
                    }
                    doubts.push(format!(
                        "第 {paragraph_no} 段：整段都没有出现投注金额相关词（各 / 元 / 共 / 包…），已按每行最后一个数字作为金额；请确认。"
                    ));
                }
            }
        }
        for line in &transformed {
            // 全特码段里并排写的「号码/金额」对子（`10/50 20/60`）先按组断行，
            // 否则整行只会认最后一组的金额，前面的金额会丢。
            let pair_lines = if all_special {
                split_special_amount_pairs(line, settings)
            } else {
                vec![line.clone()]
            };
            for line in pair_lines {
                if all_special {
                    let chunks = split_after_stakes(&line, settings);
                    if chunks.len() > 1 {
                        out.extend(chunks);
                        continue;
                    }
                }
                out.push(line);
            }
        }
        i = j;
        if i < lines.len() {
            out.push(String::new());
            i += 1;
        }
    }
    (out, doubts, inline_totals)
}

/// 号码行写在玩法行前面时（如三行：尾数列表 / 生肖列表 / 「三中三各1」），
/// 取段落里第一行「只写玩法、没写号码」的玩法，作为本段内容行的默认玩法。
/// 本段里作为「玩法头」的那一行：返回 (玩法名, 类型, 是否复式, 相对行下标)。
///
/// 空行是段落边界：玩法只在**本段内**向后找，不能跨空行借用下一段的玩法。
fn find_paragraph_play(
    lines: &[&str],
    settings: &KeywordSettings,
) -> Option<(String, PlayKind, bool, usize)> {
    for (idx, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            break;
        }
        if let Some((name, kind, union)) = play_from_header_line(line, settings) {
            return Some((name, kind, union, idx));
        }
    }
    None
}

/// 一行「玩法头」的玩法：纯玩法行，或号码写在玩法前面、玩法后没有号码。
fn play_from_header_line(
    line: &str,
    settings: &KeywordSettings,
) -> Option<(String, PlayKind, bool)> {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    let h = hits.last()?;
    let (_, cleaned) = extract_stakes(&without_region, settings, &hits, false);
    let picks = strip_all_play_keywords(&cleaned, settings);
    let content = normalize_content(&apply_variants(&picks, settings));
    let union = without_region.contains("复式");
    if content.is_empty() {
        // 纯玩法行。
        return Some((h.name.to_string(), h.kind, union));
    }
    // 玩法写在号码后面、且玩法之后没有号码（`0尾/蛇 每组各30，特碰每组各5`）：
    // 这个玩法是对前面号码的追加投注，也可以给本段更前面的内容行兜底。
    let before = &without_region[..h.start];
    let after = &without_region[h.end..];
    let (_, after_cleaned) = extract_stakes(after, settings, &[], false);
    let after_picks = strip_all_play_keywords(&after_cleaned, settings);
    if line_has_picks(before, settings)
        && normalize_content(&apply_variants(&after_picks, settings)).is_empty()
    {
        return Some((h.name.to_string(), h.kind, union));
    }
    None
}

/// 行末追加玩法（号码在前、玩法与金额在后，如 `0尾/蛇 每组各30，特碰每组各5`）
/// 的那笔金额：它可以给本段其它没写金额的内容行共用。
fn trailing_play_stake(line: &str, settings: &KeywordSettings) -> Option<Stake> {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    let h = hits.last()?;
    let before = &without_region[..h.start];
    if !line_has_picks(before, settings) {
        return None;
    }
    // 只认「号码 + 前一块，追加玩法 金额」的合并写法：玩法前面必须有逗号。
    // 普通的一行「号码 玩法 金额」由本行自己的金额处理，不能当段落共享金额。
    let before_trimmed = before.trim_end();
    if !before_trimmed.ends_with('，') && !before_trimmed.ends_with(',') {
        return None;
    }
    let after = &without_region[h.end..];
    let (stakes, cleaned) = extract_stakes(after, settings, &[], false);
    let rest = strip_all_play_keywords(&cleaned, settings);
    if !normalize_content(&apply_variants(&rest, settings)).is_empty() {
        return None;
    }
    stakes.last().map(|s| s.stake)
}

/// 段落后面那行「玩法头」自己写的显式金额（`45三中三各5` 的 5）。
/// 前面的号码行只写号码、继承这行玩法时，金额也跟着它走。
fn header_play_stake(line: &str, settings: &KeywordSettings) -> Option<Stake> {
    let expanded = expand_ranges(line, settings);
    let (without_region, _) = strip_regions(&expanded, settings);
    let hits = find_play_hits(&without_region, settings);
    let (stakes, _) = extract_stakes(&without_region, settings, &hits, false);
    stakes.last().map(|h| h.stake)
}

fn find_paragraph_stake(lines: &[&str], settings: &KeywordSettings) -> Option<Stake> {
    let mut found: Option<Stake> = None;
    let mut fallback: Option<Stake> = None;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            break;
        }
        let expanded = expand_ranges(line, settings);
        let (without_region, _) = strip_regions(&expanded, settings);
        if !has_content(&without_region) {
            continue;
        }
        let hits = find_play_hits(&without_region, settings);
        let (stakes, cleaned) = extract_stakes(&without_region, settings, &hits, false);
        let picks = strip_all_play_keywords(&cleaned, settings);
        let content = normalize_content(&apply_variants(&picks, settings));
            // 行末追加玩法的金额，可作为本段无金额内容行的共用金额。
        if let Some(st) = trailing_play_stake(line, settings) {
            fallback = Some(st);
        }
        if !content.is_empty() {
            // 有号码的行：写了点法时，金额是它自己的；没写玩法时，
            // 金额可以给同段其它没写金额的号码行共用（金额写在后面也认）。
            if hits.is_empty() {
                if let Some(h) = stakes.last() {
                    fallback = Some(h.stake);
                }
            } else if let Some(h) = stakes.iter().rev().find(|h| {
                matches!(h.stake.kind, StakeKind::PerBet | StakeKind::PerGroup)
            }) {
                // 本行写了玩法 + 每注金额（`特碰 35,…各3`）：同段没写金额的
                // 其它号码行可以沿用它，避免把行末号码猜成金额。
                // 总额（共 / 总计）不往外借，否则会被当成每注金额。
                fallback = Some(h.stake);
            }
            continue;
        }
        // 只有金额、没有号码的行优先作为整段金额。
        // 一行里出现多个金额、或带 `+` 的算术汇总（`计:150+230=380`）是校验，
        // 不是整段共享金额，否则会把这个总数套到前面每一行上。
        if stakes.len() == 1 && !line.contains('+') {
            let next = stakes[0].stake;
            // 「各 / 每」写的是每个号码的钱；后面的「计 / 共 / 总计」是整段
            // 总额（校验用），不能反过来覆盖已经写明的每注金额。例：
            //   1-2-3-4
            //   各40
            //   计960        ← 960 = 24 个号 × 40，不是每行 960
            let keep_explicit = matches!(next.kind, StakeKind::Total)
                && found.is_some_and(|s| matches!(s.kind, StakeKind::PerBet | StakeKind::PerGroup));
            if !keep_explicit {
                found = Some(next);
            }
        }
    }
    found.or(fallback)
}

/// 特码号码行没写金额时，往下找本段里**最近一行**明确写的每注 / 每组金额。
///
/// 用户 2026-12-03 定：`特码号码行没有明确写金额，则沿用下面最近的金额`。
/// 只认「同一行有号码、并且明确写了每注 / 每组金额」的行：
/// - 单独的总额行（`共100`）不是每注金额，不借；
/// - 行末裸数字猜出来的金额（Guessed）不算明确写了金额，不借。
fn nearest_stake_below(lines: &[&str], settings: &KeywordSettings) -> Option<Stake> {
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            break;
        }
        let expanded = expand_ranges(line, settings);
        let (without_region, _) = strip_regions(&expanded, settings);
        if !has_content(&without_region) {
            continue;
        }
        let hits = find_play_hits(&without_region, settings);
        let (stakes, cleaned) = extract_stakes(&without_region, settings, &hits, false);
        let picks = strip_all_play_keywords(&cleaned, settings);
        let content = normalize_content(&apply_variants(&picks, settings));
        if content.is_empty() {
            // 单独一行只写金额（`各10`）：它本身就是每注 / 每组金额，可以给
            // 上面的号码行沿用；总额（`共100`）不是每注金额，不借。
            if stakes.len() == 1
                && !line.contains('+')
                && matches!(
                    stakes[0].stake.kind,
                    StakeKind::PerBet | StakeKind::PerGroup
                )
            {
                return Some(stakes[0].stake);
            }
            continue;
        }
        if let Some(h) = stakes
            .iter()
            .rev()
            .find(|h| matches!(h.stake.kind, StakeKind::PerBet | StakeKind::PerGroup))
        {
            return Some(h.stake);
        }
    }
    None
}

/// 「生肖 / 尾数 + 行末裸数字」的写法（`鸡猪蛇鼠猴10`、`0尾1尾10`）：
/// 前面没有任何其它裸数字，行末这个数字只能是金额。
/// 有其它号码时（`9-19-42`）不适用，交给段落金额兜底。
fn line_has_only_trailing_amount(line: &str, settings: &KeywordSettings) -> bool {
    let runs = number_runs(line);
    let Some(&(start, end, _, cn)) = runs.last() else {
        return false;
    };
    if cn {
        return false;
    }
    let hits = find_play_hits(line, settings);
    if hits.iter().any(|h| start < h.end && end > h.start) {
        return false;
    }
    let after = line[end..].trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !is_line_end(after) {
        return false;
    }
    // 行末数字之前不能有其它裸露的阿拉伯数字（尾/头记号和玩法词里的不算）。
    let others_ok = runs[..runs.len() - 1].iter().all(|(s, e, _, cn)| {
        *cn
            || hits.iter().any(|h| *s < h.end && *e > h.start)
            || line[*e..].starts_with('尾')
            || line[*e..].starts_with('头')
    });
    if !others_ok {
        return false;
    }
    // 前面必须有生肖或尾数，才算「生肖列 + 金额」。
    let prefix = strip_all_play_keywords(&line[..start], settings);
    let content = normalize_content(&apply_variants(&prefix, settings));
    content
        .split(',')
        .filter(|s| !s.is_empty())
        .any(|t| is_single_zodiac(t) || is_tail_token(t))
}

/// `15.20.25三中三30`：去掉行末数字后，号码刚好凑齐组合档位，
/// 那这个数字只能是金额（即使同段其它行写了金额，也不该把它当第 4 个号码）。
fn trailing_amount_completes_combo(line: &str, settings: &KeywordSettings) -> bool {
    let hits = find_play_hits(line, settings);
    if hits.len() != 1 {
        return false;
    }
    let size = match hits[0].kind {
        PlayKind::Combo(size) => size,
        _ => return false,
    };
    let Some((start, end, _, cn)) = number_runs(line).pop() else {
        return false;
    };
    if cn {
        return false;
    }
    // 数字必须在玩法关键词之后、并且是行尾。
    if hits.iter().any(|h| start < h.end && end > h.start) {
        return false;
    }
    if hits.iter().map(|h| h.end).max().unwrap_or(0) > start {
        return false;
    }
    let after = line[end..]
        .trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !is_line_end(after) {
        return false;
    }
    let mut rest = line.to_string();
    rest.replace_range(start..end, "");
    let (without_region, _) = strip_regions(&rest, settings);
    let rest_hits = find_play_hits(&without_region, settings);
    if rest_hits.len() != 1 {
        return false;
    }
    let (stakes, cleaned) = extract_stakes(&without_region, settings, &rest_hits, false);
    if !stakes.is_empty() {
        return false;
    }
    let picks = strip_all_play_keywords(&cleaned, settings);
    let content = normalize_content(&apply_variants(&picks, settings));
    let tokens: Vec<&str> = content
        .split(',')
        .filter(|t| !t.is_empty())
        .collect();
    tokens.len() == size
        && tokens
            .iter()
            .all(|t| t.chars().all(|c| c.is_ascii_digit()))
}

/// 段落头行写了组合玩法、本行只写号码和行末金额（`12.36.34/20`）：
/// 去掉行末数字后还剩够这个玩法的号码数时，行末数字就是本行每注金额。
///
/// 与参考项目一致：段落里没有任何显式每注金额时（`各10` 之类），号码行自己的
/// 行末数字优先于段落里的「计50 / 合计50」这类总额。
fn trailing_amount_completes_inherited_combo(
    line: &str,
    play: &PlayKind,
    settings: &KeywordSettings,
) -> bool {
    let PlayKind::Combo(size) = play else {
        return false;
    };
    // 本行自己写了玩法的交给 trailing_amount_completes_combo。
    if !find_play_hits(line, settings).is_empty() {
        return false;
    }
    let Some((start, end, _, cn)) = number_runs(line).pop() else {
        return false;
    };
    if cn {
        return false;
    }
    if line[end..].starts_with('尾') || line[end..].starts_with('头') {
        return false;
    }
    let after = line[end..]
        .trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !is_line_end(after) {
        return false;
    }
    let mut rest = line.to_string();
    rest.replace_range(start..end, "");
    let (without_region, _) = strip_regions(&rest, settings);
    let (stakes, cleaned) = extract_stakes(&without_region, settings, &[], false);
    if !stakes.is_empty() {
        return false;
    }
    let picks = strip_all_play_keywords(&cleaned, settings);
    let content = normalize_content(&apply_variants(&picks, settings));
    let mut unique: Vec<&str> = Vec::new();
    for t in content.split(',').filter(|t| !t.is_empty()) {
        if !unique.contains(&t) {
            unique.push(t);
        }
    }
    unique.len() >= *size
        && unique
            .iter()
            .all(|t| t.chars().all(|c| c.is_ascii_digit()))
}

/// 本段里有没有任何一行写了显式每注金额（各 / 每组 / 元 / A 前缀…）。
/// 总额（合计 / 计50）不算：参考项目里号码行行末自己的数字优先于段落总额。
fn paragraph_has_explicit_stake(lines: &[&str], settings: &KeywordSettings) -> bool {
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            break;
        }
        let expanded = expand_ranges(line, settings);
        let (without_region, _) = strip_regions(&expanded, settings);
        let hits = find_play_hits(&without_region, settings);
        let (stakes, _) = extract_stakes(&without_region, settings, &hits, false);
        if stakes
            .iter()
            .any(|h| !matches!(h.stake.kind, StakeKind::Total))
        {
            return true;
        }
    }
    false
}

/// 行末最后一个数字是否大于 49：它不可能是号码，只能是金额。
fn trailing_number_over_49(line: &str) -> bool {
    let Some((_, end, value, cn)) = number_runs(line).pop() else {
        return false;
    };
    if cn || value <= 49.0 {
        return false;
    }
    let after = line[end..].trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    is_line_end(after)
}

/// 转换一段注单原文（不带替换词，供测试使用）。
#[cfg(test)]
pub fn convert(raw: &str, settings: &KeywordSettings) -> ConvertOutput {
    convert_with_replacements(raw, settings, &[])
}

/// 带「替换词」规则的转换：先按规则替换原文，再走正常识别流程。
pub fn convert_with_replacements(
    raw: &str,
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
) -> ConvertOutput {
    convert_with_default_region(raw, settings, replacements, Region::Macau)
}

/// OCR 常把数字 `0` 认成字母 `O`：统一按 `0` 参与转换，但记下行号让注单存疑，
/// 由人工确认到底是 `0` 还是字母。
///
/// 返回（替换后的文本, 存疑原因）。原文本身不改，转换结果按 `0` 计算，
/// 这样既能尽量算出正确的号码 / 金额，又不会在用户没注意时静默当成 `0`。
fn normalize_confusable_o(raw: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(raw.len());
    let mut reasons = Vec::new();
    for (idx, line) in raw.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if line.contains('O') || line.contains('o') {
            reasons.push(format!(
                "第 {} 行：出现字母 O（OCR 常把数字 0 认成 O），当前按数字 0 处理；请确认它是不是 0。",
                idx + 1
            ));
            out.extend(line.chars().map(|c| match c {
                'O' | 'o' => '0',
                _ => c,
            }));
        } else {
            out.push_str(line);
        }
    }
    (out, reasons)
}

/// 「1 0」「3 0」这类写法：一位数 1–4 和后面的 0 之间只隔了空格，很可能是
/// 两位数 10 / 20 / 30 / 40 被空格拆开（OCR 或手写常见）。转换时先并成 `N0`，
/// 但记下行号让注单存疑，由人工确认是否真的应为 N0。
///
/// 只认 1–4：50–90 不是有效号码，`5 0` 不按两位数合并，避免误伤。
fn merge_split_tens(raw: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(raw.len());
    let mut reasons = Vec::new();
    for (idx, line) in raw.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let chars: Vec<char> = line.chars().collect();
        let mut merged: Vec<char> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            // 必须是一段独立的一位数：前面不能紧挨着数字（`21 0` 不是 N0）。
            if matches!(c, '1'..='4') && (i == 0 || !chars[i - 1].is_ascii_digit()) {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                // N 和 0 之间确实有空格，且 0 后面不再接数字（`1 000` 不算）。
                if j > i + 1
                    && j < chars.len()
                    && chars[j] == '0'
                    && !(j + 1 < chars.len() && chars[j + 1].is_ascii_digit())
                {
                    if !merged.contains(&c) {
                        merged.push(c);
                    }
                    out.push(c);
                    out.push('0');
                    i = j + 1;
                    continue;
                }
            }
            out.push(c);
            i += 1;
        }
        if !merged.is_empty() {
            let seen = merged
                .iter()
                .map(|c| format!("「{c} 0」"))
                .collect::<Vec<_>>()
                .join("、");
            let fixed = merged
                .iter()
                .map(|c| format!("「{c}0」"))
                .collect::<Vec<_>>()
                .join("、");
            reasons.push(format!(
                "第 {} 行：{seen}中间只隔了空格，可能是被空格拆开的两位数；当前已按{fixed}处理，请确认。",
                idx + 1
            ));
        }
    }
    (out, reasons)
}

/// 原文里的数字在识别结果里一个都找不到 → 这个数字被丢掉了。
///
/// 只按「结果文本里有没有这串数字」判断（号码是两位补零、金额原样，两种写法都算
/// 命中）。宁可比实际能查到的少报：数字作为别的数字的一部分出现时不报。
fn lost_number_reasons(lines: &[&str], text: &str, settings: &KeywordSettings) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        for (start, end, _, _) in number_runs(line) {
            let digits = line[start..end].trim();
            let Ok(n) = digits.parse::<u32>() else {
                continue;
            };
            // 超过 49 的数字只可能是金额 / 总额，识别时会被拆分（`各包1000`
            // → 每个号码 250），不能按「结果里有没有这串数字」判断。
            if n > 49 {
                continue;
            }
            // 写了金额标记（`各40`、`40元`）的数字是金额，同样会被拆分。
            let before = line[..start]
                .trim_end_matches(|c: char| c.is_whitespace() || is_separator(c));
            if stake_prefix(before, settings).is_some() || stake_suffix(&line[end..], settings).is_some()
            {
                continue;
            }
            // 玩法名字里的数字（`3连肖`、`5不中`、`3中3`）不是号码。
            let next = line[end..].chars().find(|c| !c.is_whitespace());
            let prev = before.chars().next_back();
            if matches!(next, Some('连' | '中' | '不' | '肖' | '尾')) || prev == Some('中') {
                continue;
            }
            // 玩法后面紧跟的裸数字是这张注单的总金额（`三中三40`），会被摊到每注。
            if find_play_hits(before, settings)
                .iter()
                .any(|h| h.start + h.name.len() == before.len())
            {
                continue;
            }
            if text.contains(digits) || text.contains(&format!("{n:02}")) {
                continue;
            }
            out.push(format!(
                "第 {} 行：数字「{digits}」在识别结果里没有出现（可能被当成备注或金额吞掉）；请确认它是不是号码。",
                idx + 1
            ));
        }
    }
    out
}

/// 带「替换词」规则、可指定默认地区的转换。
///
/// 默认地区用于段落里**没有写地区关键词**的行（参考项目 `handleFormat` 的
/// `drawType` 参数）。单条录入页面的「地区」下拉框走这里，不再把地区拼成
/// 一行伪头文，避免它与用户原文里的地区头行被当成「整段多地区声明」。
pub(crate) fn convert_with_default_region(
    raw: &str,
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
    default_region: Region,
) -> ConvertOutput {
    let mut out = ConvertOutput::default();
    // 字母 O 先按 0 参与转换，但整条注单标存疑（是否 0 交人工确认）。
    let (raw, o_doubts) = normalize_confusable_o(raw);
    // `1 0` 先并成 `10` 参与转换，同样标存疑（是否 N0 交人工确认）。
    let (raw, tens_doubts) = merge_split_tens(&raw);
    let raw = raw.as_str();
    if !o_doubts.is_empty() || !tens_doubts.is_empty() {
        out.doubtful = true;
        out.reasons.extend(o_doubts);
        out.reasons.extend(tens_doubts);
    }

    let mut play = ("特码".to_string(), PlayKind::Special);
    // 上一条/上一段写明的金额：后续行没写金额时沿用（不是多行金额前缀功能，
    // 多行金额前缀词已移除）。
    let mut shared_stake: Option<Stake> = None;
    // 当前段落的玩法行是否写了「复式」（特碰/二中二不自动插拖）。
    let mut says_union = false;
    // 常规「缺少金额」存疑按段落判定：整段都是特码时不存疑。
    // 特码行没写本行金额仍单独判存疑（见 special_needs_stake）；
    // 但下面最近一行明确写了每注金额时按新规则沿用，不判存疑。
    let mut paragraph_all_special = true;
    let mut paragraph_doubtful = false;
    let mut paragraph_reasons: Vec<String> = Vec::new();
    // 段落里单独一行写了总额（计/共/总共/总计）→ 金额类存疑全部免除。
    let mut paragraph_standalone_total = false;
    // 整张注单里单独成行的总结金额（`共130`）。只有一条时用来和明细合计对账。
    let mut summary_totals: Vec<(usize, f64)> = Vec::new();
    let mut paragraph_play_no_amount = false;
    let mut paragraph_play_reasons: Vec<String> = Vec::new();
    // 本段至少有一行同时写了玩法、号码和金额。
    let mut paragraph_has_complete_line = false;
    // 本段是否已经出现过玩法（头行或本行），供号码行写金额时判定三要素。
    let mut paragraph_has_play = false;
    // 本段出现过的所有玩法名。号码行没写玩法时，若本段不止一种玩法，
    // 就无法确定该行属于哪个玩法，要交人工复核（不能默默沿用上一行）。
    let mut paragraph_play_names: BTreeSet<String> = BTreeSet::new();
    // 本段第一次出现玩法词的行号；段落结束时若整段没有号码，就是「玩法词
    // 单独成段」，判存疑。
    let mut paragraph_first_play_line: Option<usize> = None;
    // 本段只有彩种词、没有玩法 / 号码时的行号（「彩种单独成段」），同样判存疑。
    let mut paragraph_region_only_line: Option<usize> = None;
    // 上一行同时写了多个玩法 + 号码（`三中三.三中二 31x…各5`）：后面的号码行
    // 没写玩法时，按这几个玩法各出一注，但要交人工复核。
    let mut paragraph_multi_play_inherit: Option<Vec<(String, PlayKind)>> = None;
    // 本段号码没按「一行一组」排时，记住第一次出现的行号（只提示一次）。
    let mut paragraph_group_layout_doubt: Option<usize> = None;
    // 本段向后找到的玩法头（用于号码行在前、玩法行在后的写法）及其行下标。
    // 注意：带自己金额的号码行不向后继承这个玩法，会按默认特码处理。
    let mut paragraph_play: Option<(String, PlayKind, bool)> = None;
    let mut paragraph_play_header: Option<usize> = None;
    // 本段有 ≥2 行「只写号码+金额、没写玩法」时，段首/段尾的玩法属于整段，
    // 这些行也继承该玩法，而不是各自按默认特码处理。
    let mut paragraph_amount_lines_inherit_play = false;
    // 本段最近一行明确写的玩法（名称、类型、是否复式）。上一行若被改判成默认
    // 特码，下一行要先恢复它，避免影响后面真正的生肖 / 尾数续行。
    let mut paragraph_last_play: Option<(String, PlayKind, bool)> = None;
    // 最近一次写玩法的行是否同时写了生肖 / 号码（不是纯玩法头）。
    // 纯玩法头后面的生肖行继续沿用该玩法；已经单独成注的行后面的生肖行不再沿用。
    let mut paragraph_last_play_with_picks = false;
    // 本段只要有一行把玩法（平特 / 连肖）和生肖写在同一行，这一段其它
    // 「只写生肖 + 金额」的行就存在「继续这个玩法还是默认特码」的歧义。
    let mut paragraph_play_with_picks_any = false;

    // 一行出现三个以上「拖」时，先按用户口径把这行的「拖」全换成「.」：
    // 三个以上的对乘符号多半是敲错了，不再自动按拖注展开，交人工复核。
    let (raw_checked, excess_drag) = replace_excess_drag(raw, settings);

    // 先做统一预处理：替换词、组数说明、组分隔符，全特码段落按金额断行。
    let (prepared, sep_doubts, inline_totals) =
        prepare_lines(&raw_checked, settings, replacements);
    if !sep_doubts.is_empty() {
        out.doubtful = true;
        out.reasons.extend(sep_doubts);
    }
    let prepared_refs: Vec<&str> = prepared.iter().map(String::as_str).collect();
    // 彩种紧贴号码、本行写了金额，且之后不再出现别的彩种词：后面的分段可以
    // 确定沿用这个彩种，不算「没写彩种」存疑（用户 2026-12-02 定）。
    let glued_region = leading_glued_region(&prepared_refs, settings);
    // 多个投注分段里，有的分段明确写了非默认彩种、有的分段完全没写：
    // 没写的分段虽然按默认地区处理，但归属不确定，交人工复核。
    if glued_region.is_none()
        && let Some((explicit, missing)) =
            multi_paragraph_region_ambiguity(&prepared_refs, settings, default_region)
    {
        out.doubtful = true;
        let mut names: Vec<&str> = Vec::new();
        for (_, regions) in &explicit {
            for r in regions.iter().filter(|r| **r != default_region) {
                if !names.contains(&r.name()) {
                    names.push(r.name());
                }
            }
        }
        out.reasons.push(format!(
            "本注单有多个投注分段：第 {} 段写了{}，第 {} 段没有写彩种。没写彩种的分段按默认{}处理，但无法确定是否应沿用其它分段的彩种；请补写彩种或确认。",
            explicit
                .iter()
                .map(|(n, _)| n.to_string())
                .collect::<Vec<_>>()
                .join("、"),
            names.join(" / "),
            missing
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join("、"),
            default_region.name()
        ));
    }
    // 地区归属按整段判定（参考项目 regions.ts 的 resolveParagraphRegions）：
    // 关键词写在段内哪一行都一样，段首/段尾的多地区声明会盖住整段。
    // 没有写地区关键词的行用调用方给的默认地区（批次转换是澳门）。
    let (mut paragraph_regions, region_conflict_lines) =
        resolve_all_paragraph_regions(&prepared_refs, settings, default_region);
    // 紧贴彩种 + 号码的行之后、没写彩种的行沿用该彩种，而不是默认地区。
    if let Some((region, from_idx)) = glued_region {
        for (idx, line) in prepared_refs.iter().enumerate().skip(from_idx + 1) {
            if line.trim().is_empty() || !line_regions(line, settings).is_empty() {
                continue;
            }
            paragraph_regions[idx] = vec![region];
        }
    }
    // 独立彩种头行声明了 A，号码行里又写了 B：按两个彩种各出一份，但这种
    // 「头行 + 行内另一彩种」的写法关系不明确，交人工复核。
    for line_no in region_conflict_lines {
        out.doubtful = true;
        out.reasons.push(format!(
            "第 {line_no} 行：彩种既有单独成段的头行，又在号码行里写了别的彩种；已按两个彩种各出一份，请确认头行的彩种是否也要作用于这些号码。"
        ));
    }
    let mut paragraph_start = true;
    // 本段（空行分隔）里有没有任何一行写了玩法：用来判断「碰」是不是「特碰」的简写。
    let mut paragraph_any_play = false;
    let mut paragraph_stake: Option<Stake> = None;
    // 本段有没有显式每注金额（决定号码行行末数字能否当本行金额，见
    // trailing_amount_completes_inherited_combo）。
    let mut paragraph_has_stake = false;
    // 本段的玩法头行自己写了显式每注金额（`三中三各5`）。
    let mut paragraph_header_stake = false;
    // 本段「只写玩法」的头行里列出的多个玩法（如「二中二，三中三，特碰」），
    // 后面的号码行要按每个玩法各出一注；玩法后面紧跟的金额也一起记住。
    let mut paragraph_plays: Vec<(String, PlayKind, Option<Stake>)> = Vec::new();
    // 本段是否已经出现过号码表达式（用于判断「玩法+金额」是不是落单）。
    let mut paragraph_has_expression = false;
    // 整段是否只有特码（含没写玩法的号码行、下拉默认特码）：
    // 决定「号码/金额」对子（`10/20`）里斜杠后面的数字是不是金额。
    let mut paragraph_only_special = false;

    for (line_idx, prepared_line) in prepared_refs.iter().enumerate() {
        let line_no = line_idx + 1;
        let line = prepared_line.trim();
        if line.is_empty() {
            // 空行是段落边界：玩法与段落金额不跨段继承。
            finalize_doubt(
                &mut out,
                paragraph_all_special,
                paragraph_doubtful,
                &mut paragraph_reasons,
                paragraph_play_no_amount,
                &mut paragraph_play_reasons,
                paragraph_standalone_total,
                paragraph_has_complete_line,
                paragraph_first_play_line.filter(|_| !paragraph_has_expression),
                paragraph_region_only_line,
            );
            play = ("特码".to_string(), PlayKind::Special);
            shared_stake = None;
            says_union = false;
            paragraph_all_special = true;
            paragraph_doubtful = false;
            paragraph_standalone_total = false;
            paragraph_play_no_amount = false;
            paragraph_has_complete_line = false;
            paragraph_has_play = false;
            paragraph_play_names.clear();
            paragraph_first_play_line = None;
            paragraph_region_only_line = None;
            paragraph_group_layout_doubt = None;
            paragraph_play = None;
            paragraph_play_header = None;
            paragraph_amount_lines_inherit_play = false;
            paragraph_last_play = None;
            paragraph_last_play_with_picks = false;
            paragraph_play_with_picks_any = false;
            paragraph_start = true;
            paragraph_stake = None;
            paragraph_has_stake = false;
            paragraph_header_stake = false;
            paragraph_plays.clear();
            paragraph_multi_play_inherit = None;
            paragraph_has_expression = false;
            paragraph_only_special = false;
            continue;
        }

        if paragraph_start {
            paragraph_stake = find_paragraph_stake(&prepared_refs[line_idx..], settings);
            paragraph_has_stake = paragraph_has_explicit_stake(&prepared_refs[line_idx..], settings);
            // 段落里只要有一行写了别的玩法，整段就不算全特码。
            paragraph_only_special = prepared_refs[line_idx..]
                .iter()
                .take_while(|l| !l.trim().is_empty())
                .all(|l| line_is_all_special(l, settings));
            // 号码（生肖 / 尾数）行写在玩法行前面时，先用段落里的玩法行兜底，
            // 让前面的内容行也能继承到「三中三 / 特碰」这类玩法。
            if let Some((name, kind, union, rel)) =
                find_paragraph_play(&prepared_refs[line_idx..], settings)
            {
                play = (name.clone(), kind);
                says_union = union;
                paragraph_has_play = true;
                paragraph_play = Some((name, kind, union));
                paragraph_play_header = Some(line_idx + rel);
            }
            // 本段有多行不带金额的号码表达式，且首尾两行都写了玩法：
            // 中间这些号码到底归哪个玩法不明确。
            let para: Vec<&str> = prepared_refs[line_idx..]
                .iter()
                .take_while(|l| !l.trim().is_empty())
                .copied()
                .collect();
            paragraph_any_play = para
                .iter()
                .any(|l| !find_play_hits(l, settings).is_empty());
            // 段内是否有「玩法 + 生肖」写在同一行（`猪猴平特各500`）：
            // 这决定了其它只写生肖 + 金额的行是否要按默认特码并提示确认。
            paragraph_play_with_picks_any = para.iter().any(|l| {
                !find_play_hits(l, settings).is_empty() && line_has_picks(l, settings)
            });
            // 段内有两行以上「只写号码+金额、没写玩法」，且段首或段尾写了玩法：
            // 玩法是给整段的，这些行都应继承它，而不是按默认特码处理。
            let amount_only_lines = para
                .iter()
                .filter(|l| {
                    line_has_picks(l, settings)
                        && find_play_hits(l, settings).is_empty()
                        && line_has_explicit_stake(l, settings)
                })
                .count();
            paragraph_amount_lines_inherit_play =
                paragraph_play.is_some() && amount_only_lines >= 2;
            // 整段只有彩种词：`澳门` 单独一段，或 `澳门` / `香港` 各占一行。
            // 空白行是段落边界，彩种不会作用到后一段，这一段就没有可投注内容。
            let has_region = para
                .iter()
                .any(|l| !line_regions(l, settings).is_empty());
            let region_only = has_region
                && para.iter().all(|l| {
                    let (rest, regions) = strip_regions(l, settings);
                    !regions.is_empty() && !has_content(&rest)
                });
            paragraph_region_only_line = if region_only { Some(line_no) } else { None };
            if para.len() >= 3
                && !find_play_hits(para[0], settings).is_empty()
                && !find_play_hits(para[para.len() - 1], settings).is_empty()
            {
                let bare = para
                    .iter()
                    .filter(|l| {
                        line_has_picks(l, settings)
                            && find_play_hits(l, settings).is_empty()
                            && !line_has_explicit_stake(l, settings)
                    })
                    .count();
                if bare >= 2 {
                    out.doubtful = true;
                    out.reasons.push(format!(
                        "第 {line_no} 行：本段有多行只写号码、没有金额，且首尾两行都写了玩法，无法确定中间这些号码属于哪个玩法；请给这些号码补写玩法或金额。"
                    ));
                }
            }
            paragraph_start = false;
        }

        let expanded = expand_ranges(line, settings);
        let (without_region, own_regions) = strip_regions(&expanded, settings);

        // 行中间「彩种词紧贴数字」（`…=15澳，香5`）：数字可能是金额也可能是号码。
        if let Some(snippet) = region_followed_by_bare_number(&expanded, settings) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：「{snippet}」里的数字既可能是彩种后面的金额，也可能是号码；当前按号码处理，请确认。"
            ));
        }

        // 单独的「碰」两边不是号码 / 生肖 / 属性词：可能是「特碰」的简写。
        if lone_peng_ambiguous(&expanded, settings) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：「碰」两边不是号码 / 生肖 / 属性词，无法确定它是拖注分隔符还是「特碰」的简写；请确认。"
            ));
        }

        // 整段没写玩法、数字之间又有「碰」（`05碰38`）：按分隔符是两注，
        // 按「特碰」是一注，口径完全不同，交人工确认。
        if !paragraph_any_play && peng_between_numbers(&without_region) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：数字之间出现「碰」但整段没有写玩法，无法确定是「特碰」还是普通分隔符；当前按分隔符处理，请确认是否应为「特碰」。"
            ));
        }

        // 纯地区头行（「香港」「澳门」）只切换地区，不产出注单。
        if !has_content(&without_region) {
            continue;
        }

        let type_hits = find_play_hits(&without_region, settings);
        if let Some(h) = type_hits.last() {
            play = (h.name.to_string(), h.kind);
            says_union = without_region.contains("复式");
            paragraph_last_play = Some((h.name.to_string(), h.kind, says_union));
            paragraph_last_play_with_picks = line_has_picks(&without_region, settings);
        } else if let Some((name, kind, union)) = &paragraph_last_play {
            // 上一行可能被改判成默认特码（见下方「连肖后纯数字行」规则）；
            // 先恢复本段最近写的玩法，后面真正的生肖 / 尾数行仍能正常继承。
            play = (name.clone(), *kind);
            says_union = *union;
        }
        if !type_hits.is_empty() {
            paragraph_has_play = true;
            paragraph_first_play_line.get_or_insert(line_no);
            for h in &type_hits {
                paragraph_play_names.insert(h.name.to_string());
            }
        }
        // 本行同时写了多个玩法 + 号码时，把玩法列成「可继承的多玩法」，
        // 供后面没写玩法的号码行使用（`三中三.三中二31x…各5` 的下一行）。
        // 任何写了玩法的行都会重新决定继承关系：单玩法 / 玩法头行都清掉它。
        if type_hits.len() >= 2 && line_has_picks(&without_region, settings) {
            paragraph_multi_play_inherit = Some(
                type_hits
                    .iter()
                    .map(|h| (h.name.to_string(), h.kind))
                    .collect(),
            );
        } else if !type_hits.is_empty() {
            paragraph_multi_play_inherit = None;
        }
        // 一行有多种玩法时，如果两个玩法之间夹着号码、且后一个玩法自己
        // 后面也带号码，两边的号码归属就不明确（`三中三1,2,3二中二4,5`）。
        // 后一个玩法只是「玩法+金额」的追加写法（`三中三1,2,3特碰各5`）不算。
        if type_hits.len() >= 2 {
            let mut ordered: Vec<&PlayHit> = type_hits.iter().collect();
            ordered.sort_by_key(|h| h.start);
            for i in 0..ordered.len().saturating_sub(1) {
                let a = ordered[i];
                let b = ordered[i + 1];
                let between = without_region.get(a.end..b.start).unwrap_or("");
                // 中间只是一笔金额（`三中三20特碰各5` 的 20）不算号码。
                let between_is_stake = pure_segment_stake(between, settings, true).is_some();
                if between_is_stake || !line_has_picks(between, settings) {
                    continue;
                }
                let after_end = ordered
                    .get(i + 2)
                    .map(|h| h.start)
                    .unwrap_or(without_region.len());
                let after_b = without_region.get(b.end..after_end).unwrap_or("");
                // 后一个玩法紧跟的裸数字也可能只是它的金额（`三中三5`）。
                let after_is_stake = pure_segment_stake(after_b, settings, true).is_some();
                if !after_is_stake && line_has_picks(after_b, settings) {
                    out.doubtful = true;
                    out.reasons.push(format!(
                        "第 {line_no} 行：玩法「{}」与「{}」之间夹着号码，且「{}」后面还有号码，无法确定中间这些号码归属哪个玩法；请把每个玩法的号码紧跟在该玩法后面写。",
                        a.name, b.name, b.name
                    ));
                    break;
                }
            }
        }
        // 同一行重复写同一个玩法词，号码 / 金额归属不明确。
        if let Some(word) = repeated_play_word(&without_region, settings) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：玩法「{word}」在同一行重复出现，号码和金额如何分配无法确定；请每个玩法只写一次，或把每组号码分开写。"
            ));
        }
        // 号码后面直接跟「三 + 数字」（`8-16-28三10`）：「三」可能是三中三
        // 的简写，10 是金额还是号码也不确定；当前会按默认特码处理。
        if type_hits.is_empty() && line_has_picks(&without_region, settings) {
            if let Some(digits) = ambiguous_san_play(&without_region, settings) {
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：「三{digits}」存在歧义——「三」可能是三中三的简写，后面的数字也可能是号码；当前按默认「特码」处理，请确认是特码还是三中三。"
                ));
            }
        }

        // 全特码段里的「号码/金额」对子（`特码 10/20`）：斜杠后面一律是金额，
        // 即使不大于 49，也不受段里别处写的金额影响。
        let slash_pair =
            paragraph_only_special && is_slash_amount_pair_line(&without_region, settings);
        // 本行还没写玩法、玩法头在它后面：行末裸数字优先当号码，不能猜成金额。
        // 例如三行号码「11、27、43」+ 末尾「三中三各5」，43 是第三个号码；
        // 猜成金额会让这行少一个号、还被误判成特码。只有显式金额词（各 / 每组 /
        // 元 / A…）才算本行自己写了金额。
        let inherits_later_play = type_hits.is_empty()
            && paragraph_play.is_some()
            && paragraph_play_header.is_some_and(|header| line_idx < header);
        // 玩法头孤零零夹在中间：前面有内容行、后面还有内容行（`新猴兔各15 /
        // 三中三 / 39-45-4 …`）。前面那行没写玩法，到底算这个玩法还是算默认
        // 特码说不清，交人工确认。
        if inherits_later_play {
            if let Some(header_idx) = paragraph_play_header {
                if let Some(header) = prepared_refs.get(header_idx) {
                    let header = header.trim();
                    let header_bare = !line_has_picks(header, settings)
                        && !line_has_explicit_stake(header, settings);
                    let picks_after = prepared_refs[header_idx + 1..]
                        .iter()
                        .take_while(|l| !l.trim().is_empty())
                        .any(|l| line_has_picks(l, settings));
                    if header_bare && picks_after {
                        out.doubtful = true;
                        out.reasons.push(format!(
                            "第 {line_no} 行：玩法词单独写在第 {} 行，夹在这一行和后面的号码之间，无法确定这一行是否也属于该玩法；请把玩法写进这一行，或用空行分段。",
                            header_idx + 1
                        ));
                    }
                }
            }
        }
        // 全特码段里「号码列表 / 金额」写在行末（`1 12 13 25 49 38/5`）：
        // 先改写成显式「各5」，否则行末金额（如 `/10`）会被当成号码。
        // 段里有别的显式金额时不改。
        let without_region = if paragraph_only_special && !paragraph_has_stake {
            rewrite_special_slash_amount(&without_region, settings).unwrap_or(without_region)
        } else {
            without_region
        };
        // 段落里已经有单独的金额行时，行末裸数字不再猜成金额（它们是号码）。
        let (stake_hits, stake_cleaned) = extract_stakes(
            &without_region,
            settings,
            &type_hits,
            (paragraph_stake.is_none() && shared_stake.is_none() && !inherits_later_play)
                || trailing_number_over_49(&without_region)
                || line_has_only_trailing_amount(&without_region, settings)
                || trailing_amount_completes_combo(&without_region, settings)
                || slash_pair
                // `猪包120，8-30`：`8-30` 自己的「-30」是金额，不能被上一组
                // 的「包120」当成段落金额继承走。段里已经有金额可继承时才覆盖。
                || (paragraph_only_special
                    && shared_stake.is_some()
                    && starts_with_dash_amount_bet(&without_region, settings))
                || (!paragraph_has_stake
                    && trailing_amount_completes_inherited_combo(
                        &without_region,
                        &play.1,
                        settings,
                    )),
        );
        // 「每组总投注金额」关键词和金额前缀词同时出现：已按前缀词处理
        // （每注金额），但两种读法差很多，必须人工确认。
        if stake_hits.iter().any(|h| h.stake.ambiguous_per_group) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：「每组总投注金额」关键词和投注金额前缀词同时出现，已按前缀词（每注金额）处理；请确认是每组总额还是每注金额。"
            ));
        }
        // 投注金额写成中文数字（`两百一`）：已按口语省略单位换算成 210，
        // 但写法本身有歧义（字面也可能读成 201），一律交人工确认，
        // 建议改用阿拉伯数字。
        if stake_hits.iter().any(|h| h.cn) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：投注金额用了中文数字（已按口语习惯换算）；中文数字容易有歧义（如「两百一」也可能被理解成 201），请改用阿拉伯数字更稳妥。"
            ));
        }
        // 显式金额后面又跟了一个行末数字（`…一组1#（20）`）：可能是追加号码，
        // 也可能是整张注单的总金额，当前按号码处理，交人工确认。
        if let Some(num) =
            trailing_number_after_stake(&without_region, settings, &stake_hits)
        {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：金额后面还有一个行末数字「{num}」，无法确定它是追加的号码还是整张注单的总金额；当前按号码处理，请确认（若是总金额请写成「共{num}」）。"
            ));
        }
        // 本行自己写了**显式**金额、而玩法头在它后面时，不向后继承那个玩法：
        // 按默认特码处理，让「同注单混玩法」规则提示人工复核。
        // 行末裸数字猜出来的金额不算「写了金额」；没写金额的行仍可继承后面的玩法。
        let own_amount = stake_hits
            .iter()
            .any(|h| !matches!(h.stake.kind, StakeKind::Guessed));
        if type_hits.is_empty() {
            if let Some((name, kind, union)) = &paragraph_play {
                if paragraph_play_header.is_some_and(|header| line_idx < header) {
                    // 段内有两行以上「号码+金额、没写玩法」时，段尾玩法属于整段，
                    // 带金额的行也继承它；只有单行时仍按默认特码 + 混玩法提示。
                    if own_amount && !paragraph_amount_lines_inherit_play {
                        play = ("特码".to_string(), PlayKind::Special);
                        says_union = false;
                    } else {
                        play = (name.clone(), *kind);
                        says_union = *union;
                    }
                }
            }
        }
        if !matches!(play.1, PlayKind::Special) {
            paragraph_all_special = false;
        }

        // 生肖列表 + 裸金额单独成行（`虎100`、`蛇猪鸡1000`）：金额可能是
        // 整个内容的总额，也可能是每个号码（每组）各一份，写法上无法确定，
        // 交人工复核。单个生肖按该生肖的总额处理，多个生肖仍按每号金额处理。
        let bare_zodiac_amount = if matches!(play.1, PlayKind::Special) {
            zodiac_list_with_bare_amount(&without_region, settings)
        } else {
            None
        };
        if let Some(count) = bare_zodiac_amount {
            // 单个生肖 / 属性词 + 数字已按「各包」处理，读法明确；
            // 多个生肖（`蛇猪鸡1000`）仍分不清总额还是每号金额。
            if count > 1 {
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：生肖列表后面的金额没有写明「各 / 每组 / 包 / 共」等标记，无法确定它是整个内容的总额还是每个号码（每组）的金额；当前按每个号码的金额处理，请确认。"
                ));
            }
        }

        // 先取「本行之前」的段落金额，再用本行自己的金额更新继承值。
        // 号码行在玩法头前面时，优先用玩法头自己写的金额（`三中三各5`）。
        let header_stake = if inherits_later_play {
            paragraph_play_header
                .and_then(|h| prepared_refs.get(h))
                .and_then(|l| header_play_stake(l, settings))
        } else {
            None
        };
        // 特码号码行自己没写金额时，优先沿用「下面最近一行」明确写的每注金额；
        // 段落级金额（可能来自更后面的行）只作兜底。
        let nearest_below_stake = if stake_hits.is_empty()
            && matches!(play.1, PlayKind::Special)
            && shared_stake.is_none()
        {
            nearest_stake_below(&prepared_refs[line_idx + 1..], settings)
        } else {
            None
        };
        let fallback_stake = if inherits_later_play {
            header_stake
                .or(nearest_below_stake)
                .or(shared_stake)
                .or(paragraph_stake)
        } else {
            nearest_below_stake.or(paragraph_stake).or(shared_stake)
        };
        if let Some(h) = stake_hits.last() {
            // 对子自己的金额只属于这一行，不借给同段其它行。
            if !slash_pair {
                shared_stake = Some(h.stake);
            }
        }
        let content_text = strip_all_play_keywords(&stake_cleaned, settings);
        // 属性词紧贴大小单双（`红波大`、`家禽小`、`金单`、`虎大`）：可能是两个
        // 独立投注，也可能取交集。按交集展开，并提示人工确认。
        let (content_text, adjacent_attr) =
            expand_adjacent_attr_intersections(&content_text, settings);
        if !adjacent_attr.is_empty() {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：「{}」可能是属性词和「大 / 小 / 单 / 双」两个独立投注，也可能取交集；当前按交集处理，请确认。",
                adjacent_attr.join("」「")
            ));
        }
        // 交集写法（`虎牛狗v双`）在金额摘掉之后展开成号码。
        let content_text = expand_intersections(&content_text, settings);
        // 特码里分隔开的单数字 + 尾/头（`1 3 5尾各50`）按每个数字都是尾数处理：
        // `1尾 3尾 5尾各50`。其它玩法保留歧义提示，不擅自展开。
        let content_text = if matches!(play.1, PlayKind::Special) {
            expand_separated_head_tail_run(&content_text).unwrap_or(content_text)
        } else {
            content_text
        };

        // 连肖后面只写纯数字、没写玩法的行（`牛虎龙三连肖100` ↵ `26 16 17 各20`）：
        // 纯数字无法确定是不是继续连肖，按默认特码处理并交人工确认。
        // 这里要求本段最近写的玩法确实是连肖；真正的生肖续行不受影响。
        if type_hits.is_empty()
            && paragraph_plays.is_empty()
            && paragraph_multi_play_inherit.is_none()
            && paragraph_last_play
                .as_ref()
                .is_some_and(|(_, kind, _)| matches!(kind, PlayKind::LianXiao(_)))
            && content_is_plain_numbers(&content_text, settings)
        {
            let lian_name = paragraph_last_play
                .as_ref()
                .map(|(name, _, _)| name.clone())
                .unwrap_or_default();
            play = ("特码".to_string(), PlayKind::Special);
            says_union = false;
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：这行只写了号码和金额、没写玩法；前面写的是「{lian_name}」（生肖玩法），纯数字无法确定是否继续连肖，当前按默认特码处理，请确认。"
            ));
        }

        // 本段有「平特 / 连肖」和生肖写在同一行（`猪猴平特各500`），本行只写
        // 「生肖 + 金额」：是继续这个玩法，还是默认特码，两种读法的金额口径完全
        // 不同（每组 vs 每个号码）。按默认特码处理并交人工确认，与「虎各200 /
        // 平特虎100」的写法保持一致，不再静默沿用。
        if type_hits.is_empty()
            && paragraph_plays.is_empty()
            && paragraph_multi_play_inherit.is_none()
            && matches!(play.1, PlayKind::FlatSpecial | PlayKind::LianXiao(_))
            && (paragraph_last_play_with_picks || paragraph_play_with_picks_any)
            && content_is_zodiac_only(&normalize_content(&apply_variants(
                &content_text,
                settings,
            )))
        {
            let last_name = play.0.clone();
            play = ("特码".to_string(), PlayKind::Special);
            says_union = false;
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：这行只写了生肖和金额、没写玩法；本段「{last_name}」已经把生肖写在玩法同一行里，无法确定本行是继续「{last_name}」还是默认特码，当前按默认特码处理，请确认。"
            ));
        }

        // 全特码段里斜杠既是「号码/金额」分隔符，也可能是号码分隔符
        // （`5./29各20` 的「5./29」、`5/29各20` 的「5/29」）。整行不是标准
        // 对子时按号码分隔处理，但这两种读法都讲得通，交人工复核。
        if paragraph_only_special
            && !slash_pair
            && content_text.chars().any(|c| matches!(c, '/' | '／'))
            && normalize_content(&apply_variants(&content_text, settings))
                .split(',')
                .filter(|t| !t.is_empty())
                .count()
                >= 2
        {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：号码「{}」里出现了「/」，无法确定它是号码分隔符还是「号码/金额」分隔符；当前按号码分隔处理，请确认。",
                content_text.trim()
            ));
        }

        // 行末裸数字被猜成金额、且紧跟在「-」后面：`8-30` 既可能是
        // 「8 号 30 块」，也可能被读成 8 到 30 的号码区间，交人工复核。
        if let Some(h) = stake_hits.last() {
            let after_dash = matches!(h.stake.kind, StakeKind::Guessed)
                && without_region
                    .get(..h.pos)
                    .unwrap_or("")
                    .trim_end()
                    .chars()
                    .last()
                    .is_some_and(|c| matches!(c, '-' | '－' | '—' | '–'));
            if after_dash && h.stake.amount <= 49.0 {
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：金额「{}」前面是「-」，既可能是「号码-金额」，也可能是号码区间（如 8-30）；当前按金额处理，请确认。",
                    fmt_amount(h.stake.amount)
                ));
            }
        }

        // 号码之间逗号和空格混用（`35，46，48，7，1 9`）：
        // 空格处可能是漏写分隔符或两位数被拆开，交人工复核。
        if mixed_number_separators(&content_text) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：号码之间逗号和空格混用（如「7，1 9」），空格处可能是漏写分隔符或两位数被拆开；请统一用逗号 / 顿号分隔号码。"
            ));
        }

        // 号码区里夹着大于 49 的数字（`26.49.22.4418.30` 里的 `4418`）：
        // 不可能是号码，多半是两个号码之间漏写了分隔符，交人工复核。
        if let Some(num) = oversize_number_in_picks(&stake_cleaned, settings) {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：号码「{num}」大于 49（号码范围 1–49），不可能是有效号码，常见原因是两个号码之间漏写分隔符（如 44 18 写成 4418）；请核对。"
            ));
        }

        // `6 4 5 3 7尾`：不确定是「号码 + 尾数」还是每个数字都是尾数。
        // 特码已按每个数字都是尾数（`6尾 4尾 5尾 3尾 7尾`）处理，无需提示。
        if !matches!(play.1, PlayKind::Special) {
            if let Some((matched, expanded)) = separated_head_tail_run(&without_region) {
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：「{matched}」不确定是否表示「{expanded}」（每个数字都带尾）；当前按「前面的数字是号码、最后一个带尾」处理，请确认。"
                ));
            }
        }

        // `猪拖虎拖鼠各1`：拖注但整段都没写玩法，无法确定是二中二还是三中三。
        if type_hits.is_empty() && !paragraph_has_play {
            if let Some(groups) = bare_drag_groups(&content_text, settings) {
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：拖注「{}」没写玩法，无法确定按「二中二」还是「三中三」计算（两者注数不同）；请补写玩法。",
                    groups.join("拖")
                ));
            }
        }

        // `特碰21-31，20`：逗号后面的裸数字被当成金额，但它也可能是一个号码。
        if let Some(msg) = ambiguous_trailing_amount(&without_region, &stake_hits, &type_hits, settings) {
            out.doubtful = true;
            out.reasons.push(format!("第 {line_no} 行：{msg}"));
        }

        // 转换过程中出现认不出的词（既不是号码/生肖/属性词，也不是玩法、金额、
        // 地区、复式或分隔符）→ 存疑。
        let bad_words = useless_words(&content_text, settings, replacements);
        if !bad_words.is_empty() {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：无用词汇「{}」无法参与转换，可能导致号码 / 金额漏识别；请删除这些字，或在「关键词设置」里补充。",
                bad_words.join("、")
            ));
        }

        // 「玩法 + 金额」紧挨着写的对子（`三中三 100 二中二 50`）：
        // 每个玩法各用自己后面的金额；一个表达式可以带多个这样的对子。
        let (pair_stakes, _) = if type_hits.is_empty() {
            (Vec::new(), false)
        } else {
            pair_stakes_with_hits(&without_region, &type_hits, settings)
        };

        // 金额必须写在玩法后面：出现在第一个玩法之前的金额要人工复核。
        // 带标记的金额直接看位置；裸数字只有大于 49（不可能是号码）才算金额。
        let amount_before_play = type_hits.first().is_some_and(|h| {
            stake_hits.iter().any(|s| s.pos < h.start)
                || without_region
                    .get(..h.start)
                    .is_some_and(|pre| {
                        number_runs(pre)
                            .iter()
                            .any(|(_, _, v, cn)| !cn && *v > 49.0)
                    })
        });
        if amount_before_play {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：金额写在了玩法前面，无法确定它属于哪个玩法；请把金额写在对应玩法后面（如「三中三 各5」）。"
            ));
        }

        // `二中二复式5`：5 被当成该玩法的金额，但写法像号码，交人工确认。
        if let Some((play_name, start, end, num)) =
            bare_amount_after_fushi(&without_region, &type_hits)
        {
            if stake_hits.iter().any(|s| s.pos <= start && end <= s.end) {
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：玩法「{play_name}」后面的「{num}」已按金额识别（每组 {num}），但它也可能是号码；请确认。"
                ));
            }
        }

        // 号码区可能写成多组（20.04.01，37.36.16，…），每组单独成注。
        // 多个括号组（`（12-37）（07-23）…`）同样按多组处理，每组各出一注。
        let bracket_groups = bracketed_pick_groups(&content_text);
        // 写了「复式」时括号只是号码池的分块写法，不按多组拆。
        let bracket_grouped = bracket_groups.len() >= 2 && !says_union;
        // 反向括号 `）（` 也当分组符号（`26.42.37）（26.42.47`）。
        let reverse_groups = if !bracket_grouped && !says_union {
            reverse_bracket_groups(&content_text)
        } else {
            Vec::new()
        };
        let reverse_grouped = reverse_groups.len() >= 2;
        // 「十」是号码之间的连接符（`26十6`、`14十羊`）：这种写法里点号等
        // 其它符号是组分隔符，`26十6..24十6` 是两组而不是一组号码。
        // （`26十6` 的「十」在预处理时已换成「+」。）
        // 只认真正夹在号码 / 生肖之间的连接符：`复式三中三+二中二` 里的「+」
        // 是两个玩法之间的分隔，摘掉玩法词后会残留，不能当成号码链接，
        // 否则后面用中文逗号分隔的号码会被按组分拆成一行一个。
        let link_grouped = has_pick_link(&content_text);
        let groups = if bracket_grouped {
            bracket_groups
        } else if reverse_grouped {
            reverse_groups
        } else {
            let linked = if link_grouped {
                linked_pick_groups(&content_text)
            } else {
                Vec::new()
            };
            if linked.len() >= 2 {
                linked
            } else {
                let fixed = split_pick_groups(&content_text, settings);
                if fixed.len() >= 2 || says_union {
                    fixed
                } else {
                    // 固定分隔符没拆出多组时，从原文里推断没约定过的新符号。
                    infer_group_symbol_groups(&content_text, settings).unwrap_or(fixed)
                }
            }
        };
        let has_content = groups
            .iter()
            .any(|g| !normalize_content(&apply_variants(g, settings)).is_empty());
        if has_content {
            paragraph_has_expression = true;
        }
        // 玩法头写在单独一行、号码行没写玩法，而号码又没有按「一行一组」
        // 排（一行里拆出多组）：分不清是「复式」一注还是「分组」多注，
        // 交人工复核。写了「复式 / 拖」的段落意图明确，不提示。
        // 写法里已经写了乘法分隔词（拖 / × / X…）时，用它做冲突判断：
        // 设置里的分隔词可能有好几个，不能只认第一个「拖」。
        let drag_sep = settings
            .get(Field::Multiplication)
            .iter()
            .filter(|k| !k.is_empty())
            .map(String::as_str)
            .find(|k| content_text.contains(k))
            .or_else(|| {
                settings
                    .get(Field::Multiplication)
                    .iter()
                    .find(|k| !k.is_empty())
                    .map(String::as_str)
            })
            .unwrap_or("拖");
        if has_content
            && type_hits.is_empty()
            && paragraph_has_play
            && !says_union
            && !content_text.contains(drag_sep)
            && groups.len() >= 2
            && paragraph_group_layout_doubt.is_none()
        {
            paragraph_group_layout_doubt = Some(line_no);
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：玩法写在单独一行，号码分成多行且每行不止一组；当前按「每组各出一注」处理，若实际是复式号码池，注数会不同，请确认是复式还是分组。"
            ));
        }
        if !has_content {
            // 单独一行只写总额（共100 / 总计100…）：这一段的金额由它统一提供，
            // 其余行缺金额不再判存疑。
            if type_hits.is_empty() {
                for h in &stake_hits {
                    if matches!(h.stake.kind, StakeKind::Total) {
                        paragraph_standalone_total = true;
                        summary_totals.push((line_no, h.stake.amount));
                    }
                }
            }
            // 「三中三 各5」这类只写玩法与金额的行：记住金额，供后面的号码行使用。
            // 一行列了多个玩法时全部记住（「二中二，三中三，特碰」）。
            if !type_hits.is_empty() {
                let mut plays: Vec<(String, PlayKind, Option<Stake>)> = type_hits
                    .iter()
                    .enumerate()
                    .map(|(i, h)| {
                        (
                            h.name.to_string(),
                            h.kind,
                            pair_stakes.get(i).copied().flatten(),
                        )
                    })
                    .collect();
                // 玩法头里某个玩法没写金额时，取它后面最近一个写了金额的
                // 玩法的金额（`三中三，二中二各2` → 三中三也按 2）。
                for i in (0..plays.len()).rev() {
                    if plays[i].2.is_none() {
                        if let Some(next) = plays[i + 1..].iter().find(|p| p.2.is_some()) {
                            plays[i].2 = next.2;
                        }
                    }
                }
                paragraph_plays = plays;
                let header_pair = pair_stakes.iter().any(|s| s.is_some());
                if header_pair
                    || stake_hits
                        .iter()
                        .any(|h| matches!(h.stake.kind, StakeKind::PerBet))
                {
                    paragraph_header_stake = true;
                }
                // 落单：这行的玩法+金额前面（同一行或更前面的行）没有号码，
                // 只能取后面最近的号码，交人工复核。
                if header_pair && !paragraph_has_expression {
                    let later_has_picks = prepared_refs[line_idx + 1..]
                        .iter()
                        .take_while(|l| !l.trim().is_empty())
                        .any(|l| line_has_picks(l, settings));
                    out.doubtful = true;
                    out.reasons.push(if later_has_picks {
                        format!(
                            "第 {line_no} 行：只写了玩法+金额，前面没有号码（落单），已取后面最近的号码配给它；请确认配对是否正确。"
                        )
                    } else {
                        format!(
                            "第 {line_no} 行：只写了玩法+金额，前面没有号码（落单），后面也没有可用号码，无法生成注单；请补写号码。"
                        )
                    });
                }
            }
            continue;
        }

        // 号码行自己没写玩法，而本段出现过不止一种玩法：无法确定该行属于
        // 哪个玩法（`4尾x8尾 各5` 夹在三中三 / 二中二之间），交人工复核。
        // 段里有明确的多玩法头行时，号码行本来就按每个玩法各出一注，不算歧义。
        if type_hits.is_empty()
            && paragraph_plays.is_empty()
            && paragraph_multi_play_inherit.is_none()
            && paragraph_play_names.len() >= 2
        {
            out.doubtful = true;
            let names: Vec<String> = paragraph_play_names.iter().cloned().collect();
            out.reasons.push(format!(
                "第 {line_no} 行：这行没写玩法，而本段出现了多种玩法（{}），无法确定号码属于哪个；请补写玩法。",
                names.join("、")
            ));
        }

        // 这一行是否满足「玩法 + 号码 + 金额」三要素。玩法可以来自本段的
        // 玩法头行（`特碰\n40-45\n04-45各5`），只要号码行写了显式金额即可。
        // 玩法头行自己写了显式每注金额、号码分行写（`三中三各5` ↵ 号码行）
        // 也算「同时写出玩法、号码和金额」，不计存疑。
        if (!stake_hits.is_empty() && paragraph_has_play) || paragraph_header_stake {
            paragraph_has_complete_line = true;
        }

        // 特码号码行没有在同一行明确写金额时，默认判存疑（沿用别处金额、
        // 或行末裸数字被猜成金额都算「没写清楚」）。两个例外：
        // - 斜杠对子（`10/20`）金额是确定的；
        // - 下面最近一行明确写了每注金额（用户 2026-12-03 定：沿用下方最近的金额）。
        let has_explicit_stake = stake_hits
            .iter()
            .any(|h| !matches!(h.stake.kind, StakeKind::Guessed));
        let special_needs_stake = matches!(play.1, PlayKind::Special)
            && !has_explicit_stake
            && !slash_pair
            // `29-300`：横线后面超过 49 的数字只能是金额，不用再确认。
            && !dash_big_amount(&without_region)
            && nearest_below_stake.is_none()
            // 生肖 + 裸金额已经由上面的专用规则提示人工确认，不再重复。
            && bare_zodiac_amount.is_none();
        if special_needs_stake {
            let mut reason = format!(
                "第 {line_no} 行：特码号码行没有明确写金额（玩法「{}」后面没有写金额）；",
                play.0
            );
            if let Some(h) = stake_hits
                .iter()
                .rev()
                .find(|h| matches!(h.stake.kind, StakeKind::Guessed))
            {
                let amount = h.stake.amount;
                if (1.0..=49.0).contains(&amount) {
                    // 1-49 的数字既可能是号码，也可能是金额：必须人工确认。
                    reason.push_str(&format!(
                        "行末数字「{}」已按金额处理，但它也可能是号码，",
                        fmt_amount(amount)
                    ));
                } else {
                    reason.push_str(&format!(
                        "行末数字「{}」没有写「各 / 每组」等金额标记，",
                        fmt_amount(amount)
                    ));
                }
            } else if let Some(s) = fallback_stake {
                reason.push_str(&match s.kind {
                    StakeKind::Total => {
                        format!("当前沿用了别处的总额 {}，", fmt_amount(s.amount))
                    }
                    _ => format!("当前沿用了别处的每注 {}，", fmt_amount(s.amount)),
                });
            }
            reason.push_str("请在本行写明金额（各 N / 每组 N）。");
            out.doubtful = true;
            out.reasons.push(reason);
        } else if stake_hits.is_empty() && fallback_stake.is_none() {
            paragraph_doubtful = true;
            paragraph_reasons.push(format!(
                "第 {line_no} 行：缺少金额——有号码但没有写金额，本段也没有可沿用的金额；请补写金额（各 N / 每组 N / 共 N）。"
            ));
        }

        // 行末裸数字猜出来的金额，有些写法可以确认它只能是金额，不用存疑：
        // - 组合玩法刚好写齐了号码个数（`1.2,3三中三10`）；
        // - 平特只写了一个生肖 / 尾数（`平特蛇200`、`平特0尾200`）。
        //   写两个以上生肖 / 尾数时（`平特蛇虎200`）分不清 200 是不是金额，
        //   仍然按「玩法后面没有写金额」存疑。
        let guessed_stake_ok = if type_hits.len() == 1
            && stake_hits.len() == 1
            && matches!(stake_hits[0].stake.kind, StakeKind::Guessed)
            && groups.len() == 1
        {
            let normalized = normalize_content(&apply_variants(&groups[0], settings));
            let picks: Vec<&str> = normalized
                .split(',')
                .filter(|s| !s.is_empty())
                .collect();
            match type_hits[0].kind {
                PlayKind::Combo(size) => {
                    let mut unique: Vec<&str> = Vec::new();
                    for t in &picks {
                        if !unique.contains(t) {
                            unique.push(t);
                        }
                    }
                    let all_numeric = unique
                        .iter()
                        .all(|t| t.chars().all(|c| c.is_ascii_digit()));
                    all_numeric && unique.len() == size
                }
                PlayKind::FlatSpecial => {
                    picks.len() == 1
                        && (is_single_zodiac(picks[0]) || is_tail_token(picks[0]))
                }
                _ => false,
            }
        } else {
            false
        };

        // 单个组合玩法后面紧跟行末裸数字（`27.44.47.38.43三中三30`）：
        // 没有显式金额标记，号码又是复式（超过一注所需的最少号码数），
        // 无法确定 30 是每组金额还是总金额，交人工确认。
        if !special_needs_stake {
            if let Some((num, count)) =
                ambiguous_bare_trailing_amount(&without_region, settings, &type_hits)
            {
                let size = match type_hits[0].kind {
                    PlayKind::Combo(size) => size,
                    _ => 0,
                };
                out.doubtful = true;
                out.reasons.push(format!(
                    "第 {line_no} 行：玩法「{}」后面的数字「{num}」没有写「各 / 每组 / 共」等金额标记，且号码有 {count} 个（超过一注的 {size} 个），无法确定它是每组金额还是总金额；当前按每组金额处理，请确认。",
                    type_hits[0].name
                ));
            }
        }

        // 写了玩法却没有写显式金额（行末裸数字猜出来的不算）→ 存疑。
        // 全特码段的「号码/金额」对子（`特码 10/20`）例外：斜杠后面一定是金额。
        // 完全没写金额的特码行已经由上面单独判过，这里不再重复记原因。
        if !type_hits.is_empty()
            && !special_needs_stake
            && !guessed_stake_ok
            && !slash_pair
            // `特码 29-300`：横线后面超过 49 的数字只能是金额。
            && !dash_big_amount(&without_region)
            && fallback_stake.is_none()
            && bare_zodiac_amount.is_none()
            && !stake_hits
                .iter()
                .any(|h| !matches!(h.stake.kind, StakeKind::Guessed))
        {
            paragraph_play_no_amount = true;
            let plays: Vec<String> =
                type_hits.iter().map(|h| h.name.to_string()).collect();
            paragraph_play_reasons.push(format!(
                "第 {line_no} 行：玩法「{}」后面没有写金额（行末数字也未按金额处理）；请写明「各 N / 每组 N」。",
                plays.join("、")
            ));
        }

        // 一行写了多个玩法时（三中三二中二特碰），每个玩法各出一注；
        // 金额按出现位置分配：`三中三 每组5块，二中二 每组10块` 各用各的。
        let line_stake = stake_hits.last().map(|h| h.stake);
        let types: Vec<(String, PlayKind, Option<Stake>)> = if type_hits.is_empty() {
            if paragraph_plays.is_empty() {
                if let Some(plays) = &paragraph_multi_play_inherit {
                    // 上一行写了多个玩法 + 号码，这一行没写玩法：按每个玩法
                    // 各出一注，但归属不确定，交人工复核。
                    out.doubtful = true;
                    let names: Vec<&str> =
                        plays.iter().map(|(name, _)| name.as_str()).collect();
                    let no_region = own_regions.is_empty();
                    out.reasons.push(if no_region {
                        format!(
                            "第 {line_no} 行：这行没有写玩法和彩种，已沿用上一行的多个玩法（{}）并按默认彩种处理；请确认号码是否这几个玩法都要下注、彩种是否正确。",
                            names.join("、")
                        )
                    } else {
                        format!(
                            "第 {line_no} 行：这行没有写玩法，已沿用上一行的多个玩法（{}）；请确认号码是否这几个玩法都要下注。",
                            names.join("、")
                        )
                    });
                    plays
                        .iter()
                        .map(|(name, kind)| {
                            (name.clone(), *kind, line_stake.or(fallback_stake))
                        })
                        .collect()
                } else {
                    vec![(play.0.clone(), play.1, line_stake.or(fallback_stake))]
                }
            } else {
                // 前面有一行玩法头，且列了多个玩法：每个玩法都用这组号码和金额。
                paragraph_plays
                    .iter()
                    .map(|(name, kind, header_stake)| {
                        (
                            name.clone(),
                            *kind,
                            line_stake.or(*header_stake).or(fallback_stake),
                        )
                    })
                    .collect()
            }
        } else {
            // 本行自己写了玩法，后续号码行不再沿用之前的玩法头。
            paragraph_plays.clear();
            type_hits
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    // 玩法后面紧跟的金额优先（`三中三 100 二中二 50` 各用各的）。
                    let stake = pair_stakes
                        .get(i)
                        .copied()
                        .flatten()
                        .or_else(|| stake_for_type(&type_hits, &stake_hits, i))
                        .or(fallback_stake);
                    (h.name.to_string(), h.kind, stake)
                })
                .collect()
        };

        // 小码金额写成「买」、但表达式超过一注所需的最少号码数（复式）：
        // 「买 N」到底是每注 N 还是整个表达式一共 N，写法上无法确定。
        let expression_count = normalize_content(&apply_variants(&content_text, settings))
            .split(',')
            .filter(|t| !t.is_empty())
            .count();
        let bought_combos: Vec<(&str, usize)> = types
            .iter()
            .filter_map(|(name, kind, stake)| {
                let PlayKind::Combo(size) = kind else {
                    return None;
                };
                let st = stake.as_ref()?;
                (st.bought && expression_count > *size)
                    .then_some((name.as_str(), *size))
            })
            .collect();
        if !bought_combos.is_empty() {
            let plays = bought_combos
                .iter()
                .map(|(name, size)| format!("{name}（最少 {size} 个）"))
                .collect::<Vec<_>>()
                .join("、");
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：小码玩法 {plays} 的金额写成「买」，但号码有 {expression_count} 个（不是一注所需的最少号码数），无法确定「买」后面的金额是每组各一份还是整张总额；请改用「各 N / 每组 N / 共 N」写明。"
            ));
        }

        // 小码写了「复式」又用「拖 / X」：复式是一注号码池，拖是对乘分组，
        // 两种写法冲突，交人工确认是复式还是对乘。
        if says_union
            && content_text.contains(drag_sep)
            && types
                .iter()
                .any(|(_, kind, _)| matches!(kind, PlayKind::Combo(_)))
        {
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：写了「复式」，号码里又用了「{}」；复式是整组号码池、拖是对乘分组，两者注数不同，请确认是复式还是对乘。",
                drag_sep
            ));
        }

        // 号码写成多个括号组（`2中2（12-37）（07-23）…`）：按多组处理，
        // 每组各出一注；但也要提示人工确认不是复式号码池。
        if !says_union
            && !content_text.contains(drag_sep)
            && types
                .iter()
                .any(|(_, kind, _)| matches!(kind, PlayKind::Combo(_)))
            && (bracket_grouped || reverse_grouped)
            && paragraph_group_layout_doubt.is_none()
        {
            paragraph_group_layout_doubt = Some(line_no);
            out.doubtful = true;
            out.reasons.push(format!(
                "第 {line_no} 行：号码写成多个括号组，已按「每组各出一注」处理；若实际是一个复式号码池，注数会不同，请确认。"
            ));
        }

        // 输出哪几个地区由整段判定决定：段首/段尾的多地区声明会把这一行也复制成多份。
        let regions_to_emit: Vec<Region> = paragraph_regions
            .get(line_idx)
            .filter(|ids| !ids.is_empty())
            .map(|ids| ordered_regions(ids))
            .unwrap_or_else(|| {
                if own_regions.is_empty() {
                    vec![Region::Macau]
                } else {
                    ordered_regions(&own_regions)
                }
            });

        // 连肖一行写了超过档位的生肖、又没写「复式」：无法确定是一个复式
        // 号码池还是分组。若分隔符刚好能把生肖分成每组 N 个，按组各出一注，
        // 并交人工确认；分不出来时也存疑（用户 2026-12-03 定）。
        if !says_union
            && types.len() == 1
            && let PlayKind::LianXiao(size) = types[0].1
        {
            let tokens = lian_xiao_tokens(&content_text, settings);
            let zodiac_count = tokens.iter().filter(|t| is_single_zodiac(t)).count();
            if zodiac_count > size {
                out.doubtful = true;
                if let Some(groups) = split_lian_xiao_groups(&content_text, size, settings) {
                    for group in &groups {
                        emit_bet(
                            &mut out,
                            &regions_to_emit,
                            &types[0].0,
                            types[0].1,
                            group,
                            types[0].2,
                        );
                    }
                    out.reasons.push(format!(
                        "第 {line_no} 行：一行写了 {zodiac_count} 个生肖，超过「{}」的 {size} 个，又没有写「复式」；已按分隔符分成 {} 组、每组各出一注，请确认是一个复式号码池还是分组。",
                        types[0].0,
                        groups.len()
                    ));
                    continue;
                }
                out.reasons.push(format!(
                    "第 {line_no} 行：一行写了 {zodiac_count} 个生肖，超过「{}」的 {size} 个，又没有写「复式」；无法确定是一个复式号码池还是分组，请确认（复式请写「复式」，分组请把每组用「.」隔开）。",
                    types[0].0
                ));
            }
        }

        // 多个号码组只用空格隔开（`1+18     1+24     24+18`）：
        // 每组各出一注，共用本行玩法与金额。
        if !types.is_empty()
            && types
                .iter()
                .all(|(_, kind, _)| matches!(kind, PlayKind::Combo(_)))
        {
            let drag_sep = settings
                .get(Field::Multiplication)
                .iter()
                .find(|k| !k.is_empty())
                .cloned()
                .unwrap_or_else(|| "拖".to_string());
            // 已经有逗号 / 顿号等组分隔符时，交给 split_pick_groups / plan_groups；
            // 空格分组只处理「完全没有逗号类分隔符」的写法。
            let has_comma_groups = content_text
                .chars()
                .any(|c| matches!(c, '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／'));
            if !content_text.contains(&drag_sep) && !has_comma_groups {
                // 两个以上空格明确是分组；单个空格只在每段号码数都等于
                // 玩法档位时才拆（`09-24-36 18-20-36 …`），否则可能是号码分隔符。
                let mut sizes = types.iter().filter_map(|(_, kind, _)| match kind {
                    PlayKind::Combo(size) => Some(*size),
                    _ => None,
                });
                let common_size = sizes.next().filter(|&s| sizes.all(|x| x == s));
                let space_groups = split_space_groups(&content_text).or_else(|| {
                    common_size
                        .and_then(|size| split_number_groups_by_space(&content_text, size))
                });
                if let Some(space_groups) = space_groups {
                    // 只要拆成多组，就需要人工确认不是复式号码池。
                    // 空格（尤其两个以上空格）只是弱分隔证据：即使写了「复式」，
                    // 也分不清是整段一个复式号码池、还是多个复式分组，
                    // 一律存疑（`5 17 29  7 19 31复试二中二一组1`）。
                    if space_groups.len() >= 2 {
                        push_group_doubt(
                            &mut out,
                            &mut paragraph_group_layout_doubt,
                            line_no,
                            has_pair_marker(&without_region),
                        );
                    }
                    for group in &space_groups {
                        for (name, kind, type_stake) in &types {
                            emit_bet(
                                &mut out,
                                &regions_to_emit,
                                name,
                                *kind,
                                group,
                                (*type_stake).or(fallback_stake),
                            );
                        }
                    }
                    continue;
                }
            }
        }

        // 组合玩法 + 生肖/尾数分组：自动插入「拖」，按互碰计算。
        // 一行里写了多个组合玩法时（如「二星…特碰…」），每个玩法各出一条拖注；
        // 只要有一个玩法的档位凑不齐（如三中三只有两组）、或写了「复式」，
        // 整行就不插拖，保持原来的按组输出。
        if !types.is_empty()
            && types
                .iter()
                .all(|(_, kind, _)| matches!(kind, PlayKind::Combo(_)))
        {
            let separator = settings
                .get(Field::Multiplication)
                .iter()
                .find(|k| !k.is_empty())
                .cloned()
                .unwrap_or_else(|| "拖".to_string());
            // 用户已经明确写了「拖」：按分隔符拆组，每组内部排序、补零后原样输出。
            // 组数不够交给 validate_bets 报失败，不在这里吞掉。
            if let Some(drag_groups) =
                explicit_drag_groups(&content_text, settings)
            {
                // 组数必须和每个玩法的组合大小一致，才是真正的拖注；
                // 例如 X 被替换成「拖」后得到的 4 组号码，对二中二 / 三中三 /
                // 特碰都不成立，应按普通号码列表处理，不能排序后强行展开。
                let can_drag = types.iter().all(|(_, kind, _)| {
                    matches!(kind, PlayKind::Combo(size) if *size == drag_groups.len())
                });
                if can_drag {
                    for (name, kind, type_stake) in &types {
                        emit_combo_groups(
                            &mut out,
                            &regions_to_emit,
                            name,
                            *kind,
                            &drag_groups,
                            (*type_stake).or(fallback_stake),
                            &separator,
                        );
                    }
                    continue;
                }
                // 写了「拖」但组数和玩法档位对不上：例如
                // `三星33拖1-2-21…各7` 只有一个拖（两组），三中三需要三组
                // （两个拖）。不能把「拖」当普通分隔符静默合并成一大串号码。
                let need = types
                    .iter()
                    .filter_map(|(_, kind, _)| match kind {
                        PlayKind::Combo(size) => Some(*size),
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0);
                // 组数比玩法档位少才报：如三中三只有一个拖（两组），
                // 三中三至少要两个拖（三组）。「复式」里的 x / 拖 只是
                // 号码分隔，不按拖注分组，不算错；组数多于档位也不报。
                if need > 0 && drag_groups.len() < need && !says_union {
                    out.doubtful = true;
                    let names: Vec<&str> =
                        types.iter().map(|(name, _, _)| name.as_str()).collect();
                    out.reasons.push(format!(
                        "第 {line_no} 行：拖注分组不足——{} 需要 {} 组（{} 个拖），当前只有 {} 组（{} 个拖）；已按现有写法输出，请核对分组。",
                        names.join("、"),
                        need,
                        need.saturating_sub(1),
                        drag_groups.len(),
                        drag_groups.len().saturating_sub(1)
                    ));
                }
            }
            if let Some(drag_groups) = auto_drag_groups(&content_text) {
                // 写了「复式」（或继承了复式玩法行）时一律不插拖。
                let can_drag = !says_union
                    && types.iter().all(|(_, kind, _)| {
                        matches!(kind, PlayKind::Combo(size) if *size == drag_groups.len())
                    });
                if can_drag {
                    push_group_doubt(
                        &mut out,
                        &mut paragraph_group_layout_doubt,
                        line_no,
                        says_union,
                    );
                    for (name, _, type_stake) in &types {
                        emit_drag_bet(
                            &mut out,
                            &regions_to_emit,
                            name,
                            &drag_groups,
                            (*type_stake).or(fallback_stake),
                            &separator,
                            true,
                        );
                    }
                    continue;
                }
            }
        }

        let line_stake = stake_hits.last().map(|h| h.stake);
        let group_plan = if !bracket_grouped && !reverse_grouped && groups.len() >= 2 {
            plan_groups(&without_region, settings, line_stake, groups.len())
        } else {
            None
        };

        if let Some(plan) = group_plan {
            if plan.len() >= 2 {
                push_group_doubt(
                    &mut out,
                    &mut paragraph_group_layout_doubt,
                    line_no,
                    says_union || has_pair_marker(&without_region),
                );
            }
            let separator = settings
                .get(Field::Multiplication)
                .iter()
                .find(|k| !k.is_empty())
                .cloned()
                .unwrap_or_else(|| "拖".to_string());
            // 多组：每组用自己的号码与金额；玩法沿用整行识别到的类型。
            for (content, group_stake) in &plan {
                for (base_name, base_kind, type_stake) in &types {
                    // 组内没写金额时用整行/整段识别到的金额。
                    let stake = (*group_stake).or(*type_stake);
                    // 逗号分隔的每一组本身又是相邻生肖 / 尾数时（`蛇猪鸡，虎鸡鼠，
                    // 马鸡猪，三中三各1`），每组按「拖」输出；这里保留用户写的
                    // 生肖写法，不再展开成号码，也不额外加括号。
                    if let PlayKind::Combo(size) = base_kind {
                        if !says_union {
                            if let Some(drag_groups) = auto_drag_groups(content) {
                                if drag_groups.len() == *size {
                                    emit_drag_bet(
                                        &mut out,
                                        &regions_to_emit,
                                        base_name,
                                        &drag_groups,
                                        stake,
                                        &separator,
                                        false,
                                    );
                                    continue;
                                }
                            }
                        }
                    }
                    emit_bet(
                        &mut out,
                        &regions_to_emit,
                        base_name,
                        *base_kind,
                        content,
                        stake,
                    );
                }
            }
        } else {
            if groups.len() >= 2 {
                push_group_doubt(
                    &mut out,
                    &mut paragraph_group_layout_doubt,
                    line_no,
                    says_union || has_pair_marker(&without_region),
                );
            }
            for group in &groups {
                let content = normalize_content(&apply_variants(group, settings));
                if content.is_empty() {
                    continue;
                }
                for (base_name, base_kind, type_stake) in &types {
                    emit_bet(
                        &mut out,
                        &regions_to_emit,
                        base_name,
                        *base_kind,
                        &content,
                        *type_stake,
                    );
                }
            }
        }
    }
    finalize_doubt(
        &mut out,
        paragraph_all_special,
        paragraph_doubtful,
        &mut paragraph_reasons,
        paragraph_play_no_amount,
        &mut paragraph_play_reasons,
        paragraph_standalone_total,
        paragraph_has_complete_line,
        paragraph_first_play_line.filter(|_| !paragraph_has_expression),
        paragraph_region_only_line,
    );

    // 整张注单只有一条总结金额时，拿它和明细合计对账：单独成行的 `共130`，
    // 以及行内附带写的 `各210，共420` 都算。多了就不猜：多段 / 多个「共」
    // 可能各自总结不同的范围。
    let mut totals: Vec<(Option<usize>, f64)> = summary_totals
        .iter()
        .map(|(n, v)| (Some(*n), *v))
        .collect();
    totals.extend(inline_totals.iter().map(|v| (None, *v)));
    if totals.len() == 1 && !out.bets.is_empty() {
        let (line_no, summary) = totals[0];
        let computed = out.total_stake;
        if (computed - summary).abs() > 0.005 {
            out.doubtful = true;
            let prefix = line_no.map_or_else(String::new, |n| format!("第 {n} 行："));
            out.reasons.push(format!(
                "{prefix}总结金额 {} 与按明细计算的总金额 {} 不一致（相差 {}）；请核对是否漏算或多算。",
                fmt_amount(summary),
                fmt_amount(computed),
                fmt_amount((computed - summary).abs())
            ));
        }
    }

    // 明细表的「单注」= 小计 ÷ 注数。单注出现小数（总额除不尽，或原文就写了
    // 12.5 / 33.33 这类金额）→ 存疑，投注金额应按整数核对。
    let mut decimal_bets: Vec<String> = Vec::new();
    for b in &out.bets {
        if b.bets <= 0.0 || b.amount.abs() < 0.005 {
            continue;
        }
        let per_bet = b.amount / b.bets;
        if (per_bet - per_bet.round()).abs() > 0.005 {
            let desc = format!(
                "{}（单注 {}，{} 注）",
                b.line,
                fmt_amount(per_bet),
                fmt_amount(b.bets)
            );
            if !decimal_bets.contains(&desc) {
                decimal_bets.push(desc);
            }
        }
    }
    if !decimal_bets.is_empty() {
        out.doubtful = true;
        let shown = decimal_bets
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        let more = if decimal_bets.len() > 3 {
            format!("等 {} 条", decimal_bets.len())
        } else {
            String::new()
        };
        out.reasons.push(format!(
            "明细里有单注金额不是整数：{shown}{more}。投注金额应为整数；请核对是否总额除不尽，或单注写成了小数。"
        ));
    }

    // 明细有数据时，校验玩法与内容是否匹配；不匹配按失败处理。
    if !out.bets.is_empty() {
        let problems = validate_bets(&out.bets, settings);
        if !problems.is_empty() {
            out.invalid = true;
            out.reasons.extend(problems);
        }
    }

    // 单注没有数值（金额为空 / 0）→ 直接失败，不能当作可提交的注单。
    // 注数为 0 的无效组合（号码不够一档）会单独报「号码不足」，不算「没写金额」。
    let missing_stake = out
        .bets
        .iter()
        .filter(|b| b.bets > 0.0 && b.amount <= 0.0)
        .count();
    if missing_stake > 0 {
        out.invalid = true;
        out.reasons.push(format!(
            "有 {missing_stake} 注没有填写金额（金额为空或未识别），这些注单不能提交；请补写金额。"
        ));
    }

    // 同一注单里混用两类以上玩法（小码 / 特码 / 连肖 / 平特 / 平码…）→ 存疑。
    // 「小码」内部的 三中三 / 三中二 / 特碰 / 二中二 算同一类，可以同时出现。
    let mut families: Vec<&'static str> = Vec::new();
    for b in &out.bets {
        let family = play_family(&b.play);
        if !families.contains(&family) {
            families.push(family);
        }
    }
    if families.len() >= 2 {
        out.doubtful = true;
        out.reasons.push(format!(
            "同一张注单里混用了多种玩法（{}），不同玩法的赔率与注数分开计算；请确认是否要拆开提交。",
            families.join("、")
        ));
    }

    if !excess_drag.is_empty() {
        out.doubtful = true;
        out.reasons.extend(excess_drag);
    }

    // 原文写了玩法、转换结果里却完全没有这个玩法：号码 / 金额多半被漏识别，
    // 交人工复核（例：`二中特串各2` 整行没认进去，结果里只剩三中三）。
    let written = written_play_names(raw, settings, replacements);
    let emitted: BTreeSet<String> = out.bets.iter().map(|b| b.play.clone()).collect();
    let missing: Vec<&str> = written
        .iter()
        .map(String::as_str)
        .filter(|name| !emitted.contains(*name))
        .collect();
    if !missing.is_empty() {
        out.doubtful = true;
        out.reasons.push(format!(
            "原文写了玩法「{}」，但转换结果里没有对应注单，可能是这一行的号码 / 金额没识别出来；请检查原文写法。",
            missing.join("、")
        ));
    }

    // 原文里的数字在识别结果里找不到：多半是被当成备注 / 金额吞掉了
    // （`龙平1000(5000)` 里的 1000 就曾被 5000 顶掉），交人工确认。
    let lost = lost_number_reasons(&prepared_refs, &out.text, settings);
    if !lost.is_empty() {
        out.doubtful = true;
        out.reasons.extend(lost);
    }

    // 去重并按出现顺序保留；失败时补一条总原因。
    let mut seen: Vec<String> = Vec::new();
    for r in out.reasons.drain(..) {
        if !seen.contains(&r) {
            seen.push(r);
        }
    }
    if out.bets.is_empty() {
        seen.insert(
            0,
            "没有转换出任何注单：原文可能不含有效号码 / 金额，或写法无法识别。".to_string(),
        );
    }
    out.reasons = seen;

    out
}

/// 输出明细里的玩法类别（按规范化后的玩法名判断）。
#[derive(Clone, Copy)]
enum PlayRule {
    Combo(usize),
    Special,
    FlatNumber,
    FlatSpecial,
    LianXiao(usize),
    LianWei(usize),
    BuZhong(usize),
    ZhongYi(usize),
    LiuXiao,
}

fn play_rule(play: &str) -> Option<PlayRule> {
    match play {
        "三中三" | "三中二" => return Some(PlayRule::Combo(3)),
        "二中二" | "二全中" | "特碰" => return Some(PlayRule::Combo(2)),
        "特码" => return Some(PlayRule::Special),
        "平码" => return Some(PlayRule::FlatNumber),
        "平特" => return Some(PlayRule::FlatSpecial),
        "六肖中一" => return Some(PlayRule::LiuXiao),
        _ => {}
    }
    let size = |c: char| match c {
        '二' | '2' => Some(2),
        '三' | '3' => Some(3),
        '四' | '4' => Some(4),
        '五' | '5' => Some(5),
        '六' | '6' => Some(6),
        '七' | '7' => Some(7),
        '八' | '8' => Some(8),
        '九' | '9' => Some(9),
        '十' => Some(10),
        _ => None,
    };
    let head_size = |suffix: &str| -> Option<usize> {
        play.strip_suffix(suffix)?.chars().next().and_then(size)
    };
    if let Some(n) = head_size("连肖") {
        return Some(PlayRule::LianXiao(n));
    }
    if let Some(n) = head_size("连尾") {
        return Some(PlayRule::LianWei(n));
    }
    if let Some(n) = head_size("不中") {
        return Some(PlayRule::BuZhong(n));
    }
    if let Some(n) = head_size("中一") {
        return Some(PlayRule::ZhongYi(n));
    }
    None
}

/// 判断「混玩法」用的大类。
///
/// 用户口径：三中三 / 三中二 / 特碰 / 二中二 统称**小码**，它们同时出现不算混玩法；
/// 小码 / 特码 / 连肖 / 平特 / 平码 任意两类同时出现才需要人工复核。
fn play_family(play: &str) -> &'static str {
    match play {
        "三中三" | "三中二" | "特碰" | "二中二" | "二全中" => "小码",
        "特码" => "特码",
        "平码" => "平码",
        // 风险页把四中一 / 五中一和平特放在同一栏。
        "平特" | "四中一" | "五中一" => "平特",
        "六肖中一" => "六肖中一",
        _ if play.ends_with("连肖") => "连肖",
        _ if play.ends_with("连尾") => "连尾",
        _ if play.ends_with("不中") => "不中",
        _ if play.ends_with("中一") => "中一",
        _ => "其他",
    }
}

fn is_number_token(t: &str) -> bool {
    !t.is_empty()
        && t.chars().all(|c| c.is_ascii_digit())
        && t.parse::<u32>().is_ok_and(|n| (1..=49).contains(&n))
}

fn is_tail_token(t: &str) -> bool {
    t.strip_suffix('尾')
        .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
}

fn is_single_zodiac(t: &str) -> bool {
    let mut it = t.chars();
    it.next().is_some_and(is_zodiac) && it.next().is_none()
}

/// 校验每条明细的「玩法 ↔ 内容」关系，返回失败原因。
///
/// 规则对齐参考项目：组合玩法看号码/分组数，平特看生肖尾数或码组，
/// 连肖 / 连尾看档位数量，平码只允许数字。
fn validate_bets(bets: &[BetItem], settings: &KeywordSettings) -> Vec<String> {
    let mul = settings
        .get(Field::Multiplication)
        .iter()
        .find(|k| !k.is_empty())
        .cloned()
        .unwrap_or_else(|| "拖".to_string());
    let mut problems: Vec<String> = Vec::new();

    for bet in bets {
        let Some(rule) = play_rule(&bet.play) else {
            continue;
        };
        // 组合玩法会先把生肖展开成号码用于展示；校验仍看展开前的写法。
        let validate_text = bet.validate_content.as_deref().unwrap_or(&bet.content);
        let tokens: Vec<&str> = validate_text
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let numeric = tokens.iter().filter(|t| is_number_token(t)).count();
        let zodiac = tokens.iter().filter(|t| is_single_zodiac(t)).count();
        let tail = tokens.iter().filter(|t| is_tail_token(t)).count();
        // 属性词（蓝波 / 大单 / 家禽…）各自覆盖多个号码，和生肖/尾数一样
        // 可以单独作为组合玩法的号码来源。
        let attr = tokens
            .iter()
            .filter(|t| crate::settle::attr_numbers(t).is_some())
            .count();
        // 属性词 / 生肖 / 尾数展开后的号码集合（去重）。
        let covered: BTreeSet<u32> = tokens
            .iter()
            .flat_map(|t| crate::settle::token_numbers(t))
            .collect();
        // 拖注：`(龙)拖(虎)拖(狗)` 按分组数校验。
        let drag_groups = if !mul.is_empty() && bet.content.contains(mul.as_str()) {
            bet.content
                .split(mul.as_str())
                .filter(|s| !s.trim().is_empty())
                .count()
        } else {
            0
        };
        let fail = |problems: &mut Vec<String>, reason: String| {
            let msg = format!("注单「{}」：{}", bet.line.trim(), reason);
            if !problems.contains(&msg) {
                problems.push(msg);
            }
        };

        match rule {
            PlayRule::Combo(size) => {
                // 重复号码只算一个：`01,01,02` 只有 2 个号码。
                let mut unique_tokens: Vec<&str> = Vec::new();
                for t in &tokens {
                    if !unique_tokens.contains(t) {
                        unique_tokens.push(t);
                    }
                }
                if drag_groups > 0 {
                    if drag_groups < size {
                        fail(
                            &mut problems,
                            format!("拖注至少要 {size} 个分组，当前只有 {drag_groups} 个"),
                        );
                    }
                } else if zodiac == 0
                    && tail == 0
                    && attr == 0
                    && unique_tokens.len() < size
                {
                    // 生肖 / 尾数 / 属性词本身覆盖多个号码：只要写了至少一个就够，
                    // 和数字一起写也允许；纯数字则要凑够档位。
                    fail(
                        &mut problems,
                        format!(
                            "至少要 {size} 个号码或至少 1 个生肖，当前只有 {} 个号码",
                            unique_tokens.len()
                        ),
                    );
                }
            }
            PlayRule::Special => {
                if tokens.is_empty() {
                    fail(&mut problems, "至少要 1 个号码或属性词".into());
                }
            }
            PlayRule::FlatNumber => {
                if tokens.is_empty() {
                    fail(&mut problems, "至少要 1 个号码".into());
                } else if let Some(bad) = tokens.iter().find(|t| !is_number_token(t)) {
                    fail(
                        &mut problems,
                        format!("平码只能是数字（1-49），不能有「{bad}」"),
                    );
                }
            }
            PlayRule::FlatSpecial => {
                let has_zodiac = zodiac > 0;
                let has_tail = tail > 0;
                if (has_zodiac || has_tail) && numeric > 0 {
                    fail(&mut problems, "平特不支持生肖/尾数与数字混写".into());
                } else if !has_zodiac && !has_tail && numeric == 0 {
                    fail(
                        &mut problems,
                        "平特需要生肖、尾数或 4/5 个号码".into(),
                    );
                } else if !has_zodiac && !has_tail && numeric != 4 && numeric != 5 {
                    // 数字玩法只有 4 码组 / 5 码组两档，其它个数没有对应赔率。
                    fail(
                        &mut problems,
                        format!(
                            "平特数字玩法只能刚好 4 个或 5 个号码，当前有 {numeric} 个"
                        ),
                    );
                }
            }
            PlayRule::LianXiao(n) => {
                let pure_zodiac = !tokens.is_empty() && zodiac == tokens.len();
                let pure_number = !tokens.is_empty() && numeric == tokens.len();
                if !pure_zodiac && !pure_number {
                    fail(&mut problems, "连肖只能是纯生肖或纯数字".into());
                } else if zodiac < n && numeric < n {
                    fail(
                        &mut problems,
                        format!(
                            "{n}连肖至少要 {n} 个生肖或 {n} 个号码，当前只有 {zodiac} 个生肖、{numeric} 个号码"
                        ),
                    );
                }
            }
            PlayRule::LianWei(n) => {
                if tail < n && numeric < n {
                    fail(
                        &mut problems,
                        format!(
                            "{n}连尾至少要 {n} 个尾数或 {n} 个号码，当前只有 {tail} 个尾数、{numeric} 个号码"
                        ),
                    );
                }
            }
            PlayRule::BuZhong(n) => {
                // 生肖 / 尾数 / 属性词都算覆盖到的号码。
                if covered.len() < n {
                    fail(
                        &mut problems,
                        format!(
                            "至少要 {n} 个号码，当前只有 {} 个",
                            covered.len()
                        ),
                    );
                }
            }
            PlayRule::ZhongYi(n) => {
                if n >= 4 {
                    if numeric != n {
                        fail(
                            &mut problems,
                            format!("必须刚好 {n} 个号码，当前有 {numeric} 个"),
                        );
                    }
                } else if covered.len() < n {
                    // 三中一允许属性词 / 生肖 / 尾数（覆盖多个号码）。
                    fail(
                        &mut problems,
                        format!(
                            "至少要 {n} 个号码，当前只有 {} 个",
                            covered.len()
                        ),
                    );
                }
            }
            PlayRule::LiuXiao => {
                let distinct: BTreeSet<char> =
                    bet.content.chars().filter(|c| is_zodiac(*c)).collect();
                if distinct.len() != 6 {
                    fail(
                        &mut problems,
                        format!("必须正好 6 个不同的生肖，当前有 {} 个", distinct.len()),
                    );
                }
            }
        }
    }

    problems
}

/// 把转换后的一行拆成「内容 / 金额」两列。
/// 内容 = 转换结果去掉彩种、玩法、金额之后剩下的部分。
fn split_columns(line: &str, region_char: &str, play: &str) -> (String, String) {
    let prefix = format!("{region_char} {play} ");
    let rest = line.strip_prefix(&prefix).unwrap_or(line).trim();
    for marker in [" 各数 ", " 各组 "] {
        if let Some(pos) = rest.rfind(marker) {
            return (
                rest[..pos].trim().to_string(),
                rest[pos + 1..].trim().to_string(),
            );
        }
    }
    if let Some(pos) = rest.rfind('共') {
        return (rest[..pos].trim().to_string(), rest[pos..].trim().to_string());
    }
    (rest.to_string(), "—".to_string())
}

/// 去掉「4组」这类数量说明，避免其中的数字被当成号码。
///
/// `一组5` / `1组5` 里的「组」是金额前缀（一组=一注），不能当数量删掉：
/// 只有「组」后面不是数字或金额后缀（元/块）时才按数量说明处理。
/// 中文数字的数量说明（三组）不用管——它们本来就不会变成号码。
///
/// 但如果「N组」紧接在号码串后面（`20.44.24.36.10组三中三`），N 本身就是
/// 号码，只把「组」当分隔符删掉；只有跟在文字后面（`这样4组三中三`）才算数量。
fn strip_group_counts(s: &str, settings: &KeywordSettings) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let run_start = i;
            let digits_start = out.len();
            // 前面已经是一笔完整的投注（写了显式金额）时，后面的「16组」
            // 是这注的组合数说明，不能再把 16 当号码拼进号码串。
            let prefix_has_stake = line_has_explicit_stake(&out, settings);
            while i < chars.len() && chars[i].is_ascii_digit() {
                out.push(chars[i]);
                i += 1;
            }
            let mut k = i;
            while k < chars.len() && chars[k] == ' ' {
                k += 1;
            }
            if k < chars.len() && chars[k] == '组' {
                let mut j = k + 1;
                while j < chars.len() && chars[j] == ' ' {
                    j += 1;
                }
                let followed_by_amount = j < chars.len()
                    && (chars[j].is_ascii_digit() || chars[j] == '元' || chars[j] == '块');
                if !followed_by_amount {
                    // 「20.44.24.36.10组」：前面是号码 / 号码分隔符 → 10 是号码。
                    let prev = chars[..run_start]
                        .iter()
                        .rev()
                        .copied()
                        .find(|c| !c.is_whitespace());
                    let in_pick_chain = !prefix_has_stake
                        && prev
                            .is_some_and(|c| c.is_ascii_digit() || is_number_chain_sep(c));
                    if !in_pick_chain {
                        out.truncate(digits_start);
                    }
                    i = k + 1;
                    out.push(' ');
                    continue;
                }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 号码串里常用的分隔符（点 / 逗号 / 破折号…），用来判断「N组」的 N
/// 是号码还是数量说明。空格单独处理，不算链内分隔符。
fn is_number_chain_sep(c: char) -> bool {
    matches!(
        c,
        '.' | '。' | '，' | ',' | '、' | '-' | '－' | '—' | '–' | '/' | '／' | '+' | '＋' | '~'
            | '～' | ';' | '；' | '|' | '｜'
    )
}

/// `...`（三个及以上点）、`…`、`。` 统一当作组分隔符；单个点仍是号码分隔符，
/// 所以 `02.09.13` 不会被拆开。
fn normalize_group_separators(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '.' => {
                let start = i;
                while i < chars.len() && chars[i] == '.' {
                    i += 1;
                }
                // 3 个及以上的点只有前后都是数字时才是组分隔符（`15...01`）；
                // 前后是文字时只是普通符号，按号码分隔处理。
                if i - start >= 3 && number_around(&chars, start, i) {
                    out.push('，');
                } else {
                    for _ in start..i {
                        out.push('.');
                    }
                }
            }
            '…' => {
                let start = i;
                while i < chars.len() && chars[i] == '…' {
                    i += 1;
                }
                if number_around(&chars, start, i) {
                    out.push('，');
                } else {
                    // 前后不是数字：当普通号码分隔符，不分组。
                    for _ in start..i {
                        out.push('.');
                    }
                }
            }
            '。' => {
                // 句号同样只有前后都是数字时才是组分隔符；否则按号码分隔处理。
                if number_around(&chars, i, i + 1) {
                    out.push('，');
                } else {
                    out.push('.');
                }
                i += 1;
            }
            // 【13-19-47】这类方括号是分组标记，统一按组分隔处理。
            '【' | '】' | '[' | ']' | '［' | '］' | '〔' | '〕' => {
                out.push('，');
                i += 1;
            }
            // 反斜杠也常被用来隔开号码组（`02-08 \ 04-26`）。
            '\\' | '＼' => {
                out.push('，');
                i += 1;
            }
            // 夹在两组号码之间的「一」也是分组符
            // （`03.19.35一05.14.30`）：「十一」「一块」「各一」里的不算。
            '一' => {
                let prev_digit = chars[..i]
                    .iter()
                    .rev()
                    .find(|c| !c.is_whitespace())
                    .is_some_and(|c| c.is_ascii_digit());
                let next_digit = chars[i + 1..]
                    .iter()
                    .find(|c| !c.is_whitespace())
                    .is_some_and(|c| c.is_ascii_digit());
                out.push(if prev_digit && next_digit { '，' } else { '一' });
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// 分隔符前后最近的非空字符是否都是数字（阿拉伯数字或中文数字）。
fn number_around(chars: &[char], start: usize, end: usize) -> bool {
    let is_num = |c: &char| c.is_ascii_digit() || is_cn_num_char(*c);
    chars[..start]
        .iter()
        .rev()
        .find(|c| !c.is_whitespace())
        .is_some_and(is_num)
        && chars[end..]
            .iter()
            .find(|c| !c.is_whitespace())
            .is_some_and(is_num)
}

/// 文本里由括号圈起来的号码组（`（12-37）（07-23）` → `["12-37", "07-23"]`）。
///
/// 只有内容确实像号码的括号才算是分组：`（无坎）` 这种备注、`（第2场）`
/// 这种说明都不算。
fn bracketed_pick_groups(text: &str) -> Vec<String> {
    const OPEN: &[char] = &['(', '（', '[', '［', '【', '〔', '「', '『', '{', '｛', '《'];
    const CLOSE: &[char] = &[')', '）', ']', '］', '】', '〕', '」', '』', '}', '｝', '》'];
    let chars: Vec<char> = text.chars().collect();
    let mut groups = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !OPEN.contains(&chars[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && !CLOSE.contains(&chars[j]) {
            j += 1;
        }
        if j >= chars.len() {
            break;
        }
        let inner: String = chars[i + 1..j].iter().collect();
        if is_pick_group_text(&inner) {
            groups.push(inner);
        }
        i = j + 1;
    }
    groups
}

/// 反向括号 `）（` / `)(` 当组分隔符切分（`26.42.37）（26.42.47`）。
///
/// 只认「右括号紧跟左括号」的位置（中间允许空白）；没有这种写法时返回空。
fn reverse_bracket_groups(text: &str) -> Vec<String> {
    let is_close = |c: char| {
        matches!(c, ')' | '）' | ']' | '］' | '】' | '〕' | '」' | '』' | '}' | '｝' | '》')
    };
    let is_open = |c: char| {
        matches!(c, '(' | '（' | '[' | '［' | '【' | '〔' | '「' | '『' | '{' | '｛' | '《')
    };
    let chars: Vec<char> = text.chars().collect();
    let mut groups: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut found = false;
    let mut i = 0;
    while i < chars.len() {
        if is_close(chars[i]) {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && is_open(chars[j]) {
                groups.push(std::mem::take(&mut cur));
                found = true;
                i = j + 1;
                continue;
            }
        }
        cur.push(chars[i]);
        i += 1;
    }
    groups.push(cur);
    if !found {
        return Vec::new();
    }
    groups.retain(|s| !s.trim().is_empty());
    groups
}

/// 括号里的内容是不是号码（数字 / 生肖 / 头尾，可带分隔符）。
fn is_pick_group_text(s: &str) -> bool {
    let mut has_pick = false;
    for c in s.chars() {
        if c.is_ascii_digit() || is_zodiac(c) {
            has_pick = true;
        } else if !(c.is_whitespace() || is_separator(c) || matches!(c, '尾' | '头')) {
            return false;
        }
    }
    has_pick
}

/// 「十」作连接符的写法里的号码组（`26十6..24十6` → `["26+6", "24+6"]`）。
///
/// 这种写法中「十 / +」把号码连成一注，点号、逗号等其它符号才是组分隔符；
/// 连写的分隔符只算一次。
/// `+` / `＋` / `十` 是否真的夹在两个投注内容之间（号码 / 生肖 / 头尾），
/// 也就是号码链接符。玩法名之间的「+」（`复式三中三+二中二`）摘掉玩法词后
/// 也会残留一个「+」，但它两边不是号码，不能按链接写法处理。
fn has_pick_link(text: &str) -> bool {
    let is_pick = |c: char| c.is_ascii_digit() || is_zodiac(c) || matches!(c, '头' | '尾');
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !matches!(c, '+' | '＋' | '十') {
            continue;
        }
        let prev = chars[..i]
            .iter()
            .rev()
            .copied()
            .find(|c| !c.is_whitespace());
        let next = chars[i + 1..]
            .iter()
            .copied()
            .find(|c| !c.is_whitespace());
        if prev.is_some_and(is_pick) && next.is_some_and(is_pick) {
            return true;
        }
    }
    false
}

fn linked_pick_groups(text: &str) -> Vec<String> {
    let is_group_sep =
        |c: char| matches!(c, '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／');
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '.' || c == '．' {
            while matches!(chars.peek(), Some('.') | Some('．')) {
                chars.next();
            }
            out.push(std::mem::take(&mut cur));
        } else if is_group_sep(c) {
            while chars.peek().is_some_and(|n| is_group_sep(*n)) {
                chars.next();
            }
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out.retain(|s| !s.trim().is_empty());
    out
}

/// 从原文推断「没约定过」的组分隔符。
///
/// 约定好的分隔符（逗号 / 斜杠 / 括号 / `一` / `\` …）走固定逻辑；这里兜底
/// 处理以后才出现的新符号：找出不在任何已知集合里的符号，逐个试着切分，
/// 如果切出的**每一段**都是有效号码组（至少 2 个号码 / 生肖 / 尾数），
/// 就认为它是组分隔符。多个候选时取切出段数最多的。
fn infer_group_symbol_groups(
    text: &str,
    settings: &KeywordSettings,
) -> Option<Vec<String>> {
    // 结构性符号不可能是组分隔符（金额 / 备注 / 引号等）。
    const EXCLUDE: &[char] = &[
        '=', '#', '＃', '+', '＋', ':', '：', '"', '\'', '`', '^', '_', '*', '&', '%', '@', '!',
        '?', '！', '？', '$', '¥', '￥',
    ];
    let known_mark = |c: char| {
        is_separator(c)
            || is_group_separator(c)
            || "【】[]［］〔〕{}｛｝「」『』《》<>".contains(c)
            || matches!(c, '一' | '。' | '…')
    };
    let mut candidates: Vec<char> = Vec::new();
    for c in text.chars() {
        if c.is_alphanumeric()
            || is_cjk(c)
            || c.is_whitespace()
            || known_mark(c)
            || EXCLUDE.contains(&c)
        {
            continue;
        }
        if !candidates.contains(&c) {
            candidates.push(c);
        }
    }
    let mut best: Option<Vec<String>> = None;
    for c in candidates {
        let segments: Vec<String> = text
            .split(c)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if segments.len() < 2 {
            continue;
        }
        let valid = segments.iter().all(|seg| {
            let picks = strip_all_play_keywords(seg, settings);
            normalize_content(&apply_variants(&picks, settings))
                .split(',')
                .filter(|t| !t.is_empty())
                .count()
                >= 2
        });
        if !valid {
            continue;
        }
        if best.as_ref().is_none_or(|b| segments.len() > b.len()) {
            best = Some(segments);
        }
    }
    best
}

/// 把号码区拆成若干组。
///
/// 只有用中文顿号/逗号/分号分隔、并且**每一段都至少有两个号码**时才按多组理解：
/// `20.04.01，37.36.16` → 两组；`1，2，3，4` → 还是一组（逗号只是号码分隔符）。
fn split_pick_groups(text: &str, settings: &KeywordSettings) -> Vec<String> {
    let is_sep =
        |c: char| matches!(c, '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／');
    if !text.chars().any(is_sep) {
        return vec![text.to_string()];
    }
    let mut groups: Vec<(String, usize)> = Vec::new();
    for seg in text.split(is_sep) {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let norm = normalize_content(&apply_variants(seg, settings));
        let count = norm.split(',').filter(|t| !t.is_empty()).count();
        if count == 0 {
            continue;
        }
        groups.push((seg.to_string(), count));
    }
    if groups.len() >= 2 && groups.iter().all(|(_, n)| *n >= 2) {
        groups.into_iter().map(|(s, _)| s).collect()
    } else {
        vec![text.to_string()]
    }
}

/// 多个号码组之间隔了两个及以上空格（或制表符）时，按空格分段：
/// `1+18     1+24     24+18` 是三注，而不是一注六个号。
/// 只认「每段都是至少两个纯数字」的写法，避免把生肖列表拆开。
fn split_space_groups(content: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = content.chars().collect();
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            let ws_start = i;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let strong = i - ws_start >= 2
                || chars[ws_start..i].iter().any(|c| *c == '\t');
            if strong {
                parts.push(chars[start..ws_start].iter().collect());
                start = i;
            }
        } else {
            i += 1;
        }
    }
    parts.push(chars[start..].iter().collect());

    let mut groups: Vec<String> = Vec::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let normalized = normalize_content(part);
        if normalized.is_empty() {
            return None;
        }
        groups.push(normalized);
    }
    if groups.len() < 2 {
        return None;
    }
    let all_numeric = groups.iter().all(|group| {
        let tokens: Vec<&str> = group
            .split(',')
            .filter(|t| !t.is_empty())
            .collect();
        tokens.len() >= 2
            && tokens
                .iter()
                .all(|t| t.chars().all(|c| c.is_ascii_digit()))
    });
    all_numeric.then_some(groups)
}

/// 号码组之间只用一个空格隔开（`09-24-36 18-20-36 …`），且每一段都恰好是
/// 这个组合玩法一注所需的号码数时，按每组各出一注。
///
/// 单个空格通常只是号码分隔符（`01 02 03`），但「连字符分组 + 空格分注」的
/// 写法很常见；只有每段号码数都等于玩法档位时才敢这样拆。
fn split_number_groups_by_space(content: &str, size: usize) -> Option<Vec<String>> {
    let parts: Vec<&str> = content.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let mut groups: Vec<String> = Vec::with_capacity(parts.len());
    for part in parts {
        let normalized = normalize_content(part);
        let tokens: Vec<&str> = normalized.split(',').filter(|t| !t.is_empty()).collect();
        if tokens.len() != size || !tokens.iter().all(|t| t.chars().all(|c| c.is_ascii_digit())) {
            return None;
        }
        groups.push(normalized);
    }
    Some(groups)
}

/// 按组分隔符切出原文区间（保留区间坐标，便于把金额归到某一组）。
fn split_range_segments(line: &str) -> Vec<(usize, usize)> {
    let is_sep =
        |c: char| matches!(c, '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／');
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in line.char_indices() {
        if is_sep(c) {
            out.push((start, i));
            start = i + c.len_utf8();
        }
    }
    out.push((start, line.len()));
    out
}

/// 多组时逐组解析：每组自己的号码、玩法和金额。
/// 没写金额的组沿用上一组的金额；所有组都没写时用整行金额。
fn plan_groups(
    line: &str,
    settings: &KeywordSettings,
    line_stake: Option<Stake>,
    expected_groups: usize,
) -> Option<Vec<(String, Option<Stake>)>> {
    let mut groups: Vec<(String, Option<Stake>)> = Vec::new();
    let mut ambiguous = false;
    for (a, b) in split_range_segments(line) {
        let seg = line[a..b].trim();
        if seg.is_empty() {
            continue;
        }
        let hits = find_play_hits(seg, settings);
        let (mut stakes, mut cleaned) = extract_stakes(seg, settings, &hits, false);
        // 这一组自己写了组合玩法、号码刚好够数、后面只跟一个裸数字：
        // 那个数字就是这一组的金额（如 `32-36-39三中三10`）。
        if stakes.is_empty() && hits.len() == 1 {
            let (guessed, guessed_cleaned) = extract_stakes(seg, settings, &hits, true);
            if guessed.len() == 1 && matches!(guessed[0].stake.kind, StakeKind::Guessed) {
                let picks = strip_all_play_keywords(&guessed_cleaned, settings);
                let content = normalize_content(&apply_variants(&picks, settings));
                let mut tokens: Vec<&str> = Vec::new();
                for t in content.split(',').filter(|t| !t.is_empty()) {
                    if !tokens.contains(&t) {
                        tokens.push(t);
                    }
                }
                let all_numeric = tokens
                    .iter()
                    .all(|t| t.chars().all(|c| c.is_ascii_digit()));
                let ok = match hits[0].kind {
                    PlayKind::Combo(size) => all_numeric && tokens.len() == size,
                    _ => false,
                };
                if ok {
                    stakes = guessed;
                    cleaned = guessed_cleaned;
                }
            }
        }
        let picks = strip_all_play_keywords(&cleaned, settings);
        let content = normalize_content(&apply_variants(&picks, settings));
        if content.is_empty() {
            continue;
        }
        let count = content.split(',').filter(|t| !t.is_empty()).count();
        if count < 2 {
            // 单号码段：说明这里的分隔符只是号码分隔，不是分组。
            ambiguous = true;
            continue;
        }
        groups.push((content, stakes.last().map(|s| s.stake)));
    }
    if ambiguous || groups.len() != expected_groups || groups.len() < 2 {
        return None;
    }
    let mut prev: Option<Stake> = None;
    for (_, stake) in groups.iter_mut() {
        let chosen = stake.or(prev).or(line_stake);
        *stake = chosen;
        prev = chosen;
    }
    Some(groups)
}

const MULTI_ATTR_WORDS: &[&str] = &[
    "家禽", "野兽", "合大", "合小", "合单", "合双", "大单", "小单", "大双", "小双", "红波", "蓝波",
    "绿波", "红单", "蓝单", "绿单", "红双", "蓝双", "绿双", "红大", "蓝大", "绿大", "红小", "蓝小",
    "绿小",
    // 生肖分组类属性词（「前肖 / 天肖 / 琴棋书画 / 春夏秋冬」等），
    // 号码表在 settle::ATTR_ZODIAC_WORDS，按生肖换算。
    "前肖", "后肖", "吉美", "凶丑", "阴性", "阳性", "单笔", "双笔", "天肖", "地肖", "白边", "黑中",
    "女肖", "男肖", "红肖", "蓝肖", "绿肖", "琴", "棋", "书", "画", "春", "夏", "秋", "冬",
];
const SINGLE_ATTR_CHARS: &[char] = &['大', '小', '单', '双', '金', '木', '水', '火', '土'];

fn is_recognized_char(c: char) -> bool {
    c.is_whitespace()
        || is_separator(c)
        || "()（）[]【】「」『』{}<>《》".contains(c)
        // 手写注单里常见的备注分隔符（`50#`），程序本身按分隔符处理。
        || matches!(c, '#' | '＃')
        // 手写的乘法 / 成组符号（`5*38`）：分组按动态推断的间隔符处理。
        || matches!(c, '*' | '＊')
        // 多个玩法之间的连接词（三中三和三中二）
        || "和与兼反及或跟同".contains(c)
        || c.is_ascii_digit()
        || is_zodiac(c)
        || SINGLE_ATTR_CHARS.contains(&c)
        || is_cn_num_char(c)
}

/// 「关键词」设置里配置的所有词（玩法、金额、地区、乘法、区间、交集…）。
fn all_configured_keywords(settings: &KeywordSettings) -> Vec<&str> {
    let mut kws: Vec<&str> = Vec::new();
    for f in crate::keywords::ALL_FIELDS {
        kws.extend(settings.get(*f).iter().map(String::as_str));
    }
    // 固定写法同样算认识：总额写法 + 特码短写法「特」。
    kws.extend(["总共", "总计", "共计", "共", "计", "特"]);
    kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    kws
}

/// 内容里认不出的文字 / 符号（无用词汇）。
///
/// 规则：
/// - 「关键词」设置里任何一组的词都算认识；
/// - 替换词里出现过的原词 / 目标词也算认识；
/// - 属性词（大 / 小 / 红波…）、生肖、分隔符、括号、数字算认识；
/// - 其余汉字、英文字母、emoji、特殊符号都记下来（`三⭐` 的「⭐」、
///   `三中三 这样` 的「这样」），因为这些字会悄悄参与转换或被丢掉。
///
/// 用户 2026-12-03 定：凡是属性词 / 关键词 / 替换词都没配置的未知符号和
/// 文字，一律存疑，避免 `三⭐` 被当成普通分隔符后按默认特码算出错误注单。
fn useless_words(
    text: &str,
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut kws = all_configured_keywords(settings);
    // 替换词里出现过的词（原词和目标词）也算认识。
    for (from, to) in replacements {
        if !from.is_empty() {
            kws.push(from.as_str());
        }
        if !to.is_empty() {
            kws.push(to.as_str());
        }
    }
    kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;

    let recognized_at = |idx: usize| -> bool {
        if idx >= chars.len() {
            return true;
        }
        let c = chars[idx];
        if is_recognized_char(c) || c == '复' {
            return true;
        }
        if kws
            .iter()
            .any(|k| !k.is_empty() && starts_with_chars(&chars[idx..], k))
        {
            return true;
        }
        if MULTI_ATTR_WORDS
            .iter()
            .any(|w| starts_with_chars(&chars[idx..], w))
        {
            return true;
        }
        starts_with_chars(&chars[idx..], "复式")
    };

    while i < chars.len() {
        // 多字属性词优先于更短的关键词（`单笔` 不能被关键词「单」抢先吃掉）。
        if let Some(w) = MULTI_ATTR_WORDS
            .iter()
            .find(|w| starts_with_chars(&chars[i..], w))
        {
            i += w.chars().count();
            continue;
        }
        // 设置里的关键词一律认识（可能包含英文/符号，如 A、v、=）。
        if let Some(k) = kws
            .iter()
            .find(|k| !k.is_empty() && starts_with_chars(&chars[i..], k))
        {
            i += k.chars().count();
            continue;
        }
        let c = chars[i];
        if is_recognized_char(c) {
            if c.is_ascii_digit() {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i < chars.len() && (chars[i] == '尾' || chars[i] == '头') {
                    i += 1;
                }
                continue;
            }
            if is_cn_num_char(c) {
                while i < chars.len() && is_cn_num_char(chars[i]) {
                    i += 1;
                }
                let mut j = i;
                while j < chars.len() && chars[j] == ' ' {
                    j += 1;
                }
                if j < chars.len() && (chars[j] == '组' || chars[j] == '头' || chars[j] == '尾') {
                    i = j + 1;
                }
                // 中文数字本身不算无用词（`三星19.24.46二10` 里的「二」）。
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(w) = MULTI_ATTR_WORDS
            .iter()
            .find(|w| starts_with_chars(&chars[i..], w))
        {
            i += w.chars().count();
            continue;
        }
        if starts_with_chars(&chars[i..], "复式") {
            i += 2;
            continue;
        }
        if c == '复' {
            // 「复三中三」里的「复」是复式修饰词。
            i += 1;
            continue;
        }
        // 认不出的文字 / 符号：一直收到下一个认识的词为止。
        // 英文字母、emoji、特殊符号同样收进来：它们既不是关键词也不是
        // 替换词，会把 `三⭐` 这类写法悄悄拆成普通号码。
        let mut word = String::new();
        while i < chars.len() && !recognized_at(i) {
            word.push(chars[i]);
            i += 1;
        }
        if word.is_empty() {
            i += 1;
        } else if !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

/// 原文里已经写了乘法分隔符时，按**设置里的全部分隔词**拆出每个分组。
///
/// 不能只认第一个「拖」：设置里还有「碰 / t / T」或用户自己加的符号，
/// 只拆第一个会让其它符号被当成普通分隔符丢掉，拖注就「不生效」了。
///
/// 每个分组去掉括号后走通用号码规范化（补零、去无效词），再把组内号码排序，
/// 所以 `7-43-31拖4-28-40拖11-23-47-10-34` 会得到
/// `["07,31,43", "04,28,40", "10,11,23,34,47"]`。
fn explicit_drag_groups(content: &str, settings: &KeywordSettings) -> Option<Vec<String>> {
    let mut seps: Vec<&str> = settings
        .get(Field::Multiplication)
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    // 多字分隔词优先，避免「拖拖」这类写法先被单字「拖」切开。
    seps.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    seps.dedup();
    if seps.is_empty() || !seps.iter().any(|s| content.contains(s)) {
        return None;
    }
    let mut parts: Vec<String> = vec![content.to_string()];
    for sep in seps {
        parts = parts
            .into_iter()
            .flat_map(|part| {
                part.split(sep)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    let mut groups = Vec::new();
    for part in parts {
        let part = part
            .trim()
            .trim_matches(['(', ')', '（', '）', '「', '」', '[', ']', '【', '】']);
        let normalized = normalize_content(&apply_variants(part, settings));
        if normalized.is_empty() {
            return None;
        }
        groups.push(sort_group_tokens(&normalized));
    }
    if groups.len() < 2 {
        return None;
    }
    Some(groups)
}

/// 组内排序：号码按数值升序；生肖等非号码保持原来的相对顺序。
fn sort_group_tokens(s: &str) -> String {
    let mut tokens: Vec<&str> = s.split(',').filter(|t| !t.is_empty()).collect();
    tokens.sort_by_key(|t| t.parse::<u32>().ok());
    tokens.dedup();
    tokens.join(",")
}

/// 「猪拖虎拖鼠」这种没写玩法的拖注：返回 2~3 个生肖 / 尾数分组。
///
/// 这种写法既可能是二中二（两组）也可能是三中三（三组），不能默认按特码算，
/// 必须交人工确认。普通号码的拖注不在此列（`01拖02` 仍按特码理解）。
fn bare_drag_groups(content: &str, settings: &KeywordSettings) -> Option<Vec<String>> {
    let groups = explicit_drag_groups(content, settings)?;
    if !(2..=3).contains(&groups.len()) {
        return None;
    }
    let all_zodiac_or_tail = groups.iter().all(|g| {
        g.split(',')
            .filter(|t| !t.is_empty())
            .all(|t| is_single_zodiac(t) || is_tail_token(t))
    });
    all_zodiac_or_tail.then_some(groups)
}

/// 自动插入「拖」：把相邻的生肖 / 尾数（以及属性词）各算一个分组。
///
/// 与参考项目一致：
/// - 只用于组合玩法（调用方判断）；
/// - 行里写了「复式」→ 不插；
/// - 档位所需的组数不够（如三中三只有两个生肖 / 尾数）→ 调用方不插。
fn auto_drag_groups(content: &str) -> Option<Vec<String>> {
    if content.contains("复式") {
        return None;
    }
    let chars: Vec<char> = content.chars().collect();
    let mut groups: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_zodiac(c) {
            groups.push(c.to_string());
            i += 1;
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '尾' || chars[i] == '头') {
                groups.push(chars[start..=i].iter().collect());
                i += 1;
                continue;
            }
            // 出现普通号码：这行不是纯生肖/尾数分组，不自动插拖。
            return None;
        }
        if let Some(w) = MULTI_ATTR_WORDS
            .iter()
            .find(|w| starts_with_chars(&chars[i..], w))
        {
            groups.push((*w).to_string());
            i += w.chars().count();
            continue;
        }
        if SINGLE_ATTR_CHARS.contains(&c) {
            groups.push(c.to_string());
            i += 1;
            continue;
        }
        // 分隔符、无关文字：视为两组之间的内容。
        i += 1;
    }

    if groups.len() < 2 {
        return None;
    }
    Some(groups)
}

/// 右键「插入拖」：把一段生肖 / 属性词整理成 `「A」拖「B」…`。
///
/// 分组之外的文字（玩法、符号、号码）原样保留；两个分组之间写了什么都会被
/// 替换成分隔符。返回 `None` 表示这段文字里凑不出两组，菜单项置灰。
pub fn insert_drag_text(text: &str, settings: &KeywordSettings) -> Option<String> {
    let sep = settings
        .get(Field::Multiplication)
        .iter()
        .find(|k| !k.is_empty())
        .cloned()
        .unwrap_or_else(|| "拖".to_string());
    let mut plays: Vec<&str> = Vec::new();
    for g in crate::keywords::groups() {
        if g.section == Section::Play {
            plays.extend(settings.get(g.field).iter().map(String::as_str));
        }
    }
    plays.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));

    let mut changed = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        match insert_drag_line(line, &sep, &plays) {
            Some(s) => {
                changed = true;
                lines.push(s);
            }
            None => lines.push(line.to_string()),
        }
    }
    changed.then(|| lines.join("\n"))
}

fn insert_drag_line(line: &str, sep: &str, plays: &[&str]) -> Option<String> {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        let rest = &line[pos..];
        // 玩法关键词整段跳过，避免「双星」里的「双」被当成属性词。
        if let Some(kw) = plays
            .iter()
            .find(|kw| !kw.is_empty() && rest.starts_with(**kw))
        {
            i += kw.chars().count();
            continue;
        }
        // 阿拉伯数字：只有后面紧跟 尾 / 头 时才是分组词（3尾、1头）。
        if c.is_ascii_digit() {
            let mut j = i;
            while j < chars.len() && chars[j].1.is_ascii_digit() {
                j += 1;
            }
            if j < chars.len() && (chars[j].1 == '尾' || chars[j].1 == '头') {
                spans.push((pos, chars[j].0 + chars[j].1.len_utf8()));
                i = j + 1;
            } else {
                i = j;
            }
            continue;
        }
        // 中文数字头 / 尾：三头、二尾。
        if is_cn_num_char(c) {
            let mut j = i;
            while j < chars.len() && is_cn_num_char(chars[j].1) {
                j += 1;
            }
            if j < chars.len() && (chars[j].1 == '尾' || chars[j].1 == '头') {
                spans.push((pos, chars[j].0 + chars[j].1.len_utf8()));
                i = j + 1;
            } else {
                i = j;
            }
            continue;
        }
        if let Some(w) = MULTI_ATTR_WORDS.iter().find(|w| rest.starts_with(**w)) {
            spans.push((pos, pos + w.len()));
            i += w.chars().count();
            continue;
        }
        if is_zodiac(c) {
            spans.push((pos, pos + c.len_utf8()));
            i += 1;
            continue;
        }
        if SINGLE_ATTR_CHARS.contains(&c) {
            spans.push((pos, pos + c.len_utf8()));
            i += 1;
            continue;
        }
        i += 1;
    }

    if spans.len() < 2 {
        return None;
    }
    let mut out = String::with_capacity(line.len() + spans.len() * 4);
    out.push_str(line[..spans[0].0].trim_end_matches(['「', '」']));
    for (idx, (s, e)) in spans.iter().enumerate() {
        if idx > 0 {
            out.push_str(sep);
        }
        out.push('「');
        out.push_str(&line[*s..*e]);
        out.push('」');
    }
    let tail = &line[spans.last().unwrap().1..];
    out.push_str(tail.trim_start_matches(['「', '」']));
    Some(out)
}

fn starts_with_chars(chars: &[char], word: &str) -> bool {
    let n = word.chars().count();
    chars.len() >= n && word.chars().zip(chars.iter().copied()).all(|(w, c)| w == c)
}

/// 输出一条「拖」注：分组之间用乘法分隔符；`wrap` 为 true 时每个分组加括号。
fn emit_drag_bet(
    out: &mut ConvertOutput,
    regions: &[Region],
    play_name: &str,
    groups: &[String],
    stake: Option<Stake>,
    separator: &str,
    wrap: bool,
) {
    // 每个拖注分组内部也去重：`(01,01,02)` 按两个号码算。
    let groups: Vec<String> = groups
        .iter()
        .map(|g| dedup_combo_content(g))
        .collect();
    // 互碰组合数按实际号码交叉计算；同一组合里号码重复的跳过
    // （`特碰 马拖5尾` 里 01 同时属于两边时不产生 01-01 这一注）。
    let expanded: Vec<Vec<u32>> = groups
        .iter()
        .map(|g| crate::settle::group_numbers(g))
        .collect();
    let drag_count = crate::settle::distinct_drag_count(&expanded).max(1.0);
    let drag_count = drag_count.max(1.0);
    let display = if wrap {
        groups
            .iter()
            .map(|g| format!("({g})"))
            .collect::<Vec<_>>()
            .join(separator)
    } else {
        groups.join(separator)
    };

    let stake_value = stake.unwrap_or(Stake {
        amount: 0.0,
        kind: StakeKind::Guessed,
        ambiguous_per_group: false,
        bought: false,
    });
    let has_stake = stake_value.amount > 0.0;
    // 「每组总额」对拖注 / 组合玩法按参考项目的口径就是每注金额（每组各一份），
    // 不再除以组合数；只有「总金额」才需要摊。
    let total_kind = matches!(stake_value.kind, StakeKind::Total);
    let per_bet = if !has_stake {
        0.0
    } else if total_kind {
        stake_value.amount / drag_count
    } else {
        stake_value.amount
    };
    let contribution = if !has_stake {
        0.0
    } else if total_kind {
        stake_value.amount
    } else {
        stake_value.amount * drag_count
    };

    for r in regions {
        let line_text = if !has_stake {
            format!("{} {} {}", r.char(), play_name, display)
        } else {
            format!(
                "{} {} {} 各组 {}",
                r.char(),
                play_name,
                display,
                fmt_amount(per_bet)
            )
        };
        let (content_col, stake_col) = split_columns(&line_text, r.char(), play_name);
        out.bets.push(BetItem {
            line: line_text.clone(),
            lottery: r.name().to_string(),
            play: play_name.to_string(),
            content: content_col,
            stake: stake_col,
            bets: drag_count,
            amount: contribution,
            attr_total: false,
            validate_content: None,
        });
        out.text.push_str(&line_text);
        out.text.push('\n');
        out.total_stake += contribution;
    }
}

/// 组合玩法（三中三 / 二中二 / 三中二 / 特碰 / 二全中）把生肖、尾数、头数
/// 展开成具体号码，与参考项目一致：
/// `特碰 鸡` → `10,22,34,46`。
///
/// 只有全部 token 都能展开时才返回 Some；遇到属性词等无法简单展开的内容
/// 返回 None，保留原来的写法。
fn expand_combo_content(content: &str) -> Option<String> {
    let tokens: Vec<&str> = content
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    let mut out: Vec<u32> = Vec::new();
    let push = |n: u32, out: &mut Vec<u32>| {
        if (1..=49).contains(&n) && !out.contains(&n) {
            out.push(n);
        }
    };
    let tail_of = |t: &str| -> Option<u32> {
        let d = t.strip_suffix('尾')?;
        if d.chars().count() == 1 {
            d.parse::<u32>().ok().filter(|n| *n <= 9)
        } else {
            None
        }
    };
    let head_of = |t: &str| -> Option<u32> {
        let d = t.strip_suffix('头')?;
        if d.chars().count() == 1 {
            d.parse::<u32>().ok().filter(|n| *n <= 4)
        } else {
            None
        }
    };
    // 先直接号码（保持原顺序），再生肖，再尾数 / 头数。
    for t in &tokens {
        if let Ok(n) = t.parse::<u32>() {
            push(n, &mut out);
        }
    }
    for t in &tokens {
        if is_single_zodiac(t) {
            for n in crate::settle::zodiac_numbers(t)? {
                push(n, &mut out);
            }
        }
    }
    for t in &tokens {
        if let Some(d) = tail_of(t) {
            for n in crate::settle::tail_numbers(d) {
                push(n, &mut out);
            }
        }
    }
    for t in &tokens {
        if let Some(h) = head_of(t) {
            for n in crate::settle::head_group_numbers(h) {
                push(n, &mut out);
            }
        }
    }
    // 属性词（大小单双 / 波色 / 五行 / 家禽野兽…）同样展开成号码，
    // 这样组合玩法也能写 `三中三 蓝波 各10`。
    for t in &tokens {
        if let Some(nums) = crate::settle::attr_numbers(t) {
            for n in nums {
                push(n, &mut out);
            }
        }
    }
    // 还有认不出的 token 就不展开，保持原内容。
    for t in &tokens {
        let known = t.parse::<u32>().is_ok()
            || is_single_zodiac(t)
            || tail_of(t).is_some()
            || head_of(t).is_some()
            || crate::settle::attr_numbers(t).is_some();
        if !known {
            return None;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(
            out.iter()
                .map(|n| format!("{n:02}"))
                .collect::<Vec<_>>()
                .join(","),
        )
    }
}

/// 组合类玩法里重复的号码 / 生肖 / 尾数只保留一次，出现顺序不变。
fn dedup_combo_content(s: &str) -> String {
    let mut tokens: Vec<&str> = Vec::new();
    for token in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if !tokens.contains(&token) {
            tokens.push(token);
        }
    }
    tokens.join(",")
}

/// 按拖注分组输出一注：分组数刚好等于玩法档位时按互碰；否则退回复式号码池。
fn emit_combo_groups(
    out: &mut ConvertOutput,
    regions: &[Region],
    name: &str,
    kind: PlayKind,
    groups: &[String],
    stake: Option<Stake>,
    separator: &str,
) {
    if let PlayKind::Combo(size) = kind {
        if groups.len() == size {
            emit_drag_bet(out, regions, name, groups, stake, separator, true);
            return;
        }
        if groups.len() < size {
            // 明确写了「拖」但分组不够：保留拖写法，交给校验报失败，
            // 不能悄悄变成复式。
            emit_drag_bet(out, regions, name, groups, stake, separator, true);
            return;
        }
        // 分组多于档位：参考项目回退成复式号码池。
    }
    let mut nums: Vec<u32> = Vec::new();
    for group in groups {
        for n in crate::settle::group_numbers(group) {
            if !nums.contains(&n) {
                nums.push(n);
            }
        }
    }
    nums.sort_unstable();
    if nums.is_empty() {
        return;
    }
    let content = nums
        .iter()
        .map(|n| format!("{n:02}"))
        .collect::<Vec<_>>()
        .join(",");
    emit_bet(out, regions, name, kind, &content, stake);
}

fn emit_bet(
    out: &mut ConvertOutput,
    regions: &[Region],
    base_name: &str,
    base_kind: PlayKind,
    content: &str,
    stake: Option<Stake>,
) {
    let stake = stake.unwrap_or(Stake {
        amount: 0.0,
        kind: StakeKind::Guessed,
        ambiguous_per_group: false,
        bought: false,
    });
    let has_stake = stake.amount > 0.0;
    // 连尾只能写尾数、连肖只能写生肖：用户直接写数字时自动补齐 / 映射。
    let normalized = normalize_lian_content(content, base_kind, base_name);
    let content = normalized.as_ref();
    // 「连肖 / 连尾 / 不中」没写档位时，按内容数量补出真实档位。
    let (play_name, play_kind) = adjust_generic_play(&(base_name.to_string(), base_kind), content);
    // 三中三 / 二中二 / 三中二 / 特碰等组合玩法：生肖展开成号码，
    // 重复号码只算一个。校验仍按展开前的内容判断（生肖 / 尾数本身覆盖
    // 多个号码，单个「0尾」也算凑够二中二），所以另存一份原始内容。
    let validate_content = matches!(play_kind, PlayKind::Combo(_))
        .then(|| content.to_string());
    let deduped = matches!(play_kind, PlayKind::Combo(_)).then(|| {
        expand_combo_content(content).unwrap_or_else(|| dedup_combo_content(content))
    });
    let content = deduped.as_deref().unwrap_or(content);
    let tokens: Vec<&str> = content.split(',').filter(|s| !s.is_empty()).collect();
    // 单个属性词（`家禽各包1000`）只有一个组，每组总额就是整行总额。
    let single_attr =
        play_kind == PlayKind::Special && tokens.len() == 1 && is_special_attr(content);
    // 特码「每组总额」（`蛇猪鸡各包1000`）：每个生肖/尾数/号码组各 1000。
    let per_group = has_stake
        && play_kind == PlayKind::Special
        && matches!(stake.kind, StakeKind::PerGroup)
        && !single_attr;
    if per_group {
        let groups: Vec<Vec<u32>> = tokens
            .iter()
            .map(|t| crate::settle::token_numbers(t))
            .collect();
        if groups.iter().all(|g| !g.is_empty()) {
            emit_special_per_group(out, regions, &play_name, &tokens, &groups, stake.amount);
            return;
        }
    }
    let attr_total = play_kind == PlayKind::Special
        && ((matches!(stake.kind, StakeKind::Total | StakeKind::Guessed)
            && is_special_attr(content))
            || (matches!(stake.kind, StakeKind::PerGroup) && single_attr));
    let per_bet = if has_stake {
        per_stake(&play_kind, content, stake)
    } else {
        None
    };
    // 参考项目里只有特码/平码用「各数」，其余玩法统一用「各组」。
    let prefix = if matches!(play_kind, PlayKind::Special | PlayKind::FlatNumber) {
        "各数"
    } else {
        "各组"
    };

    // 总金额 = 每注金额 × 展开后的实际注数；总额/属性词总额写法直接用原金额。
    let output_bets = bet_count(&play_kind, content);
    let contribution = if !has_stake {
        0.0
    } else if attr_total {
        stake.amount
    } else if matches!(stake.kind, StakeKind::Total) {
        // 号码不够一档时组合数是 0，总额也不该再算进这张无效注单。
        if output_bets > 0.0 { stake.amount } else { 0.0 }
    } else {
        stake.amount * output_bets
    };

    for r in regions {
        out.total_stake += contribution;
        let line_text = if !has_stake {
            format!("{} {} {}", r.char(), play_name, content)
        } else if attr_total {
            format!(
                "{} {} {}共{}",
                r.char(),
                play_name,
                content,
                fmt_amount(stake.amount)
            )
        } else {
            let amount = if matches!(stake.kind, StakeKind::Total) {
                per_bet.unwrap_or(stake.amount)
            } else {
                stake.amount
            };
            format!(
                "{} {} {} {} {}",
                r.char(),
                play_name,
                content,
                prefix,
                fmt_amount(amount)
            )
        };

        // 明细列的「内容 / 一注」直接从转换结果里切出来：
        // 去掉行首「彩种 玩法」和行尾金额，剩下的就是内容。
        let (content_col, stake_col) = split_columns(&line_text, r.char(), &play_name);

        out.bets.push(BetItem {
            line: line_text.clone(),
            lottery: r.name().to_string(),
            play: play_name.clone(),
            content: content_col,
            stake: stake_col,
            bets: output_bets,
            amount: contribution,
            attr_total,
            validate_content: validate_content.clone(),
        });
        out.text.push_str(&line_text);
        out.text.push('\n');
    }
}

/// 特码「每组总额」（`蛇猪鸡各包1000`）：每个写出来的组各 1000。
///
/// 组的号码数一样时一行能写准，保留原来的生肖写法（`蛇,猪,鸡 各数 250`）；
/// 组大小不一（马 5 个号、其余 4 个）时一行写不出两个每号金额，按每号金额
/// 拆成多行、号码展开 —— 与参考项目 `formatConverter.ts` 的特码分支一致。
fn emit_special_per_group(
    out: &mut ConvertOutput,
    regions: &[Region],
    play: &str,
    tokens: &[&str],
    groups: &[Vec<u32>],
    per_group: f64,
) {
    let uniform = groups.iter().all(|g| g.len() == groups[0].len());
    if uniform {
        let size = groups[0].len().max(1) as f64;
        let per_number = round2(per_group / size);
        let contribution = per_group * groups.len() as f64;
        let content = tokens.join(",");
        let bets = groups.iter().map(Vec::len).sum::<usize>() as f64;
        for r in regions {
            out.total_stake += contribution;
            let line = format!(
                "{} {} {} 各数 {}",
                r.char(),
                play,
                content,
                fmt_amount(per_number)
            );
            let (content_col, stake_col) = split_columns(&line, r.char(), play);
            out.bets.push(BetItem {
                line: line.clone(),
                lottery: r.name().to_string(),
                play: play.to_string(),
                content: content_col,
                stake: stake_col,
                bets,
                amount: contribution,
                attr_total: false,
                validate_content: None,
            });
            out.text.push_str(&line);
            out.text.push('\n');
        }
        return;
    }

    // 组大小不一：按每号的金额分桶，同一档展开成一行号码。
    let mut buckets: BTreeMap<i64, BTreeSet<u32>> = BTreeMap::new();
    for nums in groups {
        let per_number = round2(per_group / nums.len().max(1) as f64);
        let key = (per_number * 100.0).round() as i64;
        buckets.entry(key).or_default().extend(nums.iter().copied());
    }
    for (key, nums) in buckets {
        let per_number = key as f64 / 100.0;
        let bets = nums.len() as f64;
        let contribution = round2(per_number * bets);
        let content = nums
            .iter()
            .map(|n| format!("{n:02}"))
            .collect::<Vec<_>>()
            .join(",");
        for r in regions {
            out.total_stake += contribution;
            let line = format!(
                "{} {} {} 各数 {}",
                r.char(),
                play,
                content,
                fmt_amount(per_number)
            );
            let (content_col, stake_col) = split_columns(&line, r.char(), play);
            out.bets.push(BetItem {
                line: line.clone(),
                lottery: r.name().to_string(),
                play: play.to_string(),
                content: content_col,
                stake: stake_col,
                bets,
                amount: contribution,
                attr_total: false,
                validate_content: None,
            });
            out.text.push_str(&line);
            out.text.push('\n');
        }
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

// ---------------- 地区 ----------------

fn strip_regions(line: &str, settings: &KeywordSettings) -> (String, Vec<Region>) {
    let mut text = line.to_string();
    let mut found: Vec<Region> = Vec::new();
    let add = |r: Region, found: &mut Vec<Region>| {
        if !found.contains(&r) {
            found.push(r);
        }
    };

    // 「两边 / 三边」是地区合称：先摘掉，再按合称补上对应地区。
    for kw in settings.get(Field::BothSides) {
        if !kw.is_empty() && text.contains(kw.as_str()) {
            text = text.replace(kw.as_str(), " ");
            add(Region::HongKong, &mut found);
            add(Region::Macau, &mut found);
        }
    }
    for kw in settings.get(Field::ThreeSides) {
        if !kw.is_empty() && text.contains(kw.as_str()) {
            text = text.replace(kw.as_str(), " ");
            add(Region::HongKong, &mut found);
            add(Region::Macau, &mut found);
            add(Region::OldMacau, &mut found);
        }
    }

    // 最长关键词优先，避免「老澳门」被拆成「老」+「澳门」。
    let mut pairs: Vec<(&str, Region)> = Vec::new();
    for kw in settings.get(Field::OldMacau) {
        pairs.push((kw.as_str(), Region::OldMacau));
    }
    for kw in settings.get(Field::HongKong) {
        pairs.push((kw.as_str(), Region::HongKong));
    }
    for kw in settings.get(Field::Macau) {
        pairs.push((kw.as_str(), Region::Macau));
    }
    // 常见错写「奥们 / 澳们」也是澳门。
    pairs.push(("奥们", Region::Macau));
    pairs.push(("澳们", Region::Macau));
    pairs.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    for (kw, region) in pairs {
        if !kw.is_empty() && text.contains(kw) {
            text = text.replace(kw, " ");
            add(region, &mut found);
        }
    }

    // 与其他地区共用一行时，按参考项目的固定顺序输出：港、澳、老。
    found.sort_by_key(|r| match r {
        Region::HongKong => 0,
        Region::Macau => 1,
        Region::OldMacau => 2,
    });
    (text, found)
}

/// 一行里命中的地区集合（不关心剥离后的正文），用于整段判定。
fn line_regions(line: &str, settings: &KeywordSettings) -> Vec<Region> {
    strip_regions(line, settings).1
}

/// 纯地区头行：整行只有地区关键词（可带空白 / 标点），没有下注内容。
fn is_region_header(line: &str, settings: &KeywordSettings) -> bool {
    let (rest, regions) = strip_regions(line, settings);
    !regions.is_empty() && !has_content(&rest)
}

/// 文本结尾是不是地区词（`… 各50澳`）。
fn ends_with_region(text: &str, settings: &KeywordSettings) -> bool {
    let mut kws: Vec<&str> = Vec::new();
    for field in [Field::OldMacau, Field::HongKong, Field::Macau] {
        kws.extend(settings.get(field).iter().map(String::as_str));
    }
    kws.extend(["奥们", "澳们"]);
    kws.iter()
        .any(|kw| !kw.is_empty() && text.trim_end().ends_with(kw))
}

/// `各50澳.香`、`澳。港`：点号 / 句号两边都是地区词时，它只是地区之间的
/// 分隔符，不是备注分块符（否则后面的地区单独成块，作用不到号码上）。
fn dot_joins_regions(left: &str, right: &str, settings: &KeywordSettings) -> bool {
    ends_with_region(left, settings) && is_region_header(right, settings)
}

/// `…复式特碰。3中3。每组各10`：句号紧跟在玩法词后面、后面又是这一注的
/// 每注 / 每组金额时，它只是标点，不是备注分块符；否则拆开后「3中3」
/// 单独成块、没有号码，玩法就丢了。
fn dot_joins_play_amount_notes(
    left: &str,
    right: &str,
    settings: &KeywordSettings,
) -> bool {
    if !line_has_picks(left, settings) {
        return false;
    }
    // 左边必须以玩法词结尾（`…复式特碰`），说明句号后面是同一注的补充说明。
    let left_trim = left.trim_end();
    let ends_with_play = find_play_hits(left_trim, settings)
        .iter()
        .any(|h| h.end == left_trim.len());
    if !ends_with_play {
        return false;
    }
    // 右边要有每注 / 每组金额；「=30」这种总额汇总仍然按分块处理。
    let (stakes, _) = extract_stakes(right, settings, &[], false);
    stakes
        .iter()
        .any(|h| !matches!(h.stake.kind, StakeKind::Total))
}

/// `碰` 作为拖注分隔符时两边应该各有一组投注内容（号码 / 生肖 / 属性词）。
/// 如果两边不是这类内容，这个字更可能是指「特碰」，交人工复核。
fn lone_peng_ambiguous(line: &str, settings: &KeywordSettings) -> bool {
    let hits = find_play_hits(line, settings);
    for (idx, c) in line.char_indices() {
        if c != '碰' {
            continue;
        }
        let end = idx + c.len_utf8();
        // 「特碰」或其它用户配置的玩法词里的「碰」不算单独一个字。
        if hits.iter().any(|h| h.start <= idx && end <= h.end) {
            continue;
        }
        if !ends_with_pick(&line[..idx]) || !starts_with_pick(&line[end..]) {
            return true;
        }
    }
    false
}

/// 行里的「碰」两边紧挨着的都是数字（`05碰38`）：没写玩法时，
/// 它既可能是分隔符，也可能是「特碰」的简写。
fn peng_between_numbers(line: &str) -> bool {
    let Some(pos) = line.find('碰') else {
        return false;
    };
    let left = line[..pos]
        .chars()
        .rev()
        .find(|c| !c.is_whitespace() && !is_separator(*c));
    let right = line[pos + '碰'.len_utf8()..]
        .chars()
        .find(|c| !c.is_whitespace() && !is_separator(*c));
    matches!(left, Some(c) if c.is_ascii_digit())
        && matches!(right, Some(c) if c.is_ascii_digit())
}

fn trim_pick_edges(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace()
            || is_separator(c)
            || "()（）[]【】「」『』{}<>《》".contains(c)
    })
}

fn is_pick_token_start(s: &str) -> bool {
    let Some(c) = s.chars().next() else {
        return false;
    };
    c.is_ascii_digit()
        || is_zodiac(c)
        || matches!(c, '头' | '尾')
        || MULTI_ATTR_WORDS.iter().any(|w| s.starts_with(w))
        || SINGLE_ATTR_CHARS.contains(&c)
}

fn starts_with_pick(s: &str) -> bool {
    is_pick_token_start(trim_pick_edges(s))
}

fn ends_with_pick(s: &str) -> bool {
    let s = trim_pick_edges(s);
    let Some(c) = s.chars().last() else {
        return false;
    };
    c.is_ascii_digit()
        || is_zodiac(c)
        || matches!(c, '头' | '尾')
        || MULTI_ATTR_WORDS.iter().any(|w| s.ends_with(w))
        || SINGLE_ATTR_CHARS.contains(&c)
}

/// 行中间出现紧贴彩种词的数字（`…=15澳，香5` 的「香5」）：这个数字可能是
/// 跟在彩种后面的**金额**（与前面的「15澳」对称），也可能是号码。行首的
/// 彩种前缀不算（`港5,6,7各10` 是正常的「彩种 + 号码」）。
fn region_followed_by_bare_number(
    line: &str,
    settings: &KeywordSettings,
) -> Option<String> {
    let trimmed = line.trim_start();
    let mut kws: Vec<&str> = Vec::new();
    for f in [Field::HongKong, Field::Macau, Field::OldMacau] {
        kws.extend(settings.get(f).iter().map(String::as_str));
    }
    // 长关键词优先，避免「香港5」先被「港」截断。
    kws.sort_by_key(|k| std::cmp::Reverse(k.chars().count()));
    // 行首彩种前缀 + 号码是正常写法（`港5,6,7各10`、`香港33-34-35各66`）。
    // 多字彩种词里还含单字词（香港→港、澳门→门、老澳门→老），只跳过 pos 0
    // 会漏掉第二个字起头的「港33」，所以整段行首彩种词一起跳过。
    // 切块后会补上玩法词（`二中二 香5×38`），行首的玩法 + 彩种同样属于正常
    // 前缀，一并跳过，否则会把补进去的彩种词当成「行中间紧贴数字」。
    let mut prefixes: Vec<&str> = kws.clone();
    for g in crate::keywords::groups() {
        if g.section == Section::Play {
            prefixes.extend(settings.get(g.field).iter().map(String::as_str));
        }
    }
    prefixes.retain(|k| !k.is_empty());
    prefixes.sort_by_key(|k| std::cmp::Reverse(k.chars().count()));
    let mut leading_len = 0;
    loop {
        let rest = &trimmed[leading_len..];
        let skip_ws = rest.len() - rest.trim_start().len();
        let rest = &rest[skip_ws..];
        let Some(kw) = prefixes.iter().find(|kw| rest.starts_with(**kw)) else {
            break;
        };
        leading_len += skip_ws + kw.len();
    }
    for (pos, _) in trimmed.char_indices() {
        if pos < leading_len {
            continue;
        }
        for kw in &kws {
            if kw.is_empty() {
                continue;
            }
            let Some(rest) = trimmed[pos..].strip_prefix(kw) else {
                continue;
            };
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(format!("{kw}{digits}"));
            }
        }
    }
    None
}

/// 整段（空行分隔的块）里每一行最终归属的地区集合。
///
/// 与参考项目 `frontend/src/core/lottery/regions.ts` 的 `resolveParagraphRegions`
/// 同一口径：
///   1) 整段没有地区关键词 → 每行都用默认地区（澳门）。
///   2) 整段只有一种地区 → 每行都是它（关键词写在哪一行都一样，不再逐行向下继承）。
///   3) 段首 / 段尾那一行写了 ≥2 个地区 → 整段声明，每行都按那一行的地区集合输出；
///      不挑是哪几个地区（`港 澳`、`澳门 老澳门`、`老 港` 同一个口径）。
///   3b) 段内有**纯地区头行**（整行只有彩种词）→ 按头行位置分段：头行只作用于
///      它后面、下一个头行之前的内容。连续写的多个头行合并成一段声明；段内
///      号码行自己写的地区也并入该段。`香` ↵ 号码 ↵ `澳` ↵ 号码 → 前一组香港、
///      后一组澳门；`澳门` ↵ `老澳门` ↵ 号码 → 号码出澳门 + 老澳门。
///   4) 其余：自己写了地区的行用自己的，没写的行用默认地区。
fn resolve_paragraph_regions(
    per_line: &[Vec<Region>],
    default_region: Region,
    pure_header: &[bool],
    play_header: &[bool],
) -> (Vec<Vec<Region>>, bool) {
    let mut union: Vec<Region> = Vec::new();
    for ids in per_line {
        for &id in ids {
            if !union.contains(&id) {
                union.push(id);
            }
        }
    }

    if union.is_empty() {
        return (vec![vec![default_region]; per_line.len()], false);
    }
    if union.len() == 1 {
        return (per_line.iter().map(|_| vec![union[0]]).collect(), false);
    }

    // 段首写了多个地区（`港澳`），后面某行又明确写了自己的地区（`澳`）：
    // 从该行起改用该行地区，段首声明只影响它前面的行。
    if per_line.first().is_some_and(|ids| ids.len() >= 2)
        && per_line
            .iter()
            .skip(1)
            .any(|ids| !ids.is_empty() && *ids != per_line[0])
    {
        let mut current = per_line[0].clone();
        let mut resolved = Vec::with_capacity(per_line.len());
        for ids in per_line {
            if !ids.is_empty() {
                current = ids.clone();
            }
            resolved.push(current.clone());
        }
        return (resolved, false);
    }

    // 段首 / 段尾那一行写了 ≥2 个地区 → 整段声明。这一条比下面的「独立头行
    // 合并」更强：段尾的 `港澳` 会把同段中间行自己写的 `老` 盖掉。
    let last = per_line.len().saturating_sub(1);
    if let Some(decl) = per_line
        .iter()
        .enumerate()
        .find(|(i, ids)| ids.len() >= 2 && (*i == 0 || *i == last))
        .map(|(_, ids)| ids.clone())
    {
        let resolved: Vec<Vec<Region>> = per_line
            .iter()
            .map(|ids| {
                // 这一行自己写了地区、且都在整段声明里：保留这一行自己的写法。
                // 例如 `…一组10新` + 后面几行 `…各1新香`：第一行只出澳门，
                // 不要被段尾的「新香」复制成澳门 + 香港两份。
                if !ids.is_empty() && ids.iter().all(|r| decl.contains(r)) {
                    ids.clone()
                } else {
                    decl.clone()
                }
            })
            .collect();
        return (resolved, false);
    }

    // 段内有独立彩种头行：按头行位置分段，头行只影响它后面的内容，直到下一个头行。
    //   香          ← 第 1 段
    //   9-5-2 三中三3
    //   澳          ← 第 2 段
    //   特碰各10
    //   17.24       ← 跟第 2 段
    // 连续写在一起的多个头行（`澳门` ↵ `老澳门`）合并成一段声明；段内号码行
    // 自己写的地区也并入这一段（`老澳门` + `港 特码…` → 两行都出港 + 老）。
    if pure_header.iter().any(|is_header| *is_header) {
        // 头行声明一种彩种、号码行又写了别的彩种：合并出两份，但两者的关系
        // 不明确（头行的地区可能只是上一段遗留），交人工复核。
        let conflict = per_line
            .iter()
            .enumerate()
            .any(|(i, ids)| !pure_header.get(i).copied().unwrap_or(false) && !ids.is_empty());
        let mut resolved: Vec<Vec<Region>> = vec![Vec::new(); per_line.len()];
        let mut i = 0;
        // 第一个头行之前的内容没有段声明，仍按自己写的地区 / 默认地区。
        while i < per_line.len() && !pure_header[i] {
            resolved[i] = if per_line[i].is_empty() {
                vec![default_region]
            } else {
                per_line[i].clone()
            };
            i += 1;
        }
        while i < per_line.len() {
            let section_start = i;
            let mut declared: Vec<Region> = Vec::new();
            // 连续的纯地区头行合并为一段声明。
            while i < per_line.len() && pure_header[i] {
                for &r in &per_line[i] {
                    if !declared.contains(&r) {
                        declared.push(r);
                    }
                }
                i += 1;
            }
            // 头行到下一个头行之间的内容行：自己写的地区也并入本段。
            while i < per_line.len() && !pure_header[i] {
                for &r in &per_line[i] {
                    if !declared.contains(&r) {
                        declared.push(r);
                    }
                }
                i += 1;
            }
            let fill = if declared.is_empty() {
                vec![default_region]
            } else {
                declared
            };
            for slot in &mut resolved[section_start..i] {
                *slot = fill.clone();
            }
        }
        return (resolved, conflict);
    }

    // 多个地区分别写在各自的「地区 + 玩法」头行上：
    //   `新复试三中三` ↵ 号码 ↵ `香港复试三中三` ↵ 号码
    // 没有整段声明可套，按最近的玩法头行把地区向后传递；号码行自己没有地区时
    // 用这个地区，而不是无条件回落下拉框的默认地区。
    let mut resolved: Vec<Vec<Region>> = Vec::with_capacity(per_line.len());
    let mut carried: Option<Region> = None;
    for (i, ids) in per_line.iter().enumerate() {
        if ids.len() == 1 && play_header.get(i).copied().unwrap_or(false) {
            carried = Some(ids[0]);
        }
        resolved.push(if ids.is_empty() {
            vec![carried.unwrap_or(default_region)]
        } else {
            ids.clone()
        });
    }
    (resolved, false)
}

/// 多个投注分段里，有的分段明确写了非默认彩种（如香港 / 老澳门），有的分段完全
/// 没写彩种：没写的分段到底是默认地区，还是延续其它分段的彩种，写法上无法确定。
///
/// 只看「有号码」的分段；纯汇总 / 纯玩法行不算分段。返回
/// `(写了非默认彩种的分段, 没有写彩种的分段)`，两项都非空才需要存疑。
fn multi_paragraph_region_ambiguity(
    lines: &[&str],
    settings: &KeywordSettings,
    default_region: Region,
) -> Option<(Vec<(usize, Vec<Region>)>, Vec<usize>)> {
    // (分段起始行号 1-based, 是否含号码, 段内出现的全部地区)
    let mut stats: Vec<(usize, bool, Vec<Region>)> = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        if lines[start].trim().is_empty() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < lines.len() && !lines[end].trim().is_empty() {
            end += 1;
        }
        let mut has_picks = false;
        let mut regions: Vec<Region> = Vec::new();
        for line in &lines[start..end] {
            has_picks |= line_has_picks(line, settings);
            for r in line_regions(line, settings) {
                if !regions.contains(&r) {
                    regions.push(r);
                }
            }
        }
        if has_picks {
            stats.push((start + 1, true, regions));
        }
        start = end;
    }
    if stats.len() < 2 {
        return None;
    }
    let mut explicit: Vec<(usize, Vec<Region>)> = Vec::new();
    let mut missing: Vec<usize> = Vec::new();
    for (line_no, _, regions) in &stats {
        if regions.is_empty() {
            missing.push(*line_no);
        } else if regions.iter().any(|r| *r != default_region) {
            explicit.push((*line_no, regions.clone()));
        }
    }
    if explicit.is_empty() || missing.is_empty() {
        return None;
    }
    Some((explicit, missing))
}

/// 行首彩种词紧贴号码，返回该彩种（`香港33-34-35各66`、`老澳门33`）。
fn leading_region_glued_to_digits(
    line: &str,
    settings: &KeywordSettings,
) -> Option<Region> {
    let trimmed = line.trim_start();
    let mut kws: Vec<(&str, Region)> = Vec::new();
    for (field, region) in [
        (Field::HongKong, Region::HongKong),
        (Field::Macau, Region::Macau),
        (Field::OldMacau, Region::OldMacau),
    ] {
        for kw in settings.get(field) {
            if !kw.is_empty() {
                kws.push((kw.as_str(), region));
            }
        }
    }
    // 长关键词优先，避免「老澳门33」被「老」截断。
    kws.sort_by_key(|(k, _)| std::cmp::Reverse(k.chars().count()));
    kws.iter().find_map(|(kw, region)| {
        let rest = trimmed.strip_prefix(kw)?;
        rest.chars()
            .next()
            .filter(char::is_ascii_digit)
            .map(|_| *region)
    })
}

/// 首个投注分段里彩种紧贴号码（`香港33-34-35各66`）、本行写了金额，且它
/// 之后整张注单再没出现别的彩种词：没写彩种的分段直接沿用这个彩种，不再
/// 判「没写彩种」存疑。返回 `(彩种, 该行下标 0-based)`。
fn leading_glued_region(
    lines: &[&str],
    settings: &KeywordSettings,
) -> Option<(Region, usize)> {
    // 第一个含号码的分段。
    let mut start = 0;
    let mut first: Option<(usize, usize)> = None;
    while start < lines.len() {
        if lines[start].trim().is_empty() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < lines.len() && !lines[end].trim().is_empty() {
            end += 1;
        }
        if lines[start..end].iter().any(|l| line_has_picks(l, settings)) {
            first = Some((start, end));
            break;
        }
        start = end;
    }
    let (start, end) = first?;
    let (region, idx) = lines[start..end]
        .iter()
        .enumerate()
        .find_map(|(i, line)| {
            let region = leading_region_glued_to_digits(line, settings)?;
            if !line_has_explicit_stake(line, settings) {
                return None;
            }
            // 同一行还写了别的彩种词 → 仍不确定归属。
            if line_regions(line, settings).len() != 1 {
                return None;
            }
            Some((region, start + i))
        })?;
    // 该行之后不能再出现任何彩种词。
    if lines[idx + 1..]
        .iter()
        .any(|l| !line_regions(l, settings).is_empty())
    {
        return None;
    }
    Some((region, idx))
}

/// 对预处理后的行按空行分块，算出每一行最终要输出的地区集合。
/// 返回值的下标与传入的行下标一一对应（空行位置为空集合）；
/// 第二个返回值是需要存疑的段落行号（1-based）。
fn resolve_all_paragraph_regions(
    lines: &[&str],
    settings: &KeywordSettings,
    default_region: Region,
) -> (Vec<Vec<Region>>, Vec<usize>) {
    let mut out: Vec<Vec<Region>> = vec![Vec::new(); lines.len()];
    let mut doubts: Vec<usize> = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        if lines[start].trim().is_empty() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < lines.len() && !lines[end].trim().is_empty() {
            end += 1;
        }
        let per_line: Vec<Vec<Region>> = lines[start..end]
            .iter()
            .map(|l| line_regions(l, settings))
            .collect();
        let pure_header: Vec<bool> = lines[start..end]
            .iter()
            .map(|l| is_region_header(l, settings))
            .collect();
        // 「地区 + 玩法」头行（`新复试三中三`、`香港三中三各5`）：没有号码，
        // 用来把地区传给后面继承该玩法的号码行。
        let play_header: Vec<bool> = lines[start..end]
            .iter()
            .map(|l| {
                line_regions(l, settings).len() == 1
                    && !line_has_picks(l, settings)
                    && !find_play_hits(l, settings).is_empty()
            })
            .collect();
        let (resolved, conflict) =
            resolve_paragraph_regions(&per_line, default_region, &pure_header, &play_header);
        if conflict {
            doubts.push(start + 1);
        }
        for (i, r) in resolved.into_iter().enumerate() {
            out[start + i] = r;
        }
        start = end;
    }
    (out, doubts)
}

/// 多地区输出顺序：保持既有「港在前、澳在后」的字节序，老澳门排最后。
fn ordered_regions(ids: &[Region]) -> Vec<Region> {
    [Region::HongKong, Region::Macau, Region::OldMacau]
        .iter()
        .filter(|r| ids.contains(r))
        .copied()
        .collect()
}

fn has_content(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphanumeric() || is_cjk(c))
}

fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

// ---------------- 玩法 ----------------

#[derive(Clone)]
struct PlayHit {
    start: usize,
    end: usize,
    name: &'static str,
    kind: PlayKind,
}

/// 给某个玩法挑金额：优先取它后面、下一个玩法之前的那个；
/// 没有就取它后面最近的；再没有就取它前面最近的。
fn stake_for_type(types: &[PlayHit], stakes: &[StakeHit], i: usize) -> Option<Stake> {
    if stakes.is_empty() {
        return None;
    }
    if types.len() == 1 {
        return stakes.last().map(|s| s.stake);
    }
    let h = &types[i];
    let next_start = types.get(i + 1).map(|n| n.start).unwrap_or(usize::MAX);
    if let Some(s) = stakes
        .iter()
        .find(|s| s.pos >= h.end && s.pos < next_start)
    {
        return Some(s.stake);
    }
    if let Some(s) = stakes.iter().find(|s| s.pos >= h.end) {
        return Some(s.stake);
    }
    if let Some(s) = stakes.iter().rev().find(|s| s.pos < h.start) {
        return Some(s.stake);
    }
    stakes.last().map(|s| s.stake)
}

/// 这一行是否写了可识别的玩法关键词（信息码录入用来判断要不要补默认类型）。
pub(crate) fn has_play_keyword(line: &str, settings: &KeywordSettings) -> bool {
    !find_play_hits(line, settings).is_empty()
}

/// 原文（应用替换词后）里写到的所有玩法，按设置识别成规范名并去重。
///
/// 用来兜底：原文写了某个玩法，但转换结果里一条都没有，说明这行的号码 /
/// 金额很可能没被识别进去，需要存疑；例如 `二中特串各2` 整行漏识别。
///
/// 这里按最长匹配逐字扫描，不能直接用 `find_play_hits`：那函数每类玩法只取
/// 一处，同一行写两次「特碰」时，第二个「特」不在已记录命中里，会被误当成
/// 独立的「特码」。
fn written_play_names(
    raw: &str,
    settings: &KeywordSettings,
    replacements: &[crate::replacements::Rule],
) -> BTreeSet<String> {
    let replaced = crate::replacements::apply(raw, replacements);
    let mut kws: Vec<(&str, &'static str)> = Vec::new();
    for (field, name, _kind) in PLAY_ORDER {
        for kw in settings.get(*field) {
            if !kw.is_empty() {
                kws.push((kw.as_str(), name));
            }
        }
    }
    // 「特」是固定的特码短写法（排在最后，先匹配「特碰 / 平特 / 特码」）。
    kws.push(("特", "特码"));
    kws.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    let mut names = BTreeSet::new();
    for line in replaced.split('\n') {
        let mut i = 0;
        while i < line.len() {
            let rest = &line[i..];
            match kws.iter().find(|(kw, _)| rest.starts_with(*kw)) {
                Some((kw, name)) => {
                    names.insert((*name).to_string());
                    i += kw.len();
                }
                None => {
                    i += rest.chars().next().map(char::len_utf8).unwrap_or(1);
                }
            }
        }
    }
    names
}

/// 玩法关键词的识别顺序、规范名与类型。
///
/// 顺序即优先级：更具体的玩法先判，避免「三中一」被「三中三」的短词「三中」截走。
/// 关键词本身由设置页维护，组内按长度从长到短匹配。
const PLAY_ORDER: &[(Field, &str, PlayKind)] = &[
    (Field::LiuXiaoZhongYi, "六肖中一", PlayKind::LiuXiao),
    (Field::ZhongYi3, "三中一", PlayKind::ZhongYi(3)),
    (Field::ZhongYi4, "四中一", PlayKind::ZhongYi(4)),
    (Field::ZhongYi5, "五中一", PlayKind::ZhongYi(5)),
    (Field::TwoAllHit, "二全中", PlayKind::Combo(2)),
    (Field::ThreeInTwo, "三中二", PlayKind::Combo(3)),
    (Field::ThreeInThree, "三中三", PlayKind::Combo(3)),
    (Field::TwoInTwo, "二中二", PlayKind::Combo(2)),
    (Field::SpecialHit, "特碰", PlayKind::Combo(2)),
    (Field::BuZhong10, "十不中", PlayKind::BuZhong(10)),
    (Field::BuZhong9, "九不中", PlayKind::BuZhong(9)),
    (Field::BuZhong8, "八不中", PlayKind::BuZhong(8)),
    (Field::BuZhong7, "七不中", PlayKind::BuZhong(7)),
    (Field::BuZhong6, "六不中", PlayKind::BuZhong(6)),
    (Field::BuZhong5, "五不中", PlayKind::BuZhong(5)),
    // 连尾要排在连肖之前，避免「二连尾」被「二连」当成二连肖。
    (Field::LianWei4, "四连尾", PlayKind::LianWei(4)),
    (Field::LianWei3, "三连尾", PlayKind::LianWei(3)),
    (Field::LianWei2, "二连尾", PlayKind::LianWei(2)),
    (Field::LianXiao5, "五连肖", PlayKind::LianXiao(5)),
    (Field::LianXiao4, "四连肖", PlayKind::LianXiao(4)),
    (Field::LianXiao3, "三连肖", PlayKind::LianXiao(3)),
    (Field::LianXiao2, "二连肖", PlayKind::LianXiao(2)),
    (Field::FlatSpecial, "平特", PlayKind::FlatSpecial),
    (Field::FlatNumber, "平码", PlayKind::FlatNumber),
    (Field::SpecialNumber, "特码", PlayKind::Special),
];

fn find_play_hits(line: &str, settings: &KeywordSettings) -> Vec<PlayHit> {
    // 每个玩法类别最多取一处；同一行里写多个玩法时（三中三二中二特碰），全部保留。
    let mut hits: Vec<PlayHit> = Vec::new();
    for (field, name, kind) in PLAY_ORDER {
        let mut kws: Vec<&str> = settings.get(*field).iter().map(String::as_str).collect();
        // 固定短写法「特」= 特码：用户没在设置里加也能识别。
        if *field == Field::SpecialNumber {
            kws.push("特");
        }
        kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
        let mut best: Option<(usize, usize)> = None;
        for kw in kws {
            if kw.is_empty() {
                continue;
            }
            // 同一个词可能出现在别的玩法词里面（「特碰」里的「特」）：
            // 跳过落在更长命中里的位置，继续往后找真正独立的那个。
            let mut from = 0;
            while let Some(rel) = line[from..].find(kw) {
                let pos = from + rel;
                let end = pos + kw.len();
                let inside_other = hits.iter().any(|h| {
                    h.start <= pos && end <= h.end && h.end - h.start > kw.len()
                });
                if !inside_other {
                    let better = match best {
                        None => true,
                        Some((bs, be)) => pos < bs || (pos == bs && end > be),
                    };
                    if better {
                        best = Some((pos, end));
                    }
                    break;
                }
                from = pos + line[pos..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
        if let Some((start, end)) = best {
            hits.push(PlayHit {
                start,
                end,
                name,
                kind: *kind,
            });
        }
    }

    // 去掉重叠命中（如「三中一」里的「三中」、「平特码」里的「平特/特码」）。
    // 先按起点、再按长度排序，后面的命中只要和已保留的重叠就丢弃；
    // 否则下面按字节区间拼接时会出现 start < last，直接 panic 闪退。
    hits.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));
    let mut kept: Vec<PlayHit> = Vec::with_capacity(hits.len());
    for h in hits {
        if kept.last().map_or(true, |k| h.start >= k.end) {
            kept.push(h);
        }
    }
    kept
}

/// 从内容里去掉所有玩法关键词（所有出现位置）。
/// 一行里同名玩法可能重复出现（每组写一次），不能只去掉第一处；
/// 像「3中3」这样的关键词还带数字，不摘会漏成号码。
fn strip_all_play_keywords(text: &str, settings: &KeywordSettings) -> String {
    let mut kws: Vec<&str> = Vec::new();
    for g in crate::keywords::groups() {
        if g.section == Section::Play {
            kws.extend(settings.get(g.field).iter().map(String::as_str));
        }
    }
    // 「特」是固定的特码短写法（排在最后，先摘「特碰 / 平特 / 特码」再摘它）。
    kws.push("特");
    kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    let mut out = text.to_string();
    for kw in kws {
        if !kw.is_empty() && out.contains(kw) {
            out = out.replace(kw, " ");
        }
    }
    out
}

// ---------------- 金额 ----------------

/// 裸数字紧跟在玩法词后面、且后面还有别的玩法（`三中三20特碰各5`、
/// `特码10，二中二各5`）：这是前一个玩法自己的金额，不是号码。
fn number_between_plays(
    text: &str,
    start: usize,
    end: usize,
    type_hits: &[PlayHit],
) -> bool {
    let prev = type_hits
        .iter()
        .filter(|h| h.end <= start)
        .max_by_key(|h| h.end);
    let next = type_hits
        .iter()
        .filter(|h| h.start >= end)
        .min_by_key(|h| h.start);
    let (Some(prev), Some(next)) = (prev, next) else {
        return false;
    };
    // 摘过金额之后 text 可能比原行短，玩法坐标要用 get 兜底，避免切在字符中间。
    let Some(left) = text.get(prev.end..start) else {
        return false;
    };
    // 数字必须紧贴前一个玩法（只允许空白），否则是号码列表。
    if !left.chars().all(char::is_whitespace) {
        return false;
    }
    let Some(right) = text.get(end..next.start) else {
        return false;
    };
    // 数字和下一个玩法之间只能有空白 / 分隔符，不能夹着别的号码；
    // 下一个玩法前的「复式 / 复试」只是修饰词，不算号码。
    let right = right.trim();
    let right = right
        .strip_suffix("复式")
        .or_else(|| right.strip_suffix("复试"))
        .unwrap_or(right);
    right
        .trim_end()
        .chars()
        .all(|c| c.is_whitespace() || is_separator(c))
}

/// `44+17+39+45+22特码10`：号码写在玩法前面，玩法后面只剩一个行末数字。
/// 这个数字只能是金额（号码已经在玩法前写全了）。
fn trailing_amount_after_play(
    text: &str,
    start: usize,
    end: usize,
    type_hits: &[PlayHit],
    settings: &KeywordSettings,
) -> bool {
    // 数字紧跟在某个玩法后面（中间只有空白）。一行可能有多个玩法
    // （`37-36特串2    二中二5`），取它前面最近的那个玩法。
    let Some(h) = type_hits
        .iter()
        .filter(|h| h.end <= start)
        .max_by_key(|h| h.end)
    else {
        return false;
    };
    // 数字后面必须直接到行尾（只允许空白 / 分隔符）。
    let after = text[end..].trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !is_line_end(after) {
        return false;
    }
    let Some(left) = text.get(h.end..start) else {
        return false;
    };
    // 玩法后面可能夹着修饰词（`二中二复式5`），后面的裸数字仍是金额。
    let left = left.trim();
    let left = left
        .strip_suffix("复式")
        .or_else(|| left.strip_suffix("复试"))
        .unwrap_or(left);
    if !left.chars().all(char::is_whitespace) {
        return false;
    }
    // 多玩法行里的「特10」是「特码 10」的固定短写法：10 是号码，不是金额。
    if type_hits.len() > 1 && text.get(h.start..h.end) == Some("特") {
        return false;
    }
    // 玩法前面至少写了两个号码，才排除「末尾数字也是号码」的可能；
    // `1特码10` 这种单个号码仍然交给猜金额 / 存疑流程。
    let Some(pre) = text.get(..h.start) else {
        return false;
    };
    let picks = strip_all_play_keywords(pre, settings);
    let content = normalize_content(&apply_variants(&picks, settings));
    let numbers = content.split(',').filter(|t| !t.is_empty()).count();
    numbers >= 2
}

/// 单个组合玩法后面紧跟的行末裸数字（`27.44.47.38.43三中三30`）。
///
/// 没有「各 / 每组 / 共」等显式金额标记时，分不清这个数字是每组金额还是
/// 总金额。号码数刚好等于该玩法一注所需的号码数（`15.20.25三中三30`）时，
/// 一注的总额和每注金额相等，没有歧义；号码更多（复式）时交人工复核。
/// 返回 (数字, 号码个数)。
fn ambiguous_bare_trailing_amount(
    text: &str,
    settings: &KeywordSettings,
    type_hits: &[PlayHit],
) -> Option<(String, usize)> {
    if type_hits.len() != 1 {
        return None;
    }
    let h = &type_hits[0];
    let PlayKind::Combo(size) = h.kind else {
        return None;
    };
    let (start, end, _, cn) = number_runs(text).pop()?;
    if cn || start < h.end {
        return None;
    }
    // 玩法与数字之间只能有空白或「复式 / 复试」修饰词。
    let between = text.get(h.end..start)?.trim();
    let between = between
        .strip_suffix("复式")
        .or_else(|| between.strip_suffix("复试"))
        .unwrap_or(between);
    if !between.is_empty() {
        return None;
    }
    // 数字后面必须到行尾；写了金额后缀（`30元`）时读法明确。
    let after = text[end..].trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !is_line_end(after) || stake_suffix(after, settings).is_some() {
        return None;
    }
    // 数字前面写了「各 / 每组 / 共」等标记时读法明确。
    let before = text[..start].trim_end_matches(|c: char| c.is_whitespace() || is_separator(c));
    if stake_prefix(before, settings).is_some() {
        return None;
    }
    // 玩法前面写的号码个数。至少超过一注（复式）才有总额 / 每注的歧义。
    let picks = strip_all_play_keywords(&text[..h.start], settings);
    let content = normalize_content(&apply_variants(&picks, settings));
    let count = content.split(',').filter(|t| !t.is_empty()).count();
    (count > size).then(|| (text[start..end].to_string(), count))
}

/// 显式金额后面又跟着行末数字（`…三中三一组1#（20）`、`…各10 20`）：
/// 这个数字可能是追加的号码，也可能是整张注单的总金额。
///
/// 只看最后一个数字串（后面只能是空白 / 标点 / 备注 / 括号），且值在
/// 1–49 之间才可能是号码；返回该数字原文。没有显式金额时返回 `None`
/// （行末裸金额已有专门的猜金额 / 存疑流程）。
fn trailing_number_after_stake(
    text: &str,
    settings: &KeywordSettings,
    stake_hits: &[StakeHit],
) -> Option<String> {
    // 只认「号码写在金额前面」的写法；金额在号码前面（`各包1000 蛇猪鸡`）
    // 时，金额后面的数字本来就是号码，不是追加在金额后的歧义数字。
    let end = stake_hits
        .iter()
        .filter(|h| {
            !matches!(h.stake.kind, StakeKind::Guessed)
                && line_has_picks(&text[..h.pos], settings)
        })
        .map(|h| h.end)
        .max()?;
    let rest = text.get(end..)?;
    let chars: Vec<(usize, char)> = rest.char_indices().collect();
    let mut last_run: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1.is_ascii_digit() {
            let start = i;
            while i + 1 < chars.len() && chars[i + 1].1.is_ascii_digit() {
                i += 1;
            }
            last_run = Some((start, i));
            i += 1;
        } else {
            i += 1;
        }
    }
    let (s, e) = last_run?;
    let start_byte = chars[s].0;
    let end_byte = chars[e].0 + chars[e].1.len_utf8();
    let tail = &rest[end_byte..];
    // 数字后面必须到行尾（允许 `）`、`#`、标点等）；紧跟「尾 / 头 / 元」
    // 等写法时不是裸数字，不在此列。
    if !is_line_end(tail) {
        return None;
    }
    let digits: String = rest[start_byte..end_byte].to_string();
    let n: u32 = digits.parse().ok()?;
    (1..=49).contains(&n).then_some(digits)
}

/// 玩法后面夹着「复式 / 复试」再跟一个行末裸数字（`二中二复试5`）。
///
/// 这个数字按该玩法的金额识别（见 `trailing_amount_after_play`），但写法像
/// 号码，需要提示人工确认。返回 (玩法名, 数字起点, 数字终点, 数字)。
fn bare_amount_after_fushi(
    text: &str,
    type_hits: &[PlayHit],
) -> Option<(&'static str, usize, usize, String)> {
    for h in type_hits {
        if !matches!(h.kind, PlayKind::Combo(_)) {
            continue;
        }
        let rest = &text[h.end..];
        let lead = rest.len() - rest.trim_start().len();
        let rest = &rest[lead..];
        let Some(after) = rest
            .strip_prefix("复式")
            .or_else(|| rest.strip_prefix("复试"))
        else {
            continue;
        };
        let gap = after.len() - after.trim_start().len();
        let digits_part = &after[gap..];
        let digits_len: usize = digits_part
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .map(char::len_utf8)
            .sum();
        if digits_len == 0 {
            continue;
        }
        let start = h.end + lead + (rest.len() - after.len()) + gap;
        let end = start + digits_len;
        let after_num = text[end..].trim_start_matches(|c: char| {
            c.is_whitespace() || is_separator(c) || c == '#' || c == '＃'
        });
        if !is_line_end(after_num) {
            continue;
        }
        return Some((h.name, start, end, text[start..end].to_string()));
    }
    None
}

/// `8-16-28三10` 里号码后面直接跟「三 + 数字」：「三」可能是三中三的简写，
/// 10 可能是金额也可能是号码。没有识别到玩法时会按默认特码处理，需要
/// 人工确认是特码还是三中三。返回「三」后面的数字串。
fn ambiguous_san_play(text: &str, settings: &KeywordSettings) -> Option<String> {
    let trimmed = text.trim_end_matches(|c: char| {
        c.is_whitespace() || is_separator(c) || c == '#' || c == '＃'
    });
    if !trimmed.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let digits_start = trimmed
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_digit())
        .last()
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    let rest = trimmed[..digits_start].strip_suffix('三')?;
    // 「十三 / 三十」这类中文数字不算。
    if rest.chars().last().is_some_and(is_cn_num_char) {
        return None;
    }
    // 玩法关键词里的「三」（`三中三10`）不算。
    let san_start = rest.len();
    let san_end = san_start + '三'.len_utf8();
    if play_keyword_spans(text, settings)
        .iter()
        .any(|&(s, e)| s < san_end && e > san_start)
    {
        return None;
    }
    Some(trimmed[digits_start..].to_string())
}

/// 逗号后行末裸数字被猜成金额时的存疑说明。
///
/// `特碰21-31，20` 里 20 也可能是第三个号码；按金额入单的同时提示人工复核。
fn ambiguous_trailing_amount(
    line: &str,
    stakes: &[StakeHit],
    type_hits: &[PlayHit],
    settings: &KeywordSettings,
) -> Option<String> {
    let hit = stakes
        .iter()
        .find(|h| matches!(h.stake.kind, StakeKind::Guessed))?;
    if hit.stake.amount <= 0.0 || hit.stake.amount > 49.0 {
        return None;
    }
    if type_hits.len() != 1 {
        return None;
    }
    let PlayKind::Combo(size) = type_hits[0].kind else {
        return None;
    };
    // 金额必须写在行尾，且前面紧挨着逗号 / 顿号这类分组符号。
    let after = line[hit.end..].trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    if !is_line_end(after) {
        return None;
    }
    let before = line[..hit.pos].trim_end();
    // 必须是「分组符号」而不是普通号码分隔符：`三中三 1,2,3,4` 里的 4
    // 仍属于同一组号码，不算歧义；`特碰21-31，20` 的 20 才是单独一组。
    if !before.chars().last().is_some_and(is_group_separator) {
        return None;
    }
    let picks = strip_all_play_keywords(before, settings);
    let content = normalize_content(&apply_variants(&picks, settings));
    let tokens: Vec<&str> = content.split(',').filter(|t| !t.is_empty()).collect();
    if tokens.len() != size || !tokens.iter().all(|t| t.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    Some(format!(
        "「{}」后面的「{}」已按金额入单，但它也可能是下一组号码；请确认。",
        tokens.join("."),
        fmt_amount(hit.stake.amount),
    ))
}

/// 金额前面的内容去掉玩法词和分隔符后是不是纯生肖列表（1 个或多个）。
/// 是的话返回生肖个数；夹着号码 / 属性词 / 认不出的字时返回 `None`。
fn zodiacs_before_amount(text: &str, settings: &KeywordSettings) -> Option<usize> {
    let stripped = strip_all_play_keywords(text, settings);
    let stripped = apply_variants(&stripped, settings);
    let mut count = 0;
    for c in stripped.chars() {
        if is_zodiac(c) {
            count += 1;
        } else if c.is_whitespace()
            || is_separator(c)
            || NUM_SEP_CHARS.contains(&c)
            || c.is_ascii_punctuation()
            || matches!(c, '。' | '．' | '·' | '…' | '～' | '—' | '－')
        {
            // 生肖和金额之间的符号（`虎.100`、`虎。100` 等）一律忽略。
            continue;
        } else {
            // 还有别的内容（号码 / 属性词 / 认不出的字），不算生肖列表。
            return None;
        }
    }
    (count > 0).then_some(count)
}

/// 「单个生肖 + 金额」的写法（`虎100`、`虎.100`、`牛。100`）：
/// 金额前面去掉玩法词和分隔符后只剩一个生肖字。
///
/// 这种写法里的金额是该生肖的总额（按该生肖的号码数摊成每号金额），
/// 不是每个号码各一份。多个生肖（`蛇猪鸡1000`）不适用，仍按原规则处理。
fn is_single_zodiac_before_amount(text: &str, settings: &KeywordSettings) -> bool {
    zodiacs_before_amount(text, settings) == Some(1)
}

/// 「生肖列表 + 裸金额」单独成行（`虎100`、`蛇猪鸡1000`、`虎.100`）：
/// 金额没有「各 / 每组 / 包 / 共」等显式标记，无法确定它是整个内容的
/// 总金额还是每个号码（每组）各一份，需要交人工复核。
///
/// 返回金额前面的生肖个数；不是这种写法时返回 `None`。
fn zodiac_list_with_bare_amount(
    text: &str,
    settings: &KeywordSettings,
) -> Option<usize> {
    let runs = number_runs(text);
    let &(start, end, _, cn) = runs.last()?;
    if cn {
        return None;
    }
    // 金额必须是行末数字（允许后面跟金额后缀）。
    let after = text[end..].trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    let suffix_len = stake_suffix(after, settings);
    let tail = suffix_len.map_or(after, |n| &after[n..]);
    if !is_line_end(tail) {
        return None;
    }
    // 写了金额后缀（`虎40元`）时，读法已经是「整组总额」，不算裸金额。
    if suffix_len.is_some() {
        return None;
    }
    // 金额前面紧贴着显式标记（`虎各100`、`蛇猪鸡包1000`、`虎共100`）时，
    // 读法已经明确，不算裸金额。
    let before = text[..start]
        .trim_end_matches(|c: char| c.is_whitespace() || is_separator(c));
    if stake_prefix(before, settings).is_some()
        || per_group_keyword_before(text, start, settings).is_some()
    {
        return None;
    }
    zodiacs_before_amount(&text[..start], settings)
}

/// 一段文本是不是「只有一笔金额」（数字 + 可选金额后缀，后面到行尾）。
fn text_is_amount_only(text: &str, settings: &KeywordSettings) -> bool {
    let trim = |s: &str| {
        s.trim_start_matches(|c: char| c.is_whitespace() || is_separator(c) || c == '。')
            .to_string()
    };
    let t = trim(text);
    let runs = number_runs(&t);
    let Some(&(start, end, _, cn)) = runs.first() else {
        return false;
    };
    if cn || start != 0 {
        return false;
    }
    let after = trim(&t[end..]);
    let suffix_len = stake_suffix(&after, settings);
    let tail = suffix_len.map_or(after.as_str(), |n| &after[n..]);
    is_line_end(tail)
}

/// `虎。100` / `蛇猪鸡。1000元`：句号两边是生肖列表和它的金额，句号不是分块符。
fn zodiac_list_amount_separator(
    left: &str,
    right: &str,
    settings: &KeywordSettings,
) -> bool {
    let (without_region, _) = strip_regions(left, settings);
    zodiacs_before_amount(&without_region, settings).is_some()
        && text_is_amount_only(right, settings)
}

/// 摘掉一行里所有显式金额，返回每个金额的位置（用于按玩法分配）和剩余文本。
fn extract_stakes(
    line: &str,
    settings: &KeywordSettings,
    type_hits: &[PlayHit],
    allow_guess: bool,
) -> (Vec<StakeHit>, String) {
    // 显式金额标记（各/每/共/元/块…）优先，而且要全部摘掉：
    // 多组写法里每组末尾都可能写一个「各15」，只摘最后一个会留下别的 15 当号码。
    let mut text = line.to_string();
    let mut hits: Vec<StakeHit> = Vec::new();
    loop {
        let runs = number_runs(&text);
        // 每摘掉一笔金额，文本会变短；调用方给的玩法坐标已经对不上了。
        // 用当前文本重新识别一遍，避免把「二中二」里的「二」当成金额吃掉。
        let hits_now: Vec<PlayHit> = if type_hits.is_empty() {
            Vec::new()
        } else {
            find_play_hits(&text, settings)
        };
        let type_hits = if type_hits.is_empty() {
            type_hits
        } else {
            hits_now.as_slice()
        };
        let mut next: Option<String> = None;
        for (start, end, value, cn) in runs.iter().rev() {
            // 玩法关键词里的数字（如「3中3」）不是金额。
            if type_hits.iter().any(|h| *start < h.end && *end > h.start) {
                continue;
            }
            // 号码后面的「尾 / 头」是号码记法，不是金额。
            if text[*end..].starts_with('尾') || text[*end..].starts_with('头') {
                continue;
            }
            // 金额标记与数字之间允许夹分隔符（`各-60`、`各 60`、`60-元`）。
            let before = text[..*start]
                .trim_end_matches(|c: char| c.is_whitespace() || is_separator(c));
            let after = text[*end..]
                .trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
            let suffix_len = stake_suffix(after, settings);

            // 关键词写在号码组前面、金额写在组后面（`包 蛇猪鸡 1000`）。
            let distant_per_group = per_group_keyword_before(&text, *start, settings);
            // 金额紧贴的前缀词是不是「买」。
            let bought = stake_prefix(before, settings)
                .is_some_and(|(m, _)| &before[before.len() - m..] == "买");
            let (marker_start, kind, ambiguous_per_group) =
                match stake_prefix(before, settings) {
                    // 标记在 `before` 的末尾，而不是紧贴数字：`各 10` 中间有空格时
                    // 起点必须用 before.len() - m，用数字起点减会切在汉字中间导致 panic。
                    Some((m, StakeKind::PerGroup)) => {
                        // 「每组总投注金额」和金额**前缀**词同时出现
                        // （`每组包1000`）时，按前缀词优先；金额后缀词
                        // （`各包1000元`）不改变每组总额，以每组总额关键词优先。
                        let before_marker = &before[..before.len() - m];
                        let trimmed = before_marker.trim_end();
                        let prefix_kw = settings
                            .get(Field::StakePrefix)
                            .iter()
                            .filter(|kw| {
                                !kw.is_empty() && trimmed.ends_with(kw.as_str())
                            })
                            .max_by_key(|kw| kw.chars().count());
                        if prefix_kw.is_some() {
                            let extra = prefix_kw.map_or(0, |kw| {
                                before_marker.len() - trimmed.len() + kw.len()
                            });
                            (
                                Some(before.len() - m - extra),
                                StakeKind::PerBet,
                                true,
                            )
                        } else {
                            (Some(before.len() - m), StakeKind::PerGroup, false)
                        }
                    }
                    // 紧贴数字的是金额前缀词：它优先；若前面还有「每组总额」
                    // 关键词（`包 蛇猪鸡各1000`），两种写法冲突，标存疑。
                    Some((m, k)) => (
                        Some(before.len() - m),
                        k,
                        distant_per_group.is_some() && matches!(k, StakeKind::PerBet),
                    ),
                    None if suffix_len.is_some() => {
                        // 「每组总投注金额」关键词优先于金额后缀词
                        // （`包 蛇猪鸡 1000元`、`各包1000元 蛇猪鸡`）；
                        // 单个生肖 + 金额也是该生肖的总额（`虎100元`）。
                        let per_group = distant_per_group.is_some()
                            || is_single_zodiac_before_amount(&text[..*start], settings);
                        if per_group {
                            // 旁边还写了金额前缀词（`每组 包 蛇猪鸡 1000元`）时，
                            // 两种读法冲突，仍按前缀词处理并标存疑。
                            if has_stake_prefix_outside_per_group(before, settings) {
                                (None, StakeKind::PerBet, true)
                            } else {
                                (None, StakeKind::PerGroup, false)
                            }
                        } else {
                            (None, StakeKind::PerBet, false)
                        }
                    }
                    // 号码组在前、金额在组后，且前面写了「每组总额」关键词。
                    None if distant_per_group.is_some() && is_line_end(after) => {
                        // 关键词前面若还写了金额前缀词（`每组 包 蛇猪鸡 1000`），
                        // 前缀词优先，标存疑。
                        if has_stake_prefix_outside_per_group(before, settings) {
                            (None, StakeKind::PerBet, true)
                        } else {
                            (None, StakeKind::PerGroup, false)
                        }
                    }
                    // 玩法之间 / 玩法前面已有号码时的裸数字金额。
                    None if number_between_plays(&text, *start, *end, type_hits)
                        || trailing_amount_after_play(&text, *start, *end, type_hits, settings) =>
                    {
                        (None, StakeKind::PerBet, false)
                    }
                    None => continue,
                };
            let pos = marker_start.unwrap_or(*start);
            let remove_to = match suffix_len {
                Some(n) => *end + (text[*end..].len() - after.len()) + n,
                None => *end,
            };
            let (stake, new_text) = stake_removal(
                &text,
                *start,
                *end,
                *value,
                kind,
                ambiguous_per_group,
                bought,
                marker_start,
                suffix_len,
                after,
            );
            // 从右往左摘，左边金额的坐标不受右边删除影响，可直接当原行坐标用。
            hits.push(StakeHit {
                pos,
                end: remove_to,
                stake,
                cn: *cn,
            });
            next = Some(new_text);
            break;
        }
        // 金额和删除后的占位空格长度可能相同（行末一位数 `...三中三5`），
        // 不能只按长度判断是否真的改动了文本。
        match next {
            Some(t) if t != text => text = t,
            _ => break,
        }
    }
    if !hits.is_empty() {
        hits.sort_by_key(|h| h.pos);
        return (hits, text);
    }
    if !allow_guess {
        return (Vec::new(), text);
    }

    // 第二轮：没有显式标记时，才把行末裸数字猜成金额。
    // 阿拉伯数字优先；都不行时再用中文数字兜底（`三中三06.26.44五十` → 50）。
    let runs = number_runs(&text);
    for (start, end, value, cn) in runs.iter().rev() {
        if *cn {
            continue;
        }
        if type_hits.iter().any(|h| *start < h.end && *end > h.start) {
            continue;
        }
        if text[*end..].starts_with('尾') || text[*end..].starts_with('头') {
            continue;
        }
        // `5.38` 这种点号两边都是 1–49 号码的写法，是「两个号码」，不猜成小数金额。
        if is_dotted_number_pair(&text[*start..*end]) {
            continue;
        }
        let after = text[*end..]
            .trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
        if is_line_end(after) {
            // 单个生肖 + 行末裸数字（`虎100`、`虎.100`、`牛。100`）：
            // 金额是这个生肖的总额，不是每个号码的金额。
            let kind = if is_single_zodiac_before_amount(&text[..*start], settings) {
                StakeKind::PerGroup
            } else {
                StakeKind::Guessed
            };
            let (stake, content) = stake_removal(
                &text,
                *start,
                *end,
                *value,
                kind,
                false,
                false,
                None,
                None,
                after,
            );
            return (
                vec![StakeHit {
                    pos: *start,
                    end: *end,
                    stake,
                    cn: false,
                }],
                content,
            );
        }
    }

    // 中文数字金额兜底：取最后一个不在玩法词里、后面不是 头/尾 的中文数字。
    // 后面必须紧跟分隔符 / 空白 / 金额后缀或行尾；紧跟其它汉字（如「三边」）时
    // 不是一个独立金额，跳过。
    for (start, end, value, cn) in runs.iter().rev() {
        if !cn || *value <= 0.0 {
            continue;
        }
        if type_hits.iter().any(|h| *start < h.end && *end > h.start) {
            continue;
        }
        if text[*end..].starts_with('尾') || text[*end..].starts_with('头') {
            continue;
        }
        let rest = &text[*end..];
        let after = rest.trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
        let suffix_len = stake_suffix(after, settings);
        let standalone = rest.is_empty()
            || rest
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || is_separator(c))
            || suffix_len.is_some();
        if !standalone {
            continue;
        }
        let (stake, content) = stake_removal(
            &text,
            *start,
            *end,
            *value,
            StakeKind::Guessed,
            false,
            false,
            None,
            suffix_len,
            after,
        );
        return (
            vec![StakeHit {
                pos: *start,
                end: *end,
                stake,
                cn: true,
            }],
            content,
        );
    }

    (Vec::new(), text)
}

#[allow(clippy::too_many_arguments)]
fn stake_removal(
    line: &str,
    start: usize,
    end: usize,
    value: f64,
    kind: StakeKind,
    ambiguous_per_group: bool,
    bought: bool,
    marker_start: Option<usize>,
    suffix_len: Option<usize>,
    after: &str,
) -> (Stake, String) {
    let remove_from = marker_start.unwrap_or(start);
    let remove_to = match suffix_len {
        // 金额和后缀之间可能有空格（`100 元`），要跳过这些空格再删后缀。
        Some(n) => end + (line[end..].len() - after.len()) + n,
        None => end,
    };
    let mut content = String::with_capacity(line.len());
    content.push_str(line[..remove_from].trim_end());
    content.push(' ');
    content.push_str(&line[remove_to..].trim_start());
    (
        Stake {
            amount: value,
            kind,
            ambiguous_per_group,
            bought,
        },
        content,
    )
}

/// 文本是不是从金额标记开始（`各50`、`共100`、`=20`…）。
/// 用来区分「号码.金额」里的点号与「金额.备注」里的分块点号。
/// 逗号后这一段是不是独立的「号码-金额」一注（`8-30` → 8 号、30 块）。
/// 只看第一个子块；要求金额是行末被猜出来的裸数字，且紧跟在「-」之后。
/// `猪包120，8-30` 靠它把 `8-30` 与前面的「包120」分开。
fn starts_with_dash_amount_bet(text: &str, settings: &KeywordSettings) -> bool {
    let head = text.split(['，', '、', ',']).next().unwrap_or(text).trim();
    if head.is_empty() || line_has_explicit_stake(head, settings) {
        return false;
    }
    let (hits, cleaned) = extract_stakes(head, settings, &[], true);
    if hits.len() != 1 || !matches!(hits[0].stake.kind, StakeKind::Guessed) {
        return false;
    }
    let before = head.get(..hits[0].pos).unwrap_or("");
    let after_dash = before
        .trim_end()
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '-' | '－' | '—' | '–'));
    if !after_dash {
        return false;
    }
    let picks = strip_all_play_keywords(&cleaned, settings);
    !normalize_content(&apply_variants(&picks, settings)).is_empty()
}

fn starts_with_stake_marker(text: &str, settings: &KeywordSettings) -> bool {
    let t = text.trim_start();
    if t.is_empty() {
        return false;
    }
    let mut kws: Vec<&str> = Vec::new();
    for f in [
        Field::StakePrefix,
        Field::PerGroupTotalStake,
        Field::TotalStake,
    ] {
        kws.extend(settings.get(f).iter().map(String::as_str));
    }
    // 「计 / 共 / 总共 / 总计」是总额的固定写法，即使用户清空了关键词也认。
    kws.extend(["总共", "总计", "共计", "共", "计", "="]);
    kws.sort_by_key(|k| std::cmp::Reverse(k.chars().count()));
    kws.iter()
        .any(|kw| !kw.is_empty() && t.starts_with(kw))
}

/// 把文本里的「每组总额」关键词都替换成空格，用于检查是否还夹着金额前缀词。
fn strip_per_group_keywords(text: &str, settings: &KeywordSettings) -> String {
    let mut out = text.to_string();
    let mut kws: Vec<&str> = settings
        .get(Field::PerGroupTotalStake)
        .iter()
        .map(String::as_str)
        .filter(|k| !k.is_empty())
        .collect();
    kws.sort_by_key(|k| std::cmp::Reverse(k.chars().count()));
    for kw in kws {
        if out.contains(kw) {
            out = out.replace(kw, " ");
        }
    }
    out
}

/// 「每组总额」关键词后面跟的是号码组还是已经写好的金额。
///
/// `包 蛇猪鸡` / `包 1,2,3` / `包 0尾1尾` 是号码组；`包1000 1,2,3`
/// 里的 1000 已经是金额，不能再把整行当成「关键词在前、金额在后」。
fn per_group_content_follows(rest: &str) -> bool {
    let t = rest.trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    let Some(c) = t.chars().next() else {
        return false;
    };
    if !c.is_ascii_digit() {
        // 中文数字更可能是金额，保守地不当作号码组。
        return !is_cn_num_char(c);
    }
    let runs = number_runs(t);
    let Some(&(s, e, _, _)) = runs.first() else {
        return false;
    };
    if s != 0 {
        return false;
    }
    let next = t[e..].chars().next();
    matches!(next, Some('尾') | Some('头')) || next.is_some_and(is_number_chain_sep)
}

/// 去掉「每组总额」关键词之后，文本里是否还有金额前缀词。
fn has_stake_prefix_outside_per_group(text: &str, settings: &KeywordSettings) -> bool {
    let rest = strip_per_group_keywords(text, settings);
    settings
        .get(Field::StakePrefix)
        .iter()
        .any(|kw| !kw.is_empty() && rest.contains(kw.as_str()))
}

/// 「每组总投注金额」关键词写在号码组前面、金额写在最后
/// （`包 蛇猪鸡 1000`、`包 1,2,3 1000`）。
///
/// 先规范成「号码组 关键词金额」，否则 `包 1,2,3 1000` 里的 `包1`
/// 会被当成 1 号这一组的总额，后面的号码全被拆散。
fn move_leading_per_group_keyword(line: &str, settings: &KeywordSettings) -> String {
    // 金额必须是行末数字（允许后面跟金额后缀）。
    let runs = number_runs(line);
    let Some(&(num_start, num_end, _, false)) = runs.iter().rev().find(|r| !r.3) else {
        return line.to_string();
    };
    let after_raw = line[num_end..]
        .trim_start_matches(|c: char| c.is_whitespace() || is_separator(c));
    let suffix_len = stake_suffix(after_raw, settings);
    let tail = suffix_len.map_or(after_raw, |n| &after_raw[n..]);
    if !is_line_end(tail) {
        return line.to_string();
    }
    // 数字前面已经紧挨着金额标记时不需要搬（`蛇猪鸡 包1000`）。
    let before_num = line[..num_start]
        .trim_end_matches(|c: char| c.is_whitespace() || is_separator(c));
    if stake_prefix(before_num, settings).is_some() {
        return line.to_string();
    }
    // `猪包120，8-30`：末尾的 30 是「8 号 30 块」的金额，不是这一组的总额。
    if line[..num_start]
        .trim_end_matches(char::is_whitespace)
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '-' | '－' | '—' | '–'))
    {
        return line.to_string();
    }
    // 找写在号码组前面的「每组总额」关键词：优先最长，其次最靠右。
    let mut best: Option<(usize, usize, usize)> = None; // (len, start, end)
    for kw in settings.get(Field::PerGroupTotalStake) {
        if kw.is_empty() {
            continue;
        }
        if let Some(pos) = line[..num_start].rfind(kw.as_str()) {
            let cand = (kw.chars().count(), pos, pos + kw.len());
            if best.is_none_or(|(len, _, _)| cand.0 >= len) {
                best = Some(cand);
            }
        }
    }
    let Some((_, kw_start, kw_end)) = best else {
        return line.to_string();
    };
    // 关键词后面必须直接是号码组；`各包1000 1,2,3` 这种 1000 已是金额的
    // 写法要保持原样。
    if !per_group_content_follows(&line[kw_end..num_start]) {
        return line.to_string();
    }
    let between = &line[kw_end..num_start];
    let content = between.trim();
    if content.is_empty()
        || !line_has_picks(content, settings)
        || !find_play_hits(content, settings).is_empty()
        || !line_regions(content, settings).is_empty()
        || line_has_explicit_stake(content, settings)
    {
        return line.to_string();
    }
    // 前面（或组前）还写了金额前缀词：交给冲突规则处理，不要搬。
    if has_stake_prefix_outside_per_group(&line[..num_start], settings) {
        return line.to_string();
    }
    let prefix = line[..kw_start].trim_end();
    let kw_text = &line[kw_start..kw_end];
    let amount = &line[num_start..];
    let mut out = String::new();
    if !prefix.is_empty() {
        out.push_str(prefix);
        out.push(' ');
    }
    out.push_str(content);
    out.push(' ');
    out.push_str(kw_text);
    out.push_str(amount);
    out
}

/// 「金额 + 每组总投注金额关键词 + 生肖」（`100包虎`）与
/// 「生肖 + 关键词 + 金额」（`虎包100`）等价。
///
/// 关键词紧跟在金额后面、后面只有号码类内容时，把整行改写成
/// 「内容 + 关键词金额」，交给正常的每组总额逻辑处理。
fn move_post_amount_per_group_keyword(line: &str, settings: &KeywordSettings) -> String {
    let mut kws: Vec<&str> = settings
        .get(Field::PerGroupTotalStake)
        .iter()
        .map(String::as_str)
        .filter(|kw| !kw.is_empty())
        .collect();
    kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    for kw in kws {
        let mut from = 0;
        while let Some(rel) = line[from..].find(kw) {
            let pos = from + rel;
            let before =
                line[..pos].trim_end_matches(|c: char| c.is_whitespace() || is_separator(c));
            let next_from = pos + kw.len();
            let Some(&(num_start, num_end, _, false)) = number_runs(before).last() else {
                from = next_from;
                continue;
            };
            // 关键词前必须紧贴金额数字（`100包虎`）。
            if num_end != before.len() {
                from = next_from;
                continue;
            }
            let content = line[next_from..].trim();
            if content.is_empty()
                || number_runs(content).iter().any(|r| !r.3)
                || !line_has_picks(content, settings)
                || !find_play_hits(content, settings).is_empty()
                || !line_regions(content, settings).is_empty()
                || line_has_explicit_stake(content, settings)
            {
                from = next_from;
                continue;
            }
            let prefix = line[..num_start].trim_end();
            let amount = &line[num_start..num_end];
            let mut out = String::new();
            if !prefix.is_empty() {
                out.push_str(prefix);
                out.push(' ');
            }
            out.push_str(content);
            out.push_str(kw);
            out.push_str(amount);
            return out;
        }
    }
    line.to_string()
}

/// 「每组总投注金额」关键词写在号码组前面、金额写在组后面
/// （`包 蛇猪鸡 1000`、`各包 0尾1尾2尾 1000`）。
///
/// 返回关键词在原文里的起点（内容里会把它当配置词自动忽略）。
fn per_group_keyword_before(
    text: &str,
    num_start: usize,
    settings: &KeywordSettings,
) -> Option<usize> {
    let before = text.get(..num_start)?;
    settings
        .get(Field::PerGroupTotalStake)
        .iter()
        .filter(|kw| !kw.is_empty())
        .filter_map(|kw| {
            let pos = before.rfind(kw.as_str())?;
            // 关键词后面必须紧跟号码组；`每组包1000 1,2,3` 里的 1000
            // 已经是金额，不能再把后面的 1/2/3 也当金额。
            per_group_content_follows(&before[pos + kw.len()..]).then_some(pos)
        })
        .max()
}

fn stake_prefix(before: &str, settings: &KeywordSettings) -> Option<(usize, StakeKind)> {
    let mut entries: Vec<(&str, StakeKind)> = Vec::new();
    for kw in settings.get(Field::TotalStake) {
        entries.push((kw.as_str(), StakeKind::Total));
    }
    for kw in settings.get(Field::PerGroupTotalStake) {
        entries.push((kw.as_str(), StakeKind::PerGroup));
    }
    for kw in settings.get(Field::StakePrefix) {
        entries.push((kw.as_str(), StakeKind::PerBet));
    }
    // 「计 / 共 / 总共 / 总计」是总额的固定写法，即使用户清空了关键词也认。
    for kw in ["总共", "总计", "共计", "共", "计"] {
        entries.push((kw, StakeKind::Total));
    }
    entries.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    for (kw, kind) in entries {
        if !kw.is_empty() && before.ends_with(kw) {
            return Some((kw.len(), kind));
        }
    }
    None
}

fn stake_suffix(after: &str, settings: &KeywordSettings) -> Option<usize> {
    let mut kws: Vec<&str> = settings
        .get(Field::StakeSuffix)
        .iter()
        .map(String::as_str)
        .chain(BUILTIN_STAKE_SUFFIXES.iter().copied())
        .collect();
    kws.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    kws.into_iter()
        .find(|kw| !kw.is_empty() && after.starts_with(*kw))
        .map(str::len)
}

fn is_line_end(s: &str) -> bool {
    s.chars().all(|c| {
        // `#` / `＃` 是手写注单里常见的备注分隔符，`50#` 里的 50 仍算行末金额。
        c.is_whitespace() || "，。、；;,.!?！？()（）-－—–~～#＃".contains(c)
    })
}

/// `5.38` 这种「号码.号码」：点号两边都是 1–49 的号码。
///
/// 组合玩法里点号常常就是号码分隔符（`二中二 5.38  8.38 各10`），
/// 不能当成小数金额。
fn is_dotted_number_pair(s: &str) -> bool {
    let s = s.trim_end_matches('.');
    let mut parts = s.split('.');
    let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [a, b].iter().all(|p| {
        !p.is_empty() && p.parse::<u32>().is_ok_and(|n| (1..=49).contains(&n))
    })
}

/// 金额候选：阿拉伯数字和中文数字（「每组五块」「每组十块」）。
/// 最后一个 bool 表示是不是中文数字；中文数字只在有显式标记时才算金额，
/// 不做行末裸数字猜测。
fn number_runs(s: &str) -> Vec<(usize, usize, f64, bool)> {
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c.is_ascii_digit() {
            let start = i;
            let mut end = i + c.len_utf8();
            while let Some(&(j, d)) = it.peek() {
                if d.is_ascii_digit() || d == '.' {
                    end = j + d.len_utf8();
                    it.next();
                } else {
                    break;
                }
            }
            let token = s[start..end].trim_end_matches('.');
            if let Ok(v) = token.parse::<f64>() {
                out.push((start, end, v, false));
            }
        } else if is_cn_num_char(c) {
            let start = i;
            let mut end = i + c.len_utf8();
            while let Some(&(j, d)) = it.peek() {
                if is_cn_num_char(d) {
                    end = j + d.len_utf8();
                    it.next();
                } else {
                    break;
                }
            }
            if let Some(v) = cn_to_num(&s[start..end]) {
                out.push((start, end, v, true));
            }
        }
    }
    out
}

fn is_cn_num_char(c: char) -> bool {
    "零〇一二两三四五六七八九十百千万亿".contains(c)
}

/// 解析中文整数（一 / 十五 / 二十 / 一百二十 …）。
///
/// 支持口语里省略低位单位的写法：`两百一` = 210、`一百二` = 120、
/// `三千五` = 3500、`一万二` = 12000。带「零」时按字面读（`一百零二` = 102），
/// 最后一位是「十」时也不省略（`一百二十三` 仍是个位 3）。
fn cn_to_num(s: &str) -> Option<f64> {
    let digit = |c: char| -> Option<i64> {
        match c {
            '零' | '〇' => Some(0),
            '一' => Some(1),
            '二' | '两' => Some(2),
            '三' => Some(3),
            '四' => Some(4),
            '五' => Some(5),
            '六' => Some(6),
            '七' => Some(7),
            '八' => Some(8),
            '九' => Some(9),
            _ => None,
        }
    };
    let unit_of = |c: char| -> Option<i64> {
        match c {
            '十' => Some(10),
            '百' => Some(100),
            '千' => Some(1000),
            '万' => Some(10000),
            _ => None,
        }
    };
    let mut total = 0i64;
    let mut section = 0i64;
    let mut number = 0i64;
    let mut any = false;
    for c in s.chars() {
        if let Some(d) = digit(c) {
            number = d;
            any = true;
        } else {
            let unit = unit_of(c)?;
            any = true;
            if unit == 10000 {
                section = (section + number) * unit;
                total += section;
                section = 0;
            } else {
                if number == 0 {
                    number = 1;
                }
                section += number * unit;
            }
            number = 0;
        }
    }
    if !any {
        return None;
    }
    total += section + number;

    // 口语省略低位单位：`…百/千/万 + 一个尾数位`，尾数位实际表示下一级单位。
    // 标准读法已把它算成个位，这里只补差额 d × (隐含单位 - 1)。
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2
        && !chars.iter().any(|c| matches!(c, '零' | '〇'))
        && let Some(&last) = chars.last()
        && let Some(d) = digit(last)
        // 最后一个单位必须紧挨着尾数位（中间不能再有单位 / 数字）。
        && let Some(unit_pos) = chars[..chars.len() - 1]
            .iter()
            .rposition(|c| unit_of(*c).is_some())
        && unit_pos + 1 == chars.len() - 1
    {
        let implied = match unit_of(chars[unit_pos]) {
            Some(100) => 10,     // 百 → 十
            Some(1000) => 100,   // 千 → 百
            Some(10000) => 1000, // 万 → 千
            _ => 0,              // 十后面的尾数就是个位，不省略
        };
        if implied > 0 {
            total += d * (implied - 1);
        }
    }
    Some(total as f64)
}

// ---------------- 内容 ----------------

fn expand_ranges(s: &str, settings: &KeywordSettings) -> String {
    let mut seps: Vec<Vec<char>> = settings
        .get(Field::Range)
        .iter()
        .map(|kw| kw.chars().collect::<Vec<_>>())
        .filter(|kw| !kw.is_empty())
        .collect();
    // 多字区间词优先（如用户把「至」改成「直到」）。
    seps.sort_by(|a, b| b.len().cmp(&a.len()));

    let chars: Vec<char> = s.chars().collect();
    let digits_at = |start: usize| -> Option<(u32, usize)> {
        let mut end = start;
        while end < chars.len() && chars[end].is_ascii_digit() {
            end += 1;
        }
        if end == start {
            return None;
        }
        let n = chars[start..end].iter().collect::<String>().parse().ok()?;
        Some((n, end))
    };
    let sep_at = |at: usize| -> Option<usize> {
        seps
            .iter()
            .find(|sep| chars.get(at..at + sep.len()) == Some(sep.as_slice()))
            .map(Vec::len)
    };

    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        let Some((a, after_a)) = digits_at(start) else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        let cursor = after_a;

        // 「1头至4头」「1尾至9尾」：两头单位必须一致。
        if let Some(unit @ ('头' | '尾')) = chars.get(cursor).copied() {
            let exp = sep_at(cursor + 1).and_then(|sep_len| {
                let after_sep = cursor + 1 + sep_len;
                let (b, after_b) = digits_at(after_sep)?;
                (chars.get(after_b) == Some(&unit)).then_some((b, after_b))
            });
            if let Some((b, after_b)) = exp {
                let limit = if unit == '头' { 4 } else { 9 };
                if a <= b && b <= limit {
                    let mut nums: Vec<u32> = Vec::new();
                    for n in a..=b {
                        if unit == '头' {
                            nums.extend((n * 10).max(1)..=(n * 10 + 9).min(49));
                        } else {
                            nums.extend(
                                (0..=4)
                                    .map(|tens| tens * 10 + n)
                                    .filter(|v| (1..=49).contains(v)),
                            );
                        }
                    }
                    nums.sort_unstable();
                    nums.dedup();
                    if !nums.is_empty() {
                        out.push_str(
                            &nums
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(","),
                        );
                        i = after_b + 1;
                        continue;
                    }
                }
            }
            // 不展开：原样保留数字，单位与后面的内容交给下一轮处理。
            out.extend(chars[start..cursor].iter());
            i = cursor;
            continue;
        }

        // 普通号码区间：1至25。
        if let Some(sep_len) = sep_at(cursor) {
            let after_sep = cursor + sep_len;
            if let Some((b, after_b)) = digits_at(after_sep) {
                if a <= b && b - a <= 100 {
                    let nums: Vec<String> = (a..=b).map(|n| n.to_string()).collect();
                    out.push_str(&nums.join(","));
                    i = after_b;
                    continue;
                }
            }
        }
        out.extend(chars[start..cursor].iter());
        i = cursor;
    }
    out
}

/// 生肖生僻字映射（如 免→兔、候→猴）。
fn apply_variants(s: &str, settings: &KeywordSettings) -> String {
    if settings.zodiac_variants.is_empty() {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut buf = [0u8; 4];
    for c in s.chars() {
        let key: &str = c.encode_utf8(&mut buf);
        match settings.zodiac_variants.get(key).and_then(|v| v.chars().next()) {
            Some(correct) => out.push(correct),
            None => out.push(c),
        }
    }
    out
}

fn normalize_content(s: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut other = String::new();
    let mut chars = s.chars().peekable();

    let flush = |other: &mut String, tokens: &mut Vec<String>| {
        let t = other.trim();
        if let Some(tok) = normalize_word_token(t) {
            tokens.push(tok);
        }
        other.clear();
    };

    while let Some(c) = chars.next() {
        if is_zodiac(c) {
            flush(&mut other, &mut tokens);
            tokens.push(c.to_string());
        } else if c.is_ascii_digit() {
            flush(&mut other, &mut tokens);
            let mut digits = String::new();
            digits.push(c);
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    digits.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            match chars.peek() {
                Some(&'尾') | Some(&'头') => {
                    let suffix = chars.next().unwrap();
                    tokens.push(format!("{digits}{suffix}"));
                }
                _ => {
                    // 号码只有 1–49；大于 49 的数字（如单号「325号」）不是金额就舍弃，
                    // 不能写进内容列。
                    if let Ok(n) = digits.parse::<u32>() {
                        if (1..=49).contains(&n) {
                            tokens.push(format!("{n:02}"));
                        }
                    }
                }
            }
        } else if (c == '头' || c == '尾')
            && other.chars().last().is_some_and(|l| cn_digit(l).is_some())
        {
            // 「三头」「二尾」：中文数字 + 头/尾 要作为一个整体收尾，
            // 否则「三头二尾」会被并成一个词。
            other.push(c);
            flush(&mut other, &mut tokens);
        } else if is_separator(c) {
            flush(&mut other, &mut tokens);
        } else {
            other.push(c);
        }
    }
    flush(&mut other, &mut tokens);

    tokens.retain(|t| !is_noise_token(t));
    tokens.join(",")
}

/// 同一段连续号码里混用「逗号类」和「空格」分隔：
/// `35，46，48，7，1 9` 里的 `1 9` 很可能是漏写分隔符，或两位数 `19` 被空格拆开，
/// 应交人工复核。整段统一用空格（`1 2 3`）或统一用逗号（`1,2,3`）则不算混用。
fn mixed_number_separators(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let is_sep = |c: char| {
        matches!(
            c,
            '，' | '、' | ',' | '；' | ';' | '.' | '。' | '/' | '／' | '|' | '｜' | '+' | '＋'
                | '-' | '－' | '—' | '–' | '~' | '～'
        ) || c.is_whitespace()
    };
    let is_comma = |c: char| matches!(c, '，' | '、' | ',' | '；' | ';');
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // 一段连续号码：数字 + 号码分隔符（遇到生肖 / 文字就结束）。
        let mut j = i;
        while j < chars.len() && (chars[j].is_ascii_digit() || is_sep(chars[j])) {
            j += 1;
        }
        let mut comma = false;
        let mut space = false;
        for k in (i + 1)..j.saturating_sub(1) {
            if !chars[k - 1].is_ascii_digit() || !chars[k + 1].is_ascii_digit() {
                continue;
            }
            if is_comma(chars[k]) {
                comma = true;
            } else if chars[k].is_whitespace() {
                space = true;
            }
        }
        if comma && space {
            return true;
        }
        i = j.max(i + 1);
    }
    false
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || "，、；;：:,.|/+＋-－—–~～×✕╳✖".contains(c)
}

/// 多组号码之间使用的「分组符号」（与 `split_pick_groups` 一致）。
fn is_group_separator(c: char) -> bool {
    matches!(c, '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／')
}

/// 非数字内容词：只保留参考项目认识的属性词，其余（「复试」「复式」这类修饰词）
/// 不算投注内容，不能进「内容」列。
fn normalize_word_token(t: &str) -> Option<String> {
    if t.is_empty() || is_noise_token(t) {
        return None;
    }
    if is_attr_token(t) {
        return Some(t.to_string());
    }
    // 中文数字的头/尾写法：「三头」→「3头」、「二尾」→「2尾」。
    let chars: Vec<char> = t.chars().collect();
    if chars.len() == 2 && (chars[1] == '头' || chars[1] == '尾') {
        if let Some(d) = cn_digit(chars[0]) {
            return Some(format!("{d}{}", chars[1]));
        }
    }
    None
}

fn is_attr_token(t: &str) -> bool {
    let mut chars = t.chars();
    let single = chars.next().filter(|_| chars.next().is_none());
    match single {
        Some(c) => SINGLE_ATTR_CHARS.contains(&c) || MULTI_ATTR_WORDS.contains(&t),
        None => MULTI_ATTR_WORDS.contains(&t),
    }
}

fn cn_digit(c: char) -> Option<u8> {
    match c {
        '零' | '〇' => Some(0),
        '一' => Some(1),
        '二' | '两' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        _ => None,
    }
}

fn is_noise_token(t: &str) -> bool {
    matches!(
        t,
        "" | "各" | "每" | "共" | "合计" | "元" | "块" | "=" | "一注" | "每注"
    )
}

fn is_zodiac(c: char) -> bool {
    "鼠牛虎兔龙蛇马羊猴鸡狗猪".contains(c)
}

fn is_special_attr(content: &str) -> bool {
    const ATTR: &[&str] = &[
        "大", "小", "单", "双", "合大", "合小", "合单", "合双", "家禽", "野兽",
    ];
    let toks: Vec<&str> = content.split(',').filter(|s| !s.is_empty()).collect();
    // 生肖分组类属性词（`前肖`、`天肖`、`琴`…）和「家禽 / 野兽」同一口径。
    if toks.len() == 1
        && (ATTR.contains(&toks[0]) || crate::settle::is_attr_zodiac_word(toks[0]))
    {
        return true;
    }
    if toks.len() == 6 {
        let set: BTreeSet<&str> = toks.iter().copied().collect();
        return set.len() == 6 && toks.iter().all(|t| t.chars().count() == 1 && is_zodiac(t.chars().next().unwrap()));
    }
    false
}

// ---------------- 注数 ----------------

/// 没写档位的「连肖 / 连尾 / 不中」按内容数量补出档位，和参考项目一致。
/// 连尾 / 连肖的内容归一：
/// - 连尾：纯数字自动变成尾数（`1` → `1尾`，`13` → `3尾`）；
/// - 连肖：纯数字自动换成对应生肖（`01` → `马`）；
/// - 其余内容原样保留，重复项去重（同一个尾 / 生肖写两遍没有意义）。
///
/// 只处理明确的连尾 / 连肖；其它玩法不碰。
fn normalize_lian_content<'a>(
    content: &'a str,
    kind: PlayKind,
    name: &str,
) -> std::borrow::Cow<'a, str> {
    let lian_wei = matches!(kind, PlayKind::LianWei(_)) || name == "连尾";
    let lian_xiao = matches!(kind, PlayKind::LianXiao(_)) || name == "连肖";
    if !lian_wei && !lian_xiao {
        return std::borrow::Cow::Borrowed(content);
    }
    let mut out: Vec<String> = Vec::new();
    let mut changed = false;
    for token in content.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let numeric = token.chars().all(|c| c.is_ascii_digit());
        let mapped = if numeric {
            match token.parse::<u32>() {
                Ok(n) if lian_wei => {
                    changed = true;
                    Some(format!("{}尾", n % 10))
                }
                Ok(n) => crate::settle::zodiac_of(n).map(|zodiac| {
                    changed = true;
                    zodiac.to_string()
                }),
                Err(_) => None,
            }
        } else {
            None
        };
        let token = mapped.unwrap_or_else(|| token.to_string());
        if out.contains(&token) {
            changed = true;
        } else {
            out.push(token);
        }
    }
    if changed {
        std::borrow::Cow::Owned(out.join(","))
    } else {
        std::borrow::Cow::Borrowed(content)
    }
}

/// 连肖内容里的生肖 token（纯数字先按号码表映射成生肖）。
fn lian_xiao_tokens(text: &str, settings: &KeywordSettings) -> Vec<String> {
    normalize_content(&apply_variants(text, settings))
        .split(',')
        .filter(|t| !t.is_empty())
        .map(|t| {
            if t.chars().all(|c| c.is_ascii_digit()) {
                t.parse::<u32>()
                    .ok()
                    .and_then(crate::settle::zodiac_of)
                    .map(str::to_string)
                    .unwrap_or_else(|| t.to_string())
            } else {
                t.to_string()
            }
        })
        .collect()
}

/// 连肖一行里用分隔符写成了多组，且每组恰好是 N 个生肖（N = 连肖档位）。
///
/// 例：`3连肖鼠羊虎.猪狗兔.一组100` → 两组 `鼠,羊,虎` / `猪,狗,兔`。
/// 逗号既可能是组内分隔、也可能组间分隔：按分隔符切开后，只有**每段都
/// 恰好 N 个纯生肖**才认为是在分组，否则返回 None 交给原流程。
fn split_lian_xiao_groups(
    content: &str,
    size: usize,
    settings: &KeywordSettings,
) -> Option<Vec<String>> {
    if size == 0 || !content.chars().any(|c| matches!(c, '.' | '．' | '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／')) {
        return None;
    }
    let is_sep = |c: char| matches!(c, '.' | '．' | '，' | '、' | '；' | ';' | '|' | '｜' | '/' | '／');
    let mut groups: Vec<String> = Vec::new();
    for seg in content.split(is_sep) {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let tokens = lian_xiao_tokens(seg, settings);
        if tokens.len() != size || !tokens.iter().all(|t| is_single_zodiac(t)) {
            return None;
        }
        groups.push(tokens.join(","));
    }
    (groups.len() >= 2).then_some(groups)
}

fn adjust_generic_play(play: &(String, PlayKind), content: &str) -> (String, PlayKind) {
    let tokens: Vec<&str> = content.split(',').filter(|s| !s.is_empty()).collect();
    let numeric = || {
        tokens
            .iter()
            .filter(|t| t.chars().all(|c| c.is_ascii_digit()))
            .count()
    };
    match play.0.as_str() {
        "连肖" => {
            let n = tokens
                .iter()
                .filter(|t| {
                    let mut it = t.chars();
                    it.next().map(is_zodiac).unwrap_or(false) && it.next().is_none()
                })
                .count()
                .clamp(2, 5);
            (format!("{}连肖", cn(n)), PlayKind::LianXiao(n))
        }
        "连尾" => {
            let n = tokens.iter().filter(|t| t.ends_with('尾')).count().clamp(2, 4);
            (format!("{}连尾", cn(n)), PlayKind::LianWei(n))
        }
        "不中" => {
            let n = numeric().clamp(5, 10);
            (format!("{}不中", cn(n)), PlayKind::BuZhong(n))
        }
        _ => play.clone(),
    }
}

fn cn(n: usize) -> &'static str {
    match n {
        2 => "二",
        3 => "三",
        4 => "四",
        5 => "五",
        6 => "六",
        7 => "七",
        8 => "八",
        9 => "九",
        10 => "十",
        _ => "二",
    }
}

/// 一行展开成多少个实际投注（用于总金额）。
fn bet_count(kind: &PlayKind, content: &str) -> f64 {
    let picks: Vec<&str> = content.split(',').filter(|s| !s.is_empty()).collect();
    let groups = picks.len();
    match kind {
        PlayKind::Special | PlayKind::FlatNumber => expanded_count(&picks),
        PlayKind::FlatSpecial => groups.max(1) as f64,
        // 复式组合按展开后的号码个数算（生肖/尾数先展开成号码）。
        // 重复号码只算一个，避免注数与金额被放大。
        PlayKind::Combo(size) => {
            let mut unique: Vec<&str> = Vec::new();
            for t in &picks {
                if !unique.contains(t) {
                    unique.push(t);
                }
            }
            comb(expanded_count(&unique) as usize, *size) as f64
        }
        PlayKind::LianXiao(size) | PlayKind::LianWei(size) => {
            comb(groups, *size) as f64
        }
        // 不中可以把生肖 / 尾数 / 属性词展开成号码后再组合。
        PlayKind::BuZhong(size) => {
            let mut nums: Vec<u32> = Vec::new();
            for t in &picks {
                for n in crate::settle::token_numbers(t) {
                    if !nums.contains(&n) {
                        nums.push(n);
                    }
                }
            }
            comb(nums.len(), *size) as f64
        }
        PlayKind::ZhongYi(3) => {
            // 三中一允许属性词 / 生肖 / 尾数，按展开后的号码数算组合。
            let covered = covered_number_count(&picks);
            comb(covered, 3) as f64
        }
        PlayKind::ZhongYi(_) | PlayKind::LiuXiao => 1.0,
    }
}

/// 内容 token 展开成号码后的去重个数（生肖 / 尾数 / 头数 / 属性词）。
fn covered_number_count(picks: &[&str]) -> usize {
    let mut nums: Vec<u32> = Vec::new();
    for t in picks {
        for n in crate::settle::token_numbers(t) {
            if !nums.contains(&n) {
                nums.push(n);
            }
        }
    }
    nums.len()
}

/// 特码/平码一个 token 覆盖的号码数（生肖、尾数、头数、属性词）。
fn expanded_count(picks: &[&str]) -> f64 {
    let n: usize = picks.iter().map(|t| token_size(t)).sum();
    n.max(1) as f64
}

/// 一个内容词覆盖的号码数。生肖与参考项目的号码表一致：马 5 个，其余 4 个。
fn token_size(t: &str) -> usize {
    if t.contains(',') {
        // 拖注的每个分组里可能写了多个号码 / 生肖：「(07,31,43)拖…」按 3 个号码算。
        // 重复的号码只算一次。
        let mut unique: Vec<&str> = Vec::new();
        for part in t.split(',').filter(|part| !part.is_empty()) {
            if !unique.contains(&part) {
                unique.push(part);
            }
        }
        return unique.into_iter().map(token_size).sum();
    }
    if t.chars().all(|c| c.is_ascii_digit()) {
        1
    } else if t.chars().count() == 1 && is_zodiac(t.chars().next().unwrap()) {
        // 生肖号码数按服务器下发的映射走（没下发时退回内置：马 5 个、其余 4 个）。
        crate::settle::zodiac_numbers(t)
            .map(|v| v.len())
            .unwrap_or(if t == "马" { 5 } else { 4 })
    } else {
        tail_size(t)
            .or_else(|| head_size(t))
            .or_else(|| attr_size(t))
            .unwrap_or(1)
    }
}

fn tail_size(t: &str) -> Option<usize> {
    let d = t.strip_suffix('尾')?.parse::<u32>().ok()?;
    Some(crate::settle::tail_numbers(d).len())
}

fn head_size(t: &str) -> Option<usize> {
    let d = t.strip_suffix('头')?.parse::<u32>().ok()?;
    if d > 4 {
        return None;
    }
    Some(crate::settle::head_group_numbers(d).len())
}

/// 属性词覆盖的号码个数（算注数用）。
///
/// 优先按 `settle::attr_numbers` 算：它会先查服务器下发的属性词映射，没有再
/// 回落到内置号码表。这样注数和号码展开是同一个口径，映射改了号码集合，
/// 注数会跟着变。只有内置表也没收录的「合单 / 合双」才用固定个数。
fn attr_size(t: &str) -> Option<usize> {
    if let Some(nums) = crate::settle::attr_numbers(t) {
        return Some(nums.len());
    }
    match t {
        "合单" => Some(25),
        "合双" => Some(24),
        _ => None,
    }
}

fn per_stake(kind: &PlayKind, content: &str, stake: Stake) -> Option<f64> {
    // 特码的「每组总额」在 emit_special_per_group 里单独处理；其余玩法的
    // 「每组总额」按参考项目就是每注金额（每个写出来的组各一份）。
    if !matches!(stake.kind, StakeKind::Total) {
        return Some(stake.amount);
    }
    let picks: Vec<&str> = content.split(',').filter(|s| !s.is_empty()).collect();
    let numeric = picks.iter().filter(|t| t.chars().all(|c| c.is_ascii_digit())).count();
    let groups = picks.len();
    // 特码 / 平码的生肖、尾数、属性词要展开成号码再摊总额：`蛇猪鸡共1000`
    // 是 12 个号各 83.33，不是 3 个 token 各 333.33。组合玩法在 emit_bet 里
    // 已经把 content 展开成号码，numeric 就是号码数。
    let expanded = expanded_count(&picks).max(1.0) as usize;
    let combos = match kind {
        PlayKind::Special | PlayKind::FlatNumber => expanded,
        PlayKind::FlatSpecial => groups.max(1),
        PlayKind::Combo(size) => comb(numeric, *size),
        PlayKind::LianXiao(size) | PlayKind::LianWei(size) | PlayKind::BuZhong(size) => {
            comb(groups, *size)
        }
        PlayKind::ZhongYi(3) => comb(covered_number_count(&picks), 3),
        PlayKind::ZhongYi(_) | PlayKind::LiuXiao => 1,
    };
    Some(stake.amount / combos.max(1) as f64)
}

fn comb(n: usize, k: usize) -> usize {
    if k == 0 {
        return 1;
    }
    // 号码不够一注（如三中三只写了 2 个号）：组合数为 0，不能按 1 注算金额，
    // 否则总账会把这张无效注单算进去，而风险面板展开不出任何组合，两边对不上。
    if n < k {
        return 0;
    }
    let k = k.min(n - k);
    (1..=k).fold(1usize, |acc, i| acc * (n + 1 - i) / i)
}

pub fn fmt_amount(v: f64) -> String {
    let r = (v * 100.0).round() / 100.0;
    if (r - r.round()).abs() < 1e-9 {
        format!("{}", r.round() as i64)
    } else {
        let s = format!("{r:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(raw: &str) -> ConvertOutput {
        convert(raw, &KeywordSettings::default())
    }

    #[test]
    fn play_tight_amounts_follow_total_style_and_match_summary() {
        // 二中二已经用「=60」写了总额；后面紧贴玩法的 40 / 30 也按总额理解，
        // 合计 130 与单独的「共130」一致，不存疑。
        let out = conv("二中二，31+24+41+47=60，三中三40，特碰30\n共130");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 31,24,41,47 各组 10",
                "澳 三中三 31,24,41,47 各组 10",
                "澳 特碰 31,24,41,47 各组 5",
            ]
        );
        assert_eq!(out.bets[0].amount, 60.0);
        assert_eq!(out.bets[1].amount, 40.0);
        assert_eq!(out.bets[2].amount, 30.0);
        assert_eq!(out.total_stake, 130.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn configured_suffix_words_are_recognized() {
        // 默认配置里的单字后缀（以及内置的「只」）都生效。
        for kw in ["元", "块", "米", "%", "只"] {
            let raw = format!("三中三 1,2,3 各10{kw}");
            let out = conv(&raw);
            assert_eq!(out.bets.len(), 1, "{raw}: {:?}", out.reasons);
            assert_eq!(out.bets[0].amount, 10.0, "{raw}");
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
        }
    }

    #[test]
    fn custom_multi_char_and_region_suffixes_work() {
        let mut s = KeywordSettings::default();
        s.set(
            Field::StakeSuffix,
            vec![
                "元".into(),
                "块钱".into(),
                "港币".into(),
                "RMB".into(),
            ],
        );

        // 多字后缀后面直接接下一组号码：必须切成两组，不能并成一注。
        let out = convert("三中三 1,2,3 各10块钱 4,5,6 各20块钱", &s);
        assert_eq!(out.bets.len(), 2, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 30.0);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 后缀含地区词「港」：不能被误判成香港，默认仍是澳门。
        let out = convert("三中三 1,2,3 各10港币", &s);
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].lottery, "澳门");
        assert_eq!(out.bets[0].amount, 10.0);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 明确写了「香港」时仍按香港，后缀里的「港」不重复触发地区。
        let out = convert("香港 三中三 1,2,3 各10港币", &s);
        assert_eq!(out.bets[0].lottery, "香港");
        assert_eq!(out.bets[0].amount, 10.0);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 英文字母后缀。
        let out = convert("三中三 1,2,3 各10RMB", &s);
        assert_eq!(out.bets[0].amount, 10.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn single_play_with_repeated_number_amount_groups_splits() {
        let raw = "三中三17.23.49=1  5.37.23=1  6.17.49=1  48.5.37=1   36.17.49=1  10.36.49=1    1.17.43=1  1.6.17=1   41.37.6=1   10.43.17=1";
        let out = conv(raw);
        assert_eq!(out.bets.len(), 10, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 10.0);
        // 组间用空格、组内用点号：符号不同，按分块符处理并存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
        assert_eq!(out.bets[0].line, "澳 三中三 17,23,49 各组 1");
        assert_eq!(out.bets[3].line, "澳 三中三 48,05,37 各组 1");
        assert_eq!(out.bets[9].line, "澳 三中三 10,43,17 各组 1");
    }

    #[test]
    fn single_play_amount_group_split_keeps_region_and_single_group() {
        // 只有一组时交给原流程，不拆。
        let out = conv("三中三17.23.49=1");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 1.0);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 地区前缀要保留到每一组。
        let out = conv("香港三中三17.23.49=1 5.37.23=1");
        assert_eq!(out.bets.len(), 2, "{:?}", out.reasons);
        assert!(out.bets.iter().all(|b| b.lottery == "香港"));
        assert_eq!(out.total_stake, 2.0);
        // 组内点号、组间空格：符号不同，存疑。
        assert!(out.doubtful, "{:?}", out.reasons);

        // 逗号分隔的号码不是「多个带金额的组」，不能被拆开。
        let out = conv("三中三 1,2,3 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].amount, 10.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn decimal_single_bet_is_doubtful() {
        // 原文直接写小数单注。
        let out = conv("三中三 1,2,3 各12.5");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("单注金额不是整数")),
            "{:?}",
            out.reasons
        );

        // 总额除不尽：二中二 3 个号 = 3 注，100 / 3 = 33.33。
        let out = conv("二中二 1,2,3 共100");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("单注金额不是整数")),
            "{:?}",
            out.reasons
        );

        // 能整除的单注不存疑。
        let out = conv("二中二 1,2,3 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn summary_total_mismatch_is_doubtful() {
        // 明细合计 130，但总结写 120 → 必须存疑，并说明差额。
        let out = conv("二中二，31+24+41+47=60，三中三40，特碰30\n共120");
        assert_eq!(out.total_stake, 130.0);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("总结金额") && r.contains("120") && r.contains("130")),
            "{:?}",
            out.reasons
        );
    }

    fn one(raw: &str) -> BetItem {
        let out = conv(raw);
        assert_eq!(out.bets.len(), 1, "raw={raw} out={:?}", out.bets);
        out.bets[0].clone()
    }

    fn lots(out: &ConvertOutput) -> Vec<&str> {
        out.bets.iter().map(|b| b.lottery.as_str()).collect()
    }

    #[test]
    fn multiple_plays_header_applies_to_following_numbers() {
        let out = conv("二中二，三中三，特碰\n28X29X10X5=每组各3");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 28,29,10,05 各组 3",
                "澳 三中三 28,29,10,05 各组 3",
                "澳 特碰 28,29,10,05 各组 3",
            ]
        );
    }

    #[test]
    fn number_line_without_play_is_doubtful_when_paragraph_has_multiple_plays() {
        // 第 5 行 `4尾x8尾 各5` 没写玩法，而本段同时有三中三和二中二，
        // 不能默默沿用上一行的三中三。
        let raw = "19.18.44.49三中三 二中二各5\n\
                   29.39.48.18.24.44三中三 二中二 各2\n\
                   08.18.28.38.48三中三 二中二各3\n\
                   4尾x8尾x马 三中三 各1\n\
                   4尾x8尾 各5\n\
                   马x鼠x牛 三中三 各1\n\
                   马x鼠 二中二各10";
        let out = conv(raw);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("第 5 行") && r.contains("没写玩法")),
            "{:?}",
            out.reasons
        );

        // 整段只有一种玩法时，号码行没写玩法仍可安全继承，不报存疑。
        let out = conv("三中三 1,2,3各5\n4,5,6各5");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn combo_plays_accept_attribute_words() {
        // 蓝波 = 16 个号码；三中三 C(16,3)=560 注。
        let out = conv("三中三 蓝波 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        let b = &out.bets[0];
        assert_eq!(b.play, "三中三");
        assert_eq!(b.content.split(',').count(), 16);
        assert_eq!(b.bets, 560.0);
        assert_eq!(b.stake, "各组 10");
        assert!(!out.invalid, "{:?}", out.reasons);

        // 特碰 C(16,2)=120 注。
        let out = conv("特碰 蓝波 各10");
        assert_eq!(out.bets[0].bets, 120.0, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);

        // 三中一同样按属性词展开后的号码数算组合。
        let out = conv("三中一 蓝波 各10");
        assert_eq!(out.bets[0].bets, 560.0, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn play_with_numbers_between_two_plays_is_doubtful() {
        // 两种玩法中间夹号码，且后一个玩法后面也带号码 → 归属不明确。
        let out = conv("三中三1,2,3二中二4,5");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("之间夹着号码") && r.contains("无法确定中间这些号码")),
            "{:?}",
            out.reasons
        );

        // 后一个玩法只是「玩法+金额」的追加写法，不报。
        let out = conv("三中三1,2,3特碰各5");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn paragraph_with_bare_expressions_between_two_plays_is_doubtful() {
        let out = conv("三中三\n1,2,3\n4,5,6\n二中二7,8");
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("只写号码、没有金额") && r.contains("首尾两行")),
            "{:?}",
            out.reasons
        );
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn repeated_play_word_in_one_line_is_doubtful() {
        let out = conv("三中三1,2,3 三中三4,5,6");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("重复出现")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn same_play_with_different_keyword_in_one_line_is_doubtful() {
        // 相同玩法但关键词不同（三中三 / 三星），也算重复出现。
        let out = conv("三中三1,2,3 三星4,5,6");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("重复出现") && r.contains("三中三")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn newline_between_single_numbers_is_number_separator() {
        // 一行一个号 + 玩法/金额：换行是号码分隔，不是三笔注单。
        for raw in ["11\n27\n43\n三中三各5", "三中三\n11\n27\n43\n各5"] {
            let out = conv(raw);
            let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                lines,
                vec!["澳 三中三 11,27,43 各组 5"],
                "{raw} reasons={:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(!out.invalid, "{raw}: {:?}", out.reasons);
        }
    }

    #[test]
    fn number_separator_is_inferred_per_line() {
        let settings = KeywordSettings::default();
        for (raw, sep) in [
            ("12-36-27-39-32-20三中三各5", '-'),
            ("02.09.13.23.25三中三各5", '.'),
            ("01 02 03三中三各5", ' '),
        ] {
            assert_eq!(
                infer_number_separator(raw, &settings).sep,
                Some(sep),
                "{raw}"
            );
        }
    }

    #[test]
    fn group_count_note_is_not_a_number() {
        // 「16组」是这注 4×4 的组合数说明，16 不是号码，不能被拼进号码串。
        let out = conv("特碰狗兔各50。  16组");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        let b = &out.bets[0];
        assert_eq!(b.content, "(狗)拖(兔)");
        assert_eq!(b.bets, 16.0);
        assert_eq!(b.stake, "各组 50");
        // 自动插「拖」属于分组判断，需要人工确认不是复式。
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn three_in_three_with_one_drag_is_doubtful() {
        // 只有一个拖 = 两组，三中三至少要两个拖（三组）。
        let out = conv("三星33拖1-2-21-24-26-27-34-30-42各7");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("拖注分组不足") && r.contains("三中三")),
            "{:?}",
            out.reasons
        );

        // 二中二一个拖就是两组，是合法的拖注，不存疑。
        let out = conv("二中二33拖1-2-3-4各7");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn each_play_keeps_its_own_amount_before_fu_shi_play() {
        // `50#，复式二中二`：50 是三中三的金额（`#` 只是备注分隔符），
        // `复式` 修饰的是后面的二中二，不能把前一个玩法的金额挤成段落金额。
        for raw in [
            "04-10-14三中三50#，复式二中二每组各30",
            "04-10-14三中三50，复式二中二每组各30",
        ] {
            let out = conv(raw);
            let bet_lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                bet_lines,
                vec![
                    "澳 三中三 04,10,14 各组 50",
                    "澳 二中二 04,10,14 各组 30",
                ],
                "{raw} reasons={:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(!out.invalid, "{raw}: {:?}", out.reasons);
        }

        // `50#` 行尾：`#` 当作备注分隔符，50 仍是金额。
        let out = conv("04-10-14三中三50#");
        assert_eq!(out.bets[0].line, "澳 三中三 04,10,14 各组 50");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn amount_suffix_then_dot_starts_next_group() {
        // `10块.4.14…`：金额后缀后的点号是组间分隔符，不是小数或号码分隔符。
        let out = conv("8.18.28.38.48三中三一组10块.4.14.12.49三中三一组10块，澳门");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 08,18,28,38,48 各组 10",
                "澳 三中三 04,14,12,49 各组 10",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn mixed_comma_and_space_in_numbers_is_doubtful() {
        // `1 9` 夹在逗号分隔的号码里：可能是漏分隔符，或 `19` 被空格拆开。
        let out = conv("35，46，48，7，1 9三星二星各5");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("号码之间逗号和空格混用")),
            "{:?}",
            out.reasons
        );

        // 整段统一用空格（`1 2 3`）不算混用。
        let out = conv("特码狗各5，虎各3，1 2 3 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn handwritten_ten_is_plus_and_two_is_equals() {
        // 「十」当加号、「二」当等号，`元` 后面直接接下一组号码 → 拆成两注。
        let out = conv("三中三3十31十29二15元20十10十23二10元");
        let bet_lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            bet_lines,
            vec!["澳 三中三 03,31,29 各组 15", "澳 三中三 20,10,23 各组 10"]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);

        // 玩法词里的「十」不能被当成加号。
        let out = conv("十不中 1,2,3,4,5 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].play, "十不中");
    }

    #[test]
    fn handwritten_two_acts_as_equals_before_amount() {
        let bet_lines = |out: &ConvertOutput| -> Vec<String> {
            out.bets.iter().map(|b| b.line.clone()).collect()
        };

        // 「二」当等号写在金额前，等同配置里的「=」：显式总额，不再靠猜。
        let out = conv("三中三19.24.46二10");
        assert_eq!(bet_lines(&out), vec!["澳 三中三 19,24,46 各组 10"]);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 同一行两组、各自带「二金额」：要按组拆开，不能合并。
        let out = conv("三中三19.24.46二10，二中二10.20二5");
        assert_eq!(
            bet_lines(&out),
            vec!["澳 三中三 19,24,46 各组 10", "澳 二中二 10,20 各组 5"]
        );
        // 用「，」分块 → 存疑并提示分块符。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("分块符") && r.contains("，")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);

        // 总额写法：120 按 4 个号码摊成每号 30。
        let out = conv("13x14x20x39二120米");
        assert_eq!(bet_lines(&out), vec!["澳 特码 13,14,20,39 各数 30"]);

        // 玩法词里的「二」不能被换掉（尤其是同一行出现多次时）。
        let out = conv("二中二10.20二5");
        assert_eq!(bet_lines(&out), vec!["澳 二中二 10,20 各组 5"]);
    }

    #[test]
    fn inline_play_headers_apply_only_to_following_group() {
        // 同一行里「只写玩法」的头（不带金额）只管紧跟的那组号码：
        // 双星只管第一组，三星只管第二组，不能两组合并后每个玩法都出一遍。
        let out = convert_with_replacements(
            "复试双星，13x14x20x39=120米，\
             复试三星，13x14x20x39=120米，\
             三星。13x20x41，13x39x41，各20米",
            &KeywordSettings::default(),
            &crate::replacements::default_rules(),
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                // 120 是总额，按注数摊分：二中二 C(4,2)=6 注 → 20；三中三 C(4,3)=4 注 → 30。
                "澳 二中二 13,14,20,39 各组 20",
                "澳 三中三 13,14,20,39 各组 30",
                "澳 三中三 13,20,41 各组 20",
                "澳 三中三 13,39,41 各组 20",
            ],
            "reasons={:?}",
            out.reasons
        );
        // 写了「复式」又用 X（替换成「拖」）：无法确定复式还是对乘 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("对乘")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn exclamation_mark_splits_groups_with_own_stakes() {
        // `！` 作为「这一注写完了」的分块符：两段各自带自己的 `/5` 金额。
        let out = conv("三中三\n14-45-36/5！12-41-48/5！");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 14,45,36 各组 5",
                "澳 三中三 12,41,48 各组 5",
            ]
        );
        // 「！」被当成分块符 → 存疑并提示。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("分块符") && r.contains("！")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn comma_groups_each_keep_their_own_play_and_stake() {
        // 逗号既是号码分隔符，也是组间分隔符：前一组「号码 + 玩法 + 金额」写完后，
        // 逗号后面下一组号码带自己的玩法，两组不能并成一注。
        let out = conv("10，35，39，三中三各6， 10，11，35，三中三各5，");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 10,35,39 各组 6",
                "澳 三中三 10,11,35 各组 5",
            ]
        );
        // 「，」被当成分块符 → 存疑并提示。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("分块符") && r.contains("，")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn dotted_number_groups_with_drag_keep_three_groups() {
        // `19.43` / `10.34` / `9.21` 是号码串（点号分隔），不是小数：
        // 共 6 个号码 + 两个拖 = 3 组拖注，不能按「三个号码 + 两个拖」误判。
        let b = one("三中三19.43拖10.34拖9.21每组各8");
        assert_eq!(b.play, "三中三");
        assert_eq!(b.content, "(19,43)拖(10,34)拖(09,21)");
        assert_eq!(b.bets, 8.0);
        assert_eq!(b.amount, 64.0);
        let out = conv("三中三19.43拖10.34拖9.21每组各8");
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn comma_separated_groups_keep_their_trailing_plays() {
        // 每组「二中二 + 号码 + 各5」后面跟着只写玩法与金额的「三中三各5，特碰各5」，
        // 这些玩法属于前面这组号码，不能被并到下组号码上。
        let out = conv(
            "二中二10+20+23+28各5，三中三各5，特碰各5，\
             二中二14+45+36各5，三中三5，特碰各5，\
             二中二26+49+6+40各5，三中三各5，特碰各5",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 10,20,23,28 各组 5",
                "澳 三中三 10,20,23,28 各组 5",
                "澳 特碰 10,20,23,28 各组 5",
                "澳 二中二 14,45,36 各组 5",
                "澳 三中三 14,45,36 各组 5",
                "澳 特碰 14,45,36 各组 5",
                "澳 二中二 26,49,06,40 各组 5",
                "澳 三中三 26,49,06,40 各组 5",
                "澳 特碰 26,49,06,40 各组 5",
            ]
        );
        // 「，」被当成分块符 → 存疑并提示。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("分块符") && r.contains("，")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn multiple_plays_header_with_builtin_replacements() {
        let rules = crate::replacements::default_rules();
        let out = convert_with_replacements(
            "二中二，三中三，特碰\n28X29X10X5=每组各3",
            &KeywordSettings::default(),
            &rules,
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 28,29,10,05 各组 3",
                "澳 三中三 28,29,10,05 各组 3",
                "澳 特碰 28,29,10,05 各组 3",
            ],
            "reasons={:?}",
            out.reasons
        );
    }

    #[test]
    fn multiple_groups_and_plays_cartesian_product() {
        let out = conv(
            "20.04.01，37.36.16，41.33.30，40.34.21，这样4组三中三和三中二各10",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 20,04,01 各组 10",
                "澳 三中二 20,04,01 各组 10",
                "澳 三中三 37,36,16 各组 10",
                "澳 三中二 37,36,16 各组 10",
                "澳 三中三 41,33,30 各组 10",
                "澳 三中二 41,33,30 各组 10",
                "澳 三中三 40,34,21 各组 10",
                "澳 三中二 40,34,21 各组 10",
            ]
        );
    }

    #[test]
    fn digits_inside_play_keywords_are_not_stakes() {
        let b = one("1,2,3 3中3");
        assert_eq!(b.play, "三中三");
        assert_eq!(b.content, "01,02,03");
        assert_eq!(b.stake, "—");
    }

    #[test]
    fn unparseable_text_produces_empty_result() {
        assert!(conv("这不是注单").bets.is_empty());
        assert!(!conv("三中三 1,2,3各10").bets.is_empty());
    }

    #[test]
    fn replacements_apply_before_conversion() {
        let rules = vec![
            ("复试".to_string(), "复式".to_string()),
            ("阿".to_string(), "各".to_string()),
        ];
        let out = convert_with_replacements(
            "三中三 1,2,3阿10 复试",
            &KeywordSettings::default(),
            &rules,
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.bets.len(), 1);
        assert!(out.bets[0].line.ends_with("各组 10"));
    }

    #[test]
    fn doubtful_requires_play_numbers_and_stake_in_one_line() {
        assert!(!conv("三中三 1,2,3各10").doubtful);
        assert!(!conv("特码 1,2,3各1000").doubtful);
        // 三个生肖自动按拖注分组 → 是复式还是对乘需要人工确认。
        assert!(conv("三中三 龙虎狗 各100").doubtful);
        // 缺金额
        assert!(conv("三中三 龙虎狗").doubtful);
        // 没写玩法、整段走默认特码 → 不存疑
        assert!(!conv("1,2,3各10").doubtful);
        // 写了玩法却没有显式金额 → 存疑（行末裸数字是猜的，不算）
        assert!(conv("特码 龙虎狗").doubtful);
        assert!(conv("特码 1,2,3\n4,5,6").doubtful);
        // 玩法写在头行、号码行写了显式金额 → 三要素齐全
        assert!(!conv("三中三\n1,2,3各10").doubtful);
        // 第一行齐全，后面的号码行可以沿用玩法
        assert!(!conv("三中三 1,2,3各10\n1,2,4各10").doubtful);
        // 但仍然缺金额的行会存疑
        assert!(conv("特码 龙虎狗\n三中三 龙虎狗").doubtful);
        // 只有玩法/金额、没有号码 → 存疑（也没有可转换的注单）
        assert!(conv("三中三 各5").doubtful);
    }

    #[test]
    fn oversize_number_inside_picks_is_doubtful() {
        // `4418` 夹在表达式中间：不可能是号码，多半漏写了分隔符。
        let rules = crate::replacements::default_rules();
        let out = convert_with_replacements(
            "26.49.22.4418.30.复试三中三各一块，二中二各两块，",
            &KeywordSettings::default(),
            &rules,
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("4418")),
            "{:?}",
            out.reasons
        );
        // 正常的两位数号码不误报。
        assert!(!conv("三中三 44,18,30各5").doubtful);
        // 头尾写法不按超范围号码处理。
        assert!(!conv("五不中 1尾 各10").doubtful);
    }

    #[test]
    fn written_play_missing_from_result_is_doubtful() {
        // 原文写了二中二 / 特串(=特碰)，转换结果里只有三中三 → 存疑。
        let out = conv("16.27.45.31.33.29三中三各5\n二中特串各2\n31.33.29.45三中三各5");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("二中二") && r.contains("特碰")),
            "{:?}",
            out.reasons
        );
        // 原文玩法都出现在结果里 → 这条规则不触发存疑。
        let out = conv("三中三 1,2,3各5\n特碰 4,5各5");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn play_word_alone_in_paragraph_is_doubtful() {
        // 玩法词单独一个段落：没有号码可投注，交人工复核（特码也一样）。
        assert!(conv("特码\n\n1,2,3各10").doubtful);
        assert!(conv("三中三\n\n1,2,3各10").doubtful);
        assert!(conv("特码 各5\n\n1,2,3各10").doubtful);
        // 同一段里玩法头 + 号码是正常写法，不存疑
        assert!(!conv("特码\n1,2,3各10").doubtful);
        assert!(!conv("三中三\n1,2,3各10").doubtful);
        // 彩种单独成段、或「彩种 + 玩法」单独成段：彩种 / 玩法不会作用到空行
        // 之后的那一段，等于没有可投注内容，同样存疑（用户 2026-11-28 定）。
        assert!(conv("澳门\n\n1,2,3各10").doubtful);
        assert!(conv("澳门 特码\n\n1,2,3各10").doubtful);
        assert!(conv("澳门 香港\n\n1,2,3各10").doubtful);
        // 同一段里彩种头 + 号码是正常写法，不存疑。
        assert!(!conv("澳门\n1,2,3各10").doubtful);
    }

    #[test]
    fn all_default_play_keywords_are_recognized() {
        let s = KeywordSettings::default();
        let cases: &[(Field, &str, &str)] = &[
            (Field::ThreeInThree, "三中三", "01,02,03"),
            (Field::TwoInTwo, "二中二", "01,02"),
            (Field::TwoAllHit, "二全中", "01,02"),
            (Field::ThreeInTwo, "三中二", "01,02,03"),
            (Field::SpecialHit, "特碰", "01,02"),
            (Field::SpecialNumber, "特码", "01"),
            (Field::FlatNumber, "平码", "01"),
            (Field::FlatSpecial, "平特", "龙,虎"),
            (Field::LianXiao2, "二连肖", "鼠,牛"),
            (Field::LianXiao3, "三连肖", "鼠,牛,虎"),
            (Field::LianXiao4, "四连肖", "鼠,牛,虎,兔"),
            (Field::LianXiao5, "五连肖", "鼠,牛,虎,兔,龙"),
            (Field::LianWei2, "二连尾", "0尾,1尾"),
            (Field::LianWei3, "三连尾", "0尾,1尾,2尾"),
            (Field::LianWei4, "四连尾", "0尾,1尾,2尾,3尾"),
            (Field::BuZhong5, "五不中", "01,02,03,04,05"),
            (Field::BuZhong6, "六不中", "01,02,03,04,05,06"),
            (Field::BuZhong7, "七不中", "01,02,03,04,05,06,07"),
            (Field::BuZhong8, "八不中", "01,02,03,04,05,06,07,08"),
            (Field::BuZhong9, "九不中", "01,02,03,04,05,06,07,08,09"),
            (Field::BuZhong10, "十不中", "01,02,03,04,05,06,07,08,09,10"),
            (Field::ZhongYi3, "三中一", "01,02,03"),
            (Field::ZhongYi4, "四中一", "01,02,03,04"),
            (Field::ZhongYi5, "五中一", "01,02,03,04,05"),
            (
                Field::LiuXiaoZhongYi,
                "六肖中一",
                "鼠,牛,虎,兔,龙,蛇",
            ),
        ];
        let mut fails = Vec::new();
        for (field, want, content) in cases {
            for kw in s.get(*field) {
                let raw = format!("{kw} {content} 各10");
                let out = convert(&raw, &s);
                let got = out.bets.first().map(|b| b.play.as_str()).unwrap_or("");
                if got != *want {
                    fails.push(format!(
                        "{:?} kw={kw:?} raw={raw:?} got={got:?} reasons={:?}",
                        field, out.reasons
                    ));
                }
            }
        }
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }

    #[test]
    fn custom_keywords_take_effect() {
        let mut s = KeywordSettings::default();
        s.set(Field::ThreeInThree, vec!["甲".to_string()]);
        s.set(Field::Macau, vec!["马交".to_string()]);
        s.set(Field::StakePrefix, vec!["投".to_string()]);
        let out = convert("马交 甲 01,02,03 投10", &s);
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].play, "三中三");
        assert_eq!(out.bets[0].lottery, "澳门");
        assert!((out.bets[0].amount - 10.0).abs() < 1e-6, "{:?}", out.bets);
    }

    #[test]
    fn all_default_region_and_stake_keywords_are_recognized() {
        let s = KeywordSettings::default();
        let mut fails = Vec::new();
        for (field, want) in [
            (Field::HongKong, "香港"),
            (Field::Macau, "澳门"),
            (Field::OldMacau, "老澳门"),
        ] {
            for kw in s.get(field) {
                let raw = format!("{kw} 特码 01 各10");
                let out = convert(&raw, &s);
                let got = out.bets.first().map(|b| b.lottery.as_str()).unwrap_or("");
                if got != want {
                    fails.push(format!(
                        "region {:?} kw={kw:?} raw={raw:?} got={got:?} bets={:?}",
                        field, out.bets
                    ));
                }
            }
        }
        for (field, want) in [
            // 前缀是「每注金额」，30 就是 30；总额词在只有 1 注时也是 30。
            (Field::StakePrefix, 30.0),
            (Field::TotalStake, 30.0),
            (Field::StakeSuffix, 10.0),
        ] {
            for kw in s.get(field) {
                let raw = if field == Field::StakeSuffix {
                    format!("三中三 01,02,03 各10{kw}")
                } else {
                    format!("三中三 01,02,03 {kw}30")
                };
                let out = convert(&raw, &s);
                let got = out.bets.first().map(|b| b.amount).unwrap_or(-1.0);
                // 前缀词是「每注」，30 应原样；总额词 30 应原样（只有 1 注）。
                if (got - want).abs() > 0.001 {
                    fails.push(format!(
                        "stake {:?} kw={kw:?} raw={raw:?} got={got} bets={:?}",
                        field, out.bets
                    ));
                }
            }
        }
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }

    #[test]
    fn per_group_total_stake_expands_each_group() {
        // 三个生肖各 1000：整行 3000，按每个号码摊成 250。
        let out = conv("特码 蛇猪鸡 各包1000");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        let b = &out.bets[0];
        assert_eq!(b.line, "澳 特码 蛇,猪,鸡 各数 250");
        assert_eq!(b.bets, 12.0);
        assert!((b.amount - 3000.0).abs() < 1e-6);
        assert!((out.total_stake - 3000.0).abs() < 1e-6);

        // 组大小不一致（马 5 个号、蛇 4 个号）→ 按每号金额拆成两行。
        let out = conv("特码 马蛇 各包1000");
        assert_eq!(out.bets.len(), 2, "{:?}", out.reasons);
        assert_eq!(out.bets[0].line, "澳 特码 01,13,25,37,49 各数 200");
        assert_eq!(out.bets[1].line, "澳 特码 02,14,26,38 各数 250");
        assert!((out.bets[0].amount - 1000.0).abs() < 1e-6);
        assert!((out.bets[1].amount - 1000.0).abs() < 1e-6);
        assert!((out.total_stake - 2000.0).abs() < 1e-6);

        // 单个属性词只有一个组：每组总额就是整行总额，仍写「共」。
        let out = conv("特码 家禽 各包1000");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].line, "澳 特码 家禽共1000");
        assert!(out.bets[0].attr_total);
        assert!((out.bets[0].amount - 1000.0).abs() < 1e-6);

        // 号码组同样按组各算：1,2,3 各包1000 = 每个号 1000，整行 3000。
        let out = conv("特码 1,2,3 各包1000");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert!((out.bets[0].amount - 3000.0).abs() < 1e-6);
        assert_eq!(out.bets[0].stake, "各数 1000");

        // 其他玩法没有「摊回号码」这一层：每个组各 1000，就是每注 1000。
        let out = conv("平特 蛇,猪,鸡 各包1000");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].line, "澳 平特 蛇,猪,鸡 各组 1000");
        assert_eq!(out.bets[0].bets, 3.0);
        assert!((out.bets[0].amount - 3000.0).abs() < 1e-6);
    }

    #[test]
    fn total_stake_with_zodiac_content_divides_by_expanded_numbers() {
        let out = conv("特码 蛇猪鸡 共1000");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].bets, 12.0);
        assert!((out.bets[0].amount - 1000.0).abs() < 1e-6);
        assert!(
            out.bets[0].stake.contains("83.33"),
            "{:?}",
            out.bets[0]
        );
    }

    fn text_lines(out: &ConvertOutput) -> Vec<&str> {
        out.text.lines().filter(|l| !l.trim().is_empty()).collect()
    }

    /// 全特码段里「生肖 + 数字」按各包处理，段落里没有显式金额时不再算缺金额。
    #[test]
    fn special_bare_zodiac_amount_is_treated_as_per_group() {
        // 单个生肖 + 数字 = 该生肖各包这个数：100 摊成 4 个号各 25，总额 100。
        let out = conv("虎100");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 25"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 100.0, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 后缀词明确表示整组总额（与「各包」一致）。
        let out = conv("虎40元");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 10"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 40.0, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 前缀词是每号金额：虎各40 = 4 个号 × 40 = 160。
        let out = conv("虎各40");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 40"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 160.0, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 同一行两个「生肖 + 数字」自动断成两行。
        let out = conv("虎40龙100");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 10", "澳 特码 龙 各数 25"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 140.0, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn per_group_prefix_and_suffix_split_lines() {
        // 前缀词分行：各20 / 各100 都是每号金额。
        let out = conv("虎各20龙各100");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 20", "澳 特码 龙 各数 100"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 80.0 + 400.0, "{:?}", out.reasons);

        // 后缀词分行：整组总额。
        let out = conv("虎20元龙100元");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 5", "澳 特码 龙 各数 25"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 120.0, "{:?}", out.reasons);

        // 前后缀同时出现：前缀优先（每号金额）。
        let out = conv("虎各20元龙各100元");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 虎 各数 20", "澳 特码 龙 各数 100"],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 480.0, "{:?}", out.reasons);
    }

    #[test]
    fn amount_then_per_group_keyword_and_zodiac() {
        // `100包虎` 与 `虎包100` 等价。
        let a = conv("100包虎");
        let b = conv("虎包100");
        assert_eq!(text_lines(&a), text_lines(&b), "{:?}", a.reasons);
        assert_eq!(
            text_lines(&a),
            vec!["澳 特码 虎 各数 25"],
            "{:?}",
            a.reasons
        );
        assert_eq!(a.total_stake, 100.0, "{:?}", a.reasons);
        assert!(!a.doubtful, "{:?}", a.reasons);
    }

    #[test]
    fn single_combo_paragraph_uses_first_number_separator() {
        // 三中三只有一种玩法：前两个数字之间的点号是号码间隔符，
        // 其余数字间的符号（这里是 `-`）当分块符。
        let out = conv("三中三01.02.03各5-04.05.06各5");
        assert_eq!(
            text_lines(&out),
            vec!["澳 三中三 01,02,03 各组 5", "澳 三中三 04,05,06 各组 5"],
            "{:?}",
            out.reasons
        );

        // 空格同样是号码间隔符：`01 02 03` 不分块。
        let out = conv("三中三 01 02 03 各5");
        assert_eq!(
            text_lines(&out),
            vec!["澳 三中三 01,02,03 各组 5"],
            "{:?}",
            out.reasons
        );

        // 数字间隔符不一致 → 存疑。
        let out = conv("三中三01.02.03各5+04.05.06各5");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("不一致")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn intersection_keyword_expands_to_common_numbers() {
        let out = conv("特码 11.12.45.23v大 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].content, "45");
        assert!((out.bets[0].amount - 10.0).abs() < 1e-6, "{:?}", out.bets);

        // 交集关键词可自定义。
        let mut s = KeywordSettings::default();
        s.set(Field::Intersection, vec!["∩".to_string()]);
        let out = convert("特码 11,12,45,23∩大 各10", &s);
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].content, "45");

        // 交集为空时原样保留，不要静默吞掉。
        let out = conv("特码 01v02 各10");
        assert!(
            out.bets.iter().any(|b| b.content.contains("01")),
            "{:?}",
            out.bets
        );
    }

    #[test]
    fn doubtful_reasons_are_reported() {
        let out = conv("三中三 1,2,3各10 这样");
        assert!(
            out.reasons.iter().any(|r| r.contains("无用词汇「这样」")),
            "{:?}",
            out.reasons
        );

        let out = conv("特码 1,2,3");
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("投注金额相关词")),
            "{:?}",
            out.reasons
        );

        let out = conv("三中三\n龙虎狗");
        assert!(
            out.reasons.iter().any(|r| r.contains("缺少金额")),
            "{:?}",
            out.reasons
        );

        let out = conv("这不是注单");
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("没有转换出任何注单")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn three_drag_symbols_become_dots_and_are_flagged() {
        let settings = KeywordSettings::default();
        let (checked, reasons) =
            replace_excess_drag("龙拖虎拖狗拖鼠 各10\n鼠拖牛拖虎 各10", &settings);
        assert_eq!(checked, "龙.虎.狗.鼠 各10\n鼠拖牛拖虎 各10");
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("三个以上的对乘符号"));

        let out = conv("三中三 龙拖虎拖狗拖鼠 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("三个以上的对乘符号")),
            "{:?}",
            out.reasons
        );

        // 两个「拖」是正常拖注，不改写也不因此存疑。
        let out = conv("三中三 龙拖虎拖狗 各10");
        assert!(
            !out.reasons
                .iter()
                .any(|r| r.contains("三个以上的对乘符号")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn two_drags_with_exactly_three_numbers_are_flagged() {
        let settings = KeywordSettings::default();
        let (checked, reasons) =
            replace_excess_drag("三中三 01拖02拖03 各10\n三中三 01拖02拖03,04 各10", &settings);
        assert_eq!(
            checked,
            "三中三 01.02.03 各10\n三中三 01拖02拖03,04 各10"
        );
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("三个号码存在两个对乘符号"));

        let out = conv("三中三 01拖02拖03 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("三个号码存在两个对乘符号")),
            "{:?}",
            out.reasons
        );

        // 三个号码但超过两个拖（3 个拖）走上一档原因。
        let out = conv("三中三 01拖02拖03拖04 各10");
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("三个以上的对乘符号")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn later_paragraph_stake_applies_to_earlier_number_lines() {
        let raw = "三中三\n09.24.36\n17.22.24\n12.26.49\n三组各8\n复试三中三\n07,10,14,32,36,38各3";
        let rules = vec![("复试".to_string(), "复式".to_string())];
        let out = convert_with_replacements(raw, &KeywordSettings::default(), &rules);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 09,24,36 各组 8",
                "澳 三中三 17,22,24 各组 8",
                "澳 三中三 12,26,49 各组 8",
                "澳 三中三 07,10,14,32,36,38 各组 3",
            ]
        );
        // 玩法头行 + 号码行写出了显式金额 → 三要素齐全
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn period_as_number_separator_in_single_bet() {
        let out = conv("三中三7。32。5=200元");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].line, "澳 三中三 07,32,05 各组 200");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn period_as_number_separator_with_multiple_bets() {
        // 号码用「。」分隔；备注之间用「；」分块。
        let out = conv("特码01。02。03各100；二中二04。05各50");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 特码 01,02,03 各数 100", "澳 二中二 04,05 各组 50"]
        );
        // 特码 + 小码混在一张注单里 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );

        // 号码用「。」分隔，备注之间也用「。」：`100。二` 两侧不是数字，按分块处理。
        let out = conv("特码01。02。03各100。二中二04。05各50");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 特码 01,02,03 各数 100", "澳 二中二 04,05 各组 50"]
        );
        // 特码 + 小码混在一张注单里 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );

        // 号码用「。」分隔，备注之间用逗号：后面紧跟玩法词，按分块处理。
        let out = conv("特码01。02。03各100，二中二04。05各50");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 特码 01,02,03 各数 100", "澳 二中二 04,05 各组 50"]
        );
    }

    #[test]
    fn mixed_period_separators_stay_in_one_bet() {
        // 号码里同时混用「.」和「。」：两边数量相当，都当号码间隔符，不拆注单。
        let out = conv("特码01.02。03各100；二中二04.05。06各50");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 特码 01,02,03 各数 100", "澳 二中二 04,05,06 各组 50"]
        );
    }

    #[test]
    fn period_blocks_when_dot_is_number_separator() {
        // 号码用「.」分隔时，「。」是备注分块符——即使两侧都是数字（`20。6`）。
        let out = conv("8.48.37三中三买20。6.19.8.48.37.9三中三一组5");
        assert_eq!(out.bets.len(), 2);
    }

    #[test]
    fn slash_groups_and_zhi_suffix() {
        let raw = "澳，三中三，42.12.15/.20.27.35/.09.10.30/.各5只，计15\n30.03.35.13.11.复式每组各5只，计50\n二中二，20.27.35/.09.10.30/.30.03.35.13/.复式每组各5只，计60\n合计，125";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 42,12,15 各组 5",
                "澳 三中三 20,27,35 各组 5",
                "澳 三中三 09,10,30 各组 5",
                "澳 三中三 30,03,35,13,11 各组 5",
                "澳 二中二 20,27,35 各组 5",
                "澳 二中二 09,10,30 各组 5",
                "澳 二中二 30,03,35,13 各组 5",
            ]
        );
        // 斜杠拆出的多组按「多组」输出，需要人工确认不是复式。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多组")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn inherited_play_and_later_amount_is_not_doubtful() {
        let out = conv("三星\n9-19-42\n6-31-32各20");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 09,19,42 各组 20",
                "澳 三中三 06,31,32 各组 20",
            ]
        );
        // 玩法在头行，号码行写了显式金额 → 三要素齐全，不存疑
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn period_blocks_and_summary_totals() {
        let raw = "奥三中三42+12+15，20+27+35每组各10，计20。复式二中二，47+26+13+28每组各10，计60。。复三中三30+03+35+13+11每组各5，计50，总130";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 42,12,15 各组 10",
                "澳 三中三 20,27,35 各组 10",
                "澳 二中二 47,26,13,28 各组 10",
                "澳 三中三 30,03,35,13,11 各组 5",
            ]
        );
        // 逗号拆出的多组按「多组」输出，需要人工确认不是复式。
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn special_paragraph_splits_at_each_amount() {
        let out = conv("特码狗各5，虎各3，1 2 3 各10");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 特码 狗 各数 5",
                "澳 特码 虎 各数 3",
                "澳 特码 01,02,03 各数 10",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 只有一个金额时不拆行
        let out = conv("特码 1，2，3，4 各10");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].content, "01,02,03,04");
    }

    #[test]
    fn unknown_symbol_inferred_as_group_separator() {
        // 没约定过的符号：切出的每一段都是有效号码组时，按组分隔符处理。
        for sep in ['※', '★', '●'] {
            let raw = format!("二中二 02-08{sep}04-26 各5");
            let out = conv(&raw);
            let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                lines,
                vec!["澳 二中二 02,08 各组 5", "澳 二中二 04,26 各组 5"],
                "{raw}: {:?}",
                out.reasons
            );
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
        }
        // 只连接单个号码（切出来每组不足 2 个号）时不能当组分隔符。
        let out = conv("三中三 1※2※3 各5");
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
        assert_eq!(out.bets[0].content, "01,02,03");
        // 符号后面的备注没有号码：不能当组分隔符。
        let out = conv("三中三 1,2,3各5※备注");
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
    }

    #[test]
    fn backslash_separates_groups() {
        // 反斜杠隔开的每一对号码各是一注二中二（不是一组四码）。
        let raw = "02-08 \\ 04-26\n02-10 \\ 06-29\n03-13 \\ 06-44\n03-16 \\ 07-12\n03-24 \\ 07-27\n二中二各组55";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 02,08 各组 55",
                "澳 二中二 04,26 各组 55",
                "澳 二中二 02,10 各组 55",
                "澳 二中二 06,29 各组 55",
                "澳 二中二 03,13 各组 55",
                "澳 二中二 06,44 各组 55",
                "澳 二中二 03,16 各组 55",
                "澳 二中二 07,12 各组 55",
                "澳 二中二 03,24 各组 55",
                "澳 二中二 07,27 各组 55",
            ]
        );
        // 被判断成多组 → 存疑确认不是复式。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("复式还是分组")),
            "{:?}",
            out.reasons
        );
        // 全角反斜杠同样处理。
        let out = conv("二中二 02-08＼04-26 各5");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 二中二 02,08 各组 5", "澳 二中二 04,26 各组 5"]
        );
    }

    #[test]
    fn trailing_ellipsis_does_not_break_following_play_lines() {
        // 行末的 `...` / `..` 切出来的空块不能插在两行玩法之间，
        // 否则第二行玩法无法并回前面的号码行。
        let rules = crate::replacements::default_rules();
        for raw in [
            "6.16.17.24.33.46\n三中三复试各1...\n二中二复试各3..\n计65",
            "6.16.17.24.33.46\n三中三复试各1\n二中二复试各3\n计65",
        ] {
            let out = convert_with_replacements(raw, &KeywordSettings::default(), &rules);
            let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                lines,
                vec![
                    "澳 三中三 06,16,17,24,33,46 各组 1",
                    "澳 二中二 06,16,17,24,33,46 各组 3",
                ],
                "{raw}: {:?}",
                out.reasons
            );
        }
    }

    #[test]
    fn reverse_brackets_split_groups() {
        let out = conv("澳门二中二26.42买5米，三中三26.42.37）（26.42.47各2米");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 26,42 各组 5",
                "澳 三中三 26,42,37 各组 2",
                "澳 三中三 26,42,47 各组 2",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多个括号组")),
            "{:?}",
            out.reasons
        );
        // 半角括号同样处理。
        let out = conv("三中三26.42.37)(26.42.47各2米");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 三中三 26,42,37 各组 2", "澳 三中三 26,42,47 各组 2"]
        );
    }

    #[test]
    fn chinese_period_splits_groups_only_between_numbers() {
        // 前后是数字：按组分隔（两笔完整投注）。
        let out = conv("02.09.13二中二各5。01.03.08二中二各5");
        assert_eq!(out.bets.len(), 2, "{:?}", out.bets);
        // 前后不是数字：句号只当号码分隔，不拆组。
        let out = conv("平特 鼠。兔 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
        assert_eq!(out.bets[0].content, "鼠,兔");
    }

    #[test]
    fn ellipsis_splits_groups_only_between_numbers() {
        // 前后是数字：`...` 仍按组分隔。
        let out = conv("02.09.13二中二各5...01.03.08二中二各5");
        assert_eq!(out.bets.len(), 2, "{:?}", out.bets);
        // 前后是文字：`...` 不是组分隔符，点号只当号码分隔。
        for raw in ["平特...鼠,兔各10", "平特…鼠,兔各10"] {
            let out = conv(raw);
            assert_eq!(out.bets.len(), 1, "{raw}: {:?}", out.bets);
            assert_eq!(out.bets[0].content, "鼠,兔");
        }
    }

    #[test]
    fn shi_links_numbers_and_dots_separate_groups() {
        // 「十」把号码（或号码与生肖）连成一注，点号等其它符号是组分隔符。
        let out = conv("二中二.26十6..24十6.各二...14十羊..31十虎..34十狗..31十兔.各二");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 26,06 各组 2",
                "澳 二中二 24,06 各组 2",
                "澳 二中二 14,12,24,36,48 各组 2",
                "澳 二中二 31,05,17,29,41 各组 2",
                "澳 二中二 34,09,21,33,45 各组 2",
                "澳 二中二 31,04,16,28,40 各组 2",
            ]
        );
        assert!(!out.invalid, "{:?}", out.reasons);
        // 1+1+10+10+10+10 = 42 注，每注 2。
        assert_eq!(out.total_stake, 84.0);
        // 没有「十」时，点号仍然只是号码分隔符（`19.24.46`）。
        let out = conv("二中二 19.24.46 各2");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].content, "19,24,46");
    }

    #[test]
    fn yi_between_numbers_splits_groups_and_doubts() {
        // 号码组之间用「一」分隔：按 8 组各出一注，同时提示确认不是复式。
        let raw = "三中三\n03.19.35一05.14.30\n07.09.24一07.10.40一07.15.42一07.30.47一\n07.34.44一08.14.31各组十    8组";
        let out = conv(raw);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("复式还是分组")),
            "{:?}",
            out.reasons
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(lines.len(), 8, "{lines:?}");
        assert_eq!(lines[0], "澳 三中三 03,19,35 各组 10");
        assert_eq!(lines[7], "澳 三中三 08,14,31 各组 10");
        // 「各一 / 一块 / 十一」里的「一」不是分组符。
        let out = conv("三中三 1,2,3 各一");
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
        assert!(!out.reasons.iter().any(|r| r.contains("复式还是分组")));
    }

    #[test]
    fn tail_sequence_before_wei_is_doubtful() {
        // 连写 > 49：不是号码。
        let out = conv("特码 64537尾 各3");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("大于 49")),
            "{:?}",
            out.reasons
        );
        // 非特码玩法：分隔开的单数字 + 尾仍有歧义，交人工确认。
        for raw in [
            "三中三 6 4 5 3 7尾 各3",
            "三中三 6,4,5,3,7尾 各3",
            "三中三 6-4-5-3-7尾 各3",
        ] {
            let out = conv(raw);
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons
                    .iter()
                    .any(|r| r.contains("6尾 4尾 5尾 3尾 7尾")),
                "{raw}: {:?}",
                out.reasons
            );
        }
        // 单尾写法不提示。
        let out = conv("特码 5尾 各3");
        assert!(
            !out.reasons.iter().any(|r| r.contains("不确定是否表示")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn special_separated_single_digits_are_all_tails() {
        // 特码里 `1 3 5尾` 的每个数字都是尾数，不是「号码 1、3 + 尾数 5」。
        for raw in [
            "1 3 5尾各50",
            "澳 1 3 5尾各50",
            "特码 1 3 5尾各50",
            "特码 1,3,5尾 各50",
        ] {
            let out = conv(raw);
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
            let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                got,
                vec!["澳 特码 1尾,3尾,5尾 各数 50"],
                "{raw}: {:?}",
                out.reasons
            );
            assert_eq!(out.bets[0].bets, 15.0, "{raw}");
            assert_eq!(out.total_stake, 750.0, "{raw}");
        }
    }

    #[test]
    fn single_space_separated_combo_groups_split_each_bet() {
        // 8 组号码只用单个空格隔开，每组 3 个号正好是三中三一注。
        let raw = "09-24-36 18-20-36 18-24-42 18-36-40 04-09-24 04-18-35 12-20-42 23-30-36  3中3 一组100";
        let out = conv(raw);
        let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            got,
            vec![
                "澳 三中三 09,24,36 各组 100",
                "澳 三中三 18,20,36 各组 100",
                "澳 三中三 18,24,42 各组 100",
                "澳 三中三 18,36,40 各组 100",
                "澳 三中三 04,09,24 各组 100",
                "澳 三中三 04,18,35 各组 100",
                "澳 三中三 12,20,42 各组 100",
                "澳 三中三 23,30,36 各组 100",
            ]
        );
        assert_eq!(out.total_stake, 800.0);
        // 拆成多组就要人工确认不是复式号码池。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多组")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);

        // 组内用点号分隔同样适用。
        let out = conv("09.24.36 18.20.36 18.24.42 3中3 一组100");
        assert_eq!(out.bets.len(), 3);
        assert_eq!(out.total_stake, 300.0);
        assert!(out.doubtful, "{:?}", out.reasons);

        // 每段只有一个号码（空格是号码分隔符）时仍按号码池处理，不能拆。
        let out = conv("01 02 03 04 05 三中三 一组100");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].bets, 10.0);

        // 每段号码数和玩法档位不一致时也不拆（3 个号的段不能当二中二一注）。
        let out = conv("09-24-36 18-20-36 二中二 一组100");
        assert_eq!(out.bets.len(), 1);
        // 6 个号码去重后 5 个，复式二中二 C(5,2)=10 注。
        assert_eq!(out.bets[0].bets, 10.0);
    }

    #[test]
    fn duplicate_special_and_flat_number_items_settle_repeatedly() {
        let d = crate::draw::RegionDraw {
            draw: vec![1, 2, 3, 4, 5, 6],
            special: Some(7),
        };
        let odds = crate::odds::OddsSet::default();
        // 特码：同一个号码写两遍，明细两注（各 100），中奖也赔两注。
        let out = conv("特码 07,07 各100");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].bets, 2.0);
        let ev = crate::settle::evaluate(&out.bets[0], &d, "拖", &odds);
        assert!(ev.hit);
        assert_eq!(ev.win_stake, 200.0);
        // 平码：01 写两遍，同样是两注都中。
        let out = conv("平码 01,01 各100");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].bets, 2.0);
        let ev = crate::settle::evaluate(&out.bets[0], &d, "拖", &odds);
        assert!(ev.hit);
        assert_eq!(ev.win_stake, 200.0);
        // 两条完全相同的明细行各自结算，不会合并成一条。
        let out = conv("特码 07各100\n特码 07各100");
        assert_eq!(out.bets.len(), 2);
        let win: f64 = out
            .bets
            .iter()
            .map(|b| crate::settle::evaluate(b, &d, "拖", &odds).win_amount)
            .sum();
        assert_eq!(win, 2.0 * 100.0 * odds.value("special_number"));
    }

    #[test]
    fn special_number_list_with_slash_amount_per_line() {
        // 每行「号码列表 / 金额」：斜杠后面是这一行自己的金额，不能被上一行盖住。
        let raw = "1   12  13   25   49   38/5\n3    15   31   22    42/5\n2    32   19    39   43/10";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 特码 01,12,13,25,49,38 各数 5",
                "澳 特码 03,15,31,22,42 各数 5",
                "澳 特码 02,32,19,39,43 各数 10",
            ]
        );
        // 6×5 + 5×5 + 5×10 = 105。
        assert_eq!(out.total_stake, 105.0);
        // 金额只用斜杠写出、没有任何金额相关词 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn attr_plus_size_is_intersection_and_doubtful() {
        // 属性词紧贴大小单双：按交集处理，同时标存疑。
        for (raw, content) in [
            ("特码 红波大 各10", "29,30,34,35,40,45,46"),
            ("特码 蓝波单 各10", "03,09,15,25,31,37,41,47"),
            ("特码 金大 各10", "26,27,34,35,42,43"),
            ("特码 虎大 各10", "29,41"),
            ("特码 1尾大 各10", "31,41"),
            // 中间隔空格也按交集处理。
            ("特码 红波 大 各10", "29,30,34,35,40,45,46"),
        ] {
            let out = conv(raw);
            assert_eq!(out.bets.len(), 1, "{raw}: {:?}", out.reasons);
            assert_eq!(out.bets[0].content, content, "{raw}");
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("取交集")),
                "{raw}: {:?}",
                out.reasons
            );
        }

        // 显式写交集分隔符：同样取交集，但不需要存疑。
        let out = conv("特码 红波v大 各10");
        assert_eq!(out.bets[0].content, "29,30,34,35,40,45,46");
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 标准属性词（红大 / 大单）和逗号分隔的两组不套用这条规则。
        for raw in ["特码 红大 各10", "特码 大单 各10", "特码 红波,大 各10"] {
            let out = conv(raw);
            assert!(
                !out.reasons.iter().any(|r| r.contains("取交集")),
                "{raw}: {:?}",
                out.reasons
            );
        }
    }

    #[test]
    fn multiple_bet_paragraphs_with_missing_region_are_doubtful() {
        // 多段投注：一段明确写香港，另一段完全没写彩种 → 没写的段落归属不确定。
        let out = conv("香\n三中三 1,2,3 各10\n\n三中三 4,5,6 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("没有写彩种")),
            "{:?}",
            out.reasons
        );

        // 另一段明确写了默认地区（澳门），不属于「没写彩种」→ 不存疑。
        let out = conv("香\n三中三 1,2,3 各10\n\n澳\n三中三 4,5,6 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 只有默认地区 / 全都没写 → 不存疑。
        let out = conv("澳\n三中三 1,2,3 各10\n\n三中三 4,5,6 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
        let out = conv("三中三 1,2,3 各10\n\n三中三 4,5,6 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 汇总行不算投注分段：只有一段有号码时不触发。
        let out = conv("香\n三中三 1,2,3 各10\n\n共10");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn declaration_regions_survive_trailing_play_expansion() {
        let rules = vec![("复试".to_string(), "复式".to_string())];
        // 三个声明行只有一个地区关键词（香）→ 按单地区规则整段归香港。
        let out = convert_with_replacements(
            "04.25.32.39.26\n复试三中三各47\n复试二中二各17香",
            &KeywordSettings::default(),
            &rules,
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "港 三中三 04,25,32,39,26 各组 47",
                "港 二中二 04,25,32,39,26 各组 17",
            ]
        );
        // 三中三 C(5,3)=10 ×47=470；二中二 C(5,2)=10 ×17=170。
        assert_eq!(out.total_stake, 640.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);

        // 每个声明行各写一个地区：各自带自己的地区展开。
        let out = convert_with_replacements(
            "04.25.32.39.26\n复试三中三各47香\n复试二中二各17澳",
            &KeywordSettings::default(),
            &rules,
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "港 三中三 04,25,32,39,26 各组 47",
                "澳 二中二 04,25,32,39,26 各组 17",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn single_region_keyword_applies_to_whole_paragraph_wherever_it_sits() {
        // 整段只有一个地区关键词时，不管它写在段首、段中、段尾，整段都归它。
        for raw in [
            "香\n9-5-2 三中三3\n5.24 特碰各10",
            "9-5-2 三中三3\n香\n5.24 特碰各10",
            "9-5-2 三中三3\n5.24 特碰各10\n香",
            "特碰各10\n17.24\n5.24\n香",
        ] {
            let out = conv(raw);
            assert!(!out.bets.is_empty(), "{raw}: {:?}", out.reasons);
            assert!(
                out.bets.iter().all(|b| b.lottery == "香港"),
                "{raw}: {:?}",
                out.bets.iter().map(|b| b.line.as_str()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn region_headers_scope_following_sections() {
        // 纯地区头行各管各的：香只管它后面的三中三，澳只管后面的特碰。
        let raw = "香\n9-5-2  三中三3\n澳\n特碰各10\n17.24\n5.24";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "港 三中三 09,05,02 各组 3",
                "澳 特碰 17,24 各组 10",
                "澳 特碰 05,24 各组 10",
            ]
        );
        assert_eq!(out.total_stake, 23.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn play_line_without_stake_uses_paragraph_per_bet_stake() {
        // 第二行写了 特碰 + 各3：第一行同样是特碰、没写金额，沿用 3，
        // 行末的 25 是号码而不是金额；两行都按门/香各出一注。
        let raw = "特碰10,30,40,5,15,25 \n特碰 35,23,32,37,46,19各3门香";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "港 特碰 10,30,40,05,15,25 各组 3",
                "澳 特碰 10,30,40,05,15,25 各组 3",
                "港 特碰 35,23,32,37,46,19 各组 3",
                "澳 特碰 35,23,32,37,46,19 各组 3",
            ]
        );
        // 特碰 6 码 = C(6,2)=15 注 × 3 = 45，共 4 注单 180。
        assert_eq!(out.total_stake, 180.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn trailing_complete_multi_play_applies_to_bare_number_lines() {
        // 段尾一行同时写了号码 + 两个玩法 + 金额 + 地区：前面只写号码的行
        // 都按这两个玩法各出一注，并用同一金额 / 地区。
        let raw = "3.1.33\n10.13.1\n1.27.49\n16.2.18\n31.1.42\n7.2.11二中二三中三各10澳门";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 03,01,33 各组 10",
                "澳 三中三 03,01,33 各组 10",
                "澳 二中二 10,13,01 各组 10",
                "澳 三中三 10,13,01 各组 10",
                "澳 二中二 01,27,49 各组 10",
                "澳 三中三 01,27,49 各组 10",
                "澳 二中二 16,02,18 各组 10",
                "澳 三中三 16,02,18 各组 10",
                "澳 二中二 31,01,42 各组 10",
                "澳 三中三 31,01,42 各组 10",
                "澳 二中二 07,02,11 各组 10",
                "澳 三中三 07,02,11 各组 10",
            ]
        );
        // 二中是 C(3,2)=3 注、三中三是 1 注，每行共 40，六行 240。
        assert_eq!(out.total_stake, 240.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn multi_region_each_with_own_stake_splits_per_region() {
        // 香港 各10、门（澳门）各5：同一个内容按地区各出一行，金额各用各的。
        let rules = vec![("X".to_string(), "拖".to_string())];
        let out = convert_with_replacements(
            "香港特串45 X龙各10，门各5",
            &KeywordSettings::default(),
            &rules,
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "港 特碰 (45)拖(龙) 各组 10",
                "澳 特碰 (45)拖(龙) 各组 5",
            ]
        );
        // 特碰 45拖龙 = 1×4 = 4 注：港 10×4=40，澳 5×4=20。
        assert_eq!(out.bets[0].amount, 40.0);
        assert_eq!(out.bets[1].amount, 20.0);
        assert_eq!(out.total_stake, 60.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn region_headers_carry_to_following_number_lines() {
        // 两个地区各写一个「地区+玩法」头行，后面各跟号码行：地区要跟着玩法头走。
        let rules = vec![("复试".to_string(), "复式".to_string())];
        let raw = "新复试三中三\n27.23.32.05.06.30各组3\n共60\n\
                   香港复试三中三\n05.06.11.30,31.01各组3\n共60\n总60+60=120";
        let out = convert_with_replacements(raw, &KeywordSettings::default(), &rules);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 27,23,32,05,06,30 各组 3",
                "港 三中三 05,06,11,30,31,01 各组 3",
            ]
        );
        assert_eq!(out.total_stake, 120.0);
        // 号码行混用了「.」和「,」，按「数字间隔不一致」规则存疑；注单本身不变。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("分隔符不一致")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn plain_numbers_after_lianxiao_default_to_special_with_doubt() {
        let raw = "牛虎龙三连肖100。\n26 16 17 各20。\n25 27 15 05 17 06 18 各5块。";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三连肖 牛,虎,龙 各组 100",
                "澳 特码 26,16,17 各数 20",
                "澳 特码 25,27,15,05,17,06,18 各数 5",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 195.0, "{:?}", out.reasons);
        // 两行纯数字各自提示一次「是否继续连肖」。
        assert_eq!(
            out.reasons
                .iter()
                .filter(|r| r.contains("纯数字无法确定是否继续连肖"))
                .count(),
            2,
            "{:?}",
            out.reasons
        );

        // 连肖和生肖写在同一行时，后面的生肖续行同样存在「继续连肖还是默认
        // 特码」的歧义（与「平特」同一规则），按默认特码处理并提示确认。
        let out = conv("三连肖 牛虎龙各10\n蛇兔虎各10");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 三连肖 牛,虎,龙 各组 10", "澳 特码 蛇,兔,虎 各数 10"]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("无法确定本行是继续「三连肖」")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn ambiguous_bare_combo_amount_is_doubtful_for_fushi() {
        // 复式：号码多于玩法一注所需，尾部裸数字分不清每组金额还是总金额。
        for raw in [
            "27.44.47.38.43三中三30",
            "27.44.47.38.43三中三 30",
            "27 44 47 38 43 三中三30",
        ] {
            let out = conv(raw);
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons
                    .iter()
                    .any(|r| r.contains("每组金额还是总金额")),
                "{raw}: {:?}",
                out.reasons
            );
            assert_eq!(
                out.bets[0].line, "澳 三中三 27,44,47,38,43 各组 30",
                "{raw}"
            );
            assert_eq!(out.total_stake, 300.0, "{raw}");
        }
        // 号码刚好一注：总额 = 每组金额，不存疑。
        for raw in ["27.44.47三中三30", "1.2.3三中三10", "1,2二中二10"] {
            let out = conv(raw);
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
        }
        // 写了显式金额标记（各 / 共）时读法明确，不存疑。
        for raw in ["27.44.47.38.43三中三各30", "27.44.47.38.43三中三共30"] {
            let out = conv(raw);
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
        }
    }

    #[test]
    fn ambiguous_san_shorthand_is_doubtful() {
        // `三10`：「三」可能是三中三简写，10 也可能是号码，存疑。
        let out = conv("8-16-28三10\n17-27-15三10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("特码还是三中三")),
            "{:?}",
            out.reasons
        );
        // 识别到明确玩法时不是这个歧义。
        let out = conv("三中三 8-16-28 各10");
        assert!(
            !out.reasons.iter().any(|r| r.contains("特码还是三中三")),
            "{:?}",
            out.reasons
        );
        // 「十三 / 三十」这类中文数字不误报。
        let out = conv("特码 十三10");
        assert!(
            !out.reasons.iter().any(|r| r.contains("特码还是三中三")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn fushi_with_bare_trailing_amount_is_doubtful() {
        // `二中二复试5`：5 是金额而不是号码，但写法有歧义 → 存疑。
        let out = convert_with_replacements(
            "10.11.23.28.42.29三中三复试各5     二中二复试5",
            &KeywordSettings::default(),
            &crate::replacements::default_rules(),
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("已按金额识别")),
            "{:?}",
            out.reasons
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 10,11,23,28,42,29 各组 5",
                "澳 二中二 10,11,23,28,42,29 各组 5",
            ]
        );
    }

    #[test]
    fn bracketed_pick_groups_on_one_line_are_doubtful() {
        // 一行里多个括号组：按多组输出，每组一注；同时提示确认不是复式。
        let out = conv(
            "2中2（12-37）（07-23）（12-23）（29-36）（38-46）（11-37）（23-37）（16-17）（10-13）（37-14）（10-47）各5",
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多个括号组")),
            "{:?}",
            out.reasons
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(lines.len(), 11, "{lines:?}");
        assert_eq!(lines[0], "澳 二中二 12,37 各组 5");
        assert_eq!(lines[10], "澳 二中二 10,47 各组 5");
        // 单个括号只是备注，不算分组。
        let out = conv("2中2对剩   0尾/蛇 每组各30（无坎）\n特碰每组各5");
        assert!(
            !out.reasons.iter().any(|r| r.contains("多个括号组")),
            "{:?}",
            out.reasons
        );
        // 明确写「复式」时意图清楚：仍按复式号码池，不按括号分组。
        let out = conv("复式二中二（12-37）（07-23）各5");
        assert!(
            !out.reasons.iter().any(|r| r.contains("多个括号组")),
            "{:?}",
            out.reasons
        );
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
        assert_eq!(out.bets[0].content, "12,37,07,23");
    }

    #[test]
    fn fu_shi_with_drag_separator_is_doubtful() {
        // 小码写了「复式」又用「X / 拖」：复式一注号码池 vs 对乘分组，交人工确认。
        for raw in ["复式三中三 1x2x3 各5", "复式二中二 1拖2 各5"] {
            let out = convert_with_replacements(
                raw,
                &KeywordSettings::default(),
                &crate::replacements::default_rules(),
            );
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("复式还是对乘")),
                "{raw}: {:?}",
                out.reasons
            );
        }
        // 复式 + 普通号码分隔符（没有拖 / X）不提示。
        let out = conv("复式三中三 1,2,3,4 各5");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn multi_group_lines_under_play_header_are_doubtful() {
        // 玩法头 + 号码分成多行、每行不止一组：无法确定复式还是分组。
        let out = conv(
            "奥三中三\n【09-14-32】【23-24-45】\n【09-16-46】【02-46-47】【20-24-35】\n【32-46-47】【16-23-44】各7",
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("复式还是分组")),
            "{:?}",
            out.reasons
        );
        // 一行一组时按分组处理，不因这条规则存疑。
        let out = conv("三中三\n13-19-47 各3\n02-06-48 各3");
        assert!(!out.doubtful, "{:?}", out.reasons);
        // 明确写「复式」时意图清楚，不提示。
        let out = conv("复式三中三\n【09-14-32】【23-24-45】\n【09-16-46】各7");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn bracketed_groups_share_header_and_amount() {
        let raw = "三中三\n【13-19-47】【02-06-48】【19-22-36】【03-25-46】\n【02-16-39】【02-16-41】【18-37-43】【04-13-18】\n【06-16-24】【10-27-41】【18-36-46】【07-25-46】\n【08-19-42】【04-09-21】【24-31-36】【03-20-25】\n【22-23-43】【06-35-41】\n各3";
        let out = conv(raw);
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 13,19,47 各组 3",
                "澳 三中三 02,06,48 各组 3",
                "澳 三中三 19,22,36 各组 3",
                "澳 三中三 03,25,46 各组 3",
                "澳 三中三 02,16,39 各组 3",
                "澳 三中三 02,16,41 各组 3",
                "澳 三中三 18,37,43 各组 3",
                "澳 三中三 04,13,18 各组 3",
                "澳 三中三 06,16,24 各组 3",
                "澳 三中三 10,27,41 各组 3",
                "澳 三中三 18,36,46 各组 3",
                "澳 三中三 07,25,46 各组 3",
                "澳 三中三 08,19,42 各组 3",
                "澳 三中三 04,09,21 各组 3",
                "澳 三中三 24,31,36 各组 3",
                "澳 三中三 03,20,25 各组 3",
                "澳 三中三 22,23,43 各组 3",
                "澳 三中三 06,35,41 各组 3",
            ]
        );
        // 玩法、号码、金额分在不同行，没有一行三要素齐全 → 存疑
        assert!(out.doubtful);
    }

    #[test]
    fn chinese_numeral_shorthand_is_not_useless() {
        for raw in ["三星19.24.46二10", "三中三19.24.46二10"] {
            let out = conv(raw);
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
            assert_eq!(out.bets.len(), 1);
            assert_eq!(out.bets[0].content, "19,24,46");
            assert_eq!(out.bets[0].stake, "各组 10");
        }
    }

    #[test]
    fn standalone_total_line_is_compared_with_detail_total() {
        // 明细合计与单独总额一致 → 不存疑。
        assert!(!conv("三中三 1,2,3\n共100").doubtful);
        assert!(!conv("三中三 1,2,3\n总计100").doubtful);
        assert!(!conv("三中三 1,2,3\n计100").doubtful);
        assert!(!conv("三中三 1,2,3\n总共100").doubtful);

        // 行末 4 按既有规则是金额（3 码三中三 × 4），明细合计 4；
        // 与总结 100 不一致 → 存疑。
        let out = conv("三中三 1,2,3,4\n共100");
        assert_eq!(out.total_stake, 4.0);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("总结金额")),
            "{:?}",
            out.reasons
        );

        // 没有单独总额行时仍然存疑
        assert!(conv("特码 1,2,3").doubtful);
        // 「各5」不是总额行，三要素仍不满足 → 存疑
        assert!(conv("三中三 1,2,3,4,5\n各5").doubtful);
    }

    #[test]
    fn multi_line_groups_inherit_play_without_doubt() {
        let raw = "3中3复试，5-15-25-35-45，每组各3\n7-17-27-37-47，每组各3\n8-18-28-38-48，每组各3";
        let rules = vec![("复试".to_string(), "复式".to_string())];
        let out = convert_with_replacements(raw, &KeywordSettings::default(), &rules);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.bets.len(), 3);
        assert_eq!(out.bets[0].line, "澳 三中三 05,15,25,35,45 各组 3");

        // 没有配置「复试→复式」时，复试是无用词，仍然存疑
        let out = convert_with_replacements(raw, &KeywordSettings::default(), &[]);
        assert!(out.doubtful);
    }

    #[test]
    fn line_tail_ignore_word_is_stripped_first() {
        let mut settings = KeywordSettings::default();
        settings.set(
            Field::LineTailIgnore,
            vec!["谢谢".to_string(), "老板".to_string()],
        );
        // 行尾无论挂了几个忽略词都先删掉，后面的玩法 / 号码 / 金额照常识别。
        let out = convert_with_replacements("三中三 1,2,3 各10 谢谢老板", &settings, &[]);
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 10.0, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.bets[0].line.contains("谢谢"), "{}", out.bets[0].line);
        // 行中间的同样文字不受影响，只删行尾。
        let out = convert_with_replacements("三中三 1,2,3 各10谢谢 各5", &settings, &[]);
        assert!(out.bets.iter().all(|b| !b.line.ends_with("谢谢")));
    }

    #[test]
    fn exact_combo_picks_with_trailing_amount_is_not_doubtful() {
        assert!(!conv("1.2.3三中三10").doubtful);
        assert!(!conv("1,2二中二10").doubtful);
        assert!(!conv("1,2,3三中二10").doubtful);
        // 号码多于玩法一注所需（4 码组三中三）时，行末裸数字分不清
        // 每组金额还是总金额，交人工复核。
        assert!(conv("1.2,3,4三中三10").doubtful);
        // 特码没有这个豁免
        assert!(conv("1特码10").doubtful);
    }

    #[test]
    fn letter_o_is_treated_as_zero_and_marked_doubtful() {
        // OCR 把 0 认成 O：按 0 参与转换，但整条存疑，提示人工确认。
        let out = conv("三中三 1,2,3各1O");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 10.0, "{:?}", out.reasons);
        assert!(out.doubtful);
        assert!(
            out.reasons.iter().any(|r| r.contains("字母 O")),
            "{:?}",
            out.reasons
        );

        // 小写 o 同样按 0 处理并存疑。
        let out = conv("特码 1O 各20\n特码 1o 各30");
        assert_eq!(out.total_stake, 50.0, "{:?}", out.reasons);
        assert!(out.doubtful);
        assert_eq!(
            out.reasons.iter().filter(|r| r.contains("字母 O")).count(),
            2,
            "{:?}",
            out.reasons
        );

        // 没有 O 的字母不触发「字母 O」规则（未知字母本身按无用词汇存疑）。
        let out = conv("三中三 1,2,3各10 ABC");
        assert!(
            !out.reasons.iter().any(|r| r.contains("字母 O")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn split_tens_like_1_space_0_is_merged_and_doubtful() {
        // 「3 0」可能是被空格拆开的两位数 30：按 30 入单，同时存疑。
        let out = conv("特码 3 0 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
        assert_eq!(out.bets[0].line, "澳 特码 30 各数 10", "{:?}", out.reasons);
        assert!(out.doubtful);
        assert!(
            out.reasons.iter().any(|r| r.contains("被空格拆开的两位数")),
            "{:?}",
            out.reasons
        );

        // 字母 O 版本同样先按 0 再并成 40，并同时命中字母 O 的存疑。
        let out = conv("特码 4 O 各10");
        assert_eq!(out.bets[0].line, "澳 特码 40 各数 10", "{:?}", out.reasons);
        assert!(out.doubtful);
        assert!(
            out.reasons.iter().any(|r| r.contains("被空格拆开的两位数")),
            "{:?}",
            out.reasons
        );

        // 5–9 后面跟 0 不是有效号码（50–90），不按 N0 合并。
        let out = conv("特码 5 0 各10");
        assert!(
            !out.reasons.iter().any(|r| r.contains("被空格拆开的两位数")),
            "{:?}",
            out.reasons
        );

        // 0 后面还接数字（`1 000`）也不是 N0。
        let out = conv("特码 1 000 各10");
        assert!(
            !out.reasons.iter().any(|r| r.contains("被空格拆开的两位数")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn special_segment_requires_stake_word_every_line() {
        // 整段没有任何金额相关词 → 存疑。
        let out = conv("特码 1,2,3");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("整段都没有出现投注金额相关词")),
            "{:?}",
            out.reasons
        );

        // 某一行没写金额相关词 → 存疑。
        let out = conv("特码 1,2,3各10\n4,5,6");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("这一行没有写投注金额相关词")),
            "{:?}",
            out.reasons
        );

        // 每行都写了 → 不存疑。
        assert!(!conv("特码 1,2,3各10\n4,5,6各10").doubtful);
    }

    #[test]
    fn hash_and_ellipsis_split_bets() {
        // `#…………` 是备注分隔写法：前后两笔各自用自己的金额。
        let out = conv(" 三中三3-47-9-49 各10#…………三星3-4-47-48-21-24 各5");
        assert_eq!(
            text_lines(&out),
            vec![
                "澳 三中三 03,47,09,49 各组 10",
                "澳 三中三 03,04,47,48,21,24 各组 5",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("#")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn later_explicit_region_overrides_earlier_multi_region_header() {
        // 段首「港澳」只影响前面的号码行；最后一行明确写了「澳」，
        // 这一行只出澳门，不再被前面的「港澳」补出一份香港。
        let out = conv("港澳，3中3复试，\n5-17-29-41，每组各5\n9-21-33-45，每组各5\n澳，3中3复试，4-14-24-34-44，每组各5");
        let lines = text_lines(&out);
        let last: Vec<&&str> = lines
            .iter()
            .filter(|l| l.contains("04,14,24,34,44"))
            .collect();
        assert_eq!(last.len(), 1, "{:?}", lines);
        assert!(last[0].starts_with("澳 "), "{:?}", lines);

        // 前面没有自己写地区的两行仍然按「港澳」出两份。
        let before = lines
            .iter()
            .filter(|l| l.contains("05,17,29,41"))
            .count();
        assert_eq!(before, 2, "{:?}", lines);
    }

    #[test]
    fn special_missing_stake_uses_last_number_as_amount() {
        // 行末没有金额词：最后一个数字当金额，前面的数字是号码。
        let out = conv("特码 1,2,3 10");
        assert_eq!(text_lines(&out), vec!["澳 特码 01,02,03 各数 10"]);
        assert!(out.doubtful, "{:?}", out.reasons);

        // 段里别处有金额词：没写的行沿用该金额，不再动行末数字。
        let out = conv("特码 1,2,3各10\n4,5,6");
        assert_eq!(
            text_lines(&out),
            vec!["澳 特码 01,02,03 各数 10", "澳 特码 04,05,06 各数 10"]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn pair_marker_x_splits_into_four_bets() {
        // `×` 是乘法分隔符（写在设置里）：每个「号码×号码」按两组拖注识别，
        // 双空格隔开的四组各出一注；已写明成组，不再提示多组存疑。
        let out = conv("香5×38  8×38  36×38  38×49二星各100");
        assert_eq!(
            text_lines(&out),
            vec![
                "港 二中二 (05)拖(38) 各组 100",
                "港 二中二 (08)拖(38) 各组 100",
                "港 二中二 (36)拖(38) 各组 100",
                "港 二中二 (38)拖(49) 各组 100",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn dynamic_separator_decides_grouping() {
        // 分组不依赖某个固定符号：号码间隔符取「前两个数字之间的符号」，
        // 其余符号 / 空白当分块符。点号、乘号、斜杠写法都要拆成多组。
        for raw in [
            "二中二 5.38  8.38 各10",
            "二中二 5*38  8*38 各10",
            "二中二 5/38  8/38 各10",
        ] {
            let out = conv(raw);
            assert_eq!(
                text_lines(&out),
                vec!["澳 二中二 05,38 各组 10", "澳 二中二 08,38 各组 10"],
                "raw={raw} {:?}",
                out.reasons
            );
            assert!(!out.invalid, "raw={raw} {:?}", out.reasons);
            assert!(
                !out.reasons.iter().any(|r| r.contains("无用词汇")),
                "raw={raw} {:?}",
                out.reasons
            );
        }
        // 点号 / 斜杠是普通分隔符：拆成多组后要人工确认不是复式号码池。
        for raw in ["二中二 5.38  8.38 各10", "二中二 5/38  8/38 各10"] {
            let out = conv(raw);
            assert!(out.doubtful, "raw={raw} {:?}", out.reasons);
        }
        // 乘号写明「两两成组」，不需要再确认。
        for raw in ["二中二 5*38  8*38 各10", "二中二 5×38  8×38 各10"] {
            let out = conv(raw);
            assert!(!out.doubtful, "raw={raw} {:?}", out.reasons);
        }
        // 一组号码（逗号分隔）不能被当成多组拆开。
        let out = conv("三中三 1,2,3 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.reasons);
    }

    #[test]
    fn pair_marker_splits_when_paragraph_has_other_plays() {
        // 两行同属一段：第一行有两个玩法（三中三 + 二中二），整段不再是「单一
        // 组合玩法」，但第二行的 `号码×号码` 仍要按该行自己的档位拆成四注。
        let rules = crate::replacements::default_rules();
        let out = convert_with_replacements(
            "港5.8.10.36.38.44.49三星各10二星各50\n香5×38  8×38  36×38  38×49二星各100",
            &KeywordSettings::default(),
            &rules,
        );
        assert_eq!(
            text_lines(&out),
            vec![
                "港 三中三 05,08,10,36,38,44,49 各组 10",
                "港 二中二 05,08,10,36,38,44,49 各组 50",
                "港 二中二 (05)拖(38) 各组 100",
                "港 二中二 (08)拖(38) 各组 100",
                "港 二中二 (36)拖(38) 各组 100",
                "港 二中二 (38)拖(49) 各组 100",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn mixed_number_separators_in_one_line_are_doubtful() {
        // 不论玩法：同一行里 `,` 和 `-` 混用 → 存疑。
        let out = conv("特码 1,2-3 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("分隔符不一致")),
            "{:?}",
            out.reasons
        );
        // 统一用逗号不存疑。
        let out = conv("特码 1,2,3 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn pair_marker_groups_survive_x_to_drag_replacement() {
        // 用户的「替换词」把 `×`（以及 X / x / ✕ …）换成「拖」。`5×38  8×38 各10`
        // 仍然要拆成两注，不能把 5 / 38 / 8 并成一个复式号码池（那样会多出 05,08 一注）。
        let rules = crate::replacements::default_rules();
        for raw in [
            "二中二 5×38  8×38 各10",
            "二中二 5X38  8X38 各10",
            "二中二 5x38  8x38 各10",
        ] {
            let out = convert_with_replacements(raw, &KeywordSettings::default(), &rules);
            assert_eq!(
                text_lines(&out),
                vec![
                    "澳 二中二 (05)拖(38) 各组 10",
                    "澳 二中二 (08)拖(38) 各组 10",
                ],
                "raw={raw}"
            );
            assert!(!out.doubtful, "raw={raw} {:?}", out.reasons);
        }

        // 四个「号码×号码」各成一注。
        let out = convert_with_replacements(
            "香 5×38  8×38  36×38  38×49二星各100",
            &KeywordSettings::default(),
            &rules,
        );
        assert_eq!(
            text_lines(&out),
            vec![
                "港 二中二 (05)拖(38) 各组 100",
                "港 二中二 (08)拖(38) 各组 100",
                "港 二中二 (36)拖(38) 各组 100",
                "港 二中二 (38)拖(49) 各组 100",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn first_gap_separator_includes_space() {
        // 前两个数字之间是空格，后面出现逗号 → 以空格为准，判为不一致。
        let out = conv("特码 1 2,3 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("空格")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn fushi_modifier_before_next_play_keeps_previous_amount() {
        // 「复试」替换成「复式」后只修饰后面的二中二，不能把三中三的 20 吞成号码。
        let rules = vec![("复试".to_string(), "复式".to_string())];
        let settings = KeywordSettings::default();
        let out = convert_with_replacements(
            "48，41，6三中三20，复试二中二各5。奥",
            &settings,
            &rules,
        );
        assert_eq!(
            text_lines(&out),
            vec![
                "澳 三中三 48,41,06 各组 20",
                "澳 二中二 48,41,06 各组 5",
            ]
        );
    }

    #[test]
    fn trailing_stake_line_applies_to_previous_special_lines() {
        // 前面两行没写金额词，末尾单独一行写「各5元」：沿用 5，但每行仍存疑。
        let out = conv("香港36。48。02。26。38。04。\n16。28。40。14。45。47。\n各5元");
        assert_eq!(
            text_lines(&out),
            vec![
                "港 特码 36,48,02,26,38,04 各数 5",
                "港 特码 16,28,40,14,45,47 各数 5",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("沿用")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn special_line_without_own_stake_is_doubtful() {
        // 特码行没写金额：沿用段里的金额，同时存疑。
        let out = conv("特码 1,2,3各10\n4,5,6");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("沿用")),
            "{:?}",
            out.reasons
        );

        // 没写玩法、整段默认特码也一样：整段特码不再豁免金额存疑。
        assert!(conv("1,2,3\n4,5,6").doubtful);

        // 段里有单独的总额行，也不能替特码行省掉「本行写金额」。
        assert!(conv("特码 1,2,3\n4,5,6\n共100").doubtful);

        // 只有一串数字、行末数字被当成金额：没有明确写金额 → 存疑。
        let out = conv("10  46  21  14  32  23  ");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("最后一个数字")),
            "{:?}",
            out.reasons
        );

        // 每行自己写了金额 → 不存疑。
        assert!(!conv("特码 1,2,3各10\n4,5,6各10").doubtful);

        // 斜杠对子里没有金额相关词，按新规则也要存疑。
        assert!(conv("特码 10/20").doubtful);

        // 非特码玩法沿用段落金额的写法不受影响。
        assert!(!conv("三中三 1,2,3各10\n4,5,6").doubtful);
    }

    #[test]
    fn useless_words_make_doubtful() {
        assert!(conv("三中三 1,2,3各10 这样").doubtful);
        assert!(conv("特码 1,2,3各10 325号").doubtful);
        assert!(conv("三中三 1,2,3各10 复试").doubtful);
        // 英文字母、emoji、特殊符号没有配置成关键词 / 替换词时同样存疑：
        // 它们会被悄悄丢掉，可能改变号码 / 金额的含义（用户 2026-12-03 定）。
        assert!(conv("三中三 1,2,3各10 ABC").doubtful);
        assert!(conv("三中三 1,2,3各10 ⭐").doubtful);
        // `#` / `＃` 是程序内置的备注分隔符（`50#`），不算未知符号。
        assert!(!conv("三中三 1,2,3各10 #").doubtful);
        // 未配置的英文字母算无用词。
        assert!(
            conv("三中三 1,2,3各10 ABC")
                .reasons
                .iter()
                .any(|r| r.contains("无用词汇") && r.contains("ABC")),
            "{:?}",
            conv("三中三 1,2,3各10 ABC").reasons
        );

        // `三⭐` 是「三星」的 OCR / 手写误识：⭐ 不是关键词也不是替换词，
        // 必须存疑，不能按默认特码算成「33,34,38 各数 2」。
        let rules = vec![("×".to_string(), "拖".to_string())];
        let out = convert_with_replacements(
            "门  三⭐33×34×38 =   6",
            &KeywordSettings::default(),
            &rules,
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("⭐")),
            "{:?}",
            out.reasons
        );
        // 关键词设置里配置过的词不算无用词
        assert!(conv("三中三 1,2,3各10 备注").doubtful);
        let mut s = KeywordSettings::default();
        s.set(Field::Intersection, vec!["v".to_string(), "备注".to_string()]);
        assert!(!convert("三中三 1,2,3各10 备注", &s).doubtful);

        // 替换词里出现过的词（原词或目标词）也不算无用词
        let rules = vec![
            ("备注".to_string(), "说明".to_string()),
            ("复试".to_string(), "复式".to_string()),
        ];
        let out = convert_with_replacements(
            "三中三 1,2,3各10 说明",
            &KeywordSettings::default(),
            &rules,
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        let out = convert_with_replacements(
            "三中三 1,2,3各10 备注",
            &KeywordSettings::default(),
            &rules,
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        // 「复式」「三组」是认识的写法，不算无用词
        assert!(!conv("三中三 1,2,3各10 复式").doubtful);
        assert!(!conv("三中三 1,2,3各10 三组").doubtful);
        // 玩法之间的「和」不是无用词（多组存疑另计）
        assert!(
            !conv("20.04.01，37.36.16，三中三和三中二各10")
                .reasons
                .iter()
                .any(|r| r.contains("无用词汇"))
        );
    }

    #[test]
    fn play_without_explicit_stake_is_doubtful() {
        // 行末裸数字只是猜测，不算写了金额
        assert!(conv("特码 1,2,3").doubtful);
        assert!(conv("三中三 1,2,3").doubtful);
        assert!(!conv("特码 1,2,3各10").doubtful);
        // 玩法头行没有号码不判；下一行继承特码并写了金额 → 不存疑
        assert!(!conv("特码\n1,2,3各10").doubtful);
    }

    #[test]
    fn auto_insert_drag_for_zodiac_combos() {
        let out = conv("三中三 龙虎狗 各100");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(
            out.bets[0].line,
            "澳 三中三 (龙)拖(虎)拖(狗) 各组 100"
        );
        assert_eq!(out.bets[0].content, "(龙)拖(虎)拖(狗)");
        // 4 × 4 × 4 = 64 注 × 100
        assert_eq!(out.total_stake, 6400.0);

        let out = conv("特碰 马猴 各50");
        assert_eq!(out.bets[0].line, "澳 特碰 (马)拖(猴) 各组 50");
        assert_eq!(out.total_stake, 1000.0); // 5 × 4 × 50

        let out = conv("二全中 马猴 各50");
        assert!(out.bets[0].line.contains("拖"));
        assert_eq!(out.total_stake, 1000.0);
    }

    #[test]
    fn auto_drag_applies_to_each_combo_play_in_one_line() {
        // 一行写了两个组合玩法（二星 = 二中二 + 特碰），两个尾数各自对乘，各出一条拖注。
        let out = conv("门0尾t5尾二星各2特碰各2");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 (0尾)拖(5尾) 各组 2",
                "澳 特碰 (0尾)拖(5尾) 各组 2",
            ]
        );

        // 写了「复式」时，特碰 / 二中二不自动插拖（这里不写乘法分隔符，
        // 避免把显式分隔符和复式混在一起）。
        let out = conv("门0尾5尾复式二星各2特碰各2");
        assert!(out.bets.iter().all(|b| !b.line.contains("拖")));
    }

    #[test]
    fn trailing_dot_before_play_does_not_split_numbers() {
        // 号码后面跟一个点号再接玩法/金额：点号不是分块符。
        let out = conv("21.22.23.三中三1\n5.25.35.三中三1\n31.1.41.三中三1\n12.32.42.三中三1");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 21,22,23 各组 1",
                "澳 三中三 05,25,35 各组 1",
                "澳 三中三 31,01,41 各组 1",
                "澳 三中三 12,32,42 各组 1",
            ]
        );
    }

    #[test]
    fn trailing_play_line_adds_bet_to_previous_content() {
        // 第二行只有「玩法 + 金额」，是对上一行生肖 / 尾数的追加投注。
        let out = conv("2中2对剩   0尾/蛇 每组各30（无坎） \n特碰每组各5");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 二中二 (0尾)拖(蛇) 各组 30", "澳 特碰 (0尾)拖(蛇) 各组 5"]
        );
    }

    #[test]
    fn validates_play_content_relationships() {
        // 组合玩法数量不足 → 失败（但明细仍有数据）
        let out = conv("二中二 1各10");
        assert!(!out.bets.is_empty());
        assert!(out.invalid, "{:?}", out.reasons);
        assert!(out.reasons.iter().any(|r| r.contains("至少要 2 个号码")));
        assert!(conv("三中三 1,2各10").invalid);
        assert!(!conv("二中二 1,2各10").invalid);
        assert!(!conv("三中三 1,2,3各10").invalid);
        // 组合玩法允许「至少一个生肖」，也允许生肖与数字一起写
        assert!(!conv("二中二 龙 各10").invalid);
        assert!(!conv("三中三 龙 各10").invalid);
        assert!(!conv("三中三 龙 1,2各10").invalid);
        // 拖注按分组数校验；单个尾数覆盖 5 个号码，够二 / 三中三
        assert!(!conv("二中二 0尾5尾 各10").invalid);
        assert!(!conv("二中二 0尾 各10").invalid);
        assert!(!conv("三中三 0尾 各10").invalid);

        // 平特：生肖 / 尾数可以；纯数字至少 4 个；生肖与数字不能混写
        assert!(!conv("平特 龙 各10").invalid);
        assert!(!conv("平特 0尾 各10").invalid);
        assert!(conv("平特 1,2,3各10").invalid);
        assert!(!conv("平特 1,2,3,4各10").invalid);
        assert!(!conv("平特 1,2,3,4,5各10").invalid);
        // 数字玩法只能 4 码组 / 5 码组，多了也失败
        assert!(conv("平特 1,2,3,4,5,6各10").invalid);
        assert!(conv(
            "平特 3.4.6.9.14.16.17.22.26.27.28.31.32.33.36.37.38.39.42.44.47.48.49各10"
        )
        .invalid);
        assert!(conv("平特 龙 1,2,3,4各10").invalid);

        // 连肖 / 连尾按档位
        assert!(conv("三连肖 鼠牛 各10").invalid);
        assert!(!conv("三连肖 鼠牛虎 各10").invalid);
        assert!(!conv("三连肖 1,2,3各10").invalid);
        assert!(conv("三连尾 1尾2尾 各10").invalid);
        assert!(!conv("三连尾 1尾2尾3尾 各10").invalid);

        // 平码只能是数字
        assert!(!conv("平码 1,2,3各10").invalid);
        assert!(conv("平码 龙 各10").invalid);
    }

    #[test]
    fn each_line_keeps_its_own_stake() {
        // 第一行是紧贴的裸金额，第二行是「各」金额；互不影响。
        let out = conv("06.21.33三中三10
06.21.33二中二各5");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 06,21,33 各组 10",
                "澳 二中二 06,21,33 各组 5",
            ]
        );
    }

    #[test]
    fn trailing_summary_after_per_bet_is_ignored() {
        let out = conv("新澳三中三，2.9.15.26.31.32各3。=30");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 三中三 02,09,15,26,31,32 各组 3"]
        );
        // 6 个号选 3 = 20 注 × 3
        assert_eq!(out.total_stake, 60.0);
    }

    #[test]
    fn standalone_total_does_not_override_per_number_stake() {
        // 六行号码每组 4 个号，后面「各40」= 每个号 40；末尾「计960」是整段
        // 总额（24 个号 × 40），不能反把每行摊成 960/4 = 240。
        let out = conv("1-2-3-4\n10-11-12-13\n19-20-21-22\n28-29-30-31\n37-38-39-40\n46-47-48-49\n各40\n计960");
        let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            got,
            vec![
                "澳 特码 01,02,03,04 各数 40",
                "澳 特码 10,11,12,13 各数 40",
                "澳 特码 19,20,21,22 各数 40",
                "澳 特码 28,29,30,31 各数 40",
                "澳 特码 37,38,39,40 各数 40",
                "澳 特码 46,47,48,49 各数 40",
            ]
        );
        assert_eq!(out.total_stake, 960.0);
    }

    #[test]
    fn multi_play_line_keeps_its_own_trailing_amount() {
        // 号码写在最前，两个玩法各自紧跟自己的金额：特串 2 / 二中二 5。
        let out = conv("37-36特串2    二中二5");
        let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            got,
            vec!["澳 特碰 37,36 各组 2", "澳 二中二 37,36 各组 5"]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 7.0);
    }

    /// 多行裸表达式 + 末尾多个玩法/金额声明：每个表达式都要按每个玩法各出一注。
    #[test]
    fn trailing_multi_play_block_applies_to_every_expression_line() {
        let expr_lines = "23. 15. 26. 24. 42\n20. 44. 24. 36. 13\n";
        let expressions = ["23,15,26,24,42", "20,44,24,36,13"];
        let cases: &[(&str, &[(&str, &str)])] = &[
            // 一个金额管本行所有玩法。
            ("复试二中二三中三各1", &[("二中二", "1"), ("三中三", "1")]),
            // 每个玩法各写各的金额。
            ("二中二各2三中三各1", &[("二中二", "2"), ("三中三", "1")]),
            (
                "二中二特碰三中三各1",
                &[("二中二", "1"), ("特碰", "1"), ("三中三", "1")],
            ),
            (
                "二中二各1特碰各2三中三各3",
                &[("二中二", "1"), ("特碰", "2"), ("三中三", "3")],
            ),
            // 玩法分多行写；只写一次金额时由所有玩法共用。
            (
                "二中二\n特碰\n三中三各1",
                &[("二中二", "1"), ("特碰", "1"), ("三中三", "1")],
            ),
            ("二中二\n三中三各1", &[("二中二", "1"), ("三中三", "1")]),
            ("二中二各2\n三中三各2", &[("二中二", "2"), ("三中三", "2")]),
            (
                "二中二各1\n特碰各2\n三中三各3",
                &[("二中二", "1"), ("特碰", "2"), ("三中三", "3")],
            ),
        ];
        for (decl, plays) in cases {
            let raw = format!("{expr_lines}{decl}");
            let out = convert_with_replacements(
                &raw,
                &KeywordSettings::default(),
                &crate::replacements::default_rules(),
            );
            let mut expected: Vec<String> = Vec::new();
            for expr in expressions {
                for (play, amount) in *plays {
                    expected.push(format!("澳 {play} {expr} 各组 {amount}"));
                }
            }
            let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(got, expected, "decl={decl:?} reasons={:?}", out.reasons);
            assert!(!out.doubtful, "decl={decl:?} reasons={:?}", out.reasons);
        }
    }

    #[test]
    fn play_without_amount_takes_following_play_amount() {
        let expected = vec![
            "澳 三中三 20,44,24,36 各组 2",
            "澳 二中二 20,44,24,36 各组 2",
            "澳 特碰 20,44,24,36 各组 5",
        ];
        // 同一行：三中三后面空着，取后面二中二的「各2」。
        let out = conv("20.44.24.36.\n三中三，二中二各2\n特碰各5");
        let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(got, expected.clone(), "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 玩法分多行写时也能向后取金额。
        let out = conv("20.44.24.36\n三中三\n二中二各2\n特碰各5");
        let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(got, expected, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn group_suffix_number_before_play_is_a_pick() {
        // 「N组」紧贴玩法词，但 N 在号码串里 → N 是号码，只把「组」当分隔符。
        for raw in [
            "20.44.24.36.10组三中三各2",
            "20。44。24。36。10组三中三各2",
            "20 44 24 36 10组三中三各2",
        ] {
            let out = conv(raw);
            let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                got,
                vec!["澳 三中三 20,44,24,36,10 各组 2"],
                "{raw} reasons={:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{raw} reasons={:?}", out.reasons);
        }

        // 跟在文字后面的「这样4组」仍是数量说明，不能把 4 当号码。
        let out = conv("20.04.01，37.36.16，41.33.30，40.34.21，这样4组三中三各10");
        let got: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(got.len(), 4, "reasons={:?}", out.reasons);
        assert_eq!(got[0], "澳 三中三 20,04,01 各组 10");
    }

    /// 没写金额的单注 → 失败（不是存疑）。
    #[test]
    fn bet_without_amount_is_invalid() {
        // 号码在前、玩法在后，行末没有可猜的金额 → 单注金额为空。
        let out = conv("1,2,3三中三");
        assert!(out.invalid, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("没有填写金额")),
            "{:?}",
            out.reasons
        );

        let out = conv("三中三 1,2,3各10");
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    /// `猪拖虎拖鼠各1` 这类没写玩法的拖注 → 存疑，提示确认二中二 / 三中三。
    #[test]
    fn bare_zodiac_drag_without_play_is_doubtful() {
        for raw in ["猪x虎X鼠各1", "猪x虎各1", "0尾x1尾x2尾各1", "猪拖虎拖鼠各1"] {
            let out = convert_with_replacements(
                raw,
                &KeywordSettings::default(),
                &crate::replacements::default_rules(),
            );
            assert!(out.doubtful, "{raw} reasons={:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("没写玩法")
                    && r.contains("二中二")
                    && r.contains("三中三")),
                "{raw} reasons={:?}",
                out.reasons
            );
            assert!(!out.invalid, "{raw} reasons={:?}", out.reasons);
        }

        // 写了玩法就不该再报「没写玩法」。
        let out = convert_with_replacements(
            "三中三 猪拖虎拖鼠各1",
            &KeywordSettings::default(),
            &crate::replacements::default_rules(),
        );
        assert!(
            !out.reasons.iter().any(|r| r.contains("没写玩法")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn mixed_play_families_are_doubtful() {
        // 小码内部（三中三 / 三中二 / 特碰 / 二中二）混写不算混玩法。
        let out = conv("三中三 1,2,3各10\n二中二 4,5各10\n特碰 6,7各10\n三中二 8,9,10各10");
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 小码 + 特码。
        let out = conv("三中三 1,2,3各10\n特码 7 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("小码") && r.contains("特码")),
            "{:?}",
            out.reasons
        );

        // 特码 + 连肖。
        let out = conv("特码 7 各10\n二连肖 鼠,牛 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("特码") && r.contains("连肖")),
            "{:?}",
            out.reasons
        );

        // 平特 + 平码。
        let out = conv("平特 鼠 各10\n平码 1,2,3 各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("平特") && r.contains("平码")),
            "{:?}",
            out.reasons
        );

        // 同一类里的不同档位不算混玩法。
        let out = conv("二连肖 鼠,牛 各10\n三连肖 鼠,牛,虎 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn earlier_line_with_own_amount_defaults_to_special_number() {
        // 前面的号码行自己写了金额、但没写玩法：即使后面（同段或空行后）写了三中三，
        // 也不向后继承，按默认特码处理；整张注单混用特码 + 小码 → 存疑。
        for raw in [
            "6 12 27 29 37 39 41 44 各10\n6 12 27 29 37 39 41 44三中三 各3",
            "6 12 27 29 37 39 41 44 各10\n6 12 27 29 37 39 41 44 三中三 各3",
            "6 12 27 29 37 39 41 44 各10\n\n6 12 27 29 37 39 41 44三中三 各3",
        ] {
            let out = conv(raw);
            let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
            assert_eq!(
                lines,
                vec![
                    "澳 特码 06,12,27,29,37,39,41,44 各数 10",
                    "澳 三中三 06,12,27,29,37,39,41,44 各组 3",
                ],
                "raw={raw:?} reasons={:?}",
                out.reasons
            );
            assert!(out.doubtful, "raw={raw:?} reasons={:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("多种玩法")),
                "raw={raw:?} reasons={:?}",
                out.reasons
            );
        }
    }

    #[test]
    fn lian_plays_convert_numbers_to_tails_and_zodiacs() {
        let lines = |out: &ConvertOutput| -> Vec<String> {
            out.bets.iter().map(|b| b.line.clone()).collect()
        };

        // 连尾：数字自动补「尾」，13 取尾数 3。
        let out = conv("二连尾 1,2各10");
        assert_eq!(lines(&out), vec!["澳 二连尾 1尾,2尾 各组 10"]);
        let out = conv("三连尾 01,02,13各10");
        assert_eq!(lines(&out), vec!["澳 三连尾 1尾,2尾,3尾 各组 10"]);

        // 连肖：数字自动映射成生肖。
        let out = conv("二连肖 01,02各10");
        assert_eq!(lines(&out), vec!["澳 二连肖 马,蛇 各组 10"]);
        let out = conv("三连肖 01,02,03各10");
        assert_eq!(lines(&out), vec!["澳 三连肖 马,蛇,龙 各组 10"]);

        // 已经写的是尾数 / 生肖时保持原样。
        let out = conv("二连尾 0尾,1尾各10");
        assert_eq!(lines(&out), vec!["澳 二连尾 0尾,1尾 各组 10"]);
        let out = conv("二连肖 马,蛇各10");
        assert_eq!(lines(&out), vec!["澳 二连肖 马,蛇 各组 10"]);
    }

    #[test]
    fn line_amounts_sum_to_total_stake() {
        for raw in [
            "三中三 1,2,3,4各10",
            "二中二 0尾5尾 各10",
            "特码 龙 各100",
            "四连肖 鼠牛虎兔 各5",
        ] {
            let out = conv(raw);
            let sum: f64 = out.bets.iter().map(|b| b.amount).sum();
            assert!(
                (sum - out.total_stake).abs() < 0.001,
                "{raw}: line sum {sum} vs total {}",
                out.total_stake
            );
        }
    }

    #[test]
    fn insert_drag_wraps_zodiac_and_tail_groups() {
        let s = KeywordSettings::default();
        assert_eq!(
            insert_drag_text("鼠牛虎", &s).as_deref(),
            Some("「鼠」拖「牛」拖「虎」")
        );
        assert_eq!(
            insert_drag_text("虎x牛x鸡", &s).as_deref(),
            Some("「虎」拖「牛」拖「鸡」")
        );
        assert_eq!(
            insert_drag_text("0尾1尾", &s).as_deref(),
            Some("「0尾」拖「1尾」")
        );
        // 分组之外原样保留；重复插入不会套成「「鼠」」。
        assert_eq!(
            insert_drag_text("三中三，龙虎狗", &s).as_deref(),
            Some("三中三，「龙」拖「虎」拖「狗」")
        );
        assert_eq!(
            insert_drag_text("「鼠」拖「牛」", &s).as_deref(),
            Some("「鼠」拖「牛」")
        );
        // 一行不足两组时原样保留，换行不变。
        assert_eq!(
            insert_drag_text("五连肖\n鸡猪蛇鼠猴", &s).as_deref(),
            Some("五连肖\n「鸡」拖「猪」拖「蛇」拖「鼠」拖「猴」")
        );
        assert!(insert_drag_text("特码", &s).is_none());
    }

    #[test]
    fn lian_xiao_adjacent_stake_and_dot_split() {
        let out = conv("狗特码各10元.猪，鸡，羊，狗四冲10共50");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec!["澳 特码 狗 各数 10", "澳 四连肖 猪,鸡,羊,狗 各组 10"]
        );
        // 特码 + 连肖混在一张注单里 → 存疑；但内容本身是合法的。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn lian_xiao_maps_numbers_to_zodiacs() {
        // 混写生肖 + 数字：数字自动换成生肖（01 马、02 蛇），不是报错。
        let out = conv("三连肖 鼠牛 1,2各10");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(lines, vec!["澳 三连肖 鼠,牛,马,蛇 各组 10"]);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn lian_xiao_lines_with_bare_trailing_amounts() {
        // 每行「生肖 + 裸数字」：数字是该行金额，不吞进号码，也不被段落金额盖掉。
        let out = conv("门\n五连肖\n鸡猪蛇鼠猴10\n鸡猪蛇鼠马10\n特码\n鸡各100");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 五连肖 鸡,猪,蛇,鼠,猴 各组 10",
                "澳 五连肖 鸡,猪,蛇,鼠,马 各组 10",
                "澳 特码 鸡 各数 100",
            ]
        );
    }

    #[test]
    fn flat_special_single_zodiac_bare_amount() {
        // 一个生肖 + 裸数字：视为该生肖的金额，不存疑。
        let out = conv("平特蛇200");
        assert_eq!(out.bets[0].line, "澳 平特 蛇 各组 200");
        assert!(!out.doubtful, "{:?}", out.reasons);
        // 一个尾数也一样。
        assert!(!conv("平特0尾200").doubtful);
        // 超过一个生肖 / 尾数：分不清是不是金额，仍按没有写金额存疑。
        let out = conv("平特蛇虎200");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("玩法「平特」后面没有写金额")),
            "{:?}",
            out.reasons
        );
        assert!(conv("平特0尾1尾200").doubtful);
    }

    #[test]
    fn chinese_numeral_bare_amount() {
        // 「五十」没有「各」标记，也按金额 50 识别；但中文数字一律存疑，
        // 提示改用阿拉伯数字（用户 2026-12-02 定）。
        let out = conv("三中三06.26.44五十，奥们");
        assert_eq!(out.bets[0].line, "澳 三中三 06,26,44 各组 50");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("中文数字")),
            "{:?}",
            out.reasons
        );
        let out = conv("三中三06.26.44五十");
        assert_eq!(out.bets[0].line, "澳 三中三 06,26,44 各组 50");
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn flat_special_with_many_numbers_is_invalid() {
        // 平特数字玩法只有 4 码组 / 5 码组两档；23 个号码必须判失败。
        let raw = "平特狗150，\n3.4.6.9.14.16.17.22.26.27.28.31.32.33.36.37.38.39.42.44.47.48.49各10，\n计:150+230=380";
        let out = conv(raw);
        assert_eq!(
            out.bets[0].line,
            "澳 平特 狗 各组 150",
            "{:?}",
            out.bets.iter().map(|b| &b.line).collect::<Vec<_>>()
        );
        assert!(out.invalid, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("只能刚好 4 个或 5 个号码")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn bare_te_after_other_play_is_special_number() {
        // 「特」既出现在「特碰」里，也单独出现：独立的那个要识别成特码。
        let out = conv("21-22-20-33-49三中各5
12.36.27.39.32.20三中各5特碰各5特各10");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 21,22,20,33,49 各组 5",
                "澳 三中三 12,36,27,39,32,20 各组 5",
                "澳 特碰 12,36,27,39,32,20 各组 5",
                "澳 特码 12,36,27,39,32,20 各数 10",
            ]
        );
        // 小码 + 特码混在一张注单里 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn bare_te_without_stake_prefix_keeps_number_as_pick() {
        // 「特10」：10 没有「各」标记，是号码；金额沿用前面的 5。
        let out = conv("21-22-20-33-49三中各5
12.36.27.39.32.20三中各5特碰各5特10");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 21,22,20,33,49 各组 5",
                "澳 三中三 12,36,27,39,32,20,10 各组 5",
                "澳 特碰 12,36,27,39,32,20,10 各组 5",
                "澳 特码 12,36,27,39,32,20,10 各数 5",
            ]
        );
        // 小码 + 特码混在一张注单里 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn auto_drag_inherits_play_from_later_play_line() {
        // 内容和玩法分三行写：尾数、生肖在前，玩法 + 金额在后。
        let out = conv("5尾✘2尾✘9尾\n鼠✘牛✘鸡\n三中三各1");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 (5尾)拖(2尾)拖(9尾) 各组 1",
                "澳 三中三 (鼠)拖(牛)拖(鸡) 各组 1",
            ]
        );

        // 玩法行写了「复式」→ 不插拖。
        let out = conv("5尾✘2尾✘9尾\n鼠✘牛✘鸡\n三中三复式各1");
        assert!(out.bets.iter().all(|b| !b.line.contains("拖")));
    }

    #[test]
    fn auto_drag_two_group_three_in_three_keeps_fushi() {
        let out = conv("三中三 1尾 2尾 各100");
        assert!(!out.bets[0].line.contains("拖"));
        // 1尾 + 2尾 共 10 个号选 3 = 120 注
        assert_eq!(out.total_stake, 12000.0);
    }

    #[test]
    fn auto_drag_respects_fushi() {
        let out = conv("特碰 马猴 复式 各50");
        assert!(!out.bets[0].line.contains("拖"));
        assert_eq!(out.total_stake, 1800.0); // 马+猴 9 个号选 2 = 36 注

        let out = conv("特碰 复式\n马猴 各50");
        assert!(!out.bets[0].line.contains("拖"));
        assert_eq!(out.total_stake, 1800.0);
    }

    #[test]
    fn auto_drag_inherits_combo_type() {
        let out = conv("三中三 龙虎狗\n牛猪蛇 各100");
        assert_eq!(out.bets.len(), 2);
        assert!(out.bets[0].line.contains("拖"));
        assert!(out.bets[1].line.contains("拖"));
        // 第二行写了金额，同段第一行也共享 100：64 注 × 100 × 2 行
        assert_eq!(out.total_stake, 12800.0);
    }

    #[test]
    fn auto_drag_does_not_touch_other_plays_or_numbers() {
        let out = conv("特码 龙虎狗 各10");
        assert!(!out.bets[0].line.contains("拖"));
        assert_eq!(out.total_stake, 120.0);

        let out = conv("二中二 1,2,3,4各10");
        assert!(!out.bets[0].line.contains("拖"));
        assert_eq!(out.total_stake, 60.0);
    }

    #[test]
    fn total_stake_counts_expanded_bets() {
        assert_eq!(conv("特码 1,2,3各1000").total_stake, 3000.0);
        assert_eq!(conv("二中二 1,2,3,4 共600").total_stake, 600.0);
        assert_eq!(conv("二中二 1,2,3,4各10").total_stake, 60.0);
        assert_eq!(conv("三中三 06,19,08,48,37,09 各5").total_stake, 100.0);
        assert_eq!(
            conv("8.48.37三中三买20。6.19.8.48.37.9三中三一组5").total_stake,
            120.0
        );
        assert_eq!(
            conv("20.04.01，37.36.16，41.33.30，40.34.21，这样4组三中三和三中二各10")
                .total_stake,
            80.0
        );
        assert_eq!(conv("特码 家禽共1000").total_stake, 1000.0);
        assert_eq!(conv("特码 大 各10").total_stake, 250.0);
        assert_eq!(conv("特码 龙 各10").total_stake, 40.0);
        assert_eq!(conv("特码 马 各10").total_stake, 50.0);
        assert_eq!(conv("特码 10 各100两边").total_stake, 200.0);
        assert_eq!(conv("二连肖 鼠牛虎 各10").total_stake, 30.0);
        assert_eq!(conv("五不中 1,2,3,4,5,6 各10").total_stake, 60.0);
        // 没有显式标记时，行末裸数字会被猜成金额。
        assert_eq!(conv("特码 10 20").total_stake, 20.0);
    }

    #[test]
    fn each_group_keeps_its_own_stake() {
        let out = conv("8.48.37三中三买20。6.19.8.48.37.9三中三一组5");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 08,48,37 各组 20",
                "澳 三中三 06,19,08,48,37,09 各组 5",
            ]
        );
    }

    #[test]
    fn chinese_stakes_are_assigned_per_play() {
        let out = conv("06.16.22.44.32.35三中三，每组五块。二中二，每组十块。");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 06,16,22,44,32,35 各组 5",
                "澳 二中二 06,16,22,44,32,35 各组 10",
            ]
        );
    }

    #[test]
    fn numbers_over_49_are_discarded_from_content() {
        let b = one("325号.02.13.48.14.29.34.37二中二各10");
        assert_eq!(b.content, "02,13,48,14,29,34,37");
        assert_eq!(b.line, "澳 二中二 02,13,48,14,29,34,37 各组 10");
    }

    #[test]
    fn ellipsis_groups_and_repeated_stakes() {
        let out = conv(
            "02.09.13.23.25.38.44.45二中二各15...01.03.08.10.24.26.37.46二各15....01.03.22.39.09.25.08.23二中二各15",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 02,09,13,23,25,38,44,45 各组 15",
                "澳 二中二 01,03,08,10,24,26,37,46 各组 15",
                "澳 二中二 01,03,22,39,09,25,08,23 各组 15",
            ]
        );
    }

    #[test]
    fn each_group_uses_its_own_amount() {
        let out = conv("12-36-27-39-20-32三中三各4，32-36-39三中三10，12-18-20三中三10，门");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 12,36,27,39,20,32 各组 4",
                "澳 三中三 32,36,39 各组 10",
                "澳 三中三 12,18,20 各组 10",
            ]
        );
    }

    #[test]
    fn chinese_commas_alone_are_not_group_separators() {
        let out = conv("特码 1，2，3，4 各10");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].content, "01,02,03,04");
    }

    #[test]
    fn zodiac_groups_stay_one_bet() {
        let out = conv("二连肖 鼠，牛，虎 各10");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].play, "二连肖");
        assert_eq!(out.bets[0].content, "鼠,牛,虎");
    }

    #[test]
    fn spaces_around_stake_markers_are_handled() {
        let b = one("特码 1,2,3 各 100");
        assert_eq!(b.content, "01,02,03");
        assert_eq!(b.stake, "各数 100");

        let b = one("特码 10 100 元");
        assert_eq!(b.content, "10");
        assert_eq!(b.stake, "各数 100");
    }

    #[test]
    fn fuzz_inputs_do_not_panic() {
        let charset: Vec<char> = "0123456789.,，、各每共元块特码平特碰二中三连肖尾头v拖至到港澳老新门户复试家禽野兽大小单双[] \n一二三四五六七八九十"
            .chars()
            .collect();
        let mut seed: u64 = 0x1234_5678;
        for _ in 0..20_000 {
            let mut s = String::new();
            let len = (seed % 80) as usize;
            for _ in 0..len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                s.push(charset[(seed as usize) % charset.len()]);
            }
            let _ = conv(&s);
        }
    }

    #[test]
    fn overlapping_play_keywords_do_not_panic() {
        // 「平特」和「特码」在「平特码」里重叠；以前拼接文本时 start < last 会 panic。
        let b = one("平特码 10 各100");
        assert_eq!(b.play, "平特");
        assert_eq!(b.content, "10");
    }

    #[test]
    fn multiple_play_types_split_into_separate_bets() {
        let out = conv("44.8.47.18.40.13.23.22三中三二中二特碰各1");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 44,08,47,18,40,13,23,22 各组 1",
                "澳 二中二 44,08,47,18,40,13,23,22 各组 1",
                "澳 特碰 44,08,47,18,40,13,23,22 各组 1",
            ]
        );
        for b in &out.bets {
            assert_eq!(b.content, "44,08,47,18,40,13,23,22");
            assert_eq!(b.stake, "各组 1");
        }
    }

    #[test]
    fn settings_control_play_keywords() {
        let mut s = KeywordSettings::default();
        s.set(Field::SpecialNumber, vec!["单号".to_string()]);
        let out = convert("单号 10 各100", &s);
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].play, "特码");
    }

    #[test]
    fn settings_control_region_keywords() {
        let mut s = KeywordSettings::default();
        s.set(Field::HongKong, vec!["香江".to_string()]);
        let out = convert("香江 特码 10 各100", &s);
        assert_eq!(out.bets[0].lottery, "香港");
    }

    #[test]
    fn both_sides_splits_into_two_bets() {
        let b = conv("特码 10 各100两边");
        assert_eq!(b.bets.len(), 2);
        assert_eq!(b.bets[0].lottery, "香港");
        assert_eq!(b.bets[1].lottery, "澳门");
    }

    #[test]
    fn zodiac_variants_are_mapped() {
        let b = one("特码 免 各10");
        assert_eq!(b.content, "兔");
    }

    #[test]
    fn settings_control_stake_prefixes() {
        let mut s = KeywordSettings::default();
        let mut kws = s.get(Field::StakePrefix).to_vec();
        kws.push("下注".to_string());
        s.set(Field::StakePrefix, kws);
        let out = convert("特码 10 下注100", &s);
        assert_eq!(out.bets[0].stake, "各数 100");
    }

    #[test]
    fn simple_special_number() {
        let b = one("特码 10=100");
        assert_eq!(b.lottery, "澳门");
        assert_eq!(b.play, "特码");
        assert_eq!(b.content, "10");
        assert_eq!(b.stake, "各数 100");
        assert_eq!(b.line, "澳 特码 10 各数 100");
    }

    #[test]
    fn pads_numbers_and_keeps_order() {
        let b = one("特码 1,2,3各1000");
        assert_eq!(b.content, "01,02,03");
        assert_eq!(b.stake, "各数 1000");
    }

    #[test]
    fn combo_total_is_split_by_bet_count() {
        let b = one("二中二 1,2,3,4 共600");
        assert_eq!(b.play, "二中二");
        assert_eq!(b.content, "01,02,03,04");
        assert_eq!(b.stake, "各组 100");
        assert!(b.line.ends_with("各组 100"));
    }

    #[test]
    fn range_is_expanded() {
        let b = one("特码 1至5 各10");
        assert_eq!(b.content, "01,02,03,04,05");
    }

    #[test]
    fn region_prefix_and_single_char() {
        let b = one("香港 特码 10 各100");
        assert_eq!(b.lottery, "香港");
        assert!(b.line.starts_with("港 "));
        let b = one("老澳门 特码 10 各100");
        assert_eq!(b.lottery, "老澳门");
    }

    #[test]
    fn region_header_applies_to_next_line() {
        let out = conv("香港\n特码 10 各100");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].lottery, "香港");
    }

    // ── 地区归属的粒度是「整段」，口径对齐参考项目 regions.ts ──────────────

    #[test]
    fn paragraph_region_applies_backwards_to_earlier_lines() {
        // 关键词只写在末行，前面的行也归香港（不再逐行向下继承）。
        let out = conv("特码 28=10\n港 特码 29=20");
        assert_eq!(lots(&out), vec!["香港", "香港"]);
    }

    #[test]
    fn paragraph_with_one_region_is_that_region_wherever_the_keyword_sits() {
        let out = conv("特码 28=10\n特码 29=20\n澳 特码 30=10");
        assert_eq!(lots(&out), vec!["澳门", "澳门", "澳门"]);
    }

    #[test]
    fn paragraph_without_region_keywords_uses_default_region() {
        let out = conv("特码 28=10\n特码 29=20");
        assert_eq!(lots(&out), vec!["澳门", "澳门"]);
    }

    #[test]
    fn region_keywords_on_different_lines_do_not_override_unmarked_lines() {
        // 港、澳各占一行，中间没写地区的行落回默认地区（澳门）。
        let out = conv("港 特码 28=10\n特码 29=20\n澳 特码 30=10");
        assert_eq!(lots(&out), vec!["香港", "澳门", "澳门"]);
    }

    #[test]
    fn region_head_declaration_covers_whole_paragraph() {
        let out = conv("港澳\n特码 28=10\n特码 29=20");
        assert_eq!(lots(&out), vec!["香港", "澳门", "香港", "澳门"]);
    }

    #[test]
    fn region_tail_declaration_covers_whole_paragraph() {
        let out = conv("特码 28=10\n特码 29=20\n港澳");
        assert_eq!(lots(&out), vec!["香港", "澳门", "香港", "澳门"]);
    }

    #[test]
    fn region_declaration_overrides_other_lines_own_keywords() {
        let out = conv("特码 28=10\n老 特码 29=10\n港澳");
        assert_eq!(lots(&out), vec!["香港", "澳门", "香港", "澳门"]);
    }

    #[test]
    fn mid_paragraph_multi_region_line_only_applies_to_itself() {
        let out = conv("特码 28=10\n港澳 特码 29=10\n特码 30=10");
        assert_eq!(lots(&out), vec!["澳门", "香港", "澳门", "澳门"]);
    }

    #[test]
    fn blank_line_separates_region_scope() {
        // 空行分段：前一段的香港不能漏到后一段（后一段回默认澳门）。
        let out = conv("港 特码 28=10\n\n特码 29=10");
        assert_eq!(lots(&out), vec!["香港", "澳门"]);
    }

    #[test]
    fn pure_region_header_lines_declare_whole_paragraph() {
        // 「澳门」一行、「老澳门」一行，合起来 ≥2 个地区 → 整段声明。
        let out = conv("澳门\n老澳门\n五中一 1,2,3,4,5 各100");
        assert_eq!(lots(&out), vec!["澳门", "老澳门"]);
    }

    #[test]
    fn single_region_header_declares_whole_paragraph() {
        // 独立彩种头行声明整段：头行的「老澳门」与下面行内写的「港」合并，
        // 每行都出香港 + 老澳门两份（用户 2026-11-29 定）。
        let out = conv("老澳门\n港 特码 28=10\n特码 29=10");
        assert_eq!(
            lots(&out),
            vec!["香港", "老澳门", "香港", "老澳门"]
        );
        // 头行彩种与行内彩种不一致 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn standalone_region_header_plus_inline_region_emits_both() {
        // `奥` 单独一行 + 第二行末尾 `各5港`：澳门、香港都出。
        let out = conv("奥
特碰  06+12   06+35   06+38   12+35  12+38  35+38   07+13   07+23   07+42  13+23   13+42   23+42    各5港");
        assert_eq!(out.bets.len(), 24, "{:?}", out.reasons);
        assert_eq!(lots(&out), vec!["香港", "澳门"].repeat(12));
        assert!(out.bets.iter().all(|b| b.play == "特碰" && b.stake == "各组 5"));
        // 头行写澳门、号码行写香港：两份都出，但要存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("单独成段的头行")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn region_header_separated_by_blank_line_does_not_declare() {
        let out = conv("澳门\n老澳门\n\n五中一 1,2,3,4,5 各100");
        assert_eq!(lots(&out), vec!["澳门"]);
    }

    #[test]
    fn default_region_is_used_for_lines_without_region_keywords() {
        let s = KeywordSettings::default();
        let out = convert_with_default_region("特码 28=10\n特码 29=20", &s, &[], Region::HongKong);
        assert_eq!(lots(&out), vec!["香港", "香港"]);
    }

    #[test]
    fn default_region_does_not_override_explicit_region_header() {
        // 单条录入页把下拉框地区当参数传入（不再拼成伪头行）：
        // 原文自己写了「香港」头行时整段只有一种地区 → 香港，不会拆成澳 + 港。
        let s = KeywordSettings::default();
        let out = convert_with_default_region("香港\n特码 28=10", &s, &[], Region::Macau);
        assert_eq!(lots(&out), vec!["香港"]);
    }

    #[test]
    fn old_macau_keyword_is_not_split_into_old_and_macau() {
        // 最长关键词优先：`老澳门` 整段占用后，澳门的 `澳`/`门` 不再命中。
        for raw in ["老澳门 五中一 1,2,3,4,5 各100", "老门 五中一 1,2,3,4,5 各100"] {
            let out = conv(raw);
            assert_eq!(lots(&out), vec!["老澳门"], "raw={raw}");
        }
        let out = conv("老 港 三中三 1,2,3 各100");
        assert_eq!(lots(&out), vec!["香港", "老澳门"]);
    }

    #[test]
    fn play_inherits_inside_paragraph() {
        let out = conv("二中二 1,2,3 各10\n1,2,4 各20");
        assert_eq!(out.bets.len(), 2);
        assert_eq!(out.bets[1].play, "二中二");
        assert_eq!(out.bets[1].stake, "各组 20");
    }

    #[test]
    fn special_attr_total_keeps_total() {
        let b = one("特码 家禽共1000");
        assert_eq!(b.content, "家禽");
        assert_eq!(b.stake, "共1000");
        assert_eq!(b.line, "澳 特码 家禽共1000");
    }

    #[test]
    fn zodiac_group_attr_words_are_recognized() {
        // 内容保留属性词本身，号码 / 注数按生肖展开（前肖 6 个生肖 = 24 个号）。
        let b = one("特码 前肖各10");
        assert_eq!(b.content, "前肖");
        assert_eq!(b.bets, 24.0);
        // 琴：蛇兔鸡 = 12 个号。
        let b = one("特码 琴各10");
        assert_eq!(b.content, "琴");
        assert_eq!(b.bets, 12.0);
        // 单个属性词 + 总额，按「属性词总额」处理，和「家禽共1000」一致。
        let b = one("特码 天肖共1000");
        assert_eq!(b.content, "天肖");
        assert_eq!(b.stake, "共1000");
        assert!(b.attr_total);
        // 组合玩法里也按生肖展开成号码。
        let b = one("三中二 春、夏 各10");
        assert!(b.content.split(',').count() > 6, "{}", b.content);
        // 带「笔」的属性词不能被关键词「单」拆开，也不报无用词汇。
        let out = conv("特码 单笔各包1000");
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.bets[0].content, "单笔");
    }

    #[test]
    fn zodiac_chars_are_split() {
        let b = one("特码 龙虎狗 各10");
        assert_eq!(b.content, "龙,虎,狗");
    }

    #[test]
    fn modifier_words_are_not_part_of_content() {
        let b = one("2.6.7.30.31.32.26.44复试三中三各1门");
        assert_eq!(b.play, "三中三");
        assert_eq!(b.content, "02,06,07,30,31,32,26,44");
        assert_eq!(b.stake, "各组 1");
        assert_eq!(b.line, "澳 三中三 02,06,07,30,31,32,26,44 各组 1");
    }

    #[test]
    fn chinese_head_tail_is_kept() {
        let b = one("特码 三头二尾 各10");
        assert_eq!(b.content, "3头,2尾");
    }

    #[test]
    fn content_is_line_minus_region_play_and_stake() {
        for raw in [
            "特码 1,2,3各1000",
            "二中二 1,2,3,4 共600",
            "三中三 1,2,3 各10",
            "二连尾 0尾1尾 各10",
        ] {
            let b = one(raw);
            let prefix = format!("{} {} ", if b.lottery == "澳门" { "澳" } else { "港" }, b.play);
            assert!(b.line.starts_with(&prefix), "line={} prefix={prefix}", b.line);
            let rest = &b.line[prefix.len()..];
            let content = rest
                .rsplit_once(" 各组 ")
                .or_else(|| rest.rsplit_once(" 各数 "))
                .map(|(c, _)| c)
                .unwrap_or(rest);
            assert_eq!(b.content, content, "line={}", b.line);
            assert!(!b.content.contains(&b.play), "内容不应包含玩法: {b:?}");
        }
    }

    #[test]
    fn short_lian_xiao_keyword_is_recognised() {
        let b = one("三肖 鼠牛虎 各10");
        assert_eq!(b.play, "三连肖");
        assert_eq!(b.content, "鼠,牛,虎");
    }

    #[test]
    fn lian_wei_is_not_mistaken_for_lian_xiao() {
        let b = one("二连尾 0尾1尾 各10");
        assert_eq!(b.play, "二连尾");
        assert_eq!(b.content, "0尾,1尾");
    }

    #[test]
    fn generic_lian_xiao_infers_size() {
        let b = one("三肖 鼠牛虎 各10");
        assert_eq!(b.play, "三连肖");
        assert_eq!(b.content, "鼠,牛,虎");
        assert_eq!(b.stake, "各组 10");
    }

    #[test]
    fn tail_numbers_are_not_padded() {
        let b = one("二连尾 1尾2尾 各10");
        assert_eq!(b.play, "二连尾");
        assert_eq!(b.content, "1尾,2尾");
        assert_eq!(b.stake, "各组 10");
    }

    #[test]
    fn stake_marker_with_separator_is_recognised() {
        // `各-60`：标记和金额之间夹了分隔符，仍按显式金额处理。
        let out = conv("澳三中三 05-07-32 各-60");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].content, "05,07,32");
        assert_eq!(out.bets[0].stake, "各组 60");
        assert!(!out.doubtful);
        assert!(!out.reasons.iter().any(|r| r.contains("无用词汇")));
    }

    #[test]
    fn hyphen_amount_after_marker_is_explicit() {
        let out = conv("三中三 05-26-27-48 各-30");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].content, "05,26,27,48");
        assert_eq!(out.bets[0].stake, "各组 30");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn triple_dash_splits_complete_bets_and_inherits_play() {
        let out = conv(
            "三中三2.7.14.33.34.35各2---14.20.22.33.38.40.48.49各1",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 02,07,14,33,34,35 各组 2",
                "澳 三中三 14,20,22,33,38,40,48,49 各组 1",
            ]
        );
        // 连续横线被当成分块符 → 存疑并提示。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("分块符") && r.contains("连续横线")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn multiline_numbers_then_multiple_play_lines_share_stake() {
        let out = conv("澳
32 40 36
三中三
二中二各30");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 32,40,36 各组 30",
                "澳 二中二 32,40,36 各组 30",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn explicit_numeric_drag_groups_are_sorted_and_padded() {
        let b = one("三中三7-43-31拖4-28-40拖11-23-47-10-34 各1");
        assert_eq!(
            b.line,
            "澳 三中三 (07,31,43)拖(04,28,40)拖(10,11,23,34,47) 各组 1"
        );
        assert_eq!(
            b.content,
            "(07,31,43)拖(04,28,40)拖(10,11,23,34,47)"
        );
        // 3 × 3 × 5 = 45 注，每注 1
        assert_eq!(b.bets, 45.0);
        assert_eq!(b.amount, 45.0);
    }

    #[test]
    fn plus_number_groups_separated_by_spaces() {
        let out = conv(
            "二中二:1+18     1+24     24+18各7
三中三:1+18+24买8",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 01,18 各组 7",
                "澳 二中二 01,24 各组 7",
                "澳 二中二 24,18 各组 7",
                "澳 三中三 01,18,24 各组 8",
            ]
        );
        // 空格拆出的多组按「多组」输出，需要人工确认不是复式。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn combo_trailing_amount_survives_paragraph_stake() {
        let out = conv(
            "15.20.25三中三30
14.16.19.23三中三各10，特碰各5",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 三中三 15,20,25 各组 30",
                "澳 三中三 14,16,19,23 各组 10",
                "澳 特碰 14,16,19,23 各组 5",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn bu_zhong_expands_tail_groups_for_counting() {
        let out = conv("五不中 1尾 各10");
        assert_eq!(out.bets.len(), 1);
        assert_eq!(out.bets[0].content, "1尾");
        // 1尾 = 5 个号，五不中是 C(5,5)=1 注。
        assert_eq!(out.bets[0].bets, 1.0);
        assert_eq!(out.bets[0].amount, 10.0);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn drag_cross_product_skips_duplicate_numbers() {
        // 马 {01,13,25,37,49} 与 5尾 {05,15,25,35,45} 重叠 25：
        // 5×5 − 1 = 24 注，不是 25。
        let b = one("二中二 马拖5尾 各10");
        assert_eq!(b.bets, 24.0);
        assert_eq!(b.amount, 240.0);
    }

    #[test]
    fn zodiac_special_hit_expands_to_numbers() {
        let out = conv(
            "鸡特碰各5，牛特碰各10、
6：18：46：10：26特碰各5",
        );
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 特碰 10,22,34,46 各组 5",
                "澳 特碰 06,18,30,42 各组 10",
                "澳 特碰 06,18,46,10,26 各组 5",
            ]
        );
        // 「，」被当成分块符 → 存疑并提示。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("分块符") && r.contains("，")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn trailing_bare_stake_play_line_is_merged() {
        let out = conv("21-20-35二中二各15，三中三15，");
        let lines: Vec<&str> = out.bets.iter().map(|b| b.line.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "澳 二中二 21,20,35 各组 15",
                "澳 三中三 21,20,35 各组 15",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn combo_duplicate_numbers_count_once() {
        let b = one("三中三 01,01,02,03 各10");
        assert_eq!(b.content, "01,02,03");
        assert_eq!(b.bets, 1.0);
        assert_eq!(b.amount, 10.0);

        let b = one("二中二 01,01,02 各10");
        assert_eq!(b.content, "01,02");
        assert_eq!(b.bets, 1.0);
        assert_eq!(b.amount, 10.0);

        let b = one("三中二 01,01,02,03 各10");
        assert_eq!(b.content, "01,02,03");
        assert_eq!(b.bets, 1.0);
        assert_eq!(b.amount, 10.0);

        let b = one("特碰 01,01,02 各10");
        assert_eq!(b.content, "01,02");
        assert_eq!(b.bets, 1.0);
        assert_eq!(b.amount, 10.0);

        // 去重后不足档位 → 失败。
        let out = conv("三中三 01,01 各10");
        assert!(out.invalid, "{:?}", out.reasons);
    }
}

/// 口语化注单的回归用例（用户反馈的真实写法）。
#[cfg(test)]
mod regression_cases {
    use super::*;
    use crate::keywords::KeywordSettings;

    fn conv(raw: &str) -> ConvertOutput {
        convert(raw, &KeywordSettings::default())
    }

    fn lines(out: &ConvertOutput) -> Vec<&str> {
        out.bets.iter().map(|b| b.line.as_str()).collect()
    }

    /// 整段都没写金额词时，只有一组「号码.号码」的行按「号码 + 行末金额」理解：
    /// `19.20` → `19 各20`；多段点号或行里写了金额时仍按多个号码处理。
    #[test]
    fn single_dotted_pair_without_stake_word_uses_tail_as_amount() {
        let out = conv("19.20");
        assert_eq!(lines(&out), vec!["澳 特码 19 各数 20"]);
        assert_eq!(out.total_stake, 20.0);
        // 整段没有金额词，属于猜测，仍要提示确认。
        assert!(out.doubtful);

        // 多段点号：仍然都是号码，不能把最后一个吃掉当金额。
        let out = conv("19.20.21.22");
        assert_eq!(lines(&out), vec!["澳 特码 19,20,21,22"]);
        assert_eq!(out.total_stake, 0.0);

        // 行里已经写了金额：点号就是号码分隔符。
        let out = conv("19.20 各20");
        assert_eq!(lines(&out), vec!["澳 特码 19,20 各数 20"]);
        assert!(!out.doubtful);
    }

    #[test]
    fn zodiac_amount_after_complete_flat_special_does_not_inherit() {
        // 上一行「平特虎100」已经把生肖写在玩法同一行：下面的「虎各200」不再
        // 静默沿用平特，按默认特码处理（和「虎各200 / 平特虎100」一样存疑）。
        let out = conv("平特虎100\n虎各200");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert_eq!(
            lines(&out),
            vec!["澳 平特 虎 各组 100", "澳 特码 虎 各数 200"],
            "{:?}",
            out.reasons
        );

        // 纯玩法头（只写「平特」一行）后面的生肖行照常沿用平特。
        let out = conv("平特\n虎各200");
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(lines(&out), vec!["澳 平特 虎 各组 200"]);
    }

    #[test]
    fn zodiac_with_space_separated_numbers_keeps_them_as_picks() {
        // 生肖与号码之间、号码与号码之间有空格时，空格只是号码分隔符，
        // 不能把第一个数字当成这个生肖的总额（`虎 41` → 总额 41）。
        for text in ["虎 41 17 各70", "虎 41 17 各 70", "虎 41 .17 各 70", "虎41.17 各70"] {
            let out = conv(text);
            assert_eq!(
                lines(&out),
                vec!["澳 特码 虎,41,17 各数 70"],
                "{text:?} → {:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{text:?} → {:?}", out.reasons);
            assert_eq!(out.total_stake, 70.0 * 6.0, "{text:?}");
        }
    }

    #[test]
    fn punctuation_between_play_and_amount_keeps_both_plays() {
        // 逗号 / 句号后面只是「地区 / 玩法 / 金额」的追加声明时，不能拆块：
        // 否则「二中二」会变成没有号码的孤块被丢掉。
        for text in [
            "11，30，37，三中三，各，20，门，二中二。各，10,门",
            "11，30，37，三中三，各，20，门，二中二，各，10,门",
            "11 30 37 三中三 各20 门 二中二 各10 门",
            "11,30,37,三中三,各20,门,二中二各10,门",
        ] {
            let out = conv(text);
            assert_eq!(
                lines(&out),
                vec![
                    "澳 三中三 11,30,37 各组 20",
                    "澳 二中二 11,30,37 各组 10",
                ],
                "{text:?} → {:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{text:?} → {:?}", out.reasons);
        }
    }

    #[test]
    fn sentence_period_before_bare_play_keeps_it() {
        // `。` 后面只是这一注的玩法 / 金额声明时（`…复式特碰。3中3。每组各10`），
        // 句号只是标点，不能拆块把「3中3」变成没有号码的孤块。
        for text in [
            "05.06.09.33.27.39.37.49复式特碰。3中3。每组各10",
            "05.06.09.33.27.39.37.49复式特碰 3中3 每组各10",
            "05.06.09.33.27.39.37.49复式特碰，3中3，每组各10",
            "05.06.09.33.27.39.37.49复式特碰3中3每组各10",
        ] {
            let out = conv(text);
            assert_eq!(
                lines(&out),
                vec![
                    "澳 特碰 05,06,09,33,27,39,37,49 各组 10",
                    "澳 三中三 05,06,09,33,27,39,37,49 各组 10",
                ],
                "{text:?} → {:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{text:?} → {:?}", out.reasons);
        }

        // 句号后面是另一注的号码时，仍然按分块处理。
        let out = conv("三中三 1,2,3 各10。特码 28 各5");
        assert_eq!(
            lines(&out),
            vec!["澳 三中三 01,02,03 各组 10", "澳 特码 28 各数 5"],
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn explicit_single_region_line_keeps_own_region() {
        // 段尾「新香」是整段声明，但第一行自己写了「新」（澳门）：
        // 第一行只出澳门，不能被复制成澳门 + 香港。
        let out = conv(
            "18+23+34，三中三一组10新\n\
             38-30-27-28-31三中三各1，二中二各1新香",
        );
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 18,23,34 各组 10",
                "港 三中三 38,30,27,28,31 各组 1",
                "澳 三中三 38,30,27,28,31 各组 1",
                "港 二中二 38,30,27,28,31 各组 1",
                "澳 二中二 38,30,27,28,31 各组 1",
            ],
            "{:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 第一行没写地区时，仍然沿用整段声明（两行都出港澳）。
        let out = conv(
            "18+23+34，三中三一组10\n\
             38-30-27-28-31三中三各1新香",
        );
        assert_eq!(
            out.bets.iter().map(|b| b.lottery.as_str()).collect::<Vec<_>>(),
            vec!["香港", "澳门", "香港", "澳门"]
        );
    }

    #[test]
    fn bare_zodiac_lines_beside_flat_special_default_to_special_with_doubt() {
        // 同一段里有「平特 + 生肖」写在同一行，其它只写生肖 + 金额的行
        // 没有明确玩法：按默认特码处理，但必须存疑（金额口径不同）。
        let out = conv("龙狗各30，\n牛猴鸡猪各20,\n虎各号100，\n猪猴平特各500。");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 龙,狗 各数 30",
                "澳 特码 牛,猴,鸡,猪 各数 20",
                "澳 特码 虎 各数 100",
                "澳 平特 猪,猴 各组 500",
            ],
            "{:?}",
            out.reasons
        );
        assert!(out.doubtful);
        for n in 1..=3 {
            assert!(
                out.reasons
                    .iter()
                    .any(|r| r.starts_with(&format!("第 {n} 行：")) && r.contains("平特")),
                "{:?}",
                out.reasons
            );
        }

        // 平特写在最前面也一样：后面的生肖行按特码处理并提示。
        let out = conv("猪猴平特各500。\n龙狗各30，\n牛猴鸡猪各20,\n虎各号100 ");
        assert_eq!(
            lines(&out),
            vec![
                "澳 平特 猪,猴 各组 500",
                "澳 特码 龙,狗 各数 30",
                "澳 特码 牛,猴,鸡,猪 各数 20",
                "澳 特码 虎 各数 100",
            ],
            "{:?}",
            out.reasons
        );
        assert!(out.doubtful);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.starts_with("第 2 行：") && r.contains("平特")),
            "{:?}",
            out.reasons
        );

        // 连肖同一规则。
        let out = conv("牛虎龙三连肖100\n蛇各20");
        assert_eq!(
            lines(&out),
            vec!["澳 三连肖 牛,虎,龙 各组 100", "澳 特码 蛇 各数 20"],
            "{:?}",
            out.reasons
        );
        assert!(out.doubtful);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("无法确定本行是继续「三连肖」")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn overbroad_stake_prefix_config_keeps_notes_clean() {
        // 用户曾把「-」错误地配成投注金额前缀词，导致 `29-300` 这类注单识别失败。
        // 现在这种配置不能再影响「号码-金额」和「生肖 + 一个号N斤」的识别。
        let mut s = KeywordSettings::default();
        let mut v = s.get(Field::StakePrefix).to_vec();
        v.push("-".to_string());
        s.set(Field::StakePrefix, v);

        let out = convert("29-300\n41-100", &s);
        assert_eq!(
            out.bets.iter().map(|b| b.line.clone()).collect::<Vec<_>>(),
            vec!["澳 特码 29 各数 300", "澳 特码 41 各数 100"],
            "{:?}",
            out.reasons
        );

        let out = convert("龙马兔牛猴猪一个号20斤", &s);
        assert_eq!(
            out.bets.iter().map(|b| b.line.clone()).collect::<Vec<_>>(),
            vec!["澳 特码 龙,马,兔,牛,猴,猪 各数 20"],
            "{:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn zodiac_list_with_jin_unit_converts() {
        // 用户反馈「微信里有、软件里没有」的那条：文本本身能正常转换，
        // 说明丢失发生在读取 / 过滤阶段，不是识别失败。
        let out = conv("龙马兔牛猴猪一个号20斤");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 龙,马,兔,牛,猴,猪 各数 20"],
            "{:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert!(!out.invalid, "{:?}", out.reasons);
    }

    #[test]
    fn stake_only_line_applies_to_line_above() {
        // `号码行` + 下一行单独写「各10」：10 是这一行的金额，
        // 不能被下面别的行（各30 / 各100）抢走。
        let out = conv("47.40.48.41.28.29.24.6.2.43\n各10\n4.26.9.46各30\n5.8各100");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 47,40,48,41,28,29,24,06,02,43 各数 10",
                "澳 特码 04,26,09,46 各数 30",
                "澳 特码 05,08 各数 100",
            ],
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 10.0 * 10.0 + 30.0 * 4.0 + 100.0 * 2.0);
        // 金额写在单独一行，仍提示人工确认（既有规则）。
        assert!(out.reasons.iter().any(|r| r.contains("沿用")), "{:?}", out.reasons);

        // 「共100」是总额，不能当成每注金额借给上面的号码行。
        let out = conv("47.40.48.41.28.29.24.6.2.43\n共300\n各10");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 47,40,48,41,28,29,24,06,02,43 各数 10"],
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn region_total_line_is_not_expanded_as_a_second_bet() {
        // 「地区 + 共 N」是这一注的总额，不是某个地区单独的每注金额：
        // 不能按「地区 + 金额」再展开一份（否则同一注会重复出一遍）。
        for text in [
            "29.46.31.25.17，3中3各30\n奥共300",
            "29.46.31.25.17，3中3各30\n共300",
            "29.46.31.25.17，3中3各30\n澳门共300",
        ] {
            let out = conv(text);
            assert_eq!(
                lines(&out),
                vec!["澳 三中三 29,46,31,25,17 各组 30"],
                "{text:?} → {:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{text:?} → {:?}", out.reasons);
            assert_eq!(out.total_stake, 300.0, "{text:?}");
        }

        // 「地区 + 各 N」仍然按地区各出一份（两种写法要区分开）。
        let out = conv("29.46.31.25.17，3中3各30\n奥各30");
        assert_eq!(lines(&out).len(), 2, "{:?}", out.reasons);
    }

    #[test]
    fn x_drag_separator_beats_block_split() {
        // `X`（含输入法带出的变体选择符 `X️`）、`×` 都是乘法分隔词：
        // 行内刚好两个 X + 三中三时按拖注输出，不能被当成备注分块符拆开。
        for text in [
            "15.27.39.X\u{fe0f}2.14.26.X\u{fe0f}12.36.48.三中三各10",
            "15.27.39.X2.14.26.X12.36.48.三中三各10",
            "15.27.39.×2.14.26.×12.36.48.三中三各10",
        ] {
            let out = conv(text);
            assert_eq!(
                lines(&out),
                vec!["澳 三中三 (15,27,39)拖(02,14,26)拖(12,36,48) 各组 10"],
                "{text:?} → {:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{text:?} → {:?}", out.reasons);
        }

        // 整条注单（四行各一注拖注）都要正常出单。
        let out = conv(
            "15.27.39.X\u{fe0f}2.14.26.X\u{fe0f}12.36.48.三中三各10\n\
             5.29.41.X\u{fe0f}15.27.39.X\u{fe0f}7.31.43.三中三各10\n\
             13.37.49.X\u{fe0f}9.21.33.X\u{fe0f}10.22.34.三中三各10\n\
             11.21.41.X\u{fe0f}14.34.44.X\u{fe0f}10.20.40三中三各10",
        );
        assert_eq!(lines(&out).len(), 4, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 1080.0);
    }

    #[test]
    fn region_amount_line_inherits_previous_expression() {
        // 「地区 + 金额」单独一行、后面没有号码 / 玩法（`澳门各2`）：
        // 沿用上面最近一行有号码的表达式，按该地区各出一份。
        let out = conv("香港 02.26.35.38.44三中三二中二特碰各3\n澳门各2");
        assert_eq!(
            lines(&out),
            vec![
                "港 三中三 02,26,35,38,44 各组 3",
                "港 二中二 02,26,35,38,44 各组 3",
                "港 特碰 02,26,35,38,44 各组 3",
                "澳 三中三 02,26,35,38,44 各组 2",
                "澳 二中二 02,26,35,38,44 各组 2",
                "澳 特碰 02,26,35,38,44 各组 2",
            ],
            "{:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.total_stake, (3.0 + 2.0) * 3.0 * 10.0);

        // 连着两行「地区 + 金额」时，都沿用到上面那行真正的表达式上。
        let out = conv("香港 02.26.35.38.44三中三二中二特碰各3\n澳门各2\n香港各5");
        assert_eq!(lines(&out).len(), 9, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn dot_between_regions_is_not_a_block_separator() {
        // `澳.香`：点号只是地区之间的分隔符，两个地区都要作用到同一组号码上；
        // 不能把点号当备注分块符，否则后面的「香」会单独成块被丢掉。
        for text in [
            "18.46.47.13.7 3中3 2中2各50澳.香",
            "18.46.47.13.7 3中3 2中2各50 澳.香",
        ] {
            let out = conv(text);
            assert_eq!(
                lines(&out),
                vec![
                    "港 三中三 18,46,47,13,07 各组 50",
                    "澳 三中三 18,46,47,13,07 各组 50",
                    "港 二中二 18,46,47,13,07 各组 50",
                    "澳 二中二 18,46,47,13,07 各组 50",
                ],
                "{text:?} → {:?}",
                out.reasons
            );
            assert!(!out.doubtful, "{text:?} → {:?}", out.reasons);
        }
    }

    #[test]
    fn dash_amount_pairs_are_clean() {
        // `29-300`：横线后面超过 49，只能是「号码-金额」，不再存疑。
        let out = conv("29-300\n41-100");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 29 各数 300", "澳 特码 41 各数 100"],
            "{:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        // 横线后面是 1–49 时仍可能是号码区间，不算「号码-金额」。
        assert!(!dash_big_amount("8-30"));
        assert!(dash_big_amount("29-300"));
    }

    #[test]
    fn lost_number_reasons_flags_disappeared_pick() {
        let settings = KeywordSettings::default();
        // 结果里少了 02：号码被吞掉，要提示。
        let reasons = lost_number_reasons(
            &["特码 01,02,03 各10"],
            "澳 特码 01,03 各组 10",
            &settings,
        );
        assert!(reasons.iter().any(|r| r.contains("「02」")), "{reasons:?}");
        // 金额（会被摊到每个号码）、玩法名字里的数字都不算丢失。
        assert!(
            lost_number_reasons(&["特码 虎100"], "澳 特码 虎 各数 25", &settings).is_empty()
        );
        assert!(
            lost_number_reasons(
                &["复式3连肖 鼠羊虎"],
                "澳 三连肖 鼠,羊,虎 各组 10",
                &settings
            )
            .is_empty()
        );
        assert!(
            lost_number_reasons(&["虎40元"], "澳 特码 虎 各数 10", &settings).is_empty()
        );
    }

    #[test]
    fn trailing_paren_total_is_not_the_stake() {
        // `1000(5000)`：括号里的 5000 是整单总额备注，本行金额是括号外的 1000。
        let out = conv("龙平1000(5000)");
        assert_eq!(lines(&out), vec!["澳 特码 龙 各数 1000"]);
        // 括号里只有一个大数字才当备注；号码组写法不受影响。
        let out = conv("二中二（12-37）（07-23）各10");
        assert_eq!(lines(&out).len(), 2);
    }

    #[test]
    fn play_header_between_lines_is_doubtful() {
        // 玩法孤零零写在中间：前面那行不知道算不算这个玩法。
        let out = conv("新猴兔各15\n三中三\n39-45-4\n16-17-11\n42-11-19每组各10");
        assert!(out.doubtful);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("夹在这一行和后面的号码之间")),
            "{:?}",
            out.reasons
        );

        // 玩法写在段首：后面都是它的，不提示。
        let out = conv("三中三\n39-45-4\n16-17-11\n42-11-19每组各10");
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 玩法头是最后一行（带金额）：前面的号码行就是它的，不提示。
        let out = conv("11 27 43\n三中三各5");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn peng_between_numbers_without_play_is_doubtful() {
        // 没写玩法：`碰` 既可能是「特碰」（一注），也可能只是分隔符（两注）。
        let out = conv("05碰38 各10");
        assert!(out.doubtful);
        assert!(
            out.reasons.iter().any(|r| r.contains("特碰")),
            "{:?}",
            out.reasons
        );
        // 同一段里写了玩法就不提示。
        let out = conv("特码 05碰38 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
        // 组合玩法里的「碰」是拖注分隔符，意图明确。
        let out = conv("二中二 05碰38 各10");
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn multiple_plays_with_own_amounts() {
        let out = conv("43.17.45三中三20特碰各5");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 43,17,45 各组 20",
                "澳 特碰 43,17,45 各组 5",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn space_grouped_line_with_fushi_is_doubtful() {
        // 一行里两个空格把号码分成两段，又写了「复式」：分不清是
        // 一个复式号码池还是两个复式分组，必须存疑。
        let rules = crate::replacements::default_rules();
        let out = convert_with_replacements(
            "5 17 29  7 19 31复试二中二一组1",
            &KeywordSettings::default(),
            &rules,
        );
        assert_eq!(
            lines(&out),
            vec!["澳 二中二 05,17,29 各组 1", "澳 二中二 07,19,31 各组 1"],
            "reasons={:?}",
            out.reasons
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多组")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn lian_xiao_extra_zodiacs_without_fushi_is_doubtful() {
        // 6 个生肖 > 3连肖的 N，点号刚好分成每组 3 个：按两组各出一注，
        // 但没有写「复式」，无法确定是否是复式号码池 → 存疑。
        let out = conv("3连肖鼠羊虎.猪狗兔.一组100");
        assert_eq!(
            lines(&out),
            vec!["澳 三连肖 鼠,羊,虎 各组 100", "澳 三连肖 猪,狗,兔 各组 100"],
            "reasons={:?}",
            out.reasons
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("超过")
                && r.contains("复式")
                && r.contains("分组")),
            "{:?}",
            out.reasons
        );

        // 分不出每组 N 个时仍然输出一个号码池，但同样存疑。
        let out = conv("3连肖 鼠,牛,虎,兔,龙 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("超过")),
            "{:?}",
            out.reasons
        );

        // 写了「复式」就是明确的号码池，不存疑、不分组。
        let out = conv("复式3连肖 鼠羊虎猪狗兔 各10");
        assert_eq!(out.bets.len(), 1, "{:?}", out.bets);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn single_tail_covers_combo_plays() {
        let out = conv("9尾二中二三中三各10");
        assert_eq!(
            lines(&out),
            vec![
                "澳 二中二 09,19,29,39,49 各组 10",
                "澳 三中三 09,19,29,39,49 各组 10",
            ]
        );
        assert!(!out.invalid, "{:?}", out.reasons);

        let out = conv("8尾二中二特碰各2");
        assert!(!out.invalid, "{:?}", out.reasons);
        assert_eq!(out.bets.len(), 2);
    }

    #[test]
    fn special_number_line_inherits_nearest_amount_below() {
        // 第一行没写金额，应沿用下面最近一行的金额（10），而不是最后一行（20）。
        let out = conv(
            ".1.13.25.37.49.36.48.7\n.11.35.47.17.43.各10米\n12.24.23.19.各5米\n19.31.43.各20米",
        );
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 01,13,25,37,49,36,48,07 各数 10",
                "澳 特码 11,35,47,17,43 各数 10",
                "澳 特码 12,24,23,19 各数 5",
                "澳 特码 19,31,43 各数 20",
            ],
            "reasons={:?}",
            out.reasons
        );
        // 第一行没有自己的金额相关词（沿用下行金额）→ 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("投注金额相关词")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn two_number_line_first_is_pick_second_is_amount() {
        // 每行「号码.金额」：第一列是特码号码，第二列是本行金额
        // （即使金额 ≤49，也只有两个数字，第二个就是金额）。
        let out = conv("30.120\n48.100\n02.50\n11.40\n18.40\n04.50");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 30 各数 120",
                "澳 特码 48 各数 100",
                "澳 特码 02 各数 50",
                "澳 特码 11 各数 40",
                "澳 特码 18 各数 40",
                "澳 特码 04 各数 50",
            ],
            "reasons={:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn play_header_with_number_lines() {
        let out = conv("特碰\n40-45\n04-45各5#澳计10");
        assert_eq!(
            lines(&out),
            vec!["澳 特碰 40,45 各组 5", "澳 特碰 04,45 各组 5"]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        let out = conv("三中三\n19-29-39=5\n2-22-34=5");
        assert_eq!(
            lines(&out),
            vec!["澳 三中三 19,29,39 各组 5", "澳 三中三 02,22,34 各组 5"]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn numbers_before_play_trailing_amount_belongs_to_play() {
        let out = conv("44+17+39+45+22特码10\n二中二三中三各5");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 44,17,39,45,22 各数 10",
                "澳 二中二 44,17,39,45,22 各组 5",
                "澳 三中三 44,17,39,45,22 各组 5",
            ]
        );
        // 特码 + 小码混在一张注单里 → 新规则要求存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );

        let out = conv("10.22.34.46.07.19.31.43三中三5\n10.22.34.04.16.28.31.43三中三1");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 10,22,34,46,07,19,31,43 各组 5",
                "澳 三中三 10,22,34,04,16,28,31,43 各组 1",
            ]
        );
        // 号码多于三中三一注所需的 3 个，行末裸数字分不清每组金额还是
        // 总金额，交人工复核。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons
                .iter()
                .filter(|r| r.contains("每组金额还是总金额"))
                .count()
                == 2,
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn drag_lines_under_play_header() {
        let out = conv("三中三\n21-33-45拖11-23-35-10-34-46拖1-13-25-37 各1\n\n三中三\n21-33-45 拖7-31-43拖11-23-35-10-34-46各1");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 (21,33,45)拖(10,11,23,34,35,46)拖(01,13,25,37) 各组 1",
                "澳 三中三 (21,33,45)拖(07,31,43)拖(10,11,23,34,35,46) 各组 1",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn trailing_number_after_group_separator_is_flagged() {
        let out = conv("复式特碰21-11-12-22一组20\n特碰21-31，20");
        assert_eq!(
            lines(&out),
            vec!["澳 特碰 21,11,12,22 各组 20", "澳 特碰 21,31 各组 20"]
        );
        assert!(out.doubtful);
        assert!(
            out.reasons
                .iter()
                .any(|r| r.contains("后面的「20」已按金额入单")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn hk_combo_lines_with_slash_stake() {
        let out = conv("香港
三中三
12.36.34/20
20.36.43/20
21.36.34/10
计50");
        assert_eq!(
            lines(&out),
            vec![
                "港 三中三 12,36,34 各组 20",
                "港 三中三 20,36,43 各组 20",
                "港 三中三 21,36,34 各组 10",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 50.0);
    }

    #[test]
    fn explicit_stake_wins_over_trailing_number() {
        // 段落里写了「各10」时，行末数字仍是号码，不按金额拆。
        let out = conv("三中三
1 2 3 4
5 6 7 8各10");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03,04 各组 10",
                "澳 三中三 05,06,07,08 各组 10",
            ]
        );
    }

    #[test]
    fn total_does_not_block_trailing_combo_stake() {
        // 段落总额（合计/计）不阻止号码行行末数字当本行金额。
        let out = conv("三中三
1 2 3 4
5 6 7 8
合计80");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 4",
                "澳 三中三 05,06,07 各组 8",
            ]
        );
    }

    #[test]
    fn play_header_stake_with_number_lines() {
        // 玩法+金额写在号码前面（同一行 / 上一行都没有表达式）→ 落单存疑。
        let out = conv("门。三中三各5
28-36-47,
10-32-03");
        assert_eq!(
            lines(&out),
            vec!["澳 三中三 28,36,47 各组 5", "澳 三中三 10,32,03 各组 5"]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("落单")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn expression_can_carry_multiple_play_amount_pairs() {
        // 同一行：表达式在前，后面跟多个「玩法+金额」，各用各的金额。
        let out = conv("01 02 03 三中三 100 二中二 50");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 100",
                "澳 二中二 01,02,03 各组 50",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 玩法与金额紧贴写。
        let out = conv("01 02 03 三中三100 二中二50");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 100",
                "澳 二中二 01,02,03 各组 50",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 带「各」的每注金额。
        let out = conv("01 02 03 三中三各10 二中二各20");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 10",
                "澳 二中二 01,02,03 各组 20",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn play_amount_pairs_attach_to_previous_expression_lines() {
        // 表达式在上一行：同一行的多个对子都挂到它上面。
        let out = conv("01 02 03
三中三 100 二中二 50");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 100",
                "澳 二中二 01,02,03 各组 50",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 一个玩法一行，也挂到上一行的表达式。
        let out = conv("01 02 03
三中三 100
二中二 50");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 100",
                "澳 二中二 01,02,03 各组 50",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn play_amount_pairs_with_only_later_expression_are_doubtful() {
        // 前面没有表达式，只能取下一行的号码 → 落单存疑。
        let out = conv("三中三 100
01 02 03");
        assert_eq!(lines(&out), vec!["澳 三中三 01,02,03 各组 100"]);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("落单")),
            "{:?}",
            out.reasons
        );

        let out = conv("三中三 100 二中二 50
01 02 03");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 01,02,03 各组 100",
                "澳 二中二 01,02,03 各组 50",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn amount_before_play_is_doubtful() {
        // 金额必须写在玩法后面：写在玩法前面要存疑。
        let out = conv("01 02 03 各100 三中三");
        assert_eq!(lines(&out), vec!["澳 三中三 01,02,03 各组 100"]);
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("金额写在了玩法前面")),
            "{:?}",
            out.reasons
        );

        // 没有标记、但大于 49 的裸数字也只能是金额。
        let out = conv("100 三中三
01 02 03");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("金额写在了玩法前面")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn special_slash_amount_pairs_are_split() {
        // 全特码段：斜杠后面一律是金额，即使不大于 49（`10/20` = 10 号 20 块）。
        let out = conv("特码 10/20 30/40");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 10 各数 20", "澳 特码 30 各数 40"]
        );
        // 没有金额相关词（只有斜杠）→ 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);

        // 没写「特码」时按默认特码处理。
        let out = conv("10/20 30/40");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 10 各数 20", "澳 特码 30 各数 40"]
        );

        // 分隔符两边有空格、金额带后缀、号码有前导零。
        let out = conv("特码 05 / 50 20 / 60元");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 05 各数 50", "澳 特码 20 各数 60"]
        );

        // 点号对子仍只认金额大于 49 的（点号本来就常分隔号码）。
        let out = conv("10.50 20.60");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 10 各数 50", "澳 特码 20 各数 60"]
        );
    }

    #[test]
    fn special_slash_pair_keeps_its_own_amount() {
        // 单组对子。
        let out = conv("特码 10/20");
        assert_eq!(lines(&out), vec!["澳 特码 10 各数 20"]);

        // 段里别处写了金额，也不能盖掉对子自己的金额。
        let out = conv("特码 10/20
5 6 各5");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 10 各数 20", "澳 特码 05,06 各数 5"]
        );
        // 第一行只有斜杠金额、没有金额相关词 → 存疑。
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn dotted_pair_glued_after_suffix_is_recognized() {
        // `50元25.300元`：点号对子紧贴在上一组金额后缀后面，也要认出来。
        let out = conv("马鸡牛羊兔鼠各号50元25.300元25.40.30.19.48各号100元");
        assert_eq!(out.bets.len(), 3, "{:?}", out.reasons);
        assert!(
            out.bets
                .iter()
                .any(|b| b.content == "25" && (b.amount - 300.0).abs() < 1e-6),
            "{:?}",
            out.bets
        );
    }

    #[test]
    fn combo_pairs_separated_by_space_are_separate_bets() {
        // 空格也是分块符：13 组 `xx/yy` 各 5 元 = 13 注 × 5。
        let out = conv("二中二\n24/29   24/34   43/01  43/06\n43/11   26/22   26/17  26/28\n26/38   43/22   43/17  43/12\n43/07  、13组各5");
        assert_eq!(out.bets.len(), 13, "{:?}", out.reasons);
        assert_eq!(out.total_stake, 65.0, "{:?}", out.reasons);
    }

    #[test]
    fn lone_peng_between_non_picks_is_doubtful() {
        // 「碰」两边不是号码 / 生肖 / 属性词：无法确定是拖注分隔符还是「特碰」简写。
        for raw in [
            "碰 1,2,3 各5",
            "三中三 1碰 各5",
            "三中三 1碰各5",
            "三中三 碰 各5",
        ] {
            let out = conv(raw);
            assert!(
                out.reasons.iter().any(|r| r.contains("特碰」的简写")),
                "raw={raw} {:?}",
                out.reasons
            );
        }

        // 正常拖注（两边都是号码 / 属性词）和普通「特碰」不触发这条存疑。
        for raw in [
            "三中三 1碰2 各5",
            "三中三 06碰12 各5",
            "三中三 1碰(2,3) 各5",
            "家禽碰野兽 各10",
            "特碰 06+12 各5",
        ] {
            let out = conv(raw);
            assert!(
                !out.reasons.iter().any(|r| r.contains("特碰」的简写")),
                "raw={raw} {:?}",
                out.reasons
            );
        }
    }

    #[test]
    fn region_glued_to_number_is_doubtful() {
        // `香5`：5 既可能是彩种后面的金额（与前面的「15澳」对称），也可能是号码。
        for raw in [
            "三中三11.23.41=15澳，香5 总20",
            "三中三11.23.41=15澳，香5",
            "三中三11.23.41=15澳，港5 总20",
        ] {
            let out = conv(raw);
            assert!(out.doubtful, "raw={raw} reasons={:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("彩种后面的金额")),
                "raw={raw} {:?}",
                out.reasons
            );
        }

        // 行首「彩种 + 号码」是正常写法，不触发这条存疑。
        let out = conv("港5,6,7 三中三各10");
        assert!(
            !out
                .reasons
                .iter()
                .any(|r| r.contains("彩种后面的金额")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn playless_line_inherits_all_plays_from_previous_line() {
        // 第一行同时写了三中三 + 三中二 + 号码；第二行只有号码。
        // 第二行按两个玩法各出一注，但没写玩法 / 彩种，交人工复核。
        let out = conv("三中三.三中二31x15x30x41x21各5 \n31x46x25x6x15各5");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 31,15,30,41,21 各组 5",
                "澳 三中二 31,15,30,41,21 各组 5",
                "澳 三中三 31,46,25,06,15 各组 5",
                "澳 三中二 31,46,25,06,15 各组 5",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("没有写玩法和彩种")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn bao_total_and_dash_amount_are_separate_bets() {
        // 「包120」是猪这一组的总额（4 个号 → 每号 30）；「8-30」是 8 号 30 块，
        // 不能被前一组的总额吞掉。`-` 也可能被读成号码区间，必须存疑。
        for raw in ["猪包120，8-30", "猪包120 8-30", "猪包120\n8-30"] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec!["澳 特码 猪 各数 30", "澳 特码 08 各数 30"],
                "raw={raw} reasons={:?}",
                out.reasons
            );
            assert!(out.doubtful, "raw={raw}");
            assert!(
                out.reasons.iter().any(|r| r.contains("号码区间")),
                "raw={raw} {:?}",
                out.reasons
            );
        }

        // 单独的「8-30」按 8 号 30 块处理，但同样有区间歧义 → 存疑。
        let out = conv("8-30");
        assert_eq!(lines(&out), vec!["澳 特码 08 各数 30"]);
        assert!(out.doubtful, "{:?}", out.reasons);

        // 只有「包」总额时正常，不存疑。
        let out = conv("猪包120");
        assert_eq!(lines(&out), vec!["澳 特码 猪 各数 30"]);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn dot_before_stake_does_not_split_the_line() {
        // `16.28.各50` 的末位点号是「号码.金额」的分隔，不是备注分块符；
        // 不能在点号处断开，否则「各50」会落单、金额丢失。
        for raw in [
            "兔各40  16.28.各50",
            "兔各40 16.28.各50",
            "兔各40  16.28. 各50",
            "16.28.各50",
        ] {
            let out = conv(raw);
            let want = if raw.starts_with("兔") {
                vec!["澳 特码 兔 各数 40", "澳 特码 16,28 各数 50"]
            } else {
                vec!["澳 特码 16,28 各数 50"]
            };
            assert_eq!(lines(&out), want, "raw={raw}");
            assert!(!out.doubtful, "raw={raw} reasons={:?}", out.reasons);
        }
    }

    #[test]
    fn play_name_plus_does_not_split_numbers() {
        // `三中三+二中二` 里的「+」是两个玩法之间的分隔；摘掉玩法词后残留的
        // 「+」不能被当成号码链接符，否则中文逗号分号的号码会被拆成一行一个。
        for raw in [
            "复式三中三+二中二 3，8，36，20，24各2",
            "三中三+二中二 3，8，36，20，24各2",
            "复式三中三+二中二 3,8,36,20,24各2",
        ] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec![
                    "澳 三中三 03,08,36,20,24 各组 2",
                    "澳 二中二 03,08,36,20,24 各组 2",
                ],
                "raw={raw}"
            );
            assert!(!out.doubtful, "raw={raw} reasons={:?}", out.reasons);
        }
    }

    #[test]
    fn region_word_alone_in_paragraph_is_doubtful() {
        // `澳门` 单独成段：空白行把彩种和号码隔开，彩种不会作用到后一段。
        let out = conv("澳门\n\n1,2,3各10");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("彩种单独成段")),
            "{:?}",
            out.reasons
        );
        // 同一段内的彩种头行是正常写法，不存疑。
        assert!(!conv("澳门\n1,2,3各10").doubtful);
    }

    #[test]
    fn mixed_special_groups_with_slash_are_doubtful() {
        // `5./29各20` 里的「/」既可能分隔两个号码，也可能是「号码/金额」。
        // 按号码分隔输出（05,29 各数 20），但必须存疑交人工确认。
        let out = conv("猴各10    虎各40           5./29各20
10.22.12.24.04.16各10");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 猴 各数 10",
                "澳 特码 虎 各数 40",
                "澳 特码 05,29 各数 20",
                "澳 特码 10,22,12,24,04,16 各数 10",
            ]
        );
        assert!(out.doubtful, "斜杠有歧义应存疑：{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("号码分隔符")),
            "{:?}",
            out.reasons
        );

        // 同一组号码用点号分隔（没有斜杠）时不存疑。
        let out = conv("猴各10 虎各40 5.29各20");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 猴 各数 10",
                "澳 特码 虎 各数 40",
                "澳 特码 05,29 各数 20",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 标准「号码/金额」对子：斜杠是金额分隔符，不是号码分隔符，但仍没有金额相关词。
        let out = conv("特码 10/20 30/40");
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn slash_pairs_do_not_apply_to_non_special_paragraphs() {
        // 非特码段沿用原来的「整段共享一个金额」规则，不按对子拆。
        let out = conv("三中三 10/20 30/40");
        assert_eq!(lines(&out), vec!["澳 三中三 10,20,30 各组 40"]);
    }

    /// 逐个跑一遍当前默认设置里的关键词与替换词，防止某个字段「配置了却不生效」。
    #[test]
    fn all_keyword_fields_and_replacements_take_effect() {
        let s = KeywordSettings::default();
        let rules = crate::replacements::default_rules();
        let mut fails: Vec<String> = Vec::new();

        // 两边 / 三边
        for kw in s.get(Field::BothSides) {
            let out = convert(&format!("三中三 01,02 {kw} 各10"), &s);
            let got: Vec<&str> = out.bets.iter().map(|b| b.lottery.as_str()).collect();
            if got != vec!["香港", "澳门"] {
                fails.push(format!("both {kw:?} got={got:?} reasons={:?}", out.reasons));
            }
        }
        for kw in s.get(Field::ThreeSides) {
            let out = convert(&format!("三中三 01,02 {kw} 各10"), &s);
            let got: Vec<&str> = out.bets.iter().map(|b| b.lottery.as_str()).collect();
            if got != vec!["香港", "澳门", "老澳门"] {
                fails.push(format!("three {kw:?} got={got:?} reasons={:?}", out.reasons));
            }
        }

        // 每组总额
        for kw in s.get(Field::PerGroupTotalStake) {
            let out = convert(&format!("特码 蛇猪鸡 {kw}1000"), &s);
            if out.bets.len() != 1 || (out.total_stake - 3000.0).abs() > 0.001 {
                fails.push(format!(
                    "pergroup {kw:?} bets={:?} total={} reasons={:?}",
                    out.bets, out.total_stake, out.reasons
                ));
            }
        }

        // 区间
        for kw in s.get(Field::Range) {
            let out = convert(&format!("特码 1{kw}5 各10"), &s);
            if out.bets.first().map(|b| b.content.as_str()) != Some("01,02,03,04,05") {
                fails.push(format!("range {kw:?} bets={:?}", out.bets));
            }
        }

        // 交集
        for kw in s.get(Field::Intersection) {
            let out = convert(&format!("特码 11,12,45,23{kw}大 各10"), &s);
            if out.bets.first().map(|b| b.content.as_str()) != Some("45") {
                fails.push(format!("intersection {kw:?} bets={:?}", out.bets));
            }
        }

        // 乘法分隔符
        for kw in s.get(Field::Multiplication) {
            let out = convert(&format!("二中二 01{kw}02 各10"), &s);
            let got = out.bets.first().map(|b| b.line.as_str()).unwrap_or("");
            if !got.contains("拖") {
                fails.push(format!("mul {kw:?} got={got:?} reasons={:?}", out.reasons));
            }
        }

        // 每条替换词都要真的改变转换结果。
        // (原词, 输入, 期望玩法, 期望内容 / 是否拖注)
        let rule_cases: &[(&str, &str, &str, &str)] = &[
            ("复试", "特碰 马猴 复试 各50", "特碰", ""),
            ("蓝色", "特码 蓝色 各10", "特码", ""),
            ("=中=", "=中= 01,02 各10", "二中二", "01,02"),
            ("三三", "三三 01,02,03 各10", "三中三", "01,02,03"),
            ("三🀄️三", "三🀄️三 01,02,03 各10", "三中三", "01,02,03"),
            ("二🀄️二", "二🀄️二 01,02 各10", "二中二", "01,02"),
        ];
        for (from, raw, want_play, want_content) in rule_cases {
            let out = convert_with_replacements(raw, &s, &rules);
            let Some(bet) = out.bets.first() else {
                fails.push(format!("replace {from:?} raw={raw:?} 无结果 reasons={:?}", out.reasons));
                continue;
            };
            if bet.play != *want_play {
                fails.push(format!(
                    "replace {from:?} raw={raw:?} play={:?} want={want_play:?}",
                    bet.play
                ));
            }
            if *want_content == "拖" {
                if !bet.line.contains("拖") {
                    fails.push(format!("replace {from:?} raw={raw:?} 未按拖注输出 line={:?}", bet.line));
                }
            } else if !want_content.is_empty() && bet.content != *want_content {
                fails.push(format!(
                    "replace {from:?} raw={raw:?} content={:?} want={want_content:?}",
                    bet.content
                ));
            }
        }
        // 复试→复式：特碰带复式时不插拖。
        let out = convert_with_replacements("特碰 马猴 复试 各50", &s, &rules);
        if out.bets.iter().any(|b| b.line.contains("拖")) {
            fails.push("复试替换后仍插拖".to_string());
        }

        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }

    #[test]
    fn head_and_tail_ranges_expand() {
        // 与设置页说明一致：1头至4头 = 10...49。
        let out = conv("特码 1头至4头 各10");
        let b = &out.bets[0];
        assert_eq!(b.bets, 40.0);
        assert!(b.content.starts_with("10,11") && b.content.ends_with(",48,49"));
        assert!((b.amount - 400.0).abs() < 1e-6);

        // 1尾至9尾 = 除 10/20/30/40 外的 45 个号码。
        let out = conv("特码 1尾至9尾 各10");
        let b = &out.bets[0];
        assert_eq!(b.bets, 45.0);
        assert!(b.content.starts_with("01,02,03"));
        assert!(!b.content.split(',').any(|t| t == "10" || t == "20" || t == "30" || t == "40"));

        // 区间关键词允许写多个字（如「直到」）。
        let mut s = KeywordSettings::default();
        s.set(Field::Range, vec!["直到".to_string()]);
        let out = convert("特码 1直到5 各10", &s);
        assert_eq!(out.bets[0].content, "01,02,03,04,05");
        assert_eq!(out.bets[0].bets, 5.0);
    }

    #[test]
    fn all_configured_multiplication_keywords_split_drag_groups() {
        // 设置里的每个乘法分隔词都要生效，不能只认第一个「拖」。
        for sep in ["碰", "T", "*", "·", "乘", "✘"] {
            let mut settings = KeywordSettings::default();
            let mut kws = settings.get(Field::Multiplication).to_vec();
            if !kws.contains(&sep.to_string()) {
                kws.push(sep.to_string());
            }
            settings.set(Field::Multiplication, kws);

            let out = convert(&format!("二中二 01{sep}02 各10"), &settings);
            assert_eq!(
                lines(&out),
                vec!["澳 二中二 (01)拖(02) 各组 10"],
                "sep={sep}"
            );

            let out = convert(&format!("三中三 1尾{sep}2尾{sep}3尾 各10"), &settings);
            assert_eq!(
                lines(&out),
                vec!["澳 三中三 (1尾)拖(2尾)拖(3尾) 各组 10"],
                "sep={sep}"
            );
        }
    }

    #[test]
    fn multiline_numbers_inherit_trailing_play_and_stake() {
        // 三个号码行都没写玩法或金额，玩法头在最后一行：全部按三中三共用 各5。
        // 第一行行末的 43 是第三个号码，不能猜成金额、更不能因此变成特码。
        let out = conv("11、27、43\n7、19、33\n9、25、41\n3、15、45三中三各5");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 11,27,43 各组 5",
                "澳 三中三 07,19,33 各组 5",
                "澳 三中三 09,25,41 各组 5",
                "澳 三中三 03,15,45 各组 5",
            ]
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn first_line_with_explicit_stake_before_later_play_stays_special() {
        // 第一行自己写了显式金额词「各5」→ 按默认特码；后面的号码行继承末尾的三中三。
        let out = conv("11、27、43 各5\n7、19、33\n9、25、41\n3、15、45三中三各5");
        assert_eq!(
            lines(&out),
            vec![
                "澳 特码 11,27,43 各数 5",
                "澳 三中三 07,19,33 各组 5",
                "澳 三中三 09,25,41 各组 5",
                "澳 三中三 03,15,45 各组 5",
            ]
        );
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("多种玩法")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn per_group_total_before_content_applies() {
        // 「每组总投注金额」写在生肖 / 尾数 / 号码组前面同样生效。
        for raw in [
            "特码 各包1000 蛇猪鸡",
            "各包1000 蛇猪鸡",
            "特码 包1000 蛇猪鸡",
            "特码 各包1000 0尾1尾2尾",
            "特码 各包1000 1,2,3",
        ] {
            let out = conv(raw);
            assert!(!out.doubtful, "raw={raw} reasons={:?}", out.reasons);
            assert!(
                out.bets.iter().all(|b| b.play == "特码"),
                "raw={raw} {:?}",
                out.bets
            );
        }

        let out = conv("特码 各包1000 蛇猪鸡");
        assert_eq!(lines(&out), vec!["澳 特码 蛇,猪,鸡 各数 250"]);
        assert_eq!(out.total_stake, 3000.0);

        let out = conv("特码 各包1000 1,2,3");
        assert_eq!(lines(&out), vec!["澳 特码 01,02,03 各数 1000"]);
        assert_eq!(out.total_stake, 3000.0);
    }

    #[test]
    fn per_group_total_keyword_before_group_with_amount_after() {
        // 关键词在生肖组前、金额写在组后。
        for raw in [
            "包 蛇猪鸡 1000",
            "包蛇猪鸡1000",
            "各包 蛇猪鸡 1000",
            "特码 包 蛇猪鸡 1000",
        ] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec!["澳 特码 蛇,猪,鸡 各数 250"],
                "raw={raw} reasons={:?}",
                out.reasons
            );
            assert_eq!(out.total_stake, 3000.0, "raw={raw}");
            assert!(!out.doubtful, "raw={raw} {:?}", out.reasons);
        }

        // 尾数组同样按组各 1000。
        let out = conv("包 0尾1尾2尾 1000");
        assert_eq!(out.total_stake, 3000.0, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 号码组：关键词在组前、金额在最后，不能被拆成「包1」一注。
        for raw in [
            "包 1,2,3 1000",
            "包1,2,3 1000",
            "包 1+2+3 1000",
            "特码 包 1,2,3 1000",
        ] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec!["澳 特码 01,02,03 各数 1000"],
                "raw={raw} lines={:?} reasons={:?}",
                lines(&out),
                out.reasons
            );
            assert_eq!(out.total_stake, 3000.0, "raw={raw}");
            assert!(!out.doubtful, "raw={raw} {:?}", out.reasons);
        }
    }

    #[test]
    fn per_group_total_before_group_conflicting_with_prefix() {
        // 关键词在组前、金额在组后，但旁边同时出现金额前缀词：
        // 按前缀词当每注金额，并标存疑。
        for raw in [
            "包 蛇猪鸡各1000",
            "每组 包 蛇猪鸡 1000",
            "每组 包 蛇猪鸡 1000元",
        ] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec!["澳 特码 蛇,猪,鸡 各数 1000"],
                "raw={raw} lines={:?} reasons={:?}",
                lines(&out),
                out.reasons
            );
            assert_eq!(out.total_stake, 12000.0, "raw={raw}");
            assert!(out.doubtful, "raw={raw}");
            assert!(
                out.reasons.iter().any(|r| r.contains("每组总投注金额")),
                "raw={raw} {:?}",
                out.reasons
            );
        }
    }

    #[test]
    fn per_group_total_with_prefix_prefers_per_bet() {
        // 同时写了金额前缀词（每组 / 各组）时，按前缀词当每注金额，并标存疑。
        for raw in [
            "特码 每组包1000 蛇猪鸡",
            "特码 各组包1000 蛇猪鸡",
        ] {
            let out = conv(raw);
            assert!(
                lines(&out) == vec!["澳 特码 蛇,猪,鸡 各数 1000"],
                "raw={raw} lines={:?} reasons={:?}",
                lines(&out),
                out.reasons
            );
            assert_eq!(out.total_stake, 12000.0, "raw={raw}");
            assert!(out.doubtful, "raw={raw}");
            assert!(
                out.reasons.iter().any(|r| r.contains("每组总投注金额")),
                "raw={raw} {:?}",
                out.reasons
            );
        }

        // 号码组同样按每注金额，不再按组摊分。
        let out = conv("特码 每组包1000 1,2,3");
        assert_eq!(lines(&out), vec!["澳 特码 01,02,03 各数 1000"]);
        assert_eq!(out.total_stake, 3000.0);
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn per_group_total_with_suffix_prefers_per_group() {
        // 金额后缀词不改变「每组总投注金额」：以每组总额关键词为优先。
        for raw in [
            "包 蛇猪鸡 1000元",
            "特码 各包1000元 蛇猪鸡",
            "特码 包1000元 蛇猪鸡",
            "特码 各包1000元 1,2,3",
        ] {
            let out = conv(raw);
            assert!(
                !out.doubtful,
                "raw={raw} lines={:?} reasons={:?}",
                lines(&out),
                out.reasons
            );
            if raw.contains("1,2,3") {
                assert_eq!(
                    lines(&out),
                    vec!["澳 特码 01,02,03 各数 1000"],
                    "raw={raw} reasons={:?}",
                    out.reasons
                );
                assert_eq!(out.total_stake, 3000.0, "raw={raw}");
            } else {
                assert_eq!(
                    lines(&out),
                    vec!["澳 特码 蛇,猪,鸡 各数 250"],
                    "raw={raw} reasons={:?}",
                    out.reasons
                );
                assert_eq!(out.total_stake, 3000.0, "raw={raw}");
            }
        }
    }

    #[test]
    fn single_zodiac_with_amount_is_group_total() {
        // 单个生肖 + 金额单独一行：按「各包」处理，金额是该生肖的总额。
        // 生肖和金额之间的符号（`.` / `。` 等）忽略。
        for (raw, want) in [
            ("虎100", "澳 特码 虎 各数 25"),
            ("虎.100", "澳 特码 虎 各数 25"),
            ("虎。100", "澳 特码 虎 各数 25"),
            ("虎。100元", "澳 特码 虎 各数 25"),
            ("特码 虎.100", "澳 特码 虎 各数 25"),
            ("牛100", "澳 特码 牛 各数 25"),
            ("牛.100", "澳 特码 牛 各数 25"),
        ] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec![want],
                "raw={raw} lines={:?} reasons={:?}",
                lines(&out),
                out.reasons
            );
            assert_eq!(out.total_stake, 100.0, "raw={raw}");
            assert!(!out.doubtful, "raw={raw} {:?}", out.reasons);
        }

        // 每行一个生肖 + 金额：各自按自己的总额。
        let out = conv("虎100\n牛100");
        assert_eq!(
            lines(&out),
            vec!["澳 特码 虎 各数 25", "澳 特码 牛 各数 25"]
        );
        assert_eq!(out.total_stake, 200.0);
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn multiple_zodiacs_with_bare_amount_is_doubtful() {
        // 多个生肖 + 裸金额单独一行：当前按每个号码各一份处理，但写法
        // 同样分不清总额 / 各组金额，必须存疑。
        for raw in ["蛇猪鸡1000", "蛇猪鸡.1000", "蛇猪鸡。1000"] {
            let out = conv(raw);
            assert_eq!(
                lines(&out),
                vec!["澳 特码 蛇,猪,鸡 各数 1000"],
                "raw={raw} {:?}",
                out.reasons
            );
            assert_eq!(out.total_stake, 12000.0, "raw={raw}");
            assert!(out.doubtful, "raw={raw} {:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("无法确定")),
                "raw={raw} {:?}",
                out.reasons
            );
        }

        // 写了显式标记（各 / 包 / 共）后读法明确，不再因为这条规则存疑。
        for raw in ["蛇猪鸡各1000", "蛇猪鸡包1000", "蛇猪鸡共1000"] {
            let out = conv(raw);
            assert!(
                !out.reasons.iter().any(|r| r.contains("无法确定")),
                "raw={raw} {:?}",
                out.reasons
            );
        }
    }

    #[test]
    fn multi_amount_number_lines_inherit_paragraph_play() {
        let expected = vec![
            "澳 三中三 10,11,12 各组 1",
            "澳 三中三 13,14,15 各组 2",
        ];
        // 玩法在段尾（不带金额）：两行号码各写了金额，都归这个玩法。
        let out = conv("10,11,12各1\n13,14,15各2\n三中三");
        assert_eq!(lines(&out), expected, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 玩法+金额在段尾：同样两行都归这个玩法，各用本行自己的金额。
        let out = conv("10,11,12各1\n13,14,15各2\n三中三各1");
        assert_eq!(lines(&out), expected, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 玩法在段首时本来就按整段继承，结果保持一致。
        let out = conv("三中三\n10,11,12各1\n13,14,15各2");
        assert_eq!(lines(&out), expected, "{:?}", out.reasons);
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 三行号码同样全部继承段尾玩法。
        let out = conv("10,11,12各1\n13,14,15各2\n16,17,18各3\n三中三");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 10,11,12 各组 1",
                "澳 三中三 13,14,15 各组 2",
                "澳 三中三 16,17,18 各组 3",
            ],
            "{:?}",
            out.reasons
        );
        assert!(!out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn play_header_before_numbers_shares_forward_amount() {
        // 玩法头写在一行、号码在下一行；第一个玩法没写金额时，取后面
        // 最近一个写了金额的玩法（二中二各2）的金额。
        let out = conv("复三中，二中各2，特碰各1\n10x46x21x14x32x23");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 10,46,21,14,32,23 各组 2",
                "澳 二中二 10,46,21,14,32,23 各组 2",
                "澳 特碰 10,46,21,14,32,23 各组 1",
            ]
        );
        // 玩法+金额写在号码前面，仍按既有规则标「落单」存疑，提示人工确认配对。
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("落单")),
            "{:?}",
            out.reasons
        );
        assert!(!out.invalid, "{:?}", out.reasons);

        // 实际界面会先应用默认替换词（`复三 → 三中三`），结果必须一致。
        let out = convert_with_replacements(
            "复三中，二中各2，特碰各1\n10x46x21x14x32x23",
            &KeywordSettings::default(),
            &crate::replacements::default_rules(),
        );
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 10,46,21,14,32,23 各组 2",
                "澳 二中二 10,46,21,14,32,23 各组 2",
                "澳 特碰 10,46,21,14,32,23 各组 1",
            ],
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn zodiac_trios_with_trailing_play_become_drag_lines() {
        // 逗号分隔的每一组是三个相邻生肖；后面的「三中三各1」同时给三组
        // 玩法与金额。每组各自按拖注输出，保留生肖写法，不展开成号码。
        let out = conv("蛇猪鸡，虎鸡鼠，马鸡猪，三中三各1");
        assert_eq!(
            lines(&out),
            vec![
                "澳 三中三 蛇拖猪拖鸡 各组 1",
                "澳 三中三 虎拖鸡拖鼠 各组 1",
                "澳 三中三 马拖鸡拖猪 各组 1",
            ]
        );
        // 自动按生肖分组插「拖」也是一种「多组 vs 复式」判断，需要人工确认。
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn leading_region_glued_to_numbers_is_not_doubtful() {
        // 行首多字彩种紧贴号码（香港33…）是正常写法，不能被子词「港33」误判。
        let out = conv("香港33-34-35各66");
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(lines(&out), vec!["港 特码 33,34,35 各数 66"]);

        // 同段多行，后面不再出现彩种词 → 沿用香港。
        let out = conv("香港33-34-35各66\n36-37-38各66");
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(
            lines(&out),
            vec![
                "港 特码 33,34,35 各数 66",
                "港 特码 36,37,38 各数 66",
            ]
        );
    }

    #[test]
    fn glued_region_with_later_paragraph_inherits_region() {
        // 彩种紧贴号码、本行有金额、后面没再写彩种词：后一段明确沿用香港，不存疑。
        let out = conv("香港33-34-35各66\n\n36-37-38各66");
        assert!(!out.doubtful, "{:?}", out.reasons);
        assert_eq!(
            lines(&out),
            vec![
                "港 特码 33,34,35 各数 66",
                "港 特码 36,37,38 各数 66",
            ]
        );

        // 后面又写了别的彩种词 → 仍按原规则存疑。
        let out = conv("香港33-34-35各66\n\n澳门36-37-38各66\n\n40-41-42各66");
        assert!(out.doubtful, "{:?}", out.reasons);

        // 彩种单独成段（没有紧贴号码）仍是原来的存疑规则。
        let out = conv("香港\n33-34-35各66\n\n36-37-38各66");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("没有写彩种")),
            "{:?}",
            out.reasons
        );

        // 紧贴行没写金额关键词 → 不触发免存疑。
        let out = conv("香港33-34-35\n\n36-37-38各66");
        assert!(out.doubtful, "{:?}", out.reasons);
    }

    #[test]
    fn trailing_number_after_stake_is_doubtful() {
        // 金额后面又跟一个行末数字：可能是追加的号码，也可能是整张总金额。
        for raw in [
            "34✘36✘31✘47✘42✘39三中三一组1#（20）",
            "34✘36✘31✘47✘42✘39三中三一组1#20",
            "34✘36✘31✘47✘42✘39三中三一组1（20）",
            "三中三 1,2,3各10 20",
        ] {
            let out = conv(raw);
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons
                    .iter()
                    .any(|r| r.contains("行末数字") && r.contains("20")),
                "{raw}: {:?}",
                out.reasons
            );
        }
        // 没有金额后多余数字，不触发「行末数字」存疑。
        // （`✘` 不是配置里的分隔符，会单独按未知符号存疑，不影响这条规则。）
        let out = conv("34✘36✘31✘47✘42✘39三中三一组1");
        assert!(
            !out.reasons.iter().any(|r| r.contains("行末数字")),
            "{:?}",
            out.reasons
        );
        // 金额写在号码前面（各包1000 蛇猪鸡）：后面的数字是号码，不触发。
        assert!(!conv("特码 各包1000 蛇猪鸡").doubtful);
        // 数字紧贴「尾」是号码写法，不是裸数字（可能有别的分隔符存疑，
        // 但不能是「行末数字」这条）。
        let out = conv("三中三 1,2,3各10 4尾");
        assert!(
            !out.reasons.iter().any(|r| r.contains("行末数字")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn block_separator_symbol_is_doubtful() {
        // 只要某个符号被当成分块符，就存疑并点名这个符号。
        for (raw, sym) in [
            ("三中三 1,2,3各10。二中二 4,5各5", "。"),
            ("三中三 1,2,3各10！二中二 4,5各5", "！"),
            ("三中三 1,2,3各10---二中二 4,5各5", "连续横线"),
            ("三中三19.24.46二10，二中二10.20二5", "，"),
        ] {
            let out = conv(raw);
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons
                    .iter()
                    .any(|r| r.contains("分块符") && r.contains(sym)),
                "{raw}: {:?}",
                out.reasons
            );
        }
        // 点号只是数字之间的号码分隔符时，不算分块符。
        assert!(!conv("三中三 1.2.3各10").doubtful);
    }

    #[test]
    fn xiaoma_buy_amount_with_extra_numbers_is_doubtful() {
        // 「买」+ 刚好一注的最少号码数：读法明确，不因本条规则存疑。
        for raw in [
            "8.48.37三中三买20",
            "澳门二中二26.42买5米",
            "三中二 1,2,3 买10",
        ] {
            let out = conv(raw);
            assert!(!out.doubtful, "{raw}: {:?}", out.reasons);
        }
        // 「买」+ 复式（超过最少号码数）：买 N 是每注还是总额不确定 → 存疑。
        for raw in [
            "三中三 1,2,3,4 买10",
            "二中二 1,2,3 买5",
            "特碰 1,2,3 买5",
        ] {
            let out = conv(raw);
            assert!(out.doubtful, "{raw}: {:?}", out.reasons);
            assert!(
                out.reasons.iter().any(|r| r.contains("买")),
                "{raw}: {:?}",
                out.reasons
            );
        }
        // 不是「买」的金额标记（各 / 每组）不触发这条规则。
        assert!(!conv("三中三 1,2,3,4 各10").doubtful);

        // 同一行里的多组号码也按整行号码数判断。
        assert!(conv("三中三 1,2,3 4,5,6 买10").doubtful);

        // 「买」写在玩法头行、号码在下一行，也要按号码个数判断。
        let out = conv("三中三 买10\n1,2,3,4");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("买")),
            "{:?}",
            out.reasons
        );
    }

    #[test]
    fn chinese_numeral_omitted_units() {
        // 口语省略低位单位：两百一 = 210、一百二 = 120、三千五 = 3500。
        for (raw, want) in [
            ("两百一", 210.0),
            ("二百一", 210.0),
            ("一百二", 120.0),
            ("三千五", 3500.0),
            ("一万二", 12000.0),
            ("两千三百五", 2350.0),
            ("一百零二", 102.0),
            ("一百二十三", 123.0),
            ("两百一十", 210.0),
            ("五十", 50.0),
            ("一千零五", 1005.0),
        ] {
            assert_eq!(cn_to_num(raw), Some(want), "{raw}");
        }
    }

    #[test]
    fn chinese_numeral_stake_is_doubtful() {
        // 中文数字金额一律存疑；口语省略单位 `两百一` 按 210 换算。
        let out = conv("29,41各两百一，共420");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("中文数字")),
            "{:?}",
            out.reasons
        );
        assert_eq!(out.total_stake, 420.0);
        // 换算和行内「共420」一致 → 不再报总额不一致。
        assert!(
            !out.reasons.iter().any(|r| r.contains("总结金额")),
            "{:?}",
            out.reasons
        );

        // 同样的写法换成阿拉伯数字且总额一致 → 不存疑。
        let out = conv("29,41各210，共420");
        assert!(!out.doubtful, "{:?}", out.reasons);

        // 行内总结金额与明细不一致 → 存疑。
        let out = conv("29,41各210，共400");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("总结金额 400")),
            "{:?}",
            out.reasons
        );

        // 单独成行的「共」仍按原规则对账。
        let out = conv("29,41各210\n共400");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("总结金额 400")),
            "{:?}",
            out.reasons
        );

        // 中文数字金额没有写总额也要存疑（提示改用阿拉伯数字）。
        let out = conv("29,41各两百一");
        assert!(out.doubtful, "{:?}", out.reasons);
        assert!(
            out.reasons.iter().any(|r| r.contains("中文数字")),
            "{:?}",
            out.reasons
        );
    }
}
