//! Connection environment label (badges, PROD policy). Port of `legacy/web/src/lib/domain/environment.ts`.

use crate::connuri::string_enum;
use regex::Regex;
use std::sync::LazyLock;

string_enum!(
    /// Connection environment; `Unset` is the persisted `""` (unlabeled).
    #[derive(Default)]
    Environment { #[default] Unset => "", Dev => "dev", Staging => "staging", Prod => "prod" }
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Danger,
    Warn,
    Ok,
}

/// Badge text and tone of an environment (TS `ENV_META[env]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvMeta {
    pub short: &'static str,
    pub tone: Option<Tone>,
}

impl Environment {
    pub const ALL: [Environment; 4] = [Environment::Unset, Environment::Dev, Environment::Staging, Environment::Prod];

    pub fn meta(self) -> EnvMeta {
        match self {
            Environment::Unset => EnvMeta { short: "", tone: None },
            Environment::Dev => EnvMeta { short: "DEV", tone: Some(Tone::Ok) },
            Environment::Staging => EnvMeta { short: "STG", tone: Some(Tone::Warn) },
            Environment::Prod => EnvMeta { short: "PROD", tone: Some(Tone::Danger) },
        }
    }
}

const PROD: &[&str] = &["prod", "production"];
const STAGING: &[&str] = &["stag", "staging", "uat", "preprod"];
const DEV: &[&str] = &["dev", "local", "localhost"];
static LOOPBACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|[^0-9.])127\.0\.0\.1($|[^0-9])").expect("static regex"));

/// Guess an environment from a connection label and host (whole-word, case-insensitive); prod
/// wins, no hint → `None`.
pub fn suggest_environment(label: &str, host: &str) -> Option<Environment> {
    let text = format!("{label} {host}").to_lowercase();
    let words: Vec<&str> = text.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit())).filter(|w| !w.is_empty()).collect();
    let any = |set: &[&str]| words.iter().any(|w| set.contains(w));
    if any(PROD) {
        return Some(Environment::Prod);
    }
    if any(STAGING) {
        return Some(Environment::Staging);
    }
    if any(DEV) || LOOPBACK.is_match(&text) {
        return Some(Environment::Dev);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use Environment::*;

    #[test]
    fn suggest_environment_cases() {
        for (label, host, want) in [
            ("Production", "db.example.com", Prod),
            ("orders-prod", "", Prod),
            ("x", "mongo.PROD.internal", Prod),
            ("staging", "", Staging),
            ("UAT cluster", "", Staging),
            ("preprod", "", Staging),
            ("x", "stag-db1.example.com", Staging),
            ("dev", "", Dev),
            ("x", "localhost", Dev),
            ("x", "127.0.0.1", Dev),
            ("x", "local.example.com", Dev),
        ] {
            assert_eq!(suggest_environment(label, host), Some(want), "{label} / {host}");
        }
    }
    #[test]
    fn prod_wins_over_staging_and_dev() {
        assert_eq!(suggest_environment("dev-prod", "localhost"), Some(Prod));
        assert_eq!(suggest_environment("staging", "prod.example.com"), Some(Prod));
    }
    #[test]
    fn matches_whole_words_only_nothing_is_none() {
        assert_eq!(suggest_environment("developer-tools", ""), None);
        assert_eq!(suggest_environment("analytics", "db.example.com"), None);
        assert_eq!(suggest_environment("", ""), None);
    }
    #[test]
    fn env_meta_covers_every_environment() {
        let got: Vec<(&str, EnvMeta)> = Environment::ALL.iter().map(|e| (e.as_str(), e.meta())).collect();
        assert_eq!(
            got,
            vec![
                ("", EnvMeta { short: "", tone: None }),
                ("dev", EnvMeta { short: "DEV", tone: Some(Tone::Ok) }),
                ("staging", EnvMeta { short: "STG", tone: Some(Tone::Warn) }),
                ("prod", EnvMeta { short: "PROD", tone: Some(Tone::Danger) }),
            ]
        );
    }
}
