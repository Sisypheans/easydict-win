//! English deinflection rules ported from Yomitan's `MultiLanguageTransformer`
//! (`deinflect_en.json`, the same asset bundled by the Android app).
//!
//! Breadth-first transformation with condition-bit gating; the original word
//! is excluded from the result, matching `Deinflector.kt`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

use serde_json::Value;

const RULES_JSON: &str = include_str!("../assets/deinflect_en.json");

const TYPE_SUFFIX: u8 = 0;
const TYPE_PREFIX: u8 = 1;
const TYPE_WHOLE: u8 = 2;

struct Rule {
    kind: u8,
    inflected: String,
    deinflected: String,
    conditions_in: u64,
    conditions_out: u64,
}

impl Rule {
    fn matches(&self, text: &str) -> bool {
        match self.kind {
            TYPE_SUFFIX => text.len() >= self.inflected.len() && text.ends_with(&self.inflected),
            TYPE_PREFIX => text.starts_with(&self.inflected),
            _ => text == self.inflected,
        }
    }

    fn deinflect(&self, text: &str) -> String {
        match self.kind {
            TYPE_SUFFIX => {
                let keep = text.len() - self.inflected.len();
                format!("{}{}", &text[..keep], self.deinflected)
            }
            TYPE_PREFIX => format!("{}{}", self.deinflected, &text[self.inflected.len()..]),
            _ => self.deinflected.clone(),
        }
    }
}

struct Rules {
    /// One group per transformation, matching the JSON's `transforms` array.
    transforms: Vec<Vec<Rule>>,
}

static RULES: OnceLock<Rules> = OnceLock::new();

fn rules() -> &'static Rules {
    RULES.get_or_init(|| Rules::parse(RULES_JSON).expect("bundled deinflect_en.json is valid"))
}

impl Rules {
    fn parse(raw: &str) -> Option<Self> {
        let json: Value = serde_json::from_str(raw).ok()?;
        let conditions = json.get("conditions")?.as_object()?;
        let mut flags: HashMap<String, u64> = HashMap::new();
        let mut next_flag = 0u32;
        fn resolve(
            key: &str,
            conditions: &serde_json::Map<String, Value>,
            flags: &mut HashMap<String, u64>,
            next_flag: &mut u32,
            stack: &mut HashSet<String>,
        ) -> u64 {
            if let Some(flag) = flags.get(key) {
                return *flag;
            }
            if !stack.insert(key.to_string()) {
                return 0;
            }
            let Some(condition) = conditions.get(key) else {
                return 0;
            };
            let value = match condition.get("subConditions").and_then(Value::as_array) {
                Some(subs) => subs
                    .iter()
                    .filter_map(Value::as_str)
                    .fold(0u64, |acc, sub| acc | resolve(sub, conditions, flags, next_flag, stack)),
                None => {
                    let flag = 1u64 << (*next_flag).min(63);
                    *next_flag = next_flag.saturating_add(1);
                    flag
                }
            };
            stack.remove(key);
            flags.insert(key.to_string(), value);
            value
        }
        let keys: Vec<String> = conditions.keys().cloned().collect();
        for key in &keys {
            let mut stack = HashSet::new();
            resolve(key, conditions, &mut flags, &mut next_flag, &mut stack);
        }

        let flags_of = |node: Option<&Value>| -> u64 {
            node.and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .fold(0u64, |acc, name| acc | flags.get(name).copied().unwrap_or(0))
                })
                .unwrap_or(0)
        };

        let transforms = json.get("transforms")?.as_array()?.iter().map(|transform| {
            transform
                .get("rules")
                .and_then(Value::as_array)
                .map(|rules| {
                    rules
                        .iter()
                        .filter_map(|rule| {
                            let kind = match rule.get("type").and_then(Value::as_str).unwrap_or("whole") {
                                "suffix" => TYPE_SUFFIX,
                                "prefix" => TYPE_PREFIX,
                                _ => TYPE_WHOLE,
                            };
                            Some(Rule {
                                kind,
                                inflected: rule.get("inflected")?.as_str()?.to_string(),
                                deinflected: rule
                                    .get("deinflected")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                conditions_in: flags_of(rule.get("conditionsIn")),
                                conditions_out: flags_of(rule.get("conditionsOut")),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        }).collect();
        Some(Self { transforms })
    }

    fn transform(&self, word: &str) -> Vec<String> {
        #[derive(Clone)]
        struct State {
            text: String,
            conditions: u64,
        }
        let mut out = Vec::new();
        let mut seen_out = HashSet::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(State { text: word.to_string(), conditions: 0 });
        visited.insert((word.to_string(), 0u64));
        let mut created = 0usize;
        while let Some(state) = queue.pop_front() {
            if created >= 256 {
                break;
            }
            for rules in &self.transforms {
                for rule in rules {
                    // `conditionsMatch(current, next)`: a first pass with no
                    // current conditions accepts every rule.
                    if state.conditions != 0 && (state.conditions & rule.conditions_in) == 0 {
                        continue;
                    }
                    if !rule.matches(&state.text) {
                        continue;
                    }
                    let next = rule.deinflect(&state.text);
                    if next.is_empty() || next.chars().count() > 64 {
                        continue;
                    }
                    if !visited.insert((next.clone(), rule.conditions_out)) {
                        continue;
                    }
                    if next != word && seen_out.insert(next.clone()) {
                        out.push(next.clone());
                    }
                    queue.push_back(State { text: next, conditions: rule.conditions_out });
                    created += 1;
                    if created >= 256 {
                        break;
                    }
                }
                if created >= 256 {
                    break;
                }
            }
        }
        out
    }
}

/// Possible English lemmas for `word` (excluding the original word).
pub fn lemmas(word: &str) -> Vec<String> {
    let trimmed = word.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '-') {
        return Vec::new();
    }
    rules().transform(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deinflects_common_english_forms() {
        let running = lemmas("running");
        assert!(running.contains(&"run".to_string()), "got {running:?}");
        let studies = lemmas("studies");
        assert!(studies.contains(&"study".to_string()), "got {studies:?}");
        let walked = lemmas("walked");
        assert!(walked.contains(&"walk".to_string()), "got {walked:?}");
    }

    #[test]
    fn ignores_non_ascii_and_returns_no_original() {
        assert!(lemmas("食べる").is_empty());
        assert!(!lemmas("hello").contains(&"hello".to_string()));
    }
}