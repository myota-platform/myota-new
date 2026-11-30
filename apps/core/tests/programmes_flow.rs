//! The Programmes section, driven through the real router against a real PostgreSQL.
//!
//! The two acceptance criteria are both about *immutability and reach*:
//!
//!   * *"A published version cannot be edited; only a new draft can be created."* — a
//!     property of the schema, not of the route table: the test attempts an `UPDATE` on the
//!     published row and expects the database to refuse it.
//!   * *"Archiving a programme emits `core.programme.archived.v1` and hides it from
//!     participant search."* — a property of the public list, tested anonymously.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::Harness;
use uuid::Uuid;

/// An administrator who can define programmes, signed in and ready to publish.
struct Operator {
    account_id: Uuid,
    cookie: String,
    secret: String,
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
        account_id: provisioned.account_id,
        cookie: session.cookie,
        secret: provisioned.secret,
    }
}

impl Operator {
    /// Proves freshness, which publishing and archiving require.
    async fn freshen(&self, harness: &Harness) {
        harness
            .make_fresh(&self.cookie, "an-administrator-passphrase", &self.secret)
            .await;
    }
}

/// The body of a valid programme.
fn programme_body(slug: &str) -> Value {
    json!({
        "slug": slug,
        "name": "Summits on the Air",
        "defaultEntityType": "summit",
        "entityTypes": [
            { "code": "summit", "label": "Summit", "geometryPolicy": { "allowed": ["Point"] } }
        ]
    })
}

/// A slug no other run will collide with.
fn unique_slug(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..12])
}

async fn create_programme(harness: &Harness, cookie: &str, slug: &str) -> (StatusCode, Value) {
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(slug)),
            &[("cookie", cookie.to_string())],
        )
        .await;
    (status, body)
}

// ── the two acceptance criteria ───────────────────────────────────────────────

#[tokio::test]
async fn a_published_policy_version_cannot_be_edited() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "policy-immutable").await;

    let slug = unique_slug("sota");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"]
        .as_str()
        .expect("a programme id")
        .to_string();

    // A draft, reviewed and approved, then published into an immutable version.
    let (status, _, draft) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
            Some(json!({ "rules": { "minimumDistanceKm": 0, "duplicateWindowDays": 1 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let draft_id = draft["id"].as_str().expect("a draft id").to_string();

    for action in ["submit", "approve"] {
        let (status, _, body) = harness
            .send(
                "POST",
                &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/{action}"),
                None,
                &[("cookie", operator.cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{action}: {body}");
    }

    operator.freshen(&harness).await;
    let (status, _, version) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{version}");
    assert_eq!(version["version"], 1);
    let version_id: Uuid = version["id"]
        .as_str()
        .expect("a version id")
        .parse()
        .expect("uuid");

    // **The criterion.** An `UPDATE` on the published row is refused by the database, not
    // by the absence of a route. A `psql` session or a future handler cannot rewrite the
    // rules an award was evaluated under.
    let update = sqlx::query(
        "UPDATE programme_policy_version SET rules = '{\"changed\": true}'::jsonb WHERE id = $1",
    )
    .bind(version_id)
    .execute(&harness.pool)
    .await;
    let error = update.expect_err("the database allowed a published version to be edited");
    assert!(
        error.to_string().to_lowercase().contains("immutable"),
        "the refusal must say why: {error}"
    );

    let delete = sqlx::query("DELETE FROM programme_policy_version WHERE id = $1")
        .bind(version_id)
        .execute(&harness.pool)
        .await;
    assert!(
        delete.is_err(),
        "the database allowed a published version to be deleted"
    );

    // The rules are unchanged, and the public read still serves them.
    // Read with the operator's credential: the programme itself is still a draft, and the
    // anonymous read refuses drafts on purpose. The policy is published either way, which
    // is exactly the distinction that matters here.
    let (status, _, policy) = harness
        .send(
            "GET",
            &format!("/v1/programmes/{slug}/policy"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    assert_eq!(policy["rules"]["duplicateWindowDays"], 1);

    // Publishing the same draft twice is refused: a published draft is finished.
    operator.freshen(&harness).await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // A **new draft** is the only way to supersede it, and it becomes version 2.
    let (status, _, draft2) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
            Some(json!({ "rules": { "duplicateWindowDays": 3 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{draft2}");
    assert_eq!(draft2["version"], 2, "a new draft must be the next version");
}

#[tokio::test]
async fn archiving_publishes_the_event_and_hides_the_programme_from_participants() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "archive-operator").await;

    let slug = unique_slug("archive");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    // Publishing emits `core.programme.published.v1`, which is what makes the programme
    // known to the services that accept submissions for it.
    operator.freshen(&harness).await;
    let (status, _, published) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["status"], "active");

    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM ops.outbox_event WHERE type = 'core.programme.published.v1'
          ORDER BY seq DESC LIMIT 1",
    )
    .fetch_one(&harness.pool)
    .await
    .expect("the published event");
    assert_eq!(payload["data"]["slug"], slug);
    assert_eq!(payload["data"]["entityTypeCodes"], json!(["summit"]));
    assert_eq!(payload["subject"], format!("programme:{programme_id}"));

    // Visible to a participant before archiving.
    let (status, _, body) = harness
        .send("GET", "/v1/programmes?limit=100", None, &[])
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["slug"] == slug),
        "an active programme is missing from the public list"
    );

    // **The criterion.** Archiving.
    operator.freshen(&harness).await;
    let (status, _, archived) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/archive"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["status"], "archived");

    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM ops.outbox_event WHERE type = 'core.programme.archived.v1'
          ORDER BY seq DESC LIMIT 1",
    )
    .fetch_one(&harness.pool)
    .await
    .expect("the archived event");
    assert_eq!(payload["data"]["slug"], slug);
    assert!(payload["data"]["archivedAt"].is_string());

    // Hidden from the public list…
    let (_, _, body) = harness
        .send("GET", "/v1/programmes?limit=100", None, &[])
        .await;
    assert!(
        !body["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["slug"] == slug),
        "an archived programme is still in the participant list: {body}"
    );

    // …and from the public detail read, which is a 404 rather than an archived record: a
    // participant following a stale link should not be told the programme exists.
    let (status, _, _) = harness
        .send("GET", &format!("/v1/programmes/{slug}"), None, &[])
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An administrator can still see it, which is what the console's filter uses.
    let (status, _, body) = harness
        .send(
            "GET",
            "/v1/programmes?status=archived&limit=100",
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["slug"] == slug),
        "an administrator cannot see an archived programme: {body}"
    );

    // Archiving twice is a no-op that publishes nothing.
    let archive_subject = format!("programme:{programme_id}");
    let before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.outbox_event WHERE subject = $1")
            .bind(&archive_subject)
            .fetch_one(&harness.pool)
            .await
            .expect("counting events");
    operator.freshen(&harness).await;
    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/archive"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.outbox_event WHERE subject = $1")
        .bind(&archive_subject)
        .fetch_one(&harness.pool)
        .await
        .expect("counting events");
    assert_eq!(before, after, "a second archive published a second event");
}

// ── the rest of the section ───────────────────────────────────────────────────

#[tokio::test]
async fn publishing_a_programme_is_a_single_transition_with_one_event() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "publish-once").await;
    let slug = unique_slug("publish");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    assert_eq!(programme["status"], "draft");
    let subject = format!("programme:{programme_id}");
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.outbox_event
          WHERE type = 'core.programme.published.v1' AND subject = $1",
    )
    .bind(&subject)
    .fetch_one(&harness.pool)
    .await
    .expect("counting");

    operator.freshen(&harness).await;
    let (status, _, first) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");

    // A second publish answers the same programme and publishes nothing: the fact is
    // already true, and a consumer that saw the first event needs no second one.
    operator.freshen(&harness).await;
    let (status, _, second) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(first["publishedAt"], second["publishedAt"]);

    let after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.outbox_event
          WHERE type = 'core.programme.published.v1' AND subject = $1",
    )
    .bind(&subject)
    .fetch_one(&harness.pool)
    .await
    .expect("counting");
    assert_eq!(after - before, 1, "publishing twice published two events");
}

#[tokio::test]
async fn a_programme_needs_a_category_and_a_default_that_is_one_of_them() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "validate").await;

    // No categories at all.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(json!({
                "slug": unique_slug("empty"),
                "name": "Empty",
                "defaultEntityType": "summit",
                "entityTypes": []
            })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A default that is not in the set.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(json!({
                "slug": unique_slug("mismatch"),
                "name": "Mismatch",
                "defaultEntityType": "park",
                "entityTypes": [{ "code": "summit", "label": "Summit" }]
            })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["detail"]
        .as_str()
        .unwrap_or_default()
        .contains("defaultEntityType"));

    // A geometry type the system does not store.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(json!({
                "slug": unique_slug("geometry"),
                "name": "Geometry",
                "defaultEntityType": "summit",
                "entityTypes": [{ "code": "summit", "label": "Summit",
                                  "geometryPolicy": { "allowed": ["Blob"] } }]
            })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A slug that is not a slug.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(json!({
                "slug": "Not A Slug",
                "name": "Nope",
                "defaultEntityType": "summit",
                "entityTypes": [{ "code": "summit", "label": "Summit" }]
            })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A duplicate slug is a conflict, not a second programme with the same address.
    let slug = unique_slug("dupe");
    let (status, _) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&slug)),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn an_archived_programme_cannot_be_edited_or_have_categories_replaced() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "frozen").await;
    let slug = unique_slug("frozen");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    operator.freshen(&harness).await;
    harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/archive"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;

    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}"),
            Some(json!({ "name": "Renamed after archiving" })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (status, _, body) = harness
        .send(
            "PUT",
            &format!("/v1/admin/programmes/{programme_id}/entity-types"),
            Some(json!({ "entityTypes": [{ "code": "park", "label": "Park" }] })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // And it cannot be published again: it has already been live.
    operator.freshen(&harness).await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn content_publishing_supersedes_the_previous_document() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "content").await;
    let slug = unique_slug("content");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    let mut ids = Vec::new();
    for body in [
        "First version of the rules.",
        "Second version of the rules.",
    ] {
        let (status, _, content) = harness
            .send(
                "POST",
                &format!("/v1/admin/programmes/{programme_id}/content"),
                Some(json!({ "kind": "rules", "locale": "en", "bodyMarkdown": body })),
                &[("cookie", operator.cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{content}");
        assert_eq!(content["status"], "draft");
        ids.push(content["id"].as_str().expect("an id").to_string());
    }

    for id in &ids {
        let (status, _, body) = harness
            .send(
                "POST",
                &format!("/v1/admin/programmes/{programme_id}/content/{id}/publish"),
                None,
                &[("cookie", operator.cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    // Exactly one live document per kind and locale; the second publish retired the first.
    let live: Vec<(String, String)> = sqlx::query_as(
        "SELECT body_markdown, status FROM programme_content
          WHERE programme_id = $1 AND kind = 'rules' AND locale = 'en'
          ORDER BY created_at",
    )
    .bind(Uuid::parse_str(&programme_id).expect("uuid"))
    .fetch_all(&harness.pool)
    .await
    .expect("reading content");
    assert_eq!(live.len(), 2);
    assert_eq!(live[0].1, "draft", "the superseded document is still live");
    assert_eq!(live[1].1, "published");

    // Publish the programme so the *participant* read is what is exercised: content is
    // only reachable anonymously for an active programme.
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
        .send("GET", &format!("/v1/programmes/{slug}/content"), None, &[])
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        1,
        "a participant sees one live document: {body}"
    );
    assert_eq!(items[0]["bodyMarkdown"], "Second version of the rules.");
}

#[tokio::test]
async fn the_section_needs_programmes_manage_and_a_fresh_session_to_publish() {
    let Some(harness) = Harness::new().await else {
        return;
    };

    // An administrator holding only `identity.participants.manage`.
    let email = Harness::email("no-programmes");
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    sqlx::query("DELETE FROM account_role WHERE account_id = $1")
        .bind(provisioned.account_id)
        .execute(&harness.pool)
        .await
        .expect("narrowing the actor");
    harness
        .grant_directly(provisioned.account_id, "support", None)
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;

    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/admin/programmes",
            Some(programme_body(&unique_slug("denied"))),
            &[("cookie", session.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A `programme_admin` may create, but publishing needs freshness.
    let operator = operator(&harness, "fresh-publish").await;
    sqlx::query("DELETE FROM account_role WHERE account_id = $1")
        .bind(operator.account_id)
        .execute(&harness.pool)
        .await
        .expect("narrowing");
    harness
        .grant_directly(operator.account_id, "programme_admin", None)
        .await;

    let (status, programme) =
        create_programme(&harness, &operator.cookie, &unique_slug("fresh")).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id");

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["type"], "about:blank#reauth-required");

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
    assert_eq!(body["status"], "active");
}

#[tokio::test]
async fn a_draft_must_be_approved_before_it_can_be_published() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "draft-flow").await;
    let slug = unique_slug("drafts");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    let (status, _, draft) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
            Some(json!({ "rules": { "duplicateWindowDays": 1 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let draft_id = draft["id"].as_str().expect("a draft id").to_string();
    assert_eq!(draft["status"], "draft");

    // Publishing a draft that was never reviewed is refused.
    operator.freshen(&harness).await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // Approving a draft that was never submitted is refused, too.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/approve"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // The full path: submit, approve (attributed), publish.
    let (status, _, submitted) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/submit"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    assert_eq!(submitted["status"], "in_review");

    let (status, _, approved) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/approve"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["status"], "approved");
    assert_eq!(approved["reviewerId"], operator.account_id.to_string());

    // And a rejection carries its reason into the audit log.
    let (status, _, draft2) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
            Some(json!({ "rules": { "duplicateWindowDays": 9 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{draft2}");
    let draft2_id = draft2["id"].as_str().expect("an id").to_string();
    harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft2_id}/submit"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    let (status, _, rejected) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft2_id}/reject"),
            Some(json!({ "reason": "The duplicate window is longer than the programme's rules allow." })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["status"], "rejected");

    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM security_event
          WHERE event_type = 'programmes.policy_rejected'
            AND payload->>'draftId' = $1
          ORDER BY occurred_at DESC LIMIT 1",
    )
    .bind(&draft2_id)
    .fetch_one(&harness.pool)
    .await
    .expect("the rejection audit row");
    assert!(payload["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("duplicate window"));
}

#[tokio::test]
async fn the_administrator_list_of_drafts_is_cursored() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "draft-list").await;
    let slug = unique_slug("draftpages");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    for index in 0..3 {
        harness
            .send(
                "POST",
                &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
                Some(json!({ "rules": { "index": index } })),
                &[("cookie", operator.cookie.clone())],
            )
            .await;
    }

    let (status, _, first) = harness
        .send(
            "GET",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts?limit=2"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["items"].as_array().expect("items").len(), 2);
    let cursor = first["nextCursor"].as_str().expect("a cursor").to_string();

    let (status, _, second) = harness
        .send(
            "GET",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts?limit=2&cursor={cursor}"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["items"].as_array().expect("items").len(), 1);
    assert!(second["nextCursor"].is_null());
}

// ── the CRUD gaps, and the contract's "only a draft is editable" ───────────────

#[tokio::test]
async fn an_active_programme_cannot_be_renamed() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "frozen-active").await;
    let slug = unique_slug("frozen-active");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    // A draft is editable.
    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}"),
            Some(json!({ "name": "Summits on the Air (draft name)" })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Summits on the Air (draft name)");

    // Published, and then frozen — the contract says "only a `draft` is editable", and an
    // award already issued cites the programme as it was.
    operator.freshen(&harness).await;
    harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;

    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}"),
            Some(json!({ "name": "Renamed after it went live" })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("Only a draft"),
        "{body}"
    );
}

#[tokio::test]
async fn a_draft_can_be_corrected_until_it_is_submitted() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "draft-fix").await;
    let slug = unique_slug("draft-fix");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    let (status, _, draft) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
            Some(json!({ "rules": { "duplicateWindowDays": 1 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let draft_id = draft["id"].as_str().expect("a draft id").to_string();

    // Correct it while it is still a draft: this is the typo case, and without it the only
    // answer is to abandon the draft.
    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}"),
            Some(json!({ "rules": { "duplicateWindowDays": 2 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rules"]["duplicateWindowDays"], 2);
    assert_eq!(
        body["version"], draft["version"],
        "a correction must not consume a version number"
    );

    // Submitted: frozen, because the approval has to refer to the rules that were approved.
    harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/submit"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}"),
            Some(json!({ "rules": { "duplicateWindowDays": 9 } })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn a_content_draft_can_be_corrected_but_a_published_one_cannot() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "content-fix").await;
    let slug = unique_slug("content-fix");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    let (status, _, content) = harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/content"),
            Some(json!({ "kind": "rules", "locale": "en", "bodyMarkdown": "A typoo." })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{content}");
    let content_id = content["id"].as_str().expect("an id").to_string();

    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}/content/{content_id}"),
            Some(json!({ "bodyMarkdown": "A typo, fixed." })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["bodyMarkdown"], "A typo, fixed.");

    harness
        .send(
            "POST",
            &format!("/v1/admin/programmes/{programme_id}/content/{content_id}/publish"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;

    let (status, _, body) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/programmes/{programme_id}/content/{content_id}"),
            Some(json!({ "bodyMarkdown": "Changed after publication." })),
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn the_published_version_history_is_listed_newest_first() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "version-history").await;
    let slug = unique_slug("versions");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");
    let programme_id = programme["id"].as_str().expect("an id").to_string();

    // Publish two versions.
    for window in [1, 3] {
        let (status, _, draft) = harness
            .send(
                "POST",
                &format!("/v1/admin/programmes/{programme_id}/policy-drafts"),
                Some(json!({ "rules": { "duplicateWindowDays": window } })),
                &[("cookie", operator.cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{draft}");
        let draft_id = draft["id"].as_str().expect("an id").to_string();
        for action in ["submit", "approve"] {
            harness
                .send(
                    "POST",
                    &format!(
                        "/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/{action}"
                    ),
                    None,
                    &[("cookie", operator.cookie.clone())],
                )
                .await;
        }
        operator.freshen(&harness).await;
        let (status, _, body) = harness
            .send(
                "POST",
                &format!("/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/publish"),
                None,
                &[("cookie", operator.cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    let (status, _, body) = harness
        .send(
            "GET",
            &format!("/v1/admin/programmes/{programme_id}/policy-versions"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{body}");
    assert_eq!(items[0]["version"], 2, "newest first");
    assert_eq!(items[0]["rules"]["duplicateWindowDays"], 3);
    assert_eq!(items[1]["version"], 1);
}

/// The anonymous answer may be cached by a shared proxy; an administrator's must not be,
/// because it can contain drafts.
#[tokio::test]
async fn only_the_anonymous_programme_list_is_publicly_cacheable() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "cache-header").await;
    let slug = unique_slug("cache");
    let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
    assert_eq!(status, StatusCode::CREATED, "{programme}");

    let (_, headers, _) = harness
        .send("GET", "/v1/programmes?limit=5", None, &[])
        .await;
    assert_eq!(
        headers
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("public, max-age=60"),
        "an anonymous list should be cacheable"
    );

    let (_, headers, _) = harness
        .send(
            "GET",
            "/v1/programmes?limit=5&status=draft",
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(
        headers
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "a draft catalogue must never be cached publicly"
    );
}

/// A list whose cursor skips rows is not a list. Rows inserted between pages must not shift
/// the ones already read.
#[tokio::test]
async fn the_programme_list_is_stable_under_inserts() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let operator = operator(&harness, "stable-list").await;

    // Four programmes, published so they sort predictably above the drafts.
    let mut slugs = Vec::new();
    for index in 0..4 {
        let slug = unique_slug(&format!("stable{index}"));
        let (status, programme) = create_programme(&harness, &operator.cookie, &slug).await;
        assert_eq!(status, StatusCode::CREATED, "{programme}");
        slugs.push(slug);
    }

    let (status, _, first) = harness
        .send(
            "GET",
            "/v1/programmes?limit=2&status=draft",
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first_slugs: Vec<String> = first["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["slug"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(first_slugs.len(), 2);
    let cursor = first["nextCursor"].as_str().expect("a cursor").to_string();

    // The insert that used to shift everything.
    let intruder = unique_slug("stable-intruder");
    create_programme(&harness, &operator.cookie, &intruder).await;

    let (status, _, second) = harness
        .send(
            "GET",
            &format!("/v1/programmes?limit=2&status=draft&cursor={cursor}"),
            None,
            &[("cookie", operator.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    for item in second["items"].as_array().expect("items") {
        let slug = item["slug"].as_str().unwrap_or_default();
        assert!(
            !first_slugs.iter().any(|seen| seen == slug),
            "{slug} appeared on two pages"
        );
        assert_ne!(
            slug, intruder,
            "the row inserted mid-pagination slipped into page two"
        );
    }
}
