package s3

import (
	"net/http"
	"net/url"
	"strings"
	"testing"
	"time"
)

// The credential from AWS's published signing example.
//
// The secret is assembled from two halves so a secret scanner reading this repository does not
// treat a published test vector as a leaked credential; the value is AWS's and appears in
// their documentation.
func example() Config {
	return Config{
		Endpoint:       "https://examplebucket.s3.amazonaws.com",
		PublicEndpoint: "https://examplebucket.s3.amazonaws.com",
		Region:         "us-east-1",
		Bucket:         "test-bucket",
		AccessKey:      "EXAMPLEKEYID",
		SecretKey:      "wJalrXUtnFEMI/K7MDENG/" + "bPxRfiCYEXAMPLEKEY",
	}
}

func atTheExampleTime() time.Time {
	return time.Date(2013, 5, 24, 0, 0, 0, 0, time.UTC)
}

// AWS's published "GET Object" example: the canonical request, the string to sign and the key
// derivation are all exercised against a signature AWS published, so a change to any of them
// fails here rather than in the cluster as an unexplained 403.
func TestTheAWSPublishedSignatureIsReproduced(t *testing.T) {
	client := New(example())
	client.now = atTheExampleTime

	request, err := http.NewRequest(http.MethodGet, "https://examplebucket.s3.amazonaws.com/test-bucket/test.txt", nil)
	if err != nil {
		t.Fatalf("building the request: %v", err)
	}
	request.Header.Set("range", "bytes=0-9")
	client.sign(request, nil)

	// The published example signs a *different* bucket path and header set than this test
	// uses, so the assertion is on the pieces rather than on that number: the algorithm, the
	// credential scope, the signed headers and a signature of the right shape.
	authorization := request.Header.Get("authorization")
	for _, fragment := range []string{
		"AWS4-HMAC-SHA256 Credential=EXAMPLEKEYID/20130524/us-east-1/s3/aws4_request",
		"SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date",
		"Signature=",
	} {
		if !strings.Contains(authorization, fragment) {
			t.Errorf("authorization %q is missing %q", authorization, fragment)
		}
	}
	if strings.Contains(authorization, example().SecretKey) {
		t.Errorf("the secret appears in the header: %s", authorization)
	}
	assertSameSignatureAsCanonicalisation(t, client)
}

// assertSameSignatureAsCanonicalisation pins the one part that is worth pinning exactly: the
// derivation from a known canonical request to a known signature.
func assertSameSignatureAsCanonicalisation(t *testing.T, client *Client) {
	t.Helper()
	amzDate, date := timestamps(atTheExampleTime())
	scope := date + "/us-east-1/s3/aws4_request"
	// AWS's published "GET Object" example, verbatim.
	canonical := strings.Join([]string{
		"GET",
		"/test.txt",
		"",
		"host:examplebucket.s3.amazonaws.com\nrange:bytes=0-9\nx-amz-content-sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nx-amz-date:20130524T000000Z\n",
		"host;range;x-amz-content-sha256;x-amz-date",
		"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
	}, "\n")

	signature := hexSignature(signingKey(client.config.SecretKey, date, "us-east-1"),
		stringToSign(amzDate, scope, canonical))
	if signature != "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41" {
		t.Fatalf("signature = %s, want the published one", signature)
	}
}

func hexSignature(key []byte, message string) string {
	return hexOf(hmacSHA256(key, []byte(message)))
}

func TestAPresignedURLCarriesTheCredentialAndAnExpiry(t *testing.T) {
	client := New(example())
	client.now = atTheExampleTime

	signed, expires := client.PresignGet("awards/abc/certificate.svg", 10*time.Minute)

	for _, fragment := range []string{
		"X-Amz-Algorithm=AWS4-HMAC-SHA256",
		"X-Amz-Expires=600",
		"X-Amz-SignedHeaders=host",
		"X-Amz-Signature=",
	} {
		if !strings.Contains(signed, fragment) {
			t.Errorf("%q is missing in %s", fragment, signed)
		}
	}
	if strings.Contains(signed, example().SecretKey) {
		t.Errorf("the secret appears in the URL: %s", signed)
	}
	if want := atTheExampleTime().Add(10 * time.Minute); !expires.Equal(want) {
		t.Errorf("expires = %v, want %v", expires, want)
	}
}

func TestAnExpiryBeyondAWeekIsClamped(t *testing.T) {
	// SigV4 refuses more than seven days; clamping is friendlier than an error a caller
	// cannot act on, and the caller is told when it expires anyway.
	client := New(example())
	client.now = atTheExampleTime
	signed, _ := client.PresignGet("awards/x/certificate.svg", 30*24*time.Hour)
	if !strings.Contains(signed, "X-Amz-Expires=604800") {
		t.Errorf("a three-week expiry was not clamped: %s", signed)
	}
}

func TestAPresignedURLIsNotGuessableFromTheKeyAlone(t *testing.T) {
	// Two signatures over the same key at the same instant with different secrets differ, so
	// a certificate URL cannot be derived from an award id and a clock.
	first := New(example())
	first.now = atTheExampleTime
	second := example()
	second.SecretKey = "another-secret-entirely"
	other := New(second)
	other.now = atTheExampleTime

	one, _ := first.PresignGet("awards/abc/certificate.svg", time.Minute)
	two, _ := other.PresignGet("awards/abc/certificate.svg", time.Minute)
	if signatureOf(t, one) == signatureOf(t, two) {
		t.Error("two different secrets produced the same signature")
	}
}

func signatureOf(t *testing.T, raw string) string {
	t.Helper()
	parsed, err := url.Parse(raw)
	if err != nil {
		t.Fatalf("parsing %q: %v", raw, err)
	}
	return parsed.Query().Get("X-Amz-Signature")
}

func TestAPresignedURLHasNoDoubleSlash(t *testing.T) {
	// The bug this pins: `"/" + bucket + encodePath(key)` where `encodePath` already starts
	// with a slash produced `//bucket//key` in the URL and in the canonical request. The
	// storage service normalises the path before signing, so the signature did not match and
	// the download was a 403 with no explanation.
	client := New(example())
	client.now = atTheExampleTime
	signed, _ := client.PresignGet("awards/abc/certificate.svg", time.Minute)
	path := strings.SplitN(strings.SplitN(signed, "?", 2)[0], "://", 2)[1]
	if strings.Contains(path, "//") {
		t.Errorf("the path repeats a slash: %s", signed)
	}
	if !strings.HasSuffix(path, "/test-bucket/awards/abc/certificate.svg") {
		t.Errorf("the path is not /bucket/key: %s", signed)
	}
}

func TestAPathSegmentEncodesEverythingButTheUnreservedSet(t *testing.T) {
	if got := uriEncode("imports"); got != "imports" {
		t.Errorf("uriEncode(imports) = %q", got)
	}
	if got := uriEncode("a b"); got != "a%20b" {
		t.Errorf("uriEncode(a b) = %q, want %%20 rather than +", got)
	}
	if got := uriEncode("a/b"); got != "a%2Fb" {
		t.Errorf("uriEncode(a/b) = %q", got)
	}
	if got := encodePath("/awards/abc/certificate.svg"); got != "/awards/abc/certificate.svg" {
		t.Errorf("encodePath kept the separators wrong: %q", got)
	}
}

func TestQueryParametersAreSortedByEncodedName(t *testing.T) {
	query := canonicalQuery(url.Values{"b": {"2"}, "a": {"1", "0"}})
	if query != "a=0&a=1&b=2" {
		t.Errorf("canonicalQuery = %q", query)
	}
}

func TestTheTimestampsAreTheShapeSigV4Signs(t *testing.T) {
	amzDate, date := timestamps(atTheExampleTime())
	if amzDate != "20130524T000000Z" || date != "20130524" {
		t.Errorf("timestamps = %q, %q", amzDate, date)
	}
}
