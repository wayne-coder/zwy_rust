//! 小码「预警规则」。
//!
//! 每个类型（三中三 / 二中二 / 三中二 / 特碰）可以加若干条规则：
//! 号码个数 ≥ N 且每组金额 > M 时，主页「注单消息」这条注单的状态显示「预警」（橙色）。
//! 号码个数与风险页同一口径（`covered_numbers`），每组金额 = 这一行总额 ÷ 注数。
//!
//! 文本格式（一行一条，制表符分隔）：
//!
//! ```text
//! wxv-xm-alert	1
//! 三中三	8	5
//! ```

use std::path::PathBuf;

use crate::convert::ConvertOutput;

/// 弹窗里的四个类型页，顺序即页签顺序。
pub const PLAYS: [&str; 4] = ["三中三", "二中二", "三中二", "特碰"];

const MAGIC: &str = "wxv-xm-alert\t1";

#[derive(Clone, Debug, PartialEq)]
pub struct AlertRule {
    pub play: String,
    /// 号码个数达到这个数就算「多」
    pub max_numbers: u32,
    /// 每组金额超过这个数就算「大」
    pub max_per: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Store {
    pub rules: Vec<AlertRule>,
}

impl Store {
    fn path() -> PathBuf {
        crate::app_data::path("xiaoma_alerts.txt")
    }

    pub fn load() -> Self {
        let Some(text) = crate::app_data::read_text(&Self::path()) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn save(&self) {
        crate::app_data::save_text(&Self::path(), &self.serialize());
    }

    pub fn serialize(&self) -> String {
        let mut out = String::from(MAGIC);
        out.push('\n');
        for rule in &self.rules {
            out.push_str(&rule.play);
            out.push('\t');
            out.push_str(&rule.max_numbers.to_string());
            out.push('\t');
            out.push_str(&format!("{}", rule.max_per));
            out.push('\n');
        }
        out
    }

    pub fn parse(text: &str) -> Self {
        if !text.starts_with(MAGIC) {
            return Self::default();
        }
        let mut rules = Vec::new();
        for line in text.lines().skip(1) {
            let mut parts = line.split('\t');
            let (Some(play), Some(numbers), Some(per)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if !PLAYS.contains(&play) {
                continue;
            }
            let (Ok(max_numbers), Ok(max_per)) =
                (numbers.trim().parse::<u32>(), per.trim().parse::<f64>())
            else {
                continue;
            };
            if max_numbers == 0 || !(max_per > 0.0) {
                continue;
            }
            rules.push(AlertRule {
                play: play.to_string(),
                max_numbers,
                max_per,
            });
        }
        Self { rules }
    }

    /// 某个类型下的规则条数。
    pub fn rules_of(&self, play: &str) -> usize {
        self.rules.iter().filter(|r| r.play == play).count()
    }

    /// 这条注单是否命中任一规则。
    pub fn triggered(&self, conv: &ConvertOutput) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        conv.bets.iter().any(|bet| {
            let per = bet.amount / bet.bets.max(1.0);
            let numbers = crate::risk::covered_numbers(&bet.content).len() as u32;
            self.rules
                .iter()
                .any(|r| r.play == bet.play && numbers >= r.max_numbers && per > r.max_per)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::BetItem;

    fn bet(play: &str, content: &str, amount: f64, bets: f64) -> BetItem {
        BetItem {
            line: String::new(),
            lottery: "澳门".to_string(),
            play: play.to_string(),
            content: content.to_string(),
            stake: String::new(),
            bets,
            amount,
            attr_total: false,
            validate_content: None,
        }
    }

    fn conv(bets: Vec<BetItem>) -> ConvertOutput {
        ConvertOutput {
            bets,
            ..Default::default()
        }
    }

    #[test]
    fn roundtrip_keeps_rules() {
        let store = Store {
            rules: vec![
                AlertRule {
                    play: "三中三".to_string(),
                    max_numbers: 8,
                    max_per: 5.0,
                },
                AlertRule {
                    play: "特碰".to_string(),
                    max_numbers: 6,
                    max_per: 2.5,
                },
            ],
        };
        assert_eq!(Store::parse(&store.serialize()), store);
    }

    #[test]
    fn parse_skips_unknown_play_and_bad_numbers() {
        let text = "wxv-xm-alert\t1\n三中三\t8\t5\n不存在\t8\t5\n二中二\t0\t5\n特碰\tx\t5\n";
        let store = Store::parse(text);
        assert_eq!(store.rules.len(), 1);
        assert_eq!(store.rules[0].play, "三中三");
    }

    /// 号码够多且每组金额超过上限才预警；两个条件缺一不报。
    #[test]
    fn triggers_only_when_both_limits_are_exceeded() {
        let store = Store {
            rules: vec![AlertRule {
                play: "三中三".to_string(),
                max_numbers: 8,
                max_per: 5.0,
            }],
        };
        // 8 个号、56 组、总 560 → 每组 10 > 5：预警。
        assert!(store.triggered(&conv(vec![bet(
            "三中三",
            "01,02,03,04,05,06,07,08",
            560.0,
            56.0
        )])));
        // 7 个号不够多：不报。
        assert!(!store.triggered(&conv(vec![bet(
            "三中三",
            "01,02,03,04,05,06,07",
            350.0,
            35.0
        )])));
        // 8 个号但每组 5（没有超过）：不报。
        assert!(!store.triggered(&conv(vec![bet(
            "三中三",
            "01,02,03,04,05,06,07,08",
            280.0,
            56.0
        )])));
        // 别的玩法不报。
        assert!(!store.triggered(&conv(vec![bet(
            "二中二",
            "01,02,03,04,05,06,07,08",
            560.0,
            28.0
        )])));
    }
}
