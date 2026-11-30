//! The public catalogue, end to end: list, read, tiles, and what must stay invisible.
//!
//! The properties here are the ones a public endpoint is judged on. An unpublished entity
//! must not be discoverable; a filter must narrow rather than silently do something else; a
//! tile must be the same bytes twice, because the second request is answered from a cache
//! the `ETag` authorised. Each is a property of SQL and of the handler, so each is exercised
//! through the real router over a real PostGIS.
//!
//! They need `GEODATA_TEST_DATABASE_URL`, like the rest of this crate's suite; without it
//! every test reports why it did nothing and passes.

mod support;

use axum::http::StatusCode;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use support::Harness;

/// The programme every seeded entity belongs to.
fn programme() -> Uuid {
    Uuid::from_bytes([
        0x7d, 0x2c, 0x9e, 0x14, 0x3b, 0x6a, 0x4f, 0x28, 0x8c, 0x05, 0x1e, 0x9a, 0x3d, 0x7b, 0x6f,
        0x42,
    ])
}

/// Inserts an entity with a point geometry and, when given, a category.
async fn seed(
    pool: &PgPool,
    name: &str,
    slug: &str,
    status: &str,
    lon: f64,
    lat: f64,
    category: Option<&str>,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO entity
             (id, programme_id, entity_type_code, name, slug, status, geom, centroid, bbox,
              elevation_metres, published_at)
         VALUES ($1, $2, 'park', $3, $4, $5,
                 ST_SetSRID(ST_MakePoint($6, $7), 4326),
                 ST_SetSRID(ST_MakePoint($6, $7), 4326),
                 ST_MakeEnvelope($6 - 0.001, $7 - 0.001, $6 + 0.001, $7 + 0.001, 4326),
                 1240,
                 CASE WHEN $5 = 'published' THEN now() ELSE NULL END)",
    )
    .bind(id)
    .bind(programme())
    .bind(name)
    .bind(slug)
    .bind(status)
    .bind(lon)
    .bind(lat)
    .execute(pool)
    .await
    .expect("inserting an entity");

    if let Some(code) = category {
        sqlx::query(
            "INSERT INTO entity_category (entity_id, category_code, is_primary)
             VALUES ($1, $2, true)",
        )
        .bind(id)
        .bind(code)
        .execute(pool)
        .await
        .expect("categorising an entity");
    }
    id
}

/// Every id in a list response.
fn ids(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .expect("a list of entities")
        .iter()
        .map(|item| item["id"].as_str().expect("an id").to_string())
        .collect()
}

// ── visibility ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn only_published_entities_are_listed_and_an_unpublished_one_is_a_404() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let published = seed(
        &h.pool,
        "Puerto de las Palomas",
        "puerto-de-las-palomas",
        "published",
        -5.4,
        36.7,
        Some("summit"),
    )
    .await;
    let draft = seed(
        &h.pool,
        "Borrador",
        "borrador",
        "draft",
        -5.5,
        36.8,
        Some("summit"),
    )
    .await;
    let review = seed(
        &h.pool,
        "En revisión",
        "en-revision",
        "in_review",
        -5.6,
        36.9,
        Some("summit"),
    )
    .await;

    let (status, _, body) = h.send("GET", "/v1/entities", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ids(&body), vec![published.to_string()]);

    for hidden in [draft, review] {
        let (status, _, body) = h
            .send("GET", &format!("/v1/entities/{hidden}"), None, None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
}

#[tokio::test]
async fn a_participant_sees_the_published_catalogue_and_nothing_else() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let published = seed(
        &h.pool,
        "Faro de Trafalgar",
        "faro-de-trafalgar",
        "published",
        -6.03,
        36.18,
        Some("summit"),
    )
    .await;
    let draft = seed(
        &h.pool,
        "Sin publicar",
        "sin-publicar",
        "draft",
        -6.04,
        36.19,
        Some("summit"),
    )
    .await;
    let participant = h.participant();

    let (status, _, body) = h
        .send("GET", "/v1/entities", None, Some(&participant))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ids(&body), vec![published.to_string()]);

    let (status, _, body) = h
        .send(
            "GET",
            &format!("/v1/entities/{draft}"),
            None,
            Some(&participant),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn asking_for_unpublished_statuses_without_an_administrator_is_refused() {
    let Some(h) = Harness::new().await else {
        return;
    };
    seed(
        &h.pool,
        "Un borrador",
        "un-borrador",
        "draft",
        -5.0,
        36.0,
        None,
    )
    .await;

    let (status, _, body) = h.send("GET", "/v1/entities?status=draft", None, None).await;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "an anonymous draft filter must be refused, not downgraded: {status} {body}"
    );

    let admin = h.admin();
    let (status, _, body) = h
        .send("GET", "/v1/entities?status=draft", None, Some(&admin.token))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().expect("items").len(), 1);
}

#[tokio::test]
async fn an_unknown_status_value_is_refused_rather_than_defaulted() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let (status, _, body) = h
        .send("GET", "/v1/entities?status=hidden", None, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// ── filters ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_filters_narrow_and_combine() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let grazalema = seed(
        &h.pool,
        "Sierra de Grazalema",
        "sierra-de-grazalema",
        "published",
        -5.37,
        36.76,
        Some("park"),
    )
    .await;
    let trafalgar = seed(
        &h.pool,
        "Faro de Trafalgar",
        "faro-de-trafalgar",
        "published",
        -6.03,
        36.18,
        Some("summit"),
    )
    .await;
    let gata = seed(
        &h.pool,
        "Cabo de Gata",
        "cabo-de-gata",
        "published",
        -2.19,
        36.72,
        Some("park"),
    )
    .await;

    h.core.register_programme("pota", programme());

    // Text, on a name.
    let (status, _, body) = h.send("GET", "/v1/entities?q=grazalema", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ids(&body), vec![grazalema.to_string()]);

    // A bounding box around Cádiz, which holds exactly one of the three.
    let (status, _, body) = h
        .send("GET", "/v1/entities?bbox=-6.2,36.0,-5.9,36.3", None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ids(&body), vec![trafalgar.to_string()]);

    // Category, which two of them hold.
    let (status, _, body) = h
        .send("GET", "/v1/entities?category=park", None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut parks = ids(&body);
    parks.sort();
    let mut expected = vec![grazalema.to_string(), gata.to_string()];
    expected.sort();
    assert_eq!(parks, expected);

    // Programme by slug, resolved through `core`.
    let (status, _, body) = h
        .send("GET", "/v1/entities?programme=pota", None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().expect("items").len(), 3);

    // A slug nobody has answers an empty page, not an error.
    let (status, _, body) = h
        .send("GET", "/v1/entities?programme=not-a-programme", None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["items"].as_array().expect("items").is_empty());

    // Two filters that cannot both hold: empty, and not an error.
    let (status, _, body) = h
        .send(
            "GET",
            "/v1/entities?q=grazalema&bbox=-6.2,36.0,-5.9,36.3",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["items"].as_array().expect("items").is_empty());
}

#[tokio::test]
async fn a_malformed_bbox_is_a_400_rather_than_an_empty_map() {
    let Some(h) = Harness::new().await else {
        return;
    };
    for query in [
        "bbox=1,2,3",
        "bbox=a,b,c,d",
        "bbox=-8.5,41.4,-8.9,41.1",
        "bbox=-200,0,-100,10",
    ] {
        let (status, _, body) = h
            .send("GET", &format!("/v1/entities?{query}"), None, None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
}

#[tokio::test]
async fn a_cursor_walks_the_whole_catalogue_once() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let mut expected = Vec::new();
    for index in 0..5 {
        expected.push(
            seed(
                &h.pool,
                &format!("Lugar {index}"),
                &format!("lugar-{index}"),
                "published",
                -5.0 - f64::from(index) / 10.0,
                36.0,
                None,
            )
            .await
            .to_string(),
        );
    }

    let mut walked: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let path = match &cursor {
            None => "/v1/entities?limit=2".to_string(),
            Some(value) => format!(
                "/v1/entities?limit=2&cursor={}",
                value
                    .replace('+', "%2B")
                    .replace('/', "%2F")
                    .replace('=', "%3D")
            ),
        };
        let (status, _, body) = h.send("GET", &path, None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        walked.extend(ids(&body));
        match body["nextCursor"].as_str() {
            Some(value) => cursor = Some(value.to_string()),
            None => break,
        }
    }

    assert_eq!(walked, expected, "every entity, once, in name order");
}

// ── tiles ───────────────────────────────────────────────────────────────────

/// The tile at zoom 0 that covers the whole world.
const WORLD_TILE: &str = "/v1/tiles/0/0/0.mvt";

#[tokio::test]
async fn a_tile_is_the_same_bytes_twice_and_carries_a_strong_etag() {
    let Some(h) = Harness::new().await else {
        return;
    };
    seed(
        &h.pool,
        "Sierra de Grazalema",
        "sierra-de-grazalema",
        "published",
        -5.37,
        36.76,
        None,
    )
    .await;

    let (status, headers, first) = h.send_bytes("GET", WORLD_TILE, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("application/vnd.mapbox-vector-tile")
    );
    assert!(
        !first.is_empty(),
        "the tile carries the published entity, so it cannot be empty"
    );

    let (status, _, second) = h.send_bytes("GET", WORLD_TILE, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first, second, "the same z/x/y must produce the same bytes");

    let etag = headers
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .expect("a strong validator")
        .to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");

    let (status, headers, body) = h
        .send_bytes("GET", WORLD_TILE, &[("if-none-match", etag.clone())])
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty(), "a 304 has no body");
    assert_eq!(
        headers.get("etag").and_then(|value| value.to_str().ok()),
        Some(etag.as_str())
    );
}

#[tokio::test]
async fn a_tile_is_empty_when_the_zoom_holds_nothing_published() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let (status, headers, body) = h.send_bytes("GET", WORLD_TILE, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty(), "no published entities, no features");
    assert!(
        headers.get("etag").is_some(),
        "an empty tile is still cacheable"
    );
}

#[tokio::test]
async fn a_tile_outside_the_valid_grid_is_refused() {
    let Some(h) = Harness::new().await else {
        return;
    };

    // Zoom 23 is beyond the ceiling.
    let (status, _, _) = h.send_bytes("GET", "/v1/tiles/23/0/0.mvt", &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // At zoom 1 there are two columns, so x=2 does not exist.
    let (status, _, _) = h.send_bytes("GET", "/v1/tiles/1/2/0.mvt", &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The suffix is how the format is chosen; anything else is not a tile.
    let (status, _, _) = h.send_bytes("GET", "/v1/tiles/0/0/0.png", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── the review state ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_published_place_whose_latest_review_asked_for_more_is_flagged_not_hidden() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let questioned = seed(&h.pool, "Dudosa", "dudosa", "published", -5.0, 36.0, None).await;
    let settled = seed(&h.pool, "Clara", "clara", "published", -5.1, 36.1, None).await;

    // Two reviews on the first one: a rejection and then a request for information. The
    // latest one decides, so an older decision cannot keep the flag set forever.
    sqlx::query(
        "INSERT INTO entity_review (id, entity_id, reviewer_id, decision, decided_at)
         VALUES (gen_random_uuid(), $1, gen_random_uuid(), 'needs_info', now() - interval '2 hours'),
                (gen_random_uuid(), $1, gen_random_uuid(), 'needs_info', now())",
    )
    .bind(questioned)
    .execute(&h.pool)
    .await
    .expect("recording reviews");
    sqlx::query(
        "INSERT INTO entity_review (id, entity_id, reviewer_id, decision, decided_at)
         VALUES (gen_random_uuid(), $1, gen_random_uuid(), 'approve', now())",
    )
    .bind(settled)
    .execute(&h.pool)
    .await
    .expect("recording a review");

    let (status, _, body) = h.send("GET", "/v1/entities", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    let flag = |id: Uuid| {
        items
            .iter()
            .find(|item| item["id"] == id.to_string())
            .and_then(|item| item["underReview"].as_bool())
    };
    assert_eq!(
        flag(questioned),
        Some(true),
        "the questioned record is flagged"
    );
    assert_eq!(flag(settled), Some(false), "an approved record is not");

    // Flagged, not hidden: it is still in the public catalogue.
    assert_eq!(items.len(), 2);

    let (status, _, body) = h
        .send("GET", &format!("/v1/entities/{questioned}"), None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["underReview"], true);
}

// ── detail ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_detail_carries_the_geometry_the_categories_and_the_publication() {
    let Some(h) = Harness::new().await else {
        return;
    };
    let id = seed(
        &h.pool,
        "Cabo de Gata",
        "cabo-de-gata",
        "published",
        -2.19,
        36.72,
        Some("park"),
    )
    .await;

    let (status, _, body) = h
        .send("GET", &format!("/v1/entities/{id}"), None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Cabo de Gata");
    assert_eq!(body["slug"], "cabo-de-gata");
    assert_eq!(body["status"], "published");
    assert_eq!(body["geometry"]["type"], "Point");
    assert_eq!(body["geometry"]["coordinates"][0], -2.19);
    assert_eq!(body["categories"][0]["code"], "park");
    assert_eq!(body["categories"][0]["primary"], true);
    assert!(body["publishedAt"].is_string());
    assert!(
        body["attachments"]
            .as_array()
            .expect("attachments")
            .is_empty(),
        "nothing writes attachments yet, and an empty list says so"
    );
}
