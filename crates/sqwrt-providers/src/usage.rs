//! What a signed-in account's plan says is used of its limits, as the
//! vendor's own client shows it: Claude Code's `/usage`, Copilot's quota,
//! the Antigravity model quotas, Kiro's credits. Each vendor's module asks
//! in its own way; the answer is the same shape for all.

use serde_json::Value;
use sqwrt_llm::LlmError;

/// An account's limits, as its vendor answered.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    /// The plan, when the answer names it.
    pub plan: Option<String>,
    pub limits: Vec<Limit>,
}

/// One limit of a plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Limit {
    /// What it limits: `5-hour session`, `Weekly · Opus`, `Gemini models`.
    pub name: String,
    /// How much of it is used, in percent.
    pub used: f64,
    /// Unix seconds when it starts over, or for one that `ends`, when it is
    /// gone; when the vendor says.
    pub resets_at: Option<u64>,
    /// It does not start over: a bonus or a trial that runs out.
    pub ends: bool,
    /// The amount in the vendor's units: `120 of 300 left`.
    pub note: Option<String>,
    /// What shares it, when it is shared: the models of one quota.
    pub shared: Vec<String>,
}

impl Limit {
    pub(crate) fn new(name: impl Into<String>, used: f64, resets_at: Option<u64>) -> Self {
        Self { name: name.into(), used: used.clamp(0.0, 100.0), resets_at, ends: false, note: None, shared: Vec::new() }
    }

    /// One that is gone at `resets_at` rather than starting over.
    pub(crate) fn ending(mut self) -> Self {
        self.ends = true;
        self
    }

    pub(crate) fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// A request's answer as JSON: a usage request's, a model list's.
pub(crate) async fn fetch(rb: reqwest::RequestBuilder) -> Result<Value, LlmError> {
    fetch_with(rb, |_| None).await
}

/// The same, with what `explain` makes of a refusal in place of its body
/// when it knows the error.
pub(crate) async fn fetch_with(rb: reqwest::RequestBuilder, explain: fn(&str) -> Option<String>) -> Result<Value, LlmError> {
    let resp = crate::send(rb, "").await.map_err(|e| LlmError::Transport(e.to_string()))?;
    let status = resp.status();
    let text = crate::text(resp).await.map_err(|e| LlmError::Transport(e.to_string()))?;
    if !status.is_success() {
        let body = explain(&text).unwrap_or_else(|| text.chars().take(300).collect());
        return Err(LlmError::Api { status: status.as_u16(), body });
    }
    serde_json::from_str(&text).map_err(|_| LlmError::Decode(format!("not JSON: {}", text.chars().take(200).collect::<String>())))
}

/// A number, also when it is sent as a string, as some vendors do.
pub(crate) fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite())
}

/// An RFC 3339 time in Unix seconds, in UTC or with an offset.
pub(crate) fn time(s: &str) -> Option<u64> {
    let s = s.trim();
    let (_, clock) = s.split_once('T')?;
    // The offset is whatever follows the seconds: `Z`, `+02:00`, `-05:30`.
    let at = clock.rfind(['+', '-']).filter(|_| !clock.ends_with('Z'));
    let (utc, offset) = match at {
        Some(i) => {
            let (sign, rest) = clock[i..].split_at(1);
            let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
            let secs = h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
            (format!("{}Z", &s[..s.len() - clock.len() + i]), if sign == "+" { secs } else { -secs })
        }
        None if s.ends_with('Z') => (s.to_owned(), 0),
        None => (format!("{s}Z"), 0),
    };
    u64::try_from(crate::oauth::unix_time(&utc)? as i64 - offset).ok()
}

/// `950`, `3,733.9`, `10,000`: as much as is worth reading of an amount.
pub fn amount(n: f64) -> String {
    let tenths = (n.abs() * 10.0).round() as u64;
    let whole = (tenths / 10).to_string();
    let mut out = String::from(if n < 0.0 && tenths > 0 { "-" } else { "" });
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    match tenths % 10 {
        0 => out,
        d => format!("{out}.{d}"),
    }
}

/// `KIRO POWER` and `business`, as a user reads them: `Kiro Power`, `Business`.
pub(crate) fn titlecase(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c == '_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or_else(String::new, |first| format!("{}{}", first.to_uppercase(), c.as_str().to_lowercase()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_with_and_without_an_offset() {
        assert_eq!(time("2026-12-01T00:00:00Z"), Some(1_796_083_200));
        assert_eq!(time("2026-12-01T00:00:00.716839300Z"), Some(1_796_083_200));
        assert_eq!(time("2026-12-01T02:00:00+02:00"), Some(1_796_083_200));
        assert_eq!(time("2026-11-30T19:00:00-05:00"), Some(1_796_083_200));
        assert_eq!(time("2026-12-01T00:00:00+00:00"), Some(1_796_083_200));
        assert_eq!(time("tomorrow"), None);
    }

    #[test]
    fn amounts_and_names_read_plainly() {
        assert_eq!([950.0, 3733.89, 10_000.0, 1_234_567.0, 0.04].map(amount), ["950", "3,733.9", "10,000", "1,234,567", "0"]);
        assert_eq!(titlecase("KIRO POWER"), "Kiro Power");
        assert_eq!(titlecase("pro_plus"), "Pro Plus");
        assert_eq!((number(&"214".into()), number(&Value::Null)), (Some(214.0), None));
    }
}
