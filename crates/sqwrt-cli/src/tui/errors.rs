//! Errors in one line. A provider that refuses answers with a page of
//! JSON; what matters in it is a status and a sentence.

use serde_json::Value;

/// As long as the sentence of an error gets.
const MAX: usize = 240;

/// The line for an error that carries JSON: what stands before the JSON,
/// the status it names and its message, as in
/// `api error 403: {"error": {"status": "DENIED", "message": "Not you."}}`
/// → `403 DENIED: Not you.` None when there is no JSON in it that says.
pub fn of_json(text: &str) -> Option<String> {
    let start = text.find(['{', '['])?;
    let value = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>().next()?.ok()?;
    // Some wrap the one error in a list.
    let value = match value {
        Value::Array(mut list) if !list.is_empty() => list.swap_remove(0),
        other => other,
    };
    let error = value.get("error").unwrap_or(&value);
    let word = |v: &Value, keys: &[&str]| keys.iter().find_map(|k| v.get(k)?.as_str().filter(|s| !s.is_empty()).map(str::to_owned));
    let status = word(error, &["status", "type", "code"]);
    let message = error.as_str().map(str::to_owned).or_else(|| word(error, &["message", "detail"])).or_else(|| word(&value, &["message", "detail"]))?;
    let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let message = match message.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &message[..cut]),
        None => message,
    };
    // `api error 403:` reads `403`.
    let before = text[..start].trim().trim_end_matches(':').replace("api error ", "");
    let mut line = before;
    for part in [status, Some(message)].into_iter().flatten() {
        if !line.is_empty() {
            line.push_str(if line.ends_with(|c: char| c.is_ascii_digit()) { " " } else { ": " });
        }
        line.push_str(&part);
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_json_reads_as_its_status_and_message() {
        let google = "api error 403: {\n  \"error\": {\n    \"code\": 403,\n    \"message\": \"This account\\n is not allowed.\",\n    \"status\": \"TOS_VIOLATION\"\n  }\n}\n";
        assert_eq!(of_json(google).as_deref(), Some("403 TOS_VIOLATION: This account is not allowed."));
        let openai = r#"api error 429: {"error":{"message":"Rate limit reached","type":"rate_limit_error","code":null}}"#;
        assert_eq!(of_json(openai).as_deref(), Some("429 rate_limit_error: Rate limit reached"));
        let listed = r#"api error 400: [{"error":{"message":"Bad request"}}]"#;
        assert_eq!(of_json(listed).as_deref(), Some("400 Bad request"));
        // What is said before the JSON stays; what comes after it is in the full text.
        let retry = r#"connection dropped · retrying 2/5 · api error 503: {"error":"overloaded"} and more"#;
        assert_eq!(of_json(retry).as_deref(), Some("connection dropped · retrying 2/5 · 503 overloaded"));
        assert_eq!(of_json(r#"{"detail":"Server not found"}"#).as_deref(), Some("Server not found"));

        assert_eq!(of_json("exit 101: error[E0425]: cannot find value `y`"), None, "a bracket is not JSON");
        assert_eq!(of_json(r#"{"ok":true}"#), None, "JSON that says nothing of an error");
        assert_eq!(of_json("plain words"), None);
    }
}
