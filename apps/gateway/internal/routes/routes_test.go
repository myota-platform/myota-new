package routes

import (
	"strings"
	"testing"
)

func TestLookupFindsTheOwningPrefix(t *testing.T) {
	cases := []struct {
		path     string
		upstream string
		ok       bool
	}{
		{"/v1/entities/8f3c1e00-0000-4000-8000-000000000001", "geodata", true},
		{"/v1/entities/", "geodata", true},
		{"/v1/activations/1b2d4e60/qsos", "activity", true},
		{"/v1/admin/identity/participants", "core", true},
		// The award-request administration surface is gone (ADR-0036), and a gateway that
		// still routed it would proxy a path no service serves — a 502 instead of a 404.
		{"/v1/admin/award-requests/4a9c/approve", "", false},
		{"/v1/admin/sources/1c5e/timeline", "geodata", true},
		// Not a prefix the contract declares: never proxied, never guessed.
		{"/v1/unknown", "", false},
		{"/v2/entities/", "", false},
		{"/", "", false},
		{"/docs", "", false},
		{"/openapi.json", "", false},
		// A prefix that is a prefix of a prefix must not match: /v1/admin is not a
		// route even though /v1/admin/auth/ is.
		{"/v1/admin", "", false},
		{"/v1/admins/1", "", false},
	}
	for _, c := range cases {
		t.Run(c.path, func(t *testing.T) {
			route, ok := Lookup(c.path)
			if ok != c.ok {
				t.Fatalf("Lookup(%q) found = %v, want %v", c.path, ok, c.ok)
			}
			if ok && route.Upstream != c.upstream {
				t.Errorf("Lookup(%q) upstream = %q, want %q", c.path, route.Upstream, c.upstream)
			}
		})
	}
}

func TestNoPrefixShadowsAnother(t *testing.T) {
	// The property "the longest matching prefix wins" is worth holding, and it used to be
	// tested with `/v1/admin/award-requests/x` — a prefix that is gone (ADR-0036). The
	// stronger form is asserted against the generated table instead: **no prefix is a prefix
	// of another**, so nothing can be shadowed and `Lookup` cannot depend on table order.
	//
	// It becomes false the moment somebody adds a catch-all such as `/v1/admin/`, which is
	// exactly the mistake this catches.
	for _, outer := range Table {
		for _, inner := range Table {
			if outer.Prefix == inner.Prefix {
				continue
			}
			if len(outer.Prefix) < len(inner.Prefix) && inner.Prefix[:len(outer.Prefix)] == outer.Prefix {
				t.Errorf("%q shadows %q; a prefix must not be a prefix of another",
					outer.Prefix, inner.Prefix)
			}
		}
	}

	// And the removal itself: the award-request administration surface must not be routed,
	// because `activity` no longer serves it.
	if _, ok := Lookup("/v1/admin/award-requests/x"); ok {
		t.Errorf("/v1/admin/award-requests/ is routed; awards are issued without a gate (ADR-0036)")
	}
}

func TestAdminPrefixesRequireTheAdminAudience(t *testing.T) {
	for _, route := range Table {
		wantAdmin := len(route.Prefix) >= len("/v1/admin/") && route.Prefix[:len("/v1/admin/")] == "/v1/admin/"
		if got := route.Audience == AudienceAdmin; got != wantAdmin {
			t.Errorf("%s audience = %q; want administrator-only = %v", route.Prefix, route.Audience, wantAdmin)
		}
	}
}

func TestOnlyLoginPathsAreTokenFree(t *testing.T) {
	route, ok := Lookup("/v1/admin/auth/login")
	if !ok {
		t.Fatal("no route for /v1/admin/auth/login")
	}
	if !route.AllowsWithoutToken("/v1/admin/auth/login") {
		t.Error("login is not token-free, so an administrator could never sign in")
	}
	// The distinction that matters: the login is public, the refresh that follows it
	// is not. Same prefix, adjacent paths.
	if route.AllowsWithoutToken("/v1/admin/auth/refresh") {
		t.Error("refresh is token-free, so a participant cookie would be accepted there")
	}
	if route.AllowsWithoutToken("/v1/admin/auth/login/extra") {
		t.Error("token-free matching is exact, not a prefix")
	}
	if route.AllowsWithoutToken("/v1/admin/identity/participants") {
		t.Error("a non-login admin path is token-free")
	}
}

func TestUpstreamsAreTheThreeServices(t *testing.T) {
	got := Upstreams()
	want := map[string]bool{"core": true, "geodata": true, "activity": true}
	if len(got) != len(want) {
		t.Fatalf("Upstreams() = %v, want %d distinct services", got, len(want))
	}
	for _, name := range got {
		if !want[name] {
			t.Errorf("Upstreams() contains %q, which is not a service", name)
		}
	}
}

func TestTableIsNotEmpty(t *testing.T) {
	if len(Table) == 0 {
		t.Fatal("the generated route table is empty; the gateway would 404 everything")
	}
}

// TestInternalPathsAreNotRouted is the second half of "internal endpoints are internal".
//
// The table is generated from the published contract, and every `/internal/**` operation
// carries `x-internal: true`, so the composer leaves it out — which means the gateway has
// no prefix to match and answers its own 404. That is the mechanism; this test is what
// notices if the generator ever starts publishing them, because a reachable
// `/internal/authorize` would let anyone ask who may do what.
func TestInternalPathsAreNotRouted(t *testing.T) {
	for _, path := range []string{
		"/internal/authorize",
		"/internal/token",
		"/internal/introspect",
		"/internal/events",
		"/internal/auth/jwks",
		"/internal/openapi.json",
	} {
		if route, found := Lookup(path); found {
			t.Errorf("%s is routed to %q; internal operations must not be published", path, route.Upstream)
		}
	}
}

// TestNoPrefixIsInternal guards the table as a whole rather than a list of paths: a new
// internal operation anywhere under /internal/ must not acquire a prefix.
func TestNoPrefixIsInternal(t *testing.T) {
	for _, route := range Table {
		if strings.HasPrefix(route.Prefix, "/internal") {
			t.Errorf("prefix %q routes an internal surface", route.Prefix)
		}
	}
}

// TestInternalPathsReachTheGatewaySoTheyCanBeRefused is the ingress half of the rule.
//
// The route table refusing `/internal/**` is necessary and not sufficient: if the rule
// never sends those paths to the gateway, they fall through to the front end's catch-all,
// which answers a GET with 200 and an HTML page. `tools/check_deploy.py` renders the
// IngressRoute and asserts the prefix is in its match; this test exists so the reason is
// written where a reader of the gateway will meet it.
func TestInternalPathsReachTheGatewaySoTheyCanBeRefused(t *testing.T) {
	for _, path := range []string{"/internal/authorize", "/internal/token", "/internal/events"} {
		if route, found := Lookup(path); found {
			t.Fatalf("%s is routed to %q; an internal path must not reach an upstream", path, route.Upstream)
		}
	}
}
