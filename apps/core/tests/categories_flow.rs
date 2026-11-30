//! The category vocabulary, driven through the real router against a real PostgreSQL.
//!
//! Four properties hold this chunk together, and each is a way a vocabulary rots:
//!
//!   * a programme cannot accept a code the catalogue does not offer, and the refusal
//!     names the code;
//!   * retiring a code an **active** programme accepts is refused, and the refusal names
//!     the programme;
//!   * a retired code still renders on the programmes that keep it — retirement stops new
//!     use, it does not erase the past;
//!   * the label lives once: renaming a category changes what every programme serves,
//!     which is the whole reason the column moved.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::Harness;
use uuid::Uuid;

/// An administrator who can define programmes, with what a freshness prompt needs.
struct Operator {
    cookie: String,
    secret: String,
}

impl Operator {
    /// Proves freshness, which publishing and archiving require.
    async fn freshen(&self, harness: &Harness) {
        harness
            .make_fresh(&self.cookie, "an-administrator-passphrase", &self.secret)
            .await;
    }
}

async fn operator(harness: &Harness, label: &str) -> Operator {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;
    Operator {
        cookie: session.cookie,
        secret: provisioned.secret,
    }
}

/// A code no other run has used, so tests can share one database.
fn unique_code(prefix: &str) -> String {
    format!("{prefix}_{}", &Uuid::new_v4().simple().to_string()[..10])
}

fn unique_slug(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..10])
}

async fn create_category(harness: &Harness, cookie: &str, body: Value) -> (StatusCode, Value) {
    let (status, _, response) = harness
        .send(
            "POST",
            "/v1/admin/categories",
            Some(body),
            &[("cookie", cookie.to_string())],
        )
        .await;
    (status, response)
}

fn programme_body(slug: &str, code: &str) -> Value {
    json!({
        "slug": slug,
        "name": "Categories test",
        "defaultEntityType": code,
        "entityTypes": [{ "code": code, "geometryPolicy": { "allowed": ["Point"] } }],
    })
}

// ── the acceptance criteria ───────────────────────────────────────────────────

#[tokio::test]
async fn a_programme_cannot_accept_a_code_the_catalogue_does_not_offer() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-unknown").await;

    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&unique_slug("unknown"), "sumit")),
            &[("cookie", operator.cookie.clone())],
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("sumit"),
        "the refusal must name the code: {detail}"
    );
    assert!(
        detail.contains("catalogue"),
        "the refusal must say where to fix it: {detail}"
    );
}

#[tokio::test]
async fn replacing_a_programmes_categories_is_checked_against_the_catalogue() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-replace").await;
    let slug = unique_slug("replace");

    let (status, _, programme) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&slug, "summit")),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id");

    let (status, _, body) = harness
        .send(
            "PUT",
            &format!("/v1/admin/programmes/{programme_id}/entity-types"),
            Some(json!({ "entityTypes": [{ "code": "summit" }, { "code": "not_a_category" }] })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("not_a_category"),
        "{body}"
    );

    // Nothing changed: the refusal is before the transaction, not in the middle of it.
    let (_, _, programme) = harness
        .send(
            "GET",
            &format!("/v1/programmes/{slug}"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    let codes: Vec<&str> = programme["entityTypes"]
        .as_array()
        .expect("entity types")
        .iter()
        .map(|entry| entry["code"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(codes, vec!["summit"], "{programme}");
}

#[tokio::test]
async fn retiring_a_category_a_live_programme_accepts_is_refused_by_name() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-retire").await;

    let code = unique_code("live");
    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "Live" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, _, programme) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&unique_slug("live"), &code)),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    operator.freshen(&harness).await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/categories/{code}/retire"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("Categories test"),
        "the refusal must name the programme: {body}"
    );

    // Archive the live programme, and the same retirement is allowed: the programme is
    // still cited, it just is not live any more.
    operator.freshen(&harness).await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/archive"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/categories/{code}/retire"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "retired");
}

#[tokio::test]
async fn a_retired_category_still_renders_on_the_programme_that_keeps_it() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-render").await;

    let code = unique_code("legacy");
    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "Legacy", "description": "A code from before." }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let slug = unique_slug("render");
    let (status, _, programme) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&slug, &code)),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");

    // A draft does not block retirement: it is not live, and the code it already holds
    // keeps rendering.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/categories/{code}/retire"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, programme) = harness
        .send(
            "GET",
            &format!("/v1/programmes/{slug}"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{programme}");
    assert_eq!(programme["entityTypes"][0]["code"], code, "{programme}");
    assert_eq!(
        programme["entityTypes"][0]["label"], "Legacy",
        "a retired code keeps its label: {programme}"
    );

    // ...but a programme may no longer *accept* it.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&unique_slug("after"), &code)),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("retired"),
        "{body}"
    );
}

// ── the vocabulary itself ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_code_is_unique_and_a_repeat_is_a_conflict_even_when_retired() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-unique").await;
    let code = unique_code("unique");

    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "One" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "Two" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // Retired is not a reason to allow a second insert: the code is still a key, and the
    // entities that cite it still need one label.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/categories/{code}/retire"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "Three" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn a_label_is_defined_once_so_renaming_a_category_changes_every_programme() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-label").await;
    let code = unique_code("named");

    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "Before the rename" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let slug = unique_slug("label");
    let body_with_a_stale_label = json!({
        "slug": slug,
        "name": "Label test",
        "defaultEntityType": code,
        // A client written against the old shape sends its own label. It is ignored: one
        // code, one name, or the vocabulary is a suggestion again.
        "entityTypes": [{ "code": code, "label": "A programme's private name" }],
    });
    let (status, _, programme) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(body_with_a_stale_label),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    assert_eq!(programme["entityTypes"][0]["label"], "Before the rename");

    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/categories/{code}"),
            Some(json!({ "label": "After the rename" })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (_, _, programme) = harness
        .send(
            "GET",
            &format!("/v1/programmes/{slug}"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(programme["entityTypes"][0]["label"], "After the rename");
}

#[tokio::test]
async fn the_public_vocabulary_carries_active_codes_and_no_retired_ones() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-public").await;
    let code = unique_code("hidden");
    let (status, body) = create_category(
        &harness,
        &operator.cookie,
        json!({ "code": code, "label": "Hidden" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, headers, body) = harness.send("GET", "/v1/categories", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let control = headers
        .get("cache-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(control.contains("public"), "{control}");

    let codes: Vec<&str> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|entry| entry["code"].as_str().unwrap_or_default())
        .collect();
    assert!(codes.contains(&code.as_str()), "{codes:?}");
    assert!(
        codes.contains(&"summit"),
        "the starter vocabulary is seeded: {codes:?}"
    );

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/categories/{code}/retire"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (_, _, body) = harness.send("GET", "/v1/categories", None, &[]).await;
    let codes: Vec<&str> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|entry| entry["code"].as_str().unwrap_or_default())
        .collect();
    assert!(!codes.contains(&code.as_str()), "a retired code is history");
}

#[tokio::test]
async fn the_list_pages_by_code_without_losing_or_repeating_a_row() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "categories-pages").await;
    for _ in 0..3 {
        let code = unique_code("paged");
        let (status, body) = create_category(
            &harness,
            &operator.cookie,
            json!({ "code": code, "label": "Paged" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    let (status, _, first) = harness
        .send(
            "GET",
            "/v1/admin/categories?limit=2",
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first_codes: Vec<String> = first["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|entry| entry["code"].as_str().unwrap_or_default().to_string())
        .collect();
    let cursor = first["nextCursor"]
        .as_str()
        .expect("a next page")
        .to_string();

    let (status, _, second) = harness
        .send(
            "GET",
            &format!("/v1/admin/categories?limit=2&cursor={cursor}"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second_codes: Vec<String> = second["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|entry| entry["code"].as_str().unwrap_or_default().to_string())
        .collect();

    assert_eq!(first_codes.len(), 2, "{first_codes:?}");
    // The cursor is the last code *served*, so the page ends at it rather than after it.
    assert_eq!(first_codes.last(), Some(&cursor), "{first_codes:?}");
    assert!(
        second_codes.iter().all(|code| code > &cursor),
        "the second page starts after the cursor: {second_codes:?}"
    );
    assert!(
        first_codes.iter().all(|code| !second_codes.contains(code)),
        "no row appears twice"
    );
}

#[tokio::test]
async fn the_vocabulary_needs_programmes_manage_and_an_administrator() {
    let Some(harness) = Harness::new().await else {
        return;
    };

    let (status, _, _) = harness.send("GET", "/v1/admin/categories", None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A support administrator: authenticated, and holding no `programmes.manage`.
    let email = Harness::email("categories-support");
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;
    let account_id: Uuid = sqlx::query_scalar("SELECT id FROM account WHERE email = $1")
        .bind(&email)
        .fetch_one(&harness.pool)
        .await
        .expect("the provisioned account");
    sqlx::query(
        "UPDATE account_role SET role_code = 'support', updated_at = now() WHERE account_id = $1",
    )
    .bind(account_id)
    .execute(&harness.pool)
    .await
    .expect("reducing the role to support");

    let (status, _, body) = harness
        .send(
            "GET",
            "/v1/admin/categories",
            None,
            &[("cookie", session.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
