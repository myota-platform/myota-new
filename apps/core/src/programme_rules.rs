//! The programme rule catalogue: the rules a policy is composed from.
//!
//! A policy used to be a free-form JSON object typed into a textarea. Nothing validated it,
//! so `{ "minimumQsoDistanceKm": 0 }` and `{ "min_distance": 0 }` were both accepted and
//! neither meant anything to any code — a rule nobody enforces is a comment, and a typo is
//! invisible. This module is the vocabulary that replaces it: a closed set of named rules,
//! each with typed parameters and a default, and a validator that refuses anything outside
//! it.
//!
//! ## Why code and not a table
//!
//! Same reasoning as the role catalogue: the rules are the same in every environment, and
//! a rule that exists as a row but not as behaviour is a name. Adding a rule is a change to
//! this file, with a test, in one commit.
//!
//! ## What the rules are for
//!
//! The reference programmes are POTA, SOTA and WWFF, whose published rules are few, named
//! and parameterised: a minimum contact count, a time window, a repeat-contact window, an
//! activation zone, band and mode restrictions. Each rule here names the programme that
//! inspired it, so a reader can check the default against the source rather than trusting
//! this file.
//!
//! The scoring group is recorded and rendered today; nothing computes points until awards
//! exist (P6). That is stated in each scoring rule's description rather than left for
//! somebody to discover.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

/// The shape version. Bumped when a rule id changes meaning, so a stored policy can be read
/// with the vocabulary it was written against.
pub const VERSION: i64 = 1;

/// The bands a `qso.allowed_bands` rule may name.
pub const BANDS: &[&str] = &[
    "160m", "80m", "60m", "40m", "30m", "20m", "17m", "15m", "12m", "10m", "6m", "4m", "2m", "70cm",
];

/// The modes a `qso.allowed_modes` rule may name.
pub const MODES: &[&str] = &[
    "CW",
    "SSB",
    "FM",
    "AM",
    "RTTY",
    "PSK31",
    "FT8",
    "FT4",
    "JS8CALL",
    "OTHER_DIGITAL",
];

/// One parameter of one rule.
#[derive(Debug, Clone)]
pub enum Param {
    /// A whole number in a range.
    Integer {
        /// Machine name, as it appears in a policy.
        name: &'static str,
        /// What a person reads.
        label: &'static str,
        /// The smallest accepted value.
        minimum: i64,
        /// The largest accepted value.
        maximum: i64,
        /// The value used when a policy omits it.
        default: i64,
    },
    /// A non-empty subset of [`BANDS`].
    Bands {
        /// Machine name.
        name: &'static str,
        /// What a person reads.
        label: &'static str,
    },
    /// A non-empty subset of [`MODES`].
    Modes {
        /// Machine name.
        name: &'static str,
        /// What a person reads.
        label: &'static str,
    },
}

impl Param {
    fn name(&self) -> &'static str {
        match self {
            Self::Integer { name, .. } | Self::Bands { name, .. } | Self::Modes { name, .. } => {
                name
            }
        }
    }
}

/// One rule in the catalogue.
#[derive(Debug, Clone)]
pub struct Rule {
    /// `group.name`, stable: a policy cites it.
    pub id: &'static str,
    /// `activation`, `qso` or `scoring`.
    pub group: &'static str,
    /// What a person reads in the composer.
    pub label: &'static str,
    /// One sentence: what the rule does, and what leaving it out means.
    pub description: &'static str,
    /// The programme whose published rule this is derived from.
    pub provenance: &'static str,
    /// Its parameters.
    pub params: Vec<Param>,
    /// Rule ids it cannot be combined with, because the pair is contradictory.
    pub excludes: &'static [&'static str],
}

/// The catalogue.
///
/// Built on each call rather than held in a `static` so the parameters are ordinary values:
/// a `static` would need a `OnceLock` and a second place for the data to live.
#[must_use]
pub fn catalogue() -> Vec<Rule> {
    vec![
        Rule {
            id: "activation.minimum_qsos",
            group: "activation",
            label: "Minimum contacts",
            description: "An activation counts only when it has at least this many valid \
                          contacts. Leave it out and a single contact qualifies.",
            provenance: "POTA requires 10",
            params: vec![Param::Integer {
                name: "count",
                label: "Contacts",
                minimum: 1,
                maximum: 1000,
                default: 10,
            }],
            excludes: &[],
        },
        Rule {
            id: "activation.utc_day_window",
            group: "activation",
            label: "One UTC day",
            description: "The whole activation falls inside one UTC day; contacts outside it \
                          do not count. Leave it out and an activation may span days.",
            provenance: "POTA scores per UTC day",
            params: vec![],
            excludes: &["activation.max_duration_hours"],
        },
        Rule {
            id: "activation.max_duration_hours",
            group: "activation",
            label: "Maximum duration",
            description: "The activation runs at most this long from its first contact, \
                          whatever the date. Leave it out and duration is unbounded.",
            provenance: "SOTA day outings",
            params: vec![Param::Integer {
                name: "hours",
                label: "Hours",
                minimum: 1,
                maximum: 48,
                default: 24,
            }],
            excludes: &["activation.utc_day_window"],
        },
        Rule {
            id: "activation.one_entity_at_a_time",
            group: "activation",
            label: "One place at a time",
            description: "An activation belongs to one place; contacts made after moving to \
                          another place belong to a separate activation. Leave it out and an \
                          activation may cover several places.",
            provenance: "POTA: one park at a time",
            params: vec![],
            excludes: &["activation.multi_entity_allowed"],
        },
        Rule {
            id: "activation.multi_entity_allowed",
            group: "activation",
            label: "Several places in one outing",
            description: "One outing may activate several places, each scored separately. \
                          Leave it out and a place change starts a new activation.",
            provenance: "SOTA: several summits a day",
            params: vec![],
            excludes: &["activation.one_entity_at_a_time"],
        },
        Rule {
            id: "activation.zone_vertical_metres",
            group: "activation",
            label: "Activation zone",
            description: "A contact counts only when the operator is within this many metres \
                          of vertical distance from the place itself. Leave it out and \
                          location is not checked.",
            provenance: "SOTA: 25 m",
            params: vec![Param::Integer {
                name: "metres",
                label: "Vertical metres",
                minimum: 0,
                maximum: 500,
                default: 25,
            }],
            excludes: &[],
        },
        Rule {
            id: "qso.duplicate_window_days",
            group: "qso",
            label: "Repeat contacts",
            description: "The same callsign counts once per place per this many days. Leave \
                          it out and every contact counts, however many times the same \
                          station appears.",
            provenance: "POTA: once per UTC day",
            params: vec![Param::Integer {
                name: "days",
                label: "Days",
                minimum: 1,
                maximum: 30,
                default: 1,
            }],
            excludes: &[],
        },
        Rule {
            id: "qso.allowed_bands",
            group: "qso",
            label: "Bands",
            description: "Only contacts on these bands count. Leave it out and every band \
                          counts.",
            provenance: "SOTA band plan",
            params: vec![Param::Bands {
                name: "bands",
                label: "Bands that count",
            }],
            excludes: &[],
        },
        Rule {
            id: "qso.allowed_modes",
            group: "qso",
            label: "Modes",
            description: "Only contacts in these modes count. Leave it out and every mode \
                          counts.",
            provenance: "SOTA and WWFF mode lists",
            params: vec![Param::Modes {
                name: "modes",
                label: "Modes that count",
            }],
            excludes: &[],
        },
        Rule {
            id: "points.per_activation",
            group: "scoring",
            label: "Points per activation",
            description: "Base points for a qualifying activation. Recorded and shown now; \
                          consumed when award evaluation lands (P6).",
            provenance: "POTA: 10",
            params: vec![Param::Integer {
                name: "points",
                label: "Points",
                minimum: 1,
                maximum: 1000,
                default: 10,
            }],
            excludes: &[],
        },
        Rule {
            id: "points.per_contact",
            group: "scoring",
            label: "Points per contact",
            description: "Points for each valid contact, on top of the activation's base. \
                          Recorded and shown now; consumed when award evaluation lands (P6).",
            provenance: "POTA hunter credit",
            params: vec![Param::Integer {
                name: "points",
                label: "Points",
                minimum: 0,
                maximum: 100,
                default: 1,
            }],
            excludes: &[],
        },
    ]
}

/// One rule, as the catalogue endpoint serves it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleView {
    /// `group.name`.
    pub id: String,
    /// The group.
    pub group: String,
    /// The label.
    pub label: String,
    /// The description.
    pub description: String,
    /// The programme it comes from.
    pub provenance: String,
    /// Rules it cannot be combined with.
    pub excludes: Vec<String>,
    /// Its parameters.
    pub params: Vec<ParamView>,
}

/// One parameter, as the catalogue endpoint serves it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamView {
    /// Machine name.
    pub name: String,
    /// Label.
    pub label: String,
    /// `integer`, `band_list` or `mode_list`.
    pub kind: String,
    /// The default, so a composer can add a rule without asking a question first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// For an integer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    /// For an integer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    /// For a list: the values it may hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
}

/// The catalogue as the endpoint serves it.
#[must_use]
pub fn catalogue_view() -> Vec<RuleView> {
    catalogue()
        .into_iter()
        .map(|rule| RuleView {
            id: rule.id.to_string(),
            group: rule.group.to_string(),
            label: rule.label.to_string(),
            description: rule.description.to_string(),
            provenance: rule.provenance.to_string(),
            excludes: rule.excludes.iter().map(|id| (*id).to_string()).collect(),
            params: rule
                .params
                .iter()
                .map(|param| match param {
                    Param::Integer {
                        name,
                        label,
                        minimum,
                        maximum,
                        default,
                    } => ParamView {
                        name: (*name).to_string(),
                        label: (*label).to_string(),
                        kind: "integer".to_string(),
                        default: Some(Value::from(*default)),
                        minimum: Some(*minimum),
                        maximum: Some(*maximum),
                        options: None,
                    },
                    Param::Bands { name, label } => ParamView {
                        name: (*name).to_string(),
                        label: (*label).to_string(),
                        kind: "band_list".to_string(),
                        default: Some(Value::from(
                            BANDS
                                .iter()
                                .map(|band| (*band).to_string())
                                .collect::<Vec<_>>(),
                        )),
                        minimum: None,
                        maximum: None,
                        options: Some(BANDS.iter().map(|band| (*band).to_string()).collect()),
                    },
                    Param::Modes { name, label } => ParamView {
                        name: (*name).to_string(),
                        label: (*label).to_string(),
                        kind: "mode_list".to_string(),
                        default: Some(Value::from(
                            MODES
                                .iter()
                                .map(|mode| (*mode).to_string())
                                .collect::<Vec<_>>(),
                        )),
                        minimum: None,
                        maximum: None,
                        options: Some(MODES.iter().map(|mode| (*mode).to_string()).collect()),
                    },
                })
                .collect(),
        })
        .collect()
}

/// The parameter defaults for one rule, as a policy would carry them.
///
/// Used by the console through the catalogue (`default` on each parameter) and by this
/// module's tests; `#[must_use]` because ignoring it is always a mistake.
#[must_use]
pub fn defaults_for(rule_id: &str) -> Option<Value> {
    let rule = catalogue().into_iter().find(|rule| rule.id == rule_id)?;
    let mut object = serde_json::Map::new();
    for param in &rule.params {
        let (name, default) = match param {
            Param::Integer { name, default, .. } => (*name, Value::from(*default)),
            Param::Bands { name, .. } => (
                *name,
                Value::from(
                    BANDS
                        .iter()
                        .map(|band| (*band).to_string())
                        .collect::<Vec<_>>(),
                ),
            ),
            Param::Modes { name, .. } => (
                *name,
                Value::from(
                    MODES
                        .iter()
                        .map(|mode| (*mode).to_string())
                        .collect::<Vec<_>>(),
                ),
            ),
        };
        object.insert(name.to_string(), default);
    }
    Some(Value::Object(object))
}

/// Refuses a policy that is not a composition of the catalogue.
///
/// One sentence, naming what is wrong and — where it helps — what the catalogue offers. The
/// console shows it verbatim, so it has to read like a person wrote it.
pub fn validate(rules: &Value) -> Result<(), String> {
    let catalogue = catalogue();
    let object = rules.as_object().ok_or_else(|| {
        "A policy's rules are an object with an `items` array, one entry per rule — for \
         example {\"items\": [{\"rule\": \"activation.minimum_qsos\", \"params\": \
         {\"count\": 10}}]}."
            .to_string()
    })?;

    for key in object.keys() {
        if key != "items" {
            return Err(format!(
                "`{key}` is not part of a policy. A policy holds `items`, and each item names \
                 a rule from the catalogue."
            ));
        }
    }

    let items = object
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            "A policy's rules are an object with an `items` array, one entry per rule.".to_string()
        })?;
    if items.is_empty() {
        return Err(
            "A policy needs at least one rule. A programme with no rules accepts every \
             activation, which makes its awards mean nothing."
                .to_string(),
        );
    }

    let mut chosen: Vec<&'static str> = Vec::with_capacity(items.len());
    let mut problems: Vec<String> = Vec::new();

    for (index, item) in items.iter().enumerate() {
        let position = index + 1;
        let Some(item) = item.as_object() else {
            problems.push(format!("Rule {position} is not an object."));
            continue;
        };
        for key in item.keys() {
            if key != "rule" && key != "params" {
                problems.push(format!(
                    "Rule {position} has `{key}`; an item holds `rule` and `params`."
                ));
            }
        }
        let Some(id) = item.get("rule").and_then(Value::as_str) else {
            problems.push(format!("Rule {position} names no rule."));
            continue;
        };
        let Some(spec) = catalogue.iter().find(|spec| spec.id == id) else {
            problems.push(format!(
                "`{id}` is not a rule. Choose one from the rule catalogue."
            ));
            continue;
        };
        if chosen.contains(&spec.id) {
            problems.push(format!(
                "`{id}` appears twice. Each rule is set once; change its parameters instead."
            ));
            continue;
        }
        chosen.push(spec.id);

        let params = match item.get("params") {
            None | Some(Value::Null) => None,
            Some(Value::Object(params)) => Some(params),
            Some(_) => {
                problems.push(format!("`{id}`: params must be an object."));
                None
            }
        };

        if let Some(params) = params {
            for (name, value) in params {
                let Some(param) = spec.params.iter().find(|param| param.name() == name) else {
                    let known: Vec<&str> = spec.params.iter().map(Param::name).collect();
                    problems.push(if known.is_empty() {
                        format!("`{id}` takes no parameters, and `{name}` was given.")
                    } else {
                        format!(
                            "`{id}` has no parameter `{name}`; it takes {}.",
                            known.join(", ")
                        )
                    });
                    continue;
                };
                if let Some(problem) = check_param(spec.id, param, value) {
                    problems.push(problem);
                }
            }
        }
    }

    // Exclusions, once every id is known: the pair is contradictory, not merely redundant.
    for id in &chosen {
        let Some(spec) = catalogue.iter().find(|spec| spec.id == *id) else {
            continue;
        };
        for excluded in spec.excludes {
            if chosen.contains(excluded) {
                problems.push(format!(
                    "`{id}` and `{excluded}` cannot both be set: one says the activation is \
                     bounded by the day, the other by a duration. Choose one."
                ));
            }
        }
    }

    if problems.is_empty() {
        return Ok(());
    }
    // A composer shows the first few; a wall of text is read by nobody.
    problems.truncate(3);
    Err(problems.join(" "))
}

/// Checks one parameter value against its specification.
fn check_param(rule_id: &str, param: &Param, value: &Value) -> Option<String> {
    match param {
        Param::Integer {
            label,
            minimum,
            maximum,
            ..
        } => match value.as_i64() {
            Some(number) if number >= *minimum && number <= *maximum => None,
            Some(number) => Some(format!(
                "`{rule_id}`: {label} is {number}, and must be between {minimum} and {maximum}."
            )),
            None => Some(format!(
                "`{rule_id}`: {label} must be a whole number between {minimum} and {maximum}."
            )),
        },
        Param::Bands { label, .. } => check_list(value, BANDS, &format!("`{rule_id}`: {label}")),
        Param::Modes { label, .. } => check_list(value, MODES, &format!("`{rule_id}`: {label}")),
    }
}

fn check_list(value: &Value, allowed: &[&str], label: &str) -> Option<String> {
    let Some(list) = value.as_array() else {
        return Some(format!("{label} must be a list of values."));
    };
    if list.is_empty() {
        return Some(format!(
            "{label} must name at least one value; remove the rule to accept them all."
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in list {
        let Some(text) = entry.as_str() else {
            return Some(format!("{label} holds a value that is not a string."));
        };
        if !allowed.contains(&text) {
            return Some(format!(
                "{label}: `{text}` is not a value this rule accepts. It accepts {}.",
                allowed.join(", ")
            ));
        }
        if !seen.insert(text) {
            return Some(format!("{label}: `{text}` appears twice."));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(items: Value) -> Value {
        json!({ "items": items })
    }

    #[test]
    fn the_catalogue_is_unique_and_every_rule_is_validatable() {
        let catalogue = catalogue();
        let ids: BTreeSet<&str> = catalogue.iter().map(|rule| rule.id).collect();
        assert_eq!(ids.len(), catalogue.len(), "a rule id appears twice");

        // Every rule, with its defaults, is accepted. A rule the validator refuses would be
        // a rule nobody can put in a policy.
        for rule in &catalogue {
            let params = defaults_for(rule.id).expect("defaults");
            let document = policy(json!([{ "rule": rule.id, "params": params }]));
            assert!(
                validate(&document).is_ok(),
                "{}: {:?}",
                rule.id,
                validate(&document)
            );
        }
    }

    #[test]
    fn every_exclusion_names_a_rule_that_exists() {
        let catalogue = catalogue();
        let ids: BTreeSet<&str> = catalogue.iter().map(|rule| rule.id).collect();
        for rule in &catalogue {
            for excluded in rule.excludes {
                assert!(
                    ids.contains(excluded),
                    "{} excludes unknown {excluded}",
                    rule.id
                );
            }
        }
    }

    #[test]
    fn a_composition_of_several_rules_is_accepted() {
        let document = policy(json!([
            { "rule": "activation.minimum_qsos", "params": { "count": 10 } },
            { "rule": "activation.utc_day_window" },
            { "rule": "qso.duplicate_window_days", "params": { "days": 1 } },
            { "rule": "qso.allowed_bands", "params": { "bands": ["40m", "20m"] } }
        ]));
        assert_eq!(validate(&document), Ok(()));
    }

    #[test]
    fn the_old_free_form_object_is_refused_with_the_shape_it_wants() {
        let error = validate(&json!({ "duplicateWindowDays": 1 })).expect_err("refused");
        assert!(error.contains("items"), "{error}");
    }

    #[test]
    fn an_empty_policy_is_refused() {
        let error = validate(&policy(json!([]))).expect_err("refused");
        assert!(error.contains("at least one rule"), "{error}");
    }

    #[test]
    fn an_unknown_rule_is_refused_by_id() {
        let error = validate(&policy(json!([{ "rule": "qso.duplicate_window_day" }])))
            .expect_err("refused");
        assert!(error.contains("qso.duplicate_window_day"), "{error}");
        assert!(error.contains("catalogue"), "{error}");
    }

    #[test]
    fn a_duplicate_rule_is_refused() {
        let error = validate(&policy(json!([
            { "rule": "activation.minimum_qsos", "params": { "count": 10 } },
            { "rule": "activation.minimum_qsos", "params": { "count": 20 } }
        ])))
        .expect_err("refused");
        assert!(error.contains("twice"), "{error}");
    }

    #[test]
    fn an_excluded_pair_is_refused_naming_both() {
        let error = validate(&policy(json!([
            { "rule": "activation.utc_day_window" },
            { "rule": "activation.max_duration_hours", "params": { "hours": 12 } }
        ])))
        .expect_err("refused");
        assert!(error.contains("activation.utc_day_window"), "{error}");
        assert!(error.contains("activation.max_duration_hours"), "{error}");
    }

    #[test]
    fn an_unknown_parameter_names_the_ones_the_rule_takes() {
        let error = validate(&policy(json!([
            { "rule": "activation.minimum_qsos", "params": { "contacts": 10 } }
        ])))
        .expect_err("refused");
        assert!(error.contains("contacts"), "{error}");
        assert!(error.contains("count"), "{error}");
    }

    #[test]
    fn a_parameter_outside_its_range_names_the_rule_and_the_bounds() {
        let error = validate(&policy(json!([
            { "rule": "qso.duplicate_window_days", "params": { "days": 400 } }
        ])))
        .expect_err("refused");
        assert!(error.contains("qso.duplicate_window_days"), "{error}");
        assert!(error.contains("between 1 and 30"), "{error}");
    }

    #[test]
    fn a_fractional_integer_is_refused() {
        let error = validate(&policy(json!([
            { "rule": "activation.minimum_qsos", "params": { "count": 10.5 } }
        ])))
        .expect_err("refused");
        assert!(error.contains("whole number"), "{error}");
    }

    #[test]
    fn a_band_outside_the_platform_list_is_refused() {
        let error = validate(&policy(json!([
            { "rule": "qso.allowed_bands", "params": { "bands": ["40m", "11m"] } }
        ])))
        .expect_err("refused");
        assert!(error.contains("11m"), "{error}");
    }

    #[test]
    fn an_empty_band_list_is_refused_rather_than_accepting_everything() {
        let error = validate(&policy(json!([
            { "rule": "qso.allowed_bands", "params": { "bands": [] } }
        ])))
        .expect_err("refused");
        assert!(error.contains("at least one"), "{error}");
    }

    #[test]
    fn an_unknown_top_level_key_is_refused() {
        let error =
            validate(&json!({ "items": [{ "rule": "activation.utc_day_window" }], "notes": "x" }))
                .expect_err("refused");
        assert!(error.contains("notes"), "{error}");
    }

    #[test]
    fn a_rule_that_takes_no_parameters_refuses_one() {
        let error = validate(&policy(json!([
            { "rule": "activation.utc_day_window", "params": { "hours": 3 } }
        ])))
        .expect_err("refused");
        assert!(error.contains("takes no parameters"), "{error}");
    }

    #[test]
    fn the_catalogue_view_carries_defaults_and_options() {
        let view = catalogue_view();
        let minimum = view
            .iter()
            .find(|rule| rule.id == "activation.minimum_qsos")
            .unwrap();
        assert_eq!(minimum.params[0].kind, "integer");
        assert_eq!(minimum.params[0].default, Some(json!(10)));
        assert_eq!(minimum.params[0].minimum, Some(1));

        let bands = view
            .iter()
            .find(|rule| rule.id == "qso.allowed_bands")
            .unwrap();
        assert_eq!(bands.params[0].kind, "band_list");
        assert!(bands.params[0]
            .options
            .as_ref()
            .unwrap()
            .contains(&"20m".to_string()));
        assert_eq!(
            bands.params[0]
                .default
                .as_ref()
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            BANDS.len()
        );
    }
}
