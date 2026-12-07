//! Presentation of the connection diagnosis steps returned by core (`diagnose_connection`).
//! Port of `legacy/web/src/lib/domain/connectionDiag.ts`.

use crate::connection_error::{classify_error, FriendlyError};
use serde::{Deserialize, Serialize};

/// One link of the connection chain, in the order core checks them. Same shape and JSON as
/// `lumio_core::services::diagnose::DiagStep` (the app copies the four fields across).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiagStep {
    pub step: String,
    pub ok: bool,
    pub ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribedStep {
    /// Message key of the step's name (`diag_step_<step>`).
    pub label_key: String,
    /// Localizable explanation of a failed step, when the error is a known one.
    pub friendly: Option<FriendlyError>,
    /// The (already redacted) detail text from the backend.
    pub detail: String,
}

pub fn describe_diag_step(s: &DiagStep) -> DescribedStep {
    let mut friendly = None;
    if !s.ok {
        friendly = classify_error(&s.detail);
        if friendly.is_none() && s.detail.to_lowercase().contains("timed out") {
            friendly = Some(FriendlyError::new("err_conn_unreachable"));
        }
    }
    DescribedStep { label_key: format!("diag_step_{}", s.step), friendly, detail: s.detail.clone() }
}

/// The step the diagnosis stopped at, or `None` when every step passed.
pub fn diagnosis_verdict(steps: &[DiagStep]) -> Option<&DiagStep> {
    steps.iter().find(|s| !s.ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(step: &str, ok: bool, detail: &str) -> DiagStep {
        DiagStep { step: step.into(), ok, ms: 3, detail: detail.into() }
    }

    #[test]
    fn labels_each_step_with_its_own_message_key() {
        assert_eq!(describe_diag_step(&step("tcp", true, "")).label_key, "diag_step_tcp");
        assert_eq!(describe_diag_step(&step("hello", true, "")).label_key, "diag_step_hello");
    }
    #[test]
    fn explains_a_failed_step_through_classify_error() {
        let d = describe_diag_step(&step("dns", false, "db.invalid: failed to lookup address information"));
        assert_eq!(d.friendly, Some(FriendlyError::new("err_conn_dns")));
    }
    #[test]
    fn explains_a_tcp_timeout_as_unreachable() {
        let d = describe_diag_step(&step("tcp", false, "db:27017: connection timed out after 5 s"));
        assert_eq!(d.friendly, Some(FriendlyError::new("err_conn_unreachable")));
    }
    #[test]
    fn keeps_the_raw_detail_and_gives_no_friendly_text_for_an_unrecognised_failure() {
        let d = describe_diag_step(&step("dns", false, "weird"));
        assert_eq!(d.friendly, None);
        assert_eq!(d.detail, "weird");
    }
    #[test]
    fn never_explains_a_passing_step() {
        assert_eq!(describe_diag_step(&step("dns", true, "connection refused")).friendly, None);
    }
    #[test]
    fn verdict_is_the_first_failed_step_or_none_when_all_pass() {
        assert_eq!(diagnosis_verdict(&[step("dns", true, ""), step("tcp", false, "")]).map(|s| s.step.as_str()), Some("tcp"));
        assert_eq!(diagnosis_verdict(&[step("dns", true, "")]), None);
        assert_eq!(diagnosis_verdict(&[]), None);
    }
}
