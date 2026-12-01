//! The second-factor methods this service accepts, in one list.
//!
//! The list is load-bearing, not documentation: [`ChallengeMethod::parse`] is the only
//! way a method name from a request becomes something the verifier matches on, and that
//! function can only return a variant of [`ChallengeMethod`]. A name outside the enum
//! cannot reach a verifier, so "the contract offers a button that fails" is a state the
//! code cannot be in — the contract is asserted equal to this list by the tests below.
//!
//! Passkeys are deliberately absent. ADR-0023 records the reasons and the four
//! preconditions; until they hold, the contract does not name `webauthn` and the
//! service does not offer it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChallengeMethod {
    /// A time-based code from an authenticator app.
    Totp,
    /// One of the ten single-use codes issued with the factor.
    RecoveryCode,
}

impl ChallengeMethod {
    /// Every method a challenge may name, and every method the challenge endpoint accepts.
    ///
    /// Adding a variant is a deliberate act with three consequences the compiler and the
    /// contract tests then enforce: it must get an `as_str` name, it appears in
    /// `MfaChallenge.methods`, and the challenge handler must say how to verify it.
    pub const ALL: [Self; 2] = [Self::Totp, Self::RecoveryCode];

    /// The wire name — the value in the contract's enums and in a request body.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::RecoveryCode => "recovery_code",
        }
    }

    /// Reads a method name from a request.
    ///
    /// Case and separators are tolerated (`TOTP`, `recovery-code`): they changed nothing
    /// before and a client sending one is not asking for a different method. What the
    /// tolerance cannot do is invent a method — an unknown name is `None`, and the caller
    /// answers 400 naming it.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalised = raw.trim().to_ascii_lowercase().replace('-', "_");
        Self::ALL
            .into_iter()
            .find(|method| method.as_str() == normalised)
    }
}

#[cfg(test)]
mod tests {
    use super::ChallengeMethod;

    /// The document this service serves at `/internal/openapi.json`, compiled in so the
    /// test fails at build time if the asset is missing rather than at run time.
    const SERVED_CONTRACT: &str = include_str!("../../assets/openapi.json");

    fn served_contract() -> serde_json::Value {
        serde_json::from_str(SERVED_CONTRACT).expect("the embedded contract is valid JSON")
    }

    fn enum_of(document: &serde_json::Value, schema: &str, path: &[&str]) -> Vec<String> {
        let mut node = &document["components"]["schemas"][schema];
        for step in path {
            node = &node[*step];
        }
        node["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("{schema} has no enum at {path:?}"))
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .expect("every enum value is a string")
                    .to_string()
            })
            .collect()
    }

    fn accepted() -> Vec<String> {
        ChallengeMethod::ALL
            .iter()
            .map(|method| method.as_str().to_string())
            .collect()
    }

    /// The bug X11 describes, as a test: a contract that names a method the service
    /// refuses. This asserts the served enum *is* the accepted list, both ways round, so
    /// removing a method without touching the contract fails here rather than in a
    /// browser that renders a button nobody can press.
    #[test]
    fn the_served_contract_names_exactly_the_methods_a_challenge_accepts() {
        let document = served_contract();

        assert_eq!(
            enum_of(&document, "MfaChallengeResponse", &["properties", "method"]),
            accepted(),
        );
        assert_eq!(
            enum_of(
                &document,
                "MfaChallenge",
                &["properties", "methods", "items"]
            ),
            accepted(),
        );
    }

    /// Enrolment is narrower than answering: a recovery code is issued *with* the factor
    /// rather than enrolled on its own, so `totp` is the whole of it.
    #[test]
    fn the_served_contract_offers_only_totp_for_enrolment() {
        let document = served_contract();

        assert_eq!(
            enum_of(&document, "MfaEnrolRequest", &["properties", "method"]),
            vec!["totp".to_string()],
        );
        assert_eq!(
            enum_of(&document, "MfaEnrolment", &["properties", "method"]),
            vec!["totp".to_string()],
        );
    }

    #[test]
    fn method_names_are_read_leniently_but_never_invented() {
        assert_eq!(ChallengeMethod::parse("totp"), Some(ChallengeMethod::Totp));
        assert_eq!(
            ChallengeMethod::parse(" TOTP "),
            Some(ChallengeMethod::Totp)
        );
        assert_eq!(
            ChallengeMethod::parse("recovery-code"),
            Some(ChallengeMethod::RecoveryCode)
        );
        assert_eq!(
            ChallengeMethod::parse("recovery_code"),
            Some(ChallengeMethod::RecoveryCode)
        );

        // The method X11 removed. It must stay unparseable, not merely unhandled.
        assert_eq!(ChallengeMethod::parse("webauthn"), None);
        assert_eq!(ChallengeMethod::parse("passkey"), None);
        assert_eq!(ChallengeMethod::parse(""), None);
    }
}
