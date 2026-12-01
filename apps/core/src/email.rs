//! The email templates: allowlisted ids, rendered in code.
//!
//! A notification names a **template id**, never body text. The alternative — a caller
//! supplying the message — turns the notification system into an open relay for whoever can
//! reach the API, which is exactly what a transactional mailer must not be.
//!
//! ## Why the templates are code
//!
//! Same reasoning as the role catalogue and the rule catalogue: a template that exists as
//! data but not as reviewed copy is a way to send a phishing mail from the platform's own
//! domain. Every template here is versioned in its id (`account-verify.v1`), so changing the
//! wording is a new id and a message queued yesterday still renders the template it was
//! queued for.
//!
//! ## Two parts, always
//!
//! Every message has a plain-text part. That is not a preference: a multipart alternative
//! measurably improves deliverability, and a text part is the one a person on a slow
//! connection can actually read.
//!
//! ## Values are escaped where they are used
//!
//! A display name or an address can contain `<`. The HTML part escapes every substituted
//! value; the text part does not need to. Doing it here rather than at the call site means a
//! new template cannot forget.

use serde_json::Value;

/// One rendered message.
#[derive(Debug, Clone)]
pub struct Message {
    /// The subject line. Never contains a token.
    pub subject: String,
    /// The plain-text part.
    pub text: String,
    /// The HTML part.
    pub html: String,
}

/// The templates this platform sends, and nothing else.
pub const TEMPLATES: &[&str] = &[
    "account-verify.v1",
    "account-welcome.v1",
    "password-reset.v1",
    "password-changed.v1",
    "email-change-confirm.v1",
    "email-change-notice.v1",
    // Operational, not account: an import finished. Added by X31, the first consumer — a
    // template is part of the consumer's work, not a thing to add later.
    "import-completed.v1",
];

/// The link templates, which carry a token. A notice never does: a security notice with a
/// clickable action in it is a phishing template with the platform's name on it.
pub const LINK_TEMPLATES: &[&str] = &[
    "account-verify.v1",
    "password-reset.v1",
    "email-change-confirm.v1",
    "email-change-notice.v1",
];

/// Whether a template id is one this platform sends.
#[must_use]
pub fn is_known(template: &str) -> bool {
    TEMPLATES.contains(&template)
}

/// Why a template could not be rendered.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// The id is not in the catalogue.
    #[error("`{0}` is not a template this platform sends")]
    Unknown(String),
    /// A value the template needs is absent.
    #[error("`{template}` needs `{field}`")]
    Missing {
        /// The template.
        template: String,
        /// The payload key.
        field: &'static str,
    },
}

impl RenderError {
    fn missing(template: &str, field: &'static str) -> Self {
        Self::Missing {
            template: template.to_string(),
            field,
        }
    }
}

/// Renders `template` with `payload`.
///
/// `base_url` is the participant application's origin; links are built from it rather than
/// from the request, so a mail sent by a job carries the same link as one sent by a
/// handler.
pub fn render(template: &str, payload: &Value, base_url: &str) -> Result<Message, RenderError> {
    let base = base_url.trim_end_matches('/');
    let field = |name: &'static str| -> Result<String, RenderError> {
        payload
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| RenderError::missing(template, name))
    };

    let message = match template {
        "account-verify.v1" => {
            let name = field("displayName")?;
            let link = format!("{base}/verify?token={}", field("token")?);
            Message {
                subject: "Confirm your MyOTA address".to_string(),
                text: format!(
                    "Hello {name},\n\n\
                     Confirm your address to finish setting up your MyOTA account:\n\n\
                     {link}\n\n\
                     The link works for 24 hours. If you did not ask for this, ignore this \
                     message and nothing happens.\n"
                ),
                html: format!(
                    "<p>Hello {},</p>\
                     <p>Confirm your address to finish setting up your MyOTA account:</p>\
                     <p><a href=\"{}\">Confirm my address</a></p>\
                     <p>The link works for 24 hours. If you did not ask for this, ignore this \
                     message and nothing happens.</p>",
                    escape(&name),
                    escape(&link)
                ),
            }
        }
        "import-completed.v1" => {
            // No link: an operator's notice is a status, and a notice with a clickable action is
            // a phishing template with the platform's name on it (the rule above).
            let run_id = field("runId")?;
            let status = field("status")?;
            let counts = |key: &'static str| -> String {
                payload
                    .get(key)
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .to_string()
            };
            let summary = format!(
                "staged {} ({} valid, {} refused), {} merged, {} new",
                counts("total"),
                counts("valid"),
                counts("invalid"),
                counts("merged"),
                counts("new"),
            );
            // A count in the subject only when there is one: "MyOTA import failed: 0" reads
            // like a number that matters, and for a failed run it does not.
            let subject = if counts("valid") == "0" {
                format!("MyOTA import {status}")
            } else {
                format!("MyOTA import {status}: {} places", counts("valid"))
            };
            Message {
                subject,
                text: format!(
                    "An import into the catalogue finished with status {status}.\n\n\
                     Run: {run_id}\n\
                     {summary}\n\n\
                     The review queue is in the administration console, under Geodata.\n"
                ),
                html: format!(
                    "<p>An import into the catalogue finished with status <strong>{}</strong>.</p>\
                     <p>Run: <code>{}</code><br>{}.</p>\
                     <p>The review queue is in the administration console, under Geodata.</p>",
                    escape(&status),
                    escape(&run_id),
                    escape(&summary)
                ),
            }
        }
        "account-welcome.v1" => {
            let name = field("displayName")?;
            Message {
                subject: "Welcome to MyOTA".to_string(),
                text: format!(
                    "Hello {name},\n\n\
                     Your address is confirmed and your account is active. Sign in at \
                     {base}/login when you are ready.\n\n\
                     Add your callsign in your account settings; a reviewer will check it \
                     before you can activate a place.\n"
                ),
                html: format!(
                    "<p>Hello {},</p>\
                     <p>Your address is confirmed and your account is active. \
                     <a href=\"{base}/login\">Sign in</a> when you are ready.</p>\
                     <p>Add your callsign in your account settings; a reviewer will check it \
                     before you can activate a place.</p>",
                    escape(&name)
                ),
            }
        }
        "password-reset.v1" => {
            let name = field("displayName")?;
            let link = format!("{base}/reset?token={}", field("token")?);
            Message {
                subject: "Reset your MyOTA password".to_string(),
                text: format!(
                    "Hello {name},\n\n\
                     Someone asked to reset the password for this address. Choose a new one \
                     here:\n\n{link}\n\n\
                     The link works for 2 hours. Resetting signs you out everywhere. If this \
                     was not you, ignore it; your current password still works.\n"
                ),
                html: format!(
                    "<p>Hello {},</p>\
                     <p>Someone asked to reset the password for this address. \
                     <a href=\"{}\">Choose a new password</a>.</p>\
                     <p>The link works for 2 hours. Resetting signs you out everywhere. If this \
                     was not you, ignore it; your current password still works.</p>",
                    escape(&name),
                    escape(&link)
                ),
            }
        }
        "password-changed.v1" => {
            let name = field("displayName")?;
            Message {
                subject: "Your MyOTA password was changed".to_string(),
                text: format!(
                    "Hello {name},\n\n\
                     Your password was changed and every session was signed out. If you did \
                     not do this, reset your password now at {base}/recover.\n"
                ),
                html: format!(
                    "<p>Hello {},</p>\
                     <p>Your password was changed and every session was signed out.</p>\
                     <p>If you did not do this, <a href=\"{base}/recover\">reset your \
                     password</a> now.</p>",
                    escape(&name)
                ),
            }
        }
        "email-change-confirm.v1" => {
            let name = field("displayName")?;
            let link = format!("{base}/email/confirm?token={}", field("token")?);
            Message {
                subject: "Confirm your new MyOTA address".to_string(),
                text: format!(
                    "Hello {name},\n\n\
                     Confirm that this address should become the address on your MyOTA \
                     account:\n\n{link}\n\n\
                     The link works for 2 hours. Until you confirm, the account keeps its old \
                     address.\n"
                ),
                html: format!(
                    "<p>Hello {},</p>\
                     <p>Confirm that this address should become the address on your MyOTA \
                     account:</p>\
                     <p><a href=\"{}\">Confirm the new address</a></p>\
                     <p>The link works for 2 hours. Until you confirm, the account keeps its \
                     old address.</p>",
                    escape(&name),
                    escape(&link)
                ),
            }
        }
        "email-change-notice.v1" => {
            let name = field("displayName")?;
            let new_email = field("newEmail")?;
            let link = format!("{base}/email/revert?token={}", field("token")?);
            Message {
                subject: "The address on your MyOTA account is changing".to_string(),
                text: format!(
                    "Hello {name},\n\n\
                     Someone asked to move your MyOTA account to {new_email}. If that was you, \
                     nothing further is needed; the change takes effect when the new address is \
                     confirmed. If it was not you, cancel it here:\n\n{link}\n\n\
                     The link works for 2 hours.\n"
                ),
                html: format!(
                    "<p>Hello {},</p>\
                     <p>Someone asked to move your MyOTA account to {}.</p>\
                     <p>If that was you, nothing further is needed; the change takes effect when \
                     the new address is confirmed. If it was not you, \
                     <a href=\"{}\">cancel the change</a>.</p>\
                     <p>The link works for 2 hours.</p>",
                    escape(&name),
                    escape(&new_email),
                    escape(&link)
                ),
            }
        }
        other => return Err(RenderError::Unknown(other.to_string())),
    };
    Ok(message)
}

/// Escapes the five characters that end an HTML text node or an attribute.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BASE: &str = "https://myota-test.ea7klk.es";

    fn payload() -> Value {
        // Every variable any template names, because the first test renders all of them with
        // this one object: a template needing a value not here fails that test, which is the
        // point — a new template has to say what it needs.
        json!({
            "displayName": "Ada",
            "token": "0123456789abcdef0123456789abcdef",
            "newEmail": "ada.new@example.org",
            "runId": "7a3e9c25-4b1d-4f80-9c6a-2e8b5d1f3a74",
            "status": "published",
            "total": 102,
            "valid": 90,
            "invalid": 12,
            "merged": 20,
            "new": 70,
        })
    }

    #[test]
    fn every_template_renders_with_the_values_it_names() {
        for template in TEMPLATES {
            let message = render(template, &payload(), BASE)
                .unwrap_or_else(|error| panic!("{template}: {error}"));
            assert!(!message.subject.is_empty(), "{template}");
            assert!(message.text.len() > 40, "{template}");
            assert!(message.html.len() > 40, "{template}");
        }
    }

    #[test]
    fn the_link_templates_carry_a_link_and_the_notices_do_not() {
        for template in LINK_TEMPLATES {
            let message = render(template, &payload(), BASE).expect("renders");
            assert!(
                message.text.contains("token=0123456789abcdef"),
                "{template} should carry the token"
            );
        }
        let changed = render("password-changed.v1", &payload(), BASE).expect("renders");
        assert!(
            !changed.text.contains("token=") && !changed.html.contains("token="),
            "a security notice never carries an action"
        );
        // The operational notice too: an import report with a clickable link would be a
        // phishing template with the platform's name on it, the same rule.
        let import = render("import-completed.v1", &payload(), BASE).expect("renders");
        assert!(
            !import.text.contains("http") && !import.html.contains("href"),
            "an import notice carries no action"
        );
    }

    #[test]
    fn an_unknown_template_is_refused() {
        let error = render("account-verify.v2", &payload(), BASE).expect_err("refused");
        assert!(matches!(error, RenderError::Unknown(_)), "{error}");
    }

    #[test]
    fn a_missing_value_names_the_field() {
        let error = render("account-verify.v1", &json!({ "displayName": "Ada" }), BASE)
            .expect_err("refused");
        assert!(error.to_string().contains("token"), "{error}");
    }

    #[test]
    fn a_display_name_is_escaped_in_the_html_part_only() {
        let message = render(
            "account-welcome.v1",
            &json!({ "displayName": "<script>alert(1)</script>" }),
            BASE,
        )
        .expect("renders");
        assert!(message.html.contains("&lt;script&gt;"), "{}", message.html);
        assert!(!message.html.contains("<script>"), "{}", message.html);
        // Text is not HTML; escaping it would show the entities to the reader.
        assert!(message.text.contains("<script>"), "{}", message.text);
    }

    #[test]
    fn the_base_urls_trailing_slash_does_not_double() {
        let message =
            render("account-verify.v1", &payload(), "https://example.org/").expect("renders");
        assert!(
            message.text.contains("https://example.org/verify?token="),
            "{}",
            message.text
        );
        assert!(!message.text.contains("//verify"), "{}", message.text);
    }
}
